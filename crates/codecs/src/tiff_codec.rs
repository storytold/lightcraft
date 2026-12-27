//! TIFF decode and header inspection via `craft-image-codecs`.

use crate::convert::{Buf, Meta, Model, Raw, check_size, finish};
use crate::{DecodeOptions, Decoded, Error, Format, Result};

const F: Format = Format::Tiff;

fn err(e: impl std::fmt::Display) -> Error {
    Error::Malformed(F, e.to_string())
}

pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    let info = craft_image_codecs::tiff_probe::decode_info(bytes, opts.max_pixels).map_err(probe_error)?;
    let orientation = info.orientation;
    let bit_depth = info.bit_depth;

    let ic_opts = craft_image_codecs::DecodeOptions {
        limits: craft_image_codecs::Limits {
            max_width: u32::MAX,
            max_height: u32::MAX,
            max_pixels: opts.max_pixels,
            // A strip or tile can outsize its pixels (a JPEG header, tile padding), and craft-image-codecs
            // now checks every allocation against this, so a small pixel budget keeps the 128 MiB floor.
            max_alloc: opts.max_pixels.saturating_mul(32).max(128 << 20),
        },
        keep_orientation: true,
    };
    let mut img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Tiff, bytes, &ic_opts).map_err(|e| match e {
        craft_image_codecs::CodecError::LimitExceeded(_) => Error::TooLarge(info.width as u64, info.height as u64),
        craft_image_codecs::CodecError::Unsupported { .. } => Error::Unsupported(F, "unsupported TIFF"),
        other => err(other),
    })?;
    if img.warnings.iter().any(|w| matches!(w, craft_image_codecs::DecodeWarning::Truncated { .. })) {
        return Err(err("truncated: image data past the end of the file"));
    }

    let (w, h) = (img.width(), img.height());
    check_size(F, w as u64, h as u64, opts)?;
    let model = match img.layout() {
        craft_image_codecs::ChannelLayout::Gray | craft_image_codecs::ChannelLayout::GrayA => Model::Gray,
        craft_image_codecs::ChannelLayout::Rgb | craft_image_codecs::ChannelLayout::Rgba => Model::Rgb,
        craft_image_codecs::ChannelLayout::Cmyk | craft_image_codecs::ChannelLayout::CmykA => Model::Cmyk,
        craft_image_codecs::ChannelLayout::Lab | craft_image_codecs::ChannelLayout::LabA => {
            return Err(Error::Unsupported(F, "CIE L*a*b* TIFF"));
        }
    };
    let alpha = img.layout().has_alpha();
    let meta = Meta { icc: img.icc.take(), xmp: img.meta.xmp.take(), orientation, ..Default::default() };
    let buf = match img.sample_type() {
        craft_image_codecs::SampleType::U8 => Buf::U8(img.into_data()),
        craft_image_codecs::SampleType::U16 => Buf::U16(img.to_u16_samples().ok_or_else(|| err("expected 16-bit samples"))?),
        craft_image_codecs::SampleType::F16 => {
            let bits = img.to_f16_samples().ok_or_else(|| err("expected 16-bit float samples"))?;
            Buf::F32(bits.into_iter().map(|h| h.to_f32()).collect())
        }
        craft_image_codecs::SampleType::F32 => Buf::F32(img.to_f32_samples().ok_or_else(|| err("expected 32-bit float samples"))?),
    };

    let raw = Raw { width: w as usize, height: h as usize, model, alpha, premultiplied: false, buf, bit_depth };
    finish(F, raw, meta, (w, h), opts)
}

/// Stored dimensions and orientation from the first IFD, without reading the image data. Refused,
/// as a decode would refuse it: a layout or compression we can't decode, or strips/tiles that
/// start past the end of the file (truncated). The compressed data itself is not checked.
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    craft_image_codecs::tiff_probe::header(bytes, DecodeOptions::default().max_pixels).map_err(probe_error)
}

