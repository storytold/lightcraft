use super::load::WbScaleOf;
use super::preview::embedded_preview_frame;
use super::{MediaKind, Meta, Orientation, ProbeInfo};

/// How a damaged file's preview-only reason starts: what [`lightcraft_raw::RawError::Corrupt`] displays, and what
/// [`preview_reason`] puts before a truncated TIFF structure.
const DAMAGED_PREFIX: &str = "corrupt raw data: ";

/// Messages that pinned `craft-libs` reports via [`lightcraft_raw::RawError::Corrupt`] for our own size/budget
/// limits or decoder layout assumptions rather than proof of damaged data. Leave them unclassified here until
/// `craft-libs` emits `RawError::Limit` or distinct error variants and LightCraft repins.
///
/// Sources in pinned `craft-libs` (`ef61dfc`):
/// - `crates/raw/src/tiffraw.rs:521`: lossy JPEG output-sample limit (also used for zero-sized frames)
/// - `crates/raw/src/tiffraw.rs:166`: nominal tile-grid padding limit
/// - `crates/raw/src/arw6.rs:85, :91`: ARW6 tile-layout assumptions
fn is_non_damage_corrupt(detail: &str) -> bool {
    let is_lossy_jpeg_limit = detail
        .strip_prefix("a lossy JPEG of ")
        .and_then(|rest| rest.strip_suffix(" output samples allowed"))
        .is_some_and(|rest| rest.contains(" would exceed the "));
    is_lossy_jpeg_limit
        || matches!(detail, "the tile grid is much larger than the image" | "ARW6: tiles overlap" | "ARW6: tiles do not cover the image")
}

/// Whether `reason` (a `Photo::preview_only`) says the file's raw data is damaged, rather than a variant we can't
/// decode. CR3 reasons start with "CR3 " and so are deliberately not counted: that decoder is verified on few
/// bodies, and the error may be ours. Some `RawError::Corrupt` messages are also excluded when they reflect our
/// own limits or decoder layout assumptions instead of damaged data.
pub fn preview_only_damaged(reason: &str) -> bool {
    reason.strip_prefix(DAMAGED_PREFIX).is_some_and(|detail| !is_non_damage_corrupt(detail))
}

/// What a reason says is wrong, without the internal [`DAMAGED_PREFIX`]; `reason` itself when it doesn't start with
/// one. That includes the `RawError::Corrupt` messages [`preview_only_damaged`] doesn't count as damage.
pub fn preview_only_damage(reason: &str) -> &str {
    reason.strip_prefix(DAMAGED_PREFIX).unwrap_or(reason)
}

/// The import or load error for a recognised raw that can be neither decoded nor shown from an embedded preview.
pub(super) fn no_preview_error(why: &str) -> String {
    if preview_only_damaged(why) {
        format!("damaged or incomplete raw ({}) without an embedded preview", preview_only_damage(why))
    } else {
        // (a reason that merely isn't classed as damage, like an excluded limit message, still carries the prefix)
        format!("unsupported raw ({}) without an embedded preview", preview_only_damage(why))
    }
}

