//! RAW decoding for LightCraft.
//!
//! - [`probe`] recognises raw containers; [`decode`] turns a file into a [`RawImage`] (sensor data + everything
//!   needed to render it: CFA, black/white levels, active area, default crop, orientation, DNG colour tags,
//!   opcode lists, [`Metadata`]); [`embedded_preview`] returns the largest embedded JPEG (or DNG 1.7 JPEG XL) preview;
//!   [`semantic_masks`] reads a DNG's semantic masks (segmentation mattes, e.g. iPhone ProRAW's sky matte).
//! - [`RawImage::normalized`] subtracts black, scales white to 1.0 and crops to the active area (applying DNG
//!   `OpcodeList1`/`OpcodeList2`); [`demosaic`] turns CFA data into camera-RGB [`Rgb32f`];
//!   [`RawImage::develop`] does all of it plus `OpcodeList3` and the default crop; [`RawImage::develop_balanced`]
//!   and [`RawImage::develop_balanced_masked`] do the same after white-balancing the mosaic (the 1:1 view and unbinned
//!   engine loads, including ordinary exports; lossy DNG export and Photo Merge frames still use [`RawImage::develop`]);
//!   [`RawImage::develop_binned`] produces the development at 1/k of the size straight from the mosaic
//!   (previews, thumbnails; [`RawImage::develop_binned_masked`] with the mask of blocks holding clipped samples, for [`highlight`]).
//! - [`color`] implements the DNG colour model (dual-illuminant interpolation, forward matrices, white balance)
//!   and produces camera → linear Rec.2020 D65 matrices; [`profile`] reads and applies a DNG's own profile
//!   look tables and tone curve, and [`gaintable`] its gain table map (Apple ProRAW's local tone mapping).
//!
//! Formats: DNG (uncompressed, lossless JPEG, lossy JPEG (Smart Previews), Deflate incl. floating point, JPEG XL (DNG 1.7,
//! `jxl` feature, on by default), tiled/stripped, CFA and LinearRaw),
//! Canon CR2 / CR3 (lossless CRX Bayer and version 0x100/0x200 C-RAW) / CRW (the CIFF bodies of 2000–2004; clean-room-derived
//! compression, `vendor::crw`; the PowerShot G5's anomalous coding is refused), Nikon NEF/NRW (uncompressed, Huffman lossless / lossy compressed), Sony ARW (uncompressed, ARW2, lossless), Fujifilm RAF (uncompressed Bayer
//! and X-Trans, lossless and lossy compressed), Panasonic RW2 / Leica RWL / Panasonic RAW (every raw format: compressed 4 and 6, the prefix-coded strips of 8,
//! packed 2/5/7, the 16-bit words of the oldest bodies), Pentax PEF (uncompressed, Huffman), Olympus/OM System ORF (supported uncompressed and compressed sensor files through `craft-raw`).
//! [`embedded_preview`] covers these containers' JPEG previews. Variants we can't decode yet (CR3 unverified marker families / C-RAW configurations) return [`RawError::Unsupported`]; each vendor module documents its sources
//! (public specifications, tag-name documentation, black-box analysis of CC0 samples) and gaps. Non-DNG files carry no
//! colour matrix: [`spectral`] has matrices fitted to measured spectral sensitivities for 52 models, and
//! otherwise [`color`] falls back to a documented neutral model. The decoders never panic on malformed input.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod binned;
pub use binned::binned_area;
mod bridge;
pub mod color;
mod convert;
pub mod dcp;
pub mod demosaic;
pub mod dngwrite;
pub mod gaintable;
pub mod highlight;
mod hotpixel;
pub mod kelvin_builtin;
pub mod kelvin_presets;
pub use craft_raw::lens_metadata;
pub mod opcodes;
pub mod profile;
mod reads;
mod saturation;
pub mod semantic;
pub use craft_raw::sparse;
pub mod spectral;
mod wb_estimate;

