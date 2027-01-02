//! Render jobs across the Web Worker boundary.
//!
//! A worker is a second wasm instance with its own memory, so an engine [`RenderJob`] (which holds
//! `Arc`s into the main instance) can't be shared. The main thread sends a [`WireJob`] instead:
//! where the pixels come from (the catalog [`Source`]), the develop settings and the request. The
//! worker keeps its own decoded sources ([`WorkerCore`]), reads originals and cached thumbnails
//! from browser storage, renders, and transfers the RGBA bytes back.
//!
//! Thumbnail disk cache on the web: workers read/write `thumbs/<key>.jpg` in browser storage; the
//! main thread keeps the index (sizes, recency) and prunes it to the native cache's budget
//! ([`ThumbIndex`]).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use lightcraft_engine::catalog::{PhotoId, Source};
use lightcraft_engine::develop::{DevelopSettings, EmbeddedLens};
use lightcraft_engine::media::{DecodedShape, DecodedSource, MediaCache, RenderJob, SourceLevel, SourceRef};
use lightcraft_engine::pipeline::imported::{ImportedProfile, ImportedProfiles, ProfileContent};
use lightcraft_engine::pipeline::upright::Solved;
use lightcraft_engine::pipeline::{OutputSpace, Quality, RenderRequest, Rendered, SourceInfo, StageCache};
use lightcraft_preview::{Hash128, Lru, PreviewCache};
use lightcraft_raster::Rgba8;
use serde::{Deserialize, Serialize};

use crate::store::hash_of_path;

/// One render request for a worker.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireJob {
    #[serde(default)]
    pub cache_generation: u64,
    #[serde(default)]
    pub source_identity: Option<String>,
    #[serde(default)]
    pub infrared: bool,
    pub level: SourceLevel,
    pub origin: Source,
    /// Decode the source at most this long.
    pub max_edge: usize,
    /// Resize an already decoded source exactly as the engine's cached-source path does.
    #[serde(default)]
    pub fit_edge: Option<usize>,
    pub raw: bool,
    #[serde(default)]
    pub relative_wb: bool,
    #[serde(default)]
    pub legacy_relative_wb: bool,
    pub as_shot_temp: f64,
    pub as_shot_tint: f64,
    pub lens: Option<EmbeddedLens>,
    /// The original's long edge (`SourceInfo::native_long`).
    #[serde(default)]
    pub native_long: Option<usize>,
    /// The original's exact `(w, h)` (`SourceInfo::native_size`).
    #[serde(default)]
    pub native_size: Option<(usize, usize)>,
    pub settings: Arc<DevelopSettings>,
    pub max_w: usize,
    pub max_h: usize,
    pub draft: bool,
    pub apply_crop: bool,
    /// Thumbnail cache key (hex): read the cached file first if `thumb_cached`, store the result.
    pub thumb: Option<String>,
    pub thumb_cached: bool,
    /// The job wants its render kept as the photo's view preview, and a worker can make it
    /// ([`WorkerCore::keeps_view`] has the last word).
    #[serde(default)]
    pub view: bool,
    /// Reuse the worker's intermediate results for this view (the loupe), like the desktop's
    /// per-slot stage cache: slider drags then only redo what changed.
    pub stages: Option<String>,
    /// The request's diagnostic overlay (`Overlay::to_parts`).
    #[serde(default)]
    pub overlay: (u8, f64),
    /// Render only this window `[x, y, w, h]` of the output `max_w × max_h` describes (a zoomed view).
    #[serde(default)]
    pub window: Option<[usize; 4]>,
    #[serde(default)]
    pub curve_input: Option<lightcraft_engine::pipeline::curve_input::CurveInput>,
    /// The colour space to render into (the scopes' render may ask for another than sRGB); sRGB for a job sent
    /// before the field existed.
    #[serde(default)]
    pub space: OutputSpace,
    /// The imported profile the job renders with, from its snapshot ([`SourceInfo::profiles`]): the worker renders
    /// with it, so its pixels are the ones the job's keys (salted with the profile's fingerprint) stand for. `None`:
    /// the settings use no imported profile (or one this photo's camera can't use, which renders without it).
    #[serde(default)]
    pub profile: Option<WireProfile>,
}

/// An imported profile crossing to a worker: its id and fingerprint, and its content unless the worker already holds
/// it ([`ProfileSlots`]: large tables aren't sent with every job).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireProfile {
    pub id: String,
    /// [`ImportedProfile::fingerprint`], in hex.
    pub fingerprint: String,
    pub content: Option<ProfileContent>,
}

impl WireProfile {
    pub fn fingerprint(&self) -> Option<u128> {
        u128::from_str_radix(&self.fingerprint, 16).ok()
    }

    /// The profile its content describes, checked against its fingerprint.
    fn build(&self) -> Result<Arc<ImportedProfile>, String> {
        let content = self.content.clone().ok_or_else(|| format!("profile {}: its content wasn't sent", self.id))?;
        let mut one = ImportedProfiles::default();
        one.set(&self.id, content.registration()?);
        let p = one.get(&self.id).cloned().ok_or_else(|| format!("profile {}: nothing to render with", self.id))?;
        if Some(p.fingerprint) != self.fingerprint() {
            return Err(format!("profile {}: its content doesn't match its fingerprint", self.id));
        }
        Ok(p)
    }
}

/// How many imported profiles a worker keeps between jobs, by fingerprint.
pub const PROFILE_SLOTS: usize = 4;

/// The profiles a worker holds, least recently used first. The main thread keeps a mirror for each worker (the same
/// rule, touched in the same order: once per job sent to it, as the worker does on receipt), so it sends a profile's
/// content only to a worker that doesn't hold it.
#[derive(Clone)]
pub struct ProfileSlots<T> {
    held: VecDeque<(u128, T)>,
}

impl<T> Default for ProfileSlots<T> {
    fn default() -> Self {
        ProfileSlots { held: VecDeque::new() }
    }
}

impl<T: Clone> ProfileSlots<T> {
    /// The one with fingerprint `fp`, now the most recently used.
    pub fn touch(&mut self, fp: u128) -> Option<T> {
        let i = self.held.iter().position(|(f, _)| *f == fp)?;
        let e = self.held.remove(i)?;
        let v = e.1.clone();
        self.held.push_back(e);
        Some(v)
    }

    /// The one with fingerprint `fp`, as it is.
    pub fn peek(&self, fp: u128) -> Option<T> {
        self.held.iter().find(|(f, _)| *f == fp).map(|(_, v)| v.clone())
    }

    /// Hold `v` as `fp`, the most recently used; the least recently used goes beyond [`PROFILE_SLOTS`].
    pub fn put(&mut self, fp: u128, v: T) {
        self.held.retain(|(f, _)| *f != fp);
        self.held.push_back((fp, v));
        while self.held.len() > PROFILE_SLOTS {
            self.held.pop_front();
        }
    }
}

