//! Header-level checks for whether the full decoder accepts a raw's coding without decoding its
//! samples.
//!
//! [`probe_info`](crate::probe_info) reads headers only, and a few formats defer coding checks to
//! the full decoder. This module mirrors those places where `decode` can still return
//! `RawError::Unsupported` after the header probe succeeds: TIFF compression, predictor and sample
//! format, the header of every lossless JPEG or JPEG XL chunk, DNG 1.7 interleave factors, Sony
//! ARW6 LL3 quantiser indices, and Nikon's lossy-after-split strip-end rule. It reports only a
//! known unsupported coding as `false`; corruption and size limits found after the header probe
//! are left to the full decode.

use craft_tiff::image::{ImageInfo, Layout, chunk_bytes};
use craft_tiff::tags::{self as t, compression as comp, photometric};
use craft_tiff::{Ifd, Tiff, makernote};
use jxl_oxide::color::{ColourEncoding, ColourSpace, Primaries, TransferFunction, WhitePoint};
use jxl_oxide::frame::Encoding;
use jxl_oxide::image::BitDepth;
use jxl_oxide::{AllocTracker, JxlImage, JxlThreadPool};

use crate::{RawError, RawFormat, RawInfo, ljpeg};

/// Sony's ARW2 tone-curve tag, which also identifies its raw IFD.
const SONY_TONE_CURVE: u16 = 0x7010;
/// Nikon maker-note tags: compression mode, lossy-compression record, and linearization table.
const NEF_COMPRESSION: u16 = 0x0093;
const NEF_COMPRESSION_RECORD: u16 = 0x0051;
const NEF_LINEARIZATION_TABLE: u16 = 0x0096;

/// Whether the format's decoder accepts this file's coding after [`RawInfo`] was probed from it.
/// A file the header parser cannot re-read counts as supported so the real decode reports the error.
pub(crate) fn supported(bytes: &[u8], info: &RawInfo) -> bool {
    match info.format {
        RawFormat::Dng | RawFormat::CfaTiff => dng_supported(bytes),
        RawFormat::Arw => arw_supported(bytes),
        RawFormat::Nef | RawFormat::Nrw => nef_supported(bytes),
        _ => true,
    }
}

/// The raw IFD `craft_raw`'s DNG reader selects: the full-resolution CFA or LinearRaw image with
/// the most pixels.
fn dng_raw_ifd(tiff: &Tiff) -> Option<&Ifd> {
    tiff.all_ifds()
        .into_iter()
        .filter(|ifd| ifd.u32(t::NEW_SUBFILE_TYPE).unwrap_or(0) == 0)
        .filter(|ifd| matches!(ifd.u16(t::PHOTOMETRIC), Some(photometric::CFA) | Some(photometric::LINEAR_RAW)))
        .max_by_key(|ifd| ifd.u64(t::IMAGE_WIDTH).unwrap_or(0).saturating_mul(ifd.u64(t::IMAGE_LENGTH).unwrap_or(0)))
}

/// Whether DNG 1.7 interleave factors are within the full decoder's range (it refuses factors above
/// 16 only on the full path).
fn dng_interleave_supported(ifd: &Ifd) -> bool {
    let factor = |tag: u16| ifd.u16(tag).map(usize::from).unwrap_or(1);
    let rows = factor(t::ROW_INTERLEAVE_FACTOR);
    let columns = factor(t::COLUMN_INTERLEAVE_FACTOR);
    (rows <= 1 && columns <= 1) || ((1..=16).contains(&rows) && (1..=16).contains(&columns))
}

/// Whether `image`'s Deflate predictor is one the TIFF chunk decoder supports for its sample type.
fn predictor_supported(image: &ImageInfo) -> bool {
    let float = image.sample_format == 3;
    match image.predictor {
        1 => true,
        // Integer differencing predictors reject floating-point samples, and the floating-point
        // predictors reject integer samples.
        2 | 34892 | 34893 => !float,
        3 | 34894 | 34895 => float,
        _ => false,
    }
}

/// The samples per chunk the TIFF JPEG XL reader decodes: planar multi-sample images are read one
/// plane per chunk.
fn jxl_chunk_planes(image: &ImageInfo) -> usize {
    if image.planar == 2 && image.samples_per_pixel > 1 { 1 } else { image.samples_per_pixel as usize }
}

/// Whether the JPEG XL IFD sample count and bit depth constraints checked before opening any tile
/// accept this image.
fn jxl_header_supported(image: &ImageInfo) -> bool {
    let bits = u32::from(image.bits());
    let float = image.sample_format == 3;
    let planes = jxl_chunk_planes(image);
    matches!(planes, 1 | 3) && if float { bits == 16 } else { (8..=16).contains(&bits) }
}

/// Whether every chunk of a lossless-JPEG TIFF image has a header the lossless decoder accepts.
/// The header probe checks only the first chunk; the full decode checks every one in order. A
/// corrupt chunk header stops the scan as supported because the full decode would report that
/// corruption before any later chunk.
fn every_jpeg_chunk_supported(bytes: &[u8], chunks: &[craft_tiff::image::Chunk]) -> bool {
    for chunk in chunks {
        let Some(source) = chunk_bytes(bytes, chunk) else {
            return true;
        };
        match ljpeg::frame_info(source) {
            Ok(_) => {}
            Err(RawError::Unsupported(_)) => return false,
            Err(_) => return true,
        }
    }
    true
}

