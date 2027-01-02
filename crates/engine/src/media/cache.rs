use super::settings_hash::SettingsHashes;
use super::source::{DecodedSource, DenoiseSpec, PairLoader, RENDERED_MEM_BYTES, SourceLevel, SourceRef, THUMB_SOURCE_BYTES};
use super::{Arc, DcpProfile, DevelopSettings, HashMap, Hasher128, Lru, MediaCache, Photo, PhotoId, PreviewCache, Rgb32f, Source, SourceInfo};
use lightcraft_develop::EmbeddedLens;
use lightcraft_preview::WriteGate;
use std::time::Duration;

const FULL_SOURCE_GRACE: Duration = Duration::from_secs(2);

pub(super) struct FullSource {
    photo: PhotoId,
    source: DecodedSource,
    tick: u64,
    expires_at: Option<Duration>,
    protect_reversal: bool,
}

/// The photos that have a cached denoised picture for the denoise model in use. Only memory: nothing here touches the
/// file system, so it can be asked on the UI thread.
#[derive(Default)]
pub struct DenoiseIndex {
    ready: std::collections::HashMap<PhotoId, DenoiseSpec>,
    /// Reads the pictures (`None`: this build cannot, and nothing is ever ready).
    pub loader: Option<PairLoader>,
}

impl DenoiseIndex {
    /// What to load for `id` besides its plain picture, and how.
    pub fn get(&self, id: PhotoId) -> Option<(&DenoiseSpec, &PairLoader)> {
        self.ready.get(&id).zip(self.loader.as_ref())
    }

    pub fn spec(&self, id: PhotoId) -> Option<&DenoiseSpec> {
        self.ready.get(&id)
    }

    pub fn set(&mut self, id: PhotoId, spec: DenoiseSpec) {
        self.ready.insert(id, spec);
    }

    pub fn remove(&mut self, id: PhotoId) -> bool {
        self.ready.remove(&id).is_some()
    }

    pub fn clear(&mut self) {
        self.ready.clear();
    }

    pub fn len(&self) -> usize {
        self.ready.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ready.is_empty()
    }

    pub fn ids(&self) -> Vec<PhotoId> {
        let mut v: Vec<PhotoId> = self.ready.keys().copied().collect();
        v.sort();
        v
    }
}

impl Default for MediaCache {
    fn default() -> Self {
        let budget = crate::memory::cache_share(crate::memory::budget());
        MediaCache {
            settings_hashes: SettingsHashes::default(),
            thumbs: Lru::new(THUMB_SOURCE_BYTES.min(budget)),
            previews: Vec::new(),
            unmeasurable_scans: HashMap::new(),
            shapes: HashMap::new(),
            built_shapes: Default::default(),
            full: Vec::new(),
            wb_held: None,
            profiles_key: None,
            full_capacity: 1,
            full_capacity_lowered: false,
            full_demand: Default::default(),
            next_full_demand: Default::default(),
            preview_capacity: 0,
            budget,
            file_loader: None,
            reduced_loader: None,
            look_loader: None,
            file_probe: None,
            header_probe: None,
            frame_probe: None,
            preview_loader: None,
            online_only: crate::cloud_files::path_is_placeholder,
            file_bytes: None,
            smart_dir: None,
            smart_folder_epoch: Default::default(),
            availability: Default::default(),
            smart_availability: Default::default(),
            scenes: Vec::new(),
            rendered: Arc::new(PreviewCache::memory(rendered_budget(budget))),
            denoise: DenoiseIndex::default(),
            camera_profiles: HashMap::new(),
            imported_profiles: Default::default(),
        }
    }
}

/// A batch can finish after the preview has changed. Remember which pixels
/// failed without retaining the images of every frame in the batch.
pub(crate) struct FailedScan {
    image: std::sync::Weak<Rgb32f>,
    hash: lightcraft_preview::Hash128,
}

impl FailedScan {
    pub(crate) fn of(image: &Arc<Rgb32f>) -> Self {
        Self { image: Arc::downgrade(image), hash: scan_fingerprint(image) }
    }

    fn matches(&self, image: &Arc<Rgb32f>) -> bool {
        self.image.ptr_eq(&Arc::downgrade(image)) || self.hash == scan_fingerprint(image)
    }
}

/// A cached preview (or a built-in scene) is still available. A detached
/// file scan may only be reused after reading it and comparing the pixels.
pub(crate) enum FlatScan {
    Available,
    Check(lightcraft_preview::Hash128),
}

/// What identifies a scan's pixels without holding them ([`MediaCache::remember_unmeasurable_frame`]).
pub(crate) fn scan_fingerprint(image: &Rgb32f) -> lightcraft_preview::Hash128 {
    let mut h = Hasher128::new();
    h.u64(image.width as u64).u64(image.height as u64);
    let mut buf = Vec::with_capacity(4096 * 12);
    for chunk in image.data.chunks(4096) {
        buf.clear();
        buf.extend(chunk.iter().flatten().flat_map(|v| v.to_le_bytes()));
        h.update(&buf);
    }
    h.finish()
}

/// Memory for rendered previews out of the cache share: a quarter of it, so a big budget keeps
/// a whole shoot's previews (a 20 GB budget holds about 230 standard previews, or 1 500 loupe
/// renders at 1 200 px), and at least [`RENDERED_MEM_BYTES`] where the share allows.
pub(crate) fn rendered_budget(share: usize) -> usize {
    (share / 4).max(RENDERED_MEM_BYTES.min(share / 2))
}

