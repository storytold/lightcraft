//! A merge planned against its memory before any photo is decoded (issue #3708: the photos used
//! to be decoded first, and that could run out of memory before the merge was sized or refused).
//!
//! The plan works from each photo's size and file size ([`PhotoSize`]: the catalog's, else the
//! file's header) and follows the merge's phases in the order they run, with the bytes a pixel
//! each holds (see the constants): the decode (photos one at a time, each beside the frames
//! decoded before it; a preview's several at once when they fit), an HDR's merge (for an HDR
//! panorama, every bracket aligned, then each merged beside the others) and the stitch
//! ([`super::fit_with_floor`], which also sizes the panorama after decoding, from the real
//! frames and canvas). Just before each photo is decoded its header is read
//! again and the plan checked with it ([`holds`]).

use super::{Memory, MergeKind, PANO_BLEND_BYTES, PANO_TILE_BYTES, PREVIEW_EDGE, fit_with_floor, mb, panorama_floor};

/// Bytes per pixel of a decoded photo held as a frame (32-bit float RGB).
pub(crate) const FRAME_BYTES: f64 = 12.0;
/// What decoding a photo holds per pixel beside its frame while it decodes (photos are decoded at
/// full size, then made smaller): a raw's samples and normalised samples (2 + 4 bytes for a mosaic,
/// up to 12 + 12 for a 3-sample float DNG), or the copy its crop or turn makes (12). The file's
/// bytes come on top ([`PhotoSize::bytes`]), and a raw whose sensor has many more samples than its
/// picture has pixels holds [`SAMPLE_BYTES`] of each instead when that is more.
const DECODE_BYTES: f64 = 24.0;
/// What a raw holds per sensor sample while it decodes: the sample and its normalised copy (at most
/// a 4-byte float each).
const SAMPLE_BYTES: f64 = 8.0;
/// What making a decoded photo smaller holds per pixel of the full-size photo (the resampler's
/// intermediate), when it is made smaller.
const RESAMPLE_BYTES: f64 = 12.0;
/// One saturation map per frame is kept through output. Calculating it uses a second map.
const MAP_BYTES: f64 = 4.0;
/// Which of an aligned frame's pixels are valid (a `bool` a pixel), kept from its alignment until
/// its bracket is merged.
const VALID_BYTES: f64 = 1.0;
/// The longest edge of deghosting's reduced frames and maps.
const DEGHOST_EDGE: f64 = 2048.0;
/// A deghosted merge's overlay, per pixel of its result: a full-size float map
/// (`lightcraft_merge::HdrResult::ghost`), made while the merge still holds its frames.
const GHOST_BYTES: f64 = 4.0;

/// The smallest long edge [`plan_memory`] decodes a panorama's photos to (a preview's frames, whose
/// features are still found); a merge that doesn't fit with them is refused.
pub(crate) const MIN_PLANNED_EDGE: usize = PREVIEW_EDGE;

/// A photo's size, known before it is decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhotoSize {
    pub width: u32,
    pub height: u32,
    /// The file's bytes (held while it decodes).
    pub bytes: u64,
    /// The samples its decode reads: a raw's sensor (masked borders and every sample of a pixel
    /// included), else its pixels. The catalog doesn't keep a raw's: its pixels until the header
    /// is read just before the decode.
    pub samples: u64,
    /// The pixels of a raw's active area (its sensor without the masked borders): a decode may
    /// demosaic all of them, however small its default crop ([`PhotoSize::whole`]). Its pixels for
    /// anything else, and until the header is read for a raw the catalog has.
    pub active: u64,
    /// A full-size decode demosaics the whole active area, then crops it: every raw's does
    /// (`lightcraft_raw::RawImage::develop`). A preview's decode always does.
    pub whole: bool,
}

impl PhotoSize {
    /// `None` for a size the catalog doesn't know (a pixel or less, or no file size).
    pub fn new(width: u32, height: u32, bytes: u64) -> Option<PhotoSize> {
        let px = u64::from(width) * u64::from(height);
        (px > 1 && bytes > 0).then_some(PhotoSize { width, height, bytes, samples: px, active: px, whole: false })
    }

