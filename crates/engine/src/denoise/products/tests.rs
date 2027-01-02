//! What a product's making reserves at the memory gate.

use super::{JobSpec, MakeError, read_raw, reservation};
use crate::denoise::{Domain, LinearSpace};
use crate::tests::denoise::{gains_linear_loader, linear_manifest, synthetic_xtrans_dng_of};
use std::sync::Arc;

/// A small X-Trans DNG whose headers say it is `width` × `height`. Most of those samples are not there: only the headers
/// can be read.
fn xtrans_headers(width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (256usize, 256usize);
    let mut dng = synthetic_xtrans_dng_of(w, h, (0..w * h).map(|i| (i * 7919 % 16000) as u16).collect());
    // (the parser refuses a file with too few bytes for the size it declares, so the samples do not compress well)
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let ifd = u32_at(&dng, 4);
    let entries = usize::from(u16::from_le_bytes([dng[ifd], dng[ifd + 1]]));
    for e in (0..entries).map(|i| ifd + 2 + i * 12) {
        match u16::from_le_bytes([dng[e], dng[e + 1]]) {
            // ImageWidth, ImageLength
            256 => dng[e + 8..e + 12].copy_from_slice(&width.to_le_bytes()),
            257 => dng[e + 8..e + 12].copy_from_slice(&height.to_le_bytes()),
            // Compression: Deflate, which may hold this many samples in few bytes
            259 => dng[e + 8..e + 10].copy_from_slice(&8u16.to_le_bytes()),
            // TileWidth, TileLength: one tile holds the picture, as the file has one
            322 => dng[e + 8..e + 12].copy_from_slice(&width.next_multiple_of(16).to_le_bytes()),
            323 => dng[e + 8..e + 12].copy_from_slice(&height.next_multiple_of(16).to_le_bytes()),
            // ActiveArea: top, left, bottom, right
            50829 => {
                let at = u32_at(&dng, e + 8);
                dng[at + 8..at + 12].copy_from_slice(&height.to_le_bytes());
                dng[at + 12..at + 16].copy_from_slice(&width.to_le_bytes());
            }
            _ => {}
        }
    }
    dng
}

/// A picture over the denoiser's limit is refused from its headers, before a model is loaded or its samples and RGB are
/// allocated; Export's size estimate asks the same question.
#[test]
fn a_picture_too_large_for_a_linear_model_is_refused_from_its_headers() {
    let headers = |width: u32, height: u32| {
        let dng = xtrans_headers(width, height);
        let spec = JobSpec {
            path: "large.dng".into(),
            read: Some(Arc::new(move |_| Ok(dng.clone()))),
            product: "large.lcdn".into(),
            key: "k".into(),
            manifest: linear_manifest("identity"),
            onnx: "model.onnx".into(),
            model: Default::default(),
            warm_model: Default::default(),
            loader: gains_linear_loader(&Default::default(), [1.0; 3]),
            parallel: 1,
            run_on: crate::denoise::RunOn::Auto,
            hot_pixels: None,
        };
        read_raw(&spec).map(|(_, info)| info.active_area.width * info.active_area.height)
    };
    let limit = lightcraft_denoise::run::MAX_PIXELS;
    assert_eq!(headers(11_000, 10_000), Ok(limit), "a picture at the limit is taken");
    let over = headers(11_000, 10_001);
    assert!(matches!(&over, Err(MakeError::Failed(why)) if why.contains("too large")), "{over:?}");
}

#[test]
fn a_bayer_picture_reserves_its_mosaic_and_tiles() {
    assert_eq!(reservation(Domain::BayerToRgb, LinearSpace::CameraRgb, 12_000_000, 1, 0, 1), 12_000_000 * 20);
}

/// A linear-RGB picture's demosaic and its tiles do not overlap in time, but the RGB the demosaic makes lives through
/// both: the reservation must cover the larger of the two from before the decode, so neither the samples the decode
/// leaves nor that RGB is ever held uncharged.
#[test]
fn a_linear_picture_reserves_its_demosaic_as_well_as_its_tiles() {
    let pixels = 256 * 256;
    // a small picture: the demosaic's own 16 MiB of headroom is what decides
    assert!(reservation(Domain::LinearRgb, LinearSpace::CameraRgb, pixels, 1, 0, 1) >= pixels * 20 + (16 << 20));
    // a converted picture keeps the camera-domain clip map as well
    assert!(reservation(Domain::LinearRgb, LinearSpace::LinRec2020, pixels, 1, 0, 1) >= pixels * 32);
    // a three-sample picture keeps its own samples beside the RGB it makes
    assert!(reservation(Domain::LinearRgb, LinearSpace::CameraRgb, pixels, 3, 0, 1) >= pixels * 36 + (16 << 20));
    // a large picture is reserved for the larger phase, not both added together (36 B/px of demosaic against 32 of tiles
    // would be the demosaic's, so a one-sample converted picture is the one where the tiles decide)
    assert_eq!(reservation(Domain::LinearRgb, LinearSpace::LinRec2020, 12_000_000, 1, 0, 1), 12_000_000 * 32);
    assert_eq!(reservation(Domain::LinearRgb, LinearSpace::CameraRgb, 12_000_000, 3, 0, 1), 12_000_000 * 36 + (16 << 20));
    // and the model's own scratch, for every tile that runs at once, comes on top
    assert_eq!(reservation(Domain::LinearRgb, LinearSpace::CameraRgb, 12_000_000, 1, 1000, 4), 12_000_000 * 28 + 1000 * 4);
}
