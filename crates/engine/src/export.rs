//! Export: encode a rendered image to JPEG / PNG / TIFF / WebP / AVIF / JPEG XL (or copy the original / write a
//! DNG, each with the edits in XMP) in sRGB, Display P3, Adobe RGB
//! (1998) compatible, ProPhoto RGB or Rec. 2020 with an embedded ICC profile we generate from the
//! published primaries and curves, optional output sharpening and a JPEG file-size limit. Pure (bytes in, bytes out) so the desktop
//! app, CLI, MCP and the web build share it; writing the file is the caller's job.

use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, JxlColour, JxlOptions, NamedSpace, Samples, encode, icc};
pub use lightcraft_codecs::{JxlEffort, PngCompression, TiffCompression};
use lightcraft_meta::{DateTime, Gps, Metadata};
pub use lightcraft_pipeline::{DeepImage, DeepSamples, OutputDepth, OutputSpace};
use lightcraft_raster::{Plane, Rgba8};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::text::{TEXT_FONT as WATERMARK_FONT, cell_glyphs as watermark_cell_glyphs, faces as watermark_fonts};

mod batch;
mod encoding;
mod options;
mod params;
mod place;
mod prepare;
mod preview_only;
mod watermark;

#[cfg(test)]
use batch::run_batch_with;
pub use batch::{all_failed, export_parallelism, run_batch};
pub use encoding::{
    encode_deep, encode_gain_map_jpeg, encode_image, encode_rendered, encode_with_metadata, export_metadata, named_space, output_sharpen,
    output_sharpen_deep, removes_location, srgb8_in,
};
pub use options::{
    Conflict, DestinationMode, ExportFormat, ExportPreset, HdrCurve, MAX_ENLARGED_PIXELS, MetadataPolicy, Resize, ResizeMode, RightsOverride,
    SharpenAmount, SharpenFor, TIGHT_LIMIT_BITS_PER_PIXEL, builtin_presets, size_limit_is_tight,
};
pub use params::{
    ALLOW_PREVIEW_ONLY, OPTION_PARAMS, RIGHTS_PARAMS, TARGET_PARAMS, WATERMARK_IMAGE_WIDTH_RANGE, WATERMARK_INSET_RANGE, WATERMARK_PARAMS,
    WATERMARK_SIZE_RANGE, apple_photos_unsupported,
};
#[cfg(test)]
use place::Placer;
#[cfg(any(test, not(target_arch = "wasm32")))]
pub(crate) use place::fold_key;
pub use place::{Disk, PublishNew, clean_album_name, clean_subfolder, expand_subfolder, write_file, write_file_durable, write_file_new};
pub use prepare::{
    AfterExport, Destination, DngCompression, Exported, PreparedExport, SUBFOLDER_ALBUM_NAME_EMPTY_PART, SUBFOLDER_ALBUM_NAME_EMPTY_TO_FOLDER,
    SUBFOLDER_ALBUM_NAME_EMPTY_TO_ORIGINALS, SUBFOLDER_ALBUM_WARNINGS, SUBFOLDER_NO_ALBUM_PART, SUBFOLDER_NO_ALBUM_TO_FOLDER,
    SUBFOLDER_NO_ALBUM_TO_ORIGINALS, export_batch, export_photo, output_size, prepare_batch, prepare_export, refresh_guards, subfolder_album_warning,
    subfolder_album_warning_for,
};
#[cfg(test)]
use prepare::{can_carry_alpha, render_weight, too_big_for_memory};
#[cfg(test)]
pub(crate) use preview_only::BEFORE_HASH;
pub use preview_only::{PreviewOnlyPhotos, PreviewUse};
pub(crate) use watermark::watermark_logo;
pub use watermark::{Anchor, Watermark, draw_watermark, draw_watermark_deep, draw_watermark_in, draw_watermark_preview, read_graphic};
#[cfg(test)]
use watermark::{draw_watermark_deep_over, watermark_coverage};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// 1–100 (JPEG, AVIF, lossy JPEG XL).
    pub quality: u8,
    /// Output size (`None` = full size).
    pub resize: Option<Resize>,
    /// Print resolution written into the file (pixels per inch).
    pub ppi: u16,
    /// JPEG only: largest quality whose file fits in this many KB.
    pub limit_kb: Option<u32>,
    pub sharpen: SharpenFor,
    pub sharpen_amount: SharpenAmount,
    /// File name template with the batch-rename tokens ([`crate::rename::expand_tokens`]): `{name}`
    /// (original stem), `{seq}` (zero-padded to 3, counting from `start_number`; `{seq:N}` for N
    /// digits), `{date}` (capture date, YYYYMMDD; `{date:%Y-%m-%d}`…), `{num}`, `{folder}`,
    /// `{camera}`, `{lens}`, `{iso}`, `{rating}`, `{title}`, `{creator}`, `{ext}`; the output
    /// extension is appended.
    pub naming: String,
    /// First `{seq}` value.
    pub start_number: u32,
    /// A specific folder for the whole batch, or each photo's own folder.
    pub destination_mode: DestinationMode,
    /// Relative folder template, stored as typed in presets. Rename tokens expand for each photo.
    /// `{date:FORMAT}` uses its capture date (or import date). Bare `{date}` and `{hour}` use the
    /// batch's local export time (YYYYMMDD and HHMM). `{album}` is empty outside an album view.
    /// Empty levels are skipped and unknown tokens stay literal.
    pub subfolder: String,
    /// When a file of the same name exists in the destination folder.
    pub conflict: Conflict,
    /// TIFF compression.
    pub tiff_compression: TiffCompression,
    /// PNG compression (zlib effort).
    pub png_compression: PngCompression,
    /// DNG export: how the raw data is stored.
    pub dng_compression: DngCompression,
    pub metadata: MetadataPolicy,
    /// Strip GPS / location even when the policy would include it.
    pub remove_location: bool,
    /// Under the `All` policy and in a format that carries XMP (not AVIF), write the photo's film camera and film
    /// lens as the file's Exif `Model` and `LensModel` (`Make` and `LensMake` are left out), and keep the device they
    /// replace in `lc:scanCamera` and `lc:scanLens` (with `lc:scanMake` and `lc:scanLensMake`). Each half applies only
    /// when its film field is not blank. Off: Make, Model and LensModel name the device that made the file, as they do
    /// on import.
    pub film_camera_as_exif: bool,
    /// Rights metadata written into the exported files in place of the photo's own (issue #5067); the
    /// catalogue and the sidecar are not changed. The creator also feeds `{creator}` in file names, and
    /// the creator and copyright feed `{creator}` and `{copyright}` in a text watermark with photo tags,
    /// even on a rendered export with `metadata` none. `None` = the photo's values.
    pub rights: Option<Box<RightsOverride>>,
    /// Text watermark (optionally with photo tags) or graphic.
    pub watermark: Option<Watermark>,
    /// Output colour space (AVIF is always sRGB: its muxer cannot embed a profile; lossy JPEG XL
    /// writes Adobe RGB and ProPhoto as Rec. 2020, see [`ExportOptions::effective_space`]).
    pub color_space: OutputSpace,
    /// Bits per channel: 8, 16 (PNG, TIFF, JPEG XL), 32 (TIFF: float, linear) or 10 (AVIF); `None` = the
    /// format's default (TIFF 16, everything else 8). See [`ExportOptions::effective_depth`].
    pub bit_depth: Option<u8>,
    /// HDR output for photos edited in HDR: JPEG as an ISO 21496-1 gain map JPEG (the SDR
    /// rendition plus a gain map, so the file looks right everywhere; `limit_kb` includes both
    /// images and their metadata), AVIF as 10-bit Rec. 2020 PQ, PNG as 16-bit Rec. 2020 PQ (`cICP`; viewers
    /// without cICP support show it as sRGB, washed out), JPEG XL as 16-bit Rec. 2020 PQ, 32-bit float
    /// TIFF with the highlights above SDR white kept. Other formats, and photos without an HDR
    /// edit, are SDR.
    pub hdr: bool,
    /// JPEG XL: mathematically lossless instead of lossy (`quality` is then unused).
    pub jxl_lossless: bool,
    /// JPEG XL: encoder effort (time spent for a smaller file).
    pub jxl_effort: JxlEffort,
    /// JPEG XL: progressive file (a coarse image first, refined as it loads).
    pub jxl_progressive: bool,
    /// After the export, add the files written to Apple Photos (macOS only; see [`AfterExport`]).
    pub add_to_photos: bool,
    /// The Photos album they go into, made when missing (empty = none).
    pub photos_album: String,
    /// The curve of an HDR AVIF: PQ (default) or HLG.
    pub hdr_transfer: HdrCurve,
    /// Export raws that can't be decoded from the camera's embedded JPEG ([`PreviewOnlyPhotos`]); without it an export
    /// with such a photo is refused. Asked for each time ([`ALLOW_PREVIEW_ONLY`]): no preset, dialog or Export with
    /// Previous keeps it, so it is never written out with the other options.
    #[serde(skip)]
    pub allow_preview_only: bool,
    /// The photos `allow_preview_only` is for: another one of the same export that turns out to have only its embedded
    /// JPEG is refused. `None`: every photo of the export. As short-lived as `allow_preview_only`.
    #[serde(skip)]
    pub preview_only_photos: Option<Vec<lightcraft_catalog::PhotoId>>,
}

#[cfg(test)]
mod tests;
