//! Photo Merge (HDR, Panorama, HDR Panorama) in the library.
//!
//! A merge is planned from the session ([`crate::Session::plan_merge`] → [`MergeJob`], which is
//! `Send` and self-contained), run anywhere (a worker thread in the app, inline for the CLI/MCP:
//! [`MergeJob::run`], with progress and cancellation), and finished on the session
//! ([`crate::Session::finish_merge`]): the DNG is written next to the first source photo
//! (`<name>-HDR.dng`, `-Pano.dng`, `-HDR-Pano.dng`), imported, selected, and given Auto Settings /
//! the auto-crop rectangle when asked. A *preview* run works on ≤ 1024 px frames and returns a
//! rendered image (with the deghost overlay when asked) instead of a file.

use std::sync::Arc;

use lightcraft_catalog::{PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use lightcraft_merge::pano::{MAX_MEGAPIXELS, MIN_MEGAPIXELS};
use lightcraft_merge::{Deghost, Frame, HdrOptions, PanoOptions, Projection};
use lightcraft_pipeline::{Quality, RenderRequest, SourceInfo};
use lightcraft_raster::{Rgb32f, Rgba8};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

/// Why `merge.hdrBatch` found nothing to merge.
pub const NO_BRACKET_SETS: &str =
    "no bracket sets among these photos: select stacks, or photos taken less than a second apart at different exposures";

/// Long edge of the frames of a preview merge.
pub const PREVIEW_EDGE: usize = 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MergeKind {
    Hdr {
        hdr: HdrOptions,
    },
    Panorama {
        pano: PanoOptions,
    },
    /// Merge each bracket (`bracket` consecutive photos; 0 = detect from EXIF), then stitch.
    HdrPanorama {
        hdr: HdrOptions,
        pano: PanoOptions,
        bracket: usize,
    },
}

impl MergeKind {
    fn suffix(&self) -> &'static str {
        match self {
            MergeKind::Hdr { .. } => "HDR",
            MergeKind::Panorama { .. } => "Pano",
            MergeKind::HdrPanorama { .. } => "HDR-Pano",
        }
    }
    fn min_photos(&self) -> usize {
        match self {
            MergeKind::HdrPanorama { .. } => 4,
            _ => 2,
        }
    }
}

/// Options that apply after the merge.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MergeFinish {
    /// Run Auto Settings on the result.
    pub auto_settings: bool,
    /// Stack the result on top of its sources (collapsed); the result's caption also lists them.
    pub stack: bool,
    /// Preview only: tint deghosted areas red.
    pub show_overlay: bool,
}

/// Reads a source photo's bytes (by catalog path).
pub type ByteReader = Arc<dyn Fn(&str) -> std::result::Result<Vec<u8>, String> + Send + Sync>;

/// A planned merge, detached from the session.
#[derive(Clone)]
pub struct MergeJob {
    pub kind: MergeKind,
    pub finish: MergeFinish,
    pub sources: Vec<(PhotoId, String)>,
    /// `Some(edge)`: preview at that frame size; `None`: the full-resolution merge.
    pub preview: Option<usize>,
    pub read: ByteReader,
    /// Each source's pixel size as the catalog has it (read from the file's header at import), so a
    /// full-size merge is planned against its memory before a photo is decoded ([`plan_memory`]);
    /// `None` (or a size of a pixel): read from the file's header when the merge starts.
    pub sizes: Vec<Option<(u32, u32)>>,
    /// The memory the merge may use (bytes); `None`: [`merge_memory`] of this computer (tests set it).
    pub(crate) memory: Option<f64>,
}

/// What a merge produced.
pub struct MergeOutput {
    /// The DNG (also for previews, at preview size).
    pub dng: Vec<u8>,
    /// Rendered preview (previews only).
    pub preview: Option<Rgba8>,
    /// Auto-crop rectangle (normalised x, y, w, h) for panoramas.
    pub crop: Option<[f64; 4]>,
    /// Statistics for the caller (exposures, alignment, projection, …).
    pub info: Value,
}

