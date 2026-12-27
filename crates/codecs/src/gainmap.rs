//! Gain map JPEGs (ISO 21496-1): an SDR base image plus a gain map that a decoder uses to rebuild
//! the HDR rendition, so the file looks right everywhere and lights up on HDR displays.
//!
//! The metadata formats and the arithmetic ([`compute`], [`apply`], [`GainMapMeta`]) are
//! `craft-gainmap`'s, re-exported here. This module lays the two images out in a JPEG:
//!
//! - [`encode_jpeg`] writes a gain map JPEG: the base with an MPF index (CIPA DC-007), the ISO
//!   21496-1 marker and Adobe/Google container XMP, followed by the gain map JPEG carrying the ISO
//!   21496-1 metadata, the Adobe `hdrgm` XMP (Android, Chrome) and Apple's description of the same
//!   map (what survives an iMessage send).
//! - [`read_jpeg`] finds and decodes the gain map of a gain map JPEG (ours, cameras, Lightroom),
//!   from its ISO 21496-1 metadata or, failing that, its `hdrgm` XMP, and refuses one no picture
//!   could have.

pub use craft_gainmap::{GainImage, GainMapMeta, GainMapOptions, ISO_URN, apply, compute};

use lightcraft_color::Mat3;
use lightcraft_raster::Rgb32f;

use crate::encode::{EncodeImage, EncodeMeta, Samples, jpeg_app_segments, xmp_segment};
use crate::icc::{self, IccKind};
use crate::{ChromaSubsampling, DecodeOptions, Error, Format, Result, SourceSpace, SpaceOrigin, jpeg, mat_apply};

/// Encode a gain map JPEG: `base` (8-bit SDR, 3 or 4 channels, colour-managed by `meta.icc`) and
/// its gain map, both at `quality`. `meta.xmp` is kept, with the gain map container added.
pub fn encode_jpeg(base: &EncodeImage, gain: &GainImage, m: &GainMapMeta, quality: u8, sub: ChromaSubsampling, meta: &EncodeMeta) -> Result<Vec<u8>> {
    let Samples::U8(data) = base.samples else {
        return Err(Error::Encode("gain map JPEG needs an 8-bit base image".into()));
    };
    let (w, h) = (base.width as usize, base.height as usize);
    if !matches!(base.channels, 3 | 4) {
        return Err(Error::Encode("gain map JPEG needs an RGB base image".into()));
    }
    let Some(base_bytes) = w.checked_mul(h).and_then(|pixels| pixels.checked_mul(base.channels as usize)) else {
        return Err(Error::Encode("gain map JPEG needs an RGB base image".into()));
    };
    if data.len() < base_bytes {
        return Err(Error::Encode("gain map JPEG needs an RGB base image".into()));
    }
    if w == 0 || h == 0 || w > u16::MAX as usize || h > u16::MAX as usize {
        return Err(Error::Encode("JPEG dimensions are limited to 65535".into()));
    }
    if !matches!(gain.channels, 1 | 3) || gain.width == 0 || gain.height == 0 {
        return Err(Error::Encode("gain map image is malformed".into()));
    }
    // Check the JPEG frame-header limit before multiplying dimensions, then validate the source
    // buffer with checked arithmetic on both 32- and 64-bit targets.
    if gain.width > u16::MAX as usize || gain.height > u16::MAX as usize {
        return Err(Error::Encode("JPEG dimensions are limited to 65535".into()));
    }
    let Some(gain_bytes) = gain.width.checked_mul(gain.height).and_then(|pixels| pixels.checked_mul(gain.channels)) else {
        return Err(Error::Encode("gain map image is malformed".into()));
    };
    if gain.data.len() < gain_bytes {
        return Err(Error::Encode("gain map image is malformed".into()));
    }
    if !m.is_valid() || m.multichannel != (gain.channels == 3) {
        return Err(Error::Encode("gain map metadata doesn't match the map".into()));
    }
    let gain_segs = vec![(0xE1, xmp_segment(&m.to_gain_map_xmp())?), (0xE2, m.to_iso())];
    let gain_jpeg =
        craft_jpeg::encode_baseline(&gain.data, gain.width, gain.height, gain.channels, quality, craft_jpeg::ChromaSubsampling::S444, &gain_segs)
            .map_err(|e| Error::Encode(e.to_string()))?;

    let xmp = craft_gainmap::primary_xmp(meta.xmp, gain_jpeg.len());
    let mut segs = jpeg_app_segments(&EncodeMeta { xmp: Some(&xmp), ..*meta })?;
    segs.push((0xE2, craft_gainmap::primary_iso_marker()));
    let sub = match sub {
        ChromaSubsampling::S444 => craft_jpeg::ChromaSubsampling::S444,
        ChromaSubsampling::S422 => craft_jpeg::ChromaSubsampling::S420,
        ChromaSubsampling::S420 => craft_jpeg::ChromaSubsampling::S420,
    };
    let primary = craft_jpeg::encode_baseline(data, w, h, base.channels as usize, quality, sub, &segs).map_err(|e| Error::Encode(e.to_string()))?;
    craft_metadata::mpf::write(&primary, &[(jpeg::MPF_GAIN_MAP, &gain_jpeg)]).map_err(|error| Error::Encode(format!("gain map JPEG: {error}")))
}

