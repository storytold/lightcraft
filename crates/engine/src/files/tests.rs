/// Keywords from a file keep their hierarchy: the paths of `lr:hierarchicalSubject`, not the
/// flat names of `dc:subject` that LightCraft's exports (and Lightroom Classic) write besides
/// them; an exported `travel|Italy|Rome` comes back as itself.
#[test]
fn a_lens_without_a_name_is_shown_by_its_range() {
    // a Nikon DSLR raw: no LensModel, the range from the maker note
    let m = lightcraft_meta::Metadata { lens_spec: Some([18.0, 135.0, 3.5, 5.6]), ..Default::default() };
    assert_eq!(super::meta_of(&m).0.lens, "18.0-135.0 mm f/3.5-5.6");
    let named = lightcraft_meta::Metadata {
        lens_model: Some("NIKKOR Z 24-70mm f/4 S".into()),
        lens_spec: Some([24.0, 70.0, 4.0, 4.0]),
        ..Default::default()
    };
    assert_eq!(super::meta_of(&named).0.lens, "NIKKOR Z 24-70mm f/4 S");
    assert_eq!(super::meta_of(&lightcraft_meta::Metadata::default()).0.lens, "");
}

/// A file that holds the film camera and lens as its Model and LensModel names the scanner in `lc:scan*`; reading it
/// again (Reload from Disk, Relink) gives the photo the scanner's camera and lens, a blank one included.
#[test]
fn a_probe_prefers_the_recorded_scanner_over_the_film_camera_in_exif() {
    let film = lightcraft_meta::FilmNotes {
        scan_camera: Some("Epson V600".into()),
        scan_lens: Some(String::new()),
        scan_make: Some("Epson".into()),
        ..Default::default()
    };
    let m = lightcraft_meta::Metadata { model: Some("Pentax K1000".into()), lens_model: Some("SMC 50mm f/2".into()), film, ..Default::default() };
    let meta = super::meta_of(&m).0;
    assert_eq!((meta.camera.as_str(), meta.make.as_str(), meta.lens.as_str()), ("Epson V600", "Epson", ""));
    // a file with no record keeps what its Exif says
    let plain = lightcraft_meta::Metadata { model: Some("Pentax K1000".into()), ..Default::default() };
    assert_eq!(super::meta_of(&plain).0.camera, "Pentax K1000");
}

#[test]
fn imported_keywords_keep_their_hierarchy() {
    let m = lightcraft_meta::Metadata {
        keywords: vec!["Rome".into(), "Italy".into(), "travel".into(), "beach".into()],
        hierarchical_keywords: vec!["travel|Italy|Rome".into()],
        ..Default::default()
    };
    assert_eq!(super::meta_of(&m).0.keywords, ["travel|Italy|Rome", "beach"]);
}

#[test]
fn psd_probe_reads_embedded_capture_time_gps_and_title() {
    let capture = lightcraft_meta::DateTime::parse_iso("2023-05-14T14:40:39").unwrap();
    let metadata = lightcraft_meta::Metadata {
        capture_time: Some(capture),
        gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }),
        title: Some("PSD metadata".into()),
        ..Default::default()
    };
    let bytes = crate::tests_xmp::synthetic_psd_with_metadata(&metadata);
    let probe = probe_bytes("metadata.psd", &bytes).unwrap();
    assert_eq!(probe.captured.as_deref(), Some("2023-05-14T14:40:39"));
    assert_eq!(probe.meta.gps, Some((45.0, 7.0)));
    assert_eq!(probe.meta.title, "PSD metadata");
}

use super::*;
use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};

pub(crate) fn sensor_orf() -> Vec<u8> {
    orf_strip(8, vec![17; 8 * 8 * 2])
}

/// Our synthetic lossless strip, following the 12-bit layout in craft-raw's orfc module
/// (craft-libs#2356). Ten zero residuals per row: six 8-bit codes then four 6-bit codes.
/// No embedded JPEG, so this also exercises sensor decoding in CI without a camera corpus.
pub(crate) fn compressed_orf() -> Vec<u8> {
    let mut strip = vec![0, 0, 0, 0, 1, 0, 0];
    for _ in 0..8 {
        strip.extend_from_slice(&[0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x41, 0x04]);
    }
    orf_strip(10, strip)
}

fn orf_strip(width: u32, strip: Vec<u8>) -> Vec<u8> {
    use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let mut raw = IfdBuilder::new();
    raw.set(t::IMAGE_WIDTH, Value::Long(vec![width]));
    raw.set(t::IMAGE_LENGTH, Value::Long(vec![8]));
    raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    raw.set(t::PHOTOMETRIC, Value::Short(vec![1]));
    raw.set(t::MAKE, Value::Ascii("OLYMPUS IMAGING CORP.".into()));
    raw.set_image(ImageData::Strips { rows_per_strip: 8, strips: vec![strip] });
    let mut sensor = TiffWriter::default().write(&[raw]).unwrap();
    sensor[..4].copy_from_slice(b"IIRO");
    sensor
}

#[test]
fn orf_probes_keep_the_detected_container_when_the_file_is_renamed() {
    let rgb = vec![128; 48 * 32 * 3];
    let jpeg = encode_jpeg(&EncodeImage::new(48, 32, 3, Samples::U8(&rgb)), 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
    let mut preview = tiff_with_preview_strip(&jpeg, 0, Fixture::default());
    preview[..4].copy_from_slice(b"IIRO");
    for (bytes, preview_only) in [(sensor_orf(), false), (preview, true)] {
        assert_eq!(lightcraft_raw::probe(&bytes), Some(lightcraft_raw::RawFormat::Orf));
        for name in ["camera.orf", "renamed.dng", "renamed.jpg", "renamed.nef", "renamed"] {
            let info = probe_bytes(name, &bytes).unwrap();
            assert_eq!((info.kind, info.format.as_str()), (MediaKind::Raw, "ORF"), "{name}");
            assert_eq!(info.preview_only.is_some(), preview_only, "{name}");
            assert_eq!(info.content_hash, Some(lightcraft_preview::hash_bytes(&bytes).to_string()));
        }
    }
}

#[test]
fn followup_dng_named_orf_keeps_its_detected_format() {
    let bytes = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let info = probe_bytes("sensor.orf", &bytes).unwrap();
    assert_eq!((info.kind, info.format.as_str()), (MediaKind::Raw, "DNG"));
    assert_eq!(probe_bytes("sensor.nef", &bytes).unwrap().format, "NEF", "unrelated extension policy is unchanged");
}

#[test]
fn followup_rendered_image_named_orf_keeps_its_detected_format() {
    let image = lightcraft_raster::Rgba8 { width: 2, height: 2, data: vec![[20, 40, 60, 255]; 4] };
    let bytes = lightcraft_codecs::encode_png(&EncodeImage::rgba8(&image), &EncodeMeta::default()).unwrap();
    let info = probe_bytes("rendered.orf", &bytes).unwrap();
    assert_eq!((info.kind, info.format.as_str()), (MediaKind::Image, "PNG"));
}

#[test]
fn crw_probes_name_their_camera_from_the_ciff_records() {
    // no Exif in a CRW: the camera and capture time come from the decoder's records, and the catalog's camera
    // string decides the white-balance scale (the D60 has chart-measured matrices, the 10D none)
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    for (name, camera, kelvin) in [("crw-canon-eos-d60.crw", "Canon Canon EOS D60", true), ("crw-canon-eos-10d-a.crw", "Canon Canon EOS 10D", false)]
    {
        let Ok(bytes) = std::fs::read(dir.join(name)) else {
            lightcraft_testkit::skip!(Corpus, "{name} absent");
            continue;
        };
        assert!(lightcraft_meta::extract(&bytes).model.is_none(), "{name}: no Exif to read");
        let info = probe_bytes(name, &bytes).unwrap();
        assert_eq!(info.meta.camera, camera, "{name}");
        assert!(info.captured.is_some(), "{name}");
        assert_eq!(lightcraft_catalog::relative_wb_camera(&info.format, &info.meta.camera), !kelvin, "{name}");
        let (t, _) = info.as_shot_wb.unwrap();
        assert_eq!(t != 6500.0, kelvin, "{name}: {t}");
    }
}

/// Issue #4078: a Sony downsized (M / S) ARW stores linear YCbCr already balanced to as shot, so it hands over unit
/// multipliers. Its As Shot is the white it was balanced to, as for the full-size file with those multipliers, not
/// the unit multipliers read through the camera's matrices (an ILCE-7M4 file showed 1691 K / -190).
#[test]
fn a_pre_balanced_raw_reads_as_shot_from_the_white_it_was_balanced_to() {
    use lightcraft_raw::{ColorData, RawFormat};
    let meta = lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCE-7M4".into()), ..Default::default() };
    let d65 = lightcraft_color::D65;
    let mul = [2.2f32, 1.0, 1.6];
    let full = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), Some(mul), &meta).as_shot(d65);
    let balanced = ColorData { balanced_with: Some(mul), ..Default::default() };
    let small = WbScaleOf::new(RawFormat::Arw, &balanced, Some([1.0; 3]), &meta);
    assert_eq!(small.as_shot(d65), full);
    // without the white it was balanced to, the unit multipliers read as a warmer, greener white
    let unit = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), Some([1.0; 3]), &meta).as_shot(d65);
    assert!(unit.0 < full.0 && unit.1 < full.1, "{unit:?} {full:?}");
    // a body without measured matrices whose presets give the scale reads the balanced white through them too
    let g = |r: f32, b: f32| [r / 1024.0, 1.0, b / 1024.0];
    let presets = lightcraft_raw::kelvin_presets::KelvinPresets::new([
        (2500.0, g(1336.0, 3672.0)),
        (3200.0, g(1720.0, 2620.0)),
        (4500.0, g(2256.0, 1880.0)),
        (6000.0, g(2680.0, 1544.0)),
        (8500.0, g(3136.0, 1300.0)),
    ]);
    let a99m2 = lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCA-99M2".into()), ..Default::default() };
    let with = ColorData { kelvin_presets: presets, ..Default::default() };
    let daylight = g(2500.0, 1668.0);
    let full_99 = WbScaleOf::new(RawFormat::Arw, &with, Some(daylight), &a99m2).as_shot(d65);
    let balanced_99 = ColorData { balanced_with: Some(daylight), ..with.clone() };
    assert_eq!(WbScaleOf::new(RawFormat::Arw, &balanced_99, Some([1.0; 3]), &a99m2).as_shot(d65), full_99);
    assert_ne!(WbScaleOf::new(RawFormat::Arw, &with, Some([1.0; 3]), &a99m2).as_shot(d65), full_99);
    // a recorded balance that is not usable (a zero, negative or non-finite gain) leaves the file's multipliers
    for bad in [[0.0, 1.0, 1.0], [-2.2, 1.0, 1.6], [f32::NAN, 1.0, 1.6], [f32::INFINITY, 1.0, 1.6]] {
        let broken = ColorData { balanced_with: Some(bad), ..Default::default() };
        assert_eq!(WbScaleOf::new(RawFormat::Arw, &broken, Some(mul), &meta).as_shot(d65), full, "{bad:?}");
    }
}

/// With an imported camera profile the scale has no white of its own and reads As Shot from the profile's matrices:
/// a pre-balanced raw's is the white its samples were balanced to there too, not the unit multipliers'.
#[test]
fn a_pre_balanced_raw_under_a_camera_profile_reads_the_white_it_was_balanced_to() {
    use lightcraft_raw::ColorData;
    let camera = lightcraft_raw::spectral::find(Some("SONY"), "ILCE-7M4").unwrap();
    // a colour model with matrices, standing in for an imported profile's
    let mut color = ColorData::default();
    assert!(camera.fill(&mut color));
    let mul = [2.2f32, 1.0, 1.6];
    let unit = lightcraft_raw::color::as_shot_white_of(&color, Some([1.0; 3]));
    let balanced = ColorData { balanced_with: Some(mul), ..color.clone() };
    let white = super::load::balanced_white(&balanced, unit);
    assert_eq!(white, lightcraft_raw::color::as_shot_white_of(&color, Some(mul)));
    assert_ne!(white, unit);
    // nothing recorded, or nothing usable: the white given
    assert_eq!(super::load::balanced_white(&color, unit), unit);
    let broken = ColorData { balanced_with: Some([0.0, 1.0, 1.0]), ..color.clone() };
    assert_eq!(super::load::balanced_white(&broken, unit), unit);
    // the file's own as-shot tag comes first
    let tagged = ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), ..balanced };
    assert_eq!(super::load::balanced_white(&tagged, unit), lightcraft_raw::color::as_shot_white_of(&tagged, None));
}

/// Which white-balance scale a raw gets (issue #730): a file with matrices of its own is absolute from them; a
/// fitted-look file is absolute through its camera's measured matrices, which only read the as-shot
/// multipliers as Kelvin; any other raw stays relative (6500 / 0 = as shot). The catalog's decision from the
/// format and camera string agrees.
#[test]
fn white_balance_scale_follows_the_files_matrices_then_the_cameras() {
    use lightcraft_raw::{ColorData, RawFormat};
    let meta = |make: &str, model: &str| lightcraft_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
    let mul = Some([2.2f32, 1.0, 1.6]);
    let d65 = lightcraft_color::D65;
    // a covered camera: Kelvin through the spectral matrices, near the daylight these multipliers describe
    let a7m3 = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), mul, &meta("SONY", "ILCE-7M3"));
    assert!(!a7m3.own_matrix && !a7m3.relative && a7m3.legacy_relative && a7m3.scale_white.is_some());
    let (t, tint) = a7m3.as_shot(d65);
    assert!((3500.0..7000.0).contains(&t) && t != 6500.0 && tint.abs() < 30.0 && t.fract() == 0.0 && tint.fract() == 0.0, "{t} {tint}");
    assert!(!lightcraft_catalog::relative_wb_camera("ARW", "SONY ILCE-7M3"));
    // the same camera without multipliers: the scale is Kelvin still, the white falls back to the tags' (D65)
    let bare = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), None, &meta("SONY", "ILCE-7M3"));
    assert!(bare.legacy_relative && bare.scale_white.is_none());
    assert_eq!(bare.as_shot(d65), {
        let (t, tint) = xy_to_temp_tint(d65);
        (t.round(), tint.round())
    });
    // a camera without measured matrices: relative, whatever the multipliers (SR2 decodes as Arw)
    let r1 = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), mul, &meta("SONY", "DSC-R1"));
    assert!(r1.relative && !r1.legacy_relative && r1.scale_white.is_none());
    assert_eq!(r1.as_shot(d65), (6500.0, 0.0));
    assert!(lightcraft_catalog::relative_wb_camera("SR2", "SONY DSC-R1"));
    // a camera without matrices whose presets give the scale: Kelvin through them, Sony's daylight preset as
    // 5500 K or so; without presets in the file the scale is Kelvin still, the white the tags' (D65)
    let g = |r: f32, b: f32| [r / 1024.0, 1.0, b / 1024.0];
    let presets = lightcraft_raw::kelvin_presets::KelvinPresets::new([
        (2500.0, g(1336.0, 3672.0)),
        (3200.0, g(1720.0, 2620.0)),
        (4500.0, g(2256.0, 1880.0)),
        (6000.0, g(2680.0, 1544.0)),
        (8500.0, g(3136.0, 1300.0)),
    ]);
    let with = ColorData { kelvin_presets: presets, ..Default::default() };
    let a99m2 = WbScaleOf::new(RawFormat::Arw, &with, Some(g(2500.0, 1668.0)), &meta("SONY", "ILCA-99M2"));
    assert!(!a99m2.own_matrix && !a99m2.relative && a99m2.legacy_relative && a99m2.scale_white.is_some());
    let (t, tint) = a99m2.as_shot(d65);
    assert!((5000.0..6000.0).contains(&t) && tint.abs() < 10.0 && t.fract() == 0.0, "{t} {tint}");
    assert!(!lightcraft_catalog::relative_wb_camera("ARW", "SONY ILCA-99M2"));
    // a Canon body without matrices, through the presets its ColorData lists (PowerShot G1 X Mark III, a
    // Daylight shot with the camera's white balance shifted towards blue: below Daylight's 5651 K)
    let canon = lightcraft_raw::kelvin_presets::KelvinPresets::from_unordered([
        (5651.0, g(1418.0, 1357.0)),
        (7505.0, g(1653.0, 1171.0)),
        (6594.0, g(1533.0, 1259.0)),
        (3174.0, g(963.0, 2016.0)),
        (8529.0, g(1807.0, 1080.0)),
    ]);
    let with_canon = ColorData { kelvin_presets: canon, ..Default::default() };
    let g1x3 = WbScaleOf::new(RawFormat::Cr2, &with_canon, Some(g(1264.0, 1537.0)), &meta("Canon", "Canon PowerShot G1 X Mark III"));
    assert!(!g1x3.relative && g1x3.scale_white.is_some());
    let (t, tint) = g1x3.as_shot(d65);
    assert!((4300.0..5200.0).contains(&t) && tint.abs() < 10.0, "{t} {tint}");
    assert!(!lightcraft_catalog::relative_wb_camera("CR2", "Canon Canon PowerShot G1 X Mark III"));
    let bare = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), mul, &meta("SONY", "ILCA-99M2"));
    assert!(bare.legacy_relative && bare.scale_white.is_none());
    // presets in a file of a camera not listed: relative, as the catalog decides from the camera alone
    let other = WbScaleOf::new(RawFormat::Arw, &with, mul, &meta("SONY", "DSC-R1"));
    assert!(other.relative && other.scale_white.is_none());
    let unknown = WbScaleOf::new(RawFormat::Nef, &ColorData::default(), mul, &lightcraft_meta::Metadata::default());
    assert!(unknown.relative && unknown.as_shot(d65) == (6500.0, 0.0));
    // CRW: no matrices in the file. The EOS D60 has chart-measured matrices: Kelvin through them, its multipliers
    // for the sun its D50 matrix was measured under reading as D50; another body stays relative, so its
    // JPEG-fitted look applies
    let d60 = WbScaleOf::new(RawFormat::Crw, &ColorData::default(), Some([2.362, 1.0, 1.298]), &meta("Canon", "Canon EOS D60"));
    assert!(!d60.own_matrix && !d60.relative && d60.legacy_relative && d60.scale_white.is_some());
    let ((t, tint), (t50, tint50)) = (d60.as_shot(d65), xy_to_temp_tint(lightcraft_color::D50));
    assert!((t - t50).abs() < 50.0 && (tint - tint50).abs() < 2.0, "{t} {tint} vs D50 {t50} {tint50}");
    assert!(!lightcraft_catalog::relative_wb_camera("CRW", "Canon Canon EOS D60"));
    let crw = WbScaleOf::new(RawFormat::Crw, &ColorData::default(), mul, &meta("Canon", "Canon EOS 10D"));
    assert!(crw.relative && !crw.legacy_relative && crw.scale_white.is_none());
    assert!(lightcraft_catalog::relative_wb_camera("CRW", "Canon Canon EOS 10D"));
    // a file with matrices of its own (DNG): absolute from them, no matter whose camera
    let own = ColorData { illuminant: [21, 0], color_matrix: [Some(lightcraft_color::Mat3::IDENTITY), None], ..Default::default() };
    let dng = WbScaleOf::new(RawFormat::Dng, &own, mul, &meta("SONY", "ILCE-7M3"));
    assert!(dng.own_matrix && !dng.relative && !dng.legacy_relative && dng.scale_white.is_none());
    let xy = lightcraft_color::cct::temp_tint_to_xy(4200.0, 12.0);
    assert_eq!(dng.as_shot(xy), (4200.0, 12.0));
    assert!(!lightcraft_catalog::relative_wb_camera("DNG", "SONY ILCE-7M3"));
}

/// A Fujifilm X-Trans III body reads Kelvin through the neutral pair its RAF stores (issue #730); without the pair
/// in the file, or on a body with matrices (X-T3), nothing changes.
#[test]
fn a_fujifilm_x_trans_iii_raf_reads_kelvin_through_its_neutral_pair() {
    use lightcraft_raw::{ColorData, RawFormat};
    let meta = |make: &str, model: &str| lightcraft_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
    let a = [366.0f32 / 302.0, 1.0, 866.0 / 302.0];
    let d65 = [646.0f32 / 302.0, 1.0, 498.0 / 302.0];
    let pair = lightcraft_raw::kelvin_presets::KelvinPresets::from_neutral_pair(a, d65);
    assert!(pair.is_some());
    let with = ColorData { kelvin_presets: pair, ..Default::default() };
    let xt20 = WbScaleOf::new(RawFormat::Raf, &with, Some(d65), &meta("FUJIFILM", "X-T20"));
    assert!(!xt20.relative && xt20.scale_white.is_some());
    let (t, tint) = xt20.as_shot(lightcraft_color::cct::temp_tint_to_xy(6500.0, 0.0));
    assert!((6000.0..7000.0).contains(&t) && tint.abs() < 25.0, "{t} {tint}");
    assert!(!lightcraft_catalog::relative_wb_camera("RAF", "FUJIFILM X-T20"));
    let bare = WbScaleOf::new(RawFormat::Raf, &ColorData::default(), Some(d65), &meta("FUJIFILM", "X-T20"));
    assert!(bare.scale_white.is_none());
}

/// An X-T4's as-shot white is read through its measured matrices and then corrected (issue #1364): cooler, and higher in
/// tint, by the same step under every light. The matrices' own reading is kept for settings on a process before V55. An
/// X-T3 (matrices too), an X-S10 (which borrows the X-T4's) and a DNG with matrices of its own have the one reading.
/// The levels are those a CC0 X-T4 RAF stores for tungsten, daylight and its own light (raw.pixls.us).
#[test]
fn an_x_t4_raf_corrects_the_reading_of_its_matrices() {
    use lightcraft_raw::{ColorData, RawFormat};
    let meta = |model: &str| lightcraft_meta::Metadata { make: Some("FUJIFILM".into()), model: Some(model.into()), ..Default::default() };
    let own = lightcraft_color::cct::temp_tint_to_xy(6500.0, 0.0);
    let steps = [(375.0, 878.0), (632.0, 506.0), (578.0, 661.0)].map(|(r, b)| {
        let levels = Some([r / 302.0, 1.0, b / 302.0]);
        let on = |model: &str| WbScaleOf::new(RawFormat::Raf, &ColorData::default(), levels, &meta(model));
        let scale = on("X-T4");
        let earlier = scale.earlier_as_shot().expect("the matrices' reading is kept");
        assert_eq!(earlier, on("X-S10").as_shot(own), "it is what the same matrices read on a body that is not corrected");
        assert!(!scale.relative && scale.legacy_relative, "the scale stays Kelvin");
        assert!(["X-S10", "X-T3"].iter().all(|model| on(model).earlier_as_shot().is_none()));
        let own_matrix = ColorData { color_matrix: [Some(lightcraft_color::Mat3::IDENTITY), None], ..Default::default() };
        assert_eq!(WbScaleOf::new(RawFormat::Dng, &own_matrix, levels, &meta("X-T4")).earlier_as_shot(), None);
        let now = scale.as_shot(own);
        (1e6 / earlier.0 - 1e6 / now.0, now.1 - earlier.1)
    });
    for (mired, tint) in steps {
        assert!(mired > 0.0 && tint > 0.0, "cooler and higher in tint: {steps:?}");
        // (both readings are whole numbers)
        assert!((mired - steps[0].0).abs() < 0.3 && (tint - steps[0].1).abs() <= 1.0, "one step for every light: {steps:?}");
    }
}

/// A merged DNG (Photo Merge) of a raw without colour matrices shows the As Shot temperature and tint its source
/// shows, on every scale: through the measured matrices (ILCE-7M3 and the RX1RM3 with AnalogBalance), through a
/// corrected reading of them (X-T4), through the presets (ILCA-99M2), the relative scale's 6500 K / 0 (DSC-R1) and a
/// file's own white (an unfitted format). Merges of real ILCE-7M3 brackets opened at 6113–7307 K / +115 where the
/// ARWs show 3932–5268 K / +7.
#[test]
fn a_merged_dng_shows_the_white_balance_its_source_shows() {
    use lightcraft_raw::{ColorData, RawFormat};
    let meta = |make: &str, model: &str| lightcraft_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
    let g = |r: f32, b: f32| [r / 1024.0, 1.0, b / 1024.0];
    let presets = lightcraft_raw::kelvin_presets::KelvinPresets::new([
        (2500.0, g(1336.0, 3672.0)),
        (3200.0, g(1720.0, 2620.0)),
        (4500.0, g(2256.0, 1880.0)),
        (6000.0, g(2680.0, 1544.0)),
        (8500.0, g(3136.0, 1300.0)),
    ]);
    let with_presets = ColorData { kelvin_presets: presets, ..Default::default() };
    let rx1rm3 = meta("SONY", "DSC-RX1RM3");
    let sensor_wb = [2.2929688f32, 1.0, 1.8417969];
    let remaining_wb = [1.7126185f32, 1.0, 0.4980195];
    let analog_balance = std::array::from_fn(|i| f64::from(sensor_wb[i]) / f64::from(remaining_wb[i]));
    let balanced = ColorData { analog_balance: Some(analog_balance), ..Default::default() };
    let camera = lightcraft_raw::spectral::find(rx1rm3.make.as_deref(), "DSC-RX1RM3").unwrap();
    let expected = lightcraft_raw::spectral::as_shot_white_through(camera, &ColorData::default(), Some(sensor_wb)).unwrap();
    let scale = WbScaleOf::new(RawFormat::Arw, &balanced, Some(remaining_wb), &rx1rm3);
    let actual = scale.scale_white.unwrap();
    assert!((actual.x - expected.x).abs() < 1e-6 && (actual.y - expected.y).abs() < 1e-6, "{actual:?} vs {expected:?}");

    let cases = [
        (RawFormat::Arw, ColorData::default(), [2.5039f32, 1.0, 1.5078], meta("SONY", "ILCE-7M3")),
        // Downsized lossless ARWs already carry the shot balance, so their remaining gains are unit.
        (RawFormat::Arw, ColorData { analog_balance: Some([2.2, 1.0, 1.6]), ..Default::default() }, [1.0; 3], meta("SONY", "ILCE-7M4")),
        (RawFormat::Arw, balanced, remaining_wb, rx1rm3),
        (RawFormat::Arw, with_presets, g(2500.0, 1668.0), meta("SONY", "ILCA-99M2")),
        (RawFormat::Arw, ColorData::default(), [2.2, 1.0, 1.6], meta("SONY", "DSC-R1")),
        (RawFormat::Rw2, ColorData::default(), [2.0, 1.0, 1.4], meta("Panasonic", "DC-G9")),
        (RawFormat::Raf, ColorData::default(), [1.92, 1.0, 2.12], meta("FUJIFILM", "X-T4")),
    ];
    for (format, color, mul, meta) in cases {
        let own = lightcraft_raw::color::as_shot_white_of(&color, Some(mul));
        let source = WbScaleOf::new(format, &color, Some(mul), &meta);
        let t = lightcraft_raw::color::camera_transform_of(&color, own);
        let shown_by_a_dng_for = |process: lightcraft_develop::Process| {
            let dng = crate::camera_preview::dng_colour(&color, &source.dng_white(&color, own, process.version()), &t, None).unwrap();
            assert_eq!(dng.analog_balance, color.analog_balance);
            WbScaleOf::new(RawFormat::Dng, &dng, None, &meta).as_shot(lightcraft_raw::color::as_shot_white_of(&dng, None))
        };
        let shown = source.as_shot(own);
        assert_eq!(shown_by_a_dng_for(lightcraft_develop::Process::LATEST), shown, "{:?}", meta.model);
        // a photo converted with settings from before V55 keeps the reading they were made on
        let earlier = source.earlier_as_shot().unwrap_or(shown);
        assert_eq!(shown_by_a_dng_for(lightcraft_develop::Process::V41), earlier, "{:?} on V41", meta.model);
    }
}

