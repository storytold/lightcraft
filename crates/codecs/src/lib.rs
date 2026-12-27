//! Standard image codecs for LightCraft (layer L1).
//!
//! - [`sniff`] detects the container format (and flags camera raws for `lightcraft-raw`).
//! - [`decode`] decodes JPEG, PNG, TIFF, WebP, GIF, BMP, PSD (merged composite) and JPEG XL into
//!   **linear-light** [`Rgb32f`] in the source's own primaries, described by [`SourceSpace`]; ICC
//!   profiles (matrix/TRC exactly, LUT/CMYK via the `moxcms` CMS), 16-bit and float precision are
//!   preserved. EXIF/XMP/ICC blobs are passed through untouched; orientation is reported, never applied.
//! - [`to_working`] converts a decode result to linear Rec.2020 D65 (the pipeline working space).
//! - [`read_header`] reads a file's dimensions and orientation from its headers, without
//!   decoding pixels (import probes).
//! - [`decode_thumbnail`] is the fast path for grid thumbnails (EXIF thumbnail or DCT-scaled decode).
//! - [`encode`] writes JPEG, PNG, TIFF, lossless WebP and, on native targets, AVIF (feature `avif`) and
//!   JPEG XL ([`encode_jxl`], feature `jxl`), embedding
//!   ICC/EXIF/XMP. [`icc::write_matrix_trc`] builds profiles for export.
//! - [`video`] encodes AV1 video (native, feature `avif`) and writes it as MP4 or WebM.
//!
//! No decoder panics on malformed input (property-tested).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod avif_decode;
mod convert;
pub mod display;
pub mod encode;
pub mod exif;
pub mod gainmap;
mod heif;
pub mod icc;
mod jpeg;
#[cfg(feature = "jxl")]
mod jxl;
mod jxl_encode;
mod other;
mod png_codec;
pub mod print;
pub mod proof;
mod psd;
mod sniff;
pub mod space;
mod tiff_codec;
pub mod video;
mod webp;

pub use encode::{
    ChromaSubsampling, EncodeImage, EncodeMeta, HDR_REFERENCE_WHITE_NITS, HLG_REFERENCE_PEAK_NITS, HdrTransfer, PngCompression, Samples,
    TiffCompression, encode_avif, encode_avif_hdr, encode_avif_pq, encode_jpeg, encode_png, encode_png_pq, encode_png_with, encode_psd, encode_tiff,
    encode_webp_lossless, hlg_signal,
};
pub use jxl_encode::{JxlColour, JxlEffort, JxlOptions, encode_jxl};
pub use sniff::{Format, sniff};
pub use space::{NamedSpace, SourceSpace, SpaceOrigin, Trc};

use lightcraft_raster::{Plane, Rgb32f, Rgba8};
use serde::{Deserialize, Serialize};