/// Whether every chunk of a Sony linear YCbCr image has a subsampled lossless-JPEG header the full
/// decoder accepts. The header probe checks only the first tile.
fn every_ycbcr_chunk_supported(bytes: &[u8], chunks: &[craft_tiff::image::Chunk]) -> bool {
    for chunk in chunks {
        let Some(source) = chunk_bytes(bytes, chunk) else {
            return true;
        };
        match ljpeg::frame_info_subsampled(source) {
            Ok(_) => {}
            Err(RawError::Unsupported(_)) => return false,
            Err(_) => return true,
        }
    }
    true
}

/// How checking one JPEG XL tile ended: a coding the reader accepts, one it rejects as unsupported,
/// or a corruption/limit error that the full decode reports before the scan should decide.
enum JxlTileCoding {
    Supported,
    Unsupported,
    Other,
}

/// Linear RGB → XYZ for primaries `p` (xy) and the D65 white point.
fn rgb_to_xyz(p: [[f64; 2]; 3]) -> [[f64; 3]; 3] {
    let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let cols = [xyz(p[0]), xyz(p[1]), xyz(p[2])];
    let prim = [[cols[0][0], cols[1][0], cols[2][0]], [1.0, 1.0, 1.0], [cols[0][2], cols[1][2], cols[2][2]]];
    let w = xyz([0.3127, 0.3290]);
    let c = |i: usize, j: usize| {
        prim[(i + 1) % 3][(j + 1) % 3] * prim[(i + 2) % 3][(j + 2) % 3] - prim[(i + 1) % 3][(j + 2) % 3] * prim[(i + 2) % 3][(j + 1) % 3]
    };
    let det = prim[0][0] * c(0, 0) + prim[0][1] * c(0, 1) + prim[0][2] * c(0, 2);
    let inv = std::array::from_fn::<[f64; 3], 3, _>(|i| std::array::from_fn::<f64, 3, _>(|j| c(j, i) / det));
    let s: [f64; 3] = std::array::from_fn(|i| (0..3).map(|k| inv[i][k] * w[k]).sum());
    std::array::from_fn(|i| std::array::from_fn(|j| prim[i][j] * s[j]))
}

/// Whether the colour-encoding constraints `craft_raw`'s XYB JPEG XL path rejects are satisfied.
fn jxl_xyb_encoding_supported(encoding: &ColourEncoding, intensity_target: f32, planes: usize) -> bool {
    let ColourEncoding::Enum(e) = encoding else {
        return false;
    };
    let grey = planes == 1;
    if (grey && e.colour_space != ColourSpace::Grey) || (!grey && e.colour_space != ColourSpace::Rgb) {
        return false;
    }
    match e.tf {
        TransferFunction::Linear | TransferFunction::Srgb | TransferFunction::Bt709 | TransferFunction::Dci => {}
        TransferFunction::Gamma { g, inverted } => {
            let g = g as f32 / 1e7;
            let p = if inverted { g } else { 1.0 / g };
            if !(p.is_finite() && p > 0.0) {
                return false;
            }
        }
        TransferFunction::Pq | TransferFunction::Hlg | TransferFunction::Unknown => return false,
    }
    if e.white_point != WhitePoint::D65 || intensity_target > 255.0 {
        return false;
    }
    if grey {
        return true;
    }
    let primaries = match e.primaries {
        Primaries::Srgb | Primaries::Bt2100 | Primaries::P3 => return true,
        Primaries::Custom { red, green, blue } => [red, green, blue].map(|c| c.as_float().map(f64::from)),
    };
    if primaries.iter().any(|p| p[1] <= 0.0) {
        return false;
    }
    let srgb = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
    let matrix = rgb_to_xyz(primaries);
    let reference = rgb_to_xyz(srgb);
    // The matrix finite check in `craft_raw`'s XYB path: a degenerate custom primaries matrix
    // would produce non-finite values.
    let c = |a: [[f64; 3]; 3], i: usize, j: usize| {
        a[(i + 1) % 3][(j + 1) % 3] * a[(i + 2) % 3][(j + 2) % 3] - a[(i + 1) % 3][(j + 2) % 3] * a[(i + 2) % 3][(j + 1) % 3]
    };
    let det = matrix[0][0] * c(matrix, 0, 0) + matrix[0][1] * c(matrix, 0, 1) + matrix[0][2] * c(matrix, 0, 2);
    let inv = std::array::from_fn::<[f64; 3], 3, _>(|i| std::array::from_fn::<f64, 3, _>(|j| c(matrix, j, i) / det));
    (0..3).all(|i| (0..3).all(|j| (0..3).map(|k| inv[i][k] * reference[k][j]).sum::<f64>().is_finite()))
}