    /// From the file's header, as an import reads it, without decoding pixels: `None` when it
    /// can't be read, or the format has no header reader (its "header" would be a decode).
    pub(crate) fn from_header(bytes: &[u8]) -> Option<PhotoSize> {
        let file = bytes.len() as u64;
        if lightcraft_raw::probe(bytes).is_some() {
            // the geometry alone: an ERF's or MEF's import probe decodes its samples for a white balance
            return PhotoSize::of_raw(&lightcraft_raw::probe_geometry(bytes).ok()?, file);
        }
        PhotoSize::of_image(bytes)
    }

    /// [`PhotoSize::from_header`] of `bytes` read as an image, also when they are a raw's (a raw read as the TIFF it is,
    /// or the JPEG it keeps as its preview): the picture its image decoder decodes.
    pub(crate) fn of_image(bytes: &[u8]) -> Option<PhotoSize> {
        use lightcraft_codecs::Format;
        let file = bytes.len() as u64;
        match lightcraft_codecs::sniff(bytes)? {
            Format::Jpeg
            | Format::Png
            | Format::Tiff
            | Format::WebP
            | Format::Psd
            | Format::Heif
            | Format::Gif
            | Format::Bmp
            | Format::Jxl
            | Format::Avif => {}
            _ => return None,
        }
        let (w, h) = lightcraft_codecs::read_size(bytes).ok()?;
        PhotoSize::new(w, h, file)
    }

    /// A raw's, from its header (`file`: the file's bytes).
    pub(crate) fn of_raw(info: &lightcraft_raw::RawInfo, file: u64) -> Option<PhotoSize> {
        let (w, h) = info.developed_size();
        let size = PhotoSize::new(u32::try_from(w).ok()?, u32::try_from(h).ok()?, file)?;
        let sensor = (info.width as u64).saturating_mul(info.height as u64).saturating_mul(info.cpp.max(1) as u64);
        let active = (info.active_area.width as u64).saturating_mul(info.active_area.height as u64);
        // the whole active area: a merge plans with this (a Bayer raw developed whole with AHD demosaics its default
        // crop alone, beside a float copy of the area, so a plan may count more than that raw holds); the decode's
        // floor takes that window into account (`crate::memory::admission`)
        Some(PhotoSize { samples: size.samples.max(sensor), active: size.active.max(active), whole: true, ..size })
    }

    fn px(self) -> f64 {
        f64::from(self.width) * f64::from(self.height)
    }

    fn long(self) -> usize {
        self.width.max(self.height) as usize
    }

    fn reduced(self, edge: Option<usize>) -> bool {
        edge.is_some_and(|e| e < self.long())
    }

    /// The pixels of its frame decoded at most `edge` px on the long side (rounded as the
    /// resampler, `lightcraft_raster::resample::fit`, rounds them).
    pub(crate) fn decoded(self, edge: Option<usize>) -> f64 {
        let Some(e) = edge.filter(|_| self.reduced(edge)) else { return self.px() };
        let s = e as f64 / self.long() as f64;
        let side = |v: u32| (f64::from(v) * s).round().max(1.0);
        side(self.width) * side(self.height)
    }

    /// The bytes it holds at the peak of its decode, its frame included (`preview`: a preview's
    /// decode, which demosaics a raw's whole active area). Every format is counted at full size,
    /// a JPEG's included: its decode (`lightcraft_codecs::decode` with a box) is a full decode,
    /// resampled afterwards, so a preview's frame size doesn't lower the peak.
    pub(crate) fn decoding(self, edge: Option<usize>, preview: bool) -> f64 {
        let resample = if self.reduced(edge) { RESAMPLE_BYTES } else { 0.0 };
        // a raw demosaicing more than its picture holds the demosaiced active area beside its
        // samples, and then beside the crop (its frame) made from it
        let demosaic = if (preview || self.whole) && self.active as f64 > self.px() { self.active as f64 * FRAME_BYTES } else { 0.0 };
        let decode = (self.px() * DECODE_BYTES).max(self.samples as f64 * SAMPLE_BYTES + demosaic);
        self.px() * (FRAME_BYTES + resample) + decode + self.bytes as f64
    }
}