impl WireJob {
    /// `view`: the slot name, for jobs that keep a stage cache.
    pub fn from_job(job: &RenderJob, thumb_cached: bool, view: &str) -> WireJob {
        let max_edge = match &job.source {
            SourceRef::Demo { max_edge, .. } | SourceRef::File { max_edge, .. } => *max_edge,
            SourceRef::Fit { from, .. } => from.image.width.max(from.image.height),
            SourceRef::Loaded(img) => img.image.width.max(img.image.height),
            SourceRef::Smart { .. } => 2560,
        };
        WireJob {
            cache_generation: job.cache_generation,
            // (a reload reads the file again, also when it finds the content the catalog has)
            source_identity: job.source_key.map(|key| format!("{key}:{}", job.last_read)),
            infrared: match &job.source {
                SourceRef::File { infrared, .. } => *infrared,
                SourceRef::Loaded(src) => src.infrared,
                SourceRef::Fit { from, .. } => from.infrared,
                SourceRef::Smart { .. } | SourceRef::Demo { .. } => false,
            },
            level: job.level,
            origin: job.origin.clone(),
            max_edge,
            fit_edge: match &job.source {
                SourceRef::Fit { max_edge, .. } => Some(*max_edge),
                _ => None,
            },
            raw: job.info.raw,
            relative_wb: job.info.relative_wb,
            legacy_relative_wb: job.info.legacy_relative_wb,
            as_shot_temp: job.info.as_shot_temp,
            as_shot_tint: job.info.as_shot_tint,
            lens: job.info.lens,
            native_long: job.info.native_long,
            native_size: job.info.native_size,
            settings: job.settings.clone(),
            max_w: job.request.max_w,
            max_h: job.request.max_h,
            draft: job.request.quality == Quality::Draft,
            apply_crop: job.request.apply_crop,
            thumb: job.cache.as_ref().map(|(_, k)| k.to_string()),
            thumb_cached,
            // (a worker has neither the denoised picture nor AI Defringe's correction)
            view: job.view_cache.is_some() && job.request.quality == Quality::Full && !job.reads_denoised() && job.ai_defringe.is_none(),
            stages: job.stages.is_some().then(|| view.to_string()),
            overlay: job.request.overlay.to_parts(),
            window: job.request.window.map(|w| [w.x, w.y, w.w, w.h]),
            curve_input: job.curve_input,
            space: job.request.space,
            profile: job.info.profiles.get(&job.settings.profile.id).map(|p| WireProfile {
                id: job.settings.profile.id.clone(),
                fingerprint: format!("{:x}", p.fingerprint),
                content: Some(p.content()),
            }),
        }
    }

    /// Send the profile's content only if the worker whose mirror is `known` doesn't hold it; touch the mirror as the
    /// worker will touch its own on receipt. Call once per job sent, after the post succeeded.
    pub fn ship_profile(&mut self, known: &mut ProfileSlots<()>) {
        let Some(p) = self.profile.as_mut() else { return };
        let Some(fp) = p.fingerprint() else { return };
        if known.touch(fp).is_some() {
            p.content = None;
        } else {
            known.put(fp, ());
        }
    }

    pub fn info(&self) -> SourceInfo {
        SourceInfo {
            raw: self.raw,
            as_shot_temp: self.as_shot_temp,
            as_shot_tint: self.as_shot_tint,
            lens: self.lens,
            relative_wb: self.relative_wb,
            legacy_relative_wb: self.legacy_relative_wb,
            native_long: self.native_long,
            native_size: self.native_size,
            ..Default::default()
        }
    }

    pub fn request(&self) -> RenderRequest {
        RenderRequest {
            max_w: self.max_w,
            max_h: self.max_h,
            exact_size: false,
            quality: if self.draft { Quality::Draft } else { Quality::Full },
            apply_crop: self.apply_crop,
            overlay: lightcraft_engine::pipeline::Overlay::from_parts(self.overlay.0, self.overlay.1),
            // (previews are sRGB; the scopes' render is in the space they measure in. Exports run in-process)
            space: self.space,
            depth: lightcraft_engine::pipeline::OutputDepth::U8,
            omit_deep_preview: false,
            proof: None,
            window: self.window.map(|[x, y, w, h]| lightcraft_engine::pipeline::PixelWindow { x, y, w, h }),
            display: None,
            alpha: false,
            downscale: lightcraft_engine::pipeline::Downscale::Smooth,
        }
    }

    /// The photo's profile chosen by hand, which its raw is decoded with ([`lightcraft_engine::media::RawDecode::lens`]).
    fn chosen_lens(&self) -> Option<EmbeddedLens> {
        self.lens.filter(|l| l.source == lightcraft_engine::develop::LensSource::Chosen)
    }

    /// Identifies the decoded source this job needs.
    fn source_key(&self) -> String {
        match &self.origin {
            Source::File { path } => {
                // (a profile chosen by hand is part of the decode: the camera look is fitted with it)
                let chosen = format!("{:?}", self.chosen_lens());
                format!(
                    "{}:{:?}:{}:{}:{}:{chosen}:{path}",
                    self.cache_generation,
                    self.source_identity,
                    self.max_edge,
                    self.settings.removes_hot_pixels(),
                    self.infrared
                )
            }
            Source::Demo { scene } => format!("{}:{:?}:{}:demo:{scene}", self.cache_generation, self.source_identity, self.max_edge),
        }
    }

    /// Storage key of the cached thumbnail.
    pub fn thumb_key(&self) -> Option<String> {
        self.thumb.as_ref().map(|h| thumb_storage_key(h))
    }
}

pub fn thumb_storage_key(hex: &str) -> String {
    format!("thumbs/{hex}.jpg")
}

/// Decoded sources per worker.
const WORKER_SOURCE_BYTES: usize = 192 << 20;

/// Keep a worker's render as the photo's view preview, unless the one kept is at least that big already (the key
/// doesn't hold the size) or the cache was cleared since the job was made.
pub fn keep_view(cache: &PreviewCache, generation: u64, key: Hash128, image: &Rgba8) {
    if cache.dims(key).is_none_or(|(w, h)| w < image.width || h < image.height) {
        cache.put_at(generation, key, Arc::new(image.clone()));
    }
}

/// What a render worker can take now.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    Free,
    /// Running a job, or still starting.
    Busy,
    Dead,
}

/// (photo, level) → the worker its jobs go back to: the one that decodes it now, or did last.
#[derive(Default)]
pub struct Affinity(HashMap<(PhotoId, SourceLevel), usize>);

impl Affinity {
    /// The worker for a job, or `None` while it should wait. `stages`: the job uses the loupe's stage cache.
    pub fn pick(&mut self, photo: PhotoId, level: SourceLevel, stages: bool, workers: &[WorkerState]) -> Option<usize> {
        let last = self.0.get(&(photo, level)).and_then(|&i| Some((i, *workers.get(i)?)));
        let i = match last {
            Some((i, WorkerState::Free)) => i,
            // a decoded preview-level source, or the loupe's stage cache, is worth waiting for; a
            // thumbnail isn't
            Some((_, WorkerState::Busy)) if level == SourceLevel::Preview || stages => return None,
            _ => workers.iter().position(|w| *w == WorkerState::Free)?,
        };
        // decided here, so the next job for this photo follows even before this one finishes
        self.0.insert((photo, level), i);
        Some(i)
    }