/// A RAF whose preview pointer is in its header, then a large raw tail the reader must not need.
fn raf_with_embedded_jpeg(jpeg: &[u8], tail: usize) -> Vec<u8> {
    let head = 160;
    let mut f = vec![0u8; head];
    f.get_mut(..16).expect("head").copy_from_slice(b"FUJIFILMCCD-RAW ");
    f.get_mut(84..88).expect("jpeg offset").copy_from_slice(&(head as u32).to_be_bytes());
    f.get_mut(88..92).expect("jpeg length").copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
    f.extend_from_slice(jpeg);
    f.extend(std::iter::repeat_n(0x33u8, tail));
    f
}

/// A raw's preview is read from its header and its JPEG only. Every preview used to cost a
/// whole-file read, which on a 56 MB RAF over a network share is ten times the bytes and ten
/// times the wait (measured: 2.5 s local against 25.6 s over SMB, DSCF9492.RAF). The pixels the
/// quick path produces must equal the whole-file path's, exactly.
#[test]
fn preview_loading_reads_only_the_header_and_the_jpeg() {
    let (w, h) = (48u32, 32u32);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 13 % 251) as u8).collect();
    let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
    let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
    let file = raf_with_embedded_jpeg(&jpeg, 200_000);
    let dir = crate::tests_xmp::temp_dir("preview-window");
    let path = dir.join("dscf0001.raf");
    std::fs::write(&path, &file).unwrap();
    let path = path.to_string_lossy().into_owned();
    let max_edge = 512;

    let (header, window, read) = preview_window(&path, max_edge).expect("the file reads").expect("it has a preview");
    assert_eq!(header.len(), lightcraft_raw::PREVIEW_PREFIX, "the header prefix is bounded");
    assert!(read.header_path, "the header path is what answered");
    assert!(!read.planned, "a RAF pointer in the header needs no planner");
    assert_eq!(read.total, file.len() as u64);
    assert!(read.fraction() < 0.5, "the read is a fraction of the file: {read:?}");
    assert!(window.len() < file.len() / 2, "the raw tail must not be read: {} of {} bytes", window.len(), file.len());

    // The quick path and the whole-file path agree byte for byte.
    let quick = quick_image_srgb(&header, &window, read.adobe_rgb, max_edge).expect("the window holds a decodable preview");
    let whole = embedded_preview_srgb(&file, max_edge).expect("the whole file decodes too");
    assert_eq!((quick.width, quick.height), (whole.width, whole.height), "same preview size");
    assert_eq!(quick.data, whole.data, "byte for byte");

    // A file with no locatable preview declines (the caller then reads it whole), a missing file errors.
    let plain = dir.join("plain.jpg");
    std::fs::write(&plain, &jpeg).unwrap();
    assert!(preview_window(&plain.to_string_lossy(), max_edge).expect("a plain file reads").is_none());
    assert!(preview_window(&dir.join("nope.raf").to_string_lossy(), max_edge).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a fixture's IFD0 says about itself: the tag that makes `probe` call the file a raw, the
/// file's own orientation, and the EXIF colour space the container declares for its preview.
#[derive(Clone, Copy, Default)]
struct Fixture {
    dng: bool,
    sony: bool,
    orientation: Option<u16>,
    /// EXIF `ColorSpace` (0xA001): 1 = sRGB, 0xFFFF with an "R03" InteropIndex = Adobe RGB.
    color_space: Option<u16>,
}

/// A TIFF-family raw no header field points into: IFD0 is the JPEG-compressed preview strip (the
/// shape a DNG's `PreviewImage`, a CR2's or an ARW's preview takes), IFD1 a CFA "sensor" strip of
/// `tail` bytes. The writer puts each IFD's table after its own chunk, so a `strip` bigger than
/// the plan's bounded header puts IFD0 (and any orientation tag in it) out of that header's reach.
fn tiff_with_preview_strip(strip: &[u8], tail: usize, what: Fixture) -> Vec<u8> {
    tiff_with_preview_strips(strip, &[], tail, what)
}

/// [`tiff_with_preview_strip`] that also keeps the `smaller` JPEGs in sub-IFDs of IFD0, as an ARW keeps its
/// 1616 px preview beside the full-size one.
fn tiff_with_preview_strips(strip: &[u8], smaller: &[&[u8]], tail: usize, what: Fixture) -> Vec<u8> {
    use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let mut preview = IfdBuilder::new();
    if what.dng {
        preview.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    }
    if what.sony {
        preview.set(t::MAKE, Value::Ascii("SONY".into()));
    }
    if let Some(o) = what.orientation {
        preview.set(t::ORIENTATION, Value::Short(vec![o]));
    }
    if let Some(space) = what.color_space {
        let mut exif = IfdBuilder::new();
        exif.set(0xA001, Value::Short(vec![space]));
        if space == 0xFFFF {
            let mut interop = IfdBuilder::new();
            interop.set(0x0001, Value::Undefined(b"R03".to_vec()));
            exif.set_child(t::INTEROP_IFD, interop);
        }
        preview.set_child(t::EXIF_IFD, exif);
    }
    preview.set(t::COMPRESSION, Value::Short(vec![7]));
    preview.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::RGB]));
    preview.set(t::IMAGE_WIDTH, Value::Long(vec![48]));
    preview.set(t::IMAGE_LENGTH, Value::Long(vec![32]));
    preview.set_image(ImageData::Strips { rows_per_strip: 32, strips: vec![strip.to_vec()] });
    for jpeg in smaller {
        let mut sub = IfdBuilder::new();
        sub.set(t::COMPRESSION, Value::Short(vec![7]));
        sub.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::RGB]));
        sub.set(t::IMAGE_WIDTH, Value::Long(vec![48]));
        sub.set(t::IMAGE_LENGTH, Value::Long(vec![32]));
        sub.set_image(ImageData::Strips { rows_per_strip: 32, strips: vec![jpeg.to_vec()] });
        preview.add_sub_ifd(sub);
    }
    let mut raw = IfdBuilder::new();
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
    raw.set(t::IMAGE_WIDTH, Value::Long(vec![6000]));
    raw.set(t::IMAGE_LENGTH, Value::Long(vec![4000]));
    raw.set_image(ImageData::Strips { rows_per_strip: 4000, strips: vec![vec![0x33u8; tail]] });
    TiffWriter::default().write(&[preview, raw]).expect("the fixture writes")
}

/// A raw whose preview only its tags locate — a Canon CR3's JPEG track, a TIFF raw whose preview
/// tag sits past the prefix — is read in part too: `sparse::preview_plan` names the ranges
/// `embedded_preview` reads, so the preview strip is read and the sensor strip is not. The pixels
/// must equal the whole-file path's, exactly; a file the planner cannot describe must decline
/// rather than guess, so the caller keeps reading it whole.
#[test]
fn preview_loading_plans_the_ranges_it_needs() {
    let (w, h) = (48u32, 32u32);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 29 % 241) as u8).collect();
    let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
    let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
    let file = tiff_with_preview_strip(&jpeg, 400_000, Fixture { dng: true, ..Default::default() });
    let dir = crate::tests_xmp::temp_dir("preview-plan");
    let path = dir.join("preview.dng");
    std::fs::write(&path, &file).unwrap();
    let path = path.to_string_lossy().into_owned();
    let max_edge = 512;

    let (header, window, read) = preview_window(&path, max_edge).expect("the file reads").expect("the plan locates its preview");
    assert_eq!(header.len(), PLAN_PREFIX as usize, "the plan's header is bounded");
    assert!(read.planned, "the planner is what answered");
    assert!(read.header_path, "and it is still a bounded read");
    assert_eq!(read.total, file.len() as u64);
    assert!(read.fraction() < 0.5, "the read is a fraction of the file: {read:?} of {} bytes", file.len());
    assert!(window.len() < file.len() / 2, "the sensor strip must not be read: {} of {} bytes", window.len(), file.len());

    // The plan path and the whole-file path agree byte for byte.
    let quick = quick_image_srgb(&header, &window, read.adobe_rgb, max_edge).expect("the window holds a decodable preview");
    let whole = embedded_preview_srgb(&file, max_edge).expect("the whole file decodes too");
    assert_eq!((quick.width, quick.height), (whole.width, whole.height), "same preview size");
    assert_eq!(quick.data, whole.data, "byte for byte");

    // The same structure without the tag that makes it a raw: the planner declines, and the
    // caller's whole-file read is what answers (no guessing at what a file might hold).
    let not_a_raw = tiff_with_preview_strip(&jpeg, 400_000, Fixture::default());
    std::fs::write(&path, &not_a_raw).unwrap();
    assert!(preview_window(&path, max_edge).expect("the file reads").is_none(), "an unknown container falls back");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw that keeps several JPEGs is shown, on the plan route as on the whole-file path, from the smallest one that
/// covers the box (`embedded_preview_covering`). The plan route used to hand on the largest whatever the size: an
/// A7R VI ARW's 9984 × 6656 JPEG for a 512 px thumbnail instead of its 1616 × 1080 one.
#[test]
fn preview_loading_plans_the_smallest_covering_jpeg() {
    let jpeg = |w: u32, h: u32| {
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 31 % 247) as u8).collect();
        encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&rgb)), 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap()
    };
    let (big, small) = (jpeg(96, 64), jpeg(48, 32));
    assert!(big.len() > small.len(), "the full-size JPEG is the largest");
    let file = tiff_with_preview_strips(&big, &[&small], 400_000, Fixture { dng: true, ..Default::default() });
    let dir = crate::tests_xmp::temp_dir("preview-plan-covering");
    let path = dir.join("two-previews.dng");
    std::fs::write(&path, &file).unwrap();
    let path = path.to_string_lossy().into_owned();

    for (edge, want, which) in [(48, &small, "small"), (49, &big, "full-size"), (usize::MAX, &big, "full-size")] {
        let (header, window, read) = preview_window(&path, edge).expect("the file reads").expect("the plan locates its preview");
        assert!(read.planned, "the planner is what answered");
        assert!(&window == want, "a {edge} px box takes the {which} JPEG");
        let quick = quick_image_srgb(&header, &window, read.adobe_rgb, edge).expect("the window holds a decodable preview");
        let whole = embedded_preview_srgb(&file, edge).expect("the whole file decodes too");
        assert_eq!((quick.width, quick.height, quick.data), (whole.width, whole.height, whole.data), "{edge} px: the plan and the whole file agree");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file whose preview the quick path could not show the way the whole-file path does is left to
/// the whole file. Here the orientation tag sits in an IFD0 past the bounded header (its chunk is
/// bigger than that header) and the preview JPEG carries none of its own, so a window read would
/// come out unrotated where the whole-file path rotates it — the plan must decline instead of
/// handing on a wrong picture.
#[test]
fn preview_loading_declines_an_orientation_only_the_whole_file_shows() {
    let (w, h) = (48u32, 32u32);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 17 % 239) as u8).collect();
    let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
    let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
    // the strip (what the IFD's chunk covers) is padded past the plan's header, which is what puts
    // IFD0 out of its reach; `embedded_preview` trims back to the JPEG's end-of-image
    let mut strip = jpeg.clone();
    strip.extend(std::iter::repeat_n(0u8, PLAN_PREFIX as usize));
    let file = tiff_with_preview_strip(&strip, 400_000, Fixture { dng: true, orientation: Some(6), ..Default::default() });
    let dir = crate::tests_xmp::temp_dir("preview-plan-orientation");
    let path = dir.join("rotated.dng");
    std::fs::write(&path, &file).unwrap();
    let path = path.to_string_lossy().into_owned();

    assert_eq!(lightcraft_meta::extract(&file).orientation, Some(Orientation::from_exif(6)), "the fixture states an orientation");
    assert!(lightcraft_meta::extract(&file[..PLAN_PREFIX as usize]).orientation.is_none(), "which the bounded header cannot see");
    assert!(lightcraft_meta::extract(&jpeg).orientation.is_none(), "and the preview JPEG carries none of its own");
    assert!(preview_window(&path, usize::MAX).expect("the file reads").is_none(), "the whole-file path keeps it");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A container can declare what its preview JPEG is in, and the whole-file path applies that
/// declaration (`decode_raw_preview`). The planned path reads it too and the quick decode applies
/// it, so a container that declares Adobe RGB (a Sony α1's ARW) is read in part like any other and
/// shows the same pixels as the whole-file path (issue #1440; it used to be read whole) — and one
/// that declares sRGB (what most bodies write) keeps the fast path as before.
#[test]
fn preview_loading_applies_a_container_colour_space() {
    use lightcraft_raw::PreviewColorSpace;
    let (w, h) = (48u32, 32u32);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 23 % 233) as u8).collect();
    let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
    let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
    let dir = crate::tests_xmp::temp_dir("preview-plan-space");
    let path = dir.join("space.arw");
    let path = path.to_string_lossy().into_owned();

    let adobe = tiff_with_preview_strip(&jpeg, 400_000, Fixture { sony: true, color_space: Some(0xFFFF), ..Default::default() });
    assert_eq!(lightcraft_raw::embedded_preview_color_space(&adobe), Some(PreviewColorSpace::AdobeRgb), "the fixture declares Adobe RGB");
    std::fs::write(&path, &adobe).unwrap();
    let (header, window, read) = preview_window(&path, usize::MAX).expect("the file reads").expect("the plan answers for Adobe RGB too");
    assert!(read.planned && read.adobe_rgb, "{read:?}");
    assert!(read.fraction() < 0.5, "the sensor strip is not read: {read:?}");
    let quick = quick_image_srgb(&header, &window, read.adobe_rgb, 512).expect("the window decodes");
    let whole = embedded_preview_srgb(&adobe, 512).expect("the whole file decodes too");
    assert_eq!(quick.data, whole.data, "the space is applied as the whole-file path applies it");
    let plain = quick_image_srgb(&header, &window, false, 512).expect("the window decodes");
    assert_ne!(plain.data, whole.data, "and it changes the pixels (the fixture's colours are saturated enough)");

    let srgb = tiff_with_preview_strip(&jpeg, 400_000, Fixture { sony: true, color_space: Some(1), ..Default::default() });
    assert_eq!(lightcraft_raw::embedded_preview_color_space(&srgb), Some(PreviewColorSpace::Srgb), "the fixture declares sRGB");
    std::fs::write(&path, &srgb).unwrap();
    let (_, window, read) = preview_window(&path, usize::MAX).expect("the file reads").expect("sRGB is what the JPEG-only decode assumes");
    assert!(read.planned && !read.adobe_rgb, "the plan still answers");
    assert!(window.starts_with(&[0xff, 0xd8]), "and hands on the JPEG");
}

/// A JPEG with no date in its metadata (an export saved without it) takes the file's date, as
/// in Lightroom, instead of grouping under "Unknown Date"; a dated one keeps its capture time.
#[test]
fn undated_files_take_the_file_date() {
    let dir = std::env::temp_dir().join(format!("lightcraft-undated-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rgb = vec![128u8; 16 * 16 * 3];
    let img = EncodeImage::new(16, 16, 3, Samples::U8(&rgb));
    let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
    let path = dir.join("export.jpg");
    std::fs::write(&path, &jpeg).unwrap();
    let path = path.to_string_lossy().to_string();
    // The case reported in issue #2284: a JPEG that went through a messenger keeps no capture
    // date, only a modification time, here 2026-10-18 20:15:11 in UTC-5. Pinning it also dates
    // the file in the other half of the year from "now", so a zone with summer time is read at
    // the right instant and not at today's offset.
    let shot = lightcraft_meta::DateTime::parse_iso("2026-10-19T01:15:11Z").unwrap().unix_seconds();
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::try_from(shot).unwrap());
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(when).unwrap();
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(mtime as i64, shot, "the file date is the one the test set");
    let want = crate::import::local_civil(mtime as i64);
    let (_, probe) = fs_hooks();
    let info = probe(&path).unwrap();
    assert_eq!(info.captured, None, "the file itself has no date");
    assert_eq!(info.file_modified.as_deref(), Some(want.as_str()));
    let mut s = crate::Session::new().with_fs();
    let r = crate::import::import(&mut s, &[path], crate::import::ImportMode::Add).unwrap();
    let id = lightcraft_catalog::PhotoId(r.imported[0]);
    assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), Some(want.as_str()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The probe opens the file once and says the same thing as before about one that can't be read:
/// its path, then the system's words (a missing file, a folder).
#[test]
fn a_probe_of_a_file_that_cannot_be_read_names_the_path_and_the_cause() {
    let dir = std::env::temp_dir().join(format!("lightcraft-probe-errors-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (_, probe) = fs_hooks();
    for path in [dir.join("no-such-file.jpg"), dir.clone()] {
        let path = path.to_string_lossy().to_string();
        let e = probe(&path).unwrap_err();
        // a folder is refused as "not a regular file" before any read, so only the path and a cause are pinned
        assert!(e.starts_with(&format!("{path}: ")), "{e}");
    }
    // the system's own words for it, whatever the platform says
    let missing = dir.join("no-such-file.jpg");
    let want = std::fs::read(&missing).unwrap_err().to_string();
    let got = probe(&missing.to_string_lossy()).unwrap_err();
    assert_eq!(got.strip_prefix(&format!("{}: ", missing.to_string_lossy())), Some(want.as_str()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #367: probes read headers, not pixels, and report what the decode-based probe did:
/// oriented dimensions (EXIF orientation 6 swaps them), metadata, the error for a truncated
/// file or one that isn't an image.
#[test]
fn image_probe_reads_headers_like_the_decode_did() {
    let (w, h) = (300u32, 200u32);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect();
    let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
    for o in [None, Some(1), Some(6), Some(3), Some(8)] {
        let exif = o.map(lightcraft_codecs::exif::minimal_exif);
        let meta = EncodeMeta { exif: exif.as_deref(), ..Default::default() };
        let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &meta).unwrap();
        let png = lightcraft_codecs::encode_png(&img, &meta).unwrap();
        for (name, bytes) in [("a.jpg", &jpeg), ("a.png", &png)] {
            let p = probe_bytes(name, bytes).unwrap();
            // what the probe computed from a decode before
            let d = lightcraft_codecs::decode(bytes, lightcraft_codecs::DecodeOptions::fit(64, 64)).unwrap();
            let swap = Orientation::from_exif(d.orientation).swaps_axes();
            let want = if swap { (d.source_height, d.source_width) } else { (d.source_width, d.source_height) };
            assert_eq!((p.width, p.height), want, "{name} {o:?}");
            assert_eq!((p.width, p.height), if matches!(o, Some(6 | 8)) { (h, w) } else { (w, h) }, "{name} {o:?}");
            assert_eq!(p.kind, MediaKind::Image);
            assert_eq!(p.format, if name == "a.jpg" { "JPEG" } else { "PNG" });
            assert_eq!(p.file_size, bytes.len() as u64);
            assert!(p.content_hash.is_some());
            assert!(probe_bytes(name, &bytes[..bytes.len() / 2]).is_err(), "{name}: truncated file accepted");
        }
    }
    assert!(probe_bytes("x.jpg", b"not an image").is_err());
}

/// Issue #1212: a transparent PNG develops on white (what renders, previews, exports and contact sheets
/// start from), not on the black its transparent pixels store.
#[test]
fn transparent_png_develops_on_white() {
    let rgba = [200, 40, 40, 255, 0, 0, 0, 0];
    let png = lightcraft_codecs::encode_png(&EncodeImage::new(2, 1, 4, Samples::U8(&rgba)), &EncodeMeta::default()).unwrap();
    let (img, _) = load_bytes(&png, 64).unwrap();
    assert!(img.get(0, 0)[0] > 0.3 && img.get(0, 0)[1] < 0.1, "{:?}", img.get(0, 0));
    assert!(img.get(1, 0).iter().all(|&c| (c - 1.0).abs() < 1e-4), "{:?}", img.get(1, 0));
}

/// Issue #548: a small preview bins the mosaic by 8; specular points that clip a single green sample
/// of a block on a grey surface must not become green speckles (the block's green used to take the
/// clip level, which highlight reconstruction then kept).
#[test]
fn coarse_binning_keeps_specular_points_neutral() {
    let (w, h) = (256usize, 192usize);
    // grey after the file's white balance (as-shot neutral 0.5 : 1 : 0.7), brighter to the right
    let neutral = [0.5f32, 1.0, 0.7];
    let cfa = lightcraft_raw::Cfa::bayer("RGGB").unwrap();
    let mut data: Vec<u16> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let v = (0.3 + 0.2 * x as f32 / w as f32) * neutral[cfa.color_at(x, y).min(2) as usize];
            (256.0 + v * (16000.0 - 256.0)).round() as u16
        })
        .collect();
    // one clipped green sample (RGGB: even row, odd column) in every other 8 × 8 block
    for by in 0..h / 8 {
        for bx in (by % 2..w / 8).step_by(2) {
            data[(by * 8 + 4) * w + bx * 8 + 5] = 16000;
        }
    }
    let bytes = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default());
    let raw = lightcraft_raw::decode(&bytes).unwrap();
    assert_eq!(bin_factor(&raw, 32), Some(8));
    let (img, _) = load_bytes(&bytes, 32).unwrap();
    assert_eq!((img.width, img.height), (32, 24));
    let worst = img.data.iter().map(|p| p[1] / ((p[0] + p[2]) / 2.0).max(1e-6)).fold(0.0f32, f32::max);
    assert!(worst < 1.12, "green speckles: green {worst:.2}× the other channels");
}

/// An import that adds files where they are describes a raw from its headers: the same as
/// reading all of it, but without a content hash; a file too small to gain is read whole.
#[test]
fn header_probe_describes_a_raw_as_reading_all_of_it_does() {
    let dir = crate::tests_xmp::temp_dir("header-probe");
    let (w, h) = (2000usize, 1500usize);
    let mut x = 0x9e37_79b9u32;
    let data: Vec<u16> = (0..w * h)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            256 + (x % 15000) as u16
        })
        .collect();
    let meta = lightcraft_meta::Metadata {
        make: Some("Example".into()),
        model: Some("Camera".into()),
        keywords: vec!["Travel".into()],
        ..Default::default()
    };
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
    let bytes = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, Some(xmp), meta);
    assert!(bytes.len() as u64 > PARTIAL_MIN, "{} bytes", bytes.len());
    let big = dir.join("big.dng");
    std::fs::write(&big, &bytes).unwrap();
    let big = big.to_string_lossy();
    assert!(probe_partial(&big).unwrap().is_some(), "described from its headers");
    let partial = fs_header_probe()(&big).unwrap();
    let whole = probe_file(&big).unwrap();
    assert!(whole.content_hash.is_some() && partial.content_hash.is_none());
    assert!(partial.sparse_header && !whole.sparse_header);
    assert!(partial.file_modified.is_some(), "the file's date, as a whole read gives it");
    assert!(partial.file_modified_stamp.is_some());
    assert_eq!(partial.file_modified_stamp, whole.file_modified_stamp);
    assert_eq!(format!("{partial:?}"), format!("{:?}", ProbeInfo { content_hash: None, sparse_header: true, ..whole }));
    assert_eq!(partial.meta.camera, "Example Camera");
    assert!(partial.xmp.is_some_and(|x| x.contains("Rating")));
    let small = dir.join("small.dng");
    std::fs::write(&small, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let small = small.to_string_lossy();
    assert!(probe_partial(&small).unwrap().is_none());
    let fallback = fs_header_probe()(&small).unwrap();
    assert!(fallback.content_hash.is_some() && !fallback.sparse_header, "read whole, hashed");
    assert!(fs_header_probe()(&dir.join("gone.dng").to_string_lossy()).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// The header probe opens a photo as the whole probe does (#3703): a FIFO in a photo's place is
/// refused, not waited on for a writer that never comes, and so is a folder.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn the_header_probe_refuses_a_fifo_or_a_folder_without_waiting() {
    let dir = std::env::temp_dir().join(format!("lc-header-probe-fifo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fifo = dir.join("pipe.dng");
    // (no unsafe code in this crate: the coreutils tool makes the FIFO)
    if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
        let _ = std::fs::remove_dir_all(&dir);
        lightcraft_testkit::skip!(System, "no mkfifo");
        return;
    }
    let paths = [fifo.to_string_lossy().to_string(), dir.to_string_lossy().to_string()];
    // (on a thread: a probe that waits for a writer fails the test instead of hanging it)
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(paths.map(|p| (probe_partial(&p).ok().flatten().is_some(), fs_header_probe()(&p))));
    });
    let results = rx.recv_timeout(std::time::Duration::from_secs(20)).expect("the probe waited for a writer");
    for (described, probed) in results {
        assert!(!described, "not described from its headers");
        assert!(probed.is_err_and(|e| e.contains("not a regular file")), "refused");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A neutral scene (`level` white balanced, at sub-pixel positions) as `tests_xmp::synthetic_dng_of`'s RGGB DNG
/// (as-shot neutral 0.5 : 1 : 0.7) records it: through a lens (each pixel the mean of its area, then a binomial
/// blur of about a pixel), divided by the white balance, clipped at the white level.
fn photographed_dng(w: usize, h: usize, level: impl Fn(f32, f32) -> f32) -> Vec<u8> {
    let wb = [2.0, 1.0, 1.0 / 0.7];
    let cfa = lightcraft_raw::Cfa::bayer("RGGB").unwrap();
    let area: Vec<f32> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            (0..16).map(|k| level(x + ((k % 4) as f32 + 0.5) / 4.0, y + ((k / 4) as f32 + 0.5) / 4.0)).sum::<f32>() / 16.0
        })
        .collect();
    let blur = |v: &[f32], dx: isize, dy: isize| -> Vec<f32> {
        (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as isize, (i / w) as isize);
                let at = |k: isize| v[(y + k * dy).clamp(0, h as isize - 1) as usize * w + (x + k * dx).clamp(0, w as isize - 1) as usize];
                (at(-2) + 4.0 * at(-1) + 6.0 * at(0) + 4.0 * at(1) + at(2)) / 16.0
            })
            .collect()
    };
    let light = blur(&blur(&area, 1, 0), 0, 1);
    let data = (0..w * h)
        .map(|i| {
            let v = (light[i] / wb[cfa.color_at(i % w, i / w) as usize]).min(1.0);
            (256.0 + v * (16000.0 - 256.0)).round() as u16
        })
        .collect();
    crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default())
}