/// The peak of decoding `sizes` one at a time, in order, each beside the frames before it.
fn decode_peak(sizes: &[PhotoSize], edge: Option<usize>) -> f64 {
    let (mut held, mut peak) = (0.0f64, 0.0f64);
    for s in sizes {
        peak = peak.max(held + s.decoding(edge, false));
        held += s.decoded(edge) * FRAME_BYTES;
    }
    peak.max(held)
}

/// The largest planned area in a bracket. HDR requires equal decoded dimensions; when the
/// estimates disagree, bound each frame's merge scratch and output by the largest area.
fn largest_frame(px: &[f64]) -> f64 {
    px.iter().copied().fold(0.0, f64::max)
}

/// Validity masks for aligned non-reference frames, retained through the bracket's merge.
fn hdr_valid(px: &[f64], align: bool) -> f64 {
    if align { largest_frame(px) * px.len().saturating_sub(1) as f64 * VALID_BYTES } else { 0.0 }
}

/// Peak beyond the decoded frames, including the bracket's retained alignment masks.
fn hdr_extra(px: &[f64], align: bool, deghost: bool) -> f64 {
    let frame = largest_frame(px);
    let n = px.len() as f64;
    let saturation = 2.0 * MAP_BYTES * n * frame;
    let output = (MAP_BYTES * n + FRAME_BYTES) * frame;
    let peak = if deghost {
        let small = frame.min(DEGHOST_EDGE * DEGHOST_EDGE);
        let maps = MAP_BYTES * n * small;
        // Reduced RGB, validity weights and completed maps for each frame, the predicted
        // reference RGB, and up to three extra float maps for each parallel non-reference job.
        let parallel = px.len().saturating_sub(1) as f64;
        let generation = (FRAME_BYTES + MAP_BYTES) * n * small + maps + (FRAME_BYTES + 3.0 * MAP_BYTES * parallel) * small;
        // Keep the previous conservative allowance for reduced RGB, weights and maps alongside
        // the full-size output and saturation maps.
        let retained = (FRAME_BYTES + MAP_BYTES) * n * small + maps;
        let output = output + GHOST_BYTES * frame + retained;
        generation.max(saturation + maps).max(output)
    } else {
        saturation.max(output)
    };
    hdr_valid(px, align) + peak
}

/// The brackets an HDR panorama of `n` photos may be merged in: the one asked for, else (from
/// EXIF, after decoding) every size that makes at least two brackets of at least two photos.
fn brackets(asked: usize, n: usize) -> Vec<usize> {
    if asked >= 2 {
        return vec![asked];
    }
    let all: Vec<usize> = (2..=n / 2).filter(|b| n.is_multiple_of(*b)).collect();
    if all.is_empty() { vec![2] } else { all }
}

/// The fewest pixels a panorama's stitch gets from its photos decoded at most `edge`: an HDR
/// panorama's bracket left to EXIF could be any of [`brackets`], each making its own frames.
fn fewest_stitched(kind: &MergeKind, sizes: &[PhotoSize], edge: Option<usize>) -> f64 {
    let px: Vec<f64> = sizes.iter().map(|s| s.decoded(edge)).collect();
    match kind {
        MergeKind::Hdr { .. } => 0.0,
        MergeKind::Panorama { .. } => px.iter().sum(),
        MergeKind::HdrPanorama { bracket, .. } => brackets(*bracket, px.len())
            .into_iter()
            .map(|b| px.chunks(b).map(|set| set.iter().copied().fold(0.0, f64::max)).sum::<f64>())
            .fold(f64::INFINITY, f64::min),
    }
}