/// Check one JPEG XL chunk's headers the way `craft_raw`'s header-only tile check does. A header
/// condition that is corrupt or a limit is `Other`, so the full decode reports it before this scan
/// decides the file's coding.
fn jxl_tile_coding(source: &[u8], cw: usize, ch: usize, vw: usize, vh: usize, planes: usize, float: bool) -> JxlTileCoding {
    let pixels = cw.saturating_mul(ch);
    let budget = |count: usize| pixels.saturating_mul(count).saturating_mul(16);
    let tracker = AllocTracker::with_limit(budget(planes).saturating_add(64 << 10));
    let Ok(image) =
        JxlImage::builder().pool(JxlThreadPool::none()).force_wide_buffers(true).alloc_tracker(tracker.clone()).read(std::io::Cursor::new(source))
    else {
        return JxlTileCoding::Other;
    };
    if planes == 1 && image.frame_header(0).is_some_and(|frame| frame.encoding == Encoding::VarDct) {
        tracker.expand_limit(budget(2));
    }
    let header = image.image_header();
    let (width, height) = (image.width() as usize, image.height() as usize);
    if (width, height) != (cw, ch) && (width, height) != (vw, vh) {
        return JxlTileCoding::Other;
    }
    if !matches!(planes, 1 | 3) {
        return JxlTileCoding::Unsupported;
    }
    if header.metadata.orientation != 1 {
        return JxlTileCoding::Other;
    }
    let header_planes = if header.metadata.grayscale() { 1 } else { 3 };
    if header_planes != planes {
        return JxlTileCoding::Other;
    }
    let depth_ok = match header.metadata.bit_depth {
        BitDepth::IntegerSample { bits_per_sample: 1..=16 } => true,
        BitDepth::FloatSample { .. } => float,
        _ => false,
    };
    if !depth_ok {
        return JxlTileCoding::Other;
    }
    if header.metadata.xyb_encoded
        && !jxl_xyb_encoding_supported(&header.metadata.colour_encoding, header.metadata.tone_mapping.intensity_target, planes)
    {
        return JxlTileCoding::Unsupported;
    }
    JxlTileCoding::Supported
}

/// Whether every JPEG XL chunk of a TIFF image has a header the full decoder accepts, stopping on
/// the first corrupt chunk in order as the full decode would.
fn every_jxl_chunk_supported(bytes: &[u8], image: &ImageInfo) -> bool {
    if !jxl_header_supported(image) {
        return false;
    }
    let planes = jxl_chunk_planes(image);
    let float = image.sample_format == 3;
    for chunk in image.chunks(bytes.len() as u64) {
        let Some(source) = chunk_bytes(bytes, &chunk) else {
            return true;
        };
        let cw = chunk.width as usize;
        let ch = chunk.height as usize;
        let vw = cw.min((image.width as usize).saturating_sub(chunk.x as usize));
        let vh = ch.min((image.height as usize).saturating_sub(chunk.y as usize));
        match jxl_tile_coding(source, cw, ch, vw, vh, planes, float) {
            JxlTileCoding::Supported => {}
            JxlTileCoding::Unsupported => return false,
            JxlTileCoding::Other => return true,
        }
    }
    true
}

/// Whether the TIFF chunk decoder accepts `image`'s compression, predictor and sample type.
fn tiff_coding_supported(bytes: &[u8], image: &ImageInfo) -> bool {
    match image.compression {
        comp::NONE => true,
        comp::JPEG => every_jpeg_chunk_supported(bytes, &image.chunks(bytes.len() as u64)),
        comp::LOSSY_JPEG => matches!(jxl_chunk_planes(image), 1 | 3),
        comp::ADOBE_DEFLATE | comp::DEFLATE => predictor_supported(image),
        comp::JPEG_XL => every_jxl_chunk_supported(bytes, image),
        // LZW, old JPEG, VC-5 (GoPro GPR) and every other registered or private compression the
        // TIFF chunk reader does not decode.
        _ => false,
    }
}

/// Whether a DNG or plain CFA TIFF passes the full DNG/TIFF reader's coding checks.
fn dng_supported(bytes: &[u8]) -> bool {
    let Ok(tiff) = Tiff::parse(bytes) else {
        // The header probe already parsed the TIFF; leave any failure to the full decode.
        return true;
    };
    let Some(ifd) = dng_raw_ifd(&tiff) else {
        return true;
    };
    if !dng_interleave_supported(ifd) {
        return false;
    }
    let Ok(image) = ifd.image() else {
        return true;
    };
    tiff_coding_supported(bytes, &image)
}

/// The raw IFD `craft_raw`'s Sony ARW reader selects: a CFA image or an image with the ARW2 tone
/// curve, with the most pixels.
fn arw_raw_ifd(tiff: &Tiff) -> Option<&Ifd> {
    tiff.all_ifds()
        .into_iter()
        .filter(|ifd| ifd.u16(t::PHOTOMETRIC) == Some(photometric::CFA) || ifd.contains(SONY_TONE_CURVE))
        .max_by_key(|ifd| ifd.u64(t::IMAGE_WIDTH).unwrap_or(0).saturating_mul(ifd.u64(t::IMAGE_LENGTH).unwrap_or(0)))
}

/// A big-endian `n`-bit field of a byte slice at bit offset `at`.
fn bits_field(bytes: &[u8], at: usize, n: usize) -> Option<u32> {
    let mut value = 0u32;
    for i in at..at.checked_add(n)? {
        let byte = *bytes.get(i / 8)?;
        value = (value << 1) | u32::from((byte >> (7 - i % 8)) & 1);
    }
    Some(value)
}