/// Codec errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unrecognised image format")]
    UnknownFormat,
    #[error("{0:?} decoding is not supported: {1}")]
    Unsupported(Format, &'static str),
    #[error("malformed {0:?} data: {1}")]
    Malformed(Format, String),
    #[error("image too large: {0}×{1}")]
    TooLarge(u64, u64),
    #[error("encode error: {0}")]
    Encode(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Decode options.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecodeOptions {
    /// Fit the result within this box (never upscales). For small previews of 12-bit gray
    /// and RGB JPEGs, use DCT scaling before the final linear-light resample.
    pub max_size: Option<(u32, u32)>,
    /// Refuse images with more pixels than this (default 1 Gpx).
    pub max_pixels: u64,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions { max_size: None, max_pixels: 1 << 30 }
    }
}

impl DecodeOptions {
    pub fn fit(w: u32, h: u32) -> Self {
        DecodeOptions { max_size: Some((w, h)), ..Default::default() }
    }
}

/// A decoded image.
#[derive(Clone, Debug)]
pub struct Decoded {
    pub format: Format,
    /// Linear light, in the primaries described by [`Decoded::space`].
    pub image: Rgb32f,
    /// Straight (unassociated) alpha 0..1, when the source has transparency.
    pub alpha: Option<Plane>,
    pub space: SourceSpace,
    /// Bits per sample in the file (8, 16, 32, …).
    pub bit_depth: u8,
    /// Sample format in the file was floating point.
    pub float: bool,
    pub has_alpha: bool,
    /// The source is grayscale (expanded to RGB in `image`).
    pub grayscale: bool,
    /// The source was CMYK (converted).
    pub cmyk: bool,
    /// EXIF orientation value 1..=8 (1 when absent). **Not applied** to `image`.
    pub orientation: u16,
    /// TIFF-structured EXIF bytes (starting at the `II`/`MM` byte-order mark), if embedded.
    /// For TIFF files the file itself is the TIFF structure and this is `None`.
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<String>,
    pub icc: Option<Vec<u8>>,
    /// Dimensions of `image`.
    pub width: u32,
    pub height: u32,
    /// Full-resolution dimensions of the source (differs from `width`/`height` when scaled).
    pub source_width: u32,
    pub source_height: u32,
}

impl Decoded {
    /// Pixels converted to linear Rec.2020 D65.
    pub fn to_working(&self) -> Rgb32f {
        to_working(self)
    }

    /// Convert owned pixels to the working space in their existing allocation.
    pub fn into_working(self) -> Rgb32f {
        self.into_working_with_alpha().0
    }

    /// Convert owned pixels in place, flattening onto white and returning the straight alpha separately.
    pub fn into_working_with_alpha(self) -> (Rgb32f, Option<Plane>) {
        let image = working_pixels(self.image, &self.space, self.alpha.as_ref());
        (image, self.alpha)
    }

    /// Display-encoded 8-bit sRGB (gamut clipped), with alpha.
    pub fn to_srgb8(&self) -> Rgba8 {
        let m = self.space.to_space(&lightcraft_color::SRGB);
        let ident = m == lightcraft_color::Mat3::IDENTITY;
        let m = m.to_f32();
        let enc = lightcraft_color::transfer::encode_srgb8;
        let mut out = Rgba8::new(self.image.width, self.image.height);
        let alpha = self.alpha.as_ref();
        lightcraft_raster::par_rows(&mut out.data, self.image.width, |y, row| {
            let src = self.image.row(y);
            let a = alpha.map(|a| a.row(y));
            for (x, (o, p)) in row.iter_mut().zip(src).enumerate() {
                let q = if ident { *p } else { mat_apply(&m, *p) };
                let al = a.map(|a| (a[x].clamp(0.0, 1.0) * 255.0 + 0.5) as u8).unwrap_or(255);
                *o = [enc(q[0]), enc(q[1]), enc(q[2]), al];
            }
        });
        out
    }
}

#[inline]
pub(crate) fn mat_apply(m: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
        m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
        m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
    ]
}

/// Decode any supported format (see [`Format::can_decode`]).
///
/// Malformed input yields an error, never a panic: on unwinding targets a panic inside a third-party
/// decoder is caught and reported as [`Error::Malformed`].
pub fn decode(bytes: &[u8], opts: DecodeOptions) -> Result<Decoded> {
    let format = sniff(bytes).ok_or(Error::UnknownFormat)?;
    std::panic::catch_unwind(|| decode_unguarded(bytes, format, &opts)).unwrap_or_else(|_| Err(Error::Malformed(format, "decoder panicked".into())))
}

/// [`decode`] of `bytes` with each picture it may pick held to what the caller priced, before that picture is decoded:
/// a smaller copy of the picture kept in the file (a HEIF's thumbnail, which a small request reads first) only when it
/// has at most `copy_pixels` (a larger one is refused before it is read, and the whole picture is taken instead), the
/// whole picture only when `whole` (the caller can hold it). `Ok(None)`: no picture it may pick serves `opts`. Every
/// format but HEIF keeps one picture only: the whole one.
pub fn decode_within(bytes: &[u8], opts: DecodeOptions, copy_pixels: u64, whole: bool) -> Result<Option<Decoded>> {
    if sniff(bytes) != Some(Format::Heif) {
        return if whole { decode(bytes, opts).map(Some) } else { Ok(None) };
    }
    let decoded = std::panic::catch_unwind(|| heif::decode_from(bytes, &opts, copy_pixels, whole))
        .unwrap_or_else(|_| Err(Error::Malformed(Format::Heif, "decoder panicked".into())))?;
    if let Some(d) = &decoded {
        check_has_pixels(Format::Heif, &d.image)?;
    }
    Ok(decoded)
}