pub type ProgressFn<'a> = dyn Fn(f32, &str) -> bool + Sync + 'a;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl MergeJob {
    /// Decode the sources, each held to `edge` on its long side (`None`: full size).
    fn load(&self, edge: Option<usize>, orient: bool, progress: &ProgressFn, span: (f32, f32)) -> std::result::Result<Vec<Frame>, String> {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
        let done = AtomicUsize::new(0);
        // set once a progress call asked to cancel: the photos not yet read are then skipped
        let stopped = AtomicBool::new(false);
        let n = self.sources.len();
        let at = |k: usize| span.0 + (span.1 - span.0) * k as f32 / n as f32;
        let one = |(_, path): &(PhotoId, String)| {
            if stopped.load(Relaxed) || !progress(at(done.load(Relaxed)), "Reading photos") {
                stopped.store(true, Relaxed);
                return Err("cancelled".to_string());
            }
            let bytes = (self.read)(path)?;
            // a raw without colour matrices of its own starts from the colour it has when opened alone (#965)
            let f = lightcraft_merge::load_frame_with(&bytes, edge, orient, &crate::camera_preview::starting_colour_tags)
                .map_err(|e| format!("{path}: {e}"));
            let k = done.fetch_add(1, Relaxed) + 1;
            if !progress(at(k), "Reading photos") {
                stopped.store(true, Relaxed);
            }
            f
        };
        // Full-size photos are decoded one at a time (the demosaic is parallel inside): decoding several 60 MP raws at
        // once multiplied the decoders' scratch memory, and a 7-frame bracket ran out of memory.
        if self.preview.is_some() { self.sources.par_iter().map(one).collect() } else { self.sources.iter().map(one).collect() }
    }

    /// The sources' pixel sizes: the catalog's, else the file's header (read, not decoded). `None`
    /// when a header can't be read either: the merge then runs unplanned, as it did before it was
    /// planned (such a file usually fails to decode as well, before it takes much memory).
    fn known_sizes(&self) -> std::result::Result<Option<Vec<(u32, u32)>>, String> {
        let mut sizes = Vec::with_capacity(self.sources.len());
        for (i, (_, path)) in self.sources.iter().enumerate() {
            let size = match self.sizes.get(i).copied().flatten().filter(|&(w, h)| u64::from(w) * u64::from(h) > 1) {
                Some(s) => Some(s),
                None => header_size(&(self.read)(path)?),
            };
            let Some(size) = size else { return Ok(None) };
            sizes.push(size);
        }
        Ok(Some(sizes))
    }

    /// Run the merge. `progress(fraction, stage)` returns false to cancel.
    pub fn run(&self, progress: &ProgressFn) -> std::result::Result<MergeOutput, String> {
        if self.sources.len() < self.kind.min_photos() {
            return Err(format!("select at least {} photos", self.kind.min_photos()));
        }
        if !progress(0.0, "Reading photos") {
            return Err("cancelled".into());
        }
        let sub = |a: f32, b: f32| move |f: f32, s: &str| progress(a + (b - a) * f, s);
        let room = self.memory.unwrap_or_else(|| merge_memory(crate::memory::total_ram()));
        // a full-size merge is planned before anything is decoded: it runs as it is, with smaller
        // frames (panoramas), or is refused; a preview's frames are small already
        let (edge, full_px) = match self.preview {
            Some(edge) => (Some(edge), None),
            None => match self.known_sizes()? {
                Some(sizes) => (plan_memory(&self.kind, &sizes, room)?, Some(sizes.iter().map(|&s| size_px(s)).sum::<f64>())),
                None => (None, None),
            },
        };
        // how many times the photos' pixels the frames have, when the plan made them smaller
        let shrunk = |frames: &[Frame]| match (self.preview, edge, full_px) {
            (None, Some(_), Some(full)) => (full / pixels(frames).max(1.0)).max(1.0),
            _ => 1.0,
        };
        // the reference frame's lens corrections (HDR); panoramas carry none
        let mut lens = Vec::new();
        let (image, color, orientation, metadata, baseline, samples, crop, mut info, ghost) = match &self.kind {
            MergeKind::Hdr { hdr } => {
                let frames = self.load(edge, false, progress, (0.0, 0.3))?;
                let p = sub(0.3, 0.9);
                let mut r = lightcraft_merge::merge_hdr(frames, hdr, &p).map_err(err)?;
                lens = std::mem::take(&mut r.lens);
                let info = json!({
                    "reference": self.sources[r.reference].0.0,
                    "ev": r.ev, "evExif": r.ev_exif,
                    "responseCurve": r.response.is_some(),
                    "linearReason": r.linear.map(lightcraft_merge::response::Linear::code),
                    "alignment": r.alignments.iter().map(|a| json!({"model": a.model, "inliers": a.inliers, "rmsPx": a.rms})).collect::<Vec<_>>(),
                });
                let ghost = (!r.ghost.data.is_empty()).then(|| r.ghost.oriented(r.orientation));
                (r.radiance, r.color, r.orientation, r.metadata, r.baseline_exposure, lightcraft_merge::DngSamples::Half, None, info, ghost)
            }
            MergeKind::Panorama { pano } => {
                let frames = self.load(edge, true, progress, (0.0, 0.25))?;
                let p = sub(0.25, 0.9);
                let scale = shrunk(&frames);
                let frame_px = pixels(&frames);
                let fit = fit_in_memory(pano, frame_px, room)?;
                let r = lightcraft_merge::stitch_with(frames, &fit, &p, &|mp| check_floor(pano, frame_px, room, mp)).map_err(err)?;
                let info = pano_info(&r, &self.sources, 1, pano, &fit, scale);
                (
                    r.image,
                    r.color,
                    lightcraft_geom::Orientation::Normal,
                    r.metadata,
                    r.baseline_exposure,
                    lightcraft_merge::DngSamples::U16,
                    r.crop,
                    info,
                    None,
                )
            }
            MergeKind::HdrPanorama { hdr, pano, bracket } => {
                let frames = self.load(edge, false, progress, (0.0, 0.2))?;
                let scale = shrunk(&frames);
                let b =
                    if *bracket >= 2 { *bracket } else { detect_bracket(&frames).ok_or("could not detect the bracket size from EXIF; set it")? };
                if !frames.len().is_multiple_of(b) || frames.len() / b < 2 {
                    return Err(format!("{} photos don't form brackets of {b} for at least two positions", frames.len()));
                }
                let groups = frames.len() / b;
                let mut it = frames.into_iter();
                let brackets: Vec<Vec<Frame>> = (0..groups).map(|_| it.by_ref().take(b).collect()).collect();
                let p = sub(0.2, 0.6);
                let results = lightcraft_merge::merge_hdr_brackets(brackets, hdr, &p).map_err(err)?;
                // every bracket had the same curve, or none
                let response_curve = results.iter().any(|r| r.response.is_some());
                let linear_reason = results.iter().find_map(|r| r.linear).map(lightcraft_merge::response::Linear::code);
                let mut merged = Vec::new();
                for r in results {
                    let mut f = Frame {
                        image: r.radiance,
                        clip: f32::INFINITY,
                        exposure: None,
                        raw: r.raw,
                        display_referred: false,
                        color: r.color,
                        orientation: r.orientation,
                        metadata: r.metadata,
                        baseline_exposure: r.baseline_exposure,
                        lens: Vec::new(),
                        wb_multipliers: r.wb_multipliers,
                    };
                    f.orient();
                    merged.push(f);
                }
                let p = sub(0.6, 0.9);
                let frame_px = pixels(&merged);
                let fit = fit_in_memory(pano, frame_px, room)?;
                let r = lightcraft_merge::stitch_with(merged, &fit, &p, &|mp| check_floor(pano, frame_px, room, mp)).map_err(err)?;
                let mut info = pano_info(&r, &self.sources, b, pano, &fit, scale);
                info["bracket"] = json!(b);
                info["responseCurve"] = json!(response_curve);
                info["linearReason"] = json!(linear_reason);
                (
                    r.image,
                    r.color,
                    lightcraft_geom::Orientation::Normal,
                    r.metadata,
                    r.baseline_exposure,
                    lightcraft_merge::DngSamples::Half,
                    r.crop,
                    info,
                    None,
                )
            }
        };
        if !progress(0.9, "Writing DNG") {
            return Err("cancelled".into());
        }
        let mut metadata = metadata;
        if self.finish.stack {
            let names: Vec<&str> =
                self.sources.iter().map(|(_, p)| std::path::Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p)).collect();
            metadata.caption = Some(format!("Merged from {}", names.join(", ")));
        }
        metadata.software = Some("LightCraft Photo Merge".into());
        let dng = lightcraft_merge::write_linear_dng(&image, &color, orientation, &metadata, baseline, samples, &lens).map_err(err)?;
        info["width"] = json!(image.width);
        info["height"] = json!(image.height);
        let preview = match self.preview {
            Some(edge) => Some(render_preview(&dng, edge, self.finish.auto_settings, crop, ghost.as_ref().filter(|_| self.finish.show_overlay))?),
            None => None,
        };
        progress(1.0, "Done");
        Ok(MergeOutput { dng, preview, crop, info })
    }
}