fn be16(bytes: &[u8], at: usize) -> Option<usize> {
    let slice = bytes.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_be_bytes([slice[0], slice[1]])))
}

fn be24(bytes: &[u8], at: usize) -> Option<usize> {
    let slice = bytes.get(at..at.checked_add(3)?)?;
    Some(slice.iter().fold(0usize, |value, &byte| (value << 8) | usize::from(byte)))
}

fn le32(bytes: &[u8], at: usize) -> Option<usize> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize)
}

/// Largest coefficient bit depth an ARW6 VLD line may select, matching the full decoder's limit.
const ARW6_MAX_DPT: u32 = 24;

/// One bit of an ARW6 VLD stream, bounded by its half's source bit count; `None` when past the end.
fn arw6_bit(reader: &mut BitReader<'_>, source_bits: usize) -> Option<u32> {
    let bit = reader.get(1);
    if reader.consumed_bits() > source_bits {
        return None;
    }
    Some(bit)
}

/// The `0^n 1` bit count of an ARW6 VLD DPT code, bounded by `ARW6_MAX_DPT`; `None` past the half.
fn arw6_zeros_then_one(reader: &mut BitReader<'_>, source_bits: usize) -> Option<u32> {
    let zeros = reader.peek(ARW6_MAX_DPT + 1).leading_zeros() - (32 - (ARW6_MAX_DPT + 1));
    reader.skip((zeros + 1).min(ARW6_MAX_DPT + 1));
    if reader.consumed_bits() > source_bits {
        return None;
    }
    if zeros > ARW6_MAX_DPT {
        return None;
    }
    Some(zeros)
}

/// Consume one ARW6 VLD coefficient line of `width` values without materialising its samples. This
/// follows the full decoder's state machine and bit reads, so the consumed-bit count is exact.
fn arw6_vld_line_bits(reader: &mut BitReader<'_>, source_bits: usize, width: usize) -> Option<()> {
    if width == 0 {
        return Some(());
    }
    let sets = width.div_ceil(4);
    let mut absolute = [0u32; 4];
    let mut dpt = 0u32;
    let mut count = sets;
    let mut dpt_state = 0u8;
    let (mut absolute_valid, mut absolute_end, mut dpt_valid, mut dpt_end, mut zero_run) = (false, false, true, false, 0u64);
    loop {
        if count == 0 {
            dpt_valid = false;
        }
        if count == 1 {
            dpt_end = true;
        }
        count = count.saturating_sub(1);
        zero_run = zero_run.saturating_sub(1);
        if dpt_valid {
            match dpt_state {
                0 => {
                    if arw6_bit(reader, source_bits)? == 0 {
                        if dpt == 0 {
                            dpt_state = 1;
                        }
                    } else if arw6_bit(reader, source_bits)? == 0 {
                        dpt = dpt.saturating_add(arw6_zeros_then_one(reader, source_bits)? + 1);
                    } else {
                        let mut down = 0;
                        while down + 1 < dpt && arw6_bit(reader, source_bits)? == 0 {
                            down += 1;
                        }
                        if down + 1 >= dpt {
                            dpt = 0;
                            dpt_state = 1;
                        } else {
                            dpt -= down + 1;
                        }
                    }
                }
                1 => {
                    if arw6_bit(reader, source_bits)? == 1 {
                        dpt = arw6_zeros_then_one(reader, source_bits)? + 1;
                        dpt_state = 0;
                    } else {
                        let limit = (count as u64 + 2).next_power_of_two().trailing_zeros();
                        if limit > 32 {
                            return None;
                        }
                        let mut width_code = 1;
                        while width_code < limit && arw6_bit(reader, source_bits)? == 0 {
                            width_code += 1;
                        }
                        if width_code == limit {
                            zero_run = count as u64 + 2;
                        } else {
                            zero_run = 1;
                            for _ in 0..width_code {
                                zero_run = (zero_run << 1) | u64::from(arw6_bit(reader, source_bits)?);
                            }
                        }
                        dpt_state = 2;
                    }
                }
                _ => {
                    if zero_run == 1 {
                        dpt = arw6_zeros_then_one(reader, source_bits)? + 1;
                        dpt_state = 0;
                    }
                }
            }
            if dpt > ARW6_MAX_DPT {
                return None;
            }
        }
        if absolute_valid {
            for &value in &absolute {
                if value != 0 {
                    let _ = arw6_bit(reader, source_bits)?;
                }
            }
        }
        if absolute_end {
            return Some(());
        }
        absolute_valid = dpt_valid;
        absolute_end = dpt_end;
        if dpt_valid {
            for value in &mut absolute {
                *value = reader.get(dpt);
            }
            if reader.consumed_bits() > source_bits {
                return None;
            }
        }
    }
}

/// Where one ARW6 stream's 16-byte header and index table sit inside its tile.
#[derive(Clone, Copy)]
struct Arw6Stream {
    word: usize,
    index_words: usize,
}

