use super::load::WbScaleOf;
use super::preview::embedded_preview_size;
use super::{MediaKind, Meta, Orientation, ProbeInfo};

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
        // (the import keeps `ProbeInfo::upright_by`)
        file_orientation: None,
        regions_before_edit: None,
        regions_in_sidecar: false,
        regions_moved: Vec::new(),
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

fn ext_upper(name: &str) -> String {
    std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default()
}

/// The orientation a file's size is made upright by on import ([`ProbeInfo::upright_by`]) and nothing else: a raw's
/// from its decoder, an image's from its header's Exif (what [`probe_bytes`] turns them by). `None` where the import
/// has none: a raw described from its embedded preview, or a file it can't read. No hashing, no metadata.
pub fn upright_by(bytes: &[u8]) -> Option<Orientation> {
    orientations(bytes).kept
}

/// A file's orientations, from its bytes, by the import's rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Orientations {
    /// What the catalog keeps as the file's orientation: [`upright_by`].
    pub kept: Option<Orientation>,
    /// What the import reads the file's face boxes by: `kept`, else (a raw described from its embedded preview) the
    /// orientation its metadata states ([`ProbeInfo::orientation`]). Not kept: it isn't what the size was turned by.
    pub read_by: Option<Orientation>,
}

/// [`Orientations`] of a file's bytes. Like [`upright_by`], no hashing; the metadata is read only for a raw the decoder
/// can't describe.
pub fn orientations(bytes: &[u8]) -> Orientations {
    if lightcraft_raw::probe(bytes).is_some() {
        return match lightcraft_raw::probe_info(bytes) {
            Ok(raw) => Orientations { kept: Some(raw.orientation), read_by: Some(raw.orientation) },
            Err(_) => Orientations { kept: None, read_by: lightcraft_meta::extract(bytes).orientation },
        };
    }
    let Some(fmt) = lightcraft_codecs::sniff(bytes) else { return Orientations::default() };
    if fmt.not_decodable().is_some() {
        return Orientations::default();
    }
    let kept = lightcraft_codecs::read_header(bytes).ok().map(|h| Orientation::from_exif(h.orientation));
    Orientations { kept, read_by: kept }
}

/// [`Orientations`] of the file at `path` (none when it can't be read or is over `max` bytes), reading no more of it
/// than its orientation needs. A raw, and a file of at most [`ORIENTATION_HEAD`] bytes, is read whole (within `max`)
/// and given [`orientations`]. Any other image is read where its header reader finds the orientation
/// ([`lightcraft_codecs::orientation::header_orientation`]: a few reads, however large the file), and whole only where
/// that can't tell.
pub fn orientations_of_file(path: &str, max: u64) -> Orientations {
    orientations_read(path, max).unwrap_or_default()
}

/// How much of a file [`orientations_of_file`] reads first: enough to tell a raw (as upstream's sync did) and to
/// take a small file whole.
pub const ORIENTATION_HEAD: u64 = 1 << 20;

fn orientations_read(path: &str, max: u64) -> Option<Orientations> {
    use std::io::{Read, Seek};
    let mut file = crate::read_file::open_for_read(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let len = meta.len();
    let mut head = Vec::new();
    (&mut file).take(ORIENTATION_HEAD.min(len)).read_to_end(&mut head).ok()?;
    if head.len() as u64 >= len {
        return Some(orientations(&head));
    }
    let whole = |mut file: std::fs::File| -> Option<Orientations> {
        file.rewind().ok()?;
        crate::read_file::read_open(file, max).ok().map(|bytes| orientations(&bytes))
    };
    // a raw's orientation is its decoder's, which needs the file
    if lightcraft_raw::probe(&head).is_some() {
        return whole(file);
    }
    let format = lightcraft_codecs::sniff(&head)?;
    if format.not_decodable().is_some() {
        return None;
    }
    match lightcraft_codecs::orientation::header_orientation(&mut file, len, format) {
        Ok(Some(o)) => {
            let o = Some(Orientation::from_exif(o));
            Some(Orientations { kept: o, read_by: o })
        }
        Ok(None) => whole(file),
        Err(_) => None,
    }
}

/// Probe a file's bytes: kind, dimensions (oriented), metadata. No pixel data is decompressed:
/// raws are described from their headers ([`lightcraft_raw::probe_info`]), other images too
/// ([`lightcraft_codecs::read_header`], which refuses truncated files but can't see damage inside
/// compressed data that is all there: such a file imports and shows as unreadable when rendered).
pub fn probe_bytes(name: &str, bytes: &[u8]) -> Result<ProbeInfo, String> {
    let content_hash = Some(lightcraft_preview::hash_bytes(bytes).to_string());
    let m = lightcraft_meta::extract(bytes);
    let (meta, captured) = meta_of(&m);
    let xmp = embedded_or_exif_xmp(bytes, &m);
    if let Some(detected) = lightcraft_raw::probe(bytes) {
        // ORF decoder and legacy-preview identities must follow the container even after a rename.
        let extension = ext_upper(name);
        let format = if detected == lightcraft_raw::RawFormat::Orf || extension == "ORF" || extension.is_empty() {
            format!("{detected:?}").to_ascii_uppercase()
        } else {
            extension
        };
        let raw = match lightcraft_raw::probe_info(bytes).map_err(|e| preview_reason(bytes, e)) {
            Ok(r) => r,
            Err(Ok(why)) => {
                // a raw variant we can't decode yet: describe it from its embedded preview
                let (w, h) = embedded_preview_size(bytes).ok_or(format!("unsupported raw ({why}) without an embedded preview"))?;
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
            meta,
            focal_length_35mm: m.focal_length_35mm,
            as_shot_wb,
            content_hash,
            xmp,
            orientation: Some(raw.orientation),
            upright_by: Some(raw.orientation),
            stated_orientation: Some(raw.orientation),
            preview_only: None,
            generated_dng,
        });
    }
    let fmt = lightcraft_codecs::sniff(bytes).ok_or("unrecognized file format")?;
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
        "" | "ORF" | "CR3" => format!("{fmt:?}").to_uppercase(),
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
        meta,
        focal_length_35mm: m.focal_length_35mm,
        as_shot_wb: None,
        content_hash,
        embedded_lens: None,
        proraw_local_tone: false,
        camera_detail: None,
        xmp,
        orientation: m.orientation,
        // the header's: what the size was turned by, and what the decoder shows
        upright_by: Some(o),
        stated_orientation: lightcraft_meta::exif_orientation(bytes),
        preview_only: None,
        generated_dng: false,
    })
}

/// Why a raw that failed to decode should show its embedded preview instead (`Ok`), or the error
/// to report (`Err`). Variants we can't decode yet always fall back. So does any CR3 error: the CRX
/// decoder is verified on few bodies, and every CR3 opened from its embedded JPEG before it existed.
/// So does any other failure of a recognised raw (damaged or oversized raw data, unreadable TIFF
/// structure): its preview may still be intact. Only a file that is not a raw reports an error.
pub(super) fn preview_reason(bytes: &[u8], e: lightcraft_raw::RawError) -> Result<String, String> {
    use lightcraft_raw::RawError;
    match e {
        RawError::Unsupported(why) => Ok(why),
        e if lightcraft_raw::probe(bytes) == Some(lightcraft_raw::RawFormat::Cr3) => Ok(format!("CR3 {e}")),
        RawError::NotRaw => Err(RawError::NotRaw.to_string()),
        e => Ok(e.to_string()),
    }
}