/// The stored size of the page [`decode`] opens, from the file's directories alone: the first full-resolution page,
/// not a reduced copy or a mask stored before it (the first directory, which [`header`] reads).
pub(crate) fn size(bytes: &[u8]) -> Result<(u32, u32)> {
    let info = craft_image_codecs::tiff_info(bytes).map_err(err)?;
    let page = info.default_page().and_then(|i| info.pages.get(i)).ok_or_else(|| err("no image directory"))?;
    if page.width == 0 || page.height == 0 {
        return Err(err("zero dimension"));
    }
    Ok((page.width, page.height))
}

fn probe_error(error: craft_image_codecs::tiff_probe::Error) -> Error {
    match error {
        craft_image_codecs::tiff_probe::Error::TooLarge { width, height } => Error::TooLarge(u64::from(width), u64::from(height)),
        craft_image_codecs::tiff_probe::Error::Unsupported(reason) => Error::Unsupported(F, reason),
        craft_image_codecs::tiff_probe::Error::Malformed(message) => err(message),
    }
}

#[cfg(test)]
mod size_tests {
    /// A little-endian TIFF of 8-bit grey directories, in file order: (width, height, NewSubfileType).
    fn tiff(dirs: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut b = b"II*\0\0\0\0\0".to_vec();
        let mut link = 4;
        for &(w, h, kind) in dirs {
            let strip = b.len() as u32;
            b.extend((0..u32::from(w) * u32::from(h)).map(|i| (i * 7 % 256) as u8));
            let ifd = b.len() as u32;
            b[link..link + 4].copy_from_slice(&ifd.to_le_bytes());
            let tags: [(u16, u16, u32); 9] = [
                (254, 4, kind),
                (256, 3, u32::from(w)),
                (257, 3, u32::from(h)),
                (258, 3, 8),
                (259, 3, 1),
                (262, 3, 1),
                (273, 4, strip),
                (277, 3, 1),
                (279, 4, u32::from(w) * u32::from(h)),
            ];
            b.extend((tags.len() as u16).to_le_bytes());
            for (tag, ty, value) in tags {
                b.extend(tag.to_le_bytes());
                b.extend(ty.to_le_bytes());
                b.extend(1u32.to_le_bytes());
                b.extend(if ty == 3 {
                    (value as u16).to_le_bytes().into_iter().chain([0, 0]).collect::<Vec<_>>()
                } else {
                    value.to_le_bytes().to_vec()
                });
            }
            link = b.len();
            b.extend(0u32.to_le_bytes());
        }
        b
    }

    /// The size a decode is planned and priced by is that of the page it decodes: a reduced copy stored first is not
    /// the picture.
    #[test]
    fn the_size_is_that_of_the_page_a_decode_opens() {
        let reduced_first = tiff(&[(4, 3, 1), (32, 24, 0)]);
        let d = crate::decode(&reduced_first, crate::DecodeOptions::default()).unwrap();
        assert_eq!((d.source_width, d.source_height), (32, 24), "the decoder opens the full-resolution page");
        assert_eq!(crate::read_size(&reduced_first).unwrap(), (d.source_width, d.source_height), "its size, not the first directory's");
        let plain = tiff(&[(32, 24, 0), (4, 3, 1)]);
        assert_eq!(crate::read_size(&plain).unwrap(), (32, 24), "a first directory that is the picture, as before");
        let two_pages = tiff(&[(8, 6, 0), (32, 24, 0)]);
        let d = crate::decode(&two_pages, crate::DecodeOptions::default()).unwrap();
        assert_eq!(crate::read_size(&two_pages).unwrap(), (d.source_width, d.source_height), "the first page, not the largest");
        let only_reduced = tiff(&[(4, 3, 1)]);
        let d = crate::decode(&only_reduced, crate::DecodeOptions::default()).unwrap();
        assert_eq!(crate::read_size(&only_reduced).unwrap(), (d.source_width, d.source_height), "a file of reduced copies alone");
    }
}