/// Number of transform units in an ARW6 tile (two halves each).
fn arw6_tu_count(vertical_size: usize, shift: usize) -> usize {
    let halves = vertical_size.saturating_sub(2usize.saturating_add(shift)).div_ceil(8).saturating_add(1);
    halves.div_ceil(2)
}

/// Parse the tile's thirteen stream headers in file order (groups 0..3 hold three streams each,
/// group 4 one), validating the stream table bounds as the full tile-header parser does. `None`
/// leaves malformed tiles to the header probe or full decode, which report corruption.
fn arw6_tile_streams(tile: &[u8]) -> Option<Vec<Arw6Stream>> {
    const GROUP_STREAMS: [usize; 5] = [3, 3, 3, 3, 1];
    let mut streams = Vec::with_capacity(13);
    let mut word = 8usize;
    for (group, &stream_count) in GROUP_STREAMS.iter().enumerate() {
        let table_start = (3usize.checked_add(group)?).checked_mul(16)?;
        let table = tile.get(table_start..table_start.checked_add(16)?)?;
        if usize::from(table[0]) != stream_count {
            return None;
        }
        for component in 0..stream_count {
            let size_words = be24(table, 1usize.checked_add(component.checked_mul(3)?)?)?;
            let next_word = word.checked_add(size_words)?;
            let header_start = word.checked_mul(16)?;
            let header = tile.get(header_start..header_start.checked_add(16)?)?;
            let index_words = be16(header, 0)?;
            let data_words = be24(header, 2)?;
            if index_words.checked_add(data_words).and_then(|total| total.checked_add(1)).is_none_or(|total| total > size_words) {
                return None;
            }
            if next_word.checked_mul(16).is_none_or(|end| end > tile.len()) {
                return None;
            }
            let index_start = word.checked_add(1)?.checked_mul(16)?;
            let index_end = index_start.checked_add(index_words.checked_mul(16)?)?;
            let data_end = index_end.checked_add(data_words.checked_mul(16)?)?;
            if index_end > tile.len() || data_end > tile.len() {
                return None;
            }
            streams.push(Arw6Stream { word, index_words });
            word = next_word;
        }
    }
    Some(streams)
}

/// Decode the first half of ARW6 residual stream g4 just far enough to read the tile's anchor
/// shift `s` (2..=7 lines decoded, minus two), matching the header probe's `first_half_shift`.
fn arw6_first_half_shift(tile: &[u8], stream: &Arw6Stream, width2: usize) -> Option<u8> {
    let index_start = stream.word.checked_add(1)?.checked_mul(16)?;
    let data_start = stream.index_words.checked_mul(16)?.checked_add(index_start)?;
    let half_length = be16(tile, index_start)?;
    let bytes = tile.get(data_start..data_start.checked_add(half_length)?)?;
    let total_bits = bytes.len().saturating_mul(8);
    let mut reader = BitReader::new(bytes);
    let mut lines = 0usize;
    while lines < 8 && total_bits.saturating_sub(reader.consumed_bits()) >= 8 {
        arw6_vld_line_bits(&mut reader, total_bits, width2)?;
        lines += 1;
    }
    match lines.checked_sub(2) {
        Some(shift @ 0..=5) => Some(shift as u8),
        _ => None,
    }
}

/// Whether an ARW6 stream's index table has a nonzero LL3 quantiser nibble in any of its `ntu`
/// transform-unit entries. Padding entries beyond `ntu` are ignored, as the decoder ignores them.
fn arw6_stream_has_ll3_quantiser(index: &[u8], ntu: usize) -> bool {
    if ntu.saturating_mul(5) > index.len() {
        return false;
    }
    (0..ntu).any(|unit| {
        index.get(unit * 5..unit * 5 + 5).is_some_and(|entry| {
            let x1 = entry[2] >> 4;
            let x2 = entry[4] & 15;
            x1 != 0 || x2 != 0
        })
    })
}

/// Whether one ARW6 tile passes the full decoder's header and LL3 quantiser checks. The stream
/// headers are read at word `word` with their index tables at `(word + 1) * 16`, and the actual
/// transform-unit count comes from the residual stream's first half (shift `s`).
fn arw6_tile_ll3_supported(tile: &[u8], tile_width: usize, tile_height: usize) -> bool {
    let w0 = tile.get(..16).unwrap_or_default();
    let (Some(hs), Some(vs)) = (bits_field(w0, 64, 16), bits_field(w0, 80, 16)) else {
        return true;
    };
    if hs as usize != tile_width || vs as usize * 2 != tile_height {
        return true;
    }
    let Some(streams) = arw6_tile_streams(tile) else {
        return true;
    };
    let Some(g4) = streams.get(12) else {
        return true;
    };
    let Some(shift) = arw6_first_half_shift(tile, g4, tile_width / 2) else {
        return true;
    };
    let ntu = arw6_tu_count(vs as usize, usize::from(shift));
    for stream in &streams[..3] {
        let Some(index_start) = stream.word.checked_add(1).and_then(|word| word.checked_mul(16)) else {
            return true;
        };
        let Some(index_end) = stream.index_words.checked_mul(16).and_then(|len| index_start.checked_add(len)) else {
            return true;
        };
        let Some(index) = tile.get(index_start..index_end) else {
            return true;
        };
        if arw6_stream_has_ll3_quantiser(index, ntu) {
            return false;
        }
    }
    true
}

