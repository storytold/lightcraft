//! One CC0 file per uncompressed Olympus ORF and Samsung SRW body from raw.pixls.us (URLs and SHA-256 in `RAW_SAMPLES`,
//! xtask/src/main.rs; downloaded into the gitignored corpus/raw by `cargo xtask corpus --download`).
//!
//! No external decoder was run on these: the FNV-1a hashes over the decoded u16 samples (row-major,
//! little-endian, masked borders included) pin LightCraft's own decode, and the check against the camera is
//! black-box: the green sites of the active area, on a 24 × 16 grid, must follow the camera's own embedded
//! JPEG (gamma-encoded Pearson r; 0.70–1.00 on these files, a misread layout or stream gives r near 0). The E-10 is
//! pinned only (its small JPEG gives r 0.59); its render was inspected by eye.
//! Missing files are reported as skipped.

use lightcraft_raw::{RawData, RawFormat, decode, embedded_preview, probe, probe_info};
use std::path::{Path, PathBuf};

fn corpus() -> PathBuf {
    std::env::var_os("LIGHTCRAFT_CORPUS").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
}

/// Green of the decoded mosaic against the camera's embedded JPEG on a `gw × gh` grid of the active area.
fn green_vs_camera_jpeg(raw: &lightcraft_raw::RawImage, jpeg: &[u8], gw: usize, gh: usize) -> f64 {
    let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Jpeg, jpeg, &craft_image_codecs::DecodeOptions::default()).unwrap();
    let (jw, jh) = (img.width() as usize, img.height() as usize);
    let px = img.as_u8().unwrap();
    let mean = |sum: Vec<f64>, n: Vec<f64>| sum.iter().zip(&n).map(|(s, n)| s / n.max(1.0)).collect::<Vec<f64>>();
    let (mut js, mut jn) = (vec![0f64; gw * gh], vec![0f64; gw * gh]);
    for y in 0..jh {
        for x in 0..jw {
            let i = (y * gh / jh) * gw + x * gw / jw;
            js[i] += f64::from(px[(y * jw + x) * 3 + 1]);
            jn[i] += 1.0;
        }
    }
    let RawData::U16(samples) = &raw.data else { panic!("integer sensor data expected") };
    let cfa = raw.cfa.clone().expect("colour-filter layout");
    let (a, black, white) = (raw.active_area, f64::from(raw.black.mean()), f64::from(raw.white_at(0)));
    let (mut rs, mut rn) = (vec![0f64; gw * gh], vec![0f64; gw * gh]);
    for y in a.y..a.y + a.height {
        for x in a.x..a.x + a.width {
            if cfa.color_at(x, y) == 1 {
                let i = ((y - a.y) * gh / a.height) * gw + (x - a.x) * gw / a.width;
                rs[i] += ((f64::from(samples[y * raw.width + x]) - black).max(0.0) / (white - black)).powf(1.0 / 2.2);
                rn[i] += 1.0;
            }
        }
    }
    let (r, j) = (mean(rs, rn), mean(js, jn));
    let n = r.len() as f64;
    let (mr, mj) = (r.iter().sum::<f64>() / n, j.iter().sum::<f64>() / n);
    let cov: f64 = r.iter().zip(&j).map(|(x, y)| (x - mr) * (y - mj)).sum();
    let vr: f64 = r.iter().map(|x| (x - mr).powi(2)).sum();
    let vj: f64 = j.iter().map(|y| (y - mj).powi(2)).sum();
    cov / (vr * vj).sqrt()
}

#[test]
fn olympus_and_samsung_bodies_decode_like_the_camera_jpeg() {
    // (file, sensor width × height, pinned FNV-1a of the sensor samples, compare with the camera JPEG)
    let cases: &[(&str, (usize, usize), u64, bool)] = &[
        ("dng-samsung-gx10.dng", (3936, 2624), 0x25d5_1c29_e67f_99e8, true),
        ("dng-samsung-gx20.dng", (4864, 3136), 0x516f_3df8_c879_a2c7, true),
        ("orf-olympus-c5060wz.orf", (2608, 1949), 0x4185_d439_e31d_72bf, true),
        ("orf-olympus-c7070wz.orf", (3088, 2309), 0x016a_f9d1_89e5_4aaf, true),
        ("orf-olympus-e-10.orf", (2256, 1684), 0x1029_c758_4810_f56b, false),
        ("orf-olympus-e-300.orf", (3360, 2504), 0xa9b4_e783_03a4_45c2, true),
        ("orf-olympus-e-330.orf", (3280, 2450), 0xc938_38fa_9822_c81a, true),
        ("orf-olympus-e-500.orf", (3360, 2504), 0x5e22_2ac8_17ed_89d9, true),
        ("orf-olympus-e-m5-mark-ii.orf", (9280, 6932), 0xa222_be38_c767_7782, true),
        ("orf-olympus-pen-f.orf", (10400, 7796), 0x415e_bf27_092e_9897, true),
        ("orf-olympus-sh-2.orf", (4624, 3470), 0xb25b_8d24_4ade_1f3d, true),
        ("orf-olympus-sp510uz.orf", (3088, 2309), 0xa885_b7ca_83ba_02f1, true),
        ("orf-olympus-sp550uz.orf", (3088, 2309), 0x30ac_5e9f_34b9_8645, true),
        ("orf-olympus-sp565uz.orf", (3664, 2741), 0x0962_c436_052d_efa8, true),
        ("orf-olympus-sp570uz.orf", (3664, 2741), 0xdd62_06d6_17d0_8a46, true),
        ("orf-olympus-xz-10.orf", (3984, 2990), 0x6274_1a67_cd42_40f7, true),
        ("srw-samsung-nx1000.srw", (5632, 3720), 0xd99f_f1d0_e3d6_435f, true),
        ("srw-samsung-nx11.srw", (4704, 3124), 0x29b5_58f8_09e4_85cb, true),
        ("srw-samsung-nx1100.srw", (5632, 3720), 0x69cd_048b_c8a1_dd7a, true),
        ("srw-samsung-nx200.srw", (5632, 3720), 0x61ef_6100_b9f6_dabd, true),
        ("srw-samsung-nx210.srw", (5632, 3720), 0x50d5_e55e_6ec7_7faa, true),
        ("srw-samsung-nx5.srw", (4704, 3124), 0xf20d_905b_41b3_32f6, true),
        ("srw-samsung-wb2000.srw", (3728, 2781), 0xe40f_1c19_41ce_9000, true),
    ];
    let mut seen = 0;
    for &(name, sensor, hash, jpeg_check) in cases {
        let path = corpus().join("raw").join(name);
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("skip: {} absent", path.display());
            continue;
        };
        let raw = decode(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        raw.validate().unwrap();
        assert_eq!((raw.width, raw.height, raw.cpp), (sensor.0, sensor.1, 1), "{name}: sensor size");
        assert_eq!(raw.info(), probe_info(&bytes).unwrap(), "{name}: probe and decode disagree");
        let RawData::U16(samples) = &raw.data else { panic!("{name}: integer sensor data expected") };
        assert_eq!(sample_hash(samples), hash, "{name}: sensor pixels differ from the pinned decode");
        assert!(raw.white_at(0) > raw.black.mean(), "{name}: invalid black/white levels");
        if !jpeg_check {
            seen += 1;
            continue;
        }
        let jpeg = embedded_preview(&bytes).unwrap_or_else(|| panic!("{name}: no camera JPEG"));
        let r = green_vs_camera_jpeg(&raw, &jpeg, 24, 16);
        eprintln!("{name:40} {}x{}: green follows the camera JPEG, r = {r:.3}", raw.width, raw.height);
        assert!(r > 0.6, "{name}: decoded mosaic does not follow the camera JPEG (r = {r:.3})");
        seen += 1;
    }
    eprintln!("Olympus / Samsung bodies checked on {seen} files");
}