/// Issue #1328: full-size decodes (exports, 1:1) of neutral specular points of 1 to 3 px on a dark neutral
/// surface, bright enough to clip green (the brightest every channel). The pixels around them must come out
/// nearly neutral: every channel within 0.4 to 1.6 of the pixel's mean. Demosaiced before white balance, red beside a point
/// fell to zero (green and cyan rims: 153 of these 549 pixels had a channel below half the mean, most at zero).
/// Now the lowest is one channel at 0.498, a pixel the clip mask has rebuilt beside a 3 px point.
#[test]
fn full_size_specular_points_have_no_coloured_rims() {
    let (w, h) = (96usize, 72usize);
    let mut points = Vec::new();
    for (i, level) in [2.0f32, 4.0, 8.0].into_iter().enumerate() {
        for (j, size) in [1.0f32, 2.0, 3.0].into_iter().enumerate() {
            for k in 0..2 {
                points.push((8.0 + j as f32 * 30.0 + k as f32 * 12.6, 9.0 + i as f32 * 22.0 + k as f32 * 7.3, size, level));
            }
        }
    }
    let lit = |x: f32, y: f32| points.iter().find(|&&(px, py, s, _)| (px..px + s).contains(&x) && (py..py + s).contains(&y)).map(|p| p.3);
    let bytes = photographed_dng(w, h, |x, y| lit(x, y).unwrap_or(0.04));
    let (img, _) = load_bytes(&bytes, 4096).unwrap();
    assert_eq!((img.width, img.height), (w, h), "a full-size decode");
    // within 2 px of a point, and not on it
    let rim = |x: usize, y: usize| {
        let (fx, fy) = (x as f32, y as f32);
        let near = points.iter().any(|&(px, py, s, _)| fx + 3.0 > px && fx < px + s + 2.0 && fy + 3.0 > py && fy < py + s + 2.0);
        near && (-1..=1).all(|d| lit(fx + 0.5 + d as f32, fy + 0.5).is_none() && lit(fx + 0.5, fy + 0.5 + d as f32).is_none())
    };
    let coloured = |p: [f32; 3]| {
        let mean = (p[0] + p[1] + p[2]) / 3.0;
        p.iter().any(|&v| v < 0.4 * mean || v > 1.6 * mean)
    };
    assert!(coloured([1.0, 3.0, 1.0]), "a strongly green rim must fail the neutrality check");
    let (mut n, mut bad) = (0, Vec::new());
    for y in 0..h {
        for x in 0..w {
            if !rim(x, y) {
                continue;
            }
            n += 1;
            let p = img.get(x, y);
            if coloured(p) {
                bad.push((x, y, p));
            }
        }
    }
    assert!(n > 300, "{n} rim pixels");
    assert!(bad.is_empty(), "{} of {n} rim pixels coloured, e.g. {:?}", bad.len(), &bad[..bad.len().min(4)]);
}

/// Issue #1328: full-size decodes of sharp neutral white-on-dark edges (straight, diagonal, round, a 1 px line),
/// nothing clipped, stay nearly neutral along the edges. Demosaiced before white balance they had yellow,
/// green, cyan and magenta outlines.
#[test]
fn full_size_sharp_neutral_edges_stay_neutral() {
    let (w, h) = (96usize, 80usize);
    let (dark, bright) = (0.03f32, 0.85f32);
    let shape = |x: f32, y: f32| {
        let disc = (x - 70.0).powi(2) + (y - 24.0).powi(2) < 13.5f32.powi(2);
        let bar = (10.0..30.0).contains(&x) && (8.0..40.0).contains(&y);
        let slant = y > 46.0 && x * 0.6 + y > 70.0 && x < 60.0;
        disc || bar || slant || ((80.0..81.0).contains(&x) && y > 46.0)
    };
    let bytes = photographed_dng(w, h, |x, y| if shape(x, y) { bright } else { dark });
    let (img, _) = load_bytes(&bytes, 4096).unwrap();
    assert_eq!((img.width, img.height), (w, h), "a full-size decode");
    let inside = |x: usize, y: usize| shape(x as f32 + 0.5, y as f32 + 0.5);
    let (mut n, mut worst, mut sum) = (0, 0f32, 0f32);
    for y in 2..h - 2 {
        for x in 2..w - 2 {
            if !(x - 1..=x + 1).any(|xx| (y - 1..=y + 1).any(|yy| inside(xx, yy) != inside(x, y))) {
                continue;
            }
            let p = img.get(x, y);
            // the colour model renders the white-balanced neutral [1, 1, 1] at about 1
            let spread = (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) / (bright - dark);
            worst = worst.max(spread);
            sum += spread;
            n += 1;
        }
    }
    let mean = sum / n as f32;
    assert!(n > 600, "{n} edge pixels");
    assert!(mean < 0.03 && worst < 0.2, "edge colour spread mean {mean:.3}, worst {worst:.3} of the edge's contrast");
}

/// Review of #1328: full-size decodes of dark twigs and wires against a clipped sky keep the level their own
/// samples measured. With every colour within 2 px of a clipped sample taken as clipped, the pixel's own measured
/// channel included, the lines' pixels were rebuilt as the brightest neutral (a 0.1 green became 1.77, rendered
/// white).
#[test]
fn full_size_dark_lines_against_a_clipped_sky_keep_their_level() {
    let (w, h) = (96usize, 72usize);
    let dark = |x: f32, y: f32| {
        (20.0..23.0).contains(&x)
            || (30.0..34.0).contains(&y)
            || ((x - y * 0.5 - 50.0).abs() < 3.0 && y < 60.0)
            || (x - 78.0).powi(2) + (y - 56.0).powi(2) < 25.0
    };
    let level = |x: f32, y: f32| if dark(x, y) { 0.05 } else { 3.0 };
    let bytes = photographed_dng(w, h, level);
    let (img, _) = load_bytes(&bytes, 4096).unwrap();
    assert_eq!((img.width, img.height), (w, h), "a full-size decode");
    // the level the lens let through, from the scene itself (as `photographed_dng` blurs it)
    let lit = |x: usize, y: usize| {
        let k = [1.0f32, 4.0, 6.0, 4.0, 1.0];
        let mut s = 0.0;
        for (j, ky) in k.iter().enumerate() {
            for (i, kx) in k.iter().enumerate() {
                let (sx, sy) = ((x + i).saturating_sub(2).min(w - 1), (y + j).saturating_sub(2).min(h - 1));
                s +=
                    kx * ky * (0..16).map(|q| level(sx as f32 + ((q % 4) as f32 + 0.5) / 4.0, sy as f32 + ((q / 4) as f32 + 0.5) / 4.0)).sum::<f32>()
                        / 16.0;
            }
        }
        s / 256.0
    };
    let (mut n, mut lifted) = (0, Vec::new());
    for y in 3..h - 3 {
        for x in 3..w - 3 {
            let l = lit(x, y);
            if l > 0.5 {
                continue;
            }
            n += 1;
            let p = img.get(x, y);
            let mean = (p[0] + p[1] + p[2]) / 3.0;
            if mean > 2.0 * l + 0.05 {
                lifted.push((x, y, l, p));
            }
        }
    }
    assert!(n > 400, "{n} line pixels");
    assert!(lifted.is_empty(), "{} of {n} dark pixels lifted, e.g. {:?}", lifted.len(), &lifted[..lifted.len().min(3)]);
}

/// Issue #1328: full-size decodes of large clipped areas (a lamp, a patch of sky: every channel clipped) on bright
/// and on dark neutral surfaces. The pixels around them must stay neutral. The channels interpolated from clipped
/// samples are only lower bounds; told as clipped by value alone, they kept the clipped samples' colour
/// difference (magenta rims), and demosaiced before white balance they fell below zero.
#[test]
fn full_size_clipped_areas_have_no_coloured_rims() {
    let (w, h) = (96usize, 72usize);
    let lamp = |x: f32, y: f32| (x - 30.0).powi(2) + (y - 36.0).powi(2) < 14.0f32.powi(2) || ((62.0..80.0).contains(&x) && (20.0..52.0).contains(&y));
    let bytes = photographed_dng(w, h, |x, y| {
        if lamp(x, y) {
            6.0
        } else if x < 48.0 {
            0.7
        } else {
            0.05
        }
    });
    let (img, _) = load_bytes(&bytes, 4096).unwrap();
    assert_eq!((img.width, img.height), (w, h), "a full-size decode");
    let inside = |x: usize, y: usize| lamp(x as f32 + 0.5, y as f32 + 0.5);
    let (mut n, mut worst, mut sum) = (0, 0f32, 0f32);
    for y in 2..h - 2 {
        for x in 2..w - 2 {
            if inside(x, y)
                || !(x.saturating_sub(3)..=(x + 3).min(w - 1)).any(|xx| (y.saturating_sub(3)..=(y + 3).min(h - 1)).any(|yy| inside(xx, yy)))
            {
                continue;
            }
            let p = img.get(x, y);
            let mean = (p[0] + p[1] + p[2]) / 3.0;
            let spread = (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) / mean.max(1e-3);
            worst = worst.max(spread);
            sum += spread;
            n += 1;
        }
    }
    let mean = sum / n as f32;
    assert!(n > 600, "{n} rim pixels");
    // (main: mean 0.45, worst 1.8; the white-balanced demosaic without the clip mask: mean 0.22, worst 1.3)
    assert!(mean < 0.05 && worst < 0.8, "colour spread around the clipped area mean {mean:.3}, worst {worst:.3} of the pixel's mean");
}

/// The wrappers used by the full-size path agree with each other (covers the non-`take` APIs).
#[test]
fn develop_balanced_wrappers_agree() {
    let bytes = photographed_dng(32, 24, |x, y| if (x - 16.0).powi(2) + (y - 12.0).powi(2) < 36.0 { 0.85 } else { 0.04 });
    let mut raw = lightcraft_raw::decode(&bytes).unwrap();
    let wb = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw)).wb;
    let plain = raw.develop_balanced(lightcraft_raw::Method::Ahd, wb).unwrap();
    let (masked, mask) = raw.develop_balanced_masked(lightcraft_raw::Method::Ahd, wb, super::HIGHLIGHT_CLIP).unwrap();
    let (taken, taken_mask) = raw.take_develop_balanced_masked(lightcraft_raw::Method::Ahd, wb, super::HIGHLIGHT_CLIP).unwrap();
    assert_eq!(plain.data, masked.data);
    assert_eq!(masked.data, taken.data);
    assert_eq!(mask, taken_mask);
}

#[test]
fn cached_denoise_uses_the_same_white_balance_profile_and_orientation_as_plain_raw() {
    use lightcraft_denoise::product;
    use lightcraft_raw::{DngWriteOptions, Method, Orientation, profile::HsvTable, write_dng};
    let dir = crate::tests_xmp::temp_dir("denoise-color-finish");
    let fixture = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&fixture).unwrap();
    raw.orientation = Orientation::Rotate90;
    raw.color.baseline_exposure = 0.5;
    raw.color.profile.look_table =
        Some(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[23.0, 0.65, 0.8]; 2], srgb_value: false });
    let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
    let mut decoded = lightcraft_raw::decode(&bytes).unwrap();
    assert!(decoded.color.profile.look_table.is_some());
    // A cache containing the ordinary demosaic (of the mosaic white balanced as shot) must undergo the identical
    // downstream finish.
    let (_, tr, _) = crate::camera_preview::starting_colour(&mut decoded, &bytes, None, None);
    let (camera_rgb, _) = decoded.take_develop_balanced_masked(Method::Ahd, tr.wb, super::HIGHLIGHT_CLIP).unwrap();
    let key = "synthetic-color-finish";
    let path = dir.join("same.lcdn");
    product::write(&path, &camera_rgb, key).unwrap();
    let spec = DenoiseSpec { product: path, key: key.into(), make: None };
    let (ordinary, _) = load_bytes(&bytes, 2048).unwrap();
    let (plain, cached, _) = load_vec_pair(bytes, 2048, &spec, Default::default()).unwrap();
    assert_eq!(plain.data, ordinary.data, "requesting a twin must not change the ordinary path");
    let cached = cached.unwrap();
    assert_eq!((plain.width, plain.height), (24, 32));
    assert_eq!((cached.width, cached.height), (plain.width, plain.height));
    let worst = plain.data.iter().zip(&cached.data).flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs())).fold(0.0f32, f32::max);
    assert!(worst < 0.002, "color finish differs beyond cache half-float rounding: {worst}");
    let _ = std::fs::remove_dir_all(dir);
}

/// An X-Trans product is demosaiced like the plain picture, so the mask of the clipped photosites describes it too:
/// highlights are rebuilt as in the plain picture, also where a channel was only interpolated from a clipped sample and
/// its value alone does not show it.
#[test]
fn unbinned_denoised_x_trans_twin_rebuilds_highlights_with_the_sensors_mask() {
    use lightcraft_denoise::product;
    use lightcraft_raw::{Cfa, Method, decode};
    let (w, h) = (48usize, 48usize);
    let cfa = Cfa::xtrans();
    // a bright area whose greens are clipped, in mid tones
    let bright = |x: usize, y: usize| (18..30).contains(&x) && (18..30).contains(&y);
    let level = |i: usize| match (bright(i % w, i / w), cfa.color_at(i % w, i / w)) {
        (true, 1) => 16000,
        (true, _) => 11000,
        (false, _) => 5000,
    };
    let bytes = crate::tests_xmp::synthetic_dng_of(w, h, "X-Trans", (0..w * h).map(level).collect(), None, Default::default());
    let mut raw = decode(&bytes).unwrap();
    let (_, tr, _) = crate::camera_preview::starting_colour(&mut raw, &bytes, None, None);
    let (camera_rgb, mask) = raw.take_develop_balanced_masked(Method::Ahd, tr.wb, super::HIGHLIGHT_CLIP).unwrap();
    let mask = mask.expect("the clipped photosites must produce a sensor mask");
    let dir = crate::tests_xmp::temp_dir("denoise-xtrans-twin-mask");
    let key = "xtrans-clipped";
    let path = dir.join("twin.lcdn");
    product::write(&path, &camera_rgb, key).unwrap();
    let spec = DenoiseSpec { product: path, key: key.into(), make: None };
    let (plain, twin, _) = load_vec_pair(bytes, 2048, &spec, Default::default()).unwrap();
    let twin = twin.expect("denoised twin");
    let apart = |a: &[f32; 3], b: &[f32; 3]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    // where green reads as clipped, and where only the mask tells that it was interpolated from clipped samples (at
    // a red or blue photosite: only greens are clipped)
    let (mut inside, mut beside) = (0, 0);
    for (i, (p, t)) in plain.data.iter().zip(&twin.data).enumerate() {
        assert!(apart(p, t) < 0.01, "({}, {}): {p:?} in the plain picture, {t:?} in the denoised one", i % w, i / w);
        let green = camera_rgb.data[i][1];
        inside += usize::from(green >= super::HIGHLIGHT_CLIP);
        beside += usize::from(cfa.color_at(i % w, i / w) != 1 && mask[i] != 0 && green < super::HIGHLIGHT_CLIP);
    }
    assert!(inside > 0 && beside > 0, "{inside} clipped, {beside} interpolated beside them");
    let _ = std::fs::remove_dir_all(dir);
}

/// Production highlight protection writes a uniform RGB cell (the same value at every photosite of
/// a clipped Bayer cell). The ordinary demosaic's directional mask must not reach that twin: it
/// would preserve different channels at different sensor positions and put a Bayer pattern into
/// the uniform cell. Value-based reconstruction leaves the below-threshold cell unchanged.
#[test]
fn unbinned_denoised_twin_keeps_a_cell_protected_highlight() {
    use lightcraft_denoise::product;
    use lightcraft_raw::{Method, decode};
    let (w, h) = (16usize, 16usize);
    // Mid tones, plus one RGGB cell whose blue photosite is at the white level (clipped).
    let mut data: Vec<u16> = vec![2000; w * h];
    let (cx, cy) = (4usize, 4usize); // R at (4,4), G (5,4), G (4,5), B (5,5)
    data[(cy + 1) * w + (cx + 1)] = 16000;
    let bytes = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default());
    let mut raw = decode(&bytes).unwrap();
    let (_, tr, _) = crate::camera_preview::starting_colour(&mut raw, &bytes, None, None);
    let (mut camera_rgb, mask) = raw.take_develop_balanced_masked(Method::Ahd, tr.wb, super::HIGHLIGHT_CLIP).unwrap();
    assert!(mask.is_some(), "the clipped photosite must produce a sensor mask");
    // Production cell protection: the same RGB at all four positions of the cell.
    let protected = [0.20, 0.60, 0.20];
    for dy in 0..2 {
        for dx in 0..2 {
            camera_rgb.data[(cy + dy) * w + (cx + dx)] = protected;
        }
    }
    let dir = crate::tests_xmp::temp_dir("denoise-twin-mask");
    let key = "cell-protected";
    let path = dir.join("twin.lcdn");
    product::write(&path, &camera_rgb, key).unwrap();
    let spec = DenoiseSpec { product: path, key: key.into(), make: None };
    let (_, twin, _) = load_vec_pair(bytes, 2048, &spec, Default::default()).unwrap();
    let twin = twin.expect("denoised twin");
    let mut cell = Vec::new();
    for dy in 0..2 {
        for dx in 0..2 {
            cell.push(twin.data[(cy + dy) * w + (cx + dx)]);
        }
    }
    let spread = (0..3)
        .map(|c| {
            let vs: Vec<f32> = cell.iter().map(|p| p[c]).collect();
            vs.iter().cloned().fold(f32::NEG_INFINITY, f32::max) - vs.iter().cloned().fold(f32::INFINITY, f32::min)
        })
        .fold(0.0f32, f32::max);
    assert!(spread < 0.02, "Bayer pattern in a uniform protected cell: {cell:?} spread {spread}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Luminance (from linear RGB) minus its 9 × 9 local mean: tone differences between a render and a camera JPEG
/// mostly cancel, edges remain.
fn detail(w: usize, h: usize, lum: impl Fn(usize, usize) -> f32) -> Vec<f32> {
    let l: Vec<f32> = (0..w * h).map(|i| lum(i % w, i / w)).collect();
    let mut out = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            let (x0, x1, y0, y1) = (x.saturating_sub(4), (x + 5).min(w), y.saturating_sub(4), (y + 5).min(h));
            let m = (y0..y1).flat_map(|yy| (x0..x1).map(move |xx| (xx, yy))).map(|(xx, yy)| l[yy * w + xx]).sum::<f32>();
            out[y * w + x] = l[y * w + x] - m / ((x1 - x0) * (y1 - y0)) as f32;
        }
    }
    out
}

/// The integer shift (within ±`r` px) of the `p × p` patch of `a` at `(x, y)` that best matches `b`, with its
/// normalised cross-correlation, or `None` when the patch has too little detail to tell.
fn patch_shift(a: &[f32], b: &[f32], w: usize, (x, y): (usize, usize), p: usize, r: i64) -> Option<((i64, i64), f32)> {
    let pa: Vec<f32> = (0..p * p).map(|i| a[(y + i / p) * w + x + i % p]).collect();
    let na = pa.iter().map(|v| v * v).sum::<f32>().sqrt();
    if na < 1e-3 * p as f32 {
        return None;
    }
    let mut best = (f32::MIN, (0, 0));
    for dy in -r..=r {
        for dx in -r..=r {
            let (bx, by) = (x as i64 + dx, y as i64 + dy);
            let (mut dot, mut nb) = (0.0f32, 0.0f32);
            for i in 0..p {
                for j in 0..p {
                    let v = b[(by as usize + i) * w + bx as usize + j];
                    dot += pa[i * p + j] * v;
                    nb += v * v;
                }
            }
            let c = dot / (na * nb.sqrt()).max(1e-12);
            if c > best.0 {
                best = (c, (dx, dy));
            }
        }
    }
    Some((best.1, best.0))
}

#[test]
fn corpus_a7cr_warp_keeps_coordinates_after_orientation_and_resizing() {
    use lightcraft_geom::{Orientation, Point};
    use lightcraft_pipeline::optics::Warp;
    let root = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"));
    for name in ["arw-sony-a7cr-compressed.arw", "arw-sony-a7cr-lossless-l.arw"] {
        let Ok(mut bytes) = std::fs::read(root.join("raw").join(name)) else { continue };
        let off = lightcraft_raw::probe_info(&bytes).unwrap();
        assert!(embedded_lens(&off).is_none());
        let tiff = craft_tiff::Tiff::parse(&bytes).unwrap();
        let at = tiff.find(0x7036).unwrap().offset as usize;
        let mut enabled = Vec::new();
        tiff.order.put_u16(&mut enabled, 17);
        bytes[at..at + 2].copy_from_slice(&enabled);
        let mut raw = lightcraft_raw::probe_info(&bytes).unwrap();
        raw.orientation = Orientation::Normal;
        let mut settings = lightcraft_develop::DevelopSettings::default();
        settings.optics.lens_profile = true;
        let base_lens = embedded_lens(&raw).unwrap();
        let base = Warp::from_settings(9504.0, 6336.0, &settings, Some(&base_lens));
        for orientation in 1..=8 {
            let o = Orientation::from_exif(orientation);
            raw.orientation = o;
            let lens = embedded_lens(&raw).unwrap();
            for edge in [1200.0, 2560.0, 9504.0] {
                let scale = edge / 9504.0;
                let (w, h) = if o.swaps_axes() { (6336.0 * scale, edge) } else { (edge, 6336.0 * scale) };
                let oriented = Warp::from_settings(w, h, &settings, Some(&lens));
                for (x, y) in [(0.05, 0.1), (0.5, 0.5), (0.9, 0.8)] {
                    let point = Point::new(x * 9504.0, y * 6336.0);
                    let source = base.corrected_to_source(point, 1);
                    let (px, py) = o.map(point.x, point.y, 9504.0, 6336.0);
                    let (sx, sy) = o.map(source.x, source.y, 9504.0, 6336.0);
                    let got = oriented.corrected_to_source(Point::new(px * scale, py * scale), 1);
                    assert!((got.x - sx * scale).hypot(got.y - sy * scale) < 1e-8, "{name} orientation {orientation} edge {edge}");
                }
            }
        }
    }
}

/// Issue #256: public Panasonic / Leica raws (skipped without the corpus) are corrected for distortion the way the
/// camera corrected its own JPEG (tag 0x0119): at the corners of the frame, the render with "Enable Profile
/// Corrections" lines up with the embedded JPEG within 2 px at 640 px, while the uncorrected render of the wide
/// lenses is far off. A file shot with the camera's correction off (DMC-GH1) carries no correction.
#[test]
fn corpus_rw2_distortion_matches_the_camera_jpeg() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    let Ok(gh1) = std::fs::read(dir.join("rw2-panasonic-gh1.rw2")) else {
        lightcraft_testkit::skip!(Corpus, "{} absent", dir.display());
        return;
    };
    assert_eq!(probe_bytes("gh1.rw2", &gh1).unwrap().embedded_lens, None, "correction off: nothing to apply");
    assert_eq!(load_bytes(&gh1, 320).unwrap().1.lens, None);

    // (file, how far off (px) the uncorrected corners are at the least, if they match within ±R at all)
    let files = [
        ("rw2-panasonic-fz1000m2-4x3.rw2", 8), // 9.1 mm, ~13 % at the corners
        ("rwl-leica-dlux7.rwl", 8),            // 10.9 mm, ~13 %
        ("rw2-panasonic-gx80.rw2", 8),         // 14 mm, ~8 %
        ("rw2-panasonic-gh6.rw2", 3),          // 20 mm, ~1.6 %
        ("rw2-panasonic-s9.rw2", 3),           // 45 mm, 3 % zoom after the correction
        ("rw2-panasonic-g9.rw2", 0),           // 40 mm, ~0.5 %
    ];
    const EDGE: usize = 640;
    const P: usize = 64;
    const R: i64 = 12;
    for (name, off_at_least) in files {
        let bytes = std::fs::read(dir.join(name)).unwrap();
        let probed = probe_bytes(name, &bytes).unwrap();
        assert!(probed.embedded_lens.is_some_and(|l| l.warp.is_some()), "{name}: no distortion correction read");
        let (src, info) = load_bytes(&bytes, 2 * EDGE).unwrap();
        assert_eq!(info.lens, probed.embedded_lens, "{name}: probe and decode disagree");
        // Convert to DNG keeps it: the same correction, as the DNG's own `WarpRectilinear`
        let dng = lightcraft_raw::write_dng(&lightcraft_raw::decode(&bytes).unwrap(), &Default::default()).unwrap();
        assert_eq!(probe_bytes("x.dng", &dng).unwrap().embedded_lens, probed.embedded_lens, "{name}: lost in the DNG");
        let mut s = lightcraft_develop::DevelopSettings::default();
        let render = |s: &lightcraft_develop::DevelopSettings| {
            lightcraft_pipeline::render(&src, &info, s, &lightcraft_pipeline::RenderRequest::fit(EDGE, EDGE)).image
        };
        let before = render(&s);
        s.optics.lens_profile = true;
        let after = render(&s);
        let (w, h) = (after.width, after.height);
        assert_eq!((before.width, before.height), (w, h));
        // the camera JPEG shows the whole sensor; a render in an in-camera aspect ratio is its centre
        let (cam, _) = load_embedded_preview(&bytes, 4 * EDGE).unwrap();
        let (cw, ch) = (cam.width as f64, cam.height as f64);
        let (sw, sh) = if cw / ch > w as f64 / h as f64 { (ch * w as f64 / h as f64, ch) } else { (cw, cw * h as f64 / w as f64) };
        let cam = cam.crop(((cw - sw) / 2.0).round() as usize, ((ch - sh) / 2.0).round() as usize, sw.round() as usize, sh.round() as usize);
        let cam = lightcraft_raster::resample::resize(&cam, w, h, Filter::Mitchell);
        let lin = |v: u8| (v as f32 / 255.0).powf(2.2);
        let lum8 = |im: &lightcraft_raster::Rgba8, x: usize, y: usize| {
            let p = im.data[y * im.width + x];
            0.3 * lin(p[0]) + 0.6 * lin(p[1]) + 0.1 * lin(p[2])
        };
        let reference = detail(w, h, |x, y| {
            let p = cam.data[y * w + x];
            0.3 * p[0] + 0.6 * p[1] + 0.1 * p[2]
        });
        let (db, da) = (detail(w, h, |x, y| lum8(&before, x, y)), detail(w, h, |x, y| lum8(&after, x, y)));
        let m = R as usize + 4;
        let corners = [(m, m), (w - m - P, m), (m, h - m - P), (w - m - P, h - m - P)];
        let mut measured = 0;
        for c in corners {
            let Some(((dx, dy), ca)) = patch_shift(&da, &reference, w, c, P, R) else { continue };
            measured += 1;
            assert!(dx.abs() <= 2 && dy.abs() <= 2 && ca >= 0.5, "{name}: corrected corner {c:?} off by ({dx}, {dy}) px, ncc {ca}");
            if off_at_least > 0
                && let Some(((bx, by), cb)) = patch_shift(&db, &reference, w, c, P, R)
            {
                let off = bx.abs().max(by.abs()) >= off_at_least || cb < 0.3;
                assert!(off, "{name}: uncorrected corner {c:?} already within ({bx}, {by}) px, ncc {cb}");
            }
        }
        assert!(measured >= 2, "{name}: only {measured} corners with detail");
    }
}