pub use convert::{dng_lacks_analog_balance, is_supported_downsized_sony_arw};
pub use craft_raw::{
    BlackLevel, Cfa, MAX_SAMPLES, PREVIEW_PREFIX, PreviewColorSpace, PreviewRange, RawData, RawError, RawFormat, Rect, Result, SemanticMask,
    bounded_preview, embedded_preview, embedded_preview_color_space, embedded_preview_covering, embedded_preview_dynamic_range_optimized,
    embedded_preview_from_range, ljpeg, probe, semantic_masks, stretched_height,
};
pub use craft_tiff::TiffError;
pub use demosaic::{Method, demosaic};
pub use dngwrite::{DngCompression, DngWriteOptions, write_dng, write_dng_with_size, write_rendered_dng};
pub use hotpixel::HOT_PIXEL_MAX_SHARE;
pub use lens_metadata::LensMetadata;
pub use lightcraft_color::Mat3;
pub use lightcraft_geom::Orientation;
pub use lightcraft_meta::Metadata;
pub use lightcraft_raster::Rgb32f;
pub use opcodes::{Opcode, OpcodeLists};

/// Compatibility identity for ORF support checks and cached sensor pixels. Change this when
/// ORF support or its pixel interpretation changes, including within the same app version.
pub const ORF_DECODER_VERSION: &str = "orf-shared-sensor-v1";

use lightcraft_color::Xy;
use serde::{Deserialize, Serialize};

/// Whether a preview in a DNG names the application that made it (`PreviewApplicationName`, DNG 1.2). A raw
/// converter writes it beside the previews it renders; a camera's own JPEG comes without it. `false` for a file
/// that doesn't parse as TIFF.
pub fn dng_preview_names_application(bytes: &[u8]) -> bool {
    const PREVIEW_APPLICATION_NAME: u16 = 50966;
    craft_tiff::Tiff::parse(bytes).is_ok_and(|tiff| {
        tiff.all_ifds().into_iter().any(|ifd| ifd.get(PREVIEW_APPLICATION_NAME).and_then(|e| e.value.as_str()).is_some_and(|name| !name.is_empty()))
    })
}

/// Checked product of input-derived dimensions, in u64 so it cannot wrap
/// on either 32-bit (wasm32) or 64-bit targets. The arguments are u64 too, so callers can feed
/// unchecked products of header values (row bytes, sample counts) without truncating on 32-bit.
///
/// Returns `None` on overflow, zero, or when the product exceeds [`MAX_SAMPLES`].
pub(crate) fn checked_pixel_count(width: u64, height: u64) -> Option<u64> {
    width.checked_mul(height).filter(|&n| n > 0 && n <= MAX_SAMPLES as u64)
}

/// Whether [`decode`] reads this container (possibly not every compression inside it): `craft-raw`'s makers and
/// the ones still decoded here (Canon CR3, Sony ARW, Fujifilm RAF, Panasonic RW2).
pub fn is_supported(format: RawFormat) -> bool {
    format.is_supported()
}

#[cfg(test)]
pub(crate) fn bayer(s: &'static str) -> Cfa {
    Cfa::bayer(s).unwrap_or(Cfa { width: 2, height: 2, origin_x: 0, origin_y: 0, pattern: vec![0, 1, 1, 2] })
}

/// A CFA pattern this crate can address: 1 to 16 sites a side, one colour index per site.
pub(crate) fn cfa_valid(c: &Cfa) -> bool {
    c.width > 0 && c.height > 0 && c.width <= 16 && c.height <= 16 && c.pattern.len() == c.width * c.height
}

/// Decode a raw file.
pub fn decode(bytes: &[u8]) -> Result<RawImage> {
    decode_with(bytes, Mode::Full)
}

/// How many times `craft-raw` read a raw file's image for this crate on this thread (every read: its header, and
/// for some formats and modes its samples too; [`decode_reduced`] counts its lookup of a smaller copy and its read
/// of the whole picture's header): for tests that check a file's samples are unpacked once.
#[doc(hidden)]
pub fn raw_reads_on_this_thread() -> u64 {
    reads::count()
}