impl MediaCache {
    /// Keep rendered thumbnails on disk in `dir` as well. The cache this replaces is retired
    /// (its files stay): render jobs still holding it can't write through it any more, even
    /// into a directory a later clear emptied (`dir` may be the same one). `gate` is asked before
    /// the cache changes its folder (`lightcraft_preview::DiskCache::set_gate`).
    pub fn attach_disk_cache(&mut self, dir: &std::path::Path, disk_bytes: u64, gate: Option<WriteGate>) {
        self.rendered.retire();
        let cache = PreviewCache::with_disk(rendered_budget(self.budget), dir, disk_bytes);
        if let (Some(disk), Some(gate)) = (cache.disk(), gate) {
            disk.set_gate(gate);
        }
        self.rendered = Arc::new(cache);
    }

    /// Change the disk budget of the cache in `dir`: in place when that cache is attached (its
    /// thumbnails are keyed by content, so they and the textures shown from them stay valid,
    /// and the same cache object keeps its generation), else attach it (with `gate`).
    pub fn set_disk_cache_bytes(&mut self, dir: &std::path::Path, disk_bytes: u64, gate: Option<WriteGate>) {
        match self.rendered.disk().filter(|d| d.dir() == dir) {
            Some(d) => d.set_budget(disk_bytes),
            None => self.attach_disk_cache(dir, disk_bytes, gate),
        }
    }

    /// Forget every decoded source and what it told of its file (photo ids changed meaning, e.g. another library was
    /// opened).
    pub fn clear_sources(&mut self) {
        self.clear_pixels();
        self.shapes.clear();
        // (a build still running keeps the old one: its photo ids may be another library's)
        self.built_shapes = Default::default();
    }

    /// Forget every decoded source, for the same photos: what the decodes told of their files still holds.
    pub(crate) fn clear_pixels(&mut self) {
        self.settings_hashes = SettingsHashes::default();
        self.thumbs = Lru::new(THUMB_SOURCE_BYTES.min(self.budget));
        self.previews.clear();
        self.unmeasurable_scans.clear();
        self.full.clear();
        self.full_demand.clear();
        self.next_full_demand.clear();
        self.wb_held = None;
    }

    /// Forget the raws that were developed with other camera profiles than the ones `key` stands for: a render from one
    /// would be cached as made with the new profiles.
    pub(super) fn follow_profiles(&mut self, key: u64) {
        if self.profiles_key.replace(key) == Some(key) {
            return;
        }
        let stale = |s: &DecodedSource| !s.fits_profiles(key);
        let thumbs = &self.thumbs;
        let gone: Vec<PhotoId> = thumbs.keys().filter(|id| thumbs.peek(id).is_some_and(stale)).copied().collect();
        self.thumbs.retain(|id| !gone.contains(id));
        let scans = &mut self.unmeasurable_scans;
        self.previews.retain(|e| {
            let keep = !stale(&e.1);
            if !keep {
                scans.remove(&e.0);
            }
            keep
        });
        self.full.retain(|e| !stale(&e.source));
        self.wb_held.take_if(|h| stale(&h.2));
    }

    /// Release decoded pixels for photos other than the ones in use or needed by a view.
    /// Rendered previews, cache limits and job-owned sources stay available.
    pub fn release_cold_sources(&mut self, keep: impl Fn(PhotoId) -> bool) {
        let demand = &self.full_demand;
        let next = &self.next_full_demand;
        let keep = |id| demand.contains(&id) || next.contains(&id) || keep(id);
        self.thumbs.retain(|&id| keep(id));
        self.previews.retain(|e| keep(e.0));
        self.full.retain(|e| keep(e.photo));
    }

    /// How many full-resolution sources to keep (at least one). Views and quick reversals can
    /// require more. Lowering it drops the least recently used unneeded sources at once, and the
    /// frame that does it protects no reversal: a view with more panes was left, not zoomed out.
    pub fn set_full_capacity(&mut self, n: usize) {
        self.full_capacity_lowered |= n.max(1) < self.full_capacity;
        self.full_capacity = n.max(1);
        self.trim_full();
    }

    /// Record a view's need for an original in this frame, even if its render is already cached.
    /// Protect it immediately so a render collected during the draw can keep its decode.
    pub fn need_full_source(&mut self, id: PhotoId) {
        self.next_full_demand.insert(id);
    }

    /// A discarded layout pass must leave the last displayed frame's demand intact.
    pub fn discard_full_source_frame(&mut self) {
        self.next_full_demand.clear();
    }

    /// Whether the last drawn frame's views needed any original.
    pub fn has_full_demand(&self) -> bool {
        !self.full_demand.is_empty()
    }

    /// Replace demand after all views have drawn. Only zoomable views need to protect a
    /// quick reversal against budget pressure, even if a grace period already started at Fit.
    pub fn finish_full_source_frame(&mut self, can_zoom: bool) {
        let changed = self.full_demand != self.next_full_demand;
        let lowered = std::mem::take(&mut self.full_capacity_lowered);
        let end_grace = (!can_zoom || lowered) && self.full.iter().any(|e| e.protect_reversal);
        if !changed && !end_grace {
            self.next_full_demand.clear();
            return;
        }
        // A new full-size view takes precedence. Never protect a late arrival.
        let keep_zoom = can_zoom && !lowered && self.next_full_demand.is_subset(&self.full_demand);
        for entry in &mut self.full {
            // (protection lasts through further drops in demand, until the grace ends)
            entry.protect_reversal =
                keep_zoom && !self.next_full_demand.contains(&entry.photo) && (self.full_demand.contains(&entry.photo) || entry.protect_reversal);
        }
        std::mem::swap(&mut self.full_demand, &mut self.next_full_demand);
        self.next_full_demand.clear();
        let before = self.full.len();
        self.trim_full();
        self.enforce_budget();
        if self.full.len() < before {
            crate::memory::release();
        }
    }