/// `asked` is what the command asked for, `fit` what ran (held to memory): when the panorama came
/// out smaller than the photos' own resolution, `limit` says why (`memory`, `size`: Lightroom's
/// 512 MP / 65,000 px, or `asked`). `shrunk`: how many times the photos' pixels the stitched
/// frames had (more than 1 when [`plan_memory`] decoded them smaller, which memory decided).
fn pano_info(
    r: &lightcraft_merge::PanoResult,
    sources: &[(PhotoId, String)],
    bracket: usize,
    asked: &PanoOptions,
    fit: &PanoOptions,
    shrunk: f64,
) -> Value {
    let megapixels = (r.image.width * r.image.height) as f64 / 1e6;
    // the resolution of the photos themselves, and (smaller frames) memory held it to the frames'
    let (native, fit_mp) = if shrunk > 1.0 {
        (r.native_megapixels * shrunk, fit.max_megapixels.min(r.native_megapixels))
    } else {
        (r.native_megapixels, fit.max_megapixels)
    };
    let limit = size_limit(asked.max_megapixels, fit_mp, native, megapixels);
    let mut info = pano_source_info(&r.used, &r.pairs, sources, bracket);
    let geometry = json!({
        "projection": r.projection,
        "fov": [r.fov.0, r.fov.1],
        "rmsPx": r.rms,
        "gains": r.gains,
        "crop": r.crop,
        "megapixels": megapixels,
        "nativeMegapixels": native,
        "limit": limit,
    });
    if let (Some(info), Some(geometry)) = (info.as_object_mut(), geometry.as_object()) {
        info.extend(geometry.clone());
    }
    info
}

/// Stitch indices refer to frames (HDR brackets), while callers need individual source IDs.
/// Keep source order and report only the observed outcome, not an inferred scene cause.
fn pano_source_info(
    used_frames: &[usize],
    pairs: &[lightcraft_merge::pano::camera::PairDiagnostic],
    sources: &[(PhotoId, String)],
    bracket: usize,
) -> Value {
    let bracket = bracket.max(1);
    let mut used = Vec::new();
    let mut omitted = Vec::new();
    for (i, (id, path)) in sources.iter().enumerate() {
        if used_frames.contains(&(i / bracket)) {
            used.push(id.0);
        } else {
            omitted.push(json!({"id": id.0, "path": path, "reason": "notRegistered"}));
        }
    }
    let ids = |i: usize| sources.chunks(bracket).nth(i).unwrap_or_default().iter().map(|s| s.0.0).collect::<Vec<_>>();
    let pairs: Vec<Value> = pairs
        .iter()
        .map(|p| {
            json!({
                "a": ids(p.i), "b": ids(p.j), "matches": p.matches, "inliers": p.inliers, "status": p.status,
            })
        })
        .collect();
    let frames = sources.len().div_ceil(bracket);
    let total_pairs = frames.saturating_mul(frames.saturating_sub(1)) / 2;
    json!({"used": used, "omitted": omitted, "pairs": pairs, "pairsTruncated": pairs.len() < total_pairs})
}

/// Why a panorama of `megapixels` came out smaller than its photos' resolution (`native`), if it
/// did: `memory` when [`fit_in_memory`] held it below the size `asked` for, `asked`, or `size`.
pub(crate) fn size_limit(asked: f64, fit: f64, native: f64, megapixels: f64) -> Option<&'static str> {
    let why = if fit < asked && fit < native {
        "memory"
    } else if asked < MAX_MEGAPIXELS && asked < native {
        "asked"
    } else {
        "size"
    };
    (megapixels < native * 0.98).then_some(why)
}