/// Whether a 14-bit Sony ARW6 strip passes the full decoder's tile header and LL3 quantiser checks.
/// The header probe already validates the tile table and tile headers; this adds the LL3 nibble
/// check that only the full tile reconstruction makes.
fn arw6_ll3_supported(strip: &[u8], width: usize, height: usize) -> bool {
    let Some(count) = le32(strip, 0) else {
        return true;
    };
    if count == 0 || count > 16 {
        return true;
    }
    let mut tiles = Vec::with_capacity(count);
    let mut area = 0usize;
    for i in 0..count {
        let at = 8 + 24 * i;
        let Some(entry) = strip.get(at..at + 24) else {
            return true;
        };
        let offset = entry.get(..8).and_then(|b| <[u8; 8]>::try_from(b).ok()).map(u64::from_le_bytes).and_then(|o| usize::try_from(o).ok());
        let (Some(offset), Some(x), Some(y), Some(w), Some(h)) = (offset, le32(entry, 8), le32(entry, 12), le32(entry, 16), le32(entry, 20)) else {
            return true;
        };
        if offset >= strip.len()
            || w == 0
            || h == 0
            || !x.is_multiple_of(2)
            || !y.is_multiple_of(2)
            || !w.is_multiple_of(2)
            || !h.is_multiple_of(2)
            || !(w / 2).is_multiple_of(8)
            || x.checked_add(w).is_none_or(|right| right > width)
            || y.checked_add(h).is_none_or(|bottom| bottom > height)
            || w.checked_mul(h).is_none_or(|a| area.checked_add(a).is_none())
        {
            return true;
        }
        area = area.saturating_add(w.saturating_mul(h));
        tiles.push((offset, w, h));
    }
    if area != width.saturating_mul(height) {
        return true;
    }
    for (i, &(offset, tile_width, tile_height)) in tiles.iter().enumerate() {
        let end = tiles.get(i + 1).map_or(strip.len(), |&(next, _, _)| next);
        if end <= offset || end > strip.len() {
            return true;
        }
        if !arw6_tile_ll3_supported(&strip[offset..end], tile_width, tile_height) {
            return false;
        }
    }
    true
}

/// Whether a Sony ARW passes the coding checks its full decoder makes after the header probe.
fn arw_supported(bytes: &[u8]) -> bool {
    let Ok(tiff) = Tiff::parse(bytes) else {
        return true;
    };
    let Some(ifd) = arw_raw_ifd(&tiff) else {
        return true;
    };
    let Ok(image) = ifd.image() else {
        return true;
    };
    let chunks = image.chunks(bytes.len() as u64);
    match image.compression {
        // Sony's downsized M/S YCbCr raws decode every tile as a subsampled lossless-JPEG frame.
        comp::JPEG if image.photometric == photometric::YCBCR => every_ycbcr_chunk_supported(bytes, &chunks),
        comp::JPEG => {
            // A quad-tiled Sony ARW tolerates a bad tile while at least one other tile decodes; if
            // the first tile has a four-component half-tile frame header, the full decoder takes
            // that path instead of rejecting a later tile's coding.
            let quad_tiled = matches!(&image.layout, Layout::Tiles { .. })
                && image.samples_per_pixel == 1
                && chunks.first().and_then(|chunk| chunk_bytes(bytes, chunk)).and_then(|source| ljpeg::frame_info(source).ok()).is_some_and(
                    |(frame_width, frame_height, components, _)| {
                        let Layout::Tiles { tile_width, tile_height } = &image.layout else {
                            return false;
                        };
                        components == 4
                            && frame_width.saturating_mul(2) == *tile_width as usize
                            && frame_height.saturating_mul(2) == *tile_height as usize
                    },
                );
            quad_tiled || every_jpeg_chunk_supported(bytes, &chunks)
        }
        // The ARW6 header probe checks the tile table and stream tables; the full decoder also
        // requires every LL3 quantiser nibble to be zero.
        32766 if chunks.len() == 1 => chunks
            .first()
            .and_then(|chunk| chunk_bytes(bytes, chunk))
            .is_none_or(|strip| arw6_ll3_supported(strip, image.width as usize, image.height as usize)),
        // ARW2 and uncompressed ARW validate their coding in the header probe too.
        comp::SONY_ARW | comp::NONE => true,
        // Other TIFF codings go through the shared TIFF chunk reader.
        _ => tiff_coding_supported(bytes, &image),
    }
}

/// The raw IFD `craft_raw`'s NEF reader selects: the CFA image with the most pixels.
fn nef_raw_ifd(tiff: &Tiff) -> Option<&Ifd> {
    tiff.all_ifds()
        .into_iter()
        .filter(|ifd| ifd.u16(t::PHOTOMETRIC) == Some(photometric::CFA))
        .max_by_key(|ifd| ifd.u64(t::IMAGE_WIDTH).unwrap_or(0).saturating_mul(ifd.u64(t::IMAGE_LENGTH).unwrap_or(0)))
}