/// A JPEG for display, fast: fitted within `max_w × max_h` (never enlarged) as 8-bit sRGB with its
/// EXIF orientation (1..=8, not applied), the picture `decode(bytes, DecodeOptions::fit(..))
/// .to_srgb8()` gives within a few levels, in about half the time for a large camera preview.
/// `Ok(None)` when the file is not a plain 8-bit sRGB JPEG (an ICC profile or an Adobe RGB EXIF
/// hint, CMYK, 12-bit, lossless or arithmetic coding) or its headers can't be read: use
/// [`decode`], which reports a malformed header as an error. Bad scan data is an error here, and
/// nothing is ever a panic.
pub fn decode_jpeg_srgb8_fit(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Option<(lightcraft_raster::Rgba8, u16)>> {
    if sniff(bytes) != Some(Format::Jpeg) {
        return Ok(None);
    }
    std::panic::catch_unwind(|| jpeg::srgb8_fit(bytes, max_w, max_h))
        .unwrap_or_else(|_| Err(Error::Malformed(Format::Jpeg, "decoder panicked".into())))
}

/// What a file's headers say about its image: enough to catalogue it without decoding pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub format: Format,
    /// Full-resolution dimensions with `orientation` **not** applied ([`Decoded::source_width`]). A JPEG XL file
    /// stored turned gives its upright size: its decoder turns it, and `orientation` is 1.
    pub width: u32,
    pub height: u32,
    /// EXIF/TIFF orientation 1..=8, 1 when absent ([`Decoded::orientation`]).
    pub orientation: u16,
}

/// Read the dimensions and orientation of any format [`decode`] supports, agreeing with
/// what a decode reports (the size is the one `orientation` applies to; a JPEG XL file stored
/// turned gives its upright size and orientation 1), without decoding pixels: JPEG, PNG, TIFF,
/// WebP, PSD and HEIF are read from their headers (markers, chunks, IFD, resources, boxes). GIF,
/// BMP and JPEG XL fall back to a small decode.
///
/// The header readers also refuse what a decode would refuse before reaching the pixels (an
/// unsupported layout, compression or frame type) and files whose image data is cut short
/// (truncated: the data runs past the end of the file, or a JPEG's markers don't reach its
/// end-of-image marker). Damage *inside* compressed data that is all present is only found by a
/// decode. Malformed input yields an error, never a panic (as for [`decode`], a panic inside a
/// third-party parser is caught on unwinding targets).
pub fn read_header(bytes: &[u8]) -> Result<Header> {
    let format = sniff(bytes).ok_or(Error::UnknownFormat)?;
    std::panic::catch_unwind(|| read_header_unguarded(bytes, format))
        .unwrap_or_else(|_| Err(Error::Malformed(format, "header reader panicked".into())))
}

/// A file's width and height as cheaply as its format allows, for planning memory before a
/// decode. GIF, BMP and JPEG XL skip the small validation decode that [`read_header`] can run
/// at import; a JPEG's is read from its markers, for every frame [`decode`] reads (an arithmetic-coded one too,
/// which [`read_header`] refuses). The size is stored (orientation not applied), except for JPEG XL, whose width and
/// height are swapped for orientations 5–8. Rely only on the pixel count and the long side.
pub fn read_size(bytes: &[u8]) -> Result<(u32, u32)> {
    let format = sniff(bytes).ok_or(Error::UnknownFormat)?;
    std::panic::catch_unwind(|| read_size_unguarded(bytes, format)).unwrap_or_else(|_| Err(Error::Malformed(format, "header reader panicked".into())))
}

/// The largest pixel buffers a decode holds at once, told from the file's headers before any pixel is decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeBuffers {
    /// Bytes of the decoded samples, at the depth they are decoded to (8 or 16 bits).
    pub samples: u64,
    /// Pixels of the float picture they are converted to: the size decoded, or the fitted size when the
    /// conversion fits it while it reads the samples.
    pub picture: u64,
    /// Bytes the decoder holds beside the samples while it decodes them, and frees before they are converted:
    /// the DCT coefficients of the whole image (a progressive or 12-bit frame) and what it reconstructs from
    /// them; 0 for a frame it decodes a row of blocks at a time.
    pub decoding: u64,
}

