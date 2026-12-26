//! JPEG XL adapter to the shared `craft-jxl` codec.
//!
//! craft-jxl applies the codestream orientation itself, so the reported size is the upright one and
//! `orientation` is 1.

use crate::convert::{Buf, Meta, Model, Raw, check_size, finish};
use crate::space::{NamedSpace, SourceSpace, SpaceOrigin, Trc};
use crate::{DecodeOptions, Decoded, Error, Format, Result};

const F: Format = Format::Jxl;

/// The image's size (orientation applied, so swapped for orientations 5–8 against the stored size
/// [`decode`] reports as `source_width`/`source_height`) from its headers alone, no
/// frame loaded: what a merge's memory plan reads before it decodes anything. Unlike
/// [`crate::read_header`] (a small decode, as an import validates a file), it doesn't find a
/// file truncated after its headers. The shared decoder reads the headers and checks the size
/// against its pixel limit before it loads a frame: a limit of no pixels stops it there.
pub(crate) fn size(bytes: &[u8]) -> Result<(u32, u32)> {
    let limits = craft_jxl::DecodeLimits { max_pixels: 0, ..Default::default() };
    let (width, height) = match craft_jxl::decode(bytes, limits) {
        Err(craft_jxl::Error::PixelLimitExceeded { width, height, .. }) => (width, height),
        Err(e) => return Err(Error::Malformed(F, e.to_string())),
        Ok(_) => return Err(Error::Malformed(F, "the JPEG XL decoder ignored its pixel limit".into())),
    };
    check_size(F, u64::from(width), u64::from(height), &DecodeOptions::default())?;
    Ok((width, height))
}

pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    let limits = craft_jxl::DecodeLimits { max_pixels: opts.max_pixels, ..Default::default() };
    let decoded = craft_jxl::decode_with_color(bytes, limits, craft_jxl::OutputColor::LinearRec2020).map_err(|e| match e {
        craft_jxl::Error::PixelLimitExceeded { width, height, .. } => Error::TooLarge(u64::from(width), u64::from(height)),
        craft_jxl::Error::Malformed(message) | craft_jxl::Error::LimitExceeded(message) | craft_jxl::Error::InvalidImage(message) => {
            Error::Malformed(F, message)
        }
        craft_jxl::Error::Unsupported(message) | craft_jxl::Error::Encode(message) => Error::Malformed(F, message),
    })?;
    from_shared(decoded, opts)
}

fn from_shared(decoded: craft_jxl::Decoded, opts: &DecodeOptions) -> Result<Decoded> {
    let gray = matches!(decoded.layout, craft_jxl::Layout::Gray | craft_jxl::Layout::GrayAlpha);
    let alpha = decoded.layout.has_alpha();
    let pixels_linear_rec2020 = decoded.pixels_linear_rec2020;
    let rendered_icc = if !pixels_linear_rec2020 && decoded.metadata.icc.is_none() && !decoded.rendered_icc.is_empty() {
        Some(decoded.rendered_icc.clone())
    } else {
        None
    };
    let mut meta = Meta {
        orientation: Some(1),
        icc: decoded.metadata.icc.or(rendered_icc),
        exif: decoded.metadata.exif,
        xmp: decoded.metadata.xmp.map(|packet| String::from_utf8_lossy(&packet).trim_end_matches('\0').to_owned()),
        ..Default::default()
    };
    if pixels_linear_rec2020 {
        let mut space = SourceSpace::named(NamedSpace::Rec2020, SpaceOrigin::Container);
        space.trc = Some([Trc::Linear, Trc::Linear, Trc::Linear]);
        meta.already_linear = Some(space);
    } else if meta.icc.is_none() {
        return Err(Error::Malformed(F, "shared decoder did not report the rendered JPEG XL color profile".into()));
    }
    let raw = Raw {
        width: decoded.width as usize,
        height: decoded.height as usize,
        model: if gray { Model::Gray } else { Model::Rgb },
        alpha,
        premultiplied: decoded.pixels_premultiplied,
        buf: Buf::F32(decoded.pixels),
        bit_depth: decoded.bit_depth,
    };
    let mut result = finish(F, raw, meta, (decoded.width, decoded.height), opts)?;
    result.float = decoded.float_samples;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame as craft-jxl returns it for a file stored with `source_orientation`: already upright.
    fn upright(width: u32, height: u32, source_orientation: u32) -> craft_jxl::Decoded {
        craft_jxl::Decoded {
            width,
            height,
            layout: craft_jxl::Layout::Rgb,
            bit_depth: 8,
            float_samples: false,
            pixels: vec![0.5; width as usize * height as usize * 3],
            metadata: craft_jxl::Metadata::default(),
            source_orientation,
            rendered_cicp: None,
            rendered_icc: Vec::new(),
            xyb_encoded: false,
            pixels_linear_rec2020: true,
            pixels_premultiplied: false,
        }
    }

    /// A header read (a small decode for JPEG XL) catalogues `source_width` x `source_height` turned
    /// by `orientation`, so for a file stored sideways both have to describe the upright picture.
    #[test]
    fn rotated_source_reports_the_upright_size() {
        let (w, h) = (8, 12);
        for source_orientation in 1..=8 {
            let full = from_shared(upright(w, h, source_orientation), &DecodeOptions::default()).unwrap();
            assert_eq!((full.source_width, full.source_height), (full.width, full.height), "orientation {source_orientation}");
            assert_eq!(full.orientation, 1, "orientation {source_orientation}");

            let small = from_shared(upright(w, h, source_orientation), &DecodeOptions::fit(4, 4)).unwrap();
            assert_eq!((small.source_width, small.source_height), (full.width, full.height), "orientation {source_orientation}");
            assert!(small.width < small.height && small.height < full.height, "orientation {source_orientation}");
            assert_eq!(small.orientation, 1, "orientation {source_orientation}");
        }
    }
}