/// [`decode`] refusing a file whose header declares more than `max_samples` samples before it unpacks any: each
/// format's decoder counts what its header declares (`width × height`, with the samples per pixel where it knows them)
/// against it (most allocate the samples only after it; a few of their layouts are held only to the decoder's own
/// limit). No header is read before the decode. A refusal by that cap is [`WithinError::OverCap`]; every other error,
/// a limit of another kind included, is [`decode`]'s own ([`WithinError::Raw`]). One case can't be told apart: a
/// damaged file whose header probe reads samples (a NEF, a PEF, …) and fails a limit on its structure is reported as
/// over a cap below [`MAX_SAMPLES`] even when its samples fit it.
pub fn decode_within(bytes: &[u8], max_samples: usize) -> std::result::Result<RawImage, WithinError> {
    if probe(bytes).is_none() {
        return Err(WithinError::Raw(RawError::NotRaw));
    }
    convert::decode_capped(bytes, Mode::Full, max_samples).map_err(|e| within_error(bytes, max_samples, e, false))
}

/// [`probe_info`] holding the samples its header probe reads (an ERF's, an MEF's, a PEF's without crop tags, …) to
/// `max_samples`. A file whose header probe reads none is probed as [`probe_info`] does, whatever its size: holding
/// nothing, it is never refused. Errors as [`decode_within`]'s.
pub fn probe_info_within(bytes: &[u8], max_samples: usize) -> std::result::Result<RawInfo, WithinError> {
    if probe(bytes).is_none() {
        return Err(WithinError::Raw(RawError::NotRaw));
    }
    if !header_reads_samples(bytes) {
        return probe_info(bytes).map_err(WithinError::Raw);
    }
    convert::decode_capped(bytes, Mode::Header, max_samples).map(RawImage::into_info).map_err(|e| within_error(bytes, max_samples, e, true))
}

/// Why [`decode_within`] or [`probe_info_within`] gave no result.
#[derive(Debug)]
pub enum WithinError {
    /// The file declares more samples than the caller's cap: it was refused before any were unpacked, and only
    /// that cap refused it (it is within the decoder's own limit, [`MAX_SAMPLES`]). [`decode_within`] names the one
    /// case where this is assumed.
    OverCap,
    /// What [`decode`] (or [`probe_info`]) reports for it: a limit of another kind included.
    Raw(RawError),
}

/// Whether the cap `max_samples` is what refused the file `bytes` with `error`: whether its header declares more
/// samples than the cap. The decoder reports every limit as one [`RawError::Limit`], the caller's sample cap and the
/// limits on a file's structure alike, so the header is asked again: within the cap, a limit the decode alone checks
/// failed (on its structure, or a tile or strip larger than the cap in an image within it). Over it, the header of a
/// file whose header probe reads no samples is asked once more without the cap (free: it unpacks nothing), and one
/// that fails there too hit a limit of another kind. A file whose header probe reads samples isn't asked without the
/// cap (that would unpack what the cap refused): its header refused at the cap is taken as over it, also when a limit
/// on its structure refused it. `header`: `error` is the header probe's, at the cap.
fn within_error(bytes: &[u8], max_samples: usize, error: RawError, header: bool) -> WithinError {
    let at = |cap| convert::decode_capped(bytes, Mode::Header, cap);
    let over = matches!(error, RawError::Limit(_))
        && max_samples < MAX_SAMPLES
        && (header || matches!(at(max_samples), Err(RawError::Limit(_))))
        && (header_reads_samples(bytes) || at(MAX_SAMPLES).is_ok());
    if over { WithinError::OverCap } else { WithinError::Raw(error) }
}

/// Whether [`probe_info`] of `bytes` unpacks samples, as `craft-raw`'s planner of header reads says (it plans which
/// ranges of a file a header probe reads, and calls these files ones to read whole: NEF, ORF, PEF, ERF and MEF,
/// a tiled ARW, and any it can't plan).
fn header_reads_samples(bytes: &[u8]) -> bool {
    let mut whole = sparse::Ranges::new();
    whole.insert(0, bytes.len() as u64);
    !matches!(sparse::header_plan(bytes, &whole), sparse::HeaderPlan::Ready)
}