pub(super) fn meta_of(m: &lightcraft_meta::Metadata) -> (Meta, Option<String>) {
    let exposure_time = m.exposure_time.filter(|t| t.is_finite() && *t > 0.0);
    let shutter = exposure_time.and_then(lightcraft_meta::format_exposure_time).unwrap_or_default();
    let mut camera = [m.make.clone().unwrap_or_default(), m.model.clone().unwrap_or_default()].join(" ").trim().to_string();
    let mut make = m.make.clone().unwrap_or_default();
    let mut lens_make = m.lens_make.clone().unwrap_or_default();
    // (a camera that writes no lens name, like Nikon's DSLRs, still says what range the lens covers)
    let mut lens = m.lens_model.clone().or_else(|| m.lens_spec.and_then(lightcraft_meta::lens_spec_name)).unwrap_or_default();
    // A file whose Model and LensModel hold the film camera and lens keeps the device they replaced in `lc:scan*`
    // (an empty one says the device had none): that is the photo's camera and lens, as the sidecar merge takes it.
    let film = &m.film;
    if film.scan_camera.is_some() || film.scan_make.is_some() {
        camera = film.scan_camera.clone().unwrap_or_default();
        make = film.scan_make.clone().unwrap_or_default();
    }
    if film.scan_lens.is_some() || film.scan_lens_make.is_some() {
        lens = film.scan_lens.clone().unwrap_or_default();
        lens_make = film.scan_lens_make.clone().unwrap_or_default();
    }
    let meta = Meta {
        camera,
        make,
        lens_make,
        lens,
        focal_mm: m.focal_length.map(|f| f as f32),
        aperture: m.f_number.map(|f| f as f32),
        shutter,
        exposure_time,
        iso: m.iso,
        flash: m.flash.map(|f| f.fired),
        exposure_bias: m.exposure_bias.map(|v| v as f32),
        serial_number: m.serial_number.clone().unwrap_or_default(),
        location: m.sublocation.clone().unwrap_or_default(),
        city: m.city.clone().unwrap_or_default(),
        state: m.state.clone().unwrap_or_default(),
        country: m.country.clone().unwrap_or_default(),
        // shortcut: craft-metadata reads no `Iptc4xmpCore:CountryCode` until storytold/craft-libs#10190
        // (`Metadata::country_code`) is pinned; the rev bump reads it here, maps it in `to_craft`
        // (crates/meta/src/convert.rs; that struct literal breaks on the bump) and flips `Meta::COUNTRY_CODE_IN_FILES`
        country_code: String::new(),
        alt_text: m.alt_text.clone().unwrap_or_default(),
        extended_description: m.extended_description.clone().unwrap_or_default(),
        gps: m.gps.as_ref().map(|g| (g.latitude, g.longitude)),
        title: m.title.clone().unwrap_or_default(),
        caption: m.caption.clone().unwrap_or_default(),
        copyright: m.copyright.clone().unwrap_or_default(),
        copyright_status: lightcraft_catalog::CopyrightStatus::from_marked(m.copyright_marked),
        usage_terms: m.usage_terms.clone().unwrap_or_default(),
        copyright_url: m.copyright_url.clone().unwrap_or_default(),
        creator: m.artist.clone().unwrap_or_default(),
        // what was shot on film is not in a file's Exif: the photographer records it
        film_stock: String::new(),
        film_camera: String::new(),
        film_lens: String::new(),
        // paths from `lr:hierarchicalSubject`, names from `dc:subject` that aren't their levels
        keywords: lightcraft_catalog::keywords::from_file(&m.keywords, &m.hierarchical_keywords),
        regions: m.regions.clone(),
        focus: m.focus.clone(),
        // The probe already parsed the MakerNote; Info must not reopen the file.
        fuji_recipe: m.fuji_recipe.clone(),
        fuji_recipe_known: true,
        fuji_recipe_recheck: false,
    };
    (meta, m.capture_time.as_ref().map(|d| d.to_iso()))
}