/// [`DecodeBuffers`] of a JPEG decoded within `opts`, as [`decode`] would choose them: a reduced DCT decode
/// (12-bit grey or colour), else the whole frame; converted to float fitted (8-bit grey or colour, at most half
/// its size: also with a profile the CMS converts whole, as it is converted fitted when the CMS can't be built, so
/// `picture` is the least either way holds), else whole. `None` for any other format or when its markers can't be
/// read.
pub fn jpeg_decode_buffers(bytes: &[u8], opts: DecodeOptions) -> Option<DecodeBuffers> {
    if sniff(bytes) != Some(Format::Jpeg) {
        return None;
    }
    std::panic::catch_unwind(|| jpeg::buffers(bytes, &opts)).ok().flatten()
}

/// Bytes of the canvas a decode of the whole picture fills at the size it is coded, before the file's own crop and
/// turns make it the picture [`read_size`] tells (a HEIF's or an AVIF's 16-bit samples), told from the container
/// before any pixel is decoded. `None` for every other format (decoded at the size it tells) and when the container
/// can't be read.
pub fn decode_canvas_bytes(bytes: &[u8]) -> Option<u64> {
    match sniff(bytes) {
        Some(Format::Heif) => std::panic::catch_unwind(|| heif::canvas_bytes(bytes)).ok().flatten(),
        Some(Format::Avif) => std::panic::catch_unwind(|| avif_decode::canvas_bytes(bytes)).ok().flatten(),
        _ => None,
    }
}

/// [`read_size`] without the panic guard (for fuzzing our own code paths).
#[doc(hidden)]
pub fn read_size_unguarded(bytes: &[u8], format: Format) -> Result<(u32, u32)> {
    match format {
        #[cfg(feature = "jxl")]
        Format::Jxl => jxl::size(bytes),
        Format::Gif | Format::Bmp => other::size(bytes, format),
        Format::Jpeg => jpeg::size(bytes),
        Format::Tiff => tiff_codec::size(bytes),
        _ => read_header_unguarded(bytes, format).map(|h| (h.width, h.height)),
    }
}

/// [`read_header`] without the panic guard (for fuzzing our own code paths).
#[doc(hidden)]
pub fn read_header_unguarded(bytes: &[u8], format: Format) -> Result<Header> {
    let (width, height, orientation) = match format {
        Format::Jpeg => jpeg::header(bytes)?,
        Format::Png => png_codec::header(bytes)?,
        Format::Tiff => tiff_codec::header(bytes)?,
        Format::WebP => webp::header(bytes)?,
        Format::Psd => psd::header(bytes)?,
        Format::Heif => heif::header(bytes)?,
        Format::Avif => avif_decode::header(bytes)?,
        Format::Gif | Format::Bmp => other::header(bytes, format)?,
        // rare here (or, for JPEG XL, without a header reader yet): a small decode, as before
        _ => {
            let d = decode_unguarded(bytes, format, &DecodeOptions::fit(64, 64))?;
            (d.source_width, d.source_height, d.orientation)
        }
    };
    Ok(Header { format, width, height, orientation })
}

/// Decode a JPEG preview with its enclosing container's colour space as a fallback.
/// A JPEG carrying ICC or EXIF metadata keeps its own interpretation. The fallback is applied
/// before transfer decoding and linear-light resizing, never to already-resampled pixels.
pub fn decode_jpeg_with_fallback(bytes: &[u8], opts: DecodeOptions, fallback: NamedSpace) -> Result<Decoded> {
    std::panic::catch_unwind(|| jpeg::decode_with_fallback(bytes, &opts, Some(fallback)))
        .unwrap_or_else(|_| Err(Error::Malformed(Format::Jpeg, "decoder panicked".into())))
}