/// The most stops a usable map brightens or darkens by. HDR white is under 6 stops above SDR white
/// (10 000 against 203 nits), so more is damage, not a picture.
const MAX_STOPS: f32 = 16.0;
/// The largest usable offset, relative to SDR white (files use 0 or 1/64).
const MAX_OFFSET: f32 = 1.0;
/// How far a map's shape may be from its photo's, beside the rounding of a pixel on each side.
const SHAPE_SLACK: f64 = 0.02;
/// The pixels a map's decode may take however small its photo is: the decoder has its own overhead.
const MIN_DECODE_PIXELS: u64 = 1 << 16;

/// The gain map of a gain map JPEG.
#[derive(Clone, Debug, PartialEq)]
pub struct JpegGainMap {
    pub gain: GainImage,
    pub meta: GainMapMeta,
    /// The primaries the gains apply in, when those aren't the base image's. Only a map with a gain
    /// per colour says so: a single gain scales a colour alike in any primaries.
    pub space: Option<SourceSpace>,
}

impl JpegGainMap {
    /// Turn `image`, the decoded base (linear RGB in the primaries of `to_xyz_d50`, not turned by
    /// its orientation), into the photo's full HDR rendition.
    pub fn apply_to(&self, image: &mut Rgb32f, to_xyz_d50: &Mat3) -> Result<()> {
        let unusable = |why: String| Error::Malformed(Format::Jpeg, format!("gain map: {why}"));
        let between = |from: &Mat3, to: &Mat3| Some(to.inverse()?.mul(from).to_f32());
        let primaries = match &self.space {
            None => None,
            Some(own) => {
                let there_and_back = between(to_xyz_d50, &own.to_xyz_d50).zip(between(&own.to_xyz_d50, to_xyz_d50));
                Some(there_and_back.ok_or_else(|| unusable("its primaries have no inverse".into()))?)
            }
        };
        if let Some((there, _)) = &primaries {
            image.map_in_place(|p| mat_apply(there, p));
        }
        apply(&mut image.data, image.width, image.height, &self.gain, &self.meta, 1.0).map_err(|e| unusable(e.to_string()))?;
        if let Some((_, back)) = &primaries {
            image.map_in_place(|p| mat_apply(back, p));
        }
        Ok(())
    }
}

/// Whether a photo's markers say it has a gain map.
fn is_marked(m: &jpeg::Markers) -> bool {
    m.iso_gainmap.is_some() || m.xmp.as_deref().is_some_and(|x| x.contains("hdrgm:Version"))
}