/// A CR3-shaped file (not decodable yet) whose only content is a `PRVW` preview box.
pub(crate) fn cr3_with_preview(w: u32, h: u32) -> Vec<u8> {
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
    let jpeg = encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    let mut b = b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom".to_vec();
    b.extend_from_slice(&((24 + jpeg.len()) as u32).to_be_bytes());
    b.extend_from_slice(b"PRVW\0\0\0\0\0\x01");
    b.extend_from_slice(&(w as u16).to_be_bytes());
    b.extend_from_slice(&(h as u16).to_be_bytes());
    b.extend_from_slice(b"\0\x01");
    b.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
    b.extend_from_slice(&jpeg);
    b
}

/// A preview-only CR3 large enough for the sparse filesystem probe. The media data box
/// extends to EOF and holds no referenced samples, so the planner can skip its payload.
pub(crate) fn sparse_cr3_with_preview() -> Vec<u8> {
    let mut bytes = cr3_with_preview(96, 64);
    bytes.extend_from_slice(b"\0\0\0\0mdat");
    bytes.resize(PARTIAL_MIN as usize + 1, 0);
    bytes
}

/// [`cr3_with_preview`] plus a full-size CRX raw track whose `CMP1` coding header is garbage:
/// the container parses, the raw data doesn't (`RawError::Corrupt`, not `Unsupported`).
fn cr3_with_corrupt_raw(w: u32, h: u32) -> Vec<u8> {
    let bx = |kind: &[u8; 4], body: &[u8]| [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat();
    let mut craw = vec![0u8; 82];
    craw[24..26].copy_from_slice(&(w as u16).to_be_bytes());
    craw[26..28].copy_from_slice(&(h as u16).to_be_bytes());
    craw.extend(bx(b"CMP1", &[0xff; 4]));
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(bx(b"CRAW", &craw));
    let stsz = [0u32, 16, 1].map(u32::to_be_bytes).concat();
    let co64 = [&[0u8, 0, 0, 0, 0, 0, 0, 1][..], &0u64.to_be_bytes()].concat();
    let stbl = [bx(b"stsd", &stsd), bx(b"stsz", &stsz), bx(b"co64", &co64)].concat();
    let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &stbl))));
    let preview = cr3_with_preview(w, h);
    [&preview[..24], &bx(b"moov", &trak), &preview[24..]].concat()
}

/// A CR3 whose raw data fails to decode, for any reason, still opens from its embedded JPEG:
/// CR3s did before the CRX decoder, which is verified on few bodies (PR #279 review).
#[test]
fn corrupt_cr3_falls_back_to_embedded_preview() {
    let b = cr3_with_corrupt_raw(48, 32);
    let err = lightcraft_raw::decode(&b).expect_err("the fixture's raw data is corrupt");
    assert!(!matches!(err, lightcraft_raw::RawError::Unsupported(_)), "{err}");
    let p = probe_bytes("x.cr3", &b).unwrap();
    assert_eq!((p.width, p.height, p.kind, p.format.as_str()), (48, 32, MediaKind::Raw, "CR3"));
    assert!(p.preview_only.is_some_and(|why| why.contains("CR3")));
    let (img, src) = load_bytes(&b, 24).unwrap();
    assert_eq!((img.width, img.height), (24, 16));
    assert!(!src.raw);
    // other formats still report a corrupt file as an error
    let mut dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    dng.truncate(dng.len() / 2);
    assert!(load_bytes(&dng, 24).is_err());
}

/// Issue #138: a DNG's own profile look (hue/saturation map, look table, tone curve) is
/// applied when it's developed — Lightroom-converted DNGs rendered flat and muted without it.
#[test]
fn dng_profile_look_is_applied() {
    use lightcraft_raw::profile::{HsvTable, ProfileLook, ToneCurve};
    let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&plain).unwrap();
    let sat = |img: &Rgb32f| {
        img.data.iter().map(|p| (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) / p[0].max(p[1]).max(p[2]).max(1e-6)).sum::<f32>()
            / img.data.len() as f32
    };
    let (before, info) = load_bytes(&plain, 64).unwrap();
    assert!(sat(&before) > 0.05, "the synthetic scene is coloured");
    assert!(info.camera_tone.is_none());
    // a map that removes all saturation, and a tone curve
    let grey = HsvTable { hue_divisions: 4, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 0.0, 1.0]; 8], srgb_value: false };
    raw.color.profile = ProfileLook {
        hue_sat_map: [Some(grey), None],
        look_table: None,
        tone_curve: ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.3, 1.0, 1.0]),
        gain_table_map: None,
    };
    let with = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    let (after, info) = load_bytes(&with, 64).unwrap();
    assert!(sat(&after) < 1e-3, "saturation {} → {}", sat(&before), sat(&after));
    // a saturation-only map keeps brightness roughly (HSV value is kept in ProPhoto RGB)
    let mean = |img: &Rgb32f| img.data.iter().map(|p| p[0].max(p[1]).max(p[2])).sum::<f32>() / img.data.len() as f32;
    assert!((0.8..1.1).contains(&(mean(&after) / mean(&before))), "{} vs {}", mean(&after), mean(&before));
    let tone = info.camera_tone.expect("the DNG tone curve becomes the camera tone");
    assert!((tone.apply(0.18) - 0.3).abs() < 0.01, "{}", tone.apply(0.18));
    // a look table alone changes the render too (applied after exposure)
    raw.color.profile = ProfileLook {
        look_table: Some(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 0.5]; 2], srgb_value: false }),
        ..Default::default()
    };
    let (dim, _) = load_bytes(&lightcraft_raw::write_dng(&raw, &Default::default()).unwrap(), 64).unwrap();
    assert!((mean(&dim) / mean(&before) - 0.5).abs() < 0.02, "{} vs {}", mean(&dim), mean(&before));
}

/// Process V17 takes Lightroom's tone chain for Apple ProRAW only: an Apple DNG with a profile
/// curve carries it as `proraw` (besides the camera tone earlier processes use); any other
/// camera's DNG, or an Apple one without the curve, has none and renders as before.
#[test]
fn only_apple_proraw_takes_lightrooms_tone() {
    use lightcraft_develop::{DevelopSettings, Process};
    use lightcraft_raw::profile::{ProfileLook, ToneCurve};
    let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    raw.color.profile = ProfileLook { tone_curve: ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.3, 1.0, 1.0]), ..Default::default() };
    let load = |raw: &lightcraft_raw::RawImage, make: &str| {
        let mut raw = raw.clone();
        raw.metadata.make = Some(make.into());
        load_bytes(&lightcraft_raw::write_dng(&raw, &Default::default()).unwrap(), 64).unwrap().1
    };
    let at = |p: Process| DevelopSettings { process: p.version(), ..DevelopSettings::for_raw(5200.0, 4.0) };
    let apple = load(&raw, " Apple ");
    let tone = apple.proraw.as_deref().expect("an Apple DNG's profile curve feeds Lightroom's chain");
    assert!((tone.apply(0.18) - 0.3).abs() < 0.01, "{}", tone.apply(0.18));
    assert!(apple.camera_tone.is_some(), "earlier processes keep the camera curve");
    assert!(lightcraft_pipeline::proraw::active(&at(Process::V17), &apple).is_some());
    assert!(lightcraft_pipeline::proraw::active(&at(Process::V8), &apple).is_none());
    assert!(lightcraft_pipeline::proraw::active(&at(Process::V16), &apple).is_none());
    let other = load(&raw, "Canon");
    assert!(other.proraw.is_none() && other.camera_tone.is_some());
    raw.color.profile = ProfileLook::default();
    assert!(load(&raw, "Apple").proraw.is_none(), "no profile curve, no chain");
}

/// Corrections used while fitting a DNG's preview must not be baked into its editable source.
/// The pipeline applies them once from SourceInfo, and a file-defined tone stays authoritative.
#[test]
fn dng_preview_corrections_leave_the_render_source_uncorrected() {
    let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&plain).unwrap();
    raw.color.profile.tone_curve = lightcraft_raw::profile::ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.4, 1.0, 1.0]);
    let before = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    raw.opcodes.list3 = vec![lightcraft_raw::Opcode::FixVignetteRadial { k: [1.0, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5] }];
    let corrected = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    let (before, expected) = load_bytes(&before, 64).unwrap();
    let (after, info) = load_bytes(&corrected, 64).unwrap();
    assert_eq!(before.data, after.data, "lens correction belongs to the pipeline");
    assert!(info.lens.as_ref().is_some_and(|l| l.vignette.is_some()));
    assert_eq!(info.camera_tone, expected.camera_tone, "the file's own tone is preserved");
}

fn dng_fit_scene() -> lightcraft_raw::RawImage {
    use lightcraft_color::REC2020;
    use lightcraft_raw::Opcode;
    let (w, h) = (384usize, 256usize);
    let data = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let v = 0.02 + 0.2 * (0.5 + 0.5 * (x * 0.045).sin() * (y * 0.06).cos()) + 0.1 * x / w as f32;
            let colour = match (i / w % 2, i % w % 2) {
                (0, 0) => 1.2,
                (1, 1) => 0.8,
                _ => 1.0,
            };
            256 + (v * colour * 15744.0) as u16
        })
        .collect();
    let bytes = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default());
    let mut raw = lightcraft_raw::decode(&bytes).unwrap();
    raw.color = lightcraft_raw::ColorData {
        illuminant: [21, 0],
        color_matrix: [Some(REC2020.from_xyz()), None],
        as_shot_neutral: Some([1.0; 3]),
        ..Default::default()
    };
    raw.opcodes.list3 = vec![
        Opcode::FixVignetteRadial { k: [0.8, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5] },
        Opcode::WarpRectilinear { planes: vec![[0.7, 0.2, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5] },
    ];
    raw
}

fn dng_fit_jpeg(raw: &lightcraft_raw::RawImage) -> Vec<u8> {
    use lightcraft_color::{REC2020, SRGB, luminance_2020, transfer::linear_to_srgb};
    let t = lightcraft_raw::color::camera_transform(raw, lightcraft_raw::color::as_shot_white_xy(raw));
    let corrected = raw.develop(lightcraft_raw::Method::Bilinear).unwrap();
    let to_srgb = REC2020.to_space(&SRGB);
    let pixels: Vec<u8> = corrected
        .data
        .iter()
        .flat_map(|p| {
            let p = t.matrix.apply_f32(std::array::from_fn(|i| p[i] * t.wb[i]));
            let y = luminance_2020(p).max(1e-6);
            let gain = (1.0 - (-3.0 * y).exp()) / y;
            to_srgb.apply_f32(p.map(|v| v * gain)).map(|v| (255.0 * linear_to_srgb(v).clamp(0.0, 1.0)).round() as u8)
        })
        .collect();
    let image = lightcraft_codecs::EncodeImage::new(raw.width as u32, raw.height as u32, 3, lightcraft_codecs::Samples::U8(&pixels));
    lightcraft_codecs::encode_jpeg(&image, 98, lightcraft_codecs::ChromaSubsampling::S444, &Default::default()).unwrap()
}

/// A DNG with `jpeg` as its preview. `application` is the preview's `PreviewApplicationName`; a camera's JPEG has none.
fn dng_with_preview(raw: &lightcraft_raw::RawImage, jpeg: &[u8], xmp: Option<String>, application: Option<&str>) -> Vec<u8> {
    let mut file = lightcraft_raw::write_dng(raw, &lightcraft_raw::DngWriteOptions { xmp, ..Default::default() }).unwrap();
    // Append a preview IFD to the little-endian DNG written above.
    let root = u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes(file[root..root + 2].try_into().unwrap()) as usize;
    let next = root + 2 + 12 * count;
    let start = file.len() as u32;
    file[next..next + 4].copy_from_slice(&start.to_le_bytes());
    let entries = 4 + u16::from(application.is_some());
    let jpeg_at = start + 2 + u32::from(entries) * 12 + 4;
    file.extend(entries.to_le_bytes());
    for (tag, value) in [(256u16, raw.width as u32), (257, raw.height as u32), (0x201, jpeg_at), (0x202, jpeg.len() as u32)] {
        file.extend(tag.to_le_bytes());
        file.extend(4u16.to_le_bytes());
        file.extend(1u32.to_le_bytes());
        file.extend(value.to_le_bytes());
    }
    // ASCII with its NUL, after the JPEG when it doesn't fit in the entry
    let name = application.map(|name| [name.as_bytes(), &[0]].concat());
    if let Some(name) = &name {
        file.extend(50966u16.to_le_bytes());
        file.extend(2u16.to_le_bytes());
        file.extend((name.len() as u32).to_le_bytes());
        if name.len() <= 4 {
            let mut inline = [0; 4];
            inline[..name.len()].copy_from_slice(name);
            file.extend(inline);
        } else {
            file.extend((jpeg_at + jpeg.len() as u32).to_le_bytes());
        }
    }
    file.extend(0u32.to_le_bytes());
    file.extend(jpeg);
    if let Some(name) = name.filter(|name| name.len() > 4) {
        file.extend(name);
    }
    file
}

const CONVERTER: Option<&str> = Some("Adobe DNG Converter");

/// A camera JPEG made from the corrected scene teaches one tone to the DNG's existing fit.
/// The source pixels stay uncorrected, including when the file is rotated.
#[test]
fn dng_lens_corrected_preview_teaches_one_tone_without_baking_in_the_lens() {
    use lightcraft_raw::Orientation;
    let mut raw = dng_fit_scene();
    let mut plain = raw.clone();
    plain.opcodes.list3.clear();
    let plain = lightcraft_raw::write_dng(&plain, &Default::default()).unwrap();
    let jpeg = dng_fit_jpeg(&raw);
    for orientation in [Orientation::Normal, Orientation::Rotate90] {
        raw.orientation = orientation;
        let file = dng_with_preview(&raw, &jpeg, None, None);
        let (source, info) = load_bytes(&file, 96).unwrap();
        let tone = info.camera_tone.expect("one DNG look fitted to the lens-corrected preview");
        let target = 1.0 - (-3.0f32 * 0.18).exp();
        assert!((tone.apply(0.18) - target).abs() < 0.04, "one tone: {} vs {target}", tone.apply(0.18));
        let expected = load_bytes(&plain, 96).unwrap().0.into_oriented(orientation);
        assert_eq!(source.data, expected.data, "the editable source is not lens-corrected");
    }
}

fn dng_packet(fields: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/"
            xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {fields}/></rdf:RDF></x:xmpmeta>"#
    )
}

fn dng_edit() -> String {
    dng_packet(r#"crs:HasSettings="True" crs:CameraProfile="Adobe Standard" crs:Exposure2012="+1.02" crs:Shadows2012="66" crs:Highlights2012="-73""#)
}

/// The same settings apply in both imports. Only embedded edits suggest a converter's JPEG already shows them.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn dng_preview_fit_distinguishes_embedded_edits_from_a_sidecar() {
    let raw = dng_fit_scene();
    let jpeg = dng_fit_jpeg(&raw);
    let edited = dng_edit();
    let unedited = dng_with_preview(&raw, &jpeg, None, CONVERTER);
    let file = dng_with_preview(&raw, &jpeg, Some(edited.clone()), CONVERTER);
    let dir = crate::tests_xmp::temp_dir("dng-fit-sidecar");
    let path = dir.join("shot.dng");
    std::fs::write(&path, unedited).unwrap();
    std::fs::write(path.with_extension("xmp"), &edited).unwrap();
    std::fs::write(dir.join("embedded.dng"), &file).unwrap();
    let mut session = crate::Session::new().with_fs();
    session.execute("library.import", &serde_json::json!({"paths": [dir]})).unwrap();
    let photos: Vec<_> = session.catalog.photos().map(|photo| photo.id).collect();
    assert_eq!(photos.len(), 2);
    for id in photos {
        let photo = session.catalog.photo(id).unwrap();
        let sidecar = photo.file_name == "shot.dng";
        let light = &photo.develop.light;
        assert_eq!((light.exposure, light.shadows, light.highlights), (1.02, 66.0, -73.0));
        let loaded = session.render_job(id, 96, 96, false, true).unwrap().run().loaded.unwrap();
        let info = loaded.info.as_ref().unwrap();
        assert_eq!(info.camera_tone.is_some(), sidecar, "only a sidecar leaves the camera JPEG usable");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Without a preview the fit has nothing to learn from, so embedded edits change nothing about the starting look.
#[test]
fn dng_embedded_develop_edits_without_a_preview_keep_the_plain_look() {
    let raw = dng_fit_scene();
    let file = lightcraft_raw::write_dng(&raw, &lightcraft_raw::DngWriteOptions { xmp: Some(dng_edit()), ..Default::default() }).unwrap();
    let info = load_bytes(&file, 96).unwrap().1;
    assert!(info.camera_tone.is_none());
    assert!(info.default_tone.is_none(), "no preview could have shown the edits");
}

#[test]
fn dng_embedded_develop_edits_prevent_preview_fitting() {
    use lightcraft_develop::{DevelopSettings, Process};
    use lightcraft_raw::{dcp::DcpProfile, profile::ToneCurve};
    let mut raw = dng_fit_scene();
    raw.metadata.make = Some("Panasonic".into());
    raw.metadata.model = Some("DC-S9".into());
    let dcp = DcpProfile { name: "Tone test".into(), camera_model: "DC-S9".into(), color: raw.color.clone(), default_black_render: 0 };
    let jpeg = dng_fit_jpeg(&raw);
    let edited = dng_edit();
    let unedited = dng_with_preview(&raw, &jpeg, None, CONVERTER);
    let (plain, info) = load_bytes(&unedited, 96).unwrap();
    let fit = info.camera_tone.expect("the same JPEG can teach a tone curve without develop edits");
    assert!(info.default_tone.is_none());
    assert!(super::load_bytes_with(&unedited, 96, Some(&dcp)).unwrap().1.camera_tone.is_some(), "the imported profile can keep the fit");
    for fields in [
        r#"xmp:Rating="4""#,
        r#"crs:AlreadyApplied="True" crs:Exposure2012="1.02""#,
        r#"crs:HasSettings="True" crs:ProcessVersion="11.0" crs:Exposure2012="0" crs:Shadows2012="0"
            crs:Highlights2012="0" crs:WhiteBalance="As Shot" crs:Sharpness="40" crs:ColorGradeBlending="50""#,
    ] {
        let info = load_bytes(&dng_with_preview(&raw, &jpeg, Some(dng_packet(fields)), CONVERTER), 96).unwrap().1;
        assert_eq!(info.camera_tone, Some(fit));
        assert!(info.default_tone.is_none());
    }
    // Settings saved into a camera's DNG leave its own JPEG, which shows none of them.
    for application in [None, Some("")] {
        let info = load_bytes(&dng_with_preview(&raw, &jpeg, Some(edited.clone()), application), 96).unwrap().1;
        assert_eq!(info.camera_tone, Some(fit), "{application:?}");
        assert!(info.default_tone.is_none(), "{application:?}");
    }
    // A name short enough to sit in the tag's entry counts too.
    let info = load_bytes(&dng_with_preview(&raw, &jpeg, Some(edited.clone()), Some("LR")), 96).unwrap().1;
    assert!(info.camera_tone.is_none());
    let file = dng_with_preview(&raw, &jpeg, Some(edited.clone()), CONVERTER);
    let (source, info) = load_bytes(&file, 96).unwrap();
    assert_eq!(source.data, plain.data);
    assert!(info.camera_tone.is_none(), "neither tone nor chroma is fitted to the edited preview");
    assert!(super::load_bytes_with(&file, 96, Some(&dcp)).unwrap().1.camera_tone.is_none(), "the kept-tone fit is skipped too");
    let ev = lightcraft_pipeline::default_tone::camera_ev("Panasonic", "DC-S9");
    assert_eq!(info.default_tone, Some(ev));
    let at = |process: Process| DevelopSettings { process: process.version(), ..Default::default() };
    // (from V18: 0.23.0 had the fit there, and without either the tone would be the generic roll-off)
    for process in [Process::V18, Process::V19, Process::V22] {
        let tone = lightcraft_pipeline::finish::base_tone(&at(process), &info, 1.0);
        assert!((tone.apply(0.18) - lightcraft_pipeline::default_tone::curve(ev).unwrap().apply(0.18)).abs() < 0.01, "{process:?}");
    }
    let imported = super::load_bytes_with(&unedited, 96, Some(&dcp)).unwrap().1;
    assert!(imported.default_tone.is_some());
    assert!(lightcraft_pipeline::default_tone::for_source(&at(Process::V19), &imported).is_none(), "its own fit, as in 0.23.0");

    raw.color.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 1.0, 1.0]);
    let file = dng_with_preview(&raw, &jpeg, Some(edited.clone()), CONVERTER);
    assert_eq!(load_bytes(&file, 96).unwrap().1.default_tone, Some(ev), "an identity tone curve has no base contrast");
    raw.color.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.4, 1.0, 1.0]);
    let file = dng_with_preview(&raw, &jpeg, Some(edited), CONVERTER);
    let info = load_bytes(&file, 96).unwrap().1;
    assert!(info.default_tone.is_none());
    assert!((info.camera_tone.unwrap().apply(0.18) - 0.4).abs() < 0.01);
    let mut dcp = dcp;
    dcp.color.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.45, 1.0, 1.0]);
    let info = super::load_bytes_with(&file, 96, Some(&dcp)).unwrap().1;
    assert!(info.default_tone.is_none() && info.camera_tone_rgb);
    assert!((info.camera_tone.unwrap().apply(0.18) - 0.45).abs() < 0.01);
}

/// A look fitted to a camera's JPEG, as `camera_preview` makes them: its rows don't sum to one, so the camera's
/// own white-balanced neutral comes out yellow (blue 12 % low).
fn yellowing_look() -> lightcraft_color::Mat3 {
    lightcraft_color::Mat3([[0.42, 0.548, 0.04], [0.246, 0.728, 0.033], [-0.247, 0.679, 0.447]])
}

/// Decoding passes finite values through, negative ones included, and zeroes NaN and infinities.
#[test]
fn decoding_keeps_negative_channels_and_zeroes_non_finite_ones() {
    assert_eq!(finite([0.6, 0.05, -0.04]), [0.6, 0.05, -0.04]);
    assert_eq!(finite([f32::NAN, -0.1, f32::INFINITY]), [0.0, -0.1, 0.0]);
}

/// Dark sensor noise through a saturating camera matrix (a NIKON D780 profile's) averages to a neutral colour: the
/// per-channel clamp at zero decoding had kept red's and blue's wider positive halves and turned it magenta.
#[test]
fn dark_noise_through_a_saturating_matrix_stays_neutral() {
    let matrix = lightcraft_color::Mat3([[3.48, -2.41, -0.06], [-0.41, 1.57, -0.16], [0.32, -1.86, 2.58]]);
    let colour = CameraColourModel { wb: [1.0; 3], matrix, gain: 1.0, tables: None, hue_sat: None };
    // a grey 0.002 above black with ±0.004 of noise per channel (a deterministic sequence)
    let mut state = 12345u32;
    let mut noise = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as f32 / (1u32 << 24) as f32 * 0.008 - 0.004
    };
    let mut img = Rgb32f::new(200, 200);
    for p in img.data.iter_mut() {
        *p = [0.002 + noise(), 0.002 + noise(), 0.002 + noise()];
    }
    colour.apply(&mut img);
    let mut mean = [0.0f64; 3];
    for p in &img.data {
        for (m, v) in mean.iter_mut().zip(p) {
            *m += f64::from(*v);
        }
    }
    let (hi, lo) = (mean[0].max(mean[1]).max(mean[2]), mean[0].min(mean[1]).min(mean[2]));
    assert!(lo > 0.0 && hi / lo < 1.2, "mean {mean:?} is tinted");
}

/// A fitted camera look applied in lanes, on rows that aren't a whole number of them, gives the bits of the
/// pixel-by-pixel path, awkward pixels (black, negative, huge, NaN, infinite) included.
#[test]
fn camera_look_in_lanes_matches_pixel_by_pixel() {
    let data = (0..72 * 5 * 5).map(|i| [((i * 37) % 61) as f32 - 30.0, 0.6 + ((i * 11) % 13) as f32 / 13.0, 1.0]).collect();
    let table = lightcraft_raw::profile::HsvTable { hue_divisions: 72, sat_divisions: 5, val_divisions: 5, data, srgb_value: true };
    let hue_sat = crate::camera_preview::HueSat::new(&table).unwrap();
    let colour = CameraColourModel { wb: [2.1, 1.0, 1.5], matrix: yellowing_look(), gain: 1.3, tables: None, hue_sat: Some(&hue_sat) };
    let special = [0.0, -0.0, -0.01, 1e-30, 0.3, 1.0, 5.0, 1e30, f32::INFINITY, f32::NAN];
    let img = Rgb32f::from_fn(37, 5, |x, y| {
        let k = y * 37 + x;
        if k % 5 == 0 {
            [special[k % 10], special[k / 10 % 10], special[k / 100 % 10]]
        } else {
            [(x as f32 * 0.37).sin().abs(), ((x + y) as f32 * 0.11).cos().abs(), y as f32 / 4.0 - 0.05]
        }
    });
    let mut lanes = img.clone();
    colour.apply(&mut lanes);
    let m = colour.matrix.to_f32();
    for (p, got) in img.data.iter().zip(&lanes.data) {
        assert_eq!(got.map(f32::to_bits), colour.pixel(&m, *p).map(f32::to_bits), "{p:?}");
    }
}

