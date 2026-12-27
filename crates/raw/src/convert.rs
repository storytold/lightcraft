//! The makers `craft-raw` decodes (DNG, Hasselblad, CRW, CR2, NEF / NRW, PEF, SRW, MRW, ERF, MEF, Kodak DCS), mapped
//! onto this crate's [`RawImage`]: the colour tags into LightCraft's colour types, and what the format layer leaves
//! to the developer added here:
//!
//! - [`Metadata`] from the file's Exif (a CRW, which has none, from its own records), with the developed size;
//! - DNG and Hasselblad samples stuck below the stated white level raised to it ([`RawImage::lift_clipped_samples`]);
//! - Epson ERF and Mamiya MEF, which record no white balance, get one estimated from their preview
//!   ([`crate::wb_estimate`]); their header probe decodes the samples for it, as before (not the geometry probe);
//! - Nikon bodies whose files record no white-balance presets get LightCraft's built-in ones
//!   ([`crate::kelvin_builtin`]);
//! - downsized lossless Sony ILCE-7M4, ILCE-7RM5 and ILCE-7CM2 ARWs carry their baked-in white balance as `AnalogBalance`.

use craft_tiff::{Tiff, tags as t};
use lightcraft_color::Xy;
use lightcraft_meta::{DateTime, Metadata};

use crate::{ColorData, Mat3, Mode, Orientation, RawFormat, RawImage, Rect, Result};

pub(crate) fn decode(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    decode_in(bytes, mode, &craft_raw::Limits::default())
}

/// [`decode`] in `mode` within the decoder's sample cap `max_samples` (`crate::decode_within`,
/// `crate::probe_info_within`): the samples a header probe reads are held to it too.
pub(crate) fn decode_capped(bytes: &[u8], mode: Mode, max_samples: usize) -> Result<RawImage> {
    let mut limits = craft_raw::Limits::default();
    limits.max_samples = limits.max_samples.min(max_samples);
    decode_in(bytes, mode, &limits)
}

fn decode_in(bytes: &[u8], mode: Mode, limits: &craft_raw::Limits) -> Result<RawImage> {
    let format = crate::probe(bytes);
    // the white balance of these two is measured from the samples, so the probe decodes them too (not the
    // geometry probe, which needs no white balance)
    let estimate_wb = mode != Mode::Geometry && matches!(format, Some(RawFormat::Erf | RawFormat::Mef));
    let (mut img, balanced_with) = if mode == Mode::Full || estimate_wb {
        let raw = crate::reads::decode_with(bytes, limits)?;
        let metadata = metadata(bytes, raw.format, &raw.camera, raw.info().developed_size());
        let balanced_with = raw.color.balanced_with;
        (image(raw, metadata), balanced_with)
    } else {
        let info = crate::reads::probe_info(bytes, limits)?;
        let metadata = metadata(bytes, info.format, &info.camera, info.developed_size());
        let balanced_with = info.color.balanced_with;
        (header_image(info, metadata), balanced_with)
    };
    if estimate_wb && img.wb_multipliers.is_none() {
        img.wb_multipliers = estimated_wb(bytes, &img);
    }
    if mode != Mode::Full {
        img.data = craft_raw::RawData::U16(Vec::new());
    }
    finish(bytes, &mut img, balanced_with);
    Ok(img)
}

pub(crate) fn decode_reduced(bytes: &[u8], min_long: usize, max_samples: usize) -> Result<Option<RawImage>> {
    let mut limits = craft_raw::Limits::default();
    limits.max_samples = limits.max_samples.min(max_samples);
    let Some(raw) = crate::reads::decode_reduced(bytes, min_long, &limits)? else { return Ok(None) };
    // the developed size of the whole picture, which the metadata reports whatever copy the samples come from
    let full = crate::reads::probe_info(bytes, &craft_raw::Limits::default())?;
    let metadata = metadata(bytes, full.format, &full.camera, full.developed_size());
    let balanced_with = raw.color.balanced_with;
    let mut img = image(raw, metadata);
    finish(bytes, &mut img, balanced_with);
    Ok(Some(img))
}

const SONY_TONE_CURVE: u16 = 0x7010;

/// The remaining white-balance gains `[R, G, B]` in an RX1RM3 downsized lossless YCbCr raw IFD.
/// The full as-shot gains (`WB_RGGBLevels`, tag `0x7313`) divided by these gains give the
/// `AnalogBalance` already baked into the samples.
const SONY_YCBCR_WB: u16 = 0x7039;