/// Lens corrections embedded in a raw's `OpcodeList3` (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`: a DNG's own, or the
/// raw reader's equivalent of the camera's correction, e.g. Panasonic / Leica RW2 distortion), re-expressed for the
/// default-cropped, EXIF-oriented image. These are the only "profile" corrections LightCraft applies.
pub fn embedded_lens(raw: &lightcraft_raw::RawInfo) -> Option<lightcraft_develop::EmbeddedLens> {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, EmbeddedWarp, EmbeddedWarpStage, WARP_STAGES};
    use lightcraft_geom::Point;
    use lightcraft_raw::Opcode;
    let (aw, ah) = (raw.active_area.width as f64, raw.active_area.height as f64);
    if aw < 2.0 || ah < 2.0 {
        return None;
    }
    let c = raw.crop.clipped(raw.active_area.width, raw.active_area.height);
    let (cx0, cy0, cw, ch) =
        if c.width == 0 || c.height == 0 { (0.0, 0.0, aw, ah) } else { (c.x as f64, c.y as f64, c.width as f64, c.height as f64) };
    let long = cw.max(ch);
    // opcode centres are relative to the (uncropped) active area, in pixel-index units
    let centre = |rel: [f64; 2]| -> (Point, f64) {
        let (px, py) = (rel[0] * (aw - 1.0), rel[1] * (ah - 1.0));
        let m = [(0.0, 0.0), (aw - 1.0, 0.0), (0.0, ah - 1.0), (aw - 1.0, ah - 1.0)]
            .iter()
            .map(|&(x, y)| (x - px).hypot(y - py))
            .fold(0.0, f64::max)
            .max(1e-9);
        (Point::new((px + 0.5 - cx0) / cw, (py + 0.5 - cy0) / ch), m / long)
    };
    let mut lens = EmbeddedLens::default();
    // opcodes in list order, minus the ones the DNG 1.6 skip rule drops (a WarpRectilinear that follows an optional
    // WarpRectilinear2)
    let ops: Vec<&Opcode> = lightcraft_raw::opcodes::applied_ops(&raw.opcodes.list3).collect();
    // A DNG with a WarpRectilinear2 keeps every warp opcode as a chain of stages (each warps the one before's output);
    // without one the first WarpRectilinear is the lens warp, as it always was.
    let chain = ops.iter().any(|op| matches!(op, Opcode::WarpRectilinear2 { .. }));
    let mut stages = Vec::new();
    for op in ops {
        match op {
            Opcode::WarpRectilinear2 { planes, center, reciprocal, .. } if !planes.is_empty() => {
                let (center, radius) = centre(*center);
                let p = |i: usize| planes[i.min(planes.len() - 1)];
                stages.push(EmbeddedWarpStage { planes: [p(0), p(1), p(2)], center, radius, reciprocal: *reciprocal });
            }
            Opcode::WarpRectilinear { planes, center } if chain && !planes.is_empty() => {
                // WarpRectilinear is the even-power case: kr0 + kr1 r² + kr2 r⁴ + kr3 r⁶, no radius limit
                let (center, radius) = centre(*center);
                let p = |i: usize| {
                    let k = planes[i.min(planes.len() - 1)];
                    let mut s = [0.0; lightcraft_raw::opcodes::WR2_LEN];
                    s[0] = k[0];
                    s[2] = k[1];
                    s[4] = k[2];
                    s[6] = k[3];
                    s[15] = k[4];
                    s[16] = k[5];
                    s[18] = 1e6;
                    s
                };
                stages.push(EmbeddedWarpStage { planes: [p(0), p(1), p(2)], center, radius, reciprocal: false });
            }
            Opcode::WarpRectilinear { planes, center } if !chain && !planes.is_empty() && lens.warp.is_none() => {
                let (center, radius) = centre(*center);
                let p = |i: usize| planes[i.min(planes.len() - 1)];
                lens.warp = Some(EmbeddedWarp { planes: [p(0), p(1), p(2)], center, radius });
            }
            Opcode::FixVignetteRadial { k, center } if lens.vignette.is_none() => {
                let (center, radius) = centre(*center);
                lens.vignette = Some(EmbeddedVignette { k: (*k).into(), center, radius });
            }
            _ => {}
        }
    }
    // (more stages than a lens keeps: the first ones; real files carry two)
    for (slot, st) in lens.stages.iter_mut().zip(stages.into_iter().take(WARP_STAGES)) {
        *slot = Some(st);
    }
    if lens.warp.is_none() && lens.vignette.is_none() && !lens.has_stages() {
        return None;
    }
    Some(lightcraft_pipeline::optics::reorient_lens(&lens, raw.orientation, cw, ch))
}

/// Apple ProRAW carrying its local tone map: a DNG whose EXIF `Make` is Apple, with a
/// `ProfileToneCurve` (made to follow the map) and a `ProfileGainTableMap`. Import turns Camera
/// local tone mapping on for it; other DNGs with a map keep it off, since rendering the map runs
/// the scene-linear stage on the CPU and only ProRAW was measured to need it.
fn proraw_local_tone(raw: &lightcraft_raw::RawInfo) -> bool {
    let p = &raw.color.profile;
    raw.format == lightcraft_raw::RawFormat::Dng
        && p.gain_table_map.is_some()
        && p.tone_curve.is_some()
        && raw.metadata.make.as_deref().is_some_and(|m| m.trim().eq_ignore_ascii_case("apple"))
}

fn xmp_has_rating(x: &str) -> bool {
    lightcraft_meta::parse_xmp(x).ok().and_then(|d| d.metadata.rating).is_some()
}