/// A decode for a measured look keeps the channel a saturated colour has below 0, so the camera colour comes back out of
/// the pixels. Clipping the channel would give another colour.
#[test]
fn a_decode_for_a_look_gives_back_saturated_camera_colours() {
    let matrix = crate::camera_profiles::get("X-T4").expect("the bundled X-T4 profile").matrix();
    let wb = [1.9, 1.0, 1.6];
    let camera =
        lightcraft_pipeline::looks::CameraRgb { model: "X-T4".into(), matrix: matrix.to_f32(), hue_sat: None, deferred: true, exposure: 1.0 };
    let inverse = camera.inverse().unwrap();
    let saturated = [[0.10f32, 0.35, 0.08], [0.50, 0.30, 0.05], [0.02, 0.30, 0.35]];
    let mut kept = Rgb32f::from_fn(3, 1, |x, _| std::array::from_fn(|k| saturated[x][k] / wb[k]));
    CameraColourModel { wb, matrix, gain: 1.0, tables: None, hue_sat: None }.apply(&mut kept);
    let mut clipped = kept.clone();
    clipped.map_in_place(|rgb| rgb.map(|v| v.max(0.0)));
    let error = |img: &Rgb32f, x: usize| (0..3).map(|k| (inverse.camera_rgb(img.data[x])[k] - saturated[x][k]).abs()).fold(0.0f32, f32::max);
    for x in 0..3 {
        assert!(kept.data[x].iter().any(|v| *v < 0.0), "outside Rec.2020: {:?}", kept.data[x]);
        assert!(error(&kept, x) < 1e-5, "{:?} comes back {:?}", saturated[x], inverse.camera_rgb(kept.data[x]));
        assert!(clipped.data[x].iter().all(|v| *v >= 0.0) && error(&clipped, x) > 0.01, "clipped, it doesn't");
    }
}

#[test]
fn clipped_white_renders_neutral_through_the_colour_model() {
    use lightcraft_color::{LUMA_2020, Mat3};
    let look = yellowing_look();
    let white = clipped_white(&look);
    let out = look.apply(white.map(f64::from));
    assert!(out.iter().all(|v| (v - out[1]).abs() < 1e-5), "{white:?} renders {out:?}");
    let luma = |c: [f64; 3]| (0..3).map(|i| c[i] * f64::from(LUMA_2020[i])).sum::<f64>();
    assert!((luma(out) - luma(look.apply([1.0; 3]))).abs() < 1e-5, "as bright as the camera's neutral");
    assert_eq!(clipped_white(&Mat3::IDENTITY), [1.0; 3]);
    // a model that can't be inverted, or only just, keeps the camera's neutral
    assert_eq!(clipped_white(&Mat3([[1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
    assert_eq!(clipped_white(&Mat3([[1.0, 1.0, 0.0], [1.0, 1.0 + 1e-8, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
    // so does one whose white would overflow the rebuilt highlights (2.5e38 in red here)
    assert_eq!(clipped_white(&Mat3([[3e-39, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
    // or move the camera's neutral implausibly far
    assert_eq!(clipped_white(&Mat3([[0.1, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
    // what it answers renders neutral through the f32 matrix, and fully clipped highlights stay finite
    for model in [look, Mat3([[1.9, -0.7, -0.2], [-0.3, 1.4, -0.1], [0.0, -0.4, 1.4]])] {
        let w = clipped_white(&model);
        let m = model.to_f32();
        let out: [f32; 3] = std::array::from_fn(|i| m[i][0] * w[0] + m[i][1] * w[1] + m[i][2] * w[2]);
        assert!(out.iter().all(|v| (v - out[1]).abs() <= 1e-3 * out[1]), "{w:?} renders {out:?}");
        let colour = CameraColourModel { wb: [2.5, 1.0, 1.6], matrix: model, gain: 1.0, tables: None, hue_sat: None };
        let mut img = Rgb32f::filled(4, 4, [1.0; 3]);
        colour.rebuild_highlights(&mut img);
        colour.apply(&mut img);
        assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{:?}", img.get(0, 0));
    }
}

/// Issue #523: fully clipped highlights are neutral in the white-balanced camera RGB, but a colour model that
/// doesn't map that neutral to neutral tinted them. The tone map's roll-off to white hid the tint at Neutral;
/// Highlights -100, or the issue's edit (Exposure -0.88, Highlights -75…), showed it.
#[test]
fn clipped_highlights_stay_neutral_when_darkened() {
    use lightcraft_pipeline::{RenderRequest, render};
    let wb = [2.4f32, 1.0, 1.6];
    let colour = CameraColourModel { wb, matrix: yellowing_look(), gain: 1.0, tables: None, hue_sat: None };
    // a grey wall (camera neutral) with a fully clipped light and a light clipped in green only
    let mut img = Rgb32f::from_fn(96, 64, |x, y| {
        let d = |cx: f32| ((x as f32 - cx).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
        if d(28.0) < 14.0 {
            [1.0; 3]
        } else if d(70.0) < 12.0 {
            [0.6 / wb[0], 1.0, 0.7 / wb[2]]
        } else {
            [0.3 / wb[0], 0.3, 0.3 / wb[2]]
        }
    });
    colour.rebuild_highlights(&mut img);
    colour.apply(&mut img);
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut issue = lightcraft_develop::DevelopSettings::default();
    let l = &mut issue.light;
    (l.exposure, l.contrast, l.highlights, l.shadows, l.whites, l.blacks) = (-0.88, 5.0, -75.0, 52.0, 6.0, -37.0);
    let mut h100 = lightcraft_develop::DevelopSettings::default();
    h100.light.highlights = -100.0;
    for (name, s) in [("Highlights -100", h100), ("#523's edit", issue)] {
        let out = render(&img, &info, &s, &RenderRequest::fit(96, 64)).image;
        let p = out.get(28, 32);
        assert!(p[1] < 250, "{name}: the clipped light is darkened ({p:?})");
        let spread = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
        assert!(spread <= 1, "{name}: clipped light {p:?} is not neutral");
    }
}

/// A smooth pink gradient (`[0.9k, k, 0.8k]` in the sensor, k from 0.8 to 1.35, white balance `[2.5, 1, 1.6]`)
/// through the point where green clips, 1600 px long, in `rows` of a 1600 × `height` picture that is otherwise
/// near black, rebuilt and rendered at Exposure -2. Returns the rendered colour of the middle row's last
/// unclipped pixel and the next two, and the largest step between neighbouring pixels along that row.
fn darkened_ramp(rows: std::ops::Range<usize>, height: usize) -> ([[u8; 4]; 3], u8) {
    use lightcraft_pipeline::{RenderRequest, render};
    let wb = [2.5f32, 1.0, 1.6];
    let colour = CameraColourModel { wb, matrix: lightcraft_color::Mat3::IDENTITY, gain: 1.0, tables: None, hue_sat: None };
    let w = 1600usize;
    let k = |x: usize| 0.8 + 0.55 * x as f32 / (w - 1) as f32;
    let sensor = Rgb32f::from_fn(w, height, |x, y| if rows.contains(&y) { [0.9 * k(x), k(x), 0.8 * k(x)].map(|v| v.min(1.0)) } else { [0.01; 3] });
    let y = (rows.start + rows.end) / 2;
    let first = (0..w).find(|&x| sensor.get(x, y)[1] >= HIGHLIGHT_CLIP).unwrap();
    let mut img = sensor.clone();
    colour.rebuild_highlights(&mut img);
    colour.apply(&mut img);
    let mut s = lightcraft_develop::DevelopSettings::default();
    s.light.exposure = -2.0;
    let out = render(&img, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, height)).image;
    let step = |x: usize| {
        let (a, b) = (out.get(x - 1, y), out.get(x, y));
        (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0)
    };
    ([out.get(first - 1, y), out.get(first, y), out.get(first + 1, y)], (1..w).map(step).max().unwrap_or(0))
}

/// The darkened pink gradient carries on across the point where green clips: before the fix the fade towards
/// the clipped neutral, driven by how close the other channels were to their clip, made a step of 37 levels
/// there.
#[test]
fn rendered_colour_is_continuous_where_the_first_channel_clips() {
    let ([a, b, c], worst) = darkened_ramp(0..16, 16);
    let step = |p: [u8; 4], q: [u8; 4]| (0..3).map(|i| p[i].abs_diff(q[i])).max().unwrap_or(0);
    assert!(step(a, b) <= 1 && step(b, c) <= 1, "at the first clip: {a:?} {b:?} {c:?}");
    assert!(worst <= 3, "largest step between neighbouring pixels: {worst} levels");
}

/// The same gradient as a thin bright line on near black: every pixel of it is next to a strong edge, so there
/// is no reliable colour around it. It still carries on across the first clip, however thin the line and however
/// much dark background there is (a 4-row line on 32 rows used to jump from [225, 126, 153] to [198, 177, 163];
/// on 512 rows, from [225, 126, 153] to [218, 145, 151]).
#[test]
fn rendered_thin_line_is_continuous_where_the_first_channel_clips() {
    let step = |p: [u8; 4], q: [u8; 4]| (0..3).map(|i| p[i].abs_diff(q[i])).max().unwrap_or(0);
    for height in [32usize, 128, 512, 1024] {
        for width in [1usize, 2, 4, 16] {
            let top = (height - width) / 2;
            let ([a, b, c], worst) = darkened_ramp(top..top + width, height);
            let case = format!("{width} rows of {height}");
            assert!(step(a, b) <= 1 && step(b, c) <= 1, "{case}, at the first clip: {a:?} {b:?} {c:?}");
            assert!(worst <= 3, "{case}: largest step between neighbouring pixels {worst} levels");
        }
    }
}

/// A band clipped in green whose red rises through its own clip from left to right (sensor `[0.985 + 0.01 t, 1,
/// 0.8]`, t from 0 to 1 across 320 px), `band` rows at the bottom of the picture, below `strip` rows of a pale
/// surface just under the clip (`[0.4, 0.95, 0.8]`: the band's rim, of another colour) and above those `top` rows
/// of a strongly coloured reliable surface (`[0.8, 0.35, 0.3]`). Rebuilt and rendered at Exposure -2: the
/// rendered colour on either side of where red clips on the band's middle row, and the largest step between
/// neighbouring pixels along that row.
fn second_clip(top: usize, strip: usize, band: usize) -> ([[u8; 4]; 2], u8) {
    use lightcraft_pipeline::{RenderRequest, render};
    let wb = [2.5f32, 1.0, 1.6];
    let colour = CameraColourModel { wb, matrix: lightcraft_color::Mat3::IDENTITY, gain: 1.0, tables: None, hue_sat: None };
    let (w, h) = (320usize, top + strip + band);
    let sensor = Rgb32f::from_fn(w, h, |x, y| {
        if y < top {
            [0.8, 0.35, 0.3]
        } else if y < top + strip {
            [0.4, 0.95, 0.8]
        } else {
            [0.985 + 0.01 * x as f32 / (w - 1) as f32, 1.0, 0.8]
        }
    });
    let y = top + strip + band / 2;
    let at = (0..w).find(|&x| sensor.get(x, y)[0] >= HIGHLIGHT_CLIP).unwrap();
    let mut img = sensor.clone();
    colour.rebuild_highlights(&mut img);
    colour.apply(&mut img);
    let mut s = lightcraft_develop::DevelopSettings::default();
    s.light.exposure = -2.0;
    let out = render(&img, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h)).image;
    let step = |x: usize| {
        let (a, b) = (out.get(x - 1, y), out.get(x, y));
        (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0)
    };
    ([out.get(at - 1, y), out.get(at, y)], (1..w).map(step).max().unwrap_or(0))
}

/// Where a second channel clips within reach of the surface's own rim, the rebuilt colour carries on too. The
/// rim's comparison with the pixel used to drop each clipped channel, so a rim far from the pixel in red suddenly
/// matched it once red clipped (80 rows of colour, 16 of rim and 32 of band: [237, 124, 153] then
/// [205, 181, 168]); and a channel about to clip counted as an uncapped floor that was capped once it clipped
/// (without the coloured surface: [198, 195, 178] then [205, 181, 168]).
#[test]
fn rendered_colour_is_continuous_where_a_second_channel_clips() {
    for (top, strip, band) in [(80, 16, 32), (0, 16, 32), (80, 16, 4), (200, 4, 8), (16, 64, 16), (8, 32, 24)] {
        let ([a, b], worst) = second_clip(top, strip, band);
        let case = format!("{top} rows of colour, {strip} of rim, {band} of band");
        let step = (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0);
        assert!(step <= 1, "{case}: {a:?} then {b:?} where red clips");
        assert!(worst <= 3, "{case}: largest step between neighbouring pixels {worst} levels");
    }
}

/// Issue #523 on a public ILCE-7RM4 raw (raw.pixls.us, CC0; skipped without the corpus): a dusk sky clipped in
/// green behind a poplar. Its rebuilt colour used to come from the tree's foliage and lens fringes, a green halo
/// on one side of the tree and a magenta one on the other (Highlights -100 or the issue's edit show them).
#[test]
fn corpus_clipped_sky_beside_a_tree_has_no_coloured_halo() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    let Ok(bytes) = std::fs::read(dir.join("arw-sony-a7rm4-14bit-compressed.arw")) else {
        lightcraft_testkit::skip!(Corpus, "{} absent", dir.display());
        return;
    };
    let (img, _) = load_bytes(&bytes, 1600).unwrap();
    let (w, h) = (img.width, img.height);
    let lum = |p: [f32; 3]| lightcraft_color::luminance_2020(p);
    let chroma = |p: [f32; 3]| {
        let s = (p[0] + p[1] + p[2]).max(1e-6);
        [p[0] / s, p[2] / s]
    };
    // the poplar stands at about 30 % of the width, its top 25 to 34 % down the frame
    let px = |f: f32, n: usize| (f * n as f32) as usize;
    let (mut near, mut far) = ([[0f64; 2]; 2], [[0f64; 2]; 2]);
    let mut rows = 0;
    for y in px(0.24, h)..px(0.34, h) {
        let row = &img.data[y * w..(y + 1) * w];
        let sky = lum(row[px(0.2, w)]);
        let dark: Vec<usize> = (px(0.25, w)..px(0.35, w)).filter(|&x| lum(row[x]) < 0.5 * sky).collect();
        let (Some(&left), Some(&right)) = (dark.first(), dark.last()) else { continue };
        let k = w as f32 / 6000.0;
        let mean = |a: usize, b: usize| {
            let n = (b - a) as f64;
            (a..b).map(|x| chroma(row[x])).fold([0f64; 2], |s, c| [s[0] + c[0] as f64 / n, s[1] + c[1] as f64 / n])
        };
        let (n0, n1, f0, f1) = (px(8.0 / 6000.0, w).max(2), px(40.0 / 6000.0, w), (200.0 * k) as usize, (320.0 * k) as usize);
        for (side, (n, f)) in [(mean(left - n1, left - n0), mean(left - f1, left - f0)), (mean(right + n0, right + n1), mean(right + f0, right + f1))]
            .into_iter()
            .enumerate()
        {
            for c in 0..2 {
                near[side][c] += n[c];
                far[side][c] += f[c];
            }
        }
        rows += 1;
    }
    assert!(rows > 50, "the tree was not found ({rows} rows)");
    for side in 0..2 {
        let d = (0..2).map(|c| ((near[side][c] - far[side][c]) / rows as f64).abs()).fold(0.0, f64::max);
        assert!(d < 0.004, "{} of the tree the clipped sky's chromaticity is off by {d:.4}", ["left", "right"][side]);
    }
}

/// A Lightroom merge (a LinearRaw DNG keeping a reduced copy of its raw image): its grid thumbnail develops the
/// copy, but an export never does, whatever its size, and not from the thumbnail's source in memory either. The
/// copy's samples are much brighter than the image's here, so a picture says which one it came from.
#[test]
fn exports_never_develop_a_dngs_reduced_copy() {
    use craft_tiff::tags::{self as t, photometric};
    use craft_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
    use serde_json::json;
    let linear = |subfile: u32, w: u32, h: u32, sample: u16| {
        let mut ifd = IfdBuilder::new();
        ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![subfile]));
        ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16, 16, 16]));
        ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
        ifd.set(t::PHOTOMETRIC, Value::Short(vec![photometric::LINEAR_RAW]));
        ifd.set(t::COMPRESSION, Value::Short(vec![1]));
        ifd.set(t::WHITE_LEVEL, Value::Long(vec![32768]));
        ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![sample.to_le_bytes().repeat((w * h * 3) as usize)] });
        ifd
    };
    // (the copy must cover a thumbnail source's 512 px)
    let (w, h) = (1200u32, 600u32);
    let mut main = linear(0, w, h, 1500);
    main.set(t::DEFAULT_CROP_ORIGIN, Value::Long(vec![4, 2]));
    main.set(t::DEFAULT_CROP_SIZE, Value::Long(vec![w - 8, h - 4]));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
    ifd0.set(t::DNG_VERSION, Value::Byte(vec![1, 7, 0, 0]));
    ifd0.set(t::MAKE, Value::Ascii("DJI".into()));
    ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(1, 1), (0, 1), (0, 1), (0, 1), (1, 1), (0, 1), (0, 1), (0, 1), (1, 1)]));
    ifd0.set(t::CALIBRATION_ILLUMINANT_1, Value::Short(vec![21]));
    ifd0.set(t::PHOTOMETRIC, Value::Short(vec![photometric::RGB]));
    ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![4]));
    ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![2]));
    ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
    ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
    ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
    ifd0.set_image(ImageData::Strips { rows_per_strip: 2, strips: vec![vec![128; 24]] });
    ifd0.add_sub_ifd(main);
    ifd0.add_sub_ifd(linear(1, w / 2, h / 2, 24000));
    let bytes = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();
    let g = |img: &Rgb32f| img.data.iter().map(|p| p[1] as f64).sum::<f64>() / img.data.len().max(1) as f64;
    let mean = |img: &lightcraft_raster::Rgba8| img.data.iter().map(|p| p[1] as f64).sum::<f64>() / img.data.len().max(1) as f64;

    // the loaders: only the thumbnail's develops the copy, and only when it covers the size
    let (copy, copy_info, used) = load_vec_reduced(bytes.clone(), 512, Default::default()).unwrap();
    assert!(used, "a thumbnail develops the copy");
    assert_eq!(copy_info.decoded_size, Some((w as usize - 8, h as usize - 4)), "and knows the main image's size");
    assert!(!load_vec_reduced(bytes.clone(), 1024, Default::default()).unwrap().2, "no copy covers 1024 px");
    let (full, _) = load_vec(bytes.clone(), 512, Default::default()).unwrap();
    assert!(g(&copy) > 4.0 * g(&full), "the fixture's copy is much brighter: {} vs {}", g(&copy), g(&full));

    let dir = std::env::temp_dir().join(format!("lc-reduced-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("merge-pano.dng");
    std::fs::write(&path, &bytes).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let (space, depth) = (lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8);
    // an export at a thumbnail's size, before any thumbnail
    assert_eq!(s.export_job(id, 64, 64, space, depth).unwrap().level, crate::media::SourceLevel::Thumb);
    let export = mean(&s.render_export(id, 64, 64, space, depth).unwrap().image);
    // the thumbnail develops the copy and its source stays in memory…
    s.media.clear_sources();
    let thumb = s.thumb_job(id, 64).unwrap().run();
    assert!(thumb.loaded.as_ref().is_some_and(|l| l.reduced));
    let thumb_mean = mean(&thumb.rendered.as_ref().unwrap().image);
    s.accept(&thumb);
    assert!(thumb_mean > export + 20.0, "the thumbnail shows the copy: {thumb_mean} vs {export}");
    // …and an export after it still reads the full image
    let job = s.export_job(id, 64, 64, space, depth).unwrap();
    assert!(matches!(&job.source, crate::media::SourceRef::File { reduced: None, .. }), "the file, not the copy");
    let again = mean(&s.render_export(id, 64, 64, space, depth).unwrap().image);
    assert!((again - export).abs() < 1.0, "{again} vs {export}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// iPhone ProRAW-style semantic masks drive the Sky mask: Apple's sky matte (here the right
/// half of the sensor, i.e. the bottom of the photo once turned 90° clockwise — where the sky
/// heuristic would never look) is used; a matte with an unknown name is ignored.
#[test]
fn dng_sky_matte_drives_the_sky_mask() {
    use craft_tiff::tags::{self as t, photometric};
    use craft_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
    use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_pipeline::{RenderRequest, render};
    let (w, h) = (16u32, 8u32);
    let image = |ifd: &mut IfdBuilder, w: u32, h: u32, cpp: u16, bits: u16, data: Vec<u8>| {
        ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![bits; cpp as usize]));
        ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![cpp]));
        ifd.set(t::COMPRESSION, Value::Short(vec![1]));
        ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![data] });
    };
    let mut raw = IfdBuilder::new();
    raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::LINEAR_RAW]));
    image(&mut raw, w, h, 3, 16, 12000u16.to_le_bytes().repeat((w * h * 3) as usize));
    let matte = |name: &str, right: bool| {
        let mut m = IfdBuilder::new();
        m.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![t::SUBFILE_SEMANTIC_MASK]));
        m.set(t::PHOTOMETRIC, Value::Short(vec![photometric::MASK]));
        m.set(t::SEMANTIC_NAME, Value::Ascii(name.into()));
        image(&mut m, w / 2, h / 2, 1, 8, (0..w / 2 * h / 2).map(|i| if (i % (w / 2) >= w / 4) == right { 255 } else { 0 }).collect());
        m
    };
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
    ifd0.set(t::DNG_VERSION, Value::Byte(vec![1, 6, 0, 0]));
    ifd0.set(t::MAKE, Value::Ascii("Apple".into()));
    ifd0.set(t::ORIENTATION, Value::Short(vec![6]));
    ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(1, 1), (0, 1), (0, 1), (0, 1), (1, 1), (0, 1), (0, 1), (0, 1), (1, 1)]));
    ifd0.set(t::CALIBRATION_ILLUMINANT_1, Value::Short(vec![21]));
    ifd0.set(t::PHOTOMETRIC, Value::Short(vec![photometric::RGB]));
    image(&mut ifd0, 4, 2, 3, 8, vec![128; 24]);
    ifd0.add_sub_ifd(raw);
    ifd0.add_sub_ifd(matte("urn:com:apple:photo:2020:aux:semanticskymatte", true));
    ifd0.add_sub_ifd(matte("urn:com:apple:photo:2020:aux:semanticsomethingelse", false));
    let bytes = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();

    let (img, info) = load_bytes(&bytes, 64).unwrap();
    assert_eq!((img.width, img.height), (8, 16));
    assert!(info.mattes.is_some());
    let sky = Mask {
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Sky }],
        adjust: LocalAdjustments { exposure: -3.0, ..Default::default() },
        ..Default::default()
    };
    let s = DevelopSettings { masks: vec![sky], ..Default::default() };
    let req = RenderRequest::fit(8, 16);
    let green = |s: &DevelopSettings, info: &SourceInfo, y: usize| render(&img, info, s, &req).image.get(4, y)[1] as i32;
    let plain = DevelopSettings::default();
    assert_eq!(green(&s, &info, 2), green(&plain, &info, 2), "no sky at the top");
    assert!(green(&s, &info, 13) + 40 < green(&plain, &info, 13), "the sky at the bottom is darkened");
    // without the matte the heuristic looks at the top of the frame instead
    let heuristic = SourceInfo { mattes: None, ..info.clone() };
    assert!(green(&s, &heuristic, 2) < green(&plain, &heuristic, 2));
    assert_eq!(green(&s, &heuristic, 13), green(&plain, &heuristic, 13));
}

/// A DNG's white balance is re-evaluated through its own colour model: the decoder hands the
/// pipeline the file's colour tags (without the profile look, applied at load) and the white
/// the pixels were developed for, and a custom white balance renders a neutral differently
/// from the Bradford adaptation it replaces.
#[test]
fn dng_white_balance_uses_the_camera_colour_model() {
    use lightcraft_pipeline::{RenderRequest, render};
    let dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let raw = lightcraft_raw::decode(&dng).unwrap();
    let (img, info) = load_bytes(&dng, 64).unwrap();
    let cc = info.camera_color.as_ref().expect("a DNG with a colour matrix");
    assert_eq!(cc.developed_for, lightcraft_raw::color::as_shot_white_xy(&raw));
    assert!(cc.tags.profile.is_empty());
    assert_eq!(cc.tags.color_matrix, raw.color.color_matrix);
    let mut s = lightcraft_develop::DevelopSettings::default();
    (s.wb.mode, s.wb.temp, s.wb.tint) = (lightcraft_develop::WbMode::Custom, 3000.0, 20.0);
    let req = RenderRequest::fit(32, 32);
    let camera = render(&img, &info, &s, &req).image;
    let adapted = render(&img, &SourceInfo { camera_color: None, ..info.clone() }, &s, &req).image;
    assert_ne!(camera.data, adapted.data);
}

/// Apple ProRAW: like Lightroom Classic, the default render ignores the file's
/// `ProfileGainTableMap` (Apple's local tone mapping); a map that would double every pixel
/// changes nothing.
#[test]
fn dng_gain_table_map_is_not_rendered() {
    use lightcraft_raw::gaintable::GainTableMap;
    let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&plain).unwrap();
    let (before, _) = load_bytes(&lightcraft_raw::write_dng(&raw, &Default::default()).unwrap(), 64).unwrap();
    raw.color.profile.gain_table_map = Some(GainTableMap {
        points_v: 1,
        points_h: 1,
        points_n: 1,
        spacing_v: 1.0,
        spacing_h: 1.0,
        origin_v: 0.0,
        origin_h: 0.0,
        weights: [0.2, 0.2, 0.2, 0.2, 0.2],
        gamma: 1.0,
        gains: vec![2.0],
    });
    let with_map = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    assert!(lightcraft_raw::decode(&with_map).unwrap().color.profile.gain_table_map.is_some(), "the map is kept");
    let (after, _) = load_bytes(&with_map, 64).unwrap();
    assert_eq!(before.data, after.data);
}

/// The Profile option "Camera local tone mapping" renders the map by position (in the raw's
/// active area, whatever the photo's orientation), and only when it's on.
#[test]
fn dng_gain_table_map_renders_when_asked() {
    use lightcraft_pipeline::{RenderRequest, render};
    use lightcraft_raw::gaintable::GainTableMap;
    let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&plain).unwrap();
    // ×1 at the active area's left edge rising to ×4 at its right edge, whatever the colour
    raw.color.profile.gain_table_map = Some(GainTableMap {
        points_v: 1,
        points_h: 2,
        points_n: 1,
        spacing_v: 1.0,
        spacing_h: 1.0,
        origin_v: 0.0,
        origin_h: 0.0,
        weights: [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0, 0.0],
        gamma: 1.0,
        gains: vec![1.0, 4.0],
    });
    let with_map = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    let (img, info) = load_bytes(&with_map, 64).unwrap();
    let (_, plain_info) = load_bytes(&plain, 64).unwrap();
    assert!(info.local_tone.is_some() && plain_info.local_tone.is_none());
    let req = RenderRequest::fit(64, 64);
    let mut s = lightcraft_develop::DevelopSettings::default();
    // (darker, so that ×4 never reaches white)
    s.light.exposure = -3.0;
    let off = render(&img, &info, &s, &req).image;
    assert_eq!(off.data, render(&img, &plain_info, &s, &req).image.data, "off: the map changes nothing");
    s.profile.camera_local_tone = true;
    assert!(s.to_json().to_string().contains("camera_local_tone"), "the option is part of the settings (and their hash)");
    let on = render(&img, &info, &s, &req).image;
    // brightness gained, per column: none at the left edge, most at the right
    let column = |im: &lightcraft_raster::Rgba8, x: usize| (0..im.height).map(|y| im.data[y * im.width + x][1] as f32).sum::<f32>();
    let gain = |x: usize| column(&on, x) / column(&off, x).max(1.0);
    let last = on.width - 1;
    assert!((gain(0) - 1.0).abs() < 0.08, "left ×{}", gain(0));
    assert!(gain(last) > 1.4 && gain(last) > gain(last / 2) && gain(last / 2) > gain(0), "{} {} {}", gain(0), gain(last / 2), gain(last));
    // the photo turned upside down: the map follows the raw, so the brightened side swaps
    s.orientation = lightcraft_geom::Orientation::Rotate180;
    s.profile.camera_local_tone = false;
    let off = render(&img, &info, &s, &req).image;
    s.profile.camera_local_tone = true;
    let on = render(&img, &info, &s, &req).image;
    let gain = |x: usize| column(&on, x) / column(&off, x).max(1.0);
    assert!(gain(0) > 1.4 && (gain(last) - 1.0).abs() < 0.08, "rotated: {} … {}", gain(0), gain(last));
    // a rendered (non-raw) source never gets it
    let jpeg = SourceInfo { raw: false, ..info.clone() };
    assert!(!lightcraft_pipeline::local_tone::enabled(&jpeg, &s));
}