/// [`decode`] at a smaller size, for a picture whose default crop needs a long edge of only `min_long` px: a DNG
/// that keeps reduced-resolution copies of its LinearRaw image (Lightroom's HDR and panorama merges keep 256 to 2048
/// px ones) decodes the smallest that covers it. The image has the full one's levels, colour and metadata; its
/// active area and crop are scaled to its size. `Ok(None)` when the file keeps no such copy: decode it whole.
pub fn decode_reduced(bytes: &[u8], min_long: usize) -> Result<Option<RawImage>> {
    decode_reduced_within(bytes, min_long, usize::MAX)
}

/// [`decode_reduced`] refusing, before its samples are read, a copy that holds more than `max_samples` samples
/// (`width × height × samples per pixel`): an error, as for a file over the decoder's own limit.
pub fn decode_reduced_within(bytes: &[u8], min_long: usize, max_samples: usize) -> Result<Option<RawImage>> {
    convert::decode_reduced(bytes, min_long, max_samples)
}

/// Everything [`decode`] learns about a raw file except its samples: geometry, orientation, CFA,
/// colour data, as-shot white balance, opcode lists (embedded lens corrections), metadata — read
/// from the headers without decompressing the pixel data, for imports. Equal to
/// [`RawImage::info`] of the decoded image. Black and white levels are not included (some formats
/// measure them from the samples).
///
/// A few formats derive part of this from the samples themselves (Nikon NEF: optically masked trailing columns;
/// Olympus ORF: the bit depth of 16-bit files, and the CFA phase of files without an Exif `CFAPattern`; Pentax PEF
/// without crop tags: dark borders; Epson ERF and Mamiya MEF: the white balance, estimated from the samples).
/// Those read the samples they need and drop them; a compressed NEF reads only the rows its masked columns are
/// judged from (issue #708). [`probe_geometry`] skips the ERF and MEF white balance.
pub fn probe_info(bytes: &[u8]) -> Result<RawInfo> {
    decode_with(bytes, Mode::Header).map(RawImage::into_info)
}

/// [`probe_info`] for the picture's size alone (geometry, CFA, opcode lists), when even the samples a few formats
/// read for the rest would cost too much: before a merge is planned. Epson ERF and Mamiya MEF
/// are not decoded in full for a white balance here (`wb_multipliers` is `None` unless the file records one);
/// their samples are still unpacked once to measure the white level.
pub fn probe_geometry(bytes: &[u8]) -> Result<RawInfo> {
    decode_with(bytes, Mode::Geometry).map(RawImage::into_info)
}

/// How much of a file a decoder reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Headers and samples.
    Full,
    /// Headers only: the returned image has no samples, and black/white levels measured from
    /// the samples are placeholders. Only [`RawImage::into_info`] may look at it.
    Header,
    /// [`Mode::Header`] without the white balance ERF and MEF measure from their samples ([`probe_geometry`]).
    Geometry,
}

fn decode_with(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    if probe(bytes).is_none() {
        return Err(RawError::NotRaw);
    }
    convert::decode(bytes, mode)
}

/// A raw file's description without its samples (see [`probe_info`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawInfo {
    pub format: RawFormat,
    /// Full sensor data dimensions (including masked borders).
    pub width: usize,
    pub height: usize,
    pub cpp: usize,
    pub cfa: Option<Cfa>,
    pub bits: u32,
    pub active_area: Rect,
    /// Default crop relative to the active area.
    pub crop: Rect,
    pub orientation: Orientation,
    pub color: ColorData,
    pub wb_multipliers: Option<[f32; 3]>,
    pub opcodes: OpcodeLists,
    pub metadata: Metadata,
    /// Lens-correction tables the file records, decoded but not necessarily applied (see [`crate::lens_metadata`]).
    #[serde(default)]
    pub lens_metadata: LensMetadata,
    /// See [`RawImage::pixel_aspect`].
    #[serde(default = "square_pixels")]
    pub pixel_aspect: f32,
}

