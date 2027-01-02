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
use lightcraft_merge::pano::{Canvas, MAX_MEGAPIXELS, MIN_MEGAPIXELS};
use lightcraft_merge::{Deghost, Frame, HdrOptions, PanoOptions, Projection};
use lightcraft_pipeline::{Quality, RenderRequest, SourceInfo};
use lightcraft_raster::{Rgb32f, Rgba8};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

mod plan;
use plan::FRAME_BYTES;
pub use plan::PhotoSize;
#[cfg(test)]
pub(crate) use plan::{Forecast, MIN_PLANNED_EDGE};
pub(crate) use plan::{Laid, Photos, fill_unknown, forecast, holds, plan_memory, plan_preview};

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
    /// Refuse what the options alone rule out, before any photo is read: a panorama cap below
    /// 0.1 MP, the smallest the stitch keeps (`parse` refuses it too; a [`MergeKind`] can also be
    /// built directly), and an HDR panorama whose set bracket doesn't divide the photos into at least two
    /// positions, or (a bracket left to EXIF) can't be divided so by any bracket of two or more.
    pub(crate) fn check_before_reading(&self, photos: usize) -> std::result::Result<(), String> {
        let pano = match self {
            MergeKind::Panorama { pano } | MergeKind::HdrPanorama { pano, .. } => pano,
            MergeKind::Hdr { .. } => return Ok(()),
        };
        if pano.max_megapixels > 0.0 && pano.max_megapixels < MIN_MEGAPIXELS {
            return Err(below_least_cap(pano.max_megapixels));
        }
        if let MergeKind::HdrPanorama { bracket, .. } = self
            && *bracket >= 2
            && (!photos.is_multiple_of(*bracket) || photos / *bracket < 2)
        {
            return Err(uneven_brackets(photos, Some(*bracket)));
        }
        // a bracket left to EXIF is one of the sizes that divide the photos into at least two positions
        if let MergeKind::HdrPanorama { bracket: 0 | 1, .. } = self
            && !(2..=photos / 2).any(|b| photos.is_multiple_of(b))
        {
            return Err(uneven_brackets(photos, None));
        }
        Ok(())
    }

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
    /// Each source's size as the catalog has it (read from the file's header at import), so the
    /// merge is planned against its memory before a photo is decoded ([`plan_memory`]); `None`:
    /// read from the file's header when the merge starts.
    pub sizes: Vec<Option<PhotoSize>>,
    /// The memory the merge may use; `None`: [`merge_room`] of this computer (tests set it).
    pub(crate) memory: Option<Memory>,
    /// The user agreed, before the merge started, to a panorama made smaller than
    /// [`MIN_PANORAMA_MEGAPIXELS`] to fit its memory, down to [`MIN_SMALLER_MEGAPIXELS`]
    /// (`fitMemory: true`, or [`MergeJob::agree`]). Without it such a merge is refused.
    pub fit_memory: bool,
    /// The size the user was shown before the merge started ([`MergeJob::agree`]): a merge whose
    /// memory now holds the panorama below it is refused ([`check_agreed`]).
    pub agreed: Option<Agreed>,
}

/// The size a preview's `forecast` named, which the merge started from it is held to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Agreed {
    pub megapixels: f64,
    /// The long edge the forecast has the photos decoded at (`None`: full size), so a panorama
    /// smaller because its photos overlap more than the preview's is told from one memory made smaller.
    pub photo_edge: Option<usize>,
    /// The panorama's size at its photos' own resolution (megapixels), as the forecast estimated it,
    /// if it said: what decoding them smaller still leaves is told from it.
    pub native: Option<f64>,
    /// The size it would have with memory to spare (megapixels), if the forecast said ([`Forecast::full`]).
    pub full: Option<f64>,
    /// The forecast said memory limits the panorama (`limit: "memory"`, which it always says with
    /// `fitMemory`), so the user agreed to that and not to its full size ([`Agreed::least`]).
    pub reduced: bool,
}

impl Agreed {
    /// The smallest canvas (megapixels) still taken for one of `expected`, the size agreed to or the part of it
    /// that its canvas has. One agreed to as made smaller for memory may come out [`AGREED_SLACK`] smaller
    /// still. For any other nobody was asked, so it keeps its full size ([`FULL_SIZE`]).
    pub(crate) fn least_canvas(&self, expected: f64) -> f64 {
        expected * if self.reduced { 1.0 - AGREED_SLACK } else { FULL_SIZE }
    }

    /// The megapixels memory must hold beside the frames of a panorama of `kind` for one of `expected`:
    /// [`Agreed::least_canvas`], and a floor ([`panorama_floor`]): 1 MP for one agreed to as made smaller, which may
    /// so come out under 40 MP, else 40 MP. `own`: its size at its photos' own resolution. The floor is memory's
    /// alone, as without a size agreed to: a canvas a little under it because its photos were decoded a little
    /// smaller is taken as it comes.
    pub(crate) fn least(&self, kind: &MergeKind, expected: f64, own: f64) -> f64 {
        let least = if self.reduced { MIN_SMALLER_MEGAPIXELS } else { MIN_PANORAMA_MEGAPIXELS };
        // no more than the preview's, so it isn't refused for overlapping less; one shown at full size keeps its own
        let own = self.full.map_or(own, |full| own.min(if self.reduced { full } else { full.max(own * FULL_SIZE) }));
        self.least_canvas(expected).max(panorama_floor(plan::asked(kind).min(least), own * 1e6))
    }

    /// The size agreed to (megapixels) that [`Agreed::least_canvas`] is measured from. One shown as full size may already
    /// be a little under it ([`FULL_SIZE`]): its own full size then, so that isn't taken off twice.
    pub(crate) fn size(&self) -> f64 {
        self.full().unwrap_or(self.megapixels)
    }

    /// The size the panorama has with memory to spare, when it was shown at that.
    fn full(&self) -> Option<f64> {
        self.full.filter(|full| !self.reduced && self.megapixels >= full * FULL_SIZE)
    }
}