/// Import learns from the file's header alone whether a raw is an Apple ProRAW carrying its gain
/// table map, which turns Camera local tone mapping on in its defaults (`Photo::camera_defaults`).
/// Another DNG with a map keeps it off (rendering the map runs the scene-linear stage on the CPU).
#[test]
fn probing_a_dng_tells_whether_it_is_a_proraw_with_a_gain_table_map() {
    use lightcraft_raw::gaintable::GainTableMap;
    let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&plain).unwrap();
    raw.color.profile.gain_table_map = Some(GainTableMap {
        points_v: 1,
        points_h: 1,
        points_n: 1,
        spacing_v: 1.0,
        spacing_h: 1.0,
        origin_v: 0.0,
        origin_h: 0.0,
        weights: [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0, 0.0],
        gamma: 1.0,
        gains: vec![2.0],
    });
    // each negative case differs from the ProRAW by one thing: the tone curve, or the camera's make
    raw.metadata.make = Some("Apple".into());
    let no_curve = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    raw.color.profile.tone_curve = Some(lightcraft_raw::profile::ToneCurve { points: vec![[0.0, 0.0], [0.5, 0.3], [1.0, 1.0]] });
    let proraw = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    raw.metadata.make = Some("Example Camera".into());
    let other_camera = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    assert!(probe_bytes("a.dng", &proraw).unwrap().proraw_local_tone, "Apple ProRAW");
    assert!(!probe_bytes("b.dng", &other_camera).unwrap().proraw_local_tone, "another camera's DNG with a map");
    assert!(!probe_bytes("c.dng", &no_curve).unwrap().proraw_local_tone, "Apple without the ProRAW tone curve");
    assert!(!probe_bytes("d.dng", &plain).unwrap().proraw_local_tone, "no map");
}

#[test]
fn unsupported_raw_falls_back_to_embedded_preview() {
    let b = cr3_with_preview(48, 32);
    let p = probe_bytes("x.cr3", &b).unwrap();
    assert_eq!((p.width, p.height, p.kind, p.format.as_str()), (48, 32, MediaKind::Raw, "CR3"));
    let (img, src) = load_bytes(&b, 24).unwrap();
    assert_eq!((img.width, img.height), (24, 16));
    assert!(!src.raw);
    // no preview at all: a clear error, not a panic
    assert!(load_bytes(b"\0\0\0\x18ftypcrx \0\0\0\x01", 24).is_err());
}

/// Issue #10: a raw variant we can't decode imports as "preview only" with the decoder's
/// reason, is rendered as the rendered JPEG it is (not as raw), says so to agents, survives a
/// library reopen, and Reload / Relink clear it once the file decodes (undoably).
#[test]
fn unsupported_raw_imports_as_preview_only_and_survives_reopen() {
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("lc-preview-only-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let path = files.join("DSC_0001.cr3");
    std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
    let mut s = crate::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // the import review already says so
    let scan = s.execute("library.importPreview", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    assert!(scan["candidates"][0]["previewOnly"].as_str().is_some_and(|w| !w.is_empty()), "{scan}");
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    let why = p.preview_only.clone().expect("marked preview only");
    assert!(why.to_uppercase().contains("CR3"), "the decoder's reason: {why}");
    // stamped with the version that decided it, so a later version rechecks it (#662)
    assert_eq!(p.preview_checked, lightcraft_catalog::APP_VERSION);
    assert!(!p.preview_only_stale());
    assert_eq!(p.kind, MediaKind::Raw, "still a raw file (filters, Convert to DNG…)");
    assert!(!p.develops_raw());
    // rendered like the JPEG it is: relative white balance, display tone curve, no raw defaults
    assert_eq!(SourceInfo { native_long: None, native_size: None, ..crate::media::source_info(&p) }, SourceInfo::default());
    assert_eq!(*p.develop, lightcraft_develop::DevelopSettings::default());
    assert!(s.render_job(id, 48, 48, false, true).unwrap().run().rendered.is_ok());
    // agents see it
    let q = s.execute("catalog.query", &json!({"filter": {}})).unwrap();
    assert_eq!(q["photos"][0]["path"], json!(path));
    assert_eq!(q["photos"][0]["previewOnly"], json!(why), "{q}");
    // a sample could help; a session that checks files synchronously looks for no original during a query, so
    // whether this one is there is not known (#650)
    assert!(q["photos"][0]["previewOnlySample"]["url"].is_string(), "{q}");
    assert!(q["photos"][0]["previewOnlySample"]["originalFound"].is_null(), "{q}");
    let i = s.execute("photo.inspect", &json!({"id": id.0})).unwrap();
    assert_eq!(i["preview_only"], json!(why), "{i}");
    // a library reopen keeps it
    s.persist().unwrap();
    drop(s);
    let mut s = crate::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().preview_only.as_deref(), Some(why.as_str()));
    assert_eq!(s.catalog.photo(id).unwrap().preview_checked, lightcraft_catalog::APP_VERSION);
    // the file decodes now (here: replaced by a DNG): Reload clears it, undo brings it back
    std::fs::write(&path, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata::default())).unwrap();
    let r = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["reloaded"], json!([id.0]), "{r}");
    assert!(s.catalog.photo(id).unwrap().develops_raw());
    assert_eq!(s.catalog.photo(id).unwrap().preview_checked, "", "the stamp goes with the flag");
    assert!(crate::media::source_info(s.catalog.photo(id).unwrap()).raw);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().preview_only.as_deref(), Some(why.as_str()));
    assert_eq!(s.catalog.photo(id).unwrap().preview_checked, lightcraft_catalog::APP_VERSION);
    // relinking to a file that decodes clears it too
    let dng = files.join("DSC_0001.dng");
    std::fs::write(&dng, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata::default())).unwrap();
    s.execute("photo.relink", &json!({"id": id.0, "path": dng.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().preview_only, None);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw whose TIFF shell holds only a small RGB image (IFD0) next to a private block, as Exif
/// declares a picture 25x its size.
fn tiff_shell(w: u32, h: u32, shell: bool) -> Vec<u8> {
    use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
    ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
    ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
    ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
    ifd0.set(t::PHOTOMETRIC, Value::Short(vec![2]));
    ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
    ifd0.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![px] });
    ifd0.set_child(
        t::EXIF_IFD,
        IfdBuilder::new().with(t::PIXEL_X_DIMENSION, Value::Long(vec![w * 25])).with(t::PIXEL_Y_DIMENSION, Value::Long(vec![h * 25])),
    );
    let mut b = TiffWriter::default().write(&[ifd0]).unwrap();
    if shell {
        b.extend(std::iter::repeat_n(0x5au8, (w * h * 625 / 8) as usize + 100));
    }
    b
}

/// A TIFF raw whose only image is a small thumbnail used to open as a plain image of that size
/// ("a 150 MP file renders 296x220"), with nothing saying so. Now it is recognised as a raw we can't
/// decode: preview only, with the reason, still showing that image.
#[test]
fn thumbnail_only_tiff_raw_is_preview_only_not_a_plain_image() {
    let b = tiff_shell(24, 16, true);
    let p = probe_bytes("IMG_0001.IIQ", &b).unwrap();
    assert_eq!((p.kind, p.format.as_str(), p.width, p.height), (MediaKind::Raw, "IIQ", 24, 16));
    let why = p.preview_only.expect("marked preview only");
    assert!(why.contains("600x400") && why.contains("24x16"), "{why}");
    let (img, src) = load_bytes(&b, 12).unwrap();
    assert_eq!((img.width, img.height, src.raw), (12, 8, false));
    assert!(embedded_preview_srgb(&b, 12).is_some());
    // the same pixels without the private block are a small ordinary image
    let plain = probe_bytes("small.tif", &tiff_shell(24, 16, false)).unwrap();
    assert_eq!((plain.kind, plain.preview_only, plain.width, plain.height), (MediaKind::Image, None, 24, 16));
    assert!(lightcraft_raw::probe(&tiff_shell(24, 16, false)).is_none());

    // TIFFs preserving camera Make tags (SONY, NIKON, etc.) are ordinary images, not raws (#281)
    for make in ["SONY", "NIKON CORPORATION", "PENTAX", "RICOH", "SAMSUNG"] {
        use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![24]));
        ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![16]));
        ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
        ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
        ifd0.set(t::PHOTOMETRIC, Value::Short(vec![2]));
        ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
        ifd0.set(t::MAKE, Value::Ascii(make.into()));
        let px: Vec<u8> = (0..24 * 16).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
        ifd0.set_image(ImageData::Strips { rows_per_strip: 16, strips: vec![px] });
        let bytes = TiffWriter::default().write(&[ifd0]).unwrap();
        let p = probe_bytes("photo.tif", &bytes).unwrap();
        assert_eq!((p.kind, p.preview_only, p.width, p.height), (MediaKind::Image, None, 24, 16), "make: {make}");
        let (img, src) = load_bytes(&bytes, 24).unwrap();
        assert_eq!((img.width, img.height, src.raw), (24, 16, false), "make: {make}");
    }
}

/// Recognised raw containers we can't decode (an MRW whose block header is damaged here; its preview's first
/// byte is overwritten, as in real MRW files) import as preview only with the JPEG's size, instead of failing.
#[test]
fn undecodable_container_with_a_preview_imports_as_preview_only() {
    let px: Vec<u8> = (0..40 * 30).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
    let mut jpeg = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    jpeg[0] = 0x02;
    let mut f = b"\0MRM\0\x01\0\0".to_vec();
    f.extend(std::iter::repeat_n(0x11u8, 300));
    f.extend_from_slice(&jpeg);
    f.extend(std::iter::repeat_n(0x22u8, 300));
    let p = probe_bytes("A.MRW", &f).unwrap();
    assert_eq!((p.kind, p.format.as_str(), p.width, p.height), (MediaKind::Raw, "MRW", 40, 30));
    assert!(p.preview_only.is_some_and(|w| w.contains("Mrw")));
    let (img, src) = load_bytes(&f, 20).unwrap();
    assert_eq!((img.width, img.height, src.raw), (20, 15, false));
    // without a JPEG: a clear error
    let e = probe_bytes("A.MRW", b"\0MRM\0\x01\0\0 nothing here").unwrap_err();
    assert!(e.contains("without an embedded preview"), "{e}");
}

/// Issue #1275: an uncompressed Leaf MOS (IFD0 is the 16-bit mosaic, no Make tag; Leaf's data block `0x8606`
/// holds the preview) imports as a raw shown from its preview, not as a greyscale image of the mosaic.
#[test]
fn uncompressed_leaf_mos_imports_as_a_preview_only_raw() {
    use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let px: Vec<u8> = (0..40 * 30).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
    let jpeg = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    let mos = |leaf_data: bool| {
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![16]));
        ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![12]));
        ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
        ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
        ifd0.set(t::PHOTOMETRIC, Value::Short(vec![1]));
        ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
        ifd0.set_image(ImageData::Tiles { tile_width: 16, tile_height: 12, tiles: vec![vec![0x30; 16 * 12 * 2]] });
        if leaf_data {
            ifd0.set(0x8606, Value::Undefined([&b"PKTS\0\0\0\x01"[..], &jpeg].concat()));
        }
        TiffWriter::default().write(&[ifd0]).unwrap()
    };
    let p = probe_bytes("aptus22.mos", &mos(true)).unwrap();
    assert_eq!((p.kind, p.format.as_str(), p.width, p.height), (MediaKind::Raw, "MOS", 40, 30));
    assert!(p.preview_only.is_some_and(|why| !why.is_empty()));
    let (img, src) = load_bytes(&mos(true), 20).unwrap();
    assert_eq!((img.width, img.height, src.raw), (20, 15, false));
    // the same grey image without Leaf's block is an ordinary 16-bit TIFF
    let plain = probe_bytes("grey.tif", &mos(false)).unwrap();
    assert_eq!((plain.kind, plain.preview_only, plain.width, plain.height), (MediaKind::Image, None, 16, 12));
}

/// A GoPro GPR (DNG with VC-5 coded data, no preview anywhere) still imports, described from its
/// headers; loading it says what is wrong instead of naming a bare TIFF compression number.
#[test]
fn gopro_vc5_dng_imports_and_fails_to_load_with_a_clear_reason() {
    use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let mut ifd = IfdBuilder::new();
    ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    ifd.set(t::IMAGE_WIDTH, Value::Long(vec![32]));
    ifd.set(t::IMAGE_LENGTH, Value::Long(vec![16]));
    ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
    ifd.set(t::PHOTOMETRIC, Value::Short(vec![32803]));
    ifd.set(t::COMPRESSION, Value::Short(vec![9]));
    ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
    ifd.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
    ifd.set_image(ImageData::Tiles { tile_width: 32, tile_height: 16, tiles: vec![vec![0x5au8; 400]] });
    let f = TiffWriter::default().write(&[ifd]).unwrap();
    let p = probe_bytes("GOPR0001.GPR", &f).unwrap();
    assert_eq!((p.kind, p.preview_only, p.width, p.height), (MediaKind::Raw, None, 32, 16));
    let e = load_bytes(&f, 16).unwrap_err();
    assert!(e.contains("GoPro VC-5") && e.contains("not decoded yet"), "{e}");
}

#[test]
fn a_damaged_raw_without_a_preview_is_not_called_unsupported() {
    let err = |e| super::probe::no_preview_error(&preview_reason(b"x", e).unwrap_or_default());
    let damaged = err(lightcraft_raw::RawError::Corrupt("bad strip".into()));
    assert!(damaged.contains("bad strip") && !damaged.contains("unsupported") && !damaged.contains("corrupt raw data"), "{damaged}");
    assert!(err(lightcraft_raw::RawError::Unsupported("odd variant".into())).starts_with("unsupported raw (odd variant)"));
}

/// Any failure of a recognised raw (not only an unsupported variant) can fall back to its preview;
/// CR3 keeps its own wording.
#[test]
fn decode_failures_of_recognised_raws_may_fall_back_to_the_preview() {
    use lightcraft_raw::RawError;
    let cr3 = b"\0\0\0\x18ftypcrx \0\0\0\x01";
    assert_eq!(preview_reason(b"x", RawError::Unsupported("x".into())), Ok("x".to_string()));
    assert!(preview_reason(b"x", RawError::Corrupt("bad strip".into())).is_ok_and(|w| w.contains("bad strip")));
    assert!(preview_reason(b"x", RawError::Limit("too big")).is_ok());
    assert!(preview_reason(b"x", RawError::Tiff(craft_tiff::TiffError::MissingTag(256))).is_ok());
    assert!(preview_reason(b"x", RawError::NotRaw).is_err());
    assert!(preview_reason(cr3, RawError::Corrupt("bad".into())).is_ok_and(|w| w.starts_with("CR3 ")));
    let damaged = |bytes: &[u8], e| preview_reason(bytes, e).is_ok_and(|w| preview_only_damaged(&w));
    assert!(damaged(b"x", RawError::Corrupt("bad strip".into())));
    assert!(damaged(b"x", RawError::Tiff(craft_tiff::TiffError::Truncated(8))));
    assert!(!damaged(b"x", RawError::Unsupported("x".into())));
    assert!(!damaged(b"x", RawError::Limit("too big")));
    assert!(!damaged(b"x", RawError::Tiff(craft_tiff::TiffError::MissingTag(256))));
    assert!(!damaged(cr3, RawError::Corrupt("bad".into())));
}

/// Issue #6955: pinned `craft-libs` reports some size limits and decoder layout assumptions through
/// `RawError::Corrupt`; they must not be presented to the user as file damage.
#[test]
fn non_damage_corrupt_messages_are_not_classified_as_damaged() {
    use lightcraft_raw::RawError;
    let cr3 = b"\0\0\0\x18ftypcrx \0\0\0\x01";
    let damaged = |bytes: &[u8], e| preview_reason(bytes, e).is_ok_and(|w| preview_only_damaged(&w));
    assert!(!damaged(b"x", RawError::Corrupt("a lossy JPEG of 12000 × 8000 × 3 would exceed the 268435456 output samples allowed".into())));
    assert!(!damaged(b"x", RawError::Corrupt("the tile grid is much larger than the image".into())));
    assert!(!damaged(b"x", RawError::Corrupt("ARW6: tiles do not cover the image".into())));
    assert!(!damaged(b"x", RawError::Corrupt("ARW6: tiles overlap".into())));
    assert!(!damaged(cr3, RawError::Corrupt("truncated tile table".into())));
    assert!(damaged(b"x", RawError::Corrupt("bad strip".into())));
    assert!(damaged(b"x", RawError::Corrupt("lossy JPEG tile: invalid marker".into())));
    assert!(damaged(b"x", RawError::Corrupt("ARW6: truncated tile table".into())));
    assert!(damaged(b"x", RawError::Tiff(craft_tiff::TiffError::Truncated(8))));
    // the import error for such a reason is "unsupported" without the internal prefix
    let err = |e| super::probe::no_preview_error(&preview_reason(b"x", e).unwrap_or_default());
    let overlap = err(RawError::Corrupt("ARW6: tiles overlap".into()));
    assert_eq!(overlap, "unsupported raw (ARW6: tiles overlap) without an embedded preview");
    assert!(err(RawError::Limit("too big")).starts_with("unsupported raw (") && !err(RawError::Limit("too big")).contains("corrupt raw data"));
}

/// A sample file is asked for only where one helps: the stored reason of an unsupported variant (CR3 too) reads
/// back as one; that of every other decoder failure (damage, an invalid structure, a size limit, any CR3 failure),
/// also as earlier versions stored it, or a codec refused for licensing does not.
#[test]
fn a_sample_is_asked_for_only_for_an_unsupported_variant() {
    use super::{PreviewOnlyCause as Cause, preview_only_cause, raw_sample_wanted};
    use craft_tiff::TiffError;
    use lightcraft_raw::RawError;
    let cr3: &[u8] = b"\0\0\0\x18ftypcrx \0\0\0\x01";
    let stored = |bytes: &[u8], e: RawError| preview_reason(bytes, e).unwrap();
    for (bytes, why) in [(&b"x"[..], "compression 99"), (cr3, "CR3 without a Bayer raw track")] {
        let why = stored(bytes, RawError::Unsupported(why.into()));
        assert_eq!(preview_only_cause(&why), Cause::Variant, "{why}");
        assert!(raw_sample_wanted(&why), "{why}");
    }
    let failures = [
        RawError::Corrupt("bad strip".into()),
        RawError::Limit("lossless JPEG frame larger than expected"),
        RawError::Tiff(TiffError::Truncated(4096)),
        RawError::Tiff(TiffError::Invalid("IFD loop".into())),
        RawError::Tiff(TiffError::Limit("too many IFDs")),
        RawError::Tiff(TiffError::MissingTag(273)),
        RawError::Tiff(TiffError::NotTiff),
    ];
    for (bytes, e) in failures.iter().map(|e| (&b"x"[..], e.clone())).chain(failures.iter().chain([&RawError::NotRaw]).map(|e| (cr3, e.clone()))) {
        let why = stored(bytes, e.clone());
        assert_ne!(preview_only_cause(&why), Cause::Variant, "{e:?}: {why}");
        assert!(!raw_sample_wanted(&why), "{e:?}: {why}");
    }
    // whatever says the file is damaged (`previewOnlyDamaged`) reads back as damaged
    for e in [RawError::Corrupt("bad strip".into()), RawError::Tiff(TiffError::Truncated(4096))] {
        let why = stored(b"x", e.clone());
        assert!(preview_only_damaged(&why), "{e:?}");
        assert_eq!(preview_only_cause(&why), Cause::Damaged, "{e:?}");
    }
    // reasons stored by earlier versions that say the same don't start asking either
    for why in [
        "data truncated at offset 4096",
        "resource limit exceeded: too many IFDs",
        "missing required tag 273",
        "CR3 data truncated at offset 8",
        "CR3 not a recognised raw file",
    ] {
        assert!(!raw_sample_wanted(why), "{why}");
    }
    let licensed = stored(b"x", RawError::Unsupported("Nikon High Efficiency NEF (HE / HE★, no public specification)".into()));
    assert_eq!(preview_only_cause(&licensed), Cause::Licensed);
    assert!(!raw_sample_wanted(&licensed));
}

/// `catalog.query` gives automation the same answer as the notice: where to send a sample of an unsupported
/// variant, and none for a damaged raw or one over a size limit.
#[test]
fn catalog_query_offers_no_sample_link_for_a_damaged_raw() {
    use serde_json::json;
    let mut s = crate::Session::with_demo();
    let id = s.visible_cloned()[0];
    let mark = |s: &mut crate::Session, why: String| {
        let p = s.catalog.photo(id).unwrap().clone();
        s.catalog
            .apply(lightcraft_catalog::Op::SetContent {
                id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: p.content_hash.clone(),
                preview_only: Some(why),
                preview_checked: lightcraft_catalog::APP_VERSION.into(),
            })
            .unwrap();
    };
    let query = |s: &mut crate::Session| {
        let q = s.execute("catalog.query", &json!({"filter": {}})).unwrap();
        q["photos"].as_array().unwrap().iter().find(|p| p["id"] == json!(id.0)).cloned().unwrap()
    };
    mark(&mut s, preview_reason(b"x", lightcraft_raw::RawError::Unsupported("compression 99".into())).unwrap());
    let variant = query(&mut s);
    assert!(variant["previewOnlySample"]["guidance"].as_str().is_some_and(|g| g.contains("CC0")), "{variant}");
    assert_eq!(variant["previewOnlySample"]["originalFound"], json!(true), "a demo photo is always there: {variant}");
    mark(&mut s, preview_reason(b"x", lightcraft_raw::RawError::Corrupt("bad strip".into())).unwrap());
    let damaged = query(&mut s);
    assert_eq!(damaged["previewOnlyDamaged"], json!(true), "{damaged}");
    assert!(damaged["previewOnlySample"].is_null(), "{damaged}");
    mark(&mut s, preview_reason(b"x", lightcraft_raw::RawError::Limit("lossless JPEG frame larger than expected")).unwrap());
    let over_limit = query(&mut s);
    assert!(over_limit["previewOnlySample"].is_null(), "{over_limit}");
}

/// `catalog.query` offers a sample of an eligible file-backed raw whatever is known of its original, and says
/// apart whether that original was found (`originalFound`), without any query waiting on the file system: a
/// first check that hangs doesn't hold the page and answers null, a missing original false, one found again
/// true; a session that checks synchronously checks nothing during a query (null), and an ineligible row is never
/// asked about (#650).
#[test]
fn catalog_query_says_apart_whether_a_sample_helps_and_the_original_was_found() {
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};
    let mut s = crate::Session::with_demo();
    let ids = s.visible_cloned();
    let (variant, damaged) = (ids[0], ids[1]);
    let (here, broken) = ("/volume/DSC_0001.cr3".to_owned(), "/volume/DSC_0002.cr3".to_owned());
    for (id, path, why) in [
        (variant, &here, lightcraft_raw::RawError::Unsupported("compression 99".into())),
        (damaged, &broken, lightcraft_raw::RawError::Corrupt("bad strip".into())),
    ] {
        let p = s.catalog.photo(id).unwrap().clone();
        let source = lightcraft_catalog::Source::File { path: path.clone() };
        s.catalog.apply(lightcraft_catalog::Op::Relink { id, file_name: "f.cr3".into(), source, format: None, kind: None }).unwrap();
        let preview_only = Some(preview_reason(b"x", why).unwrap());
        let (width, height, file_size, content_hash) = (p.width, p.height, p.file_size, p.content_hash.clone());
        let preview_checked = lightcraft_catalog::APP_VERSION.into();
        s.catalog.apply(lightcraft_catalog::Op::SetContent { id, width, height, file_size, content_hash, preview_only, preview_checked }).unwrap();
    }
    // the probe says whether the original is there, holds its first check while `gate` is set, and records who asked
    let there = Arc::new(AtomicBool::new(true));
    let gate: Arc<Mutex<Option<mpsc::Receiver<()>>>> = Arc::default();
    let asked: Arc<Mutex<Vec<(String, std::thread::ThreadId)>>> = Arc::default();
    let (t, g, a) = (there.clone(), gate.clone(), asked.clone());
    s.media.availability.set_probe(Arc::new(move |path: &str| {
        a.lock().unwrap().push((path.to_owned(), std::thread::current().id()));
        if let Some(wait) = g.lock().unwrap().take() {
            let _ = wait.recv_timeout(Duration::from_secs(60));
        }
        t.load(Ordering::SeqCst)
    }));
    // the eligible row always has its sample, the damaged one never; the answer is whether the original was found
    let sample = |s: &mut crate::Session| {
        let q = s.execute("catalog.query", &json!({"filter": {}})).unwrap();
        let row = |id: lightcraft_catalog::PhotoId| q["photos"].as_array().unwrap().iter().find(|p| p["id"] == json!(id.0)).cloned().unwrap();
        assert!(row(damaged)["previewOnlySample"].is_null(), "{q}");
        assert!(row(variant)["previewOnlySample"]["url"].is_string(), "{q}");
        row(variant)["previewOnlySample"]["originalFound"].as_bool()
    };
    let me = std::thread::current().id();
    // synchronous (CLI, headless MCP): nothing is checked during the query, so nothing is known
    assert_eq!(sample(&mut s), None, "not checked");
    assert!(asked.lock().unwrap().is_empty(), "{:?}", asked.lock().unwrap());
    // background (the app): the first check hangs on a sleeping share; the page comes back at once without a sample
    s.media.availability.run_in_background(Arc::new(|| {}));
    let (release, wait) = mpsc::channel();
    *gate.lock().unwrap() = Some(wait);
    assert_eq!(sample(&mut s), None, "unknown is not online");
    let until = |s: &crate::Session, want: Option<bool>| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while s.media.availability.known(&here) != want && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(s.media.availability.known(&here), want);
    };
    release.send(()).unwrap();
    until(&s, Some(true));
    assert_eq!(sample(&mut s), Some(true), "found there");
    // the drive is unplugged, then plugged back in
    there.store(false, Ordering::SeqCst);
    s.media.availability.invalidate(&here);
    assert_ne!(sample(&mut s), Some(true), "being checked again");
    until(&s, Some(false));
    assert_eq!(sample(&mut s), Some(false), "missing");
    there.store(true, Ordering::SeqCst);
    s.media.availability.invalidate(&here);
    until(&s, Some(true));
    assert_eq!(sample(&mut s), Some(true), "found back");
    let asked = asked.lock().unwrap();
    assert!(asked.iter().all(|(path, _)| *path == here), "only the eligible original is looked for: {asked:?}");
    assert!(asked.iter().all(|(_, thread)| *thread != me), "never by the query itself: {asked:?}");
}

