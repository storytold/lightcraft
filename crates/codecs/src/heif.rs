//! HEIF / HEIC (the iPhone and Mac photo format), read-only.
//!
//! Decoding lives in the optional `craft-heif` crate (heic-rs, a pure-Rust HEVC
//! still-picture decoder, plus a libheif-matching colour conversion), enabled by this crate's
//! `heif` feature — off by default because HEVC is patent-encumbered and whether a build carries
//! an HEVC decoder is the distributor's call (the same policy as the sibling PhotoCraft). Without
//! the feature, HEIF files are still detected and opening one is an [`Error::Unsupported`] error
//! saying so, never a panic.
//!
//! HEIF records orientation in the container (`irot`/`imir`, plus a `clap` crop), not in EXIF,
//! so the decoder applies them and `orientation` is reported as 1: the EXIF Orientation tag only
//! mirrors what the container says, and applying it as well would turn the photo twice.
//! The samples come back as 16-bit RGB in the container's own primaries, with its ICC profile
//! (iPhones: Display P3) or, without one, its `nclx` / VUI colour description; like every decoder
//! here, the colour interpretation happens in [`crate::convert::finish`].

#[cfg(feature = "heif")]
use crate::convert::{Buf, Meta, Model, Raw, finish};
use crate::{DecodeOptions, Decoded, Error, Format, Result};

const F: Format = Format::Heif;

/// The reason given when this build has no HEIF decoder.
#[cfg(not(feature = "heif"))]
pub(crate) const NOT_IN_BUILD: &str = "HEIC/HEIF support isn't included in this build of LightCraft";

#[cfg(not(feature = "heif"))]
pub(crate) fn decode(_bytes: &[u8], _opts: &DecodeOptions) -> Result<Decoded> {
    Err(Error::Unsupported(F, NOT_IN_BUILD))
}

#[cfg(not(feature = "heif"))]
pub(crate) fn decode_from(_bytes: &[u8], _opts: &DecodeOptions, _thumbnail_pixels: u64, _primary: bool) -> Result<Option<Decoded>> {
    Err(Error::Unsupported(F, NOT_IN_BUILD))
}

#[cfg(not(feature = "heif"))]
pub(crate) fn canvas_bytes(_bytes: &[u8]) -> Option<u64> {
    None
}

#[cfg(not(feature = "heif"))]
pub(crate) fn header(_bytes: &[u8]) -> Result<(u32, u32, u16)> {
    Err(Error::Unsupported(F, NOT_IN_BUILD))
}

#[cfg(feature = "heif")]
fn err(e: craft_heif::Error) -> Error {
    match e {
        craft_heif::Error::Unsupported(why) => Error::Unsupported(F, why),
        craft_heif::Error::Limit(m) | craft_heif::Error::Malformed(m) => Error::Malformed(F, m),
    }
}

/// The displayed size (container transforms applied, so orientation 1), from the container
/// alone: no picture is decoded.
#[cfg(feature = "heif")]
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    let info = craft_heif::probe(bytes).map_err(err)?;
    Ok((info.width, info.height, 1))
}

/// Bytes of the 16-bit RGB (RGBA with an alpha image) canvas the primary image is decoded to at its coded size, before
/// the container's crop and turns: from the container alone.
#[cfg(feature = "heif")]
pub(crate) fn canvas_bytes(bytes: &[u8]) -> Option<u64> {
    let info = craft_heif::probe(bytes).ok()?;
    let channels: u64 = if info.has_alpha { 4 } else { 3 };
    Some(u64::from(info.coded_width).saturating_mul(u64::from(info.coded_height)).saturating_mul(channels * 2))
}

#[cfg(feature = "heif")]
pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    decode_from(bytes, opts, opts.max_pixels, true)?.ok_or_else(|| Error::Malformed(F, "no image decoded".into()))
}