    /// Worker `i` finished a job. One that failed may not have the source, so the photo isn't tied to it.
    pub fn finished(&mut self, photo: PhotoId, level: SourceLevel, i: usize, ok: bool) {
        if ok {
            self.0.insert((photo, level), i);
        } else if self.0.get(&(photo, level)) == Some(&i) {
            self.0.remove(&(photo, level));
        }
    }
}

/// The synchronous part of a worker: decoded-source cache + rendering.
pub struct WorkerCore {
    sources: Lru<String, DecodedSource>,
    media: MediaCache,
    stages: HashMap<String, Arc<StageCache>>,
    /// The imported profiles jobs brought (see [`ProfileSlots`]).
    profiles: ProfileSlots<Arc<ImportedProfile>>,
}

impl Default for WorkerCore {
    fn default() -> Self {
        WorkerCore { sources: Lru::new(WORKER_SOURCE_BYTES), media: MediaCache::default(), stages: HashMap::new(), profiles: ProfileSlots::default() }
    }
}

impl WorkerCore {
    /// Take in the profile a job brings, on its receipt (in the order the jobs were sent, as the main thread's mirror
    /// of this worker was touched): its content held when sent, else the one held made the most recently used.
    pub fn receive_profile(&mut self, job: &WireJob) -> Result<(), String> {
        let Some(p) = &job.profile else { return Ok(()) };
        let fp = p.fingerprint().ok_or_else(|| format!("profile {}: no fingerprint", p.id))?;
        if p.content.is_some() {
            let built = p.build()?;
            self.profiles.put(fp, built);
        } else {
            let _ = self.profiles.touch(fp);
        }
        Ok(())
    }

    /// The job's snapshot of its imported profile: the one held under its fingerprint, else the content sent with it.
    fn job_profiles(&self, job: &WireJob) -> Result<ImportedProfiles, String> {
        let Some(p) = &job.profile else { return Ok(ImportedProfiles::default()) };
        let held = p.fingerprint().and_then(|fp| self.profiles.peek(fp));
        let profile = match held {
            Some(h) => h,
            None if p.content.is_some() => p.build()?,
            None => return Err(format!("profile {}: this worker doesn't hold it", p.id)),
        };
        Ok(ImportedProfiles::only(&p.id, profile))
    }

    /// The content hash of the original to read from storage before [`WorkerCore::render`], if
    /// the job needs one that isn't decoded yet.
    pub fn needs_original(&mut self, job: &WireJob) -> Option<String> {
        if self.sources.get(&job.source_key()).is_some() {
            return None;
        }
        match &job.origin {
            Source::File { path } => hash_of_path(path).map(str::to_string),
            Source::Demo { .. } => None,
        }
    }

    /// Whether the render just made for `job` may be kept as the photo's view preview: not one
    /// without the built-in look its settings name (as in [`RenderJob::run`]).
    pub fn keeps_view(&self, job: &WireJob) -> bool {
        job.view
            && self
                .sources
                .peek(&job.source_key())
                .is_some_and(|src| lightcraft_engine::camera_looks::missing(&job.settings, &src.info_or(job.info()), src.from_proxy).is_none())
    }

    /// Render `job` on the CPU; `original` holds the file's bytes when [`WorkerCore::needs_original`] asked. Also returns
    /// the perspective correction the render worked out ([`Prepared::solved`]).
    pub fn render(&mut self, job: &WireJob, original: Option<&[u8]>) -> Result<(Rendered, Option<Solved>), String> {
        let prepared = self.prepare(job, original)?;
        let rendered = prepared.render(job)?;
        Ok((rendered, prepared.solved(job)))
    }

    /// Decode what `job` renders (or find it decoded), with the view's kept stages.
    pub fn prepare(&mut self, job: &WireJob, original: Option<&[u8]>) -> Result<Prepared, String> {
        let key = job.source_key();
        let src = match self.sources.get(&key).cloned() {
            Some(s) => s,
            None => {
                let src = match (&job.origin, original) {
                    (Source::File { .. }, Some(bytes)) => {
                        let outliers = job.settings.removes_hot_pixels();
                        let infrared = job.infrared;
                        let lens = job.chosen_lens();
                        let with = lightcraft_engine::media::RawDecode { dcp: None, outliers, infrared, lens: lens.as_ref(), ..Default::default() };
                        let (image, info) = lightcraft_engine::files::load_bytes_decoded(bytes, job.max_edge, with)?;
                        if infrared && !info.raw {
                            return Err("infrared requires the original RAW sensor data".into());
                        }
                        DecodedSource { outliers, infrared, lens, ..DecodedSource::new(Arc::new(image), Some(info)) }
                    }
                    (Source::File { path }, None) => return Err(format!("{path}: original not found in browser storage")),
                    (origin @ Source::Demo { .. }, _) => self.media.origin_ref(origin, job.max_edge).load_source()?,
                };
                let cost = src.image.width * src.image.height * 12 + 64;
                self.sources.insert(key, src.clone(), cost);
                src
            }
        };
        let src = match job.fit_edge {
            Some(max_edge) => SourceRef::Fit { from: Box::new(src), max_edge }.load_source()?,
            None => src,
        };
        let shape = src.shape();
        let info = src.info_or(SourceInfo { profiles: self.job_profiles(job)?, ..job.info() });
        let stages = job.stages.as_ref().map(|view| self.stages.entry(view.clone()).or_default().clone());
        // an over-budget brush mask is an error for the caller, not a preview missing its later strokes
        // (the curve's input checks at the diagnostic's own size)
        if job.curve_input.is_none() {
            check_brushes(&src.image, &info, job)?;
        }
        Ok(Prepared { image: src.image, info, stages, shape })
    }
}

fn check_brushes(image: &lightcraft_raster::Rgb32f, info: &SourceInfo, job: &WireJob) -> Result<(), String> {
    #[cfg(test)]
    BRUSH_CHECKS.with(|n| n.set(n.get() + 1));
    lightcraft_engine::pipeline::check_brush_budget(image, info, &job.settings, &job.request())
}