#[test]
fn quick_jobs_show_embedded_previews_then_cached_renders() {
    use crate::media::QuickSource;
    let dir = std::env::temp_dir().join(format!("lc-quick-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.cr3");
    std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    // loupe: an unedited raw opens on its embedded preview…
    let q = s.quick_view_job(id, 1600, true).unwrap().run();
    assert_eq!(q.quick, Some(QuickSource::Embedded));
    let img = q.rendered.unwrap().image;
    assert_eq!((img.width, img.height), (96, 64));
    // …and once the loupe has rendered it, on that render (any size)
    let full = s.loupe_job(id, 48, 32, true).unwrap().run();
    assert!(full.rendered.is_ok() && full.quick.is_none());
    let q = s.quick_view_job(id, 1600, true).unwrap().run();
    assert_eq!(q.quick, Some(QuickSource::Cached));
    assert_eq!(q.rendered.unwrap().image.width, 48);
    // grid: embedded first, then the real thumbnail (final, with the thumbnail job's key)
    let job = s.thumb_job(id, 128).unwrap();
    let q = s.quick_thumb_job(&job).unwrap().run();
    assert_eq!((q.quick, q.key), (Some(QuickSource::Embedded), job.key));
    drop(job.clone().run());
    assert_eq!(s.quick_thumb_job(&job).unwrap().run().quick, Some(QuickSource::Cached));
    // an edited raw: no embedded stand-in (it wouldn't show the edit)
    s.execute("library.select", &serde_json::json!({"ids": [id.0]})).unwrap();
    s.execute("develop.set", &serde_json::json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let job = s.thumb_job(id, 128).unwrap();
    assert!(s.quick_thumb_job(&job).is_none());
    assert_eq!(s.quick_view_job(id, 1600, true).unwrap().run().quick, Some(QuickSource::Small));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #1448: the grid renders nothing behind an unedited raw's quick thumbnail, so when the
/// embedded preview can't be read (and nothing is cached) the quick job itself must render the
/// raw, or the cell stays empty for good ("no quick preview").
#[test]
fn a_quick_thumbnail_without_an_embedded_preview_renders_the_raw() {
    use crate::media::QuickSource;
    let dir = std::env::temp_dir().join(format!("lc-quick-none-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.cr3");
    std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    s.media.preview_loader = Some(std::sync::Arc::new(|_: &str, _| None));
    let job = s.thumb_job(id, 128).unwrap();
    let q = s.quick_thumb_job(&job).unwrap().run();
    assert_eq!((q.quick, q.key), (Some(QuickSource::Small), job.key));
    assert!(q.rendered.is_ok(), "{:?}", q.rendered.err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Sony ARW of `model`: a 64 × 48 uncompressed 14-bit CFA strip in a SubIFD (as `crates/raw/tests/it/vendor_robust.rs`
/// lays it out) whose IFD carries the full-frame 16–35 mm distortion table (tag 0x7037).
fn sony_arw(model: &str) -> Vec<u8> {
    use craft_tiff::tags::{self as t, photometric};
    use craft_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
    // 3:2, the aspect Sony's lens opcodes are limited to
    let (w, h) = (72u32, 48u32);
    let mut raw = IfdBuilder::new();
    raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    raw.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
    raw.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
    raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![14]));
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::CFA]));
    raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
    raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
    raw.set(0x7037, Value::SShort(vec![16, 0, 2, 7, 16, 28, 43, 61, 83, 109, 139, 175, 217, 267, 325, 395, 479]));
    // the as-shot balance (WB_RGGBLevels)
    raw.set(0x7313, Value::SShort(vec![1024; 4]));
    raw.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![2000u16.to_le_bytes().repeat((w * h) as usize)] });
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("SONY".into()));
    ifd0.set(t::MODEL, Value::Ascii(model.into()));
    ifd0.add_sub_ifd(raw);
    TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
}

/// Sony's embedded distortion correction is on by default: an ARW of a verified body imports with "Enable Lens
/// Corrections" on and still counts as unedited; another body's tables aren't read, so its correction is off.
#[test]
fn arw_with_lens_data_imports_with_profile_corrections_on() {
    let dir = std::env::temp_dir().join(format!("lc-arw-lens-default-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = crate::Session::new().with_fs();
    for (model, on) in [("ILCE-7RM6", true), ("ILCE-7M4", false)] {
        let path = dir.join(format!("{model}.arw"));
        std::fs::write(&path, sony_arw(model)).unwrap();
        let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
        let p = s.catalog.photo(lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap())).unwrap();
        assert_eq!((p.format.as_str(), p.embedded_lens.is_some(), p.develop.optics.lens_profile), ("ARW", on, on), "{model}");
        assert!(!p.is_edited(), "{model}: as imported");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Sony α7CR's exposure offset came after V22's curve, so it has a process of its own (V49): a photo saved on an
/// earlier one, edited or not, keeps its pixels when it is opened again, from the file or from the facts stored with a
/// smart preview, and updating it applies the offset. A DNG states its own exposure and gets none.
#[test]
fn the_a7cr_offset_waits_for_process_v49() {
    use lightcraft_develop::{DevelopSettings, ProcessVersion};
    use lightcraft_pipeline::{RenderRequest, SourceInfo};
    use lightcraft_raw::dcp::DcpProfile;
    let render = |src: &lightcraft_raster::Rgb32f, info: &SourceInfo, exposure: f64, process: u32| {
        let mut s = DevelopSettings { process: ProcessVersion(process), ..Default::default() };
        s.light.exposure = exposure;
        lightcraft_pipeline::render(src, info, &s, &RenderRequest::fit(48, 48)).image.data
    };
    let dcp = |raw: &lightcraft_raw::RawImage| DcpProfile {
        name: "No curve".into(),
        camera_model: "ILCE-7CR".into(),
        color: lightcraft_raw::ColorData { profile: Default::default(), ..raw.color.clone() },
        default_black_render: 0,
    };
    let arw = sony_arw("ILCE-7CR");
    let raw = lightcraft_raw::decode(&arw).unwrap();
    assert_eq!(raw.format, lightcraft_raw::RawFormat::Arw);
    let (src, info) = super::load_bytes_with(&arw, 96, Some(&dcp(&raw))).unwrap();
    assert_eq!((info.default_tone, info.default_tone_later), (Some(0.0), 0.35));
    let (stored_src, _, stored) = crate::smart::decode(&crate::smart::encode(&src, Some(&info)).unwrap()).unwrap();
    let stored = stored.unwrap();
    assert_eq!((stored.default_tone, stored.default_tone_later), (Some(0.0), 0.35));
    for (what, src, info) in [("file", &src, &info), ("stored facts", &stored_src, &stored)] {
        let before = SourceInfo { default_tone_later: 0.0, ..info.clone() };
        for exposure in [0.0, 0.5] {
            // 42 to 47 name no process and render as V41
            for process in [18, 37, 41, 48] {
                assert!(render(src, info, exposure, process) == render(src, &before, exposure, process), "{what}, {exposure} EV, process {process}");
            }
            let (old, new) = (render(src, info, exposure, 48), render(src, info, exposure, 49));
            let mid = old.len() / 2;
            assert!((8..200).contains(&old[mid][1]) && new[mid][1] > old[mid][1], "{what}, {exposure} EV: {:?} to {:?}", old[mid], new[mid]);
        }
    }
    // LightCraft's own DNG of it, through the same profile
    let dng = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    let info = super::load_bytes_with(&dng, 96, Some(&dcp(&raw))).unwrap().1;
    assert_eq!((info.default_tone, info.default_tone_later), (Some(0.0), 0.0));
}

/// A library in a fresh folder with one α7CR raw, `a.arw`, developed with an imported profile that has no tone curve.
fn a7cr_library(name: &str) -> (std::path::PathBuf, crate::Session, lightcraft_catalog::PhotoId) {
    use lightcraft_catalog::PhotoId;
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("lc-a7cr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.arw");
    std::fs::write(&path, sony_arw("ILCE-7CR")).unwrap();
    let xyz_to_cam = lightcraft_raw::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]]);
    let profile = lightcraft_raw::dcp::DcpProfile {
        name: "No curve".into(),
        camera_model: "Sony ILCE-7CR".into(),
        color: lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(xyz_to_cam), None], ..Default::default() },
        default_black_render: 0,
    };
    std::fs::write(dir.join("p.dcp"), lightcraft_raw::dcp::write_dcp(&profile).unwrap()).unwrap();
    let mut s = crate::Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    let r = s.execute("profile.import", &json!({"paths": [dir.join("p.dcp").to_string_lossy()]})).unwrap();
    let dcp = r["imported"][0]["id"].as_str().unwrap().to_string();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": dcp})).unwrap();
    (dir, s, id)
}

/// Saves an edit of the photo on `process`.
fn edit_on(s: &mut crate::Session, id: lightcraft_catalog::PhotoId, process: lightcraft_develop::Process) {
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    (d.light.exposure, d.process) = (0.3, process.version());
    s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
}

/// [`a7cr_library`] with a virtual copy (second), both as if they had always been on V41: nothing uses the offset.
fn a7cr_pair(name: &str) -> (std::path::PathBuf, crate::Session, [lightcraft_catalog::PhotoId; 2]) {
    use serde_json::json;
    let (dir, mut s, id) = a7cr_library(name);
    let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    for id in [id, copy] {
        edit_on(&mut s, id, lightcraft_develop::Process::V41);
        change(&mut s, id, |p| (p.history, p.versions) = Default::default());
    }
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    (dir, s, [id, copy])
}

/// Changes a photo's stored record directly.
fn change(s: &mut crate::Session, id: lightcraft_catalog::PhotoId, f: impl FnOnce(&mut lightcraft_catalog::Photo)) {
    use lightcraft_catalog::Op;
    let mut p = (**s.catalog.photo(id).unwrap()).clone();
    f(&mut p);
    s.catalog.apply(Op::Batch { ops: vec![Op::RemovePhoto { id }, Op::AddPhoto { photo: Box::new(p) }] }).unwrap();
}

fn on_process(d: &lightcraft_develop::DevelopSettings, process: lightcraft_develop::Process) -> Arc<lightcraft_develop::DevelopSettings> {
    Arc::new(lightcraft_develop::DevelopSettings { process: process.version(), ..d.clone() })
}