/// Peak memory of a panorama per pixel of its output (bytes), measured as the peak resident size
/// of synthetic stitches of 20–81 MP from 38–154 MP of photos, rounded up from the smaller ones
/// (the larger need less): while the photos are projected they are still held, beside the tiles
/// ([`PANO_TILE_BYTES`] on top of the photos' own 12 bytes a pixel); the blend that follows, the
/// photos freed, peaks at [`PANO_BLEND_BYTES`]. Writing the DNG takes less than either.
const PANO_TILE_BYTES: f64 = 36.0;
const PANO_BLEND_BYTES: f64 = 68.0;

/// Bytes per pixel of a photo held as a frame (32-bit float RGB).
const FRAME_BYTES: f64 = 12.0;
/// What decoding one photo adds per pixel beside the frames already held (photos are decoded one
/// at a time, always at full size: a raw is demosaiced whole, then made smaller): its file, raw
/// samples and normalised mosaic, a turned copy. Also the share of the largest frame an HDR merge
/// adds to its frames (below), which covers its last decode.
const DECODE_BYTES: f64 = 20.0;
/// Peak memory of an HDR merge per pixel of its frames, measured on 67 MP raws (3, 4, 5 frames
/// peak at 3.8, 4.7, 5.5 GB, docs/merge.md: ~0.86 GB a frame, ~1.2 GB besides), rounded up to
/// GiB: 14 bytes a pixel of every frame, and [`DECODE_BYTES`] of the largest.
const HDR_FRAME_BYTES: f64 = 14.0;

/// The smallest long edge [`plan_memory`] decodes a panorama's photos to (a preview's frames: its
/// features are still found); a merge that doesn't fit with them is refused.
pub(crate) const MIN_PLANNED_EDGE: usize = PREVIEW_EDGE;

/// Plan a full-size merge of photos of `sizes` against `room` bytes (the merge's memory,
/// [`merge_memory`]) before any is decoded (issue #3708: decoding them could run out of memory
/// before the panorama was sized). `Ok(None)`: it fits at full size, and runs as it always did.
/// `Ok(Some(edge))`: a panorama's (or HDR panorama's) photos are decoded at most `edge` px on their
/// long side, as large as fits beside a panorama as large as they are (the result says
/// `limit: "memory"`, like one [`fit_in_memory`] holds); an HDR keeps its photos' resolution or is
/// refused. Refused when not even [`MIN_PLANNED_EDGE`] fits, naming the memory needed and allowed.
/// The panorama's own size is still set after decoding, by [`fit_in_memory`] on the real frames.
pub(crate) fn plan_memory(kind: &MergeKind, sizes: &[(u32, u32)], room: f64) -> std::result::Result<Option<usize>, String> {
    let long = sizes.iter().map(|&(w, h)| w.max(h) as usize).max().unwrap_or(0);
    let largest = sizes.iter().map(|&s| size_px(s)).fold(0.0, f64::max);
    let held = |edge: Option<usize>| sizes.iter().map(|&s| decoded_px(s, edge)).sum::<f64>();
    // the bracket an HDR panorama is merged in (from EXIF when not given: at least 2 photos)
    let bracket = match kind {
        MergeKind::HdrPanorama { bracket, .. } => (*bracket).max(2),
        _ => 1,
    };
    // the pixels of the frames the stitch gets: the photos, or each bracket's merge (its largest)
    let stitched =
        |edge: Option<usize>| -> f64 { sizes.chunks(bracket.max(1)).map(|set| set.iter().map(|&s| decoded_px(s, edge)).fold(0.0, f64::max)).sum() };
    // the memory at the peak with the photos decoded to `edge`, and whether the stitch still fits
    let need = |edge: Option<usize>| -> (f64, Option<f64>) {
        let decode = largest * DECODE_BYTES;
        match kind {
            MergeKind::Hdr { .. } => (held(edge) * HDR_FRAME_BYTES + decode, None),
            MergeKind::Panorama { .. } => (held(edge) * FRAME_BYTES + decode, Some(stitched(edge))),
            MergeKind::HdrPanorama { .. } => (held(edge) * HDR_FRAME_BYTES + decode, Some(stitched(edge))),
        }
    };
    let pano = match kind {
        MergeKind::Hdr { .. } => None,
        MergeKind::Panorama { pano } | MergeKind::HdrPanorama { pano, .. } => Some(pano),
    };
    let fits = |edge: Option<usize>| {
        let (bytes, stitch) = need(edge);
        // the panorama's own size is known once it is stitched: its photos' pixels stand for it here
        bytes <= room
            && stitch.zip(pano).is_none_or(|(px, pano)| fit_in_memory(pano, px, room).and_then(|_| check_floor(pano, px, room, px / 1e6)).is_ok())
    };
    if fits(None) {
        return Ok(None);
    }
    let what = match kind {
        MergeKind::Hdr { .. } => "HDR merge",
        MergeKind::Panorama { .. } => "panorama",
        MergeKind::HdrPanorama { .. } => "HDR panorama",
    };
    let Some(pano) = pano else {
        // an HDR is its photos' resolution: not made smaller than them
        return Err(not_enough(what, &format!("with its {} photos at full size,", sizes.len()), need(None).0, room));
    };
    let least = MIN_PLANNED_EDGE.min(long);
    if least >= long || !fits(Some(least)) {
        // at the smallest frames: the decode, or the stitch at its least ([`check_floor`]'s refusal)
        let (bytes, stitch) = need(Some(least));
        let at_least = MIN_PANORAMA_MEGAPIXELS.min(pano.max_megapixels).max(0.1) * 1e6;
        let stitch = stitch.map_or(0.0, |px| (px * FRAME_BYTES + at_least * PANO_TILE_BYTES).max(at_least * PANO_BLEND_BYTES));
        let how = if least < long { format!("even with its photos made {least} px on the long side,") } else { "even at its least,".to_owned() };
        return Err(not_enough(what, &how, bytes.max(stitch), room));
    }
    // the largest edge whose frames fit beside a panorama as large as they are, else the smallest
    let (mut lo, mut hi) = (least, long);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if fits(Some(mid)) && stitched(Some(mid)) * PANO_BLEND_BYTES <= room { lo = mid } else { hi = mid }
    }
    Ok(Some(lo))
}

