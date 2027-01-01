//! Export policy for byte-for-byte Original copies with Remove Location enabled.
//!
//! Container inventory and completeness live in `craft-metadata` (and the shared PSD/HEIF
//! readers). This module defines the validated-format boundary and checks every returned XMP and
//! Exif block, so an Original export either proves the file carries no location metadata or is
//! refused.

use lightcraft_codecs::{Format, sniff};

/// Check whether a complete metadata inventory of `bytes` contains location metadata.
///
/// Only formats with a complete, validated inventory are accepted: JPEG, PNG, WebP, TIFF-based
/// files (including TIFF raws/DNG), Fujifilm RAF, Canon CR3, JPEG XL containers, PSD/PSB and
/// HEIF/AVIF. Everything else is refused rather than copied after a best-effort lookup failed.
///
/// `Err` means the metadata could not be verified (unsupported format, malformed or incomplete
/// container/metadata); callers must refuse the copy then too. `Ok(true)` means location was found
/// or, for HEIF/AVIF, an incomplete/unreadable item catalog could still hide one.
pub(super) fn original_has_location(bytes: &[u8]) -> Result<bool, String> {
    let format = sniff(bytes).ok_or_else(|| "unsupported or unrecognized file format for complete location metadata verification".to_string())?;
    match format {
        Format::Jpeg | Format::Png | Format::WebP | Format::Tiff | Format::RawTiffLike | Format::Psd | Format::Jxl | Format::Heif | Format::Avif => {}
        Format::RawOther if is_supported_raw_other(bytes) => {}
        Format::RawOther => return Err("unsupported camera raw container for complete location metadata verification".into()),
        // (a clip's own check is `verify_video_location_absent`: this is a photo's record with a video's bytes)
        Format::Gif | Format::Bmp | Format::Mp4 | Format::Mov => {
            return Err(format!("unsupported file format ({}) for complete location metadata verification", format.extension()));
        }
    }
    let inventory = match lightcraft_meta::complete_inventory(bytes) {
        Ok(inventory) => inventory,
        // Existing HEIF policy counts uncertainty (unresolved items, incomplete/unknown catalogs)
        // as a possible location, so the refusal explains that the location could not be removed.
        Err(_) if matches!(format, Format::Heif | Format::Avif) => return Ok(true),
        Err(error) => return Err(error.reason().to_string()),
    };
    lightcraft_meta::inventory_has_location(&inventory)
}

fn is_supported_raw_other(bytes: &[u8]) -> bool {
    bytes.starts_with(b"FUJIFILMCCD-RAW") || bytes.get(4..12) == Some(b"ftypcrx ".as_slice())
}