fn square_pixels() -> f32 {
    1.0
}

impl RawInfo {
    /// Size of the developed image before orientation: the default crop, else the active area, with the rows
    /// stretched for non-square pixels.
    pub fn developed_size(&self) -> (usize, usize) {
        let c = self.crop.clipped(self.active_area.width, self.active_area.height);
        let (w, h) = if c.width > 1 && c.height > 1 { (c.width, c.height) } else { (self.active_area.width, self.active_area.height) };
        (w, stretched_height(h, self.pixel_aspect))
    }

    /// [`RawImage::can_bin`] of the decoded image, from its header.
    pub fn can_bin(&self, k: usize) -> bool {
        binned::can_bin(self.cfa.as_ref(), self.cpp, self.pixel_aspect, k)
    }
}

/// DNG colour tags (DNG 1.7 chapter 6). Matrices are 3×3 (three-colour cameras).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColorData {
    /// `CalibrationIlluminant1/2` (Exif LightSource codes; 0 = unknown).
    pub illuminant: [u16; 2],
    /// `ColorMatrix1/2`: XYZ → reference camera.
    pub color_matrix: [Option<Mat3>; 2],
    /// `ForwardMatrix1/2`: white-balanced camera → XYZ D50.
    pub forward_matrix: [Option<Mat3>; 2],
    /// `CameraCalibration1/2`.
    pub camera_calibration: [Option<Mat3>; 2],
    /// `AnalogBalance`: gains already applied to the samples, including the baked-in, green-normalised white balance
    /// of downsized lossless Sony ILCE-7M4, ILCE-7RM5 and ILCE-7CM2 ARWs. Those files have unit `wb_multipliers`.
    pub analog_balance: Option<[f64; 3]>,
    pub as_shot_neutral: Option<[f64; 3]>,
    pub as_shot_white_xy: Option<Xy>,
    /// EV to add for a "normal" rendering (`BaselineExposure` + `BaselineExposureOffset`).
    /// A full CR3 decode also includes compensation for sample-derived white headroom;
    /// a header-only probe cannot determine that adjustment.
    pub baseline_exposure: f64,
    /// `BaselineSharpness`: sharpening relative to a reference camera (`None`: the DNG default,
    /// 1). Read and written back by DNG export; rendering doesn't use it yet.
    #[serde(default)]
    pub baseline_sharpness: Option<f64>,
    /// The file's own camera-profile look (`ProfileHueSatMap*`, `ProfileLookTable*`,
    /// `ProfileToneCurve`), applied by [`color`]'s users at render time, and its
    /// `ProfileGainTableMap*`, kept (a DNG export writes it back) and rendered only when a photo's
    /// "Camera local tone mapping" option asks for it (`lightcraft_pipeline::local_tone`).
    #[serde(default)]
    pub profile: profile::ProfileLook,
    /// The camera's white-balance presets at stated temperatures (Sony ARW, Canon CR2), which give a raw without colour
    /// matrices a Kelvin scale ([`kelvin_presets`]). Not a DNG tag: nothing else reads it.
    #[serde(default)]
    pub kelvin_presets: Option<kelvin_presets::KelvinPresets>,
    /// Optional recorded as-shot multipliers for already balanced samples in the application data model. The RAW
    /// converter represents supported Sony downsized lossless ARWs using [`Self::analog_balance`].
    /// For the RX1RM3, only the gains already applied to the samples belong there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balanced_with: Option<[f32; 3]>,
}