/// MSB-first bit reader matching `craft_raw`'s NEF diff reader: zero padding past the source, and
/// consumed bits count every symbol and extra-bit read.
struct BitReader<'a> {
    source: &'a [u8],
    position: usize,
    accumulator: u64,
    available: u32,
}

impl<'a> BitReader<'a> {
    fn new(source: &'a [u8]) -> Self {
        Self { source, position: 0, accumulator: 0, available: 0 }
    }

    fn fill(&mut self) {
        while self.available <= 56 {
            let byte = self.source.get(self.position).copied().unwrap_or(0);
            self.position += 1;
            self.accumulator |= u64::from(byte) << (56 - self.available);
            self.available += 8;
        }
    }

    fn peek(&mut self, bits: u32) -> u32 {
        if self.available < bits {
            self.fill();
        }
        (self.accumulator >> (64 - bits)) as u32
    }

    fn skip(&mut self, bits: u32) {
        // A lossy Huffman entry includes the category's additional bits, so the entry can be
        // longer than the 12-bit lookahead. Fill first, as the full decoder's extra-bit get does.
        if self.available < bits {
            self.fill();
        }
        self.accumulator <<= bits;
        self.available -= bits;
    }

    fn get(&mut self, bits: u32) -> u32 {
        if bits == 0 {
            return 0;
        }
        let value = self.peek(bits);
        self.skip(bits);
        value
    }

    fn consumed_bits(&self) -> usize {
        self.position * 8 - self.available as usize
    }
}

/// Nikon's four Huffman tables' code lengths and symbols, as in `craft_raw`'s NEF decoder.
const LOSSY_12_COUNTS: &[u8] = &[0, 1, 5, 1, 1, 1, 1, 1, 1];
const LOSSY_12_SYMBOLS: &[u8] = &[5, 4, 3, 6, 2, 7, 1, 0, 8, 9, u8::MAX, 10];
const LOSSY_14_COUNTS: &[u8] = &[0, 1, 4, 3, 1, 1, 1, 1, 1];
const LOSSY_14_SYMBOLS: &[u8] = &[5, 6, 4, 7, 8, 3, 9, 2, 1, 0, 10, 11, 12];

/// Total bits one lossy NEF Huffman difference consumes, looked up from the next 12 bits.
fn lossy_huffman_table(bits: u32) -> Option<Box<[u8; 4096]>> {
    let (counts, symbols) = match bits {
        12 => (LOSSY_12_COUNTS, LOSSY_12_SYMBOLS),
        14 => (LOSSY_14_COUNTS, LOSSY_14_SYMBOLS),
        _ => return None,
    };
    let mut codes = [(0u16, 0u8); 17];
    let mut code = 0u32;
    let mut symbol = symbols.iter();
    for (index, &count) in counts.iter().enumerate() {
        let length = index as u32 + 1;
        for _ in 0..count {
            if let Some(&value) = symbol.next()
                && let Some(slot) = codes.get_mut(usize::from(value))
            {
                *slot = ((code << (12 - length)) as u16, length as u8);
            }
            code += 1;
        }
        code <<= 1;
    }
    let mut lut = Box::new([0u8; 4096]);
    for (symbol_value, &(code, length)) in codes.iter().enumerate() {
        if length == 0 || symbol_value > 16 {
            continue;
        }
        let extra = if symbol_value == 0 { 0 } else { symbol_value as u32 };
        let total = u32::from(length) + extra;
        if total > u8::MAX as u32 {
            continue;
        }
        let shift = 12 - u32::from(length);
        let first = (usize::from(code) >> shift) << shift;
        let span = 1usize << shift;
        if let Some(entries) = lut.get_mut(first..first + span) {
            for entry in entries {
                if *entry == 0 {
                    *entry = total as u8;
                }
            }
        }
    }
    Some(lut)
}

/// Whether Nikon's lossy-after-split strip-end rule accepts `strip`: the fixed-rate section from
/// row `split` must fill the remaining bytes to within four extra rows and a 0..7-bit pad.
fn nef_split_tail_supported(strip: &[u8], width: usize, height: usize, bits: u32, split: usize) -> bool {
    if width == 0 || split == 0 || split >= height || !matches!(bits, 12 | 14) {
        return true;
    }
    // The full decoder rejects a strip that cannot hold a quarter of the samples as corrupt
    // before decoding; mirroring it also keeps a hostile row width from spinning this scan.
    if width.saturating_mul(height) / 4 > strip.len() {
        return true;
    }
    let Some(lut) = lossy_huffman_table(bits) else {
        return true;
    };
    let mut reader = BitReader::new(strip);
    let total_bits = strip.len().saturating_mul(8);
    let too_far = |reader: &BitReader<'_>| reader.consumed_bits() > total_bits.saturating_add(64);
    for _ in 0..split {
        for _ in 0..width {
            let entry = lut[(reader.peek(12) & 0x0fff) as usize];
            if entry == 0 {
                return true;
            }
            reader.skip(u32::from(entry));
            if too_far(&reader) {
                return true;
            }
        }
    }
    let word = bits - 4;
    let fixed_rows = height - split;
    let max_word = (1u32 << word) - 1;
    for _ in 0..fixed_rows {
        for _ in 0..width {
            if reader.get(word) == max_word {
                return true;
            }
            if too_far(&reader) {
                return true;
            }
        }
    }
    let row_bits = width.saturating_mul(word as usize) as u64;
    if row_bits == 0 {
        return true;
    }
    match total_bits.checked_sub(reader.consumed_bits()) {
        Some(left) => {
            let left = left as u64;
            left % row_bits < 8 && left / row_bits <= 4
        }
        // The full decoder checks for past-end reads only after each row; a short overrun in the
        // last row reaches the tail rule and is reported as unsupported there.
        None => false,
    }
}