/// "not enough memory for this `what`: `how` it needs about N MB, and the merge may use M MB; …"
fn not_enough(what: &str, how: &str, need: f64, room: f64) -> String {
    format!(
        "not enough memory for this {what}: {how} it needs about {:.0} MB, and the merge may use {:.0} MB; merge fewer or smaller photos, or close other apps",
        mb(need).ceil(),
        mb(room.max(0.0)).floor()
    )
}

/// Bytes in MB (MiB).
fn mb(bytes: f64) -> f64 {
    bytes / (1u64 << 20) as f64
}

/// The pixels of a photo of `size`.
fn size_px((w, h): (u32, u32)) -> f64 {
    f64::from(w) * f64::from(h)
}

/// The pixels of a photo of `size` decoded at most `edge` px on its long side.
fn decoded_px((w, h): (u32, u32), edge: Option<usize>) -> f64 {
    let long = f64::from(w.max(h)).max(1.0);
    let k = edge.map_or(1.0, |e| (e as f64 / long).min(1.0));
    size_px((w, h)) * k * k
}

/// A photo's pixel size from its header, without decoding it (as an import reads it).
fn header_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = if lightcraft_raw::probe(bytes).is_some() {
        let (w, h) = lightcraft_raw::probe_info(bytes).ok()?.developed_size();
        (u32::try_from(w).ok()?, u32::try_from(h).ok()?)
    } else {
        let h = lightcraft_codecs::read_header(bytes).ok()?;
        (h.width, h.height)
    };
    (u64::from(w) * u64::from(h) > 1).then_some((w, h))
}

/// What a merge may use of the computer's memory: three quarters of it (the rest is the system's
/// and the other apps'), less the app's own memory budget (its caches).
fn merge_memory(ram: Option<usize>) -> f64 {
    // a computer whose memory we can't read (Windows) is taken to have 8 GB
    let ram = ram.unwrap_or(8 << 30) as f64;
    (ram * 0.75 - crate::memory::budget() as f64).max(0.0)
}

/// The panorama size (megapixels) that fits in `room` bytes (the merge's memory, [`merge_memory`])
/// beside its photos (`frame_px` pixels, 12 bytes each, loaded already): five 51 MP photos may
/// make up to 166 MP on a 16 GB computer, 355 MP on 32 GB.
fn memory_fit(frame_px: f64, room: f64) -> f64 {
    ((room - frame_px * FRAME_BYTES) / PANO_TILE_BYTES).min(room / PANO_BLEND_BYTES) / 1e6
}

/// `pano` with its size held to what fits in `room` bytes ([`memory_fit`]). Never above what was
/// asked. Between the floor ([`panorama_floor`]) and the full size the result says `limit:
/// "memory"`. A memory that holds no panorama at all (zero, negative or NaN) is refused here,
/// before the photos are stitched; whether it holds the floor is [`check_floor`]'s to say once the
/// stitch has laid out its canvas (issue #3708: the floor used to be kept whatever the memory, and
/// a 40 MP stitch peaks near 2.7 GB, more than a small computer or a memory limit allows; a
/// refusal is preferred to a panorama quietly far below it).
pub(crate) fn fit_in_memory(pano: &PanoOptions, frame_px: f64, room: f64) -> std::result::Result<PanoOptions, String> {
    let fits = memory_fit(frame_px, room);
    // a NaN `fits` (a NaN `room`) is refused too
    if fits.is_nan() || fits <= 0.0 {
        return Err(floor_refusal(panorama_floor(pano.max_megapixels, frame_px), frame_px, room, fits));
    }
    Ok(PanoOptions { max_megapixels: pano.max_megapixels.min(fits), ..pano.clone() })
}

/// Refuses a panorama whose memory can't hold its floor, naming the memory it needs and has. The
/// floor ([`panorama_floor`]) is held to the panorama's own size, `canvas_mp` megapixels at its
/// photos' resolution, which the stitch knows once its canvas is laid out: photos that overlap make
/// one smaller than the sum of their pixels (`frame_px`), and a panorama is no larger than its
/// canvas, so one that fits its memory isn't refused for photos it doesn't repeat.
pub(crate) fn check_floor(pano: &PanoOptions, frame_px: f64, room: f64, canvas_mp: f64) -> std::result::Result<(), String> {
    let fits = memory_fit(frame_px, room);
    let floor = panorama_floor(pano.max_megapixels, canvas_mp * 1e6);
    if fits.is_nan() || fits < floor {
        return Err(floor_refusal(floor, frame_px, room, fits));
    }
    Ok(())
}

/// The refusal of a panorama whose memory (`room`, `fits` megapixels) can't hold its `floor`.
fn floor_refusal(floor: f64, frame_px: f64, room: f64, fits: f64) -> String {
    let need = (frame_px * FRAME_BYTES + floor * 1e6 * PANO_TILE_BYTES).max(floor * 1e6 * PANO_BLEND_BYTES);
    format!(
        "not enough memory for this panorama: at {} MP, the smallest it is made, it needs about {:.0} MB, its photos included, {}; {}",
        round_megapixels(floor),
        mb(need).ceil(),
        merge_budget(mb(room.max(0.0)).floor()),
        pano_remedy(floor, fits)
    )
}