/// A decoded raw image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawImage {
    pub format: RawFormat,
    /// Full sensor data dimensions (including masked borders).
    pub width: usize,
    pub height: usize,
    /// Samples per pixel: 1 = CFA or monochrome, 3 = linear RGB (LinearRaw / demosaiced DNG).
    pub cpp: usize,
    pub data: RawData,
    /// CFA pattern anchored at pixel (0, 0) of the full data; `None` for linear / monochrome data.
    pub cfa: Option<Cfa>,
    /// Significant bits of the stored samples (informational).
    pub bits: u32,
    pub black: BlackLevel,
    /// White (clip) level per sample (after linearization).
    pub white: Vec<f32>,
    /// Area of valid image data within the full data.
    pub active_area: Rect,
    /// Default crop relative to the active area.
    pub crop: Rect,
    pub orientation: Orientation,
    pub color: ColorData,
    /// As-shot white-balance multipliers from vendor maker notes (green = 1), when known (non-DNG).
    pub wb_multipliers: Option<[f32; 3]>,
    /// Whether a `LinearizationTable` was applied to `data`.
    pub linearized: bool,
    /// Height of a sensor pixel over its width (1.0 for square pixels). The D1X and D1H write 2.0: their frame is
    /// 4028 x 1324 and the picture is 3:2 only once the rows are doubled. [`Self::develop`] stretches the rows by
    /// this factor.
    pub pixel_aspect: f32,
    pub opcodes: OpcodeLists,
    pub metadata: Metadata,
    /// Lens-correction tables the file records, decoded but not necessarily applied (see [`crate::lens_metadata`]); only
    /// validated components are in `opcodes`.
    #[serde(default)]
    pub lens_metadata: LensMetadata,
}

pub use craft_develop::sensor::Normalized;

impl RawImage {
    /// The description without the samples (what [`probe_info`] returns for the same file).
    pub fn info(&self) -> RawInfo {
        RawInfo {
            format: self.format,
            width: self.width,
            height: self.height,
            cpp: self.cpp,
            cfa: self.cfa.clone(),
            bits: self.bits,
            active_area: self.active_area,
            crop: self.crop,
            orientation: self.orientation,
            color: self.color.clone(),
            wb_multipliers: self.wb_multipliers,
            opcodes: self.opcodes.clone(),
            metadata: self.metadata.clone(),
            lens_metadata: self.lens_metadata.clone(),
            pixel_aspect: self.pixel_aspect,
        }
    }

    /// [`Self::info`], dropping the samples.
    pub fn into_info(self) -> RawInfo {
        RawInfo {
            format: self.format,
            width: self.width,
            height: self.height,
            cpp: self.cpp,
            cfa: self.cfa,
            bits: self.bits,
            active_area: self.active_area,
            crop: self.crop,
            orientation: self.orientation,
            color: self.color,
            wb_multipliers: self.wb_multipliers,
            opcodes: self.opcodes,
            metadata: self.metadata,
            lens_metadata: self.lens_metadata,
            pixel_aspect: self.pixel_aspect,
        }
    }

    /// Validate internal consistency (dimensions vs data length, CFA shape, rectangles).
    pub fn validate(&self) -> Result<()> {
        self.check(true)
    }

    fn check(&self, samples: bool) -> Result<()> {
        if self.width == 0 || self.height == 0 || !(1..=4).contains(&self.cpp) {
            return Err(RawError::Corrupt("bad dimensions".into()));
        }
        // two samples a pixel are neither one colour nor RGB: nothing downstream can develop them (issue #1511)
        if self.cpp == 2 {
            return Err(RawError::Unsupported("2 samples per pixel".into()));
        }
        if samples {
            let expected = crate::checked_pixel_count(self.width as u64, self.height as u64)
                .and_then(|n| n.checked_mul(self.cpp as u64))
                .ok_or_else(|| RawError::Corrupt("data length mismatch".into()))?;
            let actual = u64::try_from(self.data.len()).map_err(|_| RawError::Corrupt("data length mismatch".into()))?;
            if actual != expected {
                return Err(RawError::Corrupt("data length mismatch".into()));
            }
        }
        if let Some(c) = &self.cfa
            && (!cfa_valid(c) || c.pattern.iter().any(|&p| p > 2))
        {
            return Err(RawError::Unsupported(format!("CFA pattern {}", c.name())));
        }
        let a = self.active_area;
        // checked: a crop origin from a maker note can be `u64::MAX`, and `x + width` would wrap
        // back inside the image here and again in `normalized`'s index arithmetic.
        let fits = |x: usize, len: usize, limit: usize| x.checked_add(len).is_some_and(|end| end <= limit);
        if a.width == 0 || a.height == 0 || !fits(a.x, a.width, self.width) || !fits(a.y, a.height, self.height) {
            return Err(RawError::Corrupt("active area outside image".into()));
        }
        Ok(())
    }