/// The thumbnail a small decode reads when it can (one of at most `thumbnail_pixels`, refused before it is
/// decoded), else the primary image (`primary`; without it, `Ok(None)`).
#[cfg(feature = "heif")]
pub(crate) fn decode_from(bytes: &[u8], opts: &DecodeOptions, thumbnail_pixels: u64, primary: bool) -> Result<Option<Decoded>> {
    // The container alone: the declared size is checked before any pixel is decoded.
    let info = craft_heif::probe(bytes).map_err(err)?;
    if primary && (info.width as u64).saturating_mul(info.height as u64) > opts.max_pixels {
        return Err(Error::TooLarge(info.width as u64, info.height as u64));
    }
    let options = craft_heif::Options { max_pixels: opts.max_pixels, apply_transforms: true, ..Default::default() };
    // A small decode (a thumbnail or a cataloguing probe) uses the file's own thumbnail image when
    // it is at least as large as asked: iPhones store one of 320 × 240, and decoding it is a
    // hundredth of the work of the 12 MP photo.
    let thumb = match opts.max_size {
        Some((mw, mh)) if mw > 0 && mh > 0 && mw.max(mh) < info.width.max(info.height) => {
            let options = craft_heif::Options { max_pixels: options.max_pixels.min(thumbnail_pixels), ..options };
            craft_heif::decode_thumbnail(bytes, mw.max(mh), &options).ok().flatten().filter(|t| {
                // Only a thumbnail of the same picture: same orientation and aspect within 1 %.
                let aspect = |w: u32, h: u32| w as f64 / h.max(1) as f64;
                (aspect(t.width, t.height) / aspect(info.width, info.height) - 1.0).abs() < 0.01
            })
        }
        _ => None,
    };
    let mut decoded = match thumb {
        Some(t) => t,
        None if primary => craft_heif::decode(bytes, &options).map_err(err)?,
        None => return Ok(None),
    };
    let c = decoded.colour;
    let cicp = craft_image_codecs::cicp::Cicp { primaries: c.primaries, transfer: c.transfer, matrix: c.matrix, full_range: c.full_range };
    // PQ or HLG (a camera's HDR HEIF): decoded to linear light as the shared decoders do for AVIF
    // (1.0 = BT.2408's 203 cd/m² white, highlights above it), on the declared primaries; an ICC
    // profile beside it described the encoded samples, not linear light
    let (buf, transfer, icc) = if cicp.is_hdr() {
        let layout = if decoded.has_alpha { craft_image_codecs::ChannelLayout::Rgba } else { craft_image_codecs::ChannelLayout::Rgb };
        let hdr_err = |e: craft_image_codecs::CodecError| Error::Malformed(F, e.to_string());
        let img = craft_image_codecs::Image::from_u16(decoded.width, decoded.height, layout, &decoded.data).map_err(hdr_err)?;
        let linear = craft_image_codecs::cicp::linearize(img, cicp).map_err(hdr_err)?;
        let samples = linear.to_f32_samples().ok_or_else(|| Error::Malformed(F, "expected float samples".into()))?;
        (Buf::F32(samples), craft_image_codecs::cicp::Cicp::TRANSFER_LINEAR, None)
    } else {
        (Buf::U16(std::mem::take(&mut decoded.data)), c.transfer, decoded.icc)
    };
    let raw = Raw {
        width: decoded.width as usize,
        height: decoded.height as usize,
        model: Model::Rgb,
        alpha: decoded.has_alpha,
        premultiplied: false,
        buf,
        bit_depth: decoded.bit_depth,
    };
    let meta = Meta {
        icc,
        exif: decoded.exif,
        xmp: decoded.xmp,
        orientation: Some(1),
        // Used when there is no (usable) ICC profile.
        hint: crate::space::SourceSpace::from_cicp(c.primaries, transfer),
        ..Default::default()
    };
    let mut result = finish(F, raw, meta, (info.width, info.height), opts)?;
    // HEIF samples are integer, also when HDR decoding made them float (`bit_depth` stays the file's)
    result.float = false;
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use crate::{Format, sniff};

    /// The container header both builds recognise, whatever the feature says.
    const HEIC_HEADER: &[u8] = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";

    #[test]
    fn heif_is_always_recognised() {
        assert_eq!(sniff(HEIC_HEADER), Some(Format::Heif));
    }

    #[test]
    fn can_decode_follows_the_feature() {
        assert_eq!(Format::Heif.can_decode(), cfg!(feature = "heif"));
    }

    #[cfg(not(feature = "heif"))]
    #[test]
    fn without_the_feature_heif_is_a_clear_unsupported_error() {
        let r = crate::decode(HEIC_HEADER, crate::DecodeOptions::default());
        assert!(matches!(&r, Err(crate::Error::Unsupported(Format::Heif, why)) if why.contains("isn't included in this build")), "{r:?}");
        let h = crate::read_header(HEIC_HEADER);
        assert!(matches!(&h, Err(crate::Error::Unsupported(Format::Heif, why)) if why.contains("isn't included in this build")), "{h:?}");
    }

    /// Found by PhotoCraft's `decode_heif` fuzz target: a malformed box makes heic-rs 0.1.1 slice
    /// out of range (`boxes.rs:130`). It must be an error, not a crash.
    #[cfg(feature = "heif")]
    const HEIC_RS_BOX_PANIC: [u8; 72] = [
        0x00, 0x00, 0x00, 0x24, 0x66, 0x74, 0x79, 0x70, 0x68, 0x65, 0x69, 0x63, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x69, 0x66, 0x31, 0x4d, 0x69, 0x50,
        0x72, 0x6d, 0x69, 0x61, 0x66, 0x4d, 0x69, 0x48, 0x42, 0x72, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x75, 0x75, 0x69, 0x64, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08, 0x08, 0x00, 0x03, 0x01, 0x03, 0x70,
        0x00, 0xa8, 0x00,
    ];

    #[cfg(feature = "heif")]
    #[test]
    fn a_heic_rs_panic_is_a_malformed_error() {
        let r = crate::decode(&HEIC_RS_BOX_PANIC, crate::DecodeOptions::default());
        assert!(matches!(&r, Err(crate::Error::Malformed(Format::Heif, _))), "{r:?}");
        assert!(crate::read_header(&HEIC_RS_BOX_PANIC).is_err());
    }

    #[cfg(feature = "heif")]
    #[test]
    fn an_image_sequence_is_unsupported() {
        // An ftyp with no meta box: a video track, not a still.
        let r = crate::decode(b"\0\0\0\x18ftypmsf1\0\0\0\0msf1hevc", crate::DecodeOptions::default());
        assert!(matches!(&r, Err(crate::Error::Unsupported(Format::Heif, why)) if why.contains("sequence")), "{r:?}");
    }

    /// Each picture a decode may pick is held to its own price: a thumbnail over `copy_pixels` is not decoded (the
    /// whole picture is, when `whole`), and nothing is decoded when neither may be.
    #[cfg(feature = "heif")]
    #[test]
    fn decode_within_holds_each_picture_it_may_pick_to_its_price() {
        use craft_heif::testdata::{Spec, build};
        let light = |_: u32, _: u32| [200u16, 128, 128];
        let dark = |_: u32, _: u32| [40u16, 128, 128];
        let file = build(&Spec { thumbnail: Some(&dark), ..Spec::new(256, 192, &light) });
        let small = crate::DecodeOptions::fit(100, 100);
        let thumb = 128 * 96;
        // which picture was decoded: the dark thumbnail or the light primary
        let pick = |d: Option<crate::Decoded>| d.map(|d| if d.image.data[0][1] < 0.2 { "thumbnail" } else { "primary" });
        let within = |copy, whole| pick(crate::decode_within(&file, small, copy, whole).unwrap());
        assert_eq!(within(thumb, true), Some("thumbnail"), "the thumbnail at its price");
        assert_eq!(within(thumb, false), Some("thumbnail"), "the thumbnail alone");
        assert_eq!(within(thumb - 1, true), Some("primary"), "a thumbnail past its price: the whole picture");
        assert_eq!(within(thumb - 1, false), None, "neither");
        assert_eq!(pick(crate::decode(&file, small).ok()), within(u64::MAX, true), "an ordinary decode");
        let pixels = [10u8, 120, 230, 80, 40, 20];
        let png =
            crate::encode::encode_png(&crate::encode::EncodeImage::new(2, 1, 3, crate::encode::Samples::U8(&pixels)), &Default::default()).unwrap();
        assert!(crate::decode_within(&png, small, 0, true).unwrap().is_some(), "another format: its one picture");
        assert!(crate::decode_within(&png, small, u64::MAX, false).unwrap().is_none(), "nothing it may pick");
    }

    /// The canvas a decode fills is the coded picture, before its crop: larger than the picture the size tells.
    #[cfg(feature = "heif")]
    #[test]
    fn the_decode_canvas_is_the_coded_picture() {
        use craft_heif::testdata::{Prop, Spec, build};
        let grey = |_: u32, _: u32| [128u16, 128, 128];
        let cropped = build(&Spec { props: vec![Prop::Clap(64, 48, 0, 0)], ..Spec::new(256, 192, &grey) });
        let (w, h) = crate::read_size(&cropped).unwrap();
        let canvas = crate::decode_canvas_bytes(&cropped).unwrap();
        assert!(u64::from(w) * u64::from(h) < 256 * 192, "the size told is the cropped picture's");
        assert!(canvas >= 256 * 192 * 3 * 2, "the coded picture's 16-bit RGB samples: {canvas}");
        assert_eq!(crate::decode_canvas_bytes(HEIC_HEADER), None, "a container that can't be read");
    }
}