#[cfg(test)]
thread_local! {
    static BRUSH_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A job's decoded source and what rendering it needs besides. Its brush masks are within their budget
/// (but a curve input's, which its render checks), whichever renderer draws it.
pub struct Prepared {
    pub image: Arc<lightcraft_raster::Rgb32f>,
    pub info: SourceInfo,
    pub stages: Option<Arc<StageCache>>,
    /// The shape of the original it was made from, which the main thread can't learn otherwise: the pixels stay here.
    pub shape: Option<DecodedShape>,
}

impl Prepared {
    /// Render `job` on the CPU.
    pub fn render(&self, job: &WireJob) -> Result<Rendered, String> {
        let (src, info, stages) = (&self.image, &self.info, self.stages.as_deref());
        if let Some(input) = job.curve_input {
            return lightcraft_engine::pipeline::curve_input::render(src, info, &job.settings, &job.request(), stages, input);
        }
        let rendered = match stages {
            Some(st) => lightcraft_engine::pipeline::render_cached(src, info, &job.settings, &job.request(), st),
            None => lightcraft_engine::pipeline::render(src, info, &job.settings, &job.request()),
        };
        Ok(self.with_hdr_histogram(job, rendered))
    }

    /// Render `job` on the worker's GPU device by the time `limit` is done, or why the CPU must.
    #[cfg(target_arch = "wasm32")]
    pub async fn render_gpu(&self, job: &WireJob, limit: impl Future<Output = ()>) -> Result<Rendered, lightcraft_gpu::Fallback> {
        if job.curve_input.is_some() {
            return Err(lightcraft_gpu::Fallback::NotTried);
        }
        let r = lightcraft_gpu::web::try_render(&self.image, &self.info, &job.settings, &job.request(), self.stages.as_deref(), limit).await?;
        Ok(self.with_hdr_histogram(job, r))
    }

    /// The perspective correction `job` was rendered with, when its settings only name it
    /// ([`lightcraft_engine::media::RenderResult::solved_upright`]).
    pub fn solved(&self, job: &WireJob) -> Option<Solved> {
        if job.curve_input.is_some() {
            return None;
        }
        Solved::of(&self.image, &self.info, &job.settings)
    }

    /// An HDR edit's histogram shows its HDR range (as on native).
    fn with_hdr_histogram(&self, job: &WireJob, mut rendered: Rendered) -> Rendered {
        if let Some(h) = lightcraft_engine::pipeline::hdr_histogram(&self.image, &self.info, &job.settings, &job.request()) {
            rendered.histogram = h;
        }
        rendered
    }
}

/// The web thumbnail cache's index (main thread): size and last use of every stored thumbnail,
/// pruned like the native disk cache (least recently used first, down to 80 % of the budget).
#[derive(Default, Serialize, Deserialize)]
pub struct ThumbIndex {
    #[serde(default)]
    namespace: u64,
    /// hex key → (bytes, last use).
    entries: HashMap<String, (u64, u64)>,
    clock: u64,
    #[serde(skip)]
    total: u64,
    #[serde(skip)]
    pub dirty: bool,
}

impl ThumbIndex {
    pub fn namespace(&self) -> u64 {
        self.namespace
    }

    /// A persistent new namespace prevents late old workers restoring an invalidated disk hit.
    pub fn cache_key(&self, key: Hash128) -> String {
        if self.namespace == 0 {
            return key.to_string();
        }
        lightcraft_preview::Hasher128::new().str(&key.to_string()).str("cleared").u64(self.namespace).finish().to_string()
    }

    pub fn invalidate(&mut self) -> Vec<String> {
        self.namespace = self.namespace.wrapping_add(1);
        self.total = 0;
        self.dirty = true;
        self.entries.drain().map(|(key, _)| key).collect()
    }
    pub fn from_json(bytes: &[u8]) -> ThumbIndex {
        let mut i: ThumbIndex = serde_json::from_slice(bytes).unwrap_or_else(|e| {
            log::warn!("thumbnail index is unreadable, starting empty: {e}");
            ThumbIndex::default()
        });
        i.total = i.entries.values().map(|e| e.0).sum();
        i
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Is `hex` stored? Counts as a use.
    pub fn touch(&mut self, hex: &str) -> bool {
        self.clock += 1;
        let clock = self.clock;
        match self.entries.get_mut(hex) {
            Some(e) => {
                e.1 = clock;
                self.dirty = true;
                true
            }
            None => false,
        }
    }

    pub fn contains(&self, hex: &str) -> bool {
        self.entries.contains_key(hex)
    }

    pub fn insert(&mut self, hex: &str, bytes: u64) {
        self.clock += 1;
        if let Some(old) = self.entries.insert(hex.to_string(), (bytes, self.clock)) {
            self.total -= old.0;
        }
        self.total += bytes;
        self.dirty = true;
    }

    pub fn remove(&mut self, hex: &str) {
        if let Some(old) = self.entries.remove(hex) {
            self.total -= old.0;
            self.dirty = true;
        }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Over `budget`: drop the least recently used entries down to 80 % of it. Returns the keys
    /// whose files should be deleted.
    pub fn prune(&mut self, budget: u64) -> Vec<String> {
        if self.total <= budget {
            return Vec::new();
        }
        let target = budget / 5 * 4;
        let mut by_age: Vec<(String, u64, u64)> = self.entries.iter().map(|(k, v)| (k.clone(), v.0, v.1)).collect();
        by_age.sort_by_key(|e| e.2);
        let mut out = Vec::new();
        for (k, _, _) in by_age {
            if self.total <= target {
                break;
            }
            self.remove(&k);
            out.push(k);
        }
        out
    }
}

/// Which rendered-thumbnail cache, at which generation, the stored thumbnails ([`ThumbIndex`])
/// belong to (main thread). Clearing the previews bumps the cache's generation, and opening
/// another library replaces the cache: either makes every stored thumbnail obsolete.
pub struct CacheWatch(Option<(Weak<PreviewCache>, u64)>);

impl CacheWatch {
    /// Watch `active`, the session's cache when the workers start: the persisted index belongs
    /// to it at its current generation. (Without this baseline, the first observation after a
    /// clear would only record the cleared generation and keep the obsolete thumbnails.)
    pub fn new(active: &Arc<PreviewCache>) -> CacheWatch {
        CacheWatch(Some((Arc::downgrade(active), active.generation())))
    }

    /// The watched cache, while it's alive.
    pub fn cache(&self) -> Option<Arc<PreviewCache>> {
        self.0.as_ref().and_then(|(cache, _)| cache.upgrade())
    }

    /// `cache` at `generation` is the active one now. If it was cleared or replaced since the
    /// last observation, invalidate `index` and return the keys whose files should be deleted.
    pub fn observe(&mut self, cache: &Arc<PreviewCache>, generation: u64, index: &mut ThumbIndex) -> Vec<String> {
        let changed = self.0.as_ref().is_some_and(|(old, g)| old.as_ptr() != Arc::as_ptr(cache) || *g != generation);
        self.0 = Some((Arc::downgrade(cache), generation));
        if changed { index.invalidate() } else { Vec::new() }
    }
}

/// Hands out the positions that render workers will have in the main thread's worker list.
/// A worker that fails to start gets no position, so the position a callback captures stays the
/// index of its own worker in that list (#229).
#[derive(Debug, Default)]
pub struct WorkerSlots {
    next: usize,
}

impl WorkerSlots {
    /// The position the worker being started will have, if it comes up.
    pub fn peek(&self) -> usize {
        self.next
    }

    /// The worker at [`Self::peek`] came up and was added to the list.
    pub fn commit(&mut self) {
        self.next += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_engine::Session;

    #[test]
    fn curve_input_survives_the_worker_boundary_and_is_not_replaced_by_hdr_output() {
        use lightcraft_engine::pipeline::curve_input::CurveInput;
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        s.execute("develop.curve", &serde_json::json!({"channel":"master", "points":[[0,0],[0.25,0.7],[1,1]]})).unwrap();
        s.execute("develop.hdr", &serde_json::json!({"enabled":true})).unwrap();
        let job = s.thumb_job(id, 128).unwrap().with_curve_input(CurveInput::Master);
        let wire = WireJob::from_job(&job, false, "CurveHistogram");
        let wire: WireJob = serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
        assert_eq!(wire.curve_input, Some(CurveInput::Master));
        assert!(wire.thumb.is_none());
        let native = job.run().rendered.unwrap();
        let remote = WorkerCore::default().render(&wire, None).unwrap().0;
        assert_eq!(native.histogram, remote.histogram);
        assert_eq!(native.image, remote.image);
        assert!(remote.histogram.hdr.is_none(), "the backdrop's axes stay 0..1 for the preview rendition");
        let mut old = serde_json::to_value(&wire).unwrap();
        old.as_object_mut().unwrap().remove("curve_input");
        assert!(serde_json::from_value::<WireJob>(old).unwrap().curve_input.is_none());
    }

    /// The page learns which perspective correction a worker found for settings that only name one.
    #[test]
    fn a_worker_tells_the_correction_it_worked_out() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut settings = (*s.develop_of(id).unwrap()).clone();
        settings.geometry.upright = lightcraft_engine::develop::Upright::Auto;
        let op = lightcraft_engine::catalog::Op::SetDevelop { id, settings: settings.into(), label: "Imported settings".into(), edited: None };
        s.catalog.apply(op).unwrap();
        let job = s.render_job(id, 256, 256, false, true).unwrap();
        let wire = WireJob::from_job(&job, false, "Scopes");
        let (_, remote) = WorkerCore::default().render(&wire, None).unwrap();
        assert!(remote.is_some_and(|solved| solved.fits(&s.develop_of(id).unwrap())));
        assert_eq!(remote, job.run().solved_upright);
    }

    // Issue #229: a failed worker attempt must not shift the positions of the workers after it
    #[test]
    fn a_failed_worker_attempt_leaves_no_gap_in_the_slots() {
        let mut slots = WorkerSlots::default();
        let mut taken = Vec::new();
        for attempt_ok in [false, true, true, true] {
            let i = slots.peek();
            if attempt_ok {
                taken.push(i);
                slots.commit();
            }
        }
        assert_eq!(taken, vec![0, 1, 2]);
    }

    #[test]
    fn clearing_index_changes_disk_namespace_and_survives_restart() {
        let key = lightcraft_preview::hash_bytes(b"thumbnail");
        let mut index = ThumbIndex::default();
        let old = index.cache_key(key);
        assert_eq!(old, key.to_string());
        index.insert(&old, 100);
        assert_eq!(index.invalidate(), vec![old.clone()]);
        let new = index.cache_key(key);
        assert_ne!(old, new);
        index.insert(&new, 100);
        let reopened = ThumbIndex::from_json(&index.to_json());
        assert_eq!(reopened.cache_key(key), new);
        assert!(!reopened.contains(&old));
        assert!(reopened.contains(&new));
    }

    // Issue #323: a worker given a zoomed view's window renders that window, not the whole frame
    #[test]
    fn a_window_job_crosses_the_wire_and_renders_the_same_window() {
        use lightcraft_engine::pipeline::PixelWindow;
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let win = PixelWindow { x: 300, y: 200, w: 160, h: 120 };
        let job = s.region_job(id, 1920, 1280, win, true).unwrap();
        let wire = WireJob::from_job(&job, false, "Region");
        let wire: WireJob = serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
        assert_eq!(wire.request().window, Some(win));
        let mut core = WorkerCore::default();
        let a = core.render(&wire, None).unwrap().0;
        let b = job.run().rendered.unwrap();
        assert_eq!((a.image.width, a.image.height), (160, 120));
        assert_eq!((b.image.width, b.image.height), (160, 120));
        // the worker renders on the CPU; the engine job uses a GPU when the machine has one, which
        // stays within docs/gpu-pipeline.md's bound (≤ 3 LSB per channel) rather than bit-exact
        let max = a.image.data.iter().zip(&b.image.data).flat_map(|(p, q)| (0..3).map(move |c| p[c].abs_diff(q[c]))).max();
        assert!(max.is_some_and(|m| m <= 3), "max channel difference {max:?}");
    }

    /// Give `wire` a visible brush mask past its dab budget: ten far-flung strokes.
    fn add_over_budget_brush(wire: &mut WireJob) {
        use lightcraft_engine::develop::{BrushStroke, Mask, MaskComponent, MaskShape};
        let points = serde_json::from_value(serde_json::json!([{"x": -4000.0, "y": 0.5}, {"x": 4000.0, "y": 0.5}])).unwrap();
        let far = BrushStroke { points, size: 0.05, ..Default::default() };
        let component = MaskComponent { name: None, op: Default::default(), invert: false, shape: MaskShape::Brush { strokes: vec![far; 10] } };
        Arc::make_mut(&mut wire.settings).masks.push(Mask { visible: true, components: vec![component], ..Default::default() });
    }

    /// Review of #7465: the check materializes the strokes, so an edit makes it once, before a renderer is chosen.
    #[test]
    fn a_brush_mask_is_checked_once_before_the_renderer_is_chosen() {
        use lightcraft_engine::develop::MaskShape;
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let mut wire = WireJob::from_job(&s.thumb_job(id, 128).unwrap(), false, "Thumb");
        add_over_budget_brush(&mut wire);
        let mut core = WorkerCore::default();
        assert!(core.prepare(&wire, None).err().is_some_and(|e| e.contains("dabs")), "no renderer sees an over-budget mask");
        for c in Arc::make_mut(&mut wire.settings).masks.iter_mut().flat_map(|m| &mut m.components) {
            if let MaskShape::Brush { strokes } = &mut c.shape {
                strokes.truncate(1);
            }
        }
        BRUSH_CHECKS.with(|n| n.set(0));
        core.prepare(&wire, None).unwrap().render(&wire).unwrap();
        assert_eq!(BRUSH_CHECKS.with(std::cell::Cell::get), 1);
    }

    // an over-budget brush mask is an error for the caller, as on native
    #[test]
    fn an_over_budget_brush_mask_fails_the_render() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let mut wire = WireJob::from_job(&s.thumb_job(id, 128).unwrap(), false, "Thumb");
        add_over_budget_brush(&mut wire);
        let err = WorkerCore::default().render(&wire, None).err().unwrap_or_default();
        assert!(err.contains("dabs"), "{err}");
    }

    // Review of #987: the Tone Curve's input sample fails too, at its own 256 px size, rather than
    // sampling a mask that is missing its later strokes
    #[test]
    fn an_over_budget_brush_mask_fails_the_curve_input_render() {
        use lightcraft_engine::pipeline::curve_input::{CurveInput, EDGE};
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let job = s.thumb_job(id, EDGE).unwrap().with_curve_input(CurveInput::Master);
        let mut wire = WireJob::from_job(&job, false, "CurveHistogram");
        assert_eq!(wire.curve_input, Some(CurveInput::Master));
        add_over_budget_brush(&mut wire);
        let err = WorkerCore::default().render(&wire, None).err().unwrap_or_default();
        assert!(err.contains("dabs"), "{err}");
    }

    // a job from before windows existed has none
    #[test]
    fn a_job_without_a_window_field_has_no_window() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let wire = WireJob::from_job(&s.thumb_job(id, 128).unwrap(), false, "Thumb");
        let mut v = serde_json::to_value(&wire).unwrap();
        v.as_object_mut().unwrap().remove("window");
        let old: WireJob = serde_json::from_value(v).unwrap();
        assert_eq!(old.request().window, None);
    }

    // Review of #5517: a scopes job in another colour space renders in it on a worker too, as in-process; a job sent
    // before the field existed renders sRGB
    #[test]
    fn a_job_in_another_space_renders_in_it_on_a_worker() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let job = s.thumb_job(id, 128).unwrap().with_space(OutputSpace::DisplayP3);
        let wire = WireJob::from_job(&job, false, "Scopes");
        let wire: WireJob = serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
        assert_eq!(wire.request().space, OutputSpace::DisplayP3);
        let mut core = WorkerCore::default();
        let p3 = core.render(&wire, None).unwrap().0;
        // (the CPU reference, as `wire_job_renders_like_the_engine` uses)
        let source = job.source.load_source().unwrap();
        let native = lightcraft_engine::pipeline::render(&source.image, &source.info_or(job.info), &job.settings, &job.request);
        assert_eq!(p3.image.data, native.image.data, "rendered in Display P3, as in-process");
        let mut old = serde_json::to_value(&wire).unwrap();
        old.as_object_mut().unwrap().remove("space");
        let old: WireJob = serde_json::from_value(old).unwrap();
        assert_eq!(old.request().space, OutputSpace::Srgb);
        assert_ne!(core.render(&old, None).unwrap().0.image.data, p3.image.data, "sRGB is another rendering");
    }

    #[test]
    fn wire_job_renders_like_the_engine() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        s.execute("library.select", &serde_json::json!({"ids": [id.0]})).unwrap();
        s.execute("develop.set", &serde_json::json!({"control": "light.exposure", "value": 0.7})).unwrap();
        let job = s.thumb_job(id, 128).unwrap();
        let wire = WireJob::from_job(&job, false, "Thumb");
        // through JSON, as it crosses the worker boundary
        let wire: WireJob = serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
        assert!(wire.thumb.is_some());
        let mut core = WorkerCore::default();
        assert_eq!(core.needs_original(&wire), None, "demo scenes are generated");
        let a = core.render(&wire, None).unwrap().0;
        // The worker uses the CPU. A native thumbnail job may use an already initialized GPU,
        // so exact serialization parity must use the engine's CPU reference (#3778), regardless
        // of test order. The window test above separately checks native CPU/GPU equivalence.
        let source = job.source.load_source().unwrap();
        let b = lightcraft_engine::pipeline::render(&source.image, &source.info_or(job.info), &job.settings, &job.request);
        assert_eq!((a.image.width, a.image.height), (b.image.width, b.image.height));
        assert_eq!(a.image.data, b.image.data);
        assert_eq!(a.histogram, b.histogram);
    }

    /// Review of #7428: a neighbour prepared on a worker is kept as its view preview, unless the worker's picture is
    /// not the one its key stands for.
    #[test]
    fn a_worker_says_whether_its_render_can_be_kept_as_the_view() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let keeps = |job: &RenderJob| {
            let wire = WireJob::from_job(job, false, "Prefetch(0)");
            let wire: WireJob = serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
            let mut core = WorkerCore::default();
            core.render(&wire, None).unwrap();
            core.keeps_view(&wire)
        };
        let browsing = s.neighbour_job(id, 128, 128, true, false).unwrap();
        assert!(keeps(&browsing));
        assert!(!keeps(&s.neighbour_job(id, 128, 128, true, true).unwrap()), "prepared for editing: its view isn't wanted");
        let mut draft = browsing.clone();
        draft.request.quality = Quality::Draft;
        assert!(!keeps(&draft));
        let mut lookless = browsing.clone();
        Arc::make_mut(&mut lookless.settings).profile.id = lightcraft_engine::camera_looks::all()[0].id.clone();
        assert!(!keeps(&lookless), "a demo scene can't have a camera's look");
    }

    /// Review of #7428: a neighbour prepared at a smaller size doesn't replace a larger view preview.
    #[test]
    fn a_smaller_render_does_not_replace_a_larger_view() {
        let cache = PreviewCache::memory(1 << 20);
        let (generation, key) = (cache.generation(), Hash128(1));
        let keep = |w, h| {
            keep_view(&cache, generation, key, &Rgba8::new(w, h));
            cache.dims(key)
        };
        assert_eq!(keep(64, 48), Some((64, 48)));
        assert_eq!(keep(32, 24), Some((64, 48)));
        assert_eq!(keep(128, 96), Some((128, 96)));
        cache.clear();
        assert_eq!(keep(128, 96), None, "a job from before the clear keeps nothing");
    }

    /// Review of #7428: a prefetch that failed on one worker doesn't send the photo's next render there.
    #[test]
    fn a_failed_job_does_not_tie_the_photo_to_its_worker() {
        use WorkerState::{Busy, Free};
        let (photo, level) = (PhotoId(1), SourceLevel::Preview);
        let mut a = Affinity::default();
        assert_eq!(a.pick(photo, level, false, &[Busy, Free]), Some(1));
        assert_eq!(a.pick(photo, level, true, &[Free, Busy]), None, "worth waiting for while it decodes");
        a.finished(photo, level, 1, false);
        assert_eq!(a.pick(photo, level, true, &[Free, Free]), Some(0));
        a.finished(photo, level, 1, false);
        assert_eq!(a.pick(photo, level, true, &[Busy, Free]), None, "a late failure elsewhere changes nothing");
        a.finished(photo, level, 0, true);
        assert_eq!(a.pick(photo, level, true, &[Free, Free]), Some(0));
    }

    /// Issue #7049: the worker keeps the pixels it decodes, so the shape of the file comes back with the render. It
    /// warns of a wrong stored size, unless the photo was reloaded while the worker was busy.
    #[test]
    fn a_worker_render_tells_the_shape_of_the_file() {
        let dir = std::env::temp_dir().join(format!("lightcraft-wire-shape-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.png");
        std::fs::write(&file, crate::store::png_bytes(64, 96)).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &serde_json::json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = lightcraft_engine::catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        let replaced = crate::store::png_bytes(96, 64);
        std::fs::write(&file, &replaced).unwrap();
        let worker = |s: &mut Session, core: &mut WorkerCore, original: &[u8]| {
            let job = s.thumb_job(id, 64).unwrap();
            let wire = WireJob::from_job(&job, false, "Thumb");
            let prepared = core.prepare(&wire, Some(original)).unwrap();
            let (rendered, shape) = (prepared.render(&wire).unwrap(), prepared.shape);
            lightcraft_engine::media::RenderResult {
                request_id: job.request_id,
                source_key: job.source_key,
                last_read: job.last_read,
                photo: job.photo,
                level: job.level,
                key: job.key,
                rendered: Ok(rendered),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                slide_photo: None,
                solved_upright: None,
                // (through JSON, as it crosses the worker boundary)
                decoded: serde_json::from_str(&serde_json::to_string(&shape).unwrap()).unwrap(),
            }
        };
        let late = worker(&mut s, &mut WorkerCore::default(), &replaced);
        s.accept(&late);
        assert!(s.stored_shape_is_wrong(id));
        // the file changes once more, and the reload reads that one: a third shape, so the late render would be seen
        let latest = crate::store::png_bytes(64, 160);
        std::fs::write(&file, &latest).unwrap();
        s.execute("photo.reload", &serde_json::json!({"ids": [id.0]})).unwrap();
        s.accept(&late);
        assert!(!s.stored_shape_is_wrong(id), "the render was made from the file before the reload");
        let now = worker(&mut s, &mut WorkerCore::default(), &latest);
        s.accept(&now);
        assert!(!s.stored_shape_is_wrong(id));

        // replaced again and put back before the reload, which then finds the file the catalog has: neither a late render
        // nor the pixels the worker still holds bring the warning back
        std::fs::write(&file, &replaced).unwrap();
        let mut core = WorkerCore::default();
        let [first, late] = [(); 2].map(|_| worker(&mut s, &mut core, &replaced));
        s.accept(&first);
        assert!(s.stored_shape_is_wrong(id));
        std::fs::write(&file, &latest).unwrap();
        s.execute("photo.reload", &serde_json::json!({"ids": [id.0]})).unwrap();
        s.accept(&late);
        assert!(!s.stored_shape_is_wrong(id), "a render from before the reload");
        let now = worker(&mut s, &mut core, &latest);
        assert_eq!(now.source_key, late.source_key, "the catalog has the same file");
        s.accept(&now);
        assert!(!s.stored_shape_is_wrong(id), "the worker reads the file again");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn worker_reads_originals_once() {
        let bytes = crate::store::png_bytes(64, 48);
        let hash = crate::store::content_hash(&bytes);
        let origin = Source::File { path: crate::store::original_path(&hash, "a.png") };
        let job = WireJob {
            cache_generation: 0,
            source_identity: None,
            infrared: false,
            level: SourceLevel::Thumb,
            origin,
            max_edge: 512,
            fit_edge: None,
            raw: false,
            relative_wb: false,
            legacy_relative_wb: false,
            as_shot_temp: 6500.0,
            as_shot_tint: 0.0,
            lens: None,
            native_long: None,
            native_size: None,
            settings: Arc::new(DevelopSettings::default()),
            max_w: 32,
            max_h: 32,
            draft: false,
            apply_crop: true,
            thumb: None,
            thumb_cached: false,
            view: false,
            stages: Some("Main".into()),
            overlay: (0, 0.0),
            window: None,
            curve_input: None,
            space: OutputSpace::Srgb,
            profile: None,
        };
        let mut core = WorkerCore::default();
        assert_eq!(core.needs_original(&job).as_deref(), Some(hash.as_str()));
        assert!(core.render(&job, None).is_err());
        let r = core.render(&job, Some(&bytes)).unwrap().0;
        assert_eq!(r.image.width, 32);
        assert_eq!(core.needs_original(&job), None, "decoded source is kept");
        let mut reloaded = job.clone();
        reloaded.source_identity = Some("changed content".into());
        assert_eq!(core.needs_original(&reloaded).as_deref(), Some(hash.as_str()), "content reload must not reuse an old decoded source");
        let mut refreshed = job.clone();
        refreshed.cache_generation = 1;
        assert_eq!(core.needs_original(&refreshed).as_deref(), Some(hash.as_str()), "explicit refresh must not reuse the old decoded source");
        let mut infrared = job.clone();
        infrared.infrared = true;
        infrared.raw = true;
        let err = core.render(&infrared, Some(&bytes)).err().unwrap();
        assert!(err.contains("original RAW sensor data"), "{err}");
        assert_eq!(core.needs_original(&infrared).as_deref(), Some(hash.as_str()), "rejected pixels must stay out of the cache");
    }

    /// The persisted index as a restarted page loads it: one stored thumbnail.
    fn persisted_index(key: Hash128) -> (ThumbIndex, String) {
        let mut index = ThumbIndex::default();
        let hex = index.cache_key(key);
        index.insert(&hex, 100);
        (ThumbIndex::from_json(&index.to_json()), hex)
    }

    #[test]
    fn clearing_previews_before_the_first_request_invalidates_stored_thumbnails() {
        let key = lightcraft_preview::hash_bytes(b"thumbnail");
        let (mut index, old) = persisted_index(key);
        let cache = Arc::new(PreviewCache::memory(1 << 20));
        let mut watch = CacheWatch::new(&cache);
        let mut gone = Vec::new();
        // each frame (`Workers::finished`) observes the watched cache, even with no requests
        let mut frame = |watch: &mut CacheWatch, index: &mut ThumbIndex| {
            if let Some(c) = watch.cache() {
                gone.extend(watch.observe(&c, c.generation(), index));
            }
        };
        frame(&mut watch, &mut index); // an empty filtered view: no render request yet
        cache.clear(); // File ▸ Discard Preview Cache
        frame(&mut watch, &mut index);
        // the filter is removed: the first thumbnail request (`Workers::try_start`)
        gone.extend(watch.observe(&cache, cache.generation(), &mut index));
        let disk_key = index.cache_key(key);
        assert!(!index.touch(&disk_key), "the pre-clear thumbnail must not be read back");
        assert_eq!(gone, vec![old.clone()], "the stored file is deleted");
        assert_ne!(disk_key, old, "a fresh namespace: a late old write can't come back");
        assert!(index.dirty, "the invalidated index is saved");
    }

    #[test]
    fn replacing_the_cache_before_the_first_request_invalidates_stored_thumbnails() {
        let key = lightcraft_preview::hash_bytes(b"thumbnail");
        let (mut index, old) = persisted_index(key);
        let first = Arc::new(PreviewCache::memory(1 << 20));
        let mut watch = CacheWatch::new(&first);
        let other = Arc::new(PreviewCache::memory(1 << 20)); // another library, generation 0 again
        assert_eq!(watch.observe(&other, other.generation(), &mut index), vec![old]);
    }

    #[test]
    fn a_normal_start_keeps_stored_thumbnails() {
        let key = lightcraft_preview::hash_bytes(b"thumbnail");
        let (mut index, old) = persisted_index(key);
        let cache = Arc::new(PreviewCache::memory(1 << 20));
        let mut watch = CacheWatch::new(&cache);
        for _ in 0..3 {
            assert!(watch.observe(&cache, cache.generation(), &mut index).is_empty());
        }
        assert_eq!(index.cache_key(key), old);
        assert!(index.touch(&old), "persisted thumbnails survive a restart");
    }

    #[test]
    fn thumb_index_prunes_lru() {
        let mut i = ThumbIndex::default();
        for k in ["a", "b", "c", "d"] {
            i.insert(k, 100);
        }
        assert!(i.touch("a"));
        assert!(!i.touch("zz"));
        assert!(i.prune(1000).is_empty());
        let gone = i.prune(300); // 400 > 300 → down to 240
        assert_eq!(gone, vec!["b".to_string(), "c".to_string()]);
        assert_eq!(i.total(), 200);
        let j = ThumbIndex::from_json(&i.to_json());
        assert_eq!((j.len(), j.total()), (2, 200));
        assert!(j.contains("a") && j.contains("d"));
    }

    /// A profile read from XMP with a colour table, imported into `s` from a file in `dir`; its id.
    fn import_table_profile(s: &mut Session, dir: &std::path::Path) -> String {
        use lightcraft_engine::pipeline::color_table::decode::encode::table;
        let text = table(9, |c| [c[1], c[0], c[2]], (0, 1, 0, 0.0, 2.0));
        let xmp = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:PresetType="Look" crs:UUID="5EB05EB05EB05EB05EB05EB05EB05EB0" crs:SupportsAmount="True" crs:Contrast2012="+20"
   crs:RGBTable="00112233445566778899AABBCCDDEEFF" crs:Table_00112233445566778899AABBCCDDEEFF="{text}">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Web swap</rdf:li></rdf:Alt></crs:Name>
  <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Web wire test</rdf:li></rdf:Alt></crs:Group>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#
        );
        let _ = std::fs::create_dir_all(dir);
        let path = dir.join("web-swap.xmp");
        std::fs::write(&path, xmp).unwrap();
        s.execute("profile.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
        s.lut_profiles.iter().find(|p| p.name == "Web swap").expect("imported").id.clone()
    }

    /// A worker renders a photo that uses an imported profile (its look and colour table) as the main thread's
    /// inline path does: the job's snapshot of the profile crosses the worker boundary, so the pixels the worker
    /// stores under the job's keys (salted with the profile's fingerprint) are the profile's.
    #[test]
    fn a_worker_renders_the_jobs_imported_profile() {
        let dir = std::env::temp_dir().join(format!("lc-web-wire-profile-{}", std::process::id()));
        let mut s = Session::with_demo();
        let profile = import_table_profile(&mut s, &dir);
        let id = s.visible_cloned()[0];
        s.execute("library.select", &serde_json::json!({"ids": [id.0]})).unwrap();
        let plain = s.thumb_job(id, 96).unwrap();
        s.execute("develop.profile", &serde_json::json!({"id": profile, "amount": 100})).unwrap();
        let job = s.thumb_job(id, 96).unwrap();
        let wire: WireJob = serde_json::from_str(&serde_json::to_string(&WireJob::from_job(&job, false, "Thumb")).unwrap()).unwrap();
        let remote = WorkerCore::default().render(&wire, None).unwrap().0;
        let source = job.source.load_source().unwrap();
        let native = lightcraft_engine::pipeline::render(&source.image, &source.info_or(job.info.clone()), &job.settings, &job.request);
        let without = lightcraft_engine::pipeline::render(&source.image, &source.info_or(plain.info.clone()), &plain.settings, &plain.request);
        assert_ne!(native.image.data, without.image.data, "the profile changes the photo");
        assert_eq!(remote.image.data, native.image.data, "the worker renders the profile as the inline path does");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A worker renders a photo that uses an imported `.cube` LUT profile as the main thread's inline path does: the
    /// LUT crosses with the job (a worker instance has no session, so nothing else could give it the table).
    #[test]
    fn a_worker_renders_the_jobs_cube_profile() {
        let dir = std::env::temp_dir().join(format!("lc-web-wire-cube-{}", std::process::id()));
        let pack = dir.join("Web Cube Looks");
        let _ = std::fs::create_dir_all(&pack);
        let mut cube = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    cube += &format!("{g} {r} {}\n", f64::from(b) * 0.3);
                }
            }
        }
        std::fs::write(pack.join("swap.cube"), cube).unwrap();
        let mut s = Session::with_demo();
        let r = s.execute("profile.import", &serde_json::json!({"paths": [pack.to_string_lossy()]})).unwrap();
        let profile = r["imported"][0]["id"].as_str().expect("imported").to_string();
        let id = s.visible_cloned()[0];
        s.execute("library.select", &serde_json::json!({"ids": [id.0]})).unwrap();
        let plain = s.thumb_job(id, 96).unwrap();
        s.execute("develop.profile", &serde_json::json!({"id": profile, "amount": 100})).unwrap();
        let job = s.thumb_job(id, 96).unwrap();
        let mut wire = WireJob::from_job(&job, false, "Thumb");
        assert!(wire.profile.as_ref().is_some_and(|p| p.content.is_some()), "the LUT goes with the job");
        wire.ship_profile(&mut ProfileSlots::default());
        let wire: WireJob = serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
        let mut core = WorkerCore::default();
        core.receive_profile(&wire).unwrap();
        let remote = core.render(&wire, None).unwrap().0;
        let source = job.source.load_source().unwrap();
        let native = lightcraft_engine::pipeline::render(&source.image, &source.info_or(job.info.clone()), &job.settings, &job.request);
        let without = lightcraft_engine::pipeline::render(&source.image, &source.info_or(plain.info.clone()), &plain.settings, &plain.request);
        assert_ne!(native.image.data, without.image.data, "the LUT changes the photo");
        assert_eq!(remote.image.data, native.image.data, "the worker renders the LUT as the inline path does");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The job's profile crosses with its fingerprint and comes out the same (the same fingerprint, rebuilt from its
    /// content); a worker sent it once holds it, so the next job sends only its id and fingerprint and still renders it.
    #[test]
    fn the_jobs_profile_snapshot_crosses_once_with_its_fingerprint() {
        let dir = std::env::temp_dir().join(format!("lc-web-wire-snapshot-{}", std::process::id()));
        let mut s = Session::with_demo();
        let profile = import_table_profile(&mut s, &dir);
        let id = s.visible_cloned()[0];
        s.execute("library.select", &serde_json::json!({"ids": [id.0]})).unwrap();
        s.execute("develop.profile", &serde_json::json!({"id": profile, "amount": 60})).unwrap();
        let job = s.thumb_job(id, 96).unwrap();
        let want = job.info.profiles.get(&profile).unwrap().fingerprint;
        let mut mirror = ProfileSlots::<()>::default();
        let mut core = WorkerCore::default();
        let mut first = WireJob::from_job(&job, false, "Thumb");
        first.ship_profile(&mut mirror);
        let first: WireJob = serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap();
        let sent = first.profile.as_ref().unwrap();
        assert!(sent.content.is_some(), "a worker that doesn't hold it gets its content");
        assert_eq!(sent.build().unwrap().fingerprint, want, "rebuilt from its content: the same fingerprint");
        core.receive_profile(&first).unwrap();
        let a = core.render(&first, None).unwrap().0;
        // again: the worker holds it, so only its id and fingerprint cross
        let mut second = WireJob::from_job(&job, false, "Thumb");
        second.ship_profile(&mut mirror);
        let second: WireJob = serde_json::from_str(&serde_json::to_string(&second).unwrap()).unwrap();
        assert!(second.profile.as_ref().is_some_and(|p| p.content.is_none() && p.fingerprint() == Some(want)));
        assert!(serde_json::to_string(&second).unwrap().len() < serde_json::to_string(&first).unwrap().len());
        core.receive_profile(&second).unwrap();
        assert_eq!(core.render(&second, None).unwrap().0.image.data, a.image.data);
        // a worker that doesn't hold it can't render it from the id alone: an error, never pixels without the profile
        assert!(WorkerCore::default().render(&second, None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