/// How a refusal names the merge's memory (`mb`, [`merge_memory`]): a budget, not the memory free
/// now, so closing other apps doesn't raise it.
fn merge_budget(mb: f64) -> String {
    format!("but the merge's budget is {mb:.0} MB (three quarters of this computer's memory, less the app's caches)")
}

/// What a panorama refused for its `floor` can change: fewer or smaller photos, or, when a size
/// below the floor `fits` (megapixels), a `maxMegapixels` up to that (a command option: the
/// desktop's Merge dialog has no size control). A size asked for is never above its own floor
/// ([`panorama_floor`]), so this holds whatever set the floor, the panorama's own size included.
fn pano_remedy(floor: f64, fits: f64) -> String {
    let fits = (fits * 10.0).floor() / 10.0;
    if fits >= MIN_MEGAPIXELS && fits < floor {
        format!("merge fewer or smaller photos, or set maxMegapixels to {fits} or less (command line or MCP)")
    } else {
        "merge fewer or smaller photos".to_owned()
    }
}

/// The smallest a panorama is made to fit its memory (megapixels): [`MIN_PANORAMA_MEGAPIXELS`],
/// or less when less was `asked` for (`min` ignores a NaN one; never under the 0.1 MP cap the
/// stitch keeps at the least, [`MIN_MEGAPIXELS`]), or when the panorama's own pixels (`own_px`, its
/// canvas at its photos' resolution, known once the stitch lays it out) are fewer, even under
/// 0.1 MP: the stitch never scales photos up, so a floor above them couldn't be made.
pub(crate) fn panorama_floor(asked: f64, own_px: f64) -> f64 {
    MIN_PANORAMA_MEGAPIXELS.min(asked).max(MIN_MEGAPIXELS).min(own_px / 1e6)
}

/// `mp` megapixels as the refusal names them: to 0.1 MP, or two significant digits below 0.1 MP
/// (a floor of tiny photos), so `0.05` isn't named as 0.1 MP.
fn round_megapixels(mp: f64) -> f64 {
    if !(mp > 0.0 && mp < 0.1) {
        return (mp * 10.0).round() / 10.0;
    }
    // mp > 0, so the exponent is finite; held to 12 digits for a subnormal one
    let digits = (1.0 - mp.log10().floor()).min(12.0) as i32;
    let k = 10f64.powi(digits);
    (mp * k).round() / k
}

/// The pixels of `frames`.
fn pixels(frames: &[Frame]) -> f64 {
    frames.iter().map(|f| (f.width() * f.height()) as f64).sum()
}

/// The smallest panorama [`fit_in_memory`] plans (megapixels): the size every panorama had before
/// it followed its photos' resolution. A merge whose memory can't hold it (or the smaller
/// [`panorama_floor`]) is refused rather than made smaller.
pub(crate) const MIN_PANORAMA_MEGAPIXELS: f64 = 40.0;

/// Bracket size from EXIF: the smallest period of the exposure sequence (≥ 2).
pub fn detect_bracket(frames: &[Frame]) -> Option<usize> {
    let ev: Vec<f64> = frames.iter().map(|f| f.exposure).collect::<Option<_>>()?;
    let n = ev.len();
    (2..=n / 2).find(|&b| n.is_multiple_of(b) && (0..n).all(|k| (ev[k] - ev[k % b]).abs() < 0.2) && (1..b).any(|k| (ev[k] - ev[0]).abs() > 0.5))
}

/// Render a merged DNG like the library will show it (default raw settings, optionally Auto
/// Settings and the auto crop), with the deghost overlay tinted red.
fn render_preview(
    dng: &[u8],
    edge: usize,
    auto: bool,
    crop: Option<[f64; 4]>,
    ghost: Option<&lightcraft_raster::Plane>,
) -> std::result::Result<Rgba8, String> {
    let (src, info) = crate::files::load_bytes(dng, edge)?;
    let mut s = DevelopSettings::for_raw(info.as_shot_temp, info.as_shot_tint);
    if auto {
        apply_auto(&mut s, &src, &info);
    }
    if let Some(c) = crop {
        s.crop.geometry.rect = lightcraft_geom::Rect::from_xywh(c[0], c[1], c[2], c[3]);
    }
    let req = RenderRequest { quality: Quality::Full, apply_crop: false, ..RenderRequest::fit(edge, edge) };
    let mut img = lightcraft_pipeline::render(&src, &info, &s, &req).image;
    if let Some(g) = ghost {
        let (w, h) = (img.width, img.height);
        for y in 0..h {
            for x in 0..w {
                let gx = ((x as f32 + 0.5) / w as f32 * g.width as f32) as usize;
                let gy = ((y as f32 + 0.5) / h as f32 * g.height as f32) as usize;
                let a = g.get(gx.min(g.width - 1), gy.min(g.height - 1)).clamp(0.0, 1.0) * 0.6;
                if a > 0.01 {
                    let p = &mut img.data[y * w + x];
                    p[0] = (p[0] as f32 * (1.0 - a) + 255.0 * a) as u8;
                    p[1] = (p[1] as f32 * (1.0 - a)) as u8;
                    p[2] = (p[2] as f32 * (1.0 - a)) as u8;
                }
            }
        }
    }
    if let Some(c) = crop {
        // draw the auto-crop frame
        let (w, h) = (img.width as f64, img.height as f64);
        let (x0, y0, x1, y1) = ((c[0] * w) as usize, (c[1] * h) as usize, ((c[0] + c[2]) * w) as usize, ((c[1] + c[3]) * h) as usize);
        for y in y0..y1.min(img.height) {
            for x in x0..x1.min(img.width) {
                if y == y0 || y + 1 == y1 || x == x0 || x + 1 == x1 {
                    img.data[y * img.width + x] = [255, 255, 255, 255];
                }
            }
        }
    }
    Ok(img)
}