/// The memory a merge may use (bytes). An allowance based only on guessed RAM guides sizing,
/// but cannot refuse a merge ([`MergeJob::plan`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Memory {
    pub(crate) bytes: f64,
    /// At least one measured bound is available, so the allowance can refuse a merge.
    pub(crate) known: bool,
    pub(crate) limit: Limit,
}

/// Which figure set a merge's memory ([`merge_room`]), so a refusal can say what would raise it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Limit {
    /// The share of this computer's memory ([`merge_memory`]): closing other apps doesn't raise it.
    Total,
    /// Three quarters of the memory available when the merge started. The actual ceiling, when
    /// known, determines whether freeing memory can make a refused merge fit.
    Free { total_ceiling: Option<f64> },
}

impl Memory {
    /// This computer's allowance from [`merge_room`], using its measured total or available RAM.
    /// When neither is available, it uses 8 GiB of total RAM as a sizing estimate.
    fn of_this_computer() -> Memory {
        merge_room(crate::memory::addressable_ram(), crate::memory::available_ram(), crate::memory::budget())
    }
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

/// How a merge decodes its photos ([`MergeJob::plan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Load {
    /// The long edge they are held to (`None`: full size).
    pub(crate) edge: Option<usize>,
    /// Several at once.
    pub(crate) parallel: bool,
    /// Turned upright (panoramas).
    pub(crate) orient: bool,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl MergeJob {
    /// Decode the sources, each held to `edge` on its long side (`None`: full size), several at
    /// once when `parallel` (the demosaic is parallel inside). `check(i, bytes)` runs on each file
    /// before it is decoded.
    fn load(
        &self,
        load: Load,
        check: &(dyn Fn(usize, &[u8]) -> std::result::Result<(), String> + Sync),
        progress: &ProgressFn,
        span: (f32, f32),
    ) -> std::result::Result<Vec<Frame>, String> {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
        let done = AtomicUsize::new(0);
        // set once a progress call asked to cancel: the photos not yet read are then skipped
        let stopped = AtomicBool::new(false);
        let n = self.sources.len();
        let at = |k: usize| span.0 + (span.1 - span.0) * k as f32 / n as f32;
        let one = |(i, (_, path)): (usize, &(PhotoId, String))| {
            if stopped.load(Relaxed) || !progress(at(done.load(Relaxed)), "Reading photos") {
                stopped.store(true, Relaxed);
                return Err("cancelled".to_string());
            }
            let bytes = (self.read)(path)?;
            check(i, &bytes)?;
            // a raw without colour matrices of its own starts from the colour it has when opened alone (#965)
            let f = lightcraft_merge::load_frame_with(
                &bytes,
                load.edge,
                self.preview.is_some(),
                load.orient,
                &crate::camera_preview::starting_colour_tags,
            )
            .map_err(|e| format!("{path}: {e}"));
            let k = done.fetch_add(1, Relaxed) + 1;
            if !progress(at(k), "Reading photos") {
                stopped.store(true, Relaxed);
            }
            f
        };
        // Full-size photos are decoded one at a time: decoding several 60 MP raws at once multiplied the decoders'
        // scratch memory, and a 7-frame bracket ran out of memory. A preview's are too, when several don't fit or it is
        // unplanned.
        if load.parallel { self.sources.par_iter().enumerate().map(one).collect() } else { self.sources.iter().enumerate().map(one).collect() }
    }

    /// The sources' sizes: the catalog's, else the file's header (read, not decoded), else the
    /// largest known ([`fill_unknown`]); `None` when none is known (the merge runs unplanned).
    fn known_sizes(&self, progress: &ProgressFn) -> std::result::Result<Option<Vec<PhotoSize>>, String> {
        let mut sizes = Vec::with_capacity(self.sources.len());
        for (i, (_, path)) in self.sources.iter().enumerate() {
            // a size of a pixel or less, or without its file size, is unknown ([`PhotoSize::new`])
            let given = self.sizes.get(i).copied().flatten().and_then(|s| PhotoSize::new(s.width, s.height, s.bytes));
            sizes.push(match given {
                Some(s) => Some(s),
                None => {
                    if !progress(0.0, "Reading photos") {
                        return Err("cancelled".into());
                    }
                    PhotoSize::from_header(&(self.read)(path)?)
                }
            });
        }
        Ok(fill_unknown(&sizes))
    }

    /// Plan the merge against `memory` before anything is decoded: how the photos are decoded, and
    /// what each was planned at (empty: unplanned). With the memory unknown (a guess) it is planned
    /// the same, but what the guess would refuse runs as it did before merges were planned: a
    /// full-size merge at full size, a preview one photo at a time.
    pub(crate) fn plan(&self, memory: Memory, progress: &ProgressFn) -> std::result::Result<(Load, Vec<PhotoSize>), String> {
        let orient = matches!(self.kind, MergeKind::Panorama { .. });
        let Some(sizes) = self.known_sizes(progress)? else {
            // unplanned: one photo at a time, a preview's too (several full-size decodes at once are
            // what the plan would have had to allow)
            return Ok((Load { edge: self.preview, parallel: false, orient }, Vec::new()));
        };
        let load = match self.preview {
            Some(edge) => {
                let parallel = match plan_preview(&self.kind, &sizes, memory, rayon::current_num_threads()) {
                    Err(_) if !memory.known => false,
                    p => p?,
                };
                Load { edge: Some(edge), parallel, orient }
            }
            None => {
                let edge = match plan_memory(&self.kind, &sizes, memory, self.least()) {
                    Err(_) if !memory.known => None,
                    // the photos themselves no longer fit: there is no size to name ([`check_agreed`])
                    e => e.map_err(|e| self.open_again(e))?,
                };
                let agreed = self.agreed.filter(|_| memory.known);
                let edge = agreed.map_or(edge, |agreed| plan::agreed_edge(&self.kind, &sizes, memory, edge, agreed));
                Load { edge, parallel: false, orient }
            }
        };
        Ok((load, sizes))
    }

    /// The smallest panorama this merge makes to fit its memory, before [`panorama_floor`] lowers
    /// it for a smaller size asked for or smaller photos.
    pub(crate) fn least(&self) -> f64 {
        if self.preview.is_some() || self.fit_memory { MIN_SMALLER_MEGAPIXELS } else { MIN_PANORAMA_MEGAPIXELS }
    }

    /// The memory refusal `e`, of a merge started from its preview's forecast: a new preview says what fits now.
    fn open_again(&self, e: String) -> String {
        if self.agreed.is_some() { format!("{e}, and open the merge again") } else { e }
    }

    /// Start this merge from its preview's `forecast`: it may go under 40 MP when the forecast
    /// needs that (`fitMemory`), and is refused when memory now holds it below the size named.
    /// Memory is measured again when the merge runs. A `null` forecast (none could be made) agrees
    /// to nothing; one that refuses the panorama, or isn't a forecast, is an error, and so is any for
    /// an HDR, which is never made smaller.
    pub fn agree(&mut self, forecast: &Value) -> std::result::Result<(), String> {
        if forecast.is_null() {
            return Ok(());
        }
        if matches!(self.kind, MergeKind::Hdr { .. }) {
            return Err("forecast: only a panorama's merge takes one".into());
        }
        if let Some(why) = forecast.get("refused").and_then(Value::as_str) {
            return Err(why.to_owned());
        }
        let megapixels = forecast.get("megapixels").and_then(Value::as_f64).filter(|mp| *mp > 0.0);
        let megapixels = megapixels.ok_or("forecast: not a merge preview's forecast (no megapixels)")?;
        let photo_edge = match forecast.get("photoEdge").unwrap_or(&Value::Null) {
            Value::Null => None,
            edge => Some(edge.as_u64().filter(|e| *e > 0).ok_or("forecast: photoEdge is not a number of pixels")? as usize),
        };
        self.fit_memory |= forecast.get("fitMemory").and_then(Value::as_bool).unwrap_or(false);
        let native = forecast.get("nativeMegapixels").and_then(Value::as_f64);
        let full = forecast.get("fullMegapixels").and_then(Value::as_f64);
        // `fitMemory` needs no look of its own: a forecast with it always says `memory`
        let reduced = forecast.get("limit").and_then(Value::as_str) == Some("memory");
        self.agreed = Some(Agreed { megapixels, photo_edge, native, full: full.or(native), reduced });
        Ok(())
    }

    /// Run the merge. `progress(fraction, stage)` returns false to cancel.
    pub fn run(&self, progress: &ProgressFn) -> std::result::Result<MergeOutput, String> {
        if self.sources.len() < self.kind.min_photos() {
            return Err(format!("select at least {} photos", self.kind.min_photos()));
        }
        // what can be refused from the options alone is refused before any photo is read
        self.kind.check_before_reading(self.sources.len())?;
        if !progress(0.0, "Reading photos") {
            return Err("cancelled".into());
        }
        let sub = |a: f32, b: f32| move |f: f32, s: &str| progress(a + (b - a) * f, s);
        let memory = self.memory.unwrap_or_else(Memory::of_this_computer);
        // planned before anything is decoded: it runs as it is, with smaller frames (panoramas), or
        // is refused (never on a guessed memory)
        let (load, planned) = self.plan(memory, progress)?;
        // just before each photo is decoded its header is read again, and the plan checked with it
        // (and every photo checked so far): a raw's sensor can be larger than its picture, which the
        // catalog keeps, and a file can have changed since it was imported
        let seen = std::sync::Mutex::new(planned.clone());
        // each photo's own size: its header's, read before its decode, else the catalog's (never a
        // stand-in the plan took for one it didn't know, [`fill_unknown`])
        let real = std::sync::Mutex::new(
            (0..self.sources.len())
                .map(|i| self.sizes.get(i).copied().flatten().and_then(|s| PhotoSize::new(s.width, s.height, s.bytes)))
                .collect::<Vec<_>>(),
        );
        let threads = self.preview.map(|_| if load.parallel { rayon::current_num_threads() } else { 1 });
        let check = |i: usize, bytes: &[u8]| -> std::result::Result<(), String> {
            let header = PhotoSize::from_header(bytes);
            if let Some(now) = header
                && let Some(s) = real.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_mut(i)
            {
                *s = Some(now);
            }
            if !memory.known {
                return Ok(());
            }
            let (Some(&was), Some(now)) = (planned.get(i), header) else { return Ok(()) };
            let mut sizes = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(s) = sizes.get_mut(i) {
                *s = now;
            }
            let Err(e) = holds(&self.kind, &sizes, memory, load.edge, threads) else { return Ok(()) };
            let path = self.sources.get(i).map_or("a photo", |s| s.1.as_str());
            // the cause the user can act on, apart: a file that changed since it was imported
            let e = format!("{path} needs more memory to decode than expected: {e}");
            Err(if changed_since_import(was, now) {
                format!("{e}. It looks changed since it was imported: synchronize its folder, then merge again")
            } else {
                self.open_again(e)
            })
        };
        // the photos' own pixels beside each frame's, when the plan made them smaller
        let reduced = self.preview.is_none() && load.edge.is_some() && planned.len() == self.sources.len();
        let areas = |frames: &[Frame], groups: usize| -> Vec<(f64, f64)> {
            if !reduced {
                return Vec::new();
            }
            let real = real.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let b = (real.len() / frames.len().max(1)).max(1).min(groups.max(1));
            photo_areas(&real, &frames.iter().map(|f| (f.width() * f.height()) as f64).collect::<Vec<_>>(), b)
        };
        // whether a panorama may be made, asked once its stitch has laid out the canvas: at the size agreed
        // to, else at its floor
        let agreed = self.agreed.filter(|_| self.preview.is_none() && memory.known);
        let headers = || seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let own_sizes = || real.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let allowed = |pano: &PanoOptions, fit: &PanoOptions, frame_px: f64, group: usize, areas: &[(f64, f64)], laid: &Canvas| {
            let Some(agreed) = agreed else {
                return check_decoded(pano, frame_px, laid.megapixels, laid.used, areas, memory, self.least());
            };
            let photos = Photos { planned: &planned, headers: &headers(), group };
            let frames = photos.stitched(load.edge);
            let size = |edge| laid.megapixels_at(&photos.scales(edge, &frames));
            let laid = Laid { size: &size, largest: f64::INFINITY, used: laid.used };
            check_agreed(&self.kind, agreed, fit.max_megapixels, load.edge, &photos, &laid, memory)
        };
        // the reference frame's lens corrections (HDR); panoramas carry none
        let mut lens = Vec::new();
        let (image, color, orientation, metadata, baseline, samples, crop, mut info, ghost) = match &self.kind {
            MergeKind::Hdr { hdr } => {
                let frames = self.load(load, &check, progress, (0.0, 0.3))?;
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
                let frames = self.load(load, &check, progress, (0.0, 0.25))?;
                let p = sub(0.25, 0.9);
                let scale = areas(&frames, 1);
                let frame_px = pixels(&frames);
                let each = frame_pixels(&frames);
                let fit = fit_decoded(pano, frame_px, &scale, memory, self.least()).map_err(|e| self.open_again(e))?;
                let check = |laid: &Canvas| allowed(pano, &fit, frame_px, 1, &scale, laid);
                let r = lightcraft_merge::pano::stitch_with_registered(frames, &fit, &p, &check).map_err(err)?;
                let mut info = pano_info(&r, &self.sources, 1, pano, &fit, &scale, memory);
                if self.preview.is_some() {
                    info["forecast"] =
                        forecast_json(&self.kind, &r, &each, &own_sizes(), &Photos { planned: &planned, headers: &headers(), group: 1 }, memory);
                }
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
                let frames = self.load(load, &check, progress, (0.0, 0.2))?;
                let b =
                    if *bracket >= 2 { *bracket } else { detect_bracket(&frames).ok_or("could not detect the bracket size from EXIF; set it")? };
                if !frames.len().is_multiple_of(b) || frames.len() / b < 2 {
                    return Err(uneven_brackets(frames.len(), Some(b)));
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
                let scale = areas(&merged, b);
                let frame_px = pixels(&merged);
                let each = frame_pixels(&merged);
                let fit = fit_decoded(pano, frame_px, &scale, memory, self.least()).map_err(|e| self.open_again(e))?;
                let check = |laid: &Canvas| allowed(pano, &fit, frame_px, b, &scale, laid);
                let r = lightcraft_merge::pano::stitch_with_registered(merged, &fit, &p, &check).map_err(err)?;
                let mut info = pano_info(&r, &self.sources, b, pano, &fit, &scale, memory);
                info["bracket"] = json!(b);
                info["responseCurve"] = json!(response_curve);
                info["linearReason"] = json!(linear_reason);
                if self.preview.is_some() {
                    info["forecast"] =
                        forecast_json(&self.kind, &r, &each, &own_sizes(), &Photos { planned: &planned, headers: &headers(), group: b }, memory);
                }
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

/// Whether a file's header says another photo than the catalog recorded at import: another size
/// (in either orientation: the catalog keeps a photo's size upright, a raw's header before it is
/// turned) or another file size.
pub(crate) fn changed_since_import(catalog: PhotoSize, header: PhotoSize) -> bool {
    let shape = |s: PhotoSize| (s.width.min(s.height), s.width.max(s.height), s.bytes);
    shape(catalog) != shape(header)
}

/// Each stitched frame's photo pixels (the largest of its `group` photos: an HDR panorama's
/// bracket) and its own pixels (`frames`). A photo whose own size isn't known counts as its frame,
/// so `nativeMegapixels` is never made up from the size the plan took for it.
pub(crate) fn photo_areas(real: &[Option<PhotoSize>], frames: &[f64], group: usize) -> Vec<(f64, f64)> {
    real.chunks(group.max(1))
        .zip(frames)
        .map(|(set, &frame)| {
            let photos = set.iter().try_fold(0.0f64, |m, s| s.map(|s| m.max(f64::from(s.width) * f64::from(s.height))));
            (photos.unwrap_or(frame), frame)
        })
        .collect()
}

/// The pixels of each of `frames`.
fn frame_pixels(frames: &[Frame]) -> Vec<f64> {
    frames.iter().map(|f| (f.width() * f.height()) as f64).collect()
}

/// A preview's `forecast`: what the full-size merge of its `photos` is expected to make in `memory`
/// ([`forecast`]), its canvas taken from the preview's stitch (`r`, of frames of `frame_px` pixels) as
/// a stitch of the photos' pixels scales it ([`lightcraft_merge::PanoResult::native_megapixels_at`]).
/// [`Forecast::json`], or `{"refused"}` when not even [`MIN_SMALLER_MEGAPIXELS`] fits; `null` when it can't
/// be told: the computer's memory is unknown (a merge is never refused on a guess), or a photo's own size is
/// (`real`). The plan takes an unknown one for the largest known ([`fill_unknown`]), which is safe to plan
/// with, but would have the user agree to a loss the merge may not make.
pub(crate) fn forecast_json(
    kind: &MergeKind,
    r: &lightcraft_merge::PanoResult,
    frame_px: &[f64],
    real: &[Option<PhotoSize>],
    photos: &Photos,
    memory: Memory,
) -> Value {
    if photos.planned.is_empty() || real.iter().any(Option::is_none) || !memory.known {
        return Value::Null;
    }
    let size = |edge| r.native_megapixels_at(&photos.scales(edge, frame_px));
    // the longest-edge limit, for a canvas of this shape
    let (long, short) = (r.image.width.max(r.image.height) as f64, r.image.width.min(r.image.height) as f64);
    let largest = lightcraft_merge::pano::MAX_EDGE * lightcraft_merge::pano::MAX_EDGE * short / long.max(1.0) / 1e6;
    match forecast(kind, photos, &Laid { size: &size, largest, used: &r.used }, memory) {
        Ok(Some(f)) => f.json(),
        Ok(None) => Value::Null,
        Err(e) => json!({"refused": e}),
    }
}

/// `asked` is what the command asked for, `fit` what ran (held to memory): when the panorama came
/// out smaller than the photos' own resolution, `limit` says why (`memory`, `size`: Lightroom's
/// 512 MP / 65,000 px, or `asked`). `areas`: each stitched frame's photo pixels and its own, when
/// [`plan_memory`] decoded the photos smaller (memory decided that); empty otherwise. `memoryBound`
/// says which figure set the merge's `memory` ([`Limit`]) when `limit` is `memory`: `available`
/// (the memory free when the merge started, which closing other apps can raise) or `total` (this
/// computer's measured total); `null` otherwise, also when only the 8 GiB estimate held it.
pub(crate) fn pano_info(
    r: &lightcraft_merge::PanoResult,
    sources: &[(PhotoId, String)],
    bracket: usize,
    asked: &PanoOptions,
    fit: &PanoOptions,
    areas: &[(f64, f64)],
    memory: Memory,
) -> Value {
    let megapixels = (r.image.width * r.image.height) as f64 / 1e6;
    // the resolution of the photos themselves, and (smaller frames) memory held it to the frames'
    let own = r.native_megapixels_at(&areas.iter().map(|(photo, frame)| (photo / frame).sqrt()).collect::<Vec<_>>());
    let (native, fit_mp) =
        if own > r.native_megapixels { (own, fit.max_megapixels.min(r.native_megapixels)) } else { (r.native_megapixels, fit.max_megapixels) };
    let limit = size_limit(asked.max_megapixels, fit_mp, native, megapixels);
    let memory_bound = memory_bound(limit, memory);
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
        "memoryBound": memory_bound,
    });
    if let (Some(info), Some(geometry)) = (info.as_object_mut(), geometry.as_object()) {
        info.extend(geometry.clone());
    }
    info
}

/// Which measured figure set the merge's memory when `limit` says memory held the panorama
/// ([`pano_info`]); `None` when the allowance was only the 8 GiB estimate (nothing measured).
fn memory_bound(limit: Option<&str>, memory: Memory) -> Option<&'static str> {
    (limit == Some("memory") && memory.known).then_some(match memory.limit {
        Limit::Free { .. } => "available",
        Limit::Total => "total",
    })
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

/// How many times their frames' pixels the photos the panorama used have (`areas`: each stitched
/// frame's photo pixels and its own, [`photo_areas`]; 1 when the photos weren't made smaller).
pub(crate) fn shrunk(used: &[usize], areas: &[(f64, f64)]) -> f64 {
    let (photos, frames) = used.iter().filter_map(|&i| areas.get(i)).fold((0.0, 0.0), |(p, f), &(a, b)| (p + a, f + b));
    if frames > 0.0 { (photos / frames).max(1.0) } else { 1.0 }
}

/// The share of its photos' resolution (of its pixels) from which a panorama counts as full size.
const FULL_SIZE: f64 = 0.98;

/// Why a panorama of `megapixels` came out smaller than its photos' resolution (`native`), if it
/// did: `memory` when [`fit_with_floor`] held it below the size `asked` for, `asked`, or `size`.
pub(crate) fn size_limit(asked: f64, fit: f64, native: f64, megapixels: f64) -> Option<&'static str> {
    let why = if fit < asked && fit < native {
        "memory"
    } else if asked < MAX_MEGAPIXELS && asked < native {
        "asked"
    } else {
        "size"
    };
    (megapixels < native * FULL_SIZE).then_some(why)
}

/// Peak memory of a panorama per pixel of its output (bytes), measured as the peak resident size
/// of synthetic stitches of 20–81 MP from 38–154 MP of photos, rounded up from the smaller ones
/// (the larger need less): while the photos are projected they are still held, beside the tiles
/// ([`PANO_TILE_BYTES`] on top of the photos' own 12 bytes a pixel); the blend that follows, the
/// photos freed, peaks at [`PANO_BLEND_BYTES`]. Writing the DNG takes less than either.
const PANO_TILE_BYTES: f64 = 36.0;
const PANO_BLEND_BYTES: f64 = 68.0;

/// What a merge may use of the computer's memory ([`crate::memory::addressable_ram`]: a cgroup's or
/// Windows job's memory limit when smaller): three quarters of it (the rest is the system's and
/// the other apps'), less the app's own memory budget (its caches).
fn merge_memory(ram: Option<usize>, budget: usize) -> f64 {
    // 8 GiB is the sizing estimate when neither total nor available RAM can be measured
    let ram = ram.map_or((8_u64 << 30) as f64, |bytes| bytes as f64);
    (ram * 0.75 - budget as f64).max(0.0)
}

/// A merge can be capped by [`merge_memory`] of measured total RAM or by three quarters of the
/// memory measured when the merge starts ([`crate::memory::available_ram`], issue #6237).
/// When both are known, the smaller bound applies. When neither is known, 8 GiB of total RAM guides sizing.
/// The quarter left over gives the app's caches, the system and other apps headroom for growth.
/// The available figure already accounts for memory the caches hold.
pub(crate) fn merge_room(total: Option<usize>, available: Option<u64>, budget: usize) -> Memory {
    let ceiling = merge_memory(total, budget);
    let total_ceiling = total.map(|_| ceiling);
    if let Some(free) = available.map(|bytes| bytes as f64 * 0.75)
        && total_ceiling.is_none_or(|total| free < total)
    {
        return Memory { bytes: free, known: true, limit: Limit::Free { total_ceiling } };
    }
    Memory { bytes: ceiling, known: total.is_some(), limit: Limit::Total }
}

/// The panorama size (megapixels) that fits in `room` bytes (the merge's memory, [`merge_room`])
/// beside its photos (`frame_px` pixels, 12 bytes each, loaded already): five 51 MP photos may
/// make up to 166 MP on a 16 GB computer, 355 MP on 32 GB.
fn memory_fit(frame_px: f64, room: f64) -> f64 {
    ((room - frame_px * FRAME_BYTES) / PANO_TILE_BYTES).min(room / PANO_BLEND_BYTES) / 1e6
}

/// `pano` with its size held to what fits in `memory` ([`memory_fit`]). Never above what was
/// asked. Between the floor ([`panorama_floor`]) and the full size the result says `limit:
/// "memory"`. A memory that holds no panorama at all (zero, negative or NaN) is refused here,
/// before the photos are stitched; whether it holds the floor is [`check_floor`]'s to say once the
/// stitch has laid out its canvas (issue #3708: the floor used to be kept whatever the memory, and
/// a 40 MP stitch peaks near 2.7 GB, more than a small computer or a memory limit allows; a
/// refusal is preferred to a panorama quietly far below it).
pub(crate) fn fit_in_memory(pano: &PanoOptions, frame_px: f64, memory: Memory) -> std::result::Result<PanoOptions, String> {
    let fits = memory_fit(frame_px, memory.bytes);
    // a NaN `fits` (a NaN byte count) is refused too
    if fits.is_nan() || fits <= 0.0 {
        return Err(floor_refusal(panorama_floor(pano.max_megapixels, frame_px), frame_px, memory, fits));
    }
    Ok(PanoOptions { max_megapixels: pano.max_megapixels.min(fits), ..pano.clone() })
}

/// Refuses a panorama whose memory can't hold its floor, naming the memory it needs and has. The
/// floor ([`panorama_floor`]) is held to the panorama's own size, `canvas_mp` megapixels at its
/// photos' resolution, which the stitch knows once its canvas is laid out: photos that overlap make
/// one smaller than the sum of their pixels (`frame_px`), and a panorama is no larger than its
/// canvas, so one that fits its memory isn't refused for photos it doesn't repeat.
pub(crate) fn check_floor(pano: &PanoOptions, frame_px: f64, memory: Memory, canvas_mp: f64) -> std::result::Result<(), String> {
    fit_with_floor(pano, frame_px, panorama_floor(pano.max_megapixels, canvas_mp * 1e6), memory).map(|_| ())
}

/// [`fit_in_memory`], refused when its memory can't hold `floor` (megapixels): the floor
/// [`check_floor`] finds from the canvas, or one the merge's plan takes before there is one.
pub(crate) fn fit_with_floor(pano: &PanoOptions, frame_px: f64, floor: f64, memory: Memory) -> std::result::Result<PanoOptions, String> {
    let fits = memory_fit(frame_px, memory.bytes);
    // a NaN `fits` (a NaN byte count) is refused too
    if fits.is_nan() || fits < floor {
        return Err(floor_refusal(floor, frame_px, memory, fits));
    }
    fit_in_memory(pano, frame_px, memory)
}

/// The peak (bytes) of stitching a panorama of `mp` megapixels from frames of `frame_px` pixels.
fn stitch_bytes(frame_px: f64, mp: f64) -> f64 {
    (frame_px * FRAME_BYTES + mp * 1e6 * PANO_TILE_BYTES).max(mp * 1e6 * PANO_BLEND_BYTES)
}

/// The refusal of a panorama whose memory (`fits` megapixels) can't hold its `floor`.
fn floor_refusal(floor: f64, frame_px: f64, memory: Memory, fits: f64) -> String {
    let need = stitch_bytes(frame_px, floor);
    format!(
        "not enough memory for this panorama: at {} MP, the smallest it is made, it needs about {:.0} MB, its photos included, but {}",
        round_megapixels(floor),
        mb(need).ceil(),
        memory.refusal(need, &pano_remedy(floor, fits))
    )
}

impl Memory {
    fn refusal(self, need: f64, remedy: &str) -> String {
        let room = mb(self.bytes.max(0.0)).floor();
        match self.limit {
            Limit::Total => format!("the merge's budget is {room:.0} MB (three quarters of this computer's memory, less the app's caches); {remedy}"),
            Limit::Free { total_ceiling } => {
                let free = if need > self.bytes && total_ceiling.is_some_and(|ceiling| need <= ceiling) {
                    "free some memory, by closing other apps, or "
                } else {
                    ""
                };
                format!("the merge may use about {room:.0} MB (three quarters of the memory available when it started); {free}{remedy}")
            }
        }
    }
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

/// The pixels of the photos decoded as frames of `frame_px` pixels (`areas`: each stitched frame's
/// photo pixels and its own, [`photo_areas`]; empty: the frames are the photos' size).
fn photo_pixels(frame_px: f64, areas: &[(f64, f64)]) -> f64 {
    if areas.is_empty() { frame_px } else { areas.iter().map(|a| a.0).sum() }
}

/// The options a panorama's floor follows ([`panorama_floor`] of their `max_megapixels`): `pano`'s,
/// at most `least` ([`MergeJob::least`]).
fn floor_options(pano: &PanoOptions, least: f64) -> PanoOptions {
    PanoOptions { max_megapixels: pano.max_megapixels.min(least), ..pano.clone() }
}

/// [`fit_in_memory`] for decoded frames of `frame_px` pixels (`areas`: [`photo_pixels`]). On a
/// guessed memory ([`Memory::known`]) a panorama is made no smaller than the floor of its photos'
/// pixels, as before merges were planned: they stand for its own size until the stitch lays out
/// its canvas, and are never fewer, so that is never under its real floor.
fn fit_decoded(pano: &PanoOptions, frame_px: f64, areas: &[(f64, f64)], memory: Memory, least: f64) -> std::result::Result<PanoOptions, String> {
    if memory.known {
        return fit_in_memory(pano, frame_px, memory);
    }
    let floor = panorama_floor(floor_options(pano, least).max_megapixels, photo_pixels(frame_px, areas));
    // `max` ignores a NaN fit
    Ok(PanoOptions { max_megapixels: pano.max_megapixels.min(memory_fit(frame_px, memory.bytes).max(floor)), ..pano.clone() })
}

/// [`check_floor`] for a stitch of decoded frames of `frame_px` pixels whose canvas has `canvas_mp`
/// megapixels at their resolution: the floor follows its size at the photos' own resolution
/// (`used` and `areas`, [`shrunk`]), so frames the plan made smaller don't lower it, and is at
/// most `least` ([`floor_options`]). Never refused on a guessed memory ([`fit_decoded`]).
pub(crate) fn check_decoded(
    pano: &PanoOptions,
    frame_px: f64,
    canvas_mp: f64,
    used: &[usize],
    areas: &[(f64, f64)],
    memory: Memory,
    least: f64,
) -> std::result::Result<(), String> {
    if !memory.known {
        return Ok(());
    }
    // Only registered frames contribute to the canvas, but all frames remain allocated.
    let own_mp = canvas_mp * shrunk(used, areas);
    check_floor(&floor_options(pano, least), frame_px, memory, own_mp)
}

/// How far under the smaller size agreed to (a share of its pixels) a merge may still make its panorama
/// ([`Agreed::least`]): the free memory measured when it starts is never quite what the preview measured.
pub(crate) const AGREED_SLACK: f64 = 0.1;

/// Refuse a panorama that memory holds below the size its user agreed to ([`Agreed`]), in place of
/// [`check_decoded`]'s floor. Its canvas (`laid`) comes from photos decoded at most `edge`, and `fit`
/// megapixels of it fit in `memory`. Only memory counts: photos overlapping more than in the preview
/// make a smaller canvas whatever the memory, so the size agreed to is held to the one this canvas has
/// with the photos decoded as the forecast had them. A preview that showed its full size agreed to no loss, so there
/// this canvas's own full size counts, also where photos overlapping less make it larger than the preview's. How far
/// under that it may come out is [`Agreed::least_canvas`], and what memory must hold [`Agreed::least`]. The refusal
/// names the size that fits now.
pub(crate) fn check_agreed(
    kind: &MergeKind,
    agreed: Agreed,
    fit: f64,
    edge: Option<usize>,
    photos: &Photos,
    laid: &Laid,
    memory: Memory,
) -> std::result::Result<(), String> {
    let full = agreed.full();
    let expected = plan::asked(kind).min(match full {
        // its photos' own resolution counts, though the forecast had them decoded a little smaller
        Some(_) => (laid.size)(None),
        None => agreed.size().min((laid.size)(agreed.photo_edge)),
    });
    // photos decoded as the forecast had them make the canvas they make: that isn't memory that has dropped. Not so
    // where this canvas's full size is larger than the one shown: what they fall short of that, nobody was asked
    let as_shown = (laid.size)(agreed.photo_edge);
    let least = agreed.least_canvas(expected);
    let least = if full.is_some_and(|full| expected > full) { least } else { least.min(as_shown) };
    // its own size as the forecast and a merge without one estimate it ([`check_decoded`])
    let own = (laid.size)(edge) * shrunk(laid.used, &photos.areas(edge));
    if (laid.size)(edge) >= least && fit >= agreed.least(kind, expected, own) {
        return Ok(());
    }
    // the forecast's photos, unless they can't make that size
    let from = agreed.photo_edge.filter(|_| as_shown >= least);
    let need = plan::need(kind, photos.headers, from).0.max(stitch_bytes(photos.stitched(from).iter().sum(), expected));
    let (now, remedy) = match forecast(kind, photos, laid, memory) {
        Ok(Some(f)) => {
            // a preview that would show its full size again asks for no smaller one: there is nothing to accept there
            let asks = full.is_none_or(|full| f.megapixels < agreed.least(kind, full, full));
            let remedy = if asks { "accept that size".to_owned() } else { pano_remedy(expected, f.megapixels) };
            (format!("it would be about {} MP now", round_megapixels(f.megapixels)), remedy)
        }
        _ => ("it can't be made at any size now".to_owned(), "merge fewer or smaller photos".to_owned()),
    };
    let (size, shown) = (round_megapixels(expected), round_megapixels(agreed.megapixels));
    let at = if full.is_some_and(|full| size > round_megapixels(full)) {
        format!("{size} MP, its full size, more than the {shown} MP its preview showed")
    } else {
        format!("{shown} MP, the size its preview showed")
    };
    Err(format!("not enough memory for this panorama at about {at}: {now}, as {}, and open the merge again", memory.refusal(need, &remedy)))
}

/// The smallest a panorama is made to fit its memory (megapixels): [`MIN_PANORAMA_MEGAPIXELS`],
/// or less when less was `asked` for (`min` ignores a NaN one; never under the 0.1 MP cap the
/// stitch keeps at the least, [`MIN_MEGAPIXELS`]), or when the panorama's own pixels (`own_px`, its
/// canvas at its photos' resolution, known once the stitch lays it out) are fewer, even under
/// 0.1 MP: the stitch never scales photos up, so a floor above them couldn't be made.
pub(crate) fn panorama_floor(asked: f64, own_px: f64) -> f64 {
    MIN_PANORAMA_MEGAPIXELS.min(asked).max(MIN_MEGAPIXELS).min(own_px / 1e6)
}

/// The refusal of an HDR panorama of `photos` that don't split into two or more brackets of
/// `bracket` photos (`None`: left to EXIF, of any one size of two or more), in countable terms.
fn uneven_brackets(photos: usize, bracket: Option<usize>) -> String {
    match bracket {
        Some(b) => format!(
            "{photos} photos can't be split into brackets of {b}: an HDR panorama needs two or more brackets of the same size, so a multiple of {b} photos, at least {}",
            b.saturating_mul(2)
        ),
        None => format!(
            "{photos} photos can't be split into two or more brackets of the same size, two photos or more each: an HDR panorama needs 4, 6, 8, 9, 10 or another such number of photos"
        ),
    }
}

/// The refusal of a `maxMegapixels` of `v`, below [`MIN_MEGAPIXELS`] (the stitch would raise it).
fn below_least_cap(v: f64) -> String {
    format!("maxMegapixels: {v} is below {MIN_MEGAPIXELS} MP, the smallest size limit the stitch keeps")
}

/// `mp` megapixels as the refusals name them: to 0.1 MP, or two significant digits below 0.1 MP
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

/// The smallest panorama [`fit_with_floor`] plans (megapixels): the size every panorama had before
/// it followed its photos' resolution. A merge whose memory can't hold it (or the smaller
/// [`panorama_floor`]) is refused rather than made smaller, unless the user agreed to that
/// ([`MergeJob::fit_memory`]).
pub(crate) const MIN_PANORAMA_MEGAPIXELS: f64 = 40.0;

/// The floor (megapixels) of a panorama that may be made smaller than [`MIN_PANORAMA_MEGAPIXELS`]
/// (or less, as [`panorama_floor`] allows): a preview's, which shows how the merge will look rather
/// than being refused for the floor of the panorama it previews, and a merge's whose user agreed to
/// a smaller panorama ([`MergeJob::fit_memory`]).
pub(crate) const MIN_SMALLER_MEGAPIXELS: f64 = 1.0;

/// Bytes in MB (MiB).
fn mb(bytes: f64) -> f64 {
    bytes / (1u64 << 20) as f64
}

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
        Some(v) if v > 0.0 && v < MIN_MEGAPIXELS => return Err(bad(below_least_cap(v))),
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
    /// (issue #1947): it adds nothing to the merge, and each copy would be decoded and held in memory. So is a photo
    /// named along with its virtual copies, which are the same file ([`lightcraft_catalog::Catalog::one_per_file`]).
    pub fn plan_merge(&self, kind: MergeKind, finish: MergeFinish, ids: &[PhotoId], preview: bool) -> Result<MergeJob> {
        self.plan_merge_asked(kind, finish, ids, &[], preview)
    }

    /// [`Session::plan_merge`] of `ids`, with the photos of `asked` checked as well as those of `ids`. A bracket set is
    /// planned from its frames, one photo per file ([`lightcraft_catalog::Catalog::bracket_sets`]), and `asked` holds the
    /// photos of those files that were asked for in the frames' place (a virtual copy for its photo): they are no more
    /// merged, but their settings still count.
    pub fn plan_merge_asked(&self, kind: MergeKind, finish: MergeFinish, ids: &[PhotoId], asked: &[PhotoId], preview: bool) -> Result<MergeJob> {
        let mut sources = Vec::new();
        let mut sizes = Vec::new();
        // every photo named is checked, not only the one kept per file: a virtual copy has settings of its own, and the
        // merged file is made from the same file whichever of the two is kept (as Convert to DNG checks them all)
        for id in ids.iter().chain(asked) {
            let p = self.catalog.photo(*id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(*id))?;
            if crate::media::uses_infrared(p, &p.develop) {
                let name = p.copy_name.as_deref().unwrap_or(&p.file_name);
                return Err(EngineError::Other(format!(
                    "a merged DNG cannot preserve the Infrared camera look on {name} (photo {}): turn off Infrared camera look on the photos before merging",
                    id.0
                )));
            }
        }
        for id in &self.catalog.one_per_file(ids) {
            let p = self.catalog.photo(*id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(*id))?;
            match &p.source {
                Source::File { path } => {
                    sources.push((*id, path.clone()));
                    sizes.push(PhotoSize::new(p.width, p.height, p.file_size));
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
        Ok(MergeJob { kind, finish, sources, preview: preview.then_some(PREVIEW_EDGE), read, sizes, memory: None, fit_memory: false, agreed: None })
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

    /// Plan, run and finish a merge synchronously (CLI, MCP, control channel), the photos of `asked`
    /// checked too ([`Session::plan_merge_asked`]).
    pub fn merge_now_asked(&mut self, kind: MergeKind, finish: MergeFinish, ids: &[PhotoId], asked: &[PhotoId]) -> Result<Value> {
        let job = self.plan_merge_asked(kind, finish, ids, asked, false)?;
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
    const MIB: usize = 1 << 20;
    const TOTAL: usize = 2048 * MIB;
    const BUDGET: usize = 256 * MIB;

    #[test]
    fn unknown_memory_is_taken_as_8_gib() {
        let memory = super::merge_room(None, None, 0);
        assert_eq!(memory.bytes, (6_u64 << 30) as f64);
        assert!(!memory.known);
    }

    #[test]
    fn less_available_memory_reduces_merge_room() {
        let room = |free| super::merge_room(Some(TOTAL), Some(free), BUDGET);
        let small = room((512 * MIB) as u64);
        assert!(small.bytes < room((1024 * MIB) as u64).bytes);
        assert_eq!(small.bytes, super::merge_memory(Some(512 * MIB), 0), "cache usage is already reflected in available RAM");
        assert_eq!(small.limit, super::Limit::Free { total_ceiling: Some(super::merge_memory(Some(TOTAL), BUDGET)) });
    }

    #[test]
    fn a_result_held_by_memory_says_which_figure_set_it() {
        let free = super::merge_room(Some(TOTAL), Some((512 * MIB) as u64), BUDGET);
        let total = super::merge_room(Some(TOTAL), None, BUDGET);
        assert_eq!(super::memory_bound(Some("memory"), free), Some("available"));
        assert_eq!(super::memory_bound(Some("memory"), total), Some("total"));
        for other in [None, Some("asked"), Some("size")] {
            assert_eq!(super::memory_bound(other, free), None);
        }
        let guess = super::merge_room(None, None, BUDGET);
        assert!(!guess.known);
        assert_eq!(super::memory_bound(Some("memory"), guess), None, "an estimate is not a measured figure");
    }

    #[test]
    fn missing_available_memory_keeps_the_merge_budget() {
        let fallback = super::merge_room(Some(TOTAL), None, BUDGET);
        assert!(fallback.bytes > super::merge_room(Some(TOTAL), Some((512 * MIB) as u64), BUDGET).bytes);
        assert_eq!(fallback.bytes, super::merge_memory(Some(TOTAL), BUDGET));
        assert_eq!(fallback.limit, super::Limit::Total);
    }

    #[test]
    fn plentiful_available_memory_cannot_raise_the_measured_merge_budget() {
        let capped = super::merge_room(Some(TOTAL), Some(TOTAL as u64), BUDGET);
        assert!(capped.bytes > super::merge_room(Some(TOTAL), Some((1536 * MIB) as u64), BUDGET).bytes);
        assert_eq!(capped.bytes, super::merge_memory(Some(TOTAL), BUDGET));
        assert_eq!(capped.limit, super::Limit::Total);
        let available_only = super::merge_room(None, Some(12_u64 << 30), BUDGET);
        assert!(available_only.bytes > super::merge_room(None, None, BUDGET).bytes, "guessed RAM cannot cap measured availability");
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