/// Whether `bytes` is a JPEG whose photo says it has a gain map, readable or not: a file cut short
/// inside its map still does, though it is no [`is_gain_map_jpeg`].
pub fn claims_gain_map(bytes: &[u8]) -> bool {
    jpeg::parse_markers(bytes).is_some_and(|m| is_marked(&m))
}

/// Find and decode the gain map of a JPEG. `None` when it has none, or none that is usable: cut
/// short, larger than the photo or of another shape (left behind by an editor that cropped only the
/// photo), or with metadata no picture has. The primary image is decoded as usual
/// ([`crate::decode`]); combine the two with [`JpegGainMap::apply_to`]. Never a panic, like
/// [`crate::decode`].
pub fn read_jpeg(bytes: &[u8]) -> Option<JpegGainMap> {
    std::panic::catch_unwind(|| read_jpeg_unguarded(bytes)).unwrap_or(None)
}

/// [`read_jpeg`] without the panic guard (for fuzzing our own code paths).
#[doc(hidden)]
pub fn read_jpeg_unguarded(bytes: &[u8]) -> Option<JpegGainMap> {
    let m = jpeg::parse_markers(bytes).filter(is_marked)?;
    // (the index is read up to a fixed number of images)
    jpeg::mpf_images(&m).iter().find_map(|e| read_map(bytes.get(e.offset..e.offset.saturating_add(e.len))?, (m.width, m.height)))
}

/// The gain map in the JPEG `data`, of a photo `photo` pixels large.
fn read_map(data: &[u8], photo: (u32, u32)) -> Option<JpegGainMap> {
    let gm = jpeg::parse_markers(data)?;
    let mut meta = gm.iso_gainmap.as_deref().and_then(GainMapMeta::from_iso).or_else(|| gm.xmp.as_deref().and_then(GainMapMeta::from_hdrgm_xmp))?;
    if !is_plausible(&meta) || !belongs_to((gm.width, gm.height), photo) {
        return None;
    }
    // (what a map may allocate is bounded by its photo before it is decoded)
    let max_pixels = (u64::from(photo.0) * u64::from(photo.1)).max(MIN_DECODE_PIXELS);
    let (width, height, channels, codes) = jpeg::decode_codes8(data, &DecodeOptions { max_pixels, ..DecodeOptions::default() }).ok()?;
    if channels == 3 && !meta.multichannel {
        // a single-channel map stored as RGB: use its first channel
        let first: Vec<u8> = codes.as_chunks::<3>().0.iter().map(|c| c[0]).collect();
        return Some(JpegGainMap { gain: GainImage { width, height, channels: 1, data: first }, meta, space: None });
    }
    if channels == 1 && meta.multichannel {
        meta.multichannel = false;
        meta.fill_from_first();
    }
    // (a map that names no usable primaries of its own is taken to be in its base's)
    let own = meta.multichannel && !meta.use_base_colour_space;
    let space = gm.icc.as_deref().filter(|_| own).and_then(icc::parse).and_then(|p| match p.kind {
        IccKind::MatrixTrc { to_xyz_d50, trc } => Some(SourceSpace { named: p.named, to_xyz_d50, trc: Some(trc), origin: SpaceOrigin::IccMatrixTrc }),
        IccKind::Gray { .. } | IccKind::NeedsCms => None,
    });
    Some(JpegGainMap { gain: GainImage { width, height, channels, data: codes }, meta, space })
}

/// Whether metadata is not only valid but a picture's: see [`MAX_STOPS`] and [`MAX_OFFSET`].
fn is_plausible(m: &GainMapMeta) -> bool {
    let within = |v: &[f32; 3], limit: f32| v.iter().all(|x| x.abs() <= limit);
    m.is_valid()
        && within(&m.min, MAX_STOPS)
        && within(&m.max, MAX_STOPS)
        && within(&m.base_offset, MAX_OFFSET)
        && within(&m.alternate_offset, MAX_OFFSET)
}