/// The XMP packet import takes from a whole file's bytes, also what Read Metadata from File takes when the photo has no
/// sidecar: the embedded packet, else one written from the file's Exif when that states a rating.
pub(crate) fn embedded_packet(bytes: &[u8]) -> Option<String> {
    embedded_or_exif_xmp(bytes, &lightcraft_meta::extract(bytes))
}

fn embedded_or_exif_xmp(bytes: &[u8], m: &lightcraft_meta::Metadata) -> Option<String> {
    match lightcraft_meta::embedded(bytes).xmp {
        Some(x) if !xmp_has_rating(&x) && m.rating.is_some() => {
            let fresh = lightcraft_meta::write_xmp(m, None);
            lightcraft_meta::merge_xmp(&x, &fresh, lightcraft_meta::MergeRules { owned_if_present: &["xmp:Rating"], ..Default::default() })
                .ok()
                .or(Some(x))
        }
        Some(x) => Some(x),
        None => m.rating.map(|_| lightcraft_meta::write_xmp(m, None)),
    }
}

pub(super) fn ext_upper(name: &str) -> String {
    std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default()
}

/// Probe a file's bytes: kind, dimensions (oriented), metadata. No pixel data is decompressed:
/// raws are described from their headers ([`lightcraft_raw::probe_info`]), other images too
/// ([`lightcraft_codecs::read_header`], which refuses truncated files but can't see damage inside
/// compressed data that is all there: such a file imports and shows as unreadable when rendered).
pub fn probe_bytes(name: &str, bytes: &[u8]) -> Result<ProbeInfo, String> {
    let hash = lightcraft_preview::hash_bytes(bytes).to_string();
    describe(name, bytes, raw_probe(bytes), Some(hash))
}

/// What [`lightcraft_raw::probe_info`] says about a raw file (`None`: not a raw).
pub(super) type RawProbe = Option<(lightcraft_raw::RawFormat, lightcraft_raw::Result<lightcraft_raw::RawInfo>)>;

pub(super) fn raw_probe(bytes: &[u8]) -> RawProbe {
    lightcraft_raw::probe(bytes).map(|format| (format, lightcraft_raw::probe_info(bytes)))
}