    /// White level for sample `s`.
    pub fn white_at(&self, s: usize) -> f32 {
        self.white.get(s).or_else(|| self.white.first()).copied().unwrap_or(65535.0)
    }

    /// Black-subtract, white-scale and crop to the active area, applying `OpcodeList1` (on raw values) first and
    /// `OpcodeList2` (on normalised values) after. 1.0 = white level.
    pub fn normalized(&self) -> Result<Normalized> {
        self.validate()?;
        let (w, cpp) = (self.width, self.cpp);
        let a = self.active_area;
        // stage 1 (full image) opcodes need a mutable float copy only when present
        let stage1: Option<Vec<f32>> = if self.opcodes.list1.is_empty() {
            None
        } else {
            let mut v: Vec<f32> = (0..self.data.len()).map(|i| self.data.get(i)).collect();
            opcodes::apply_list(&self.opcodes.list1, &mut v, self.width, self.height, cpp, self.cfa.as_ref(), 65535.0);
            Some(v)
        };
        let src = |i: usize| match &stage1 {
            Some(v) => v[i],
            None => self.data.get(i),
        };
        let scale: Vec<f32> = (0..cpp)
            .map(|s| {
                let range = self.white_at(s) - self.black.mean();
                if range > 0.0 { 1.0 / range } else { 1.0 }
            })
            .collect();
        let mut out = vec![0f32; a.width * a.height * cpp];
        let row_len = a.width * cpp;
        use rayon::prelude::*;
        out.par_chunks_mut(row_len).enumerate().for_each(|(y, row)| {
            let base = ((a.y + y) * w + a.x) * cpp;
            for x in 0..a.width {
                for s in 0..cpp {
                    let v = src(base + x * cpp + s);
                    let b = self.black.at(x, y, s, cpp);
                    // a NaN or infinite sample (a float DNG's, or a black level a file got wrong)
                    // reads as black, so the demosaic and every stage after it see numbers
                    let n = (v - b) * scale[s];
                    row[x * cpp + s] = if n.is_finite() { n } else { 0.0 };
                }
            }
        });
        let cfa = self.cfa.as_ref().map(|c| c.shifted(a.x, a.y));
        opcodes::apply_list(&self.opcodes.list2, &mut out, a.width, a.height, cpp, cfa.as_ref(), 1.0);
        Ok(Normalized { width: a.width, height: a.height, cpp, data: out, cfa })
    }

    /// Full "raw → camera RGB" path: normalise, demosaic with `method`, apply `OpcodeList3`, then the default crop.
    /// The result is camera RGB (not white balanced), white level = 1.0, not oriented.
    pub fn develop(&self, method: Method) -> Result<Rgb32f> {
        let n = self.normalized()?;
        let rgb = demosaic(&n, method);
        drop(n);
        Ok(self.finish_demosaiced(rgb))
    }

    /// [`Self::develop`] with white balance `wb` applied to the mosaic before directional demosaicing,
    /// then divided back to camera RGB.
    pub fn develop_balanced(&self, method: Method, wb: [f32; 3]) -> Result<Rgb32f> {
        let mut craft = bridge::to_craft_raw_header(self);
        craft.data = self.data.clone();
        craft_develop::sensor::RawDevelopExt::develop_balanced(&craft, method, wb).map(bridge::from_craft_rgb32f)
    }

    /// [`Self::develop_balanced`] with a per-pixel sensor clip mask for [`highlight::reconstruct_masked`].
    pub fn develop_balanced_masked(&self, method: Method, wb: [f32; 3], clip: f32) -> Result<(Rgb32f, Option<Vec<u8>>)> {
        let mut craft = bridge::to_craft_raw_header(self);
        craft.data = self.data.clone();
        let (rgb, mask) = craft_develop::sensor::RawDevelopExt::develop_balanced_masked(&craft, method, wb, clip)?;
        Ok((bridge::from_craft_rgb32f(rgb), mask))
    }