/// [`decode`] without the panic guard (for fuzzing our own code paths).
#[doc(hidden)]
pub fn decode_unguarded(bytes: &[u8], format: Format, opts: &DecodeOptions) -> Result<Decoded> {
    let opts = *opts;
    // The reason a format can't be decoded lives in one place, `Format::not_decodable`.
    let unsupported = || Err(Error::Unsupported(format, format.not_decodable().unwrap_or("not decodable in this build")));
    let d = match format {
        Format::Jpeg => jpeg::decode(bytes, &opts),
        Format::Png => png_codec::decode(bytes, &opts),
        Format::Tiff => tiff_codec::decode(bytes, &opts),
        Format::WebP => webp::decode(bytes, &opts),
        Format::Gif | Format::Bmp => other::decode(bytes, format, &opts),
        Format::Psd => psd::decode(bytes, &opts),
        #[cfg(feature = "jxl")]
        Format::Jxl => jxl::decode(bytes, &opts),
        #[cfg(not(feature = "jxl"))]
        Format::Jxl => unsupported(),
        Format::Heif => heif::decode(bytes, &opts),
        Format::Avif => avif_decode::decode(bytes, &opts),
        Format::RawTiffLike | Format::RawOther => unsupported(),
    }?;
    check_has_pixels(format, &d.image)?;
    Ok(d)
}

/// An image with no pixels (a malformed header claiming zero width or height, a `w × h` that
/// overflows, or a buffer shorter than its size) is refused, so nothing downstream sees an empty
/// image.
fn check_has_pixels(format: Format, image: &Rgb32f) -> Result<()> {
    let (w, h) = (image.width, image.height);
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| image.data.len() < n) {
        return Err(Error::Malformed(format, "image has no pixels".into()));
    }
    Ok(())
}

/// Convert a decode result to linear Rec.2020 D65 (Bradford-adapted), the develop working space.
///
/// The working space has no alpha: transparency is flattened onto white, in linear light like the rest
/// of the pipeline (issue #1212).
pub fn to_working(d: &Decoded) -> Rgb32f {
    working_pixels(d.image.clone(), &d.space, d.alpha.as_ref())
}

fn working_pixels(mut img: Rgb32f, space: &SourceSpace, alpha: Option<&Plane>) -> Rgb32f {
    if !space.is_working() {
        let m = space.to_working().to_f32();
        img.map_in_place(|p| mat_apply(&m, p));
    }
    // white is (1, 1, 1) in the working space too: the conversion is white-preserving
    if let Some(a) = alpha.filter(|a| a.width == img.width && a.height == img.height) {
        for (p, &av) in img.data.iter_mut().zip(&a.data) {
            let av = av.clamp(0.0, 1.0);
            *p = p.map(|c| c * av + (1.0 - av));
        }
    }
    img
}

/// Where a thumbnail came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThumbnailSource {
    /// The JPEG thumbnail embedded in EXIF (IFD1).
    ExifThumbnail,
    /// An MPF (CIPA DC-007) preview image embedded in a JPEG.
    MpfPreview,
    /// A (DCT-)scaled decode of the main image.
    Scaled,
}

/// A small display-ready image.
#[derive(Clone, Debug)]
pub struct Thumbnail {
    /// 8-bit sRGB with alpha, fitted within `max_edge` (orientation **not** applied).
    pub image: Rgba8,
    pub orientation: u16,
    pub source: ThumbnailSource,
    pub source_width: u32,
    pub source_height: u32,
}

/// Thumbnail request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThumbnailOptions {
    /// Fit the result within `max_edge × max_edge`.
    pub max_edge: u32,
    /// Accept an embedded preview whose long edge is at least this (it is then returned at its own,
    /// smaller size). Defaults to `max_edge`, i.e. only previews that need no upscaling. Lower it
    /// (e.g. 160 for typical EXIF thumbnails) for an instant placeholder.
    pub min_embedded_edge: u32,
    /// Maximum source pixels for fallback decoding (default 64 MP). Non-JPEG formats
    /// decode at source resolution before resizing, so output size does not bound memory.
    #[serde(default = "thumbnail_max_pixels")]
    pub max_pixels: u64,
}

fn thumbnail_max_pixels() -> u64 {
    64_000_000
}