/// What LightCraft adds to every decoded file of these makers.
fn finish(bytes: &[u8], img: &mut RawImage, balanced_with: Option<[f32; 3]>) {
    // DNG writers state a white level the sensor may never reach; samples stuck at the real saturation point are
    // raised to the white level so they count as clipped
    if matches!(img.format, RawFormat::Dng | RawFormat::CfaTiff) {
        img.lift_clipped_samples();
    }
    if img.format == RawFormat::Arw && img.metadata.model.as_deref().is_some_and(|m| m.trim().eq_ignore_ascii_case("DSC-RX1RM3")) {
        if img.cpp == 3
            && let Some(full_wb) = balanced_with
        {
            finish_sony_ycbcr_wb(bytes, img, full_wb);
        }
        if img.color.baseline_exposure == 0.0 {
            // Matches Adobe DNG Converter's BaselineExposure (+0.35 EV) so DCP BaselineExposureOffset (-0.35)
            // yields identical brightness between .ARW and .dng.
            img.color.baseline_exposure = 0.35;
        }
    }
    // a CRW's rotation is its ImageInfo record's, not an Exif tag's
    if img.format == RawFormat::Crw {
        img.metadata.orientation = Some(img.orientation);
    }
    if matches!(img.format, RawFormat::Nef | RawFormat::Nrw) && img.color.kelvin_presets.is_none() {
        img.color.kelvin_presets = img.metadata.model.as_deref().and_then(|model| crate::kelvin_builtin::find(img.metadata.make.as_deref(), model));
    }
}

fn finish_sony_ycbcr_wb(bytes: &[u8], img: &mut RawImage, full_wb: [f32; 3]) {
    if !full_wb.iter().all(|x| x.is_finite() && *x > 0.0) {
        return;
    }
    let [r, g, b] = full_wb.map(f64::from);
    let Some(wb) = unapplied_ycbcr_wb(bytes) else {
        // Without the unapplied gains the samples count as fully balanced: the full gains go in AnalogBalance, so
        // the unit multipliers do not stand for a white of their own.
        img.color.analog_balance = Some([r / g, 1.0, b / g]);
        return;
    };
    img.color.analog_balance = Some([r / g / wb[0], 1.0, b / g / wb[2]]);
    img.wb_multipliers = Some(wb.map(|x| x as f32));
}

/// The gains tag `0x7039` of the raw image directory states as `[r / g, 1, b / g]`, when it holds three usable values.
fn unapplied_ycbcr_wb(bytes: &[u8]) -> Option<[f64; 3]> {
    let tiff = Tiff::parse(bytes).ok()?;
    // Use the same image directory as craft-raw's ARW decoder.
    let raw = tiff
        .all_ifds()
        .into_iter()
        .filter(|i| i.u16(t::PHOTOMETRIC) == Some(t::photometric::CFA) || i.contains(SONY_TONE_CURVE))
        .max_by_key(|i| i.u64(t::IMAGE_WIDTH).unwrap_or(0).saturating_mul(i.u64(t::IMAGE_LENGTH).unwrap_or(0)));
    let v = raw?.f64s(SONY_YCBCR_WB)?;
    let &[r, g, b] = v.as_slice() else { return None };
    if !(r.is_finite() && g.is_finite() && b.is_finite() && r > 0.0 && g > 0.0 && b > 0.0) {
        return None;
    }
    let wb = [r / g, 1.0, b / g];
    ((0.1..=16.0).contains(&wb[0]) && (0.1..=16.0).contains(&wb[2])).then_some(wb)
}

/// The file's Exif as [`Metadata`], with `size` (the developed size) as its width and height. A CRW has no Exif:
/// its make, model and capture time come from its own records.
fn metadata(bytes: &[u8], format: RawFormat, camera: &craft_raw::Camera, size: (usize, usize)) -> Metadata {
    let mut m = if format == RawFormat::Crw {
        Metadata {
            make: camera.make.clone(),
            model: camera.model.clone(),
            capture_time: camera.capture_unix.and_then(datetime_from_unix),
            ..Metadata::default()
        }
    } else {
        // CR3 (ISO BMFF) and RAF (Fuji container) do not start with a TIFF header; lightcraft_meta::extract handles them.
        // An MRW keeps its Exif TIFF in the `TTW` block.
        match format {
            RawFormat::Cr3 | RawFormat::Raf => lightcraft_meta::extract(bytes),
            RawFormat::Mrw => lightcraft_meta::mrw::parse(bytes)
                .and_then(|m| m.block(b"TTW"))
                .and_then(|b| Tiff::parse(b).ok())
                .as_ref()
                .map(lightcraft_meta::from_tiff)
                .unwrap_or_default(),
            // the full Exif reader, not `from_tiff` alone: it also takes what the TIFF's IFDs leave out from the
            // file's own records (a RW2's JpgFromRaw Exif and the ISO in its IFD0, a maker-note lens name)
            _ => lightcraft_meta::try_read_exif_with(bytes, &craft_tiff::ParseOptions { max_ifds: 256, ..Default::default() }).unwrap_or_default(),
        }
    };
    m.width = Some(size.0 as u32);
    m.height = Some(size.1 as u32);
    m
}