/// Whether a map this large can be the map of a `photo`: no more pixels, and the same shape.
fn belongs_to(map: (u32, u32), photo: (u32, u32)) -> bool {
    let [(mw, mh), (pw, ph)] = [map, photo].map(|(w, h)| (f64::from(w), f64::from(h)));
    if mw < 1.0 || mh < 1.0 || mw * mh > pw * ph {
        return false;
    }
    let width = mh * pw / ph;
    (mw - width).abs() <= (1.0 + pw / ph).max(width * SHAPE_SLACK)
}

/// Whether `bytes` is a gain map JPEG with a usable gain map (cheap: no pixel decode).
pub fn is_gain_map_jpeg(bytes: &[u8]) -> bool {
    crate::sniff(bytes) == Some(Format::Jpeg)
        && jpeg::parse_markers(bytes).is_some_and(|m| {
            is_marked(&m)
                && jpeg::mpf_images(&m)
                    .iter()
                    .any(|e| bytes.get(e.offset..e.offset.saturating_add(e.len)).and_then(jpeg::parse_markers).is_some_and(|g| g.is_gain_map()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renditions(w: usize, h: usize) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
        // a ramp: SDR rolls off at 1, HDR keeps going to 6
        let hdr: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let t = (i % w) as f32 / (w - 1) as f32;
                let v = 0.01 + 6.0 * t * t;
                [v, v * 0.8, v * 0.6]
            })
            .collect();
        // a luminance tone map (one scale per pixel, as LightCraft's renders do), so a single
        // luminance gain can rebuild it exactly
        let sdr = hdr
            .iter()
            .map(|p| {
                let y = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                let k = 1.0 / (1.0 + y * 0.5);
                p.map(|v| v * k)
            })
            .collect();
        (sdr, hdr)
    }

    #[test]
    fn a_gain_map_wider_than_a_jpeg_allows_is_refused() {
        let base = [0u8; 3];
        let gain = GainImage { width: 65_536, height: 1, channels: 1, data: vec![0; 65_536] };
        let r = encode_jpeg(
            &EncodeImage::new(1, 1, 3, Samples::U8(&base)),
            &gain,
            &GainMapMeta::default(),
            90,
            ChromaSubsampling::S444,
            &EncodeMeta::default(),
        );
        assert!(matches!(r, Err(Error::Encode(m)) if m.contains("65535")));
    }

    fn encode_fixture(base: &EncodeImage<'_>, gain: &GainImage, meta: &GainMapMeta, sub: ChromaSubsampling) -> Result<Vec<u8>> {
        encode_jpeg(base, gain, meta, 90, sub, &EncodeMeta::default())
    }

    #[test]
    fn gain_map_encoder_rejects_malformed_buffers_and_metadata() {
        let base = [0u8; 3];
        let rgb = EncodeImage::new(1, 1, 3, Samples::U8(&base));
        let gain = GainImage { width: 1, height: 1, channels: 1, data: vec![128] };

        let short_base = EncodeImage::new(1, 1, 4, Samples::U8(&base));
        assert!(
            matches!(encode_fixture(&short_base, &gain, &GainMapMeta::default(), ChromaSubsampling::S444), Err(Error::Encode(m)) if m.contains("RGB base"))
        );

        let short_gain = GainImage { data: Vec::new(), ..gain.clone() };
        assert!(
            matches!(encode_fixture(&rgb, &short_gain, &GainMapMeta::default(), ChromaSubsampling::S444), Err(Error::Encode(m)) if m.contains("malformed"))
        );

        let wrong_metadata = GainMapMeta { multichannel: true, ..GainMapMeta::default() };
        assert!(matches!(encode_fixture(&rgb, &gain, &wrong_metadata, ChromaSubsampling::S444), Err(Error::Encode(m)) if m.contains("metadata")));
    }

    #[test]
    fn gain_map_jpeg_writer_preserves_supported_base_layouts_and_subsampling() {
        let gain = GainImage { width: 1, height: 1, channels: 1, data: vec![128] };
        let meta = GainMapMeta::default();
        let rgb = [10u8, 20, 30];
        let rgba = [10u8, 20, 30, 255];

        for (base, sub) in [
            (EncodeImage::new(1, 1, 3, Samples::U8(&rgb)), ChromaSubsampling::S444),
            (EncodeImage::new(1, 1, 3, Samples::U8(&rgb)), ChromaSubsampling::S422),
            (EncodeImage::new(1, 1, 3, Samples::U8(&rgb)), ChromaSubsampling::S420),
            (EncodeImage::new(1, 1, 4, Samples::U8(&rgba)), ChromaSubsampling::S420),
        ] {
            let encoded = encode_fixture(&base, &gain, &meta, sub).unwrap();
            assert!(is_gain_map_jpeg(&encoded));
            let decoded = crate::decode(&encoded, crate::DecodeOptions::default()).unwrap();
            assert_eq!((decoded.width, decoded.height), (1, 1));
            assert!(read_jpeg(&encoded).is_some());
        }
    }

    #[test]
    fn jpeg_round_trip_and_container_structure() {
        let (w, h) = (96, 64);
        let (sdr, hdr) = renditions(w, h);
        let (g, m) = compute(&sdr, &hdr, w, h, [0.2126, 0.7152, 0.0722], &GainMapOptions::default()).unwrap();
        let base: Vec<u8> =
            sdr.iter().flat_map(|p| p.map(|v| (lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8)).collect();
        let user_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"/></rdf:RDF></x:xmpmeta>"#;
        let meta = EncodeMeta { xmp: Some(user_xmp), ..EncodeMeta::default() };
        let file = encode_jpeg(&EncodeImage::new(w as u32, h as u32, 3, Samples::U8(&base)), &g, &m, 90, ChromaSubsampling::S444, &meta).unwrap();
        assert!(is_gain_map_jpeg(&file));
        // the primary decodes as an ordinary JPEG of the right size, and keeps the user's XMP
        let d = crate::decode(&file, crate::DecodeOptions::default()).unwrap();
        assert_eq!((d.width, d.height), (w as u32, h as u32));
        let x = d.xmp.unwrap();
        assert!(x.contains("xmlns:dc=") && x.contains("hdrgm:Version") && x.contains("Item:Semantic=\"GainMap\""));
        // the MPF index points at the gain map, typed as one
        let pm = jpeg::parse_markers(&file).unwrap();
        let e = jpeg::mpf_images(&pm);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].kind, jpeg::MPF_GAIN_MAP);
        assert_eq!(e[0].offset + e[0].len, file.len());
        // and the gain map reads back
        let r = read_jpeg(&file).unwrap();
        assert_eq!((r.gain.width, r.gain.height, r.gain.channels), (48, 32, 1));
        assert!((r.meta.max[0] - m.max[0]).abs() < 1e-5);
        // the gain map is never a thumbnail
        if let Some(t) = jpeg::embedded_thumbnail(&file, 32, 16) {
            assert_ne!(t.source, crate::ThumbnailSource::MpfPreview);
        }
    }

    #[test]
    fn garbage_never_panics() {
        assert!(read_jpeg(b"").is_none());
        assert!(read_jpeg(&[0xFF, 0xD8, 0xFF, 0xE2, 0x00, 0x04, 0, 0]).is_none());
        assert!(!is_gain_map_jpeg(&[0xFF, 0xD8]));
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE2, 0, 40];
        b.extend_from_slice(ISO_URN);
        b.extend_from_slice(&[0, 0, 0, 0, 0xFF, 1, 2, 3, 4]);
        assert!(read_jpeg(&b).is_none());
        let g = GainImage { width: 2, height: 2, channels: 1, data: vec![0; 3] };
        assert!(apply(&mut [[0.0; 3]; 4], 2, 2, &g, &GainMapMeta::default(), 1.0).is_err());
        assert!(compute(&[], &[], 0, 0, [0.3, 0.6, 0.1], &GainMapOptions::default()).is_err());
    }
}