/// Convert to DNG relinks a photo and its virtual copies, and a DNG doesn't get the α7CR's exposure offset. When any look
/// of one of them has it (the edit, Before, a version, a History step), the group is skipped with the reason and keeps its
/// file and its pixels. Without one it converts, and renders as before.
#[test]
fn convert_to_dng_skips_a_photo_whose_a7cr_offset_would_be_lost() {
    use lightcraft_catalog::{HistoryStep, Photo, Version};
    use lightcraft_develop::{DevelopSettings, Process};
    use serde_json::json;
    let v49 = |p: &Photo| on_process(&p.develop, Process::V49);
    let step = |p: &Photo| HistoryStep { settings: v49(p), ..serde_json::from_value(json!({"label": "x", "settings": {}})).unwrap() };
    // (Before is the import look in the photo's own process, whatever profile the edit has now)
    let import_look = |p: &mut Photo| {
        p.import_look = Some(p.develop.clone());
        p.develop = Arc::new(DevelopSettings { process: Process::V49.version(), ..Default::default() });
    };
    type Change<'a> = &'a dyn Fn(&mut Photo);
    let changes: [(&str, Change); 4] = [
        ("current edit", &|p| p.develop = v49(p)),
        ("version “kept”", &|p| p.versions.push(Version { name: "kept".into(), created: String::new(), settings: v49(p), auto: false })),
        ("History", &|p| p.history.push(step(p))),
        ("Before image", &import_look),
    ];
    let render = |s: &mut crate::Session, id| s.render_job(id, 48, 48, false, true).unwrap().run().rendered.unwrap().image.data;
    let refused = |s: &mut crate::Session, dir: &std::path::Path, ids: [lightcraft_catalog::PhotoId; 2], look: &str, named: usize| {
        let before = ids.map(|p| render(s, p));
        let r = s.execute("photo.convertToDng", &json!({"ids": [ids[0].0]})).unwrap();
        assert_eq!(r["converted"], json!([]), "{look}: {r}");
        let reason = r["skipped"][0][1].as_str().unwrap();
        assert!(reason.contains("exposure offset") && reason.contains(&format!("the {look} of")), "{look}: {reason}");
        assert!(reason.contains(&format!("(photo {})", ids[named].0)), "{look}: {reason}");
        assert_eq!(ids.map(|p| s.catalog.photo(p).unwrap().format.clone()), ["ARW", "ARW"]);
        assert!(ids.map(|p| render(s, p)) == before);
        assert!(!dir.join("a.dng").exists(), "{look}: nothing is written");
    };
    for (look, make) in changes {
        for changed in [0, 1] {
            let (dir, mut s, ids) = a7cr_pair("dng");
            change(&mut s, ids[changed], make);
            refused(&mut s, &dir, ids, look, changed);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    let (dir, mut s, ids) = a7cr_pair("dng");
    // a Before chosen by hand
    let chosen = on_process(&s.catalog.photo(ids[0]).unwrap().develop, Process::V49);
    s.before.insert(ids[0], chosen);
    refused(&mut s, &dir, ids, "Before image", 0);
    s.before.clear();
    let before = ids.map(|p| render(&mut s, p));
    let r = s.execute("photo.convertToDng", &json!({"ids": [ids[0].0]})).unwrap();
    assert_eq!((r["converted"].as_array().unwrap().len(), &r["skipped"]), (1, &json!([])), "{r}");
    assert_eq!(ids.map(|p| s.catalog.photo(p).unwrap().format.clone()), ["DNG", "DNG"]);
    assert!(ids.map(|p| render(&mut s, p)) == before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The camera is judged by the very bytes that become the DNG: a read that fails once doesn't let the photo through.
#[test]
fn convert_to_dng_judges_the_a7cr_by_the_bytes_it_converts() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let (dir, mut s, [id, _]) = a7cr_pair("read");
    change(&mut s, id, |p| p.develop = on_process(&p.develop, lightcraft_develop::Process::V49));
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    s.media.file_bytes =
        Some(Arc::new(
            move |path: &str| {
                if count.fetch_add(1, SeqCst) == 0 { Err("try again".into()) } else { std::fs::read(path).map_err(|e| e.to_string()) }
            },
        ));
    for why in ["try again", "exposure offset"] {
        let r = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["converted"], json!([]), "{r}");
        assert!(r["skipped"][0][1].as_str().unwrap().contains(why), "{r}");
        assert!(!dir.join("a.dng").exists());
    }
    assert_eq!(reads.load(SeqCst), 2, "one read each");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The file is read once to convert it, however many virtual copies could have the offset if its camera had one.
#[test]
fn convert_to_dng_reads_a_raw_once_for_all_its_copies() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let reads = [0, 3].map(|copies| {
        let (dir, mut s, id) = a7cr_library(&format!("reads-{copies}"));
        for _ in 0..copies {
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            s.execute("photo.virtualCopy", &json!({})).unwrap();
        }
        // another camera's file: every photo passes the checks before the decoded raw clears them
        std::fs::write(dir.join("a.arw"), sony_arw("ILCE-7M4")).unwrap();
        for p in s.catalog.photos() {
            assert!(crate::cmd::convert::offset_look(&s, p).is_some());
        }
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        s.media.file_bytes = Some(Arc::new(move |path: &str| {
            count.fetch_add(path.ends_with("a.arw") as usize, SeqCst);
            std::fs::read(path).map_err(|e| e.to_string())
        }));
        let r = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["converted"].as_array().unwrap().len(), 1, "{r}");
        assert_eq!(s.catalog.photos().filter(|p| p.format == "DNG").count(), copies + 1);
        let _ = std::fs::remove_dir_all(&dir);
        reads.load(SeqCst)
    });
    assert_eq!(reads, [1, 1], "reads without and with virtual copies");
}

/// Redo doesn't put a photo on its DNG when it has the offset by now: its profile was missing when it was converted and is
/// back since.
#[test]
fn redo_keeps_an_a7cr_original_whose_profile_came_back() {
    use serde_json::json;
    let (dir, mut s, ids) = a7cr_pair("redo");
    change(&mut s, ids[0], |p| p.develop = on_process(&p.develop, lightcraft_develop::Process::V49));
    let profile = s.catalog.photo(ids[0]).unwrap().develop.profile.id.clone();
    let formats = |s: &crate::Session| ids.map(|p| s.catalog.photo(p).unwrap().format.clone());
    s.execute("profile.deleteCamera", &json!({"id": profile})).unwrap();
    assert_eq!(s.catalog.photo(ids[0]).unwrap().develop.profile.id, profile, "the edit still names it");
    let r = s.execute("photo.convertToDng", &json!({"ids": [ids[0].0]})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 1, "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(formats(&s), ["DNG", "DNG"], "without the profile it is redone");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("profile.import", &json!({"paths": [dir.join("p.dcp").to_string_lossy()]})).unwrap();
    assert!(s.media.camera_profile_named(&profile).is_some(), "the same id");
    let err = s.execute("edit.redo", &json!({})).unwrap_err();
    assert!(err.to_string().contains("exposure offset"), "{err}");
    assert_eq!(formats(&s), ["ARW", "ARW"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A DNG export of a photo that has the offset is written with a warning, on V41 without.
#[test]
fn a_dng_export_warns_when_the_a7cr_offset_is_lost() {
    use lightcraft_develop::Process;
    use serde_json::json;
    let (dir, mut s, [id, _]) = a7cr_pair("export");
    for (process, format, warned) in [(Process::V49, "dng", true), (Process::V49, "original", false), (Process::V41, "dng", false)] {
        change(&mut s, id, |p| p.develop = on_process(&p.develop, process));
        let opts = crate::export::ExportOptions::from_json(&json!({"format": format}));
        let file = crate::export::export_photo(&mut s, id, &opts, 1).unwrap();
        assert_eq!(file.exposure_warning.is_some(), warned, "{process:?} {format}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Copy as DNG keeps the raw, with the reason, when the imported photo or its Before has the offset; a sidecar that puts
/// it on V41, or another camera, is converted.
#[test]
fn copy_as_dng_keeps_the_raw_whose_a7cr_offset_would_be_lost() {
    use lightcraft_develop::Process;
    use serde_json::json;
    let (dir, mut s, [id, _]) = a7cr_pair("copy");
    let profile = s.catalog.photo(id).unwrap().develop.profile.id.clone();
    let v41 = s.sidecar_packet_of(&s.catalog.photo(id).unwrap().clone());
    s.presets.push(serde_json::from_value(json!({"id": "dcp", "name": "dcp", "group": "Mine", "settings": {"profile": {"id": profile}}})).unwrap());
    s.import_defaults.raw_preset = Some("dcp".into());
    for (name, model, sidecar, kept) in [("new", "ILCE-7CR", None, true), ("v41", "ILCE-7CR", Some(&v41), false), ("other", "ILCE-7M4", None, false)]
    {
        let card = dir.join(name);
        std::fs::create_dir_all(&card).unwrap();
        // (another size of file, so that it isn't a duplicate of the library's)
        let mut bytes = sony_arw(model);
        bytes.extend(name.bytes());
        std::fs::write(card.join("b.arw"), bytes).unwrap();
        if let Some(packet) = sidecar {
            std::fs::write(card.join("b.xmp"), packet).unwrap();
        }
        let dest = dir.join(format!("{name}-dest"));
        let r = s
            .execute(
                "library.import",
                &json!({"paths": [card.join("b.arw").to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat", "dng": true}),
            )
            .unwrap();
        let p = s.catalog.photo(lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap())).unwrap();
        assert_eq!(p.develop.profile.id, profile, "{name}");
        assert_eq!(p.develop.process.process(), if sidecar.is_some() { Process::V41 } else { Process::LATEST }, "{name}");
        assert_eq!(p.format, if kept { "ARW" } else { "DNG" }, "{name}: {r}");
        assert_eq!(r["notConverted"][0]["reason"].as_str().is_some_and(|why| why.contains("exposure offset")), kept, "{name}: {r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Build Smart Previews leaves the imported profile out, so the α7CR's exposure offset shows only while the original is
/// there: offline, from the smart preview, a photo on V49 looks as on V41.
#[test]
fn a_smart_preview_shows_no_a7cr_offset() {
    use lightcraft_develop::Process;
    use serde_json::json;
    let (dir, mut s, id) = a7cr_library("smart");
    let render = |s: &mut crate::Session, process: Process| {
        edit_on(s, id, process);
        let r = s.render_job(id, 48, 48, false, true).unwrap().run();
        r.rendered.unwrap().image.data
    };
    assert!(render(&mut s, Process::V49) != render(&mut s, Process::V41), "the offset shows from the original");
    let r = s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["built"], 1, "{r}");
    std::fs::rename(dir.join("a.arw"), dir.join("offline.arw")).unwrap();
    s.media.forget(id);
    let state = s.execute("photo.smartPreview", &json!({"id": id.0})).unwrap();
    assert_eq!((&state["smartPreview"], &state["originalOnline"]), (&json!(true), &json!(false)), "{state}");
    let offline = render(&mut s, Process::V49);
    assert!(offline == render(&mut s, Process::V41), "the smart preview has no offset");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An uncompressed Fujifilm X-T4 RAF of 32 × 24 photosites, laid out as `crates/raw/tests/it/vendor_robust.rs` does; the
/// camera's name is in the Exif of its JPEG. The bytes of `serial` after it make it another file.
fn x_t4_raf(serial: u16) -> Vec<u8> {
    use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t};
    let (w, h) = (32u32, 24u32);
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("FUJIFILM".into()));
    ifd0.set(t::MODEL, Value::Ascii("X-T4".into()));
    let exif = [b"Exif\0\0".to_vec(), TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()].concat();
    let jpeg = [&b"\xff\xd8\xff\xe1"[..], &(exif.len() as u16 + 2).to_be_bytes(), &exif, b"\xff\xd9"].concat();
    // the raw block: a little-endian TIFF whose first IFD names the raw IFD, then the as-shot levels (green, red, blue) and the samples
    let entry =
        |tag: u16, kind: u16, count: u32, v: u32| [&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &v.to_le_bytes()].concat();
    let samples: Vec<u8> = (0..w * h).flat_map(|i| (1000 + (i * 5) as u16).to_le_bytes()).collect();
    let levels = 26 + 2 + 12 * 7 + 4;
    let block = [
        b"II*\0\x08\0\0\0\x01\0".to_vec(),
        entry(0xf000, 13, 1, 26),
        vec![0; 4],
        vec![7, 0],
        entry(0xf001, 4, 1, w),
        entry(0xf002, 4, 1, h),
        entry(0xf003, 4, 1, 16),
        entry(0xf007, 4, 1, levels + 12),
        entry(0xf008, 4, 1, samples.len() as u32),
        entry(0xf00a, 4, 1, 64),
        entry(0xf00e, 4, 3, levels),
        vec![0; 4],
        [302u32, 632, 506].iter().flat_map(|v| v.to_le_bytes()).collect(),
        samples,
    ]
    .concat();
    let record = |tag: u16, d: &[u8]| [&tag.to_be_bytes()[..], &(d.len() as u16).to_be_bytes(), d].concat();
    let layout: [u8; 36] = std::array::from_fn(|i| (i % 3) as u8);
    let records =
        [3u32.to_be_bytes().to_vec(), record(0x0100, &[0, h as u8, 0, w as u8]), record(0x0110, &[0, 0, 0, 0]), record(0x0131, &layout)].concat();
    let mut out = b"FUJIFILMCCD-RAW 0201FF000000TEST".to_vec();
    out.resize(160, 0);
    let mut at = 160u32;
    for (i, part) in [&jpeg, &records, &block].into_iter().enumerate() {
        let len = part.len() as u32;
        out[84 + i * 8..92 + i * 8].copy_from_slice(&[at.to_be_bytes(), len.to_be_bytes()].concat());
        out.extend_from_slice(part);
        at += len;
    }
    out.extend_from_slice(&serial.to_le_bytes());
    out
}

/// A library in a fresh folder with the X-T4 raw `a.raf` and a virtual copy of it, both as imported.
fn x_t4_pair(name: &str) -> (std::path::PathBuf, crate::Session, [lightcraft_catalog::PhotoId; 2]) {
    use lightcraft_catalog::PhotoId;
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("lc-x-t4-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.raf"), x_t4_raf(0)).unwrap();
    let mut s = crate::Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [dir.join("a.raf").to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    (dir, s, [id, copy])
}

/// The settings `d` on `process`, with a white balance of their own.
fn typed_white(d: &lightcraft_develop::DevelopSettings, process: lightcraft_develop::Process) -> Arc<lightcraft_develop::DevelopSettings> {
    let mut d = (*on_process(d, process)).clone();
    (d.wb.mode, d.wb.temp, d.wb.tint) = (lightcraft_develop::WbMode::Custom, 6000.0, 5.0);
    Arc::new(d)
}

/// The as-shot white the photo's settings are worked out from, read from its file.
fn white_of(s: &mut crate::Session, id: lightcraft_catalog::PhotoId) -> (f64, f64) {
    s.source_now(id, crate::media::SourceLevel::Thumb).unwrap();
    s.source_info(id).as_shot(&s.develop_of(id).unwrap())
}

/// Convert to DNG relinks a photo and its virtual copies to one DNG, which says one as-shot white: an X-T4 raw's is read
/// another way from V55. When any look of one of them (the edit, Before, a version, a History step) has a white balance
/// of its own on the other side of V55 than the photo, the group is skipped with the reason and keeps its file.
#[test]
fn convert_to_dng_skips_a_photo_whose_x_t4_white_would_be_read_another_way() {
    use lightcraft_catalog::{HistoryStep, Photo, Version};
    use lightcraft_develop::Process;
    use serde_json::json;
    type Change<'a> = &'a dyn Fn(&mut Photo, Process);
    let step = |p: &Photo, on| HistoryStep {
        settings: typed_white(&p.develop, on),
        ..serde_json::from_value(json!({"label": "x", "settings": {}})).unwrap()
    };
    let changes: [(&str, Change); 3] = [
        ("current edit", &|p, on| p.develop = typed_white(&p.develop, on)),
        ("version “kept”", &|p, on| {
            p.versions.push(Version { name: "kept".into(), created: String::new(), settings: typed_white(&p.develop, on), auto: false })
        }),
        ("History", &|p, on| p.history.push(step(p, on))),
    ];
    // (the photo's process, the other look's)
    let sides = [(Process::V55, Process::V49), (Process::V49, Process::V55)];
    let pair = |own: Process| {
        let (dir, mut s, ids) = x_t4_pair("convert");
        for id in ids {
            change(&mut s, id, |p| (p.develop, p.history, p.versions) = (on_process(&p.develop, own), Default::default(), Default::default()));
        }
        (dir, s, ids)
    };
    let refused = |s: &mut crate::Session, dir: &std::path::Path, ids: [lightcraft_catalog::PhotoId; 2], look: &str, named: usize| {
        let before = ids.map(|p| white_of(s, p));
        let r = s.execute("photo.convertToDng", &json!({"ids": [ids[0].0]})).unwrap();
        assert_eq!(r["converted"], json!([]), "{look}: {r}");
        let reason = r["skipped"][0][1].as_str().unwrap();
        assert!(reason.contains("white balance") && reason.contains(&format!("the {look} of")), "{look}: {reason}");
        assert!(reason.contains(&format!("(photo {})", ids[named].0)), "{look}: {reason}");
        assert_eq!(ids.map(|p| (s.catalog.photo(p).unwrap().format.clone(), white_of(s, p))), before.map(|white| ("RAF".to_string(), white)));
        assert!(!dir.join("a.dng").exists(), "{look}: nothing is written");
    };
    for (own, other) in sides {
        for (look, make) in changes {
            for changed in [0, 1] {
                if (look, changed) == ("current edit", 0) {
                    continue; // (that is the photo's own process)
                }
                let (dir, mut s, ids) = pair(own);
                change(&mut s, ids[changed], |p| make(p, other));
                refused(&mut s, &dir, ids, look, changed);
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        let (dir, mut s, ids) = pair(own);
        // a Before chosen by hand
        let chosen = typed_white(&s.catalog.photo(ids[0]).unwrap().develop, other);
        s.before.insert(ids[0], chosen);
        refused(&mut s, &dir, ids, "Before image", 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Without such a look the photo converts, and every white balance typed on it is worked out from the same as-shot white
/// as before. As Shot looks the same from both readings, so a copy on it can be on either side of V55.
#[test]
fn convert_to_dng_keeps_the_white_of_an_x_t4_photo_and_its_copies() {
    use lightcraft_develop::Process;
    use serde_json::json;
    for (own, other, typed) in [(Process::V55, Process::V55, true), (Process::V49, Process::V41, true), (Process::V55, Process::V49, false)] {
        let (dir, mut s, ids) = x_t4_pair("converts");
        for (id, on) in ids.into_iter().zip([own, other]) {
            change(&mut s, id, |p| {
                p.develop = if typed || id == ids[0] { typed_white(&p.develop, on) } else { on_process(&p.develop, on) };
                (p.history, p.versions) = Default::default();
            });
        }
        let kept = if typed { &ids[..] } else { &ids[..1] };
        let before: Vec<_> = kept.iter().map(|id| white_of(&mut s, *id)).collect();
        let r = s.execute("photo.convertToDng", &json!({"ids": [ids[0].0]})).unwrap();
        assert_eq!((r["converted"].as_array().unwrap().len(), &r["skipped"]), (1, &json!([])), "{own:?} {other:?}: {r}");
        assert_eq!(ids.map(|p| s.catalog.photo(p).unwrap().format.clone()), ["DNG", "DNG"]);
        assert_eq!(kept.iter().map(|id| white_of(&mut s, *id)).collect::<Vec<_>>(), before, "{own:?} {other:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Copy as DNG writes the DNG for the process the photo's sidecar puts it on, and for the photo's own when it brings a
/// deleted photo's lost DNG back.
#[test]
fn copy_as_dng_keeps_the_white_of_an_x_t4_sidecar_from_before_v55() {
    use lightcraft_develop::Process;
    use serde_json::json;
    let (dir, mut s, [id, _]) = x_t4_pair("copy");
    let [earlier, now] = [Process::V49, Process::V55].map(|on| {
        change(&mut s, id, |p| p.develop = typed_white(&p.develop, on));
        (white_of(&mut s, id), s.sidecar_packet_of(&s.catalog.photo(id).unwrap().clone()))
    });
    assert_ne!(earlier.0, now.0, "the two readings differ");
    for (serial, name, (white, packet)) in [(1, "v49", earlier), (2, "v55", now)] {
        let card = dir.join(name);
        std::fs::create_dir_all(&card).unwrap();
        std::fs::write(card.join("b.raf"), x_t4_raf(serial)).unwrap();
        std::fs::write(card.join("b.xmp"), packet).unwrap();
        let dest = dir.join(format!("{name}-dest"));
        let import = |s: &mut crate::Session| {
            let raf = card.join("b.raf");
            let p = json!({"paths": [raf.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat", "dng": true});
            s.execute("library.import", &p).unwrap()
        };
        let r = import(&mut s);
        let new = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        let dng = |s: &crate::Session| {
            let p = s.catalog.photo(new).unwrap();
            let lightcraft_catalog::Source::File { path } = &p.source else { panic!("a file") };
            (p.format.clone(), p.deleted, path.clone())
        };
        assert_eq!((dng(&s).0.as_str(), white_of(&mut s, new)), ("DNG", white), "{name}: {r}");
        s.execute("photo.delete", &json!({"ids": [new.0]})).unwrap();
        std::fs::remove_file(dng(&s).2).unwrap();
        let r = import(&mut s);
        assert_eq!((r["restored"][0].as_u64(), dng(&s).1), (Some(new.0), false), "{name}: {r}");
        assert_eq!(white_of(&mut s, new), white, "{name}: the DNG made again");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Copy as DNG brings a deleted photo's lost DNG back with the bytes its record has, although the photo was updated to the
/// other side of V55 after it was written. A record from before those bytes were kept has the raw's hash alone: its DNG was
/// written before V55.
#[test]
fn copy_as_dng_makes_a_lost_x_t4_dng_again_after_the_photo_changed_process() {
    use lightcraft_develop::Process;
    use serde_json::json;
    for (serial, (written, now, raw_hash_only)) in
        [(Process::V49, Process::V55, false), (Process::V55, Process::V49, false), (Process::V49, Process::V55, true)].into_iter().enumerate()
    {
        let what = format!("{written:?} to {now:?}, raw hash only: {raw_hash_only}");
        let (dir, mut s, [id, _]) = x_t4_pair(&format!("lost-{serial}"));
        change(&mut s, id, |p| p.develop = typed_white(&p.develop, written));
        white_of(&mut s, id);
        let card = dir.join("card");
        std::fs::create_dir_all(&card).unwrap();
        let raf = card.join("b.raf");
        std::fs::write(&raf, x_t4_raf(1)).unwrap();
        std::fs::write(card.join("b.xmp"), s.sidecar_packet_of(&s.catalog.photo(id).unwrap().clone())).unwrap();
        let p = json!({"paths": [raf.to_string_lossy()], "mode": "copy", "destination": dir.join("dest").to_string_lossy(), "organize": "flat", "dng": true});
        let r = s.execute("library.import", &p).unwrap();
        let new = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        let file = |s: &crate::Session| {
            let p = s.catalog.photo(new).unwrap();
            let lightcraft_catalog::Source::File { path } = &p.source else { panic!("a file") };
            (path.clone(), p.content_hash.clone().unwrap())
        };
        let (path, hash) = file(&s);
        let lost = std::fs::read(&path).unwrap();
        change(&mut s, new, |p| p.develop = typed_white(&p.develop, now));
        if raw_hash_only {
            change(&mut s, new, |p| {
                p.content_hash = Some(lightcraft_preview::hash_bytes(&x_t4_raf(1)).to_string());
                p.dng_origin = None;
            });
        }
        let white = white_of(&mut s, new);
        s.execute("photo.delete", &json!({"ids": [new.0]})).unwrap();
        std::fs::remove_file(&path).unwrap();
        let r = s.execute("library.import", &p).unwrap();
        assert_eq!((&r["restored"], &r["failed"]), (&json!([new.0]), &json!([])), "{what}: {r}");
        let (path, again) = file(&s);
        assert!(!s.catalog.photo(new).unwrap().deleted && std::fs::read(path).unwrap() == lost, "{what}: the same DNG");
        assert_eq!((again, white_of(&mut s, new)), (hash, white), "{what}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A smart preview from before V55 holds the earlier reading of an X-T4's as-shot white alone. It shows the photo offline as
/// it is, and Build Smart Previews rebuilds it once the raw is back: offline, a white balance typed on V55 then starts from
/// the white it starts from online.
#[test]
fn an_older_smart_preview_of_an_x_t4_raf_is_rebuilt_once_the_raf_is_back() {
    use lightcraft_develop::Process;
    use serde_json::json;
    let (dir, mut s, [id, _]) = x_t4_pair("smart");
    change(&mut s, id, |p| p.develop = typed_white(&p.develop, Process::V49));
    let earlier = white_of(&mut s, id);
    change(&mut s, id, |p| p.develop = typed_white(&p.develop, Process::V55));
    let online = white_of(&mut s, id);
    assert_ne!(earlier, online, "the two readings differ");

    // the preview as LightCraft wrote it before V55
    let loader = s.media.file_loader.clone().unwrap();
    let inner = loader.clone();
    s.media.file_loader = Some(Arc::new(move |path, max_edge, with| {
        let (pixels, mut info) = inner(path, max_edge, with)?;
        if let Some((temp, tint)) = info.earlier_as_shot.take() {
            (info.as_shot_temp, info.as_shot_tint) = (temp, tint);
        }
        Ok((pixels, info))
    }));
    let build = |s: &mut crate::Session| s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(build(&mut s)["built"], 1);
    s.media.file_loader = Some(loader);
    let preview = crate::smart::sharded_file_path(&s.media.smart_dir.clone().unwrap(), s.catalog.photo(id).unwrap());
    crate::tests::import::edit_smart_header(&preview, |h| h["enc"] = json!(6));

    let (raf, away) = (dir.join("a.raf"), dir.join("away.raf"));
    let offline = |s: &mut crate::Session| {
        std::fs::rename(&raf, &away).unwrap();
        s.media.forget(id);
        let white = white_of(s, id);
        std::fs::rename(&away, &raf).unwrap();
        white
    };
    assert_eq!(offline(&mut s), earlier, "the older preview still serves");
    let r = build(&mut s);
    assert_eq!((&r["refreshed"], &r["staleKept"]), (&json!(1), &json!(0)), "{r}");
    assert_eq!(offline(&mut s), online);
    assert_eq!(build(&mut s)["refreshed"], 0, "once");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Imports an X-T4 photo with the preset `wb`, once with a sidecar on V49 and once without (V55), and checks that it gets the
/// white balance that applying the preset to such a photo in the library gives.
fn import_applies_as_the_library_does(name: &str, presets: &[serde_json::Value]) {
    use lightcraft_develop::{Preset, Process};
    use serde_json::json;
    let (dir, mut s, [id, _]) = x_t4_pair(name);
    change(&mut s, id, |p| p.develop = on_process(&p.develop, Process::V49));
    white_of(&mut s, id); // (the photo's own reading, for its sidecar)
    let packet = s.sidecar_packet_of(&s.catalog.photo(id).unwrap().clone());
    let mut serial = 0;
    let (mut imported, mut applied) = (Vec::new(), Vec::new());
    for wb in presets {
        let preset: Preset = serde_json::from_value(json!({"id": wb.to_string(), "name": "p", "group": "Mine", "settings": {"wb": wb}})).unwrap();
        s.presets.push(preset.clone());
        for on in [Process::V49, Process::V55] {
            let [by_import, by_hand] = [Some(preset.clone()), None].map(|preset| {
                serial += 1;
                let card = dir.join(format!("card-{serial}"));
                std::fs::create_dir_all(&card).unwrap();
                std::fs::write(card.join("b.raf"), x_t4_raf(serial)).unwrap();
                if on == Process::V49 {
                    std::fs::write(card.join("b.xmp"), &packet).unwrap();
                }
                let opts = crate::import::ImportOptions { preset, ..Default::default() };
                let r = crate::import::import_with(&mut s, &[card.join("b.raf").to_string_lossy().into_owned()], &opts).unwrap();
                lightcraft_catalog::PhotoId(r.imported[0])
            });
            white_of(&mut s, by_hand);
            s.execute("library.select", &json!({"ids": [by_hand.0]})).unwrap();
            s.execute("preset.apply", &json!({"id": preset.id})).unwrap();
            for (id, list) in [(by_import, &mut imported), (by_hand, &mut applied)] {
                let d = s.develop_of(id).unwrap();
                assert_eq!(d.process.process(), on, "{wb}");
                list.push((wb.to_string(), on, d.wb.mode, d.wb.temp, d.wb.tint));
            }
        }
    }
    assert_eq!(imported, applied);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An import's preset with only a temperature or only a tint takes the other number from the as-shot white of the process
/// the photo's sidecar puts it on.
#[test]
fn an_import_preset_with_one_number_uses_the_x_t4_white_of_the_sidecars_process() {
    use serde_json::json;
    let one = [json!({"temp": 6000.0, "scale": "kelvin"}), json!({"tint": 30.0, "scale": "kelvin"})];
    import_applies_as_the_library_does("one-number", &one);
}

/// An import's preset on Auto gives a photo the Auto worked out from the as-shot white of the process its sidecar puts it on.
#[test]
fn an_import_preset_on_auto_uses_the_x_t4_white_of_the_sidecars_process() {
    use serde_json::json;
    import_applies_as_the_library_does("auto", &[json!({"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"})]);
}

/// RW2 and DNG keep their default: the correction is on when the file carries one (RW2 distortion, a DNG's
/// opcodes), off when it doesn't.
#[test]
fn rw2_and_dng_defaults_unchanged() {
    use lightcraft_catalog::{Photo, PhotoId, Source};
    let s = crate::Session::new();
    let lens = lightcraft_develop::EmbeddedLens { warp: Some(Default::default()), ..Default::default() };
    for format in ["RW2", "DNG"] {
        for embedded in [None, Some(lens)] {
            let name = format!("x.{format}");
            let mut p = Photo::new(PhotoId(1), Source::File { path: format!("/{name}") }, &name, format, 64, 48, "");
            p.kind = MediaKind::Raw;
            p.embedded_lens = embedded.map(Box::new);
            crate::import::apply_import_defaults(&s, &mut p);
            assert_eq!(p.develop.optics.lens_profile, embedded.is_some(), "{format} {embedded:?}");
        }
    }
}

/// Stored settings stay as they are when the library opens again: an ARW catalogued before its lens data was read
/// (none, correction off) keeps the correction off and counts as unedited, and one whose user switched the
/// correction off keeps it off.
#[test]
fn existing_photo_settings_are_not_rewritten() {
    use lightcraft_catalog::{Op, PhotoId};
    let dir = std::env::temp_dir().join(format!("lc-arw-lens-existing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let mut s = crate::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let import = |s: &mut crate::Session, name: &str| {
        let path = files.join(name);
        // trailing bytes of its own: not a duplicate of the other file
        std::fs::write(&path, [sony_arw("ILCE-7RM6"), name.as_bytes().to_vec()].concat()).unwrap();
        let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
        PhotoId(r["imported"][0].as_u64().unwrap())
    };
    let old = import(&mut s, "old.arw");
    // as a release that didn't read the Sony tables catalogued it
    let mut d = (*s.catalog.photo(old).unwrap().develop).clone();
    d.optics.lens_profile = false;
    let ops = vec![
        Op::SetEmbeddedLens { id: old, lens: None },
        Op::SetDevelop { id: old, settings: std::sync::Arc::new(d), label: "x".into(), edited: None },
    ];
    s.commit("x", Op::Batch { ops }).unwrap();
    let off = import(&mut s, "off.arw");
    s.execute("develop.merge", &serde_json::json!({"settings": {"optics": {"lens_profile": false}}})).unwrap();
    let before: Vec<_> = [old, off].iter().map(|id| s.catalog.photo(*id).unwrap().clone()).collect();
    assert!(before.iter().all(|p| !p.develop.optics.lens_profile));
    s.persist().unwrap();
    drop(s);
    let mut s = crate::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    for b in &before {
        let p = s.catalog.photo(b.id).unwrap();
        assert_eq!((&p.develop, &p.embedded_lens), (&b.develop, &b.embedded_lens), "{}", p.file_name);
    }
    assert!(!s.catalog.photo(old).unwrap().is_edited(), "still as imported");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_preview_only_probe_keeps_the_rendered_frame_orientation() {
    let bytes = cr3_with_preview(48, 32);
    let probe = probe_bytes("preview.cr3", &bytes).unwrap();
    assert!(probe.preview_only.is_some());
    let frame = probe.stored_frame().expect("the preview's decoder has a known frame");
    assert_eq!(frame.orientation, lightcraft_geom::Orientation::Normal);
    assert_eq!((frame.width, frame.height), (48.0, 32.0));
}

#[test]
fn review_rotated_preview_orientation_wins_over_the_raw() {
    let (w, h) = (48, 32);
    let exif = lightcraft_codecs::exif::minimal_exif(8);
    // dark, with a bright marker in the stored top-left: it shows which way the preview was turned
    let pixels: Vec<u8> = (0..w * h * 3).map(|i| if i / 3 % w < 16 && i / 3 / w < 16 { 230 } else { 20 }).collect();
    let jpeg = encode_jpeg(
        &EncodeImage::new(w as u32, h as u32, 3, Samples::U8(&pixels)),
        90,
        ChromaSubsampling::S444,
        &EncodeMeta { exif: Some(&exif), ..Default::default() },
    )
    .unwrap();
    let bx = |kind: &[u8; 4], body: &[u8]| [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat();
    let mut bytes = cr3_with_preview(w as u32, h as u32);
    bytes.truncate(24);
    let canon = [0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48];
    let raw_exif = lightcraft_codecs::exif::minimal_exif(6);
    bytes.extend(bx(b"moov", &bx(b"uuid", &[&canon[..], &bx(b"CMT1", &raw_exif)].concat())));
    let body =
        [b"\0\0\0\0\0\x01".as_slice(), &(w as u16).to_be_bytes(), &(h as u16).to_be_bytes(), b"\0\x01", &(jpeg.len() as u32).to_be_bytes(), &jpeg]
            .concat();
    bytes.extend(bx(b"PRVW", &body));
    assert_eq!(lightcraft_meta::extract(&bytes).orientation, Some(Orientation::Rotate90));
    let probe = probe_bytes("rotated.cr3", &bytes).unwrap();
    assert!(probe.preview_only.is_some());
    assert_eq!(probe.frame_orientation, Some(Orientation::Rotate270));
    assert_eq!((probe.width, probe.height), (32, 48));
    let (image, _) = load_bytes(&bytes, usize::MAX).unwrap();
    assert_eq!((image.width, image.height), (32, 48));
    // a quarter turn counterclockwise puts the stored top-left in the bottom-left corner
    let brightness = |x0: usize, y0: usize| -> f32 {
        (y0..y0 + 16).flat_map(|y| (x0..x0 + 16).map(move |x| (x, y))).map(|(x, y)| image.data[y * image.width + x].iter().sum::<f32>()).sum()
    };
    let marker = brightness(0, 32);
    for (x, y) in [(0, 0), (16, 0), (16, 32)] {
        assert!(marker > 3.0 * brightness(x, y), "corner ({x}, {y}): {} against {marker}", brightness(x, y));
    }
    let frame = probe.stored_frame().unwrap();
    assert_eq!((frame.width, frame.height, frame.orientation), (48.0, 32.0, Orientation::Rotate270));
}

#[test]
fn a_probe_knows_a_dng_lightcraft_wrote_by_its_software_tag() {
    let raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let ours = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    assert!(super::probe_bytes("a.dng", &ours).unwrap().generated_dng);
    // the same file, as another program's Software tag says it was written
    let tag = lightcraft_raw::dngwrite::SOFTWARE.as_bytes();
    let at = ours.windows(tag.len()).position(|w| w == tag).expect("the Software tag is stored as text");
    let mut other = ours.clone();
    other[at..at + 5].copy_from_slice(b"Other");
    assert!(!super::probe_bytes("a.dng", &other).unwrap().generated_dng, "a DNG made by something else");
}

#[test]
fn a_probe_keeps_the_fuji_recipe_it_already_parsed() {
    let recipe =
        lightcraft_meta::FujiRecipe { rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Eterna".into() }] };
    let found = lightcraft_meta::Metadata { fuji_recipe: Some(recipe), ..Default::default() };
    let meta = super::meta_of(&found).0;
    assert!(meta.fuji_recipe_known);
    assert_eq!(meta.fuji_recipe.as_ref().map(|r| r.rows[0].value.as_str()), Some("Eterna"));
    let empty = super::meta_of(&lightcraft_meta::Metadata::default()).0;
    assert!(empty.fuji_recipe_known && empty.fuji_recipe.is_none(), "a file with no recipe is not read again later");
}

#[test]
fn imported_shutter_times_survive_catalog_and_export_metadata() {
    use lightcraft_catalog::{Catalog, Photo, PhotoId};
    for (t, shown) in [
        (0.3, "0.3"),
        (0.4, "0.4"),
        (0.6, "0.6"),
        (0.8, "0.8"),
        (1.3, "1.3"),
        (1.6, "1.6"),
        (2.5, "2.5"),
        (3.2, "3.2"),
        (30.0, "30"),
        (0.625, "0.625"),
        (1.0 / 2.8, "0.3571"),
        (1.0 / 3.0, "1/3"),
        (0.003, "0.003"),
        (1.0 / 250.0, "1/250"),
        (1.0 / 8000.0, "1/8000"),
    ] {
        let original = lightcraft_meta::Metadata { exposure_time: Some(t), ..Default::default() };
        let (meta, _) = meta_of(&original);
        // the catalog shows a short shutter speed, never the raw f64 (`0.35714285714285715`)
        assert_eq!(meta.shutter, shown, "{t}");
        // Exercise the persisted catalog JSON, not a value kept alongside it in memory.
        let meta: Meta = serde_json::from_str(&serde_json::to_string(&meta).unwrap()).unwrap();
        let mut photo = Photo::new(PhotoId(1), lightcraft_catalog::Source::Demo { scene: 0 }, "capture.jpg", "JPEG", 2, 2, "");
        photo.meta = meta;
        let exported = crate::export::export_metadata(&photo, &Catalog::new(), &crate::export::ExportOptions::default()).unwrap();
        assert_eq!(exported.exposure_time, Some(t));
        let bytes =
            crate::export::encode_with_metadata(&lightcraft_raster::Rgba8::new(2, 2), &crate::export::ExportOptions::default(), Some(&exported))
                .unwrap();
        let back = lightcraft_meta::extract(&bytes);
        assert!((back.exposure_time.unwrap() - t).abs() < 0.000001, "{t}: {:?}", back.exposure_time);
    }
}

/// Issue #1632: a DNG's `ProfileToneCurve` is the finish stage's camera curve, so process V5 extends
/// it past its last point (the sensor's white, scene 1.0) with the stop roll-off as well. A curve
/// that reaches white there renders as under V4 up to it and white past it; one that ends below
/// white (here 0.9) keeps what Exposure lifts past the sensor's white apart instead of reaching
/// 8-bit 255 within a stop.
#[test]
fn v5_extends_a_dng_tone_curve_past_white_in_stops() {
    use lightcraft_color::transfer::linear_to_srgb;
    use lightcraft_develop::{DevelopSettings, Process};
    use lightcraft_pipeline::SourceInfo;
    let code = |curve: &[f64], process: Process, y: f32| {
        let tone = lightcraft_raw::profile::ToneCurve::from_tag(curve).and_then(|c| super::dng_tone_curve(&c));
        let info = SourceInfo { raw: true, camera_tone: Some(tone.expect("a valid curve")), ..SourceInfo::default() };
        let s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
        let o = lightcraft_pipeline::finish::base_tone(&s, &info, 1.0).apply(y);
        (linear_to_srgb(o.clamp(0.0, 1.0)) * 255.0).round()
    };
    let to_white = [0.0, 0.0, 0.03, 0.09, 0.18, 0.4, 0.5, 0.78, 1.0, 1.0];
    for y in [0.01, 0.05, 0.18, 0.5, 0.9] {
        assert_eq!(code(&to_white, Process::V5, y), code(&to_white, Process::V4, y), "{y}");
    }
    for y in [1.0, 2.0, 4.0] {
        assert_eq!((code(&to_white, Process::V4, y), code(&to_white, Process::V5, y)), (255.0, 255.0), "{y}");
    }
    let below_white = [0.0, 0.0, 0.03, 0.09, 0.18, 0.4, 0.5, 0.72, 1.0, 0.9];
    let at = |process, ev: f32| code(&below_white, process, ev.exp2());
    assert_eq!(at(Process::V5, 0.0), at(Process::V4, 0.0));
    assert_eq!(at(Process::V4, 1.0), 255.0, "V4 is frozen");
    let (white, beyond) = (at(Process::V5, 0.0), at(Process::V5, 1.0));
    assert!(beyond < 254.0 && beyond - white >= 3.0, "{white} then {beyond} a stop past the sensor's white");
}

/// `std::time::Instant::now()` panics on wasm32-unknown-unknown ("time not implemented on this platform"), and the
/// web build develops every raw through these loaders: the hot-pixel timer in `load.rs` (on for newly imported raws)
/// made raws fail there with `RuntimeError: unreachable`, after showing the camera preview. No CI job runs tests on
/// wasm32, so this reads the sources instead.
#[test]
fn raw_loaders_read_the_clock_through_web_time() {
    for (file, src) in [("load.rs", include_str!("load.rs")), ("preview.rs", include_str!("preview.rs"))] {
        assert!(!src.contains("std::time::Instant"), "{file}: use web_time::Instant, std's panics on wasm32");
    }
}

/// A header read longer than memory can hold fails for that photo instead of aborting the app (#5535): the
/// preview falls back to the whole-file read, which fails on its own.
#[test]
fn a_header_read_longer_than_memory_fails_without_aborting() {
    let dir = crate::tests_xmp::temp_dir("prefix-memory");
    let path = dir.join("short.raw");
    std::fs::write(&path, b"abcd").unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    let path = path.to_string_lossy().to_string();
    let err = super::fs::read_prefix_at(&mut file, &path, u64::MAX).unwrap_err();
    assert!(err.contains("memory"), "{err}");
    assert!(super::fs::read_prefix_at(&mut file, &path, 8).is_err(), "a file shorter than the prefix asked for is an error");
    assert_eq!(super::fs::read_prefix_at(&mut file, &path, 2).unwrap(), b"ab");
    std::fs::remove_dir_all(&dir).unwrap();
}