/// The merge's peak (bytes) after its photos are decoded at most `edge` (`decode`: the decode's
/// own peak), and the pixels its stitch gets (panoramas).
fn need_after(kind: &MergeKind, sizes: &[PhotoSize], edge: Option<usize>, decode: f64) -> (f64, Option<f64>) {
    let px: Vec<f64> = sizes.iter().map(|s| s.decoded(edge)).collect();
    match kind {
        MergeKind::Hdr { hdr } => {
            let frames: f64 = px.iter().sum::<f64>() * FRAME_BYTES;
            let merging = frames + hdr_extra(&px, hdr.align, hdr.deghost != lightcraft_merge::Deghost::None);
            (decode.max(merging), None)
        }
        MergeKind::Panorama { .. } => (decode, Some(px.iter().sum())),
        MergeKind::HdrPanorama { hdr, bracket, .. } => {
            // `lightcraft_merge::merge_hdr_brackets` aligns every bracket before it merges any, then
            // merges them in order, keeping each result until the last is merged
            let deghost = hdr.deghost != lightcraft_merge::Deghost::None;
            // a merged bracket's radiance and, deghosted, its full-size overlay, per pixel
            let result = FRAME_BYTES + if deghost { GHOST_BYTES } else { 0.0 };
            let valid = |set: &[f64]| hdr_valid(set, hdr.align);
            let frames = px.iter().sum::<f64>() * FRAME_BYTES;
            let (mut peak, mut stitched) = (decode, 0.0f64);
            for b in brackets(*bracket, px.len()) {
                // 1. aligning: every photo's frame and the valid pixels of the frames warped before;
                // a bracket's last warp holds its copy beside the frame it replaces
                let mut masks = 0.0f64;
                for set in px.chunks(b) {
                    if valid(set) > 0.0 {
                        peak = peak.max(frames + masks + valid(set) + largest_frame(set) * FRAME_BYTES);
                    }
                    masks += valid(set);
                }
                // 2. merging, a bracket at a time: the frames not merged yet and their valid pixels,
                // the brackets merged before it, and its own merge (which counts its valid pixels)
                let (mut held, mut merged, mut stitch) = (frames, 0.0f64, 0.0f64);
                for set in px.chunks(b) {
                    peak = peak.max(held + masks - valid(set) + merged + hdr_extra(set, hdr.align, deghost));
                    held -= set.iter().sum::<f64>() * FRAME_BYTES;
                    masks -= valid(set);
                    merged += largest_frame(set) * result;
                    stitch += largest_frame(set);
                }
                stitched = stitched.max(stitch);
            }
            (peak, Some(stitched))
        }
    }
}

/// The merge's peak (bytes) with its photos decoded one at a time at most `edge`, and the pixels
/// its stitch gets (panoramas).
fn need(kind: &MergeKind, sizes: &[PhotoSize], edge: Option<usize>) -> (f64, Option<f64>) {
    need_after(kind, sizes, edge, decode_peak(sizes, edge))
}

/// The peak of a preview's decode: `threads` photos at once (the largest), else one at a time,
/// beside every preview frame.
fn preview_decode(sizes: &[PhotoSize], threads: usize) -> f64 {
    let edge = Some(PREVIEW_EDGE);
    let mut peaks: Vec<f64> = sizes.iter().map(|s| s.decoding(edge, true)).collect();
    peaks.sort_by(|a, b| b.total_cmp(a));
    let small: f64 = sizes.iter().map(|s| s.decoded(edge) * FRAME_BYTES).sum();
    peaks.iter().take(threads.max(1)).sum::<f64>() + small
}

fn pano_of(kind: &MergeKind) -> Option<&lightcraft_merge::PanoOptions> {
    match kind {
        MergeKind::Hdr { .. } => None,
        MergeKind::Panorama { pano } | MergeKind::HdrPanorama { pano, .. } => Some(pano),
    }
}

/// The share of its frames' pixels a panorama is taken to keep (their overlap aside) when the plan
/// decodes them smaller: they keep at least their floor's pixels over this (or the photos' own),
/// so the panorama of them can reach its floor (the stitch's canvas, once the overlap is known, may
/// be smaller than the estimate, and is accepted as it comes: [`super::check_decoded`]).
const PANORAMA_SHARE: f64 = 0.5;

/// The panorama's floor (megapixels, [`panorama_floor`]) when its stitch gets `photos` pixels at
/// the photos' own size, which stand for the panorama's own size until the stitch lays out its
/// canvas ([`super::check_floor`]); `None` for an HDR. An estimate: photos that overlap make a
/// smaller canvas, and a lower floor, so the plan sizes its frames by it ([`plan_memory`]) but
/// refuses no merge for it: before the photos are decoded only their decode and merges are.
fn floor_of(kind: &MergeKind, photos: Option<f64>) -> Option<f64> {
    pano_of(kind).map(|pano| panorama_floor(pano.max_megapixels, photos.unwrap_or(0.0)))
}