    /// Release idle full-size sources even if they fit the budget. The frontend supplies its
    /// monotonic clock and can wake again after the returned delay. A completed decode only
    /// supplies pixels, so it cannot extend view demand or refresh a cold entry's deadline.
    pub fn expire_full_sources(&mut self, now: Duration) -> Option<Duration> {
        let before = self.full.len();
        let mut next = None;
        self.full.retain_mut(|e| {
            if self.full_demand.contains(&e.photo) || self.next_full_demand.contains(&e.photo) {
                e.expires_at = None;
                return true;
            }
            let expires = *e.expires_at.get_or_insert_with(|| now.saturating_add(FULL_SOURCE_GRACE));
            if expires <= now {
                return false;
            }
            let left = expires - now;
            next = Some(next.map_or(left, |delay: Duration| delay.min(left)));
            true
        });
        if self.full.len() < before {
            crate::memory::release();
        }
        next
    }

    fn full_source_needed(&self, id: PhotoId) -> bool {
        self.full_demand.contains(&id) || self.next_full_demand.contains(&id)
    }

    fn trim_full(&mut self) {
        while self.full.len() > self.full_capacity {
            let Some((oldest, _)) =
                self.full.iter().enumerate().filter(|(_, e)| !e.protect_reversal && !self.full_source_needed(e.photo)).min_by_key(|(_, e)| e.tick)
            else {
                break;
            };
            self.full.remove(oldest);
        }
    }