/// Civil date-time from a CRW TimeStamp record's Unix seconds (the camera's local clock, no UTC offset; inverse of
/// [`DateTime::unix_seconds`]). Before 1970 or after 2200 is a garbage clock, not a capture time.
fn datetime_from_unix(t: i64) -> Option<DateTime> {
    use chrono::{Datelike, Timelike};
    let c = chrono::DateTime::from_timestamp(t, 0)?.naive_utc();
    let dt = DateTime {
        year: u16::try_from(c.year()).ok()?,
        month: u8::try_from(c.month()).ok()?,
        day: u8::try_from(c.day()).ok()?,
        hour: u8::try_from(c.hour()).ok()?,
        minute: u8::try_from(c.minute()).ok()?,
        second: u8::try_from(c.second()).ok()?,
        millis: 0,
        offset_minutes: None,
        precision: Default::default(),
    };
    ((1970..=2200).contains(&dt.year)).then_some(dt)
}

fn orientation(o: craft_raw::Orientation) -> Orientation {
    Orientation::from_exif(o.to_exif())
}

pub(crate) fn color(c: craft_raw::ColorData) -> ColorData {
    let m = |p: [Option<craft_raw::Matrix3>; 2]| p.map(|m| m.map(Mat3));
    ColorData {
        illuminant: c.illuminant,
        color_matrix: m(c.color_matrix),
        forward_matrix: m(c.forward_matrix),
        camera_calibration: m(c.camera_calibration),
        analog_balance: c.analog_balance,
        as_shot_neutral: c.as_shot_neutral,
        as_shot_white_xy: c.as_shot_white_xy.map(|[x, y]| Xy::new(x, y)),
        baseline_exposure: c.baseline_exposure,
        baseline_sharpness: c.baseline_sharpness,
        profile: c.profile,
        kelvin_presets: c.kelvin_presets.and_then(|k| kelvin_presets(&k)),
        balanced_with: None,
    }
}

/// Whether the format, samples per pixel, Exif model and unit white balance identify a supported
/// downsized lossless Sony ARW with white balance already applied to its RGB samples.
pub fn is_supported_downsized_sony_arw(format: RawFormat, cpp: usize, model: Option<&str>, wb: Option<[f32; 3]>) -> bool {
    format == RawFormat::Arw && cpp == 3 && matches!(model, Some("ILCE-7M4" | "ILCE-7RM5" | "ILCE-7CM2")) && wb == Some([1.0; 3])
}

/// Only a complete TIFF directory scan can establish that a legacy DNG omitted AnalogBalance.
/// A present tag with invalid gains also decodes to `None` and must not select the legacy conversion.
pub fn dng_lacks_analog_balance(bytes: &[u8]) -> bool {
    let Ok((tiff, true)) = Tiff::parse_with_status(bytes, &Default::default()) else { return false };
    !tiff.all_ifds().iter().any(|ifd| ifd.contains(t::ANALOG_BALANCE))
}

/// Account for the gains baked into a downsized lossless ARW's linear RGB samples (#4078).
fn image_color(mut c: craft_raw::ColorData, format: RawFormat, cpp: usize, model: Option<&str>, wb: Option<[f32; 3]>) -> ColorData {
    if is_supported_downsized_sony_arw(format, cpp, model, wb)
        && c.analog_balance.is_none()
        && let Some([r, g, b]) = c.balanced_with.filter(|m| m.iter().all(|v| v.is_finite() && *v > 0.0)).map(|m| m.map(f64::from))
    {
        // The matrices must describe the same camera RGB space as the pixels. Unit gains still apply at As Shot.
        c.analog_balance = Some([r / g, 1.0, b / g]);
    }
    color(c)
}