    /// Like [`Self::develop_balanced_masked`], moving `self.data` temporarily to avoid cloning raw samples.
    pub fn take_develop_balanced_masked(&mut self, method: Method, wb: [f32; 3], clip: f32) -> Result<(Rgb32f, Option<Vec<u8>>)> {
        let mut craft = bridge::to_craft_raw_header(self);
        craft.data = std::mem::replace(&mut self.data, RawData::U16(Vec::new()));
        let res = craft_develop::sensor::RawDevelopExt::develop_balanced_masked(&craft, method, wb, clip);
        self.data = craft.data;
        let (rgb, mask) = res?;
        Ok((bridge::from_craft_rgb32f(rgb), mask))
    }

    /// The last steps of [`Self::develop`] for camera RGB made some other way (a denoiser that demosaics too) from
    /// [`Self::normalized`]'s mosaic: apply `OpcodeList3`, then the default crop.
    pub fn finish_demosaiced(&self, mut rgb: Rgb32f) -> Rgb32f {
        opcodes::apply_list3(&self.opcodes.list3, &mut rgb);
        let c = self.develop_crop(rgb.width, rgb.height);
        let rgb =
            if c.x == 0 && c.y == 0 && c.width == rgb.width && c.height == rgb.height { rgb } else { rgb.into_crop(c.x, c.y, c.width, c.height) };
        self.stretched(rgb)
    }

    /// The cropped camera RGB with its rows stretched for non-square pixels.
    fn stretched(&self, rgb: Rgb32f) -> Rgb32f {
        let h = stretched_height(rgb.height, self.pixel_aspect);
        if h == rgb.height {
            return rgb;
        }
        lightcraft_raster::resample::resize(&rgb, rgb.width, h, lightcraft_raster::resample::Filter::Mitchell)
    }

    /// The part of a `width × height` demosaiced picture (the active area) that [`Self::develop`] keeps: the default
    /// crop, or all of it when there is none.
    pub fn develop_crop(&self, width: usize, height: usize) -> Rect {
        let c = self.crop.clipped(width, height);
        if c.width == 0 || c.height == 0 { Rect::new(0, 0, width, height) } else { c }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod checked_arithmetic_tests {
    use super::*;

    #[test]
    fn checked_pixel_count_wrap_inputs_rejected() {
        // 65536 × 65536 = 2^32 wraps to 0 on wasm32 usize; u64 math keeps it exact.
        assert_eq!(checked_pixel_count(65536, 65536), None);
        assert_eq!(checked_pixel_count(65536, 65537), None);
        // u32::MAX × 2 wraps on 32-bit usize.
        assert_eq!(checked_pixel_count(u64::from(u32::MAX), 2), None);
        // inputs wider than a 32-bit usize reach the gate untruncated (2^40 × 2^40 overflows u64).
        assert_eq!(checked_pixel_count(1 << 40, 1 << 40), None);
    }

    #[test]
    fn checked_pixel_count_over_cap_rejected() {
        // MAX_SAMPLES = 2^30; one over is rejected.
        assert_eq!(checked_pixel_count((1 << 30) + 1, 1), None);
        assert_eq!(checked_pixel_count(1, (1 << 30) + 1), None);
    }

    #[test]
    fn checked_pixel_count_at_cap_accepted() {
        assert_eq!(checked_pixel_count(1 << 30, 1), Some(1 << 30));
        assert_eq!(checked_pixel_count(1 << 15, 1 << 15), Some(1 << 30));
    }

    #[test]
    fn checked_pixel_count_small_accepted() {
        assert_eq!(checked_pixel_count(100, 100), Some(10_000));
        assert_eq!(checked_pixel_count(1, 1), Some(1));
        assert_eq!(checked_pixel_count(0, 100), None);
        assert_eq!(checked_pixel_count(100, 0), None);
    }
}