/// Whether a Nikon NEF passes the full decoder's lossy-after-split strip-end check. The header
/// probe reads only the first 128 rows, so only that check is deferred to the full decode.
fn nef_supported(bytes: &[u8]) -> bool {
    let Ok(tiff) = Tiff::parse(bytes) else {
        return true;
    };
    let Some(ifd) = nef_raw_ifd(&tiff) else {
        return true;
    };
    let Ok(image) = ifd.image() else {
        return true;
    };
    if image.compression != t::compression::NIKON || image.samples_per_pixel != 1 {
        return true;
    }
    let Some(ifd0) = tiff.ifds.first() else {
        return true;
    };
    let make = ifd0.string(t::MAKE).unwrap_or_default();
    let Some(entry) = tiff.exif().and_then(|exif| exif.get(t::MAKER_NOTE)) else {
        return true;
    };
    let Some(note) = makernote::parse_makernote(bytes, entry.offset, entry.count() as u64, tiff.order, &make) else {
        return true;
    };
    let compression_mode = note.ifd.u64(NEF_COMPRESSION).or_else(|| {
        let record = note.ifd.bytes(NEF_COMPRESSION_RECORD)?;
        let bytes = record.get(10..12)?;
        Some(u64::from(note.order.u16([bytes[0], bytes[1]])))
    });
    if matches!(compression_mode, Some(6 | 10 | 13 | 14)) {
        return true;
    }
    let Some(table) = note.ifd.bytes(NEF_LINEARIZATION_TABLE) else {
        return true;
    };
    // Only type-2 lossy tables (0x44 0x20 / 0x44 0x40) set a split row, which is stored at offset
    // 562 in the maker note's byte order.
    if table.first() != Some(&0x44) || !matches!(table.get(1), Some(0x20 | 0x40)) {
        return true;
    }
    let split = note.order.read_u16(table, 562).map(usize::from).unwrap_or(0);
    let (width, height) = (image.width as usize, image.height as usize);
    if split == 0 || split >= height {
        return true;
    }
    let chunks = image.chunks(bytes.len() as u64);
    let (Some(first), Some(last)) = (chunks.first(), chunks.last()) else {
        return true;
    };
    let end = usize::try_from(last.offset.saturating_add(last.len).min(bytes.len() as u64)).unwrap_or(0);
    let start = usize::try_from(first.offset).unwrap_or(usize::MAX);
    let Some(strip) = bytes.get(start..end) else {
        return true;
    };
    nef_split_tail_supported(strip, width, height, u32::from(image.bits()), split)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal TIFF image metadata for checking the JPEG XL sample-count predicate directly.
    fn image_info(planar: u16, samples: u16) -> ImageInfo {
        ImageInfo {
            width: 8,
            height: 8,
            bits_per_sample: vec![8],
            samples_per_pixel: samples,
            compression: comp::JPEG_XL,
            photometric: photometric::LINEAR_RAW,
            planar,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: 8, tile_height: 8 },
            offsets: vec![0],
            byte_counts: vec![1],
        }
    }

    #[test]
    fn planar_jpeg_xl_reads_one_plane_per_chunk() {
        let planar4 = image_info(2, 4);
        assert_eq!(jxl_chunk_planes(&planar4), 1);
        assert!(jxl_header_supported(&planar4), "a planar four-channel image has one sample per chunk");
        let chunky4 = image_info(1, 4);
        assert_eq!(jxl_chunk_planes(&chunky4), 4);
        assert!(!jxl_header_supported(&chunky4), "a chunky four-sample image is outside 1 or 3 planes");
    }

    #[test]
    fn arw6_index_nibbles_reject_a_nonzero_ll3_quantiser() {
        let zero = vec![0u8; 32];
        assert!(!arw6_stream_has_ll3_quantiser(&zero, 2), "zero nibbles are supported");
        let mut entry = vec![0u8; 32];
        entry[1] = 16; // half A length 16
        entry[2] = 0x10; // X1 nibble = 1 (nonzero LL3 quantiser), B high nibble 0
        assert!(arw6_stream_has_ll3_quantiser(&entry, 2), "entry X1 nonzero is unsupported");
        let mut x2 = vec![0u8; 32];
        x2[4] = 0x01; // X2 nibble = 1
        assert!(arw6_stream_has_ll3_quantiser(&x2, 2), "entry X2 nonzero is unsupported");
        let mut padding = vec![0u8; 32];
        padding[12] = 0x10; // third entry sits in padding when ntu = 2
        assert!(!arw6_stream_has_ll3_quantiser(&padding, 2), "padding beyond ntu is ignored");
        assert!(arw6_stream_has_ll3_quantiser(&padding, 3), "a real third entry is checked");
    }
}