fn apply_auto(s: &mut DevelopSettings, src: &Rgb32f, info: &SourceInfo) {
    let a = lightcraft_pipeline::auto::auto_tone(src, info, s);
    s.light.exposure = a.exposure;
    s.light.contrast = a.contrast;
    s.light.highlights = a.highlights;
    s.light.shadows = a.shadows;
    s.light.whites = a.whites;
    s.light.blacks = a.blacks;
    s.color.vibrance = a.vibrance;
    s.color.saturation = a.saturation;
}

/// `dir/<stem>-<suffix>.dng`, then `-2`, `-3`… (the candidates for a merge's output).
fn output_names(first: &str, suffix: &str) -> impl Iterator<Item = std::path::PathBuf> {
    let p = std::path::Path::new(first);
    let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Merge".into());
    let suffix = suffix.to_string();
    (1u64..).map(move |k| dir.join(if k == 1 { format!("{stem}-{suffix}.dng") } else { format!("{stem}-{suffix}-{k}.dng") }))
}

/// Parse `merge.*` command parameters into a kind and finishing options.
pub fn parse(id: &str, p: &Value) -> Result<(MergeKind, MergeFinish)> {
    let bad = |m: String| EngineError::BadParams { cmd: id.into(), msg: m };
    let deghost: Deghost = serde_json::from_value(p.get("deghost").cloned().unwrap_or(json!("none"))).map_err(|e| bad(format!("deghost: {e}")))?;
    let hdr = HdrOptions { align: p.get("align").and_then(Value::as_bool).unwrap_or(true), deghost };
    let projection: Projection =
        serde_json::from_value(p.get("projection").cloned().unwrap_or(json!("auto"))).map_err(|e| bad(format!("projection: {e}")))?;
    // the stitch raises a cap below 0.1 MP to 0.1 MP, so a smaller one couldn't be kept: refused, not exceeded
    let max_megapixels = match p.get("maxMegapixels").and_then(Value::as_f64) {
        Some(v) if v > 0.0 && v < MIN_MEGAPIXELS => {
            return Err(bad(format!("maxMegapixels: {v} is below {MIN_MEGAPIXELS} MP, the smallest size limit the stitch keeps")));
        }
        Some(v) if v > 0.0 => v.min(MAX_MEGAPIXELS),
        _ => MAX_MEGAPIXELS,
    };
    let pano = PanoOptions {
        projection,
        boundary_warp: p.get("boundaryWarp").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 100.0),
        auto_crop: p.get("autoCrop").and_then(Value::as_bool).unwrap_or(false),
        fill_edges: p.get("fillEdges").and_then(Value::as_bool).unwrap_or(false),
        // the photos' own resolution unless asked (held to what fits in memory when it runs)
        max_megapixels,
    };
    let kind = match id {
        "merge.hdr" => MergeKind::Hdr { hdr },
        "merge.panorama" => MergeKind::Panorama { pano },
        _ => MergeKind::HdrPanorama { hdr, pano, bracket: p.get("bracket").and_then(Value::as_u64).unwrap_or(0) as usize },
    };
    let finish = MergeFinish {
        auto_settings: p.get("autoSettings").and_then(Value::as_bool).unwrap_or(true),
        stack: p.get("stack").and_then(Value::as_bool).unwrap_or(false),
        show_overlay: p.get("showOverlay").and_then(Value::as_bool).unwrap_or(false),
    };
    Ok((kind, finish))
}

impl Session {
    /// Plan a merge of `ids` (catalog order of the given ids is kept). A photo named more than once is merged once
    /// (issue #1947): it adds nothing to the merge, and each copy would be decoded and held in memory.
    pub fn plan_merge(&self, kind: MergeKind, finish: MergeFinish, ids: &[PhotoId], preview: bool) -> Result<MergeJob> {
        let mut sources = Vec::new();
        let mut sizes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for id in ids.iter().filter(|id| seen.insert(**id)) {
            let p = self.catalog.photo(*id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(*id))?;
            match &p.source {
                Source::File { path } => {
                    sources.push((*id, path.clone()));
                    sizes.push(Some((p.width, p.height)));
                }
                Source::Demo { .. } => return Err(EngineError::Other(format!("{} is a demo photo; Photo Merge needs photo files", p.file_name))),
            }
        }
        if sources.len() < kind.min_photos() {
            return Err(EngineError::Other(format!("select at least {} photos to merge", kind.min_photos())));
        }
        let read: ByteReader = match &self.media.file_bytes {
            Some(r) => r.clone(),
            None => Arc::new(|path: &str| std::fs::read(path).map_err(|e| format!("{path}: {e}"))),
        };
        Ok(MergeJob { kind, finish, sources, preview: preview.then_some(PREVIEW_EDGE), read, sizes, memory: None })
    }