/// Describe the bytes, with a hash only when the caller read the whole file.
pub(super) fn describe(name: &str, bytes: &[u8], raw: RawProbe, content_hash: Option<String>) -> Result<ProbeInfo, String> {
    let m = lightcraft_meta::extract(bytes);
    let (meta, captured) = meta_of(&m);
    let xmp = embedded_or_exif_xmp(bytes, &m);
    if let Some((detected, raw)) = raw {
        // ORF decoder and legacy-preview identities must follow the container even after a rename.
        let extension = ext_upper(name);
        let format = if detected == lightcraft_raw::RawFormat::Orf || extension == "ORF" || extension.is_empty() {
            format!("{detected:?}").to_ascii_uppercase()
        } else {
            extension
        };
        let raw = match raw.map_err(|e| preview_reason(bytes, e)) {
            Ok(r) => r,
            Err(Ok(why)) => {
                // a raw variant we can't decode yet: describe it from its embedded preview
                let (w, h, orientation) = embedded_preview_frame(bytes).ok_or_else(|| no_preview_error(&why))?;
                return Ok(ProbeInfo {
                    width: w,
                    height: h,
                    format,
                    kind: MediaKind::Raw,
                    file_size: bytes.len() as u64,
                    captured,
                    meta,
                    focal_length_35mm: m.focal_length_35mm,
                    as_shot_wb: None,
                    content_hash,
                    xmp,
                    orientation: m.orientation,
                    stated_orientation: lightcraft_meta::exif_orientation(bytes),
                    preview_only: Some(why),
                    frame_orientation: Some(orientation),
                    ..Default::default()
                });
            }
            Err(Err(e)) => return Err(e),
        };
        // what the Exif reader can't see, the decoder may have read from the raw's own records (a CRW keeps make,
        // model and capture time in CIFF records, no Exif): it fills the gaps, so the catalog knows the camera
        let (meta, captured) = {
            let mut m = m.clone();
            m.fill_missing(&raw.metadata);
            meta_of(&m)
        };
        let (w, h) = raw.developed_size();
        let (mut w, mut h) = (w.max(1) as u32, h.max(1) as u32);
        if raw.orientation.swaps_axes() {
            std::mem::swap(&mut w, &mut h);
        }
        let generated_dng = detected == lightcraft_raw::RawFormat::Dng && m.software.as_deref().is_some_and(|s| s.trim().starts_with("LightCraft"));
        let scale = WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata);
        let as_shot_wb = Some(scale.as_shot(lightcraft_raw::color::as_shot_white_xy_of(&raw)));
        let embedded_lens = crate::lens_profiles::for_raw(&raw, || m.clone());
        return Ok(ProbeInfo {
            embedded_lens,
            proraw_local_tone: proraw_local_tone(&raw),
            camera_detail: xmp.as_deref().and_then(crate::camera_detail::from_xmp),
            width: w,
            height: h,
            format,
            kind: MediaKind::Raw,
            file_size: bytes.len() as u64,
            captured,
            file_modified: None,
            file_modified_stamp: None,
            locked: false,
            sparse_header: false,
            meta,
            focal_length_35mm: m.focal_length_35mm,
            as_shot_wb,
            content_hash,
            xmp,
            orientation: Some(raw.orientation),
            stated_orientation: Some(raw.orientation),
            preview_only: None,
            duration: None,
            frame_orientation: Some(raw.orientation),
            generated_dng,
            panorama: (detected == lightcraft_raw::RawFormat::Dng).then_some(m.merged_panorama),
        });
    }
    let fmt = lightcraft_codecs::sniff(bytes);
    if fmt.as_ref().is_some_and(|f| f.is_video()) || (fmt.is_none() && lightcraft_meta::probe_video(bytes).is_some()) {
        let v = lightcraft_meta::probe_video(bytes).ok_or("unreadable video: no movie header or video track")?;
        let (mut w, mut h) = (v.width, v.height);
        if let Some(o) = v.orientation
            && o.swaps_axes()
        {
            std::mem::swap(&mut w, &mut h);
        }
        // The container tags fill what the XMP (if any) left empty; user-authored XMP still wins.
        let mut md = m;
        md.fill_missing(&v.metadata);
        let (meta, v_captured) = meta_of(&md);
        let captured = v_captured.or(v.captured).or(captured);
        let format = match ext_upper(name).as_str() {
            "MP4" | "MOV" | "M4V" => ext_upper(name),
            _ => fmt.map(|f| format!("{f:?}").to_uppercase()).unwrap_or_else(|| "MP4".to_string()),
        };
        return Ok(ProbeInfo {
            width: w,
            height: h,
            format,
            kind: MediaKind::Video,
            file_size: bytes.len() as u64,
            captured,
            file_modified: None,
            meta,
            focal_length_35mm: md.focal_length_35mm,
            as_shot_wb: None,
            content_hash,
            embedded_lens: None,
            xmp: lightcraft_meta::embedded(bytes).xmp,
            orientation: v.orientation,
            preview_only: None,
            duration: v.duration,
            proraw_local_tone: false,
            stated_orientation: None,
            frame_orientation: v.orientation,
            file_modified_stamp: None,
            locked: false,
            sparse_header: false,
            camera_detail: None,
            generated_dng: false,
            panorama: None,
        });
    }
    let fmt = fmt.ok_or("unrecognized file format")?;
    if let Some(why) = fmt.not_decodable() {
        // e.g. "Heif files can't be opened: HEIC/HEIF support isn't included in this build of LightCraft"
        return Err(format!("{fmt:?} files can't be opened: {why}"));
    }
    // headers only (issue #367: decoding the pixels was nearly all of an import's CPU time)
    let header = lightcraft_codecs::read_header(bytes).map_err(|e| e.to_string())?;
    let o = Orientation::from_exif(header.orientation);
    let (mut w, mut h) = (header.width, header.height);
    if o.swaps_axes() {
        std::mem::swap(&mut w, &mut h);
    }
    // regions another app drew on the photo as stored: `extract` could only tell by the size the metadata states, which
    // can be missing or wrong; the header's is the size as stored, so the boxes as written are turned by it (#2674)
    let mut meta = meta;
    if o.swaps_axes()
        && !meta.regions.is_empty()
        && let Some(xmp) = lightcraft_meta::embedded(bytes).xmp.and_then(|x| lightcraft_meta::parse_xmp(&x).ok())
        && let Some(drawn_on) = xmp.regions_drawn_on()
        && !xmp.metadata.regions.is_empty()
    {
        meta.regions = xmp.metadata.regions;
        lightcraft_meta::upright_regions(
            &mut meta.regions,
            lightcraft_meta::RegionFrame::Detect,
            Some(drawn_on),
            o,
            Some((header.width, header.height)),
        );
    }
    let format = match ext_upper(name).as_str() {
        "JPG" | "JPEG" => "JPEG".to_string(),
        // Every extension `Photo::is_video` recognizes takes the sniffed format: a JPEG merely
        // named .avi is an image, not a video.
        "" | "ORF" | "CR3" | "MP4" | "MOV" | "M4V" | "AVI" | "MTS" | "M2TS" | "3GP" | "MKV" | "WEBM" | "WMV" | "MPG" | "MPEG" => {
            format!("{fmt:?}").to_uppercase()
        }
        e => e.to_string(),
    };
    Ok(ProbeInfo {
        width: w,
        height: h,
        format,
        kind: MediaKind::Image,
        file_size: bytes.len() as u64,
        captured,
        file_modified: None,
        file_modified_stamp: None,
        locked: false,
        sparse_header: false,
        meta,
        focal_length_35mm: m.focal_length_35mm,
        as_shot_wb: None,
        content_hash,
        embedded_lens: None,
        proraw_local_tone: false,
        camera_detail: None,
        xmp,
        orientation: m.orientation,
        stated_orientation: lightcraft_meta::exif_orientation(bytes),
        preview_only: None,
        duration: None,
        frame_orientation: Some(o),
        generated_dng: false,
        panorama: None,
    })
}