/// Whether a panorama's merge with its peak at `bytes` and a stitch of `stitch` pixels fits in
/// `memory`, its panorama no smaller than `floor` (the plan's estimate, [`floor_of`]).
fn fits_in(pano: &lightcraft_merge::PanoOptions, (bytes, stitch): (f64, Option<f64>), floor: f64, memory: Memory) -> bool {
    bytes <= memory.bytes && stitch.is_none_or(|px| fit_with_floor(pano, px, floor, memory).is_ok())
}

fn what(kind: &MergeKind, preview: bool) -> &'static str {
    match (kind, preview) {
        (_, true) => "merge preview",
        (MergeKind::Hdr { .. }, _) => "HDR merge",
        (MergeKind::Panorama { .. }, _) => "panorama",
        (MergeKind::HdrPanorama { .. }, _) => "HDR panorama",
    }
}

/// Plan a full-size merge of photos of `sizes` against `memory` (the merge's memory,
/// [`super::merge_room`]) before any is decoded. `Ok(None)`: their decode and merges fit at full
/// size, and it runs as it always did, whatever its panorama's floor (the stitch checks that, from
/// its canvas). `Ok(Some(edge))`: they don't, and a panorama's (or HDR panorama's) photos are
/// decoded at most `edge` px on their long side: as large as fits and still leaves the panorama as
/// large as memory allows (the result says `limit: "memory"`) while it reaches its floor as the
/// plan estimates it ([`floor_of`]), else as large as their decode and merges fit. An HDR keeps its
/// photos' resolution or is refused. Refused when not even [`MIN_PLANNED_EDGE`] fits the decode and
/// merges, naming the memory needed and allowed.
///
/// Photos that decode at full size aren't made smaller for a larger panorama: smaller frames make
/// a smaller canvas. The stitch checks the memory needed for its real floor before projecting.
/// A stitch of smaller frames can produce only the pixels those frames supply.
pub(crate) fn plan_memory(kind: &MergeKind, sizes: &[PhotoSize], memory: Memory) -> Result<Option<usize>, String> {
    let peak_fits = |edge: Option<usize>| need(kind, sizes, edge).0 <= memory.bytes;
    if peak_fits(None) {
        return Ok(None);
    }
    let (Some(pano), Some(floor)) = (pano_of(kind), floor_of(kind, need(kind, sizes, None).1)) else {
        // an HDR is its photos' resolution: not made smaller than them
        let how = format!("with its {} photos at full size,", sizes.len());
        return Err(not_enough(what(kind, false), &how, need(kind, sizes, None).0, memory));
    };
    let long = sizes.iter().map(|s| s.long()).max().unwrap_or(0);
    let small = MIN_PLANNED_EDGE.min(long);
    if !peak_fits(Some(small)) {
        let how = if small < long {
            format!("even with its photos made {small} px on the long side,")
        } else {
            format!("with its {} photos at full size,", sizes.len())
        };
        return Err(not_enough(what(kind, false), &how, need(kind, sizes, Some(small)).0, memory));
    }
    // the smallest edge whose frames keep enough pixels for a panorama at its floor (memory bounds
    // the frames' size from above, below; this bounds it from below)
    // (for every bracket an HDR panorama's photos could be merged in)
    let enough = (floor * 1e6 / PANORAMA_SHARE).min(fewest_stitched(kind, sizes, None));
    let (mut below, mut keeps) = (0, long);
    while keeps - below > 1 {
        let mid = below + (keeps - below) / 2;
        if fewest_stitched(kind, sizes, Some(mid)) >= enough {
            keeps = mid;
        } else {
            below = mid;
        }
    }
    let least = small.max(keeps);
    let fits = |edge: usize| fits_in(pano, need(kind, sizes, Some(edge)), floor, memory);
    // the largest edge whose frames fit and leave the stitch as large as it can be (what memory
    // allows for the blend, or the frames' own pixels, or what was asked): beyond it the frames
    // leave less room for the projected tiles ([`fit_with_floor`]), and the panorama comes out
    // smaller than with smaller frames
    let full = |edge: usize| {
        let px = need(kind, sizes, Some(edge)).1.unwrap_or(0.0);
        let largest = (memory.bytes / PANO_BLEND_BYTES).min(px).min(pano.max_megapixels * 1e6);
        (memory.bytes - px * FRAME_BYTES) / PANO_TILE_BYTES >= largest
    };
    // when the estimated floor fits at no edge, the panorama can be made only when overlap makes
    // its canvas, and its floor, smaller, and a canvas the smaller frames make is accepted as it
    // comes: the largest edge whose decode and merges fit
    let keeps_floor = least < long && fits(least);
    let good = |edge: usize| if keeps_floor { fits(edge) && full(edge) } else { peak_fits(Some(edge)) };
    let (mut lo, mut hi) = (if keeps_floor { least } else { small }, long);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if good(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Ok(Some(lo))
}

/// Plan a preview (its frames are [`PREVIEW_EDGE`] px, but each photo is decoded at full size
/// first, then merged or stitched): `Ok(true)` decodes `threads` photos at once, `Ok(false)` one at
/// a time; refused when not even that, or the merge after it, fits.
pub(crate) fn plan_preview(kind: &MergeKind, sizes: &[PhotoSize], memory: Memory, threads: usize) -> Result<bool, String> {
    holds(kind, sizes, memory, Some(PREVIEW_EDGE), Some(threads))
        .map(|()| true)
        .or_else(|_| holds(kind, sizes, memory, Some(PREVIEW_EDGE), Some(1)).map(|()| false))
}

/// Whether a merge of photos of `sizes` fits in `memory` decoded at most `edge` px long, `threads`
/// at once for a preview (`None`: a full-size merge, one at a time): the plan, checked again just
/// before each photo is decoded with its header's size: the decode and merges, a panorama's floor
/// left to the stitch, which knows its canvas ([`super::check_floor`]). Refused with the memory
/// needed and allowed.
pub(crate) fn holds(kind: &MergeKind, sizes: &[PhotoSize], memory: Memory, edge: Option<usize>, threads: Option<usize>) -> Result<(), String> {
    let n = match threads {
        Some(t) => need_after(kind, sizes, edge, preview_decode(sizes, t)),
        None => need(kind, sizes, edge),
    };
    if n.0 <= memory.bytes {
        return Ok(());
    }
    let how = match (threads, edge) {
        (Some(1), _) => "even decoding one photo at a time,".to_owned(),
        (Some(t), _) => format!("decoding {t} photos at once,"),
        (None, Some(e)) if sizes.iter().any(|s| s.reduced(Some(e))) => format!("with its photos made {e} px on the long side,"),
        (None, _) => format!("with its {} photos at full size,", sizes.len()),
    };
    Err(not_enough(what(kind, threads.is_some()), &how, n.0, memory))
}

pub(crate) fn not_enough(what: &str, how: &str, need: f64, memory: Memory) -> String {
    format!(
        "not enough memory for this {what}: {how} it needs about {:.0} MB, but {}",
        mb(need).ceil(),
        memory.refusal(need, "merge fewer or smaller photos")
    )
}

/// `sizes` with each unknown one taken as the largest known (a merge's photos come from one
/// camera, as a rule); `None` when none is known: the merge then runs unplanned, as it did before
/// it was planned.
pub(crate) fn fill_unknown(sizes: &[Option<PhotoSize>]) -> Option<Vec<PhotoSize>> {
    let largest = sizes.iter().flatten().copied().max_by(|a, b| a.px().total_cmp(&b.px()))?;
    let bytes = sizes.iter().flatten().map(|s| s.bytes).max().unwrap_or(largest.bytes);
    let samples = sizes.iter().flatten().map(|s| s.samples).max().unwrap_or(largest.samples);
    let active = sizes.iter().flatten().map(|s| s.active).max().unwrap_or(largest.active);
    let whole = sizes.iter().flatten().any(|s| s.whole);
    Some(sizes.iter().map(|s| s.unwrap_or(PhotoSize { bytes, samples, active, whole, ..largest })).collect())
}