    /// Bytes the caches may hold together.
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Change the bytes the caches may hold together, evicting at once if needed.
    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes;
        self.thumbs.set_budget(THUMB_SOURCE_BYTES.min(bytes));
        self.rendered.set_mem_budget(rendered_budget(bytes));
        self.enforce_budget();
    }

    /// Bytes held by decoded sources and rendered previews in memory.
    pub fn held(&self) -> usize {
        let (t, p, f) = self.usage();
        t.bytes + p.bytes + f.bytes + self.rendered.mem_usage().1
    }

    /// Evict least recently used entries across the source caches and the rendered previews
    /// until they fit the budget. Keep the newest preview-level source and the originals the
    /// views need ([`Self::need_full_source`]).
    pub fn enforce_budget(&mut self) {
        // A needed original can fill the budget alone. Exclude it so previews and thumbnails
        // still have room and a pan never has to decode the original again.
        let pinned: usize = self.full.iter().filter(|e| e.protect_reversal || self.full_source_needed(e.photo)).map(|e| e.source.bytes()).sum();
        let mut held = self.held().saturating_sub(pinned);
        while held > self.budget {
            let newest_preview = self.previews.iter().map(|e| e.2).max();
            let candidates = [
                self.thumbs.oldest_tick().map(|t| (t, 0)),
                self.previews.iter().filter(|e| Some(e.2) != newest_preview).map(|e| e.2).min().map(|t| (t, 1)),
                self.full.iter().filter(|e| !e.protect_reversal && !self.full_source_needed(e.photo)).map(|e| e.tick).min().map(|t| (t, 2)),
                self.rendered.oldest_tick().map(|t| (t, 3)),
            ];
            let Some((tick, which)) = candidates.into_iter().flatten().min() else { break };
            let freed = match which {
                0 => self.thumbs.pop_oldest(),
                1 => self.previews.iter().position(|e| e.2 == tick).map(|i| self.previews.remove(i).1.bytes()),
                2 => self.full.iter().position(|e| e.tick == tick).map(|i| self.full.remove(i).source.bytes()),
                _ => self.rendered.evict_oldest(),
            };
            match freed {
                Some(b) if b > 0 => held = held.saturating_sub(b),
                _ => break,
            }
        }
    }

    pub fn get(&mut self, id: PhotoId, level: SourceLevel) -> Option<Arc<Rgb32f>> {
        self.get_source(id, level).map(|s| s.image)
    }

    pub(super) fn get_source(&mut self, id: PhotoId, level: SourceLevel) -> Option<DecodedSource> {
        self.follow_profiles(crate::camera_profiles::profiles_key());
        match level {
            SourceLevel::Thumb => self.thumbs.get(&id).cloned(),
            SourceLevel::Preview => self.previews.iter_mut().find(|e| e.0 == id).map(|e| {
                e.2 = lightcraft_preview::next_tick();
                e.1.clone()
            }),
            SourceLevel::Full => self.full.iter_mut().find(|e| e.photo == id).map(|e| {
                e.tick = lightcraft_preview::next_tick();
                e.source.clone()
            }),
        }
    }

    /// The facts of photo `id`'s cached sources: the decoder's when one has them, else `header`
    /// (with a smart preview's stored camera tone curve). Only sources developed with `profile` (the photo's imported
    /// camera profile tag, [`Self::camera_profile_of`], or none), the photo's infrared mode and its chosen lens
    /// ([`chosen_lens`]) count.
    pub(super) fn source_facts(&self, p: &Photo, header: SourceInfo, profile: Option<&str>, lens: Option<&EmbeddedLens>) -> SourceInfo {
        let id = p.id;
        let infrared = super::uses_infrared(p, &p.develop);
        let profiles = crate::camera_profiles::profiles_key();
        let cached = || {
            self.thumbs
                .peek(&id)
                .into_iter()
                .chain(self.previews.iter().filter(|e| e.0 == id).map(|e| &e.1))
                .chain(self.full.iter().filter(|e| e.photo == id).map(|e| &e.source))
                .filter(|s| s.infrared == infrared && s.camera_profile.as_deref() == profile && s.fits_lens(lens) && s.fits_profiles(profiles))
        };
        match cached().find(|s| s.info.is_some()).or_else(|| cached().next()) {
            Some(s) => s.info_or(header),
            None => header,
        }
    }

    /// Whether the decoded source of photo `id` in memory is its smart preview, and what it says of itself (`header`:
    /// the catalog's facts, for a proxy that has none); `None` with nothing decoded.
    pub(super) fn decoded_facts(&self, id: PhotoId, header: SourceInfo) -> Option<(SourceInfo, bool)> {
        let s = self
            .full
            .iter()
            .find(|e| e.photo == id)
            .map(|e| &e.source)
            .or_else(|| self.previews.iter().find(|e| e.0 == id).map(|e| &e.1))
            .or_else(|| self.thumbs.peek(&id))?;
        Some((s.info_or(header), s.from_proxy))
    }

    /// Whether photo `p`'s original decoded to another shape than its stored size, until its file changes. (Of
    /// a preview-only raw only the last decode counts: its embedded previews may be trimmed in different ways.)
    pub(crate) fn decoded_shape_differs(&self, p: &Photo) -> bool {
        let Some(known) = self.shapes.get(&p.id) else { return false };
        let known = known.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let first = if p.preview_only.is_some() { known.shapes.len().saturating_sub(1) } else { 0 };
        known.shapes.iter().skip(first).any(|(shape, _)| !shape.fits((p.width as usize, p.height as usize), p.develops_raw()))
    }

    /// Photo `id`'s original decoded to `shape`.
    pub(super) fn learn_shape(&mut self, id: PhotoId, shape: super::DecodedShape) {
        let mut known = self.shapes.entry(id).or_default().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        known.shapes.retain(|(k, _)| *k != shape);
        known.shapes.push((shape, lightcraft_preview::next_tick()));
    }

    /// `copy` is a new virtual copy of photo `source`: what is known of their file goes for it too.
    pub(crate) fn inherit_shapes(&mut self, copy: PhotoId, source: PhotoId) {
        if let Some(known) = self.shapes.get(&source).cloned() {
            self.shapes.insert(copy, known);
        }
    }

    /// No other photo needs what is kept of photo `id`'s earlier file: its render jobs under way remove that too.
    pub(super) fn drop_earlier(&self, id: PhotoId) {
        if let Some(known) = self.shapes.get(&id) {
            known.lock().unwrap_or_else(std::sync::PoisonError::into_inner).droppable = true;
        }
    }

    /// What tells a render job of photo `p` that its file is another ([`super::ShapeWatch`]).
    pub(super) fn shape_watch(&mut self, p: &Photo, read: crate::cmd::reload::ReadWatch) -> super::ShapeWatch {
        super::ShapeWatch::new(p, self.shapes.entry(p.id).or_default().clone(), read)
    }

    pub fn insert(&mut self, id: PhotoId, level: SourceLevel, img: Arc<Rgb32f>) {
        self.insert_source(id, level, DecodedSource::new(img, None));
    }

    /// A decoded source with what the decoder reported about it (tests: photos of another as-shot white).
    #[cfg(test)]
    pub(crate) fn insert_with_info(&mut self, id: PhotoId, level: SourceLevel, img: Arc<Rgb32f>, info: lightcraft_pipeline::SourceInfo) {
        self.insert_source(id, level, DecodedSource::new(img, Some(info)));
    }

    pub(crate) fn unmeasurable(&self, id: PhotoId, frame: super::NegativeFrame) -> bool {
        self.unmeasurable_preview(id, frame).is_some() || self.unmeasurable_scans.get(&id).is_some_and(|(failed, _)| *failed == frame)
    }

    pub(crate) fn unmeasurable_preview(&self, id: PhotoId, frame: super::NegativeFrame) -> Option<&Arc<Rgb32f>> {
        self.previews.iter().find(|entry| entry.0 == id && entry.3 == Some(frame)).map(|entry| &entry.1.image)
    }

    pub(crate) fn flat_scan(&mut self, photo: &Photo, frame: super::NegativeFrame) -> Option<FlatScan> {
        if !self.unmeasurable(photo.id, frame) {
            return None;
        }
        if self.has_source(photo.id, SourceLevel::Preview) {
            // A changed camera profile or raw decode setting can disqualify this preview.
            return matches!(self.source_ref(photo, SourceLevel::Preview), SourceRef::Loaded(_)).then_some(FlatScan::Available);
        }
        match photo.source {
            Source::Demo { .. } => Some(FlatScan::Available),
            Source::File { .. } => self.unmeasurable_scans.get(&photo.id).map(|(_, hash)| FlatScan::Check(*hash)),
        }
    }

    /// Retry after a change of raw decode inputs or conversion state.
    pub(crate) fn forget_unmeasurable(&mut self, id: PhotoId) {
        for entry in self.previews.iter_mut().filter(|e| e.0 == id) {
            entry.3 = None;
        }
        self.unmeasurable_scans.remove(&id);
    }

    /// [`Self::remember_unmeasurable`] for a failure found on a read that may not be in the cache: it holds whether
    /// or not the photo has a cached preview, until one with other pixels than `scan` ([`scan_fingerprint`]) arrives.
    pub(crate) fn remember_unmeasurable_frame(&mut self, id: PhotoId, frame: super::NegativeFrame, scan: &FailedScan) {
        if let Some(entry) = self.previews.iter().find(|e| e.0 == id)
            && !scan.matches(&entry.1.image)
        {
            return;
        }
        self.unmeasurable_scans.insert(id, (frame, scan.hash));
    }

    pub(crate) fn remember_unmeasurable(&mut self, id: PhotoId, image: &Arc<Rgb32f>, frame: super::NegativeFrame) {
        if let Some(entry) = self.previews.iter_mut().find(|e| e.0 == id && Arc::ptr_eq(&e.1.image, image)) {
            entry.3 = Some(frame);
        }
    }

    /// Keep `img` for `id`. `false`: it isn't kept, the camera profiles changed since it was decoded.
    pub(crate) fn insert_source(&mut self, id: PhotoId, level: SourceLevel, img: DecodedSource) -> bool {
        let profiles = crate::camera_profiles::profiles_key();
        self.follow_profiles(profiles);
        // (the profiles changed while it was decoded: good for the caller that asked then, not for the next one)
        if !img.fits_profiles(profiles) {
            return false;
        }
        if let Some(shape) = img.shape() {
            self.learn_shape(id, shape);
        }
        let tick = lightcraft_preview::next_tick();
        match level {
            SourceLevel::Thumb => {
                let cost = img.bytes();
                self.thumbs.insert(id, img, cost);
            }
            SourceLevel::Preview => {
                // source_now reinserts even a cache hit, and a decode of the same file gives equal pixels in a new
                // allocation. Only those pixels keep the result (the same allocation needs no comparison).
                let failed = self
                    .previews
                    .iter()
                    .find(|e| e.0 == id && (Arc::ptr_eq(&e.1.image, &img.image) || (e.3.is_some() && *e.1.image == *img.image)))
                    .and_then(|e| e.3);
                if let Some((_, scan)) = self.unmeasurable_scans.get(&id)
                    && !self.previews.iter().any(|e| e.0 == id && Arc::ptr_eq(&e.1.image, &img.image))
                    && *scan != scan_fingerprint(&img.image)
                {
                    self.unmeasurable_scans.remove(&id);
                }
                self.previews.retain(|e| e.0 != id);
                self.previews.push((id, img, tick, failed));
                let cap = if self.preview_capacity == 0 { 4 } else { self.preview_capacity };
                while self.previews.len() > cap {
                    let oldest = self.previews.iter().enumerate().min_by_key(|(_, e)| e.2).map(|(i, _)| i).unwrap_or(0);
                    self.previews.remove(oldest);
                }
            }
            SourceLevel::Full => {
                if let Some(entry) = self.full.iter_mut().find(|e| e.photo == id) {
                    entry.source = img;
                    entry.tick = tick;
                } else {
                    self.full.push(FullSource { photo: id, source: img, tick, expires_at: None, protect_reversal: false });
                }
                self.trim_full();
            }
        }
        self.enforce_budget();
        true
    }

    /// Forget a photo's decoded sources and what they told of its file, after that changed.
    pub fn forget(&mut self, id: PhotoId) {
        self.shapes.remove(&id);
        self.forget_pixels(id);
    }

    /// [`Self::forget`] for a photo whose file was read again and is still the one the catalog has. A build planned before
    /// goes on with that file ([`super::ShapeWatch::reads_now`]), so what is learnt of it from now on must reach its jobs:
    /// they, and the virtual copies, keep what they share. (With none of them left it goes, as in [`Self::forget`].)
    pub(crate) fn forget_read(&mut self, id: PhotoId) {
        if let Some(known) = self.shapes.get(&id) {
            if Arc::strong_count(known) > 1 {
                *known.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
            } else {
                self.shapes.remove(&id);
            }
        }
        self.forget_pixels(id);
    }

    /// Forget a photo's decoded sources because the same file is decoded differently from now on, with another lens
    /// profile say. Its shape stays known: a crop made before the next decode warns too
    /// ([`crate::Session::stored_shape_is_wrong`]).
    pub(crate) fn forget_pixels(&mut self, id: PhotoId) {
        self.thumbs.remove(&id);
        self.previews.retain(|e| e.0 != id);
        self.unmeasurable_scans.remove(&id);
        self.full.retain(|e| e.photo != id);
        if self.wb_held.as_ref().is_some_and(|h| h.0 == id) {
            self.wb_held = None;
        }
    }

    /// Hold `src`, loaded for photo `id` as `key` says, for the White Balance Selector alone (it replaces the one held).
    pub(crate) fn hold_wb_source(&mut self, id: PhotoId, key: crate::wb_sample::WbSourceKey, src: DecodedSource) {
        self.wb_held = Some((id, key, src));
    }

    /// The source held by [`Self::hold_wb_source`] for photo `p`, when it was decoded for `key` (the photo's decode
    /// now) and, for a smart preview's pixels, while the original is offline (as [`Self::standing_source`] asks). A
    /// source held for `p` that no longer fits is released.
    pub(crate) fn held_wb_source(&mut self, p: &Photo, key: &crate::wb_sample::WbSourceKey) -> Option<DecodedSource> {
        let h = self.wb_held.as_ref().filter(|h| h.0 == p.id)?;
        if h.1 != *key || (h.2.from_proxy && !self.original_offline(p)) {
            self.wb_held = None;
            return None;
        }
        self.wb_held.as_ref().map(|h| h.2.clone())
    }

    /// (decoded thumbnail sources, bytes).
    pub fn source_usage(&self) -> (usize, usize) {
        (self.thumbs.len(), self.thumbs.cost())
    }

    /// Whether the decoded source of `id` at `level` is held.
    pub fn has_source(&self, id: PhotoId, level: SourceLevel) -> bool {
        match level {
            SourceLevel::Thumb => self.thumbs.contains(&id),
            SourceLevel::Preview => self.previews.iter().any(|e| e.0 == id),
            SourceLevel::Full => self.full.iter().any(|e| e.photo == id),
        }
    }

    /// Decoded sources held: (thumbnail level, preview level, full size).
    pub fn usage(&self) -> (crate::memory::Usage, crate::memory::Usage, crate::memory::Usage) {
        use crate::memory::Usage;
        // The selector's held source is preview-sized pixels too (see `wb_held`); counted, never evicted by the budget.
        let held = self.wb_held.iter().map(|h| h.2.bytes());
        let previews = Usage::new(self.previews.len() + held.len(), self.previews.iter().map(|e| e.1.bytes()).chain(held).sum());
        let full = Usage::new(self.full.len(), self.full.iter().map(|e| e.source.bytes()).sum());
        (Usage::new(self.thumbs.len(), self.thumbs.cost()), previews, full)
    }

    /// What a render of photo `id` with settings `s` adds to its identity for the denoised picture it will use: 0 unless
    /// it uses one (the Denoise amount is above 0 and the photo has a cached denoised picture).
    pub fn denoise_salt(&self, id: PhotoId, s: &DevelopSettings) -> u64 {
        match self.denoise.spec(id) {
            Some(spec) if s.denoise_amount() > 0.0 => Hasher128::new().str(&spec.key).finish().0 as u64 | 1,
            _ => 0,
        }
    }

    /// The decoded source of photo `p` in memory at `level` that stands in for it as it is now (see
    /// [`Self::source_ref`]).
    pub(super) fn standing_source(&mut self, p: &Photo, level: SourceLevel) -> Option<DecodedSource> {
        let outliers = p.develop.removes_hot_pixels();
        let lens = chosen_lens(p);
        let wanted = self.camera_profile_of(p);
        let for_look = self.for_look(p);
        self.get_source(p.id, level).filter(|a| {
            a.fits_outliers(outliers)
                && a.fits_lens(lens.as_deref())
                && self.cached_source_stands_in(a, p, wanted.as_ref())
                && Self::is_decoded_for(a, for_look)
        })
    }

    /// Where the White Balance Selector reads photo `p` from, at preview level: the preview source in
    /// memory, else one fitted from a full-size source in memory (not with a denoised picture, which it
    /// would lose), else as [`Self::source_ref`] loads it.
    pub(super) fn wb_source_ref(&mut self, p: &Photo) -> SourceRef {
        if self.standing_source(p, SourceLevel::Preview).is_none()
            && self.denoise.spec(p.id).is_none()
            && let Some(full) = self.standing_source(p, SourceLevel::Full)
        {
            return SourceRef::Fit { from: Box::new(full), max_edge: SourceLevel::Preview.max_edge() };
        }
        self.source_ref(p, SourceLevel::Preview)
    }

    /// How to load photo `p` at `level`: from the cache when its source is there, else from its file (with its denoised
    /// picture beside it when it has one), its smart preview or the demo scene.
    pub fn source_ref(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        self.source_ref_with(p, level, true)
    }

    /// [`Self::source_ref`] that never takes a decoded source from memory: for a job that needs something the cached
    /// one lacks (an export, whose denoised picture is made when it runs).
    pub fn source_ref_uncached(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        self.source_ref_with(p, level, false)
    }

    /// [`Self::source_ref`] without the photo's imported camera profile or its measured look's decode (keeping its
    /// denoised picture): a smart preview keeps the file's own colour, and a cached source developed with the profile,
    /// or decoded for the look, doesn't stand in for it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn source_ref_without_profile(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        self.source_ref_for(p, level, true, None, false)
    }

    /// [`Self::source_ref`] for a temporary render of photo `p` with the settings of `q` (a copy of `p` that holds
    /// them: a hovered preset or profile, a browser tile, the Before side). The source is developed with `q`'s camera profile, but
    /// decoded the way `p` itself needs, so rendering it neither decodes the raw again nor replaces `p`'s cached
    /// decode with one for another profile.
    pub fn source_ref_temporary(&mut self, p: &Photo, q: &Photo, level: SourceLevel) -> SourceRef {
        let wanted = self.camera_profile_of(q);
        let for_look = self.for_look(p);
        self.source_ref_for(q, level, true, wanted, for_look)
    }

    /// [`Self::source_ref_uncached`] of `p` holding the settings an export was queued with, which may not be the
    /// photo's now: with the denoised picture `denoise` those settings ask for, never the one the photo has now.
    pub(crate) fn source_ref_as_queued(&mut self, p: &Photo, level: SourceLevel, denoise: Option<(DenoiseSpec, PairLoader)>) -> SourceRef {
        let wanted = self.camera_profile_of(p);
        let for_look = self.look_loader.is_some() && lightcraft_pipeline::looks::is_look_profile(&p.develop.profile.id) && denoise.is_none();
        let mut r = self.source_ref_plain(p, level, false, wanted, for_look);
        if let SourceRef::File { denoise: d, .. } = &mut r {
            *d = denoise;
        }
        r
    }

    fn source_ref_with(&mut self, p: &Photo, level: SourceLevel, cached: bool) -> SourceRef {
        let wanted = self.camera_profile_of(p);
        let for_look = self.for_look(p);
        self.source_ref_for(p, level, cached, wanted, for_look)
    }

    /// [`Self::source_ref_with`] developed with camera profile `wanted` (none: the file's own colour), and decoded for
    /// the photo's measured look when `for_look` ([`Self::for_look`]).
    fn source_ref_for(
        &mut self,
        p: &Photo,
        level: SourceLevel,
        cached: bool,
        wanted: Option<(String, Arc<DcpProfile>)>,
        for_look: bool,
    ) -> SourceRef {
        let mut r = self.source_ref_plain(p, level, cached, wanted, for_look);
        if let (SourceRef::File { denoise, .. }, Some((spec, loader))) = (&mut r, self.denoise.get(p.id)) {
            *denoise = Some((spec.clone(), loader.clone()));
        }
        r
    }

    /// Is photo `p`'s original known to be missing (cached answer only)?
    fn original_offline(&self, p: &Photo) -> bool {
        matches!(&p.source, Source::File { path } if self.availability.is_offline(path))
    }

    /// Whether photo `p` is decoded for a measured look: its profile is one, and there is a loader for it. A photo with a
    /// denoised picture is not: its pair loader decodes plainly, and asking for the other decode would miss the cache on
    /// every render (its look undoes the profile's table approximately instead).
    pub(super) fn for_look(&self, p: &Photo) -> bool {
        self.look_loader.is_some() && lightcraft_pipeline::looks::is_look_profile(&p.develop.profile.id) && self.denoise.get(p.id).is_none()
    }

    /// Whether the decoded source `s` of photo `p` was decoded the way the photo needs, for a measured look or not. A smart
    /// preview is only ever decoded one way, and stands in for a look while the original is offline.
    fn is_decoded_for(s: &DecodedSource, for_look: bool) -> bool {
        s.from_proxy || s.info.as_ref().and_then(|i| i.camera_rgb.as_ref()).is_none_or(|c| c.deferred == for_look)
    }

    /// How to load photo `p` at `level` ([`Self::source_ref_for`] without the denoised picture), decoded for its measured
    /// look when `for_look`.
    fn source_ref_plain(
        &mut self,
        p: &Photo,
        level: SourceLevel,
        cached: bool,
        wanted: Option<(String, Arc<DcpProfile>)>,
        for_look: bool,
    ) -> SourceRef {
        let mut r = self.source_ref_decoded(p, level, cached, wanted, for_look);
        // a photo whose profile is a measured look is decoded with its starting colour's matrix alone
        if for_look && let SourceRef::File { loader, .. } = &mut r {
            *loader = self.look_loader.clone().or(loader.take());
        }
        r
    }

    /// [`Self::source_ref_plain`] before the look decode is chosen: a decoded source from memory when it was decoded the
    /// way the photo needs, else the original, its smart preview or the demo scene.
    fn source_ref_decoded(
        &mut self,
        p: &Photo,
        level: SourceLevel,
        cached: bool,
        wanted: Option<(String, Arc<DcpProfile>)>,
        for_look: bool,
    ) -> SourceRef {
        let outliers = p.develop.removes_hot_pixels();
        let infrared = super::uses_infrared(p, &p.develop);
        let lens = chosen_lens(p);
        // (a source developed with another camera profile, or none, doesn't stand in; a smart preview
        // has no camera profile, so a cached proxy source only stands in while the original is offline —
        // both profiles being none is not a match)
        if cached
            && let Some(a) = self.get_source(p.id, level).filter(|a| {
                a.fits_outliers(outliers)
                    && a.fits_lens(lens.as_deref())
                    && self.cached_source_stands_in(a, p, wanted.as_ref())
                    && Self::is_decoded_for(a, for_look)
            })
        {
            return SourceRef::Loaded(Box::new(a));
        }
        // a thumbnail of a photo whose preview or full source is decoded (the one in the loupe) is cut from it; not
        // with a denoised picture, which the thumbnail would lose, nor from one decoded with another camera profile
        if cached
            && level == SourceLevel::Thumb
            && self.denoise.spec(p.id).is_none()
            && let Some(big) = [SourceLevel::Preview, SourceLevel::Full].into_iter().find_map(|level| {
                self.get_source(p.id, level).filter(|b| {
                    b.fits_outliers(outliers)
                        && b.fits_lens(lens.as_deref())
                        && self.cached_source_stands_in(b, p, wanted.as_ref())
                        && Self::is_decoded_for(b, for_look)
                })
            })
        {
            return SourceRef::Fit { from: Box::new(big), max_edge: level.max_edge() };
        }
        // Procedural scenes have a nominal size: "full" is that size, not unbounded.
        let max_edge = level.max_edge().min(match (&p.source, level) {
            (Source::Demo { .. }, SourceLevel::Full) => p.width.max(p.height).max(1) as usize,
            _ => usize::MAX,
        });
        // the original is offline: its smart preview, when there is one. Only cached answers are
        // used here (no file-system call on the UI thread in the app); an original not known to
        // be offline is tried first and its smart preview is the render worker's fallback.
        #[cfg(not(target_arch = "wasm32"))]
        if let (Source::File { path }, Some(dir)) = (&p.source, &self.smart_dir) {
            let sp = crate::smart::PreviewPath::new(dir, p);
            // Jobs for an entire selection can queue at once. Check only the route here and
            // decode the pixels on the worker after the rendered-cache lookup.
            if self.availability.is_offline(path) {
                let usable = if self.smart_availability.is_background() { self.smart_availability.exists(dir, p) } else { sp.has_candidate() };
                if usable {
                    return SourceRef::Smart { path: sp, decoded: None };
                }
            }
            let mut r = self.origin_ref(&p.source, max_edge);
            if let SourceRef::File { fallback, camera_profile, outliers: o, infrared: ir, lens: l, .. } = &mut r {
                *fallback = Some(sp);
                *camera_profile = wanted;
                *o = outliers;
                *ir = infrared;
                *l = lens;
            }
            return r;
        }
        let mut r = self.origin_ref(&p.source, max_edge);
        if let SourceRef::File { camera_profile, outliers: o, infrared: ir, lens: l, .. } = &mut r {
            *camera_profile = wanted;
            *o = outliers;
            *ir = infrared;
            *l = lens;
        }
        r
    }

    /// `info` with a snapshot of this session's imported creative profiles: what a render job built now resolves an
    /// imported profile with, whatever the session holds when the job runs.
    pub fn with_profiles(&self, info: SourceInfo) -> SourceInfo {
        SourceInfo { profiles: self.imported_profiles.clone(), ..info }
    }

    /// [`Self::with_profiles`] for a render of photo `p`: without the profiles made for another camera than its own
    /// (`crs:CameraModelRestriction`).
    pub fn with_profiles_for(&self, p: &Photo, info: SourceInfo) -> SourceInfo {
        SourceInfo { profiles: self.imported_profiles.for_camera(crate::presets::photo_camera(&p.meta)), ..info }
    }

    /// [`Self::with_profiles_for`] for a job whose settings are fixed and name profile `id` (a variant tile of the
    /// profile and preset browsers): only that profile is in its snapshot, looked up, so a browser of many tiles
    /// never builds the photo's whole catalogue per tile.
    pub fn with_profile_for(&self, p: &Photo, id: &str, info: SourceInfo) -> SourceInfo {
        SourceInfo { profiles: self.imported_profiles.for_profile(id, crate::presets::photo_camera(&p.meta)), ..info }
    }

    /// The imported camera profile photo `p` develops with, when its profile setting names one this library has: what a
    /// source decoded with it is tagged with (its id and the file's fingerprint), and the profile.
    pub fn camera_profile_of(&self, p: &Photo) -> Option<(String, Arc<DcpProfile>)> {
        self.camera_profile_named(&p.develop.profile.id)
    }

    /// [`MediaCache::camera_profile_of`] for the profile setting `id`.
    pub fn camera_profile_named(&self, id: &str) -> Option<(String, Arc<DcpProfile>)> {
        if !crate::cmd::dcp_profiles::is_dcp_id(id) {
            return None;
        }
        self.camera_profiles.get(id).map(|d| (format!("{id}#{:016x}", d.fingerprint), d.profile.clone()))
    }

    /// Every imported camera profile as [`MediaCache::camera_profile_named`] gives it, by id: what an import's worker
    /// decodes with, as the session would.
    pub(crate) fn camera_profiles_by_id(&self) -> HashMap<String, (String, Arc<DcpProfile>)> {
        self.camera_profiles.keys().filter_map(|id| self.camera_profile_named(id).map(|found| (id.clone(), found))).collect()
    }

    /// What the imported camera profiles decode to, as one number: it changes when a profile is added, removed or
    /// replaced by other data under the same id, whatever the catalog did.
    pub fn camera_profiles_stamp(&self) -> u64 {
        self.camera_profiles.iter().fold(0u64, |a, (id, d)| a.wrapping_add(Hasher128::new().str(id).u64(d.fingerprint).finish().0 as u64))
    }

    /// What a render with profile `profile_id` adds to its cache keys: the imported camera profile's fingerprint, or
    /// the fingerprint of what an imported creative profile (`.cube` LUT, profile read from XMP) renders with in
    /// [`Self::imported_profiles`] (the same for the same content, so a profile imported again unchanged keeps its
    /// cached renders, and a new one when it is replaced or removed); 0 for any other profile and for a camera
    /// profile this library no longer has (it renders without it), and for a creative profile made for another camera
    /// than photo `p`'s (it renders without it). A render job reads it while it takes its snapshot of the imported
    /// profiles ([`Self::with_profiles_for`]), so its key and its pixels come from the same content.
    pub fn camera_profile_salt(&self, p: &Photo, profile_id: &str) -> u128 {
        if !crate::cmd::dcp_profiles::is_dcp_id(profile_id) {
            return self.imported_profiles.fingerprint_for(profile_id, crate::presets::photo_camera(&p.meta));
        }
        self.camera_profiles.get(profile_id).map_or(0, |d| u128::from(d.fingerprint))
    }

    /// Whether `a` uses the settings' infrared mode and camera profile, and the photo's chosen lens.
    /// An import look can have different settings from the photo's current edit.
    pub(crate) fn decoded_fits(&self, a: &DecodedSource, p: &Photo, settings: &DevelopSettings) -> bool {
        let wanted = self.camera_profile_named(&settings.profile.id);
        a.infrared == super::uses_infrared(p, settings)
            && a.camera_profile.as_deref() == wanted.as_ref().map(|(id, _)| id.as_str())
            && a.fits_lens(chosen_lens(p).as_deref())
    }

    /// A cached decoded source may stand in for photo `p` developed with camera profile `wanted`.
    /// A source decoded from a smart preview only stands in while the original is offline: its
    /// camera profile is also none, so a profile match would keep the proxy after the drive returns.
    fn cached_source_stands_in(&self, a: &DecodedSource, p: &Photo, wanted: Option<&(String, Arc<DcpProfile>)>) -> bool {
        a.infrared == super::uses_infrared(p, &p.develop)
            && if a.from_proxy { self.original_offline(p) } else { a.camera_profile.as_deref() == wanted.map(|(id, _)| id.as_str()) }
    }

    /// How to load photo `p`'s original at most `max_edge` pixels long, with the photo's Remove Hot
    /// Pixels and infrared settings and its profile chosen by hand.
    pub fn origin_ref_of(&mut self, p: &Photo, max_edge: usize) -> SourceRef {
        let mut r = self.origin_ref(&p.source, max_edge);
        if let SourceRef::File { outliers, infrared, lens, .. } = &mut r {
            *outliers = p.develop.removes_hot_pixels();
            *infrared = super::uses_infrared(p, &p.develop);
            *lens = chosen_lens(p);
        }
        r
    }

    /// How to load `origin` at most `max_edge` pixels long, ignoring decoded sources in memory (a
    /// render worker in another wasm instance builds its sources from this).
    pub fn origin_ref(&mut self, origin: &Source, max_edge: usize) -> SourceRef {
        match origin {
            Source::Demo { scene } => {
                if self.scenes.is_empty() {
                    self.scenes = lightcraft_scenes::demo_library();
                }
                match self.scenes.iter().find(|s| s.id == *scene) {
                    Some(s) => SourceRef::Demo { scene: Box::new(s.clone()), max_edge },
                    None => SourceRef::File {
                        path: format!("demo:{scene}"),
                        max_edge,
                        loader: None,
                        fallback: None,
                        denoise: None,
                        camera_profile: None,
                        outliers: false,
                        infrared: false,
                        lens: None,
                        reduced: None,
                    },
                }
            }
            Source::File { path } => SourceRef::File {
                path: path.clone(),
                max_edge,
                loader: self.file_loader.clone(),
                fallback: None,
                denoise: None,
                camera_profile: None,
                outliers: false,
                infrared: false,
                lens: None,
                reduced: None,
            },
        }
    }
}

/// The profile chosen by hand for photo `p` ([`lightcraft_develop::LensSource::Chosen`], issue #1049), which its raw is
/// decoded with ([`super::RawDecode::lens`]); `None` for a profile the file or the lens database gave it.
pub fn chosen_lens(p: &Photo) -> Option<Box<EmbeddedLens>> {
    p.embedded_lens.clone().filter(|l| l.source == lightcraft_develop::LensSource::Chosen)
}