impl ThumbnailOptions {
    pub fn new(max_edge: u32) -> Self {
        ThumbnailOptions { max_edge, min_embedded_edge: max_edge, max_pixels: thumbnail_max_pixels() }
    }
}

/// Fast thumbnail: an embedded JPEG preview (EXIF IFD1 thumbnail or MPF preview) at least `max_edge`
/// on its long side if one exists, else a scaled decode. The result fits within `max_edge × max_edge`.
pub fn decode_thumbnail(bytes: &[u8], max_edge: u32) -> Result<Thumbnail> {
    decode_thumbnail_with(bytes, &ThumbnailOptions::new(max_edge))
}

/// [`decode_thumbnail`] with options.
pub fn decode_thumbnail_with(bytes: &[u8], opts: &ThumbnailOptions) -> Result<Thumbnail> {
    let max_edge = opts.max_edge.max(1);
    let min_edge = opts.min_embedded_edge.clamp(1, max_edge);
    if sniff(bytes) == Some(Format::Jpeg)
        && let Ok(Some(t)) = std::panic::catch_unwind(|| jpeg::embedded_thumbnail(bytes, max_edge, min_edge))
    {
        return Ok(t);
    }
    let d = decode(bytes, DecodeOptions { max_size: Some((max_edge, max_edge)), max_pixels: opts.max_pixels })?;
    Ok(Thumbnail {
        image: d.to_srgb8(),
        orientation: d.orientation,
        source: ThumbnailSource::Scaled,
        source_width: d.source_width,
        source_height: d.source_height,
    })
}

/// Checked sample-buffer length `width × height × ch`, in u64: `None` on overflow or a zero
/// dimension. Image size is capped by `DecodeOptions::max_pixels` alone; once the buffer is known to
/// hold this many samples, every later `usize` product is bounded by an allocation that exists.
pub(crate) fn checked_sample_buf_len(width: usize, height: usize, ch: usize) -> Option<u64> {
    (width as u64).checked_mul(height as u64).and_then(|n| n.checked_mul(ch as u64)).filter(|&n| n > 0)
}

#[cfg(test)]
mod checked_arithmetic_tests {
    use super::*;

    #[test]
    fn checked_sample_buf_len_wrap_inputs_rejected() {
        assert_eq!(checked_sample_buf_len(usize::MAX, usize::MAX, 4), None);
        assert_eq!(checked_sample_buf_len(0, 1, 3), None);
    }

    #[test]
    fn checked_sample_buf_len_normal_accepted() {
        assert_eq!(checked_sample_buf_len(100, 1, 3), Some(300));
        assert_eq!(checked_sample_buf_len(1, 1, 1), Some(1));
        // 300 Mpx RGBA is within the default pixel limit, so it must not be refused by sample count.
        assert_eq!(checked_sample_buf_len(20_000, 15_000, 4), Some(1_200_000_000));
    }

    #[test]
    fn checked_sample_buf_len_does_not_wrap_like_32_bit_usize() {
        // 65535 × 21846 × 3 = 4_295_032_830, which a 32-bit `usize` product wraps to 65_534
        assert_eq!(checked_sample_buf_len(65_535, 21_846, 3), Some(4_295_032_830));
        assert!(checked_sample_buf_len(65_535, 21_846, 3).is_some_and(|n| n > 65_534));
    }

    fn image(width: usize, height: usize, len: usize) -> Rgb32f {
        Rgb32f { width, height, data: vec![[0.0; 3]; len] }
    }

    #[test]
    fn decoded_image_without_pixels_is_refused() {
        for (w, h, len) in [(0, 4, 0), (4, 0, 0), (usize::MAX, 2, 1), (4, 4, 15)] {
            let r = check_has_pixels(Format::Png, &image(w, h, len));
            assert!(matches!(r, Err(Error::Malformed(Format::Png, _))), "{w}x{h} with {len} pixels");
        }
    }

    #[test]
    fn decoded_image_with_all_pixels_is_accepted() {
        assert!(check_has_pixels(Format::Png, &image(4, 4, 16)).is_ok());
        assert!(check_has_pixels(Format::Png, &image(1, 1, 1)).is_ok());
    }
}