/// `craft-raw`'s presets as LightCraft's Kelvin scale. A file that records only its neutral multipliers for two
/// lights comes with no points: the points between them are worked out here. The lights are Illuminant A and D65
/// (Fujifilm RAF) unless the file names others (Panasonic and Leica RW2/RWL: 3200 K studio tungsten and D55).
fn kelvin_presets(k: &craft_raw::kelvin::KelvinPresets) -> Option<crate::kelvin_presets::KelvinPresets> {
    use crate::kelvin_presets::KelvinPresets;
    match (k.neutral_pair(), k.neutral_lights()) {
        (Some([warm, cool]), Some(lights)) => KelvinPresets::from_neutral_lights(lights.map(|[x, y]| Xy::new(x, y)), [warm, cool]),
        (Some([a, d65]), None) => KelvinPresets::from_neutral_pair(a, d65),
        (None, _) => KelvinPresets::new(k.points().iter().copied()),
    }
}

fn image(r: craft_raw::RawImage, metadata: Metadata) -> RawImage {
    RawImage {
        format: r.format,
        width: r.width,
        height: r.height,
        cpp: r.cpp,
        data: r.data,
        cfa: r.cfa,
        bits: r.bits,
        black: r.black,
        white: r.white,
        active_area: r.active_area,
        crop: r.crop,
        orientation: orientation(r.orientation),
        color: image_color(r.color, r.format, r.cpp, metadata.model.as_deref(), r.wb_multipliers),
        wb_multipliers: r.wb_multipliers,
        linearized: r.linearized,
        pixel_aspect: r.pixel_aspect,
        opcodes: r.opcodes,
        metadata,
        lens_metadata: r.lens_metadata,
    }
}

/// An image without samples from a header probe; only [`RawImage::into_info`] looks at it.
fn header_image(i: craft_raw::RawInfo, metadata: Metadata) -> RawImage {
    RawImage {
        format: i.format,
        width: i.width,
        height: i.height,
        cpp: i.cpp,
        data: craft_raw::RawData::U16(Vec::new()),
        cfa: i.cfa,
        bits: i.bits,
        black: Default::default(),
        white: vec![65535.0],
        active_area: i.active_area,
        crop: i.crop,
        orientation: orientation(i.orientation),
        color: image_color(i.color, i.format, i.cpp, metadata.model.as_deref(), i.wb_multipliers),
        wb_multipliers: i.wb_multipliers,
        linearized: false,
        pixel_aspect: i.pixel_aspect,
        opcodes: i.opcodes,
        metadata,
        lens_metadata: i.lens_metadata,
    }
}

/// The as-shot white balance of an ERF or MEF, from its preview's neutral pixels (an MEF's uncompressed RGB
/// preview, an ERF's JPEG), else grey world.
fn estimated_wb(bytes: &[u8], img: &RawImage) -> Option<[f32; 3]> {
    let craft_raw::RawData::U16(data) = &img.data else { return None };
    let (a, c) = (img.active_area, img.crop);
    let crop = Rect::new(a.x.checked_add(c.x)?, a.y.checked_add(c.y)?, c.width, c.height);
    let cfa = img.cfa.as_ref()?;
    let frame = crate::wb_estimate::Frame { data, width: img.width, crop, cfa, black: &img.black, white: img.white_at(0) };
    match (img.format == RawFormat::Mef).then(|| rgb_preview(bytes)).flatten() {
        Some((px, pw, ph)) => crate::wb_estimate::as_shot_rgb(px, pw, ph, &frame),
        None => crate::wb_estimate::as_shot(bytes, &frame),
    }
}