    /// Write a finished (non-preview) merge next to its first source, import it, select it and
    /// apply Auto Settings / the auto crop. Returns `{id, path, …info}`.
    pub fn finish_merge(&mut self, job: &MergeJob, out: MergeOutput) -> Result<Value> {
        let first = &job.sources.first().ok_or_else(|| EngineError::Other("nothing merged".into()))?.1;
        let output_hash = lightcraft_preview::hash_bytes(&out.dng).to_string();
        // Import deduplicates by content. Reuse an existing merge only while its live source has
        // matching bytes; stale, missing or deleted rows fail before another file is published.
        let candidates: Vec<(PhotoId, String, bool)> = self
            .catalog
            .photos()
            .filter_map(|p| {
                if p.content_hash.as_deref() != Some(output_hash.as_str()) {
                    return None;
                }
                let Source::File { path } = &p.source else { return None };
                Some((p.id, path.clone(), p.deleted))
            })
            .collect();
        let valid_existing = candidates
            .iter()
            .find(|(_, path, deleted)| {
                if *deleted {
                    return false;
                }
                let bytes = match &self.media.file_bytes {
                    Some(read) => read(path).ok(),
                    None => std::fs::read(path).ok(),
                };
                bytes.is_some_and(|bytes| lightcraft_preview::hash_bytes(&bytes).to_string() == output_hash)
            })
            .cloned();
        let (id, path, reused) = if let Some((id, path, _)) = valid_existing {
            (id, path, true)
        } else if let Some((id, path, deleted)) = candidates.first() {
            let state = if *deleted { "deleted" } else { "missing or changed" };
            return Err(EngineError::Other(format!(
                "existing merge result {id:?} has a {state} source at {path}; relink or remove it before repeating the merge"
            )));
        } else {
            // A new file under a free name (never replacing one), complete and synced before it appears.
            let path = lightcraft_catalog::safe_file::write_new_unique(&mut output_names(first, job.kind.suffix()), &out.dng)
                .map_err(|e| EngineError::Other(format!("could not write the merged DNG next to {first}: {e}")))?
                .to_string_lossy()
                .to_string();
            let report = match crate::import::import(self, std::slice::from_ref(&path), crate::import::ImportMode::Add) {
                Ok(report) => report,
                Err(e) => {
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
            };
            if let Some(id) = report.imported.first().copied().map(PhotoId) {
                (id, path, false)
            } else {
                let _ = std::fs::remove_file(&path);
                return Err(EngineError::Other(format!("the merged file {path} could not be imported: {:?}", report.failed)));
            }
        };
        if !reused && job.finish.stack {
            let sources: Vec<PhotoId> = job.sources.iter().map(|(p, _)| *p).collect();
            if let Some(op) = self.catalog.stack_with_ops(id, &sources) {
                self.commit("Stack with Sources", op)?;
            }
        }
        self.selection = crate::Selection::single(id);
        if !reused && job.finish.auto_settings {
            self.execute("develop.auto", &json!({}))?;
        }
        if !reused
            && let Some(c) = out.crop
            && let Some(d) = self.develop_of(id)
        {
            let mut d = (*d).clone();
            d.crop.geometry.rect = lightcraft_geom::Rect::from_xywh(c[0], c[1], c[2], c[3]);
            self.set_develop(id, d, "Auto Crop")?;
        }
        let mut info = out.info;
        info["id"] = json!(id.0);
        info["path"] = json!(path);
        info["bytes"] = json!(out.dng.len());
        info["reused"] = json!(reused);
        Ok(info)
    }

    /// Plan, run and finish a merge synchronously (CLI, MCP, control channel).
    pub fn merge_now(&mut self, kind: MergeKind, finish: MergeFinish, ids: &[PhotoId]) -> Result<Value> {
        let job = self.plan_merge(kind, finish, ids, false)?;
        let out = job.run(&|_, _| true).map_err(EngineError::Other)?;
        self.finish_merge(&job, out)
    }
}

#[cfg(test)]
mod inclusion_tests {
    use super::*;

    #[test]
    fn source_ids_keep_their_order_across_nonconsecutive_brackets() {
        let sources = [71, 9, 401, 3, 6, 12].map(|id| (PhotoId(id), format!("{id}.png")));
        let info = pano_source_info(&[2, 0], &[], &sources, 2);
        assert_eq!(info["used"], json!([71, 9, 6, 12]));
        assert_eq!(
            info["omitted"],
            json!([
                {"id": 401, "path": "401.png", "reason": "notRegistered"},
                {"id": 3, "path": "3.png", "reason": "notRegistered"},
            ])
        );
    }
}

#[cfg(test)]
mod tests {
    /// A computer whose memory we can't read is taken to have 8 GB.
    #[test]
    fn unknown_memory_is_taken_as_8_gb() {
        assert_eq!(super::merge_memory(None), super::merge_memory(Some(8 << 30)));
    }

    /// A cap below 0.1 MP, the smallest the stitch keeps, is refused, not exceeded (#3708).
    #[test]
    fn a_max_megapixels_below_the_stitch_minimum_is_refused() {
        use super::{MergeKind, parse};
        use serde_json::json;
        let cap = |p: serde_json::Value| match parse("merge.panorama", &p).map(|(kind, _)| kind) {
            Ok(MergeKind::Panorama { pano }) => Ok(pano.max_megapixels),
            Ok(_) => Err("not a panorama".to_owned()),
            Err(e) => Err(e.to_string()),
        };
        let refused = cap(json!({"maxMegapixels": 0.05})).unwrap_err();
        assert!(refused.contains("maxMegapixels") && refused.contains("0.1 MP"), "{refused}");
        assert_eq!(cap(json!({"maxMegapixels": 0.1})), Ok(0.1));
        assert_eq!(cap(json!({"maxMegapixels": 24.0})), Ok(24.0));
        let max = lightcraft_merge::pano::MAX_MEGAPIXELS;
        assert_eq!(cap(json!({})), Ok(max), "missing: the default");
        assert_eq!(cap(json!({"maxMegapixels": 0})), Ok(max), "0: the default, as before");
        assert_eq!(cap(json!({"maxMegapixels": 1e9})), Ok(max), "held to the maximum");
    }
}