/// FNV-1a over the decoded u16 samples (row-major, little-endian, masked borders included).
fn sample_hash(samples: &[u16]) -> u64 {
    samples.iter().flat_map(|v| v.to_le_bytes()).fold(0xcbf2_9ce4_8422_2325u64, |h, byte| (h ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
}

/// Compressed Olympus ORF and ORI files decode correctly and correlate with the camera embedded JPEG preview. The
/// pinned FNV-1a of every sensor sample covers all four CFA channels; the JPEG check follows green only.
#[test]
fn compressed_olympus_bodies_decode_like_camera_jpeg() {
    let cases = [
        ("orf-olympus-em1.orf", (4640, 3472), 0xc61b_0bb3_5170_4735u64),
        ("orf-olympus-em10iii.orf", (4640, 3472), 0xedc1_ec6d_15a8_a303),
        ("ori-olympus-e-m1markii-16bit-4-3-2.ori", (5240, 3912), 0xbe86_2d7e_f2ec_a09f),
        ("ori-olympus-e-m5-mark-ii-16bit-16bit-normal-4-3.ori", (4640, 3472), 0xc042_efb6_8422_2a11),
    ];
    for &(name, (expected_w, expected_h), hash) in &cases {
        let mut path = corpus().join("raw").join(name);
        if !path.exists() {
            let alt_name = match name {
                "ori-olympus-e-m1markii-16bit-4-3-2.ori" => "Olympus - E-M1MarkII - 16bit (4_3).ORI",
                "ori-olympus-e-m5-mark-ii-16bit-16bit-normal-4-3.ori" => "Olympus - E-M5 Mark II - 16bit 16bit _normal_ (4_3).ORI",
                _ => name,
            };
            let alt_path = corpus().join("raw").join(alt_name);
            if alt_path.exists() {
                path = alt_path;
            }
        }
        let Ok(bytes) = std::fs::read(&path) else {
            lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
            continue;
        };
        assert_eq!(probe(&bytes), Some(RawFormat::Orf), "{name}");
        let raw = decode(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        raw.validate().unwrap();
        assert_eq!((raw.width, raw.height), (expected_w, expected_h), "{name}: sensor size mismatch");
        assert_eq!(raw.info(), probe_info(&bytes).unwrap(), "{name}: probe and decode disagree");
        let RawData::U16(samples) = &raw.data else { panic!("{name}: integer sensor data expected") };
        assert_eq!(sample_hash(samples), hash, "{name}: sensor pixels differ from the pinned decode");

        let jpeg = embedded_preview(&bytes).unwrap_or_else(|| panic!("{name}: no camera JPEG"));
        let r = green_vs_camera_jpeg(&raw, &jpeg, 24, 16);
        eprintln!("{name:55} {}x{}: green follows the camera JPEG, r = {r:.3}", raw.width, raw.height);
        assert!(r > 0.92, "{name}: decoded mosaic does not follow the camera JPEG (r = {r:.3})");
    }
}

/// All 112 Olympus and OM System ORF and ORI corpus samples decode without panic,
/// match their exact sensor dimensions, agree between probe and decode, and correlate
/// with the embedded camera JPEG preview (Pearson r > 0.60; E-10 r > 0.55).
#[test]
fn all_112_olympus_corpus_samples_decode_like_camera_jpeg() {
    let cases = [
        ("orf-olympus-e1.orf", (2624, 1966)),
        ("orf-olympus-e400.orf", (3768, 2840)),
        ("orf-olympus-em1.orf", (4640, 3472)),
        ("orf-olympus-em10iii.orf", (4640, 3472)),
        ("orf-olympus-xz2.orf", (3984, 2986)),
        ("orf-olympus-sp550uz.orf", (3088, 2309)),
        ("orf-olympus-e-10.orf", (2256, 1684)),
        ("orf-olympus-c5060wz.orf", (2608, 1949)),
        ("orf-olympus-sp565uz.orf", (3664, 2741)),
        ("orf-olympus-e-m5-mark-ii.orf", (9280, 6932)),
        ("orf-olympus-e-300.orf", (3360, 2504)),
        ("orf-olympus-sh-2.orf", (4624, 3470)),
        ("orf-olympus-c7070wz.orf", (3088, 2309)),
        ("orf-olympus-xz-10.orf", (3984, 2990)),
        ("orf-olympus-e-330.orf", (3280, 2450)),
        ("orf-olympus-sp570uz.orf", (3664, 2741)),
        ("orf-olympus-sp510uz.orf", (3088, 2309)),
        ("orf-olympus-pen-f.orf", (10400, 7796)),
        ("orf-olympus-e-500.orf", (3360, 2504)),
        ("orf-olympus-c8080wz-12bit-4-3.orf", (3280, 2453)),
        ("orf-olympus-e-p3-16bit-4-3.orf", (4080, 3040)),
        ("orf-olympus-e-520-16bit-4-3.orf", (3720, 2800)),
        ("orf-olympus-e-30-16bit-4-3.orf", (4100, 3084)),
        ("orf-olympus-sp500uz-12bit-4-3.orf", (2832, 2117)),
        ("orf-olympus-e-600-16bit-4-3.orf", (4100, 3084)),
        ("orf-olympus-c5050z-12bit-4-3.orf", (2576, 1925)),
        ("orf-olympus-sp350.orf", (3280, 2453)),
        ("orf-olympus-e-20.orf", (2576, 1924)),
        ("orf-olympus-e-pm1-16bit-4-3.orf", (4080, 3040)),
        ("orf-olympus-e-m5-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-p5-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-tg-4-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-410-16bit-4-3.orf", (3720, 2800)),
        ("orf-olympus-e-pm2-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-pl3-16bit-4-3.orf", (4080, 3040)),
        ("orf-olympus-e-m10-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-pl6-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-pl7-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-tg-5-16bit-4-3.orf", (4040, 3016)),
        ("orf-olympus-e-pl8-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-pl1-16bit-4-3.orf", (4100, 3084)),
        ("orf-olympus-xz-1-16bit-4-3.orf", (3680, 2760)),
        ("orf-olympus-e-pl5-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-pl2-16bit-4-3.orf", (4100, 3084)),
        ("orf-olympus-e-3-16bit-4-3.orf", (3720, 2800)),
        ("orf-olympus-e-620-16bit-4-3.orf", (4100, 3084)),
        ("orf-olympus-e-m1markii-16bit-4-3.orf", (5240, 3912)),
        ("orf-olympus-e-m1markii-16bit-4-3-2.orf", (10400, 7792)),
        ("ori-olympus-e-m1markii-16bit-4-3.ori", (5240, 3912)),
        ("orf-olympus-e-m1markii-16bit-4-3-3.orf", (10400, 7792)),
        ("ori-olympus-e-m1markii-16bit-4-3-2.ori", (5240, 3912)),
        ("orf-olympus-e-m1markii-16bit-4-3-4.orf", (5240, 3912)),
        ("orf-olympus-e-420-16bit-4-3.orf", (3720, 2800)),
        ("orf-olympus-e-5-16bit-4-3.orf", (4100, 3084)),
        ("orf-olympus-e-p2-16bit-4-3.orf", (4100, 3084)),
        ("orf-olympus-e-pl9-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-stylus11s-16bit-4-3.orf", (4000, 2992)),
        ("ori-olympus-e-m5-mark-ii-16bit-16bit-normal-4-3.ori", (4640, 3472)),
        ("orf-olympus-pen-f-16bit-4-3-2.orf", (5200, 3904)),
        ("orf-olympus-e-m1x-16bit-4-3.orf", (5240, 3912)),
        ("orf-olympus-tg-6-16bit-4-3.orf", (4040, 3016)),
        ("orf-olympus-stylus1-16bit-4-3.orf", (4000, 2992)),
        ("orf-olympus-e-m5-mark-iii-16bit-4-3.orf", (10400, 7792)),
        ("orf-olympus-e-m5-mark-iii-16bit-4-3-2.orf", (5240, 3912)),
        ("orf-olympus-e-m1markiii-16bit-4-3.orf", (5240, 3912)),
        ("orf-olympus-e-m1markiii-16bit-4-3-2.orf", (8200, 6132)),
        ("ori-olympus-e-m1markiii-16bit-4-3.ori", (5240, 3912)),
        ("orf-olympus-e-m1markiii-16bit-4-3-3.orf", (10400, 7792)),
        ("ori-olympus-e-m1markiii-16bit-4-3-2.ori", (5240, 3912)),
        ("orf-olympus-e-pl10-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-m10-mark-iv-16bit-4-3.orf", (5200, 3904)),
        ("orf-olympus-e-m10-mark-iv-16bit-4-3-2.orf", (5200, 3904)),
        ("orf-olympus-e-m10-mark-iiis-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-p1-16bit-4-3.orf", (4100, 3084)),
        ("orf-om-system-om-1-16bit-4-3.orf", (5220, 3912)),
        ("orf-om-system-om-1-16bit-4-3-2.orf", (8180, 6132)),
        ("orf-om-system-om-1-16bit-4-3-3.orf", (10400, 7792)),
        ("ori-om-system-om-1-16bit-4-3.ori", (5220, 3912)),
        ("ori-om-system-om-1-16bit-4-3-2.ori", (5220, 3912)),
        ("orf-olympus-e-510-16bit-4-3.orf", (3720, 2800)),
        ("orf-olympus-e-450-16bit-4-3.orf", (3720, 2800)),
        ("orf-olympus-e-m10-mark-ii-16bit-4-3.orf", (4640, 3472)),
        ("orf-olympus-e-p7-16bit-4-3.orf", (5200, 3904)),
        ("orf-om-system-om-5-16bit-4-3.orf", (5240, 3912)),
        ("orf-om-system-om-5-16bit-4-3-2.orf", (8200, 6132)),
        ("ori-om-system-om-5-16bit-4-3.ori", (5240, 3912)),
        ("orf-om-system-om-5-16bit-4-3-3.orf", (10400, 7792)),
        ("ori-om-system-om-5-16bit-4-3-2.ori", (5240, 3912)),
        ("orf-om-system-tg-7-16bit-4-3.orf", (4040, 3016)),
        ("orf-om-system-om-1-mark-ii-16bit-4-3.orf", (5220, 3912)),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-2.orf", (8180, 6132)),
        ("ori-om-system-om-1-mark-ii-16bit-4-3.ori", (5220, 3912)),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-3.orf", (10400, 7792)),
        ("ori-om-system-om-1-mark-ii-16bit-4-3-2.ori", (5220, 3912)),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-4.orf", (10386, 7792)),
        ("ori-om-system-om-1-mark-ii-16bit-4-3-3.ori", (5220, 3912)),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-5.orf", (8172, 6132)),
        ("ori-om-system-om-1-mark-ii-16bit-4-3-4.ori", (5220, 3912)),
        ("orf-om-system-om-3-16bit-4-3.orf", (5220, 3912)),
        ("orf-om-system-om-3-16bit-4-3-2.orf", (8180, 6132)),
        ("ori-om-system-om-3-16bit-4-3.ori", (5220, 3912)),
        ("orf-om-system-om-3-16bit-4-3-3.orf", (10400, 7792)),
        ("ori-om-system-om-3-16bit-4-3-2.ori", (5220, 3912)),
        ("orf-om-system-om-3-16bit-4-3-4.orf", (10386, 7792)),
        ("ori-om-system-om-3-16bit-4-3-3.ori", (5220, 3912)),
        ("orf-om-system-om-3-16bit-4-3-5.orf", (8172, 6132)),
        ("ori-om-system-om-3-16bit-4-3-4.ori", (5220, 3912)),
        ("orf-om-system-om-5-mark-ii-16bit-4-3.orf", (5240, 3912)),
        ("ori-om-system-om-5-mark-ii-16bit-4-3.ori", (5240, 3912)),
        ("orf-om-system-om-5-mark-ii-16bit-4-3-2.orf", (8200, 6132)),
        ("orf-om-system-om-5-mark-ii-16bit-4-3-3.orf", (10400, 7792)),
        ("ori-om-system-om-5-mark-ii-16bit-4-3-2.ori", (5240, 3912)),
    ];
    let mut tested = 0;
    for &(name, (expected_w, expected_h)) in &cases {
        let mut path = corpus().join("raw").join(name);
        if !path.exists() {
            let alt_name = match name {
                "ori-olympus-e-m1markii-16bit-4-3-2.ori" => "Olympus - E-M1MarkII - 16bit (4_3).ORI",
                "ori-olympus-e-m5-mark-ii-16bit-16bit-normal-4-3.ori" => "Olympus - E-M5 Mark II - 16bit 16bit _normal_ (4_3).ORI",
                _ => name,
            };
            let alt_path = corpus().join("raw").join(alt_name);
            if alt_path.exists() {
                path = alt_path;
            }
        }
        let Ok(bytes) = std::fs::read(&path) else {
            lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
            continue;
        };
        assert_eq!(probe(&bytes), Some(RawFormat::Orf), "{name}");
        let raw = decode(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        raw.validate().unwrap();
        assert_eq!((raw.width, raw.height), (expected_w, expected_h), "{name}: sensor size mismatch");
        assert_eq!(raw.info(), probe_info(&bytes).unwrap(), "{name}: probe and decode disagree");

        let jpeg = embedded_preview(&bytes).unwrap_or_else(|| panic!("{name}: no camera JPEG"));
        let r = green_vs_camera_jpeg(&raw, &jpeg, 24, 16);
        eprintln!("{name:55} {}x{}: green follows camera JPEG, r = {r:.3}", raw.width, raw.height);
        // E-10 has a tiny low-quality thumbnail yielding ~0.59; others are >= 0.60
        let min_r = if name == "orf-olympus-e-10.orf" { 0.55 } else { 0.60 };
        assert!(r > min_r, "{name}: decoded mosaic does not follow camera JPEG (r = {r:.3})");
        tested += 1;
    }
    eprintln!("All Olympus/OM ORF and ORI files checked on {tested} files");

    // Independent assertion on checked-in compressed ORF fixture: ensures compressed decode
    // regression testing runs even when optional corpus files are absent.
    assert_eq!(probe(COMPRESSED_ORF_FIXTURE), Some(RawFormat::Orf));
    let fixture_raw = decode(COMPRESSED_ORF_FIXTURE).unwrap_or_else(|e| panic!("compressed ORF fixture: {e}"));
    fixture_raw.validate().unwrap();
    assert_eq!((fixture_raw.width, fixture_raw.height, fixture_raw.bits), (4, 2, 12));
    assert_eq!(fixture_raw.info(), probe_info(COMPRESSED_ORF_FIXTURE).unwrap());
    let RawData::U16(samples) = &fixture_raw.data else { panic!("compressed ORF fixture: integer sensor data expected") };
    assert_eq!(samples.as_slice(), &[0u16; 8]);
}

/// A 266-byte checked-in compressed Olympus ORF fixture (4x2, 12-bit, RGGB CFA) with known sensor samples.
const COMPRESSED_ORF_FIXTURE: &[u8] = &[
    73, 73, 82, 79, 140, 0, 0, 0, 0, 0, 0, 1, 0, 0, 16, 16, 16, 16, 16, 16, 16, 16, 0, 0, 79, 76, 89, 77, 80, 0, 1, 0, 2, 0, 64, 32, 7, 0, 18, 0, 0,
    0, 62, 0, 0, 0, 44, 16, 3, 0, 1, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 1, 0, 83, 6, 3, 0, 1, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 2, 0, 1, 1, 2,
    2, 0, 124, 146, 7, 0, 56, 0, 0, 0, 24, 0, 0, 0, 2, 163, 7, 0, 8, 0, 0, 0, 80, 0, 0, 0, 0, 0, 0, 0, 79, 76, 89, 77, 80, 85, 83, 32, 73, 77, 65,
    71, 73, 78, 71, 32, 67, 79, 82, 80, 46, 0, 10, 0, 0, 1, 4, 0, 1, 0, 0, 0, 4, 0, 0, 0, 1, 1, 4, 0, 1, 0, 0, 0, 2, 0, 0, 0, 2, 1, 3, 0, 1, 0, 0, 0,
    16, 0, 0, 0, 3, 1, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0, 6, 1, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0, 15, 1, 2, 0, 22, 0, 0, 0, 118, 0, 0, 0, 17, 1, 4, 0, 1, 0,
    0, 0, 8, 0, 0, 0, 22, 1, 4, 0, 1, 0, 0, 0, 2, 0, 0, 0, 23, 1, 4, 0, 1, 0, 0, 0, 16, 0, 0, 0, 105, 135, 4, 0, 1, 0, 0, 0, 88, 0, 0, 0, 0, 0, 0, 0,
];

#[test]
fn compressed_orf_checked_in_fixture_decodes() {
    assert_eq!(probe(COMPRESSED_ORF_FIXTURE), Some(RawFormat::Orf));
    let raw = decode(COMPRESSED_ORF_FIXTURE).unwrap_or_else(|e| panic!("compressed ORF fixture: {e}"));
    raw.validate().unwrap();
    assert_eq!((raw.width, raw.height, raw.bits), (4, 2, 12));
    assert_eq!(raw.info(), probe_info(COMPRESSED_ORF_FIXTURE).unwrap());
    let RawData::U16(samples) = &raw.data else { panic!("compressed ORF fixture: integer sensor data expected") };
    assert_eq!(samples.as_slice(), &[0u16; 8]);
}

/// Every corpus file the compressed ORF decoder reads (those `craft-raw` refuses), pinned by the SHA-256 of its whole
/// sensor mosaic (row-major u16, little-endian, borders included: the scheme of storytold/craft-libs#2356's
/// `tests/orf_corpus.rs`). The hashes marked `true` (86 of 90) are also what #2356's separately written decoder
/// gives, run as a black box on 2026-12-02 (trufae/craft-libs `aa9703c`); its 21 compressed cases agree with LibRaw's
/// `unprocessed_raw` as well. The four marked `false`, the 14-bit OM-1 Mark II and OM-3 high-res captures, are files
/// #2356 refuses: they pin this decoder's output only, with no second reference (the camera-JPEG check covers them).
#[test]
fn compressed_orf_sensor_pixels_match_the_shared_decoder() {
    use sha2::{Digest, Sha256};
    // (file, sensor width × height, SHA-256 of the sensor samples, the same from craft-libs#2356's decoder)
    const CASES: &[(&str, (usize, usize), &str, bool)] = &[
        ("orf-olympus-e-3-16bit-4-3.orf", (3720, 2800), "557f4496f7b31596e05ccf6ebaa656dec6ab223dd8ed6ef55442cd1b18c3a9a7", true),
        ("orf-olympus-e-30-16bit-4-3.orf", (4100, 3084), "69f236e48a5f188b75a0a44b81036ded1dc452bb4dc46659a4220492db1d7fba", true),
        ("orf-olympus-e-410-16bit-4-3.orf", (3720, 2800), "6fd3d64305d4be04759d9ba0599a7ae1d8b07a287171c4f58df837580243f3fd", true),
        ("orf-olympus-e-420-16bit-4-3.orf", (3720, 2800), "861c3c5deb5fb7785cb00b544b8cc96b6c3dca6010782ed5f345b2ab4b26bba0", true),
        ("orf-olympus-e-450-16bit-4-3.orf", (3720, 2800), "87b903a25ac85ead6defea1272e64ddb2d69e3d3e7f786c8e8c9a4392b2d6ab5", true),
        ("orf-olympus-e-5-16bit-4-3.orf", (4100, 3084), "abc829af9f5cfafb6313751dac024b057cbcc7dc4d992dbbd59310c8a289dd8d", true),
        ("orf-olympus-e-510-16bit-4-3.orf", (3720, 2800), "04bc6a9ba70a6c3dd6be307c593ed95384db0f42cee882bf55768038b6863d55", true),
        ("orf-olympus-e-520-16bit-4-3.orf", (3720, 2800), "7035eb47d6499d300b896b3f867f1d0f8eddfb0ba1fc73fd9c22ae6fd7d5378f", true),
        ("orf-olympus-e-600-16bit-4-3.orf", (4100, 3084), "49b4bd5437ffa4cb6dac7ebb9a261ad82492960cd6f63da4f8deaa7ef94d68e5", true),
        ("orf-olympus-e-620-16bit-4-3.orf", (4100, 3084), "97230d68c1b73b05f2b69f88c56c193e88392e03950218b8d35f1e26ffe44568", true),
        ("orf-olympus-e-m10-16bit-4-3.orf", (4640, 3472), "1b4e3774d9a8bde3b419aa086d8eb3de501413ba94c78b74dcaf9a9376a6dfd5", true),
        ("orf-olympus-e-m10-mark-ii-16bit-4-3.orf", (4640, 3472), "6dcf32acb310ce99d2bdff4b2c19b264b4cedc61d7c550651c407e8f74d24852", true),
        ("orf-olympus-e-m10-mark-iiis-16bit-4-3.orf", (4640, 3472), "a3c1c81783e92cb80f57803f3d9e7db744cfb2980bc749a6e6657a2cf688c477", true),
        ("orf-olympus-e-m10-mark-iv-16bit-4-3-2.orf", (5200, 3904), "ab1352b6c9233496e4a1781b15ac7aa2f57251facca3f436637a0927e65b14c4", true),
        ("orf-olympus-e-m10-mark-iv-16bit-4-3.orf", (5200, 3904), "59771f57c96f242bf1c80e3dc261ec8bea45fece333372b502261211ff54a90a", true),
        ("orf-olympus-e-m1markii-16bit-4-3-2.orf", (10400, 7792), "633749c281af89b2fb2644d8c8d5a1bb841f79a987d12e2ef22a0241d42d8027", true),
        ("orf-olympus-e-m1markii-16bit-4-3-3.orf", (10400, 7792), "eb1327e79cbcbcf9d84eafb4f98535fe5d8498759f9f21e4257df5837222ca1e", true),
        ("orf-olympus-e-m1markii-16bit-4-3-4.orf", (5240, 3912), "e7c0f86fc6979775c34560a3ffcf275c352a5ffdfefa9d3b6e2003cecf360bfa", true),
        ("orf-olympus-e-m1markii-16bit-4-3.orf", (5240, 3912), "09630ade7c0b48dccb11bfb4c092580eac4d9423c380b975129ef700dcadf419", true),
        ("orf-olympus-e-m1markiii-16bit-4-3-2.orf", (8200, 6132), "95f38bf00f63144f17aef06e50b681173d703885532c45a6410c467f6b2d5e29", true),
        ("orf-olympus-e-m1markiii-16bit-4-3-3.orf", (10400, 7792), "c9da1e174b69bbc2e67f1c655e4211daf3d4ae5a89ea237c90f26f4f893447fa", true),
        ("orf-olympus-e-m1markiii-16bit-4-3.orf", (5240, 3912), "ddb9d5d34e8db9393d5d455a6242b10d81db097a05be6b397b6601b4bb59d19f", true),
        ("orf-olympus-e-m1x-16bit-4-3.orf", (5240, 3912), "13f1340a2183bccd1a991042d07819c430b63b33d22da6274c5cc621f412d71a", true),
        ("orf-olympus-e-m5-16bit-4-3.orf", (4640, 3472), "70bacb72d5afc198efa2f7fd1230812b5b6ff0eaf3b2ebb7d8fe599afd014611", true),
        ("orf-olympus-e-m5-mark-iii-16bit-4-3-2.orf", (5240, 3912), "f6bce42ab4f765d3df5563ccd3300c31e8a63dfe17217362f7ab394bef676663", true),
        ("orf-olympus-e-m5-mark-iii-16bit-4-3.orf", (10400, 7792), "5a19cf3a01e13ae5fd7ef238d735cc89f8907fd620f106c1c3a82140a806def9", true),
        ("orf-olympus-e-p1-16bit-4-3.orf", (4100, 3084), "975d4a8a9a991e7d2250e455cc3c0f99ccb65df3b46d6a90df2436ea59ea8ecb", true),
        ("orf-olympus-e-p2-16bit-4-3.orf", (4100, 3084), "9d5e52163a6bb9339a58161df05589d88aec977a557ee903732e44bfa06a9125", true),
        ("orf-olympus-e-p3-16bit-4-3.orf", (4080, 3040), "911db5b569c66dd21e196badb5da8b60d2b4d51418ba4decfa1b016b3a48297a", true),
        ("orf-olympus-e-p5-16bit-4-3.orf", (4640, 3472), "1125e4ca5b7c07bd6053f5613659a3e26bd50f9c768700b6ed80c2988e8d1225", true),
        ("orf-olympus-e-p7-16bit-4-3.orf", (5200, 3904), "b6dd128dd6b6b17b2ff25bd323d0ef8e09cbf26117e2e6a97fa7714281cfe688", true),
        ("orf-olympus-e-pl1-16bit-4-3.orf", (4100, 3084), "bed35b5255cd86cf68a97ae17998c791b4eaf3b5b0df67114c7fb37c7f08ca08", true),
        ("orf-olympus-e-pl10-16bit-4-3.orf", (4640, 3472), "70b952e286b23115ba2db8db119cd58f4996df320a578305c0437e02eca71315", true),
        ("orf-olympus-e-pl2-16bit-4-3.orf", (4100, 3084), "7f7964caeaac05895f52939df68ab1fa9f6a6be8a3fde37401fd44eee39bb67b", true),
        ("orf-olympus-e-pl3-16bit-4-3.orf", (4080, 3040), "8cdd5957ab0035834227a8f2757815699fc7c5f6122758e2163d96f4dfdbfaf6", true),
        ("orf-olympus-e-pl5-16bit-4-3.orf", (4640, 3472), "932d9d6e56f9c5b32bb144411d72798e67aa6584b3918d9d8116f0caeeb9dc41", true),
        ("orf-olympus-e-pl6-16bit-4-3.orf", (4640, 3472), "1578b757660b308d9f45c154c400a5c4bd7e1ff9a17de69b0068326e02146951", true),
        ("orf-olympus-e-pl7-16bit-4-3.orf", (4640, 3472), "ecab62e4a1e15bc08e739bbf187dbbc6190bbee44120231d8abbcad8fa6431b6", true),
        ("orf-olympus-e-pl8-16bit-4-3.orf", (4640, 3472), "bd568de99ae993ff559ce32f845520ff2e355dbf26cd68acf0822f2dee555abf", true),
        ("orf-olympus-e-pl9-16bit-4-3.orf", (4640, 3472), "a0f25ccac3be5f77d7f90ba6ae1649abcd45343199dfa0b4c4e8c72746235330", true),
        ("orf-olympus-e-pm1-16bit-4-3.orf", (4080, 3040), "4623438eb1bbded8da572ef28e80badc0853e256b54d95a2c24b573ccdfb34a9", true),
        ("orf-olympus-e-pm2-16bit-4-3.orf", (4640, 3472), "6a8206ca0788f6ce5d7e36bc7aecccf91ae8299d866cb27fdca8e2221f6b9527", true),
        ("orf-olympus-em1.orf", (4640, 3472), "f66855309d3a6b19598952649c382dfbaaf92eea1581142d8a693f1988b17433", true),
        ("orf-olympus-em10iii.orf", (4640, 3472), "431e3081ea9bc354f93e809c413b6a0232ae8ffd13073fbb3235a787680f150a", true),
        ("orf-olympus-pen-f-16bit-4-3-2.orf", (5200, 3904), "71113597675b824f75f14285008ae2a3e249560b11cf9501e9547faf6e5e91bb", true),
        ("orf-olympus-stylus1-16bit-4-3.orf", (4000, 2992), "0aefdad73c4fcd3485d55d6c8572b5727f4bba8634bf06f51c07ae7ce8d62ce9", true),
        ("orf-olympus-stylus11s-16bit-4-3.orf", (4000, 2992), "4d085068a8dd6cdef5cad531c62b0d833cd1536fbbf3ba461d963eae14bd0256", true),
        ("orf-olympus-tg-4-16bit-4-3.orf", (4640, 3472), "1e392a869bd51f60e59c3dd54da61f3a311ea59502b93d286c0635607305caa7", true),
        ("orf-olympus-tg-5-16bit-4-3.orf", (4040, 3016), "0584ef2e0beb97bbadd3208e3aecce64dfcb32f574b3b066aa4ed62d19f373ac", true),
        ("orf-olympus-tg-6-16bit-4-3.orf", (4040, 3016), "8cd1c2249e6910e8680c8028401cf32efda47c11e489bcb7c2797a2fc342fb03", true),
        ("orf-olympus-xz-1-16bit-4-3.orf", (3680, 2760), "1975c667dfdbb2a05a64e81e8b973db500f70df51c47bbe1d5c75378c8202cff", true),
        ("orf-om-system-om-1-16bit-4-3-2.orf", (8180, 6132), "5b6f56dec39b57f9693b23fa5b9ff5505899b2c4127a41345c9e0e47423d8723", true),
        ("orf-om-system-om-1-16bit-4-3-3.orf", (10400, 7792), "7a63127e35d84a0abb0561ec31fd8e2980a02434e0ddbf4c6d54fc38af588d66", true),
        ("orf-om-system-om-1-16bit-4-3.orf", (5220, 3912), "e76d36fd88a7559d30f4e93147ed9f09b3a4573578e311b53f767bdaf4857c31", true),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-2.orf", (8180, 6132), "6b766c10b540ca26df0f9bb59ac00bfecd7d920ae6ef0bd895fc90d86687d2d9", true),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-3.orf", (10400, 7792), "1a9c1059454be09d5f5adfa8554680713899939ef7e161c1db415dbca9de6a86", true),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-4.orf", (10386, 7792), "30f0ece6531a848b12bb6009bd0a67bf5783890d45427317da9fe514387ad58d", false),
        ("orf-om-system-om-1-mark-ii-16bit-4-3-5.orf", (8172, 6132), "ff5f436566de11195657cfaa5fe684e7682183650df68fa3d32b893af311e8f0", false),
        ("orf-om-system-om-1-mark-ii-16bit-4-3.orf", (5220, 3912), "c833242a92839771353e70a0f11620ce14f9b02f7c373f1217c2aa9c0845280c", true),
        ("orf-om-system-om-3-16bit-4-3-2.orf", (8180, 6132), "3af679462481db5da713fe4c10eae60ff6700c75ac59eeb700700efbd2b44d73", true),
        ("orf-om-system-om-3-16bit-4-3-3.orf", (10400, 7792), "4ef478d2fe9982d2980d356ac0c63a927d763f94119cfc0110e50be753506d1d", true),
        ("orf-om-system-om-3-16bit-4-3-4.orf", (10386, 7792), "a557e4e792680a3af9095f032197075442a3330007d2050d93dc94ae412b0baa", false),
        ("orf-om-system-om-3-16bit-4-3-5.orf", (8172, 6132), "db4f4e8933b01f939eab4123c2fb26cf832ba855273ee12192c1d531ca83322f", false),
        ("orf-om-system-om-3-16bit-4-3.orf", (5220, 3912), "2cc34fdbc6d8ea292ba1bedbac534628edf43ed94d559c42ca4630ab56e3b9da", true),
        ("orf-om-system-om-5-16bit-4-3-2.orf", (8200, 6132), "66bacd61d9ee5cdea46374fbb0f3e82a7d6daec3982a82370ba05d1914e3c22b", true),
        ("orf-om-system-om-5-16bit-4-3-3.orf", (10400, 7792), "70c9953fb8820837207a03103e35922757999557034496fb605a43c9cf6f617e", true),
        ("orf-om-system-om-5-16bit-4-3.orf", (5240, 3912), "c1b90d64d0cf5ea8c2fb0b50e09bef375bfffcb99117533030d5e4fecbfe7947", true),
        ("orf-om-system-om-5-mark-ii-16bit-4-3-2.orf", (8200, 6132), "4456dc6884848c5daf2f1c3ddd8b49074e6c8ccdd9c7b3b84a44bf7da695ed10", true),
        ("orf-om-system-om-5-mark-ii-16bit-4-3-3.orf", (10400, 7792), "1a84eee4f911d7e5f0ff574c6667d63895505f70386a3fcdec4434fce3f8a5d6", true),
        ("orf-om-system-om-5-mark-ii-16bit-4-3.orf", (5240, 3912), "ff3224ce2d75a8cabd07dfcc8522e95462fd4f22b0ce2452a5e469a8e43fcc8f", true),
        ("orf-om-system-tg-7-16bit-4-3.orf", (4040, 3016), "28a13068be6c25fb2116b52662f4d20b526d7ce6c53a2150dc280fbfe5a909a2", true),
        ("ori-olympus-e-m1markii-16bit-4-3-2.ori", (5240, 3912), "2f9936cfee04adb4021c54683fadad4e122d1bb8ba99cd355d6f8186bc871908", true),
        ("ori-olympus-e-m1markii-16bit-4-3.ori", (5240, 3912), "2ad414a84c4a7ce7a29f116a8574e0f0831fd7124ac53a05da5ae8732588db44", true),
        ("ori-olympus-e-m1markiii-16bit-4-3-2.ori", (5240, 3912), "b125a6d41c6076f2436fbf5c495948e00b07239bd1c789c821f4206ba7021486", true),
        ("ori-olympus-e-m1markiii-16bit-4-3.ori", (5240, 3912), "c4680bddb9c3959375fd64ee3af05715f0fdfbfcc854cc7db6c669b7d5ded79c", true),
        (
            "ori-olympus-e-m5-mark-ii-16bit-16bit-normal-4-3.ori",
            (4640, 3472),
            "036fcd4de8f14b1b084919f528d1203f71c87569b24810751b45da5a0dc99967",
            true,
        ),
        ("ori-om-system-om-1-16bit-4-3-2.ori", (5220, 3912), "efd10ef43c21fb2eabe0c0e866c13dd85ae6efb2b73748178c81304287fa3551", true),
        ("ori-om-system-om-1-16bit-4-3.ori", (5220, 3912), "9075cd520200f9c52e04ed1a011a0e90302f98fa8b53e97ec1f1e27f97ac6cbb", true),
        ("ori-om-system-om-1-mark-ii-16bit-4-3-2.ori", (5220, 3912), "3420f7b37cc44efcee87e3db0b193f9594253b2cff99bbaef5317e98a12a0236", true),
        ("ori-om-system-om-1-mark-ii-16bit-4-3-3.ori", (5220, 3912), "f6682e9bf18bbdf4c90b4e72179ac50c6f2aa89190baccab475e7e73fdf63f1a", true),
        ("ori-om-system-om-1-mark-ii-16bit-4-3-4.ori", (5220, 3912), "81e40e3691c6cd28b402ee3c897628d549b48f85c8090a804624e118e977b409", true),
        ("ori-om-system-om-1-mark-ii-16bit-4-3.ori", (5220, 3912), "567aeae2a4ad5292e6791ef9f34439a37afd729b3992cfe7e2c91efcf459d4c3", true),
        ("ori-om-system-om-3-16bit-4-3-2.ori", (5220, 3912), "aad1bcbd9fdd4fbf98c81f8fd8efdb8c4d34ee315a55a0921e422b78b45b01d6", true),
        ("ori-om-system-om-3-16bit-4-3-3.ori", (5220, 3912), "d50fa0df66ca58bda3d70c779b5baa083ca87f4bd594a54bf51ce88d53e72a0f", true),
        ("ori-om-system-om-3-16bit-4-3-4.ori", (5220, 3912), "f6d026b1c633b44fe5db87b1bc8c1674260c26fe3c3943b846fa3b9e20f082e7", true),
        ("ori-om-system-om-3-16bit-4-3.ori", (5220, 3912), "5dd9899995c67457dee924efcc8f952eb30c9004724c05199105b8a7363879a4", true),
        ("ori-om-system-om-5-16bit-4-3-2.ori", (5240, 3912), "b62c46d068fa46d3319b4c60555ea63bbbd2990ba9a91c0c21597a47d72bb244", true),
        ("ori-om-system-om-5-16bit-4-3.ori", (5240, 3912), "1e34762df0fdf6c2529e6df7c0a3265436ba211145b858a181ad9400a2a7fda0", true),
        ("ori-om-system-om-5-mark-ii-16bit-4-3-2.ori", (5240, 3912), "822e4349d8d627da1a9d19c3a771090c50bff2dc4d8024ba743ede95f0fff1d7", true),
        ("ori-om-system-om-5-mark-ii-16bit-4-3.ori", (5240, 3912), "dd8c00112d7d4bcc23b6559b4403884a981c58cbeddf90db05cc37ac018b19f5", true),
    ];
    let (mut seen, mut shared) = (0, 0);
    for &(name, (w, h), want, agreed) in CASES {
        let path = corpus().join("raw").join(name);
        let Ok(bytes) = std::fs::read(&path) else {
            lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
            continue;
        };
        let raw = decode(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((raw.width, raw.height), (w, h), "{name}: sensor size");
        let RawData::U16(samples) = &raw.data else { panic!("{name}: integer sensor data expected") };
        let mut hash = Sha256::new();
        for v in samples {
            hash.update(v.to_le_bytes());
        }
        assert_eq!(format!("{:x}", hash.finalize()), want, "{name}: sensor pixels differ from the pinned decode");
        seen += 1;
        shared += usize::from(agreed);
    }
    eprintln!("compressed ORF / ORI: {seen} of {} sensor mosaics match, {shared} of them also #2356's", CASES.len());
}