/// Why a raw shows its embedded preview, as far as a sample file of it could help a later version decode
/// it (`Photo::preview_only` holds the reason [`preview_reason`] wrote; see [`preview_only_cause`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewOnlyCause {
    /// A raw variant the decoder doesn't handle yet: a sample of it helps.
    Variant,
    /// A codec LightCraft has no licence to decode: a sample doesn't help.
    Licensed,
    /// The file's raw data is damaged ([`preview_only_damaged`]): a sample of it doesn't help.
    Damaged,
    /// The decoder failed on what is most likely damage it doesn't call so (an invalid structure, a CR3 file's
    /// corrupt data) or on a size limit, as [`preview_reason`] decided: explained as a variant, but a sample of it
    /// doesn't help.
    Unreadable,
}

/// Where a sample of a raw variant LightCraft can't decode yet can be submitted.
pub const RAW_SAMPLE_URL: &str = "https://raw.pixls.us/";

/// What to know before submitting a sample at [`RAW_SAMPLE_URL`]: the English text the app's preview-only notice
/// translates and automation results give.
pub const RAW_SAMPLE_GUIDANCE: &str = "To help a later version decode raws from this camera, you can submit a sample file at raw.pixls.us. The site publishes every file, with its metadata, under CC0 for anyone to use, so only send your own test shots that you don't mind sharing.";

/// How the decoder's reason starts for each codec it refuses for licensing, not for want of a sample (no
/// structured flag records this).
const LICENSED_CODECS: &[&str] = &["Nikon High Efficiency NEF ("];

/// How [`preview_reason`] starts the reason of a raw whose decoder hit a size limit.
const LIMIT_PREFIX: &str = "limit exceeded: ";

/// How [`preview_reason`] starts the reason of a raw whose structure is invalid.
const INVALID_PREFIX: &str = "invalid TIFF structure: ";

/// How the reason of a raw that is most likely damaged or over a size limit starts, after a CR3 reason's "CR3 ":
/// what [`preview_reason`] writes for those error kinds, then what earlier versions wrote for them.
const UNREADABLE_PREFIXES: &[&str] = &[
    DAMAGED_PREFIX,
    LIMIT_PREFIX,
    INVALID_PREFIX,
    "data truncated at offset ",
    "resource limit exceeded: ",
    "missing required tag ",
    "not a TIFF stream",
    "not a recognised raw file",
];