/// The largest uncompressed 8-bit RGB sub-IFD of a TIFF (an MEF's preview): its pixels, width and height.
fn rgb_preview(bytes: &[u8]) -> Option<(&[u8], usize, usize)> {
    let tiff = Tiff::parse(bytes).ok()?;
    tiff.all_ifds()
        .into_iter()
        .filter_map(|i| {
            let info = i.image().ok()?;
            let ok = i.u16(t::PHOTOMETRIC) == Some(2)
                && i.u16(t::COMPRESSION).unwrap_or(1) == 1
                && i.u16(t::SAMPLES_PER_PIXEL) == Some(3)
                && i.u64s(t::BITS_PER_SAMPLE).is_some_and(|b| b.iter().all(|&v| v == 8));
            let (w, h) = (info.width as usize, info.height as usize);
            let chunks = info.chunks(bytes.len() as u64);
            let [c] = chunks.as_slice() else { return None };
            let px = craft_tiff::image::chunk_bytes(bytes, c)?;
            (ok && px.len() >= w.checked_mul(h)?.checked_mul(3)?).then_some((px, w, h))
        })
        .max_by_key(|(_, w, h)| w * h)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Mamiya MEF (`w` × `h`, 12-bit packed samples of a smooth ramp), built as the format's own tests build one.
    fn mef(w: u32, h: u32) -> Vec<u8> {
        use craft_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
        let px: Vec<u16> = (0..w * h).map(|i| (400 + (i % w) * 3 + (i / w) * 2) as u16 & 0xfff).collect();
        let strip: Vec<u8> = px.chunks(2).flat_map(|p| [(p[0] >> 4) as u8, ((p[0] & 15) << 4) as u8 | (p[1] >> 8) as u8, p[1] as u8]).collect();
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![12]));
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
        raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
        raw.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![strip] });
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("Mamiya-OP Co.,Ltd.".into()));
        ifd0.set(t::MODEL, Value::Ascii("MAMIYA ZD".into()));
        ifd0.add_sub_ifd(raw);
        TiffWriter::new(ByteOrder::Big, false).write(&[ifd0]).unwrap()
    }

    /// Issue #4790: the size probe of an MEF (as of an ERF) reads its size without decoding its samples for a
    /// white balance, as the import probe does: the same geometry, no measured white.
    #[test]
    fn the_geometry_probe_estimates_no_white_balance() {
        let f = mef(64, 48);
        let full = crate::probe_info(&f).unwrap();
        assert!(full.wb_multipliers.is_some(), "the import probe measures a white from the samples");
        let geometry = crate::probe_geometry(&f).unwrap();
        assert_eq!(geometry.wb_multipliers, None, "nothing measured: no samples decoded");
        assert_eq!((geometry.width, geometry.height, geometry.developed_size()), (full.width, full.height, full.developed_size()));
        assert_eq!((geometry.active_area, geometry.cfa, geometry.cpp), (full.active_area, full.cfa, full.cpp));
    }

    /// Issue #4790: a decode within a sample cap refuses a file that declares more samples, before it unpacks them,
    /// as over the cap, and decodes one within it as an unlimited decode does.
    #[test]
    fn a_decode_within_a_sample_cap_refuses_a_larger_file() {
        let f = mef(64, 48);
        assert!(matches!(crate::decode_within(&f, 64 * 48 - 1), Err(crate::WithinError::OverCap)));
        let within = crate::decode_within(&f, 64 * 48).unwrap();
        assert_eq!(within.data, crate::decode(&f).unwrap().data);
        assert!(matches!(crate::decode_within(b"not a raw", usize::MAX), Err(crate::WithinError::Raw(crate::RawError::NotRaw))));
        // its header probe reads the samples (for its white balance): held to the cap too
        assert!(matches!(crate::probe_info_within(&f, 64 * 48 - 1), Err(crate::WithinError::OverCap)));
        assert_eq!(crate::probe_info_within(&f, 64 * 48).unwrap(), crate::probe_info(&f).unwrap());
    }

    /// `value` for every one-value SHORT or LONG entry `tag` of the little-endian TIFF `file` (its IFD entries; the
    /// fixtures' sample data hold no such 8-byte run).
    fn set_tag(file: &mut [u8], tag: u16, value: u32) -> usize {
        let mut n = 0;
        for i in (8..file.len().saturating_sub(12)).step_by(2) {
            let typ = u16::from_le_bytes([file[i + 2], file[i + 3]]);
            if file[i..i + 2] == tag.to_le_bytes() && matches!(typ, 3 | 4) && file[i + 4..i + 8] == 1u32.to_le_bytes() {
                file[i + 8..i + 12].copy_from_slice(&if typ == 3 {
                    (value as u16).to_le_bytes().into_iter().chain([0, 0]).collect::<Vec<_>>()
                } else {
                    value.to_le_bytes().to_vec()
                });
                n += 1;
            }
        }
        n
    }

    /// Issue #4790: the decoder reports its limits on a file's structure as it reports the caller's sample cap, with
    /// one error kind. A file the decoder refuses whatever the cap is never over the cap: its header's limit (tiles
    /// far larger than the image, which its header probe checks too) is its own error at every cap, and its samples'
    /// (a lossless JPEG tile coded larger than its tile, which only the decode reads) at every cap that admits its
    /// samples. Below that, and for a good file, the cap refused it.
    #[test]
    fn only_the_cap_itself_is_a_refusal_by_the_cap() {
        let raw = crate::decode(&mef(64, 48)).unwrap();
        let dng = crate::write_dng(&raw, &Default::default()).unwrap();
        let samples = 64 * 48;
        let mut tiles = dng.clone();
        assert!(set_tag(&mut tiles, 322, 4096) > 0 && set_tag(&mut tiles, 323, 4096) > 0, "the fixture's tile size");
        assert!(matches!(crate::probe_info(&tiles), Err(crate::RawError::Limit(_))), "its header is refused");
        let mut coded = dng.clone();
        let sof = coded.windows(2).position(|w| w == [0xff, 0xc3]).expect("the tile's lossless JPEG frame") + 5;
        coded[sof..sof + 2].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(crate::probe_info(&coded).is_ok(), "its header is not refused");
        for file in [&tiles, &coded] {
            let own = crate::decode(file).unwrap_err();
            assert!(matches!(own, crate::RawError::Limit(_)), "{own:?}");
        }
        let refused = |file: &[u8], cap| match crate::decode_within(file, cap) {
            Ok(_) => "decoded",
            Err(crate::WithinError::OverCap) => "over the cap",
            Err(crate::WithinError::Raw(crate::RawError::Limit(_))) => "its own limit",
            Err(crate::WithinError::Raw(_)) => "another error",
        };
        // (its one tile is 256 × 256, which a decode holds whole)
        let tile = 256 * 256;
        for cap in [usize::MAX, tile, samples - 1, 1] {
            let within = cap >= tile;
            assert_eq!(refused(&tiles, cap), "its own limit", "{cap}: a header no cap admits");
            // (the frame is read only once its samples are admitted)
            assert_eq!(refused(&coded, cap), if within { "its own limit" } else { "over the cap" }, "{cap}: a frame no cap admits");
            assert_eq!(refused(&dng, cap), if within { "decoded" } else { "over the cap" }, "{cap}: a good file");
        }
        // a header that reads no samples is never refused by the cap: it holds none
        assert_eq!(crate::probe_info_within(&dng, 1).unwrap(), crate::probe_info(&dng).unwrap());
    }

    // Illuminant A and D65 neutral multipliers of a Fujifilm GFX 100 RAF (its 0xf00c record), green = 1.
    const A: [f32; 3] = [1.1125828, 1.0, 2.7880795];
    const D65: [f32; 3] = [1.9437087, 1.0, 1.6357616];

    #[test]
    fn downsized_sony_arws_read_their_baked_balance_at_as_shot() {
        use lightcraft_color::cct::xy_to_temp_tint;

        for model in ["ILCE-7M4", "ILCE-7RM5", "ILCE-7CM2"] {
            let camera = crate::spectral::find(Some("SONY"), model).unwrap();
            let recorded = craft_raw::ColorData { balanced_with: Some([4.5, 2.0, 3.25]), ..Default::default() };
            let unit = Some([1.0; 3]);
            let color = image_color(recorded, RawFormat::Arw, 3, Some(model), unit);
            let white = crate::spectral::as_shot_white_through(camera, &color, unit).unwrap();
            let full_white = crate::spectral::as_shot_white_through(camera, &ColorData::default(), Some([2.25, 1.0, 1.625])).unwrap();
            let (kelvin, tint) = xy_to_temp_tint(white);
            let (full_kelvin, full_tint) = xy_to_temp_tint(full_white);
            assert!(
                (kelvin - full_kelvin).abs() < 0.01 && (tint - full_tint).abs() < 0.01,
                "{model}: {kelvin} K / {tint}, expected {full_kelvin} K / {full_tint}"
            );
        }
    }

    #[test]
    fn a_neutral_pair_keeps_its_kelvin_scale() {
        let pair = craft_raw::kelvin::KelvinPresets::from_neutral_pair(A, D65);
        assert!(pair.as_ref().is_some_and(|k| k.points().is_empty()), "craft-raw keeps a pair without points");
        let c = color(craft_raw::ColorData { kelvin_presets: pair, ..Default::default() });
        assert_eq!(c.kelvin_presets, crate::kelvin_presets::KelvinPresets::from_neutral_pair(A, D65));
        assert!(c.kelvin_presets.is_some());
    }

    /// A Panasonic/Leica RW2 records its whites for the 3200 K studio tungsten lamp and D55, not A and D65: those
    /// lights reach LightCraft's scale, so each white reads at its own light's temperature.
    #[test]
    fn a_two_light_rw2_pair_keeps_its_lights() {
        const TUNGSTEN_3200: [f64; 2] = [0.423_181_806_762_695_35, 0.399_077_685_165_656_9];
        const D55: [f64; 2] = [0.33242, 0.34743];
        let (warm, cool) = ([1.30, 1.0, 2.60], [2.05, 1.0, 1.55]);
        let presets = craft_raw::kelvin::KelvinPresets::from_neutral_lights([TUNGSTEN_3200, D55], warm, cool);
        assert_eq!(presets.as_ref().and_then(|k| k.neutral_lights()), Some([TUNGSTEN_3200, D55]));
        let c = color(craft_raw::ColorData { kelvin_presets: presets, ..Default::default() });
        let lights = [Xy::new(TUNGSTEN_3200[0], TUNGSTEN_3200[1]), Xy::new(D55[0], D55[1])];
        let k = c.kelvin_presets.expect("a two-light pair gives a Kelvin scale");
        assert_eq!(Some(&k), crate::kelvin_presets::KelvinPresets::from_neutral_lights(lights, [warm, cool]).as_ref());
        assert_ne!(Some(&k), crate::kelvin_presets::KelvinPresets::from_neutral_pair(warm, cool).as_ref());
        for (m, light) in [(warm, lights[0]), (cool, lights[1])] {
            let want = lightcraft_color::cct::xy_to_temp_tint(light).0;
            let (got, _) = k.temp_tint(m).expect("a recorded white reads back");
            assert!((got - want).abs() < 1.0, "{m:?} reads {got} K, its light is {want} K");
        }
    }

    #[test]
    fn listed_presets_keep_their_points() {
        let points = [(2500.0, [1.0, 1.0, 3.0]), (5000.0, [1.6, 1.0, 2.0]), (7500.0, [2.0, 1.0, 1.5])];
        let c = color(craft_raw::ColorData { kelvin_presets: craft_raw::kelvin::KelvinPresets::new(points), ..Default::default() });
        assert_eq!(c.kelvin_presets, crate::kelvin_presets::KelvinPresets::new(points));
        assert!(c.kelvin_presets.is_some());
    }

    use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value};

    /// A RW2 header: Panasonic IFD0 ISO 160 (tag 0x0017), an Exif IFD without ISOSpeedRatings, and optionally a
    /// JpgFromRaw (tag 0x002E) whose APP1 Exif states `preview_iso`.
    fn rw2(standard_iso: Option<u16>, preview_iso: Option<u16>) -> Vec<u8> {
        let mut exif = IfdBuilder::new();
        exif.set(t::EXPOSURE_TIME, Value::Rational(vec![(1, 100)]));
        if let Some(iso) = standard_iso {
            exif.set(t::ISO_SPEED, Value::Short(vec![iso]));
        }
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("Panasonic".into()));
        ifd0.set(t::MODEL, Value::Ascii("DMC-GF6".into()));
        ifd0.set(0x0017, Value::Short(vec![160]));
        if let Some(iso) = preview_iso {
            let mut inner_exif = IfdBuilder::new();
            inner_exif.set(t::ISO_SPEED, Value::Short(vec![iso]));
            let mut inner = IfdBuilder::new();
            inner.set_child(t::EXIF_IFD, inner_exif);
            let mut app1 = b"Exif\0\0".to_vec();
            app1.extend(TiffWriter::new(ByteOrder::Little, false).write(&[inner]).unwrap());
            let mut jpg = vec![0xff, 0xd8, 0xff, 0xe1];
            jpg.extend(((app1.len() + 2) as u16).to_be_bytes());
            jpg.extend(app1);
            jpg.extend([0xff, 0xda, 0, 2, 0xff, 0xd9]);
            ifd0.set(0x002e, Value::Undefined(jpg));
        }
        ifd0.set_child(t::EXIF_IFD, exif);
        let mut bytes = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();
        bytes[2] = b'U'; // IIU\0, the RW2 signature
        bytes
    }

    /// storytold/lightcraft#3508: a RW2's short Exif IFD has no ISO; the decoder's metadata takes it from the JpgFromRaw
    /// Exif, else the Panasonic IFD0 tag, while an ISO the raw's own Exif states keeps precedence.
    #[test]
    fn rw2_metadata_iso_falls_back_to_the_file_records() {
        let iso = |b: &[u8]| metadata(b, RawFormat::Rw2, &craft_raw::Camera::default(), (8, 8)).iso;
        assert_eq!(iso(&rw2(None, None)), Some(160));
        assert_eq!(iso(&rw2(None, Some(320))), Some(320));
        assert_eq!(iso(&rw2(Some(400), Some(320))), Some(400));
    }
}

#[cfg(test)]
mod sony_ycbcr_tests {
    use super::*;

    fn synthetic_sony_ycbcr_tiff(model: &str, with_7039: bool) -> Vec<u8> {
        use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value};
        let mut sub = IfdBuilder::new();
        sub.set(t::IMAGE_WIDTH, Value::Short(vec![4]));
        sub.set(t::IMAGE_LENGTH, Value::Short(vec![4]));
        sub.set(SONY_TONE_CURVE, Value::Short(vec![0; 4]));
        if with_7039 {
            sub.set(SONY_YCBCR_WB, Value::Rational(vec![(17_126_185, 10_000_000), (1, 1), (4_980_195, 10_000_000)]));
        }
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("SONY".into()));
        ifd0.set(t::MODEL, Value::Ascii(model.into()));
        let mut preview = IfdBuilder::new();
        preview.set(t::IMAGE_WIDTH, Value::Short(vec![8]));
        preview.set(t::IMAGE_LENGTH, Value::Short(vec![8]));
        preview.set(SONY_YCBCR_WB, Value::Short(vec![3, 1, 2]));
        ifd0.add_sub_ifd(preview);
        ifd0.add_sub_ifd(sub);
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    #[test]
    fn sony_ycbcr_reads_unapplied_wb_and_analog_balance() {
        let rx1rm3 = "DSC-RX1RM3";
        let full_wb = Some([2.2929688, 1.0, 1.8417969]);
        let tiff = synthetic_sony_ycbcr_tiff(rx1rm3, true);
        let raw = RawImage {
            format: RawFormat::Arw,
            width: 4,
            height: 4,
            cpp: 3,
            data: crate::RawData::U16(Vec::new()),
            cfa: None,
            bits: 14,
            black: Default::default(),
            white: vec![16895.0],
            active_area: Rect { x: 0, y: 0, width: 4, height: 4 },
            crop: Rect { x: 0, y: 0, width: 4, height: 4 },
            orientation: Orientation::Normal,
            color: color(craft_raw::ColorData { balanced_with: full_wb, ..Default::default() }),
            wb_multipliers: Some([1.0, 1.0, 1.0]),
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: Default::default(),
            metadata: Metadata { model: Some(rx1rm3.into()), ..Default::default() },
            lens_metadata: Default::default(),
        };
        let mut img = raw.clone();
        finish(&tiff, &mut img, full_wb);
        let wb = img.wb_multipliers.unwrap();
        assert!((wb[0] - 1.7126).abs() < 1e-3 && (wb[2] - 0.4980).abs() < 1e-3, "{wb:?}");
        let ab = img.color.analog_balance.unwrap();
        assert!((ab[0] - 1.3389).abs() < 1e-3 && (ab[2] - 3.6982).abs() < 1e-3, "{ab:?}");
        assert_eq!(img.color.balanced_with, None);

        // no usable 0x7039: the samples count as fully balanced, so the full gains are the analog balance
        let mut img = raw.clone();
        finish(&synthetic_sony_ycbcr_tiff(rx1rm3, false), &mut img, full_wb);
        assert_eq!(img.wb_multipliers, raw.wb_multipliers);
        let ab = img.color.analog_balance.unwrap();
        assert!((ab[0] - 2.2929688).abs() < 1e-6 && ab[1] == 1.0 && (ab[2] - 1.8417969).abs() < 1e-6, "{ab:?}");
        assert_eq!(img.color.balanced_with, None);

        for (model, cpp, with_7039, source_balance) in [("ILCE-7RM5", 3, true, full_wb), (rx1rm3, 1, true, full_wb), (rx1rm3, 3, true, None)] {
            let tiff = synthetic_sony_ycbcr_tiff(model, with_7039);
            let mut img = raw.clone();
            img.metadata.model = Some(model.into());
            img.cpp = cpp;
            let tags = craft_raw::ColorData { balanced_with: source_balance, ..Default::default() };
            img.color = image_color(tags, img.format, cpp, Some(model), img.wb_multipliers);
            let baked = img.color.analog_balance;
            finish(&tiff, &mut img, source_balance);
            assert_eq!(img.wb_multipliers, raw.wb_multipliers, "{model}, {cpp}, {with_7039}");
            assert_eq!(img.color.analog_balance, baked);
            assert_eq!(img.color.balanced_with, None);
        }
    }
}