/// Why a raw with this `Photo::preview_only` reason shows its embedded preview.
pub fn preview_only_cause(reason: &str) -> PreviewOnlyCause {
    if LICENSED_CODECS.iter().any(|c| reason.starts_with(c)) {
        PreviewOnlyCause::Licensed
    } else if preview_only_damaged(reason) {
        PreviewOnlyCause::Damaged
    } else if UNREADABLE_PREFIXES.iter().any(|p| reason.strip_prefix("CR3 ").unwrap_or(reason).starts_with(p)) {
        PreviewOnlyCause::Unreadable
    } else {
        PreviewOnlyCause::Variant
    }
}

/// Whether submitting a sample of a preview-only raw ([`RAW_SAMPLE_URL`]) could help a later version decode it:
/// an unsupported variant. Never a damaged or unreadable file, nor a codec refused for licensing. Whether its
/// original is there to send is a separate question ([`raw_sample_original_found`]).
pub fn raw_sample_wanted(reason: &str) -> bool {
    match preview_only_cause(reason) {
        PreviewOnlyCause::Variant => true,
        PreviewOnlyCause::Licensed | PreviewOnlyCause::Damaged | PreviewOnlyCause::Unreadable => false,
    }
}

/// Is the original at `source` known to be there, asked without blocking ([`Availability::known`])? `None` while
/// nobody knows: the first check of a sleeping share, or a session that checks no file where nothing may wait (a
/// headless or CLI session during a query). A demo photo is always there.
///
/// [`Availability::known`]: crate::availability::Availability::known
pub fn raw_sample_original_found(source: &lightcraft_catalog::Source, availability: &crate::availability::Availability) -> Option<bool> {
    match source {
        lightcraft_catalog::Source::File { path } => availability.known(path),
        lightcraft_catalog::Source::Demo { .. } => Some(true),
    }
}

/// Whether the preview-only notice offers submitting a sample of the raw at `source`, which shows its embedded
/// preview for `reason`: [`raw_sample_wanted`], and its original found ([`raw_sample_original_found`] is
/// `Some(true)`). Eligibility comes first, so an ineligible file is never asked about.
pub fn raw_sample_offered(reason: &str, source: &lightcraft_catalog::Source, availability: &crate::availability::Availability) -> bool {
    raw_sample_wanted(reason) && raw_sample_original_found(source, availability) == Some(true)
}

/// Why a raw that failed to decode should show its embedded preview instead (`Ok`), or the error
/// to report (`Err`). Variants we can't decode yet always fall back. So does any CR3 error: the CRX
/// decoder is verified on few bodies, and every CR3 opened from its embedded JPEG before it existed.
/// So does any other failure of a recognised raw (damaged or oversized raw data, unreadable TIFF
/// structure): its preview may still be intact. Only a file that is not a raw reports an error.
///
/// Each error kind is classified here, while it is still typed: only an unsupported variant keeps the decoder's own
/// words, which [`preview_only_cause`] reads as one a sample helps; anything else is most likely damage or a size
/// limit, and its reason starts with one of [`UNREADABLE_PREFIXES`].
pub(super) fn preview_reason(bytes: &[u8], e: lightcraft_raw::RawError) -> Result<String, String> {
    use lightcraft_raw::{RawError, TiffError};
    let cr3 = lightcraft_raw::probe(bytes) == Some(lightcraft_raw::RawFormat::Cr3);
    let reason = match e {
        RawError::Unsupported(why) => return Ok(why),
        RawError::NotRaw if !cr3 => return Err(RawError::NotRaw.to_string()),
        // a file that probes as CR3 but that its decoder doesn't take for a raw contradicts itself
        e @ (RawError::NotRaw | RawError::Tiff(TiffError::Truncated(_))) => format!("{DAMAGED_PREFIX}{e}"),
        RawError::Corrupt(why) => format!("{DAMAGED_PREFIX}{why}"),
        RawError::Limit(what) | RawError::Tiff(TiffError::Limit(what)) => format!("{LIMIT_PREFIX}{what}"),
        RawError::Tiff(TiffError::Invalid(why)) => format!("{INVALID_PREFIX}{why}"),
        RawError::Tiff(e @ (TiffError::MissingTag(_) | TiffError::NotTiff)) => format!("{INVALID_PREFIX}{e}"),
    };
    Ok(if cr3 { format!("CR3 {reason}") } else { reason })
}
