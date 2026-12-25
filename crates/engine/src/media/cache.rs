use super::settings_hash::SettingsHashes;
use super::source::{DecodedSource, DenoiseSpec, PairLoader, RENDERED_MEM_BYTES, SourceLevel, SourceRef, THUMB_SOURCE_BYTES};
use super::{Arc, DcpProfile, DevelopSettings, HashMap, Hasher128, Lru, MediaCache, Photo, PhotoId, PreviewCache, Rgb32f, Source, SourceInfo};
use lightcraft_develop::EmbeddedLens;
use lightcraft_preview::WriteGate;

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

/// The camera profiles of a session as an import's worker decodes with them ([`MediaCache::camera_profiles_now`]).
#[derive(Default)]
pub(crate) struct CameraProfiles {
    imported: HashMap<String, super::LoadedCameraProfile>,
    pub(crate) folders: crate::dcp_folders::DcpFolders,
}

impl CameraProfiles {
    /// [`MediaCache::camera_profile_of`] for photo `p` developed with profile setting `profile_id`.
    pub(crate) fn of(&self, p: &Photo, profile_id: &str, infrared: bool) -> Option<(String, Arc<DcpProfile>)> {
        resolve_camera_profile(&self.imported, &self.folders, p, profile_id, infrared)
    }
}

/// The camera profile folders' profile photo `p` develops with under profile setting `profile_id`: the one it names, unless
/// that is made for another camera (an id read before its profile was indexed was never checked), or its camera's automatic
/// one when the setting names no camera profile and the photo doesn't ask for the infrared look (`infrared`), which any
/// camera profile would replace.
fn folder_profile<'a>(
    folders: &'a crate::dcp_folders::DcpFolders,
    p: &Photo,
    profile_id: &str,
    infrared: bool,
) -> Option<&'a crate::dcp_folders::Entry> {
    if crate::cmd::dcp_profiles::is_dcp_id(profile_id) {
        return folders.snapshot.by_id(profile_id).filter(|e| e.fits(crate::presets::photo_camera(&p.meta)));
    }
    folders.automatic_for(p).filter(|_| !infrared)
}

/// The one rule for the camera profile a photo is decoded with ([`MediaCache::camera_profile_of`]): renders, their cached
/// sources and an import's measurements go by it.
fn resolve_camera_profile(
    imported: &HashMap<String, super::LoadedCameraProfile>,
    folders: &crate::dcp_folders::DcpFolders,
    p: &Photo,
    profile_id: &str,
    infrared: bool,
) -> Option<(String, Arc<DcpProfile>)> {
    let d = match imported.get(profile_id) {
        Some(d) => d.clone(),
        None => folders.load(folder_profile(folders, p, profile_id, infrared)?)?,
    };
    let from = if crate::cmd::dcp_profiles::is_dcp_id(profile_id) { format!("{profile_id}#") } else { "auto:".to_string() };
    Some((format!("{from}{:016x}", d.fingerprint), d.profile))
}

impl Default for MediaCache {
    fn default() -> Self {
        let budget = crate::memory::cache_share(crate::memory::budget());
        MediaCache {
            settings_hashes: SettingsHashes::default(),
            thumbs: Lru::new(THUMB_SOURCE_BYTES.min(budget)),
            previews: Vec::new(),
            unmeasurable_scans: HashMap::new(),
            full: Vec::new(),
            wb_held: None,
            full_capacity: 1,
            on_screen: None,
            preview_capacity: 0,
            budget,
            file_loader: None,
            reduced_loader: None,
            file_probe: None,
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
            dcp_folders: Default::default(),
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

    /// Forget every decoded source (photo ids changed meaning, e.g. another library was opened).
    pub fn clear_sources(&mut self) {
        self.settings_hashes = SettingsHashes::default();
        self.thumbs = Lru::new(THUMB_SOURCE_BYTES.min(self.budget));
        self.previews.clear();
        self.unmeasurable_scans.clear();
        self.full.clear();
        self.wb_held = None;
    }

    /// Release decoded pixels for photos other than the ones in use and the on-screen photo.
    /// Rendered previews, cache limits and job-owned sources stay available.
    pub fn release_cold_sources(&mut self, keep: impl Fn(PhotoId) -> bool) {
        let on_screen = self.on_screen;
        let keep = |id| Some(id) == on_screen || keep(id);
        self.thumbs.retain(|&id| keep(id));
        self.previews.retain(|e| keep(e.0));
        self.full.retain(|e| keep(e.0));
    }

    /// How many full-resolution originals to keep at once (at least one). Compare and Reference
    /// views zoomed to 1:1 cut windows from two photos' originals: with room for one, every window
    /// render of one side would evict the other side's original and decode its own again. Lowering
    /// it drops the least recently used originals at once.
    pub fn set_full_capacity(&mut self, n: usize) {
        self.full_capacity = n.max(1);
        self.trim_full();
    }

    /// The photo the loupe shows (the frontend sets it every frame; `None` in other views). Its original stays
    /// even over budget: a 64 MP original (797 MB as linear float) alone exceeds the default share, and evicting it
    /// made every pan of a zoomed view decode the raw again. Showing another photo lets it go at once.
    pub fn set_on_screen(&mut self, id: Option<PhotoId>) {
        if self.on_screen != id {
            self.on_screen = id;
            self.enforce_budget();
        }
    }

    fn trim_full(&mut self) {
        while self.full.len() > self.full_capacity {
            let oldest = self.full.iter().enumerate().min_by_key(|(_, e)| e.2).map(|(i, _)| i).unwrap_or(0);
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
    /// until they fit the budget. The newest preview-level source (the photo on screen, or the
    /// one just decoded) is never evicted here, nor is the original of the photo on screen
    /// ([`Self::set_on_screen`]).
    pub fn enforce_budget(&mut self) {
        // The on-screen original is never evicted here, so it does not count either: counted, a 64 MP original (760 MiB)
        // nearly fills the default share (768 MiB) alone and everything else went instead — the photo's preview and
        // thumbnail sources and the neighbours' were decoded again from the raw on every edit, zoom-out and step.
        let pinned: usize = self.full.iter().filter(|e| Some(e.0) == self.on_screen).map(|e| e.1.bytes()).sum();
        let mut held = self.held().saturating_sub(pinned);
        while held > self.budget {
            let newest_preview = self.previews.iter().map(|e| e.2).max();
            let candidates = [
                self.thumbs.oldest_tick().map(|t| (t, 0)),
                self.previews.iter().filter(|e| Some(e.2) != newest_preview).map(|e| e.2).min().map(|t| (t, 1)),
                self.full.iter().filter(|e| Some(e.0) != self.on_screen).map(|e| e.2).min().map(|t| (t, 2)),
                self.rendered.oldest_tick().map(|t| (t, 3)),
            ];
            let Some((tick, which)) = candidates.into_iter().flatten().min() else { break };
            let freed = match which {
                0 => self.thumbs.pop_oldest(),
                1 => self.previews.iter().position(|e| e.2 == tick).map(|i| self.previews.remove(i).1.bytes()),
                2 => self.full.iter().position(|e| e.2 == tick).map(|i| self.full.remove(i).1.bytes()),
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
        match level {
            SourceLevel::Thumb => self.thumbs.get(&id).cloned(),
            SourceLevel::Preview => self.previews.iter_mut().find(|e| e.0 == id).map(|e| {
                e.2 = lightcraft_preview::next_tick();
                e.1.clone()
            }),
            SourceLevel::Full => self.full.iter_mut().find(|e| e.0 == id).map(|e| {
                e.2 = lightcraft_preview::next_tick();
                e.1.clone()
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
        let cached = || {
            self.thumbs
                .peek(&id)
                .into_iter()
                .chain(self.previews.iter().filter(|e| e.0 == id).map(|e| &e.1))
                .chain(self.full.iter().filter(|e| e.0 == id).map(|e| &e.1))
                .filter(|s| s.infrared == infrared && s.camera_profile.as_deref() == profile && s.fits_lens(lens))
        };
        match cached().find(|s| s.info.is_some()).or_else(|| cached().next()) {
            Some(s) => s.info_or(header),
            None => header,
        }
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

    pub(crate) fn insert_source(&mut self, id: PhotoId, level: SourceLevel, img: DecodedSource) {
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
                self.full.retain(|e| e.0 != id);
                self.full.push((id, img, tick));
                self.trim_full();
            }
        }
        self.enforce_budget();
    }

    /// Forget a photo's decoded sources (e.g. after its file changed).
    pub fn forget(&mut self, id: PhotoId) {
        self.thumbs.remove(&id);
        self.previews.retain(|e| e.0 != id);
        self.unmeasurable_scans.remove(&id);
        self.full.retain(|e| e.0 != id);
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
            SourceLevel::Full => self.full.iter().any(|e| e.0 == id),
        }
    }

    /// Decoded sources held: (thumbnail level, preview level, full size).
    pub fn usage(&self) -> (crate::memory::Usage, crate::memory::Usage, crate::memory::Usage) {
        use crate::memory::Usage;
        // The selector's held source is preview-sized pixels too (see `wb_held`); counted, never evicted by the budget.
        let held = self.wb_held.iter().map(|h| h.2.bytes());
        let previews = Usage::new(self.previews.len() + held.len(), self.previews.iter().map(|e| e.1.bytes()).chain(held).sum());
        let full = Usage::new(self.full.len(), self.full.iter().map(|e| e.1.bytes()).sum());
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
        self.get_source(p.id, level)
            .filter(|a| a.fits_outliers(outliers) && a.fits_lens(lens.as_deref()) && self.cached_source_stands_in(a, p, wanted.as_ref()))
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

    /// [`Self::source_ref`] without the photo's imported camera profile (keeping its denoised picture): a smart
    /// preview keeps the file's own colour, and a cached source developed with the profile doesn't stand in for it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn source_ref_without_profile(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        self.source_ref_for(p, level, true, None)
    }

    fn source_ref_with(&mut self, p: &Photo, level: SourceLevel, cached: bool) -> SourceRef {
        let wanted = self.camera_profile_of(p);
        self.source_ref_for(p, level, cached, wanted)
    }

    /// [`Self::source_ref_with`] developed with camera profile `wanted` (none: the file's own colour).
    fn source_ref_for(&mut self, p: &Photo, level: SourceLevel, cached: bool, wanted: Option<(String, Arc<DcpProfile>)>) -> SourceRef {
        let mut r = self.source_ref_plain(p, level, cached, wanted);
        if let (SourceRef::File { denoise, .. }, Some((spec, loader))) = (&mut r, self.denoise.get(p.id)) {
            *denoise = Some((spec.clone(), loader.clone()));
        }
        r
    }

    /// Is photo `p`'s original known to be missing (cached answer only)?
    fn original_offline(&self, p: &Photo) -> bool {
        matches!(&p.source, Source::File { path } if self.availability.is_offline(path))
    }

    fn source_ref_plain(&mut self, p: &Photo, level: SourceLevel, cached: bool, wanted: Option<(String, Arc<DcpProfile>)>) -> SourceRef {
        let outliers = p.develop.removes_hot_pixels();
        let infrared = super::uses_infrared(p, &p.develop);
        let lens = chosen_lens(p);
        // (a source developed with another camera profile, or none, doesn't stand in; a smart preview
        // has no camera profile, so a cached proxy source only stands in while the original is offline —
        // both profiles being none is not a match)
        if cached
            && let Some(a) = self
                .get_source(p.id, level)
                .filter(|a| a.fits_outliers(outliers) && a.fits_lens(lens.as_deref()) && self.cached_source_stands_in(a, p, wanted.as_ref()))
        {
            return SourceRef::Loaded(Box::new(a));
        }
        // a thumbnail of a photo whose preview or full source is decoded (the one in the loupe) is cut from it; not
        // with a denoised picture, which the thumbnail would lose, nor from one decoded with another camera profile
        if cached
            && level == SourceLevel::Thumb
            && self.denoise.spec(p.id).is_none()
            && let Some(big) = [SourceLevel::Preview, SourceLevel::Full].into_iter().find_map(|level| {
                self.get_source(p.id, level)
                    .filter(|b| b.fits_outliers(outliers) && b.fits_lens(lens.as_deref()) && self.cached_source_stands_in(b, p, wanted.as_ref()))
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

    /// The camera profile photo `p` develops with, when there is one: what a source decoded with it is tagged with (its
    /// id and the file's fingerprint), and the profile. It is the one its profile setting names (imported, or from a
    /// camera profile folder), else — for a raw other than a DNG, which has its own — its camera's profile of the
    /// default name the user set, from a camera profile folder ([`crate::dcp_folders`]).
    pub fn camera_profile_of(&self, p: &Photo) -> Option<(String, Arc<DcpProfile>)> {
        resolve_camera_profile(&self.camera_profiles, &self.dcp_folders, p, &p.develop.profile.id, super::uses_infrared(p, &p.develop))
    }

    /// [`Self::camera_profile_of`] for `p` under profile setting `profile_id`, with or without the infrared look.
    pub(crate) fn camera_profile_for(&self, p: &Photo, profile_id: &str, infrared: bool) -> Option<(String, Arc<DcpProfile>)> {
        resolve_camera_profile(&self.camera_profiles, &self.dcp_folders, p, profile_id, infrared)
    }

    /// The camera profiles as they are now, for an import's worker: it decodes with what the session would.
    pub(crate) fn camera_profiles_now(&self) -> CameraProfiles {
        CameraProfiles { imported: self.camera_profiles.clone(), folders: self.dcp_folders.reader() }
    }

    /// What the camera profiles decode to, as one number: it changes when an imported profile is added, removed or
    /// replaced by other data under the same id, and when the camera profile folders' choice for a raw with none can
    /// change (a new index, a profile hidden or shown, one that can no longer be read or can again, the automatic choice
    /// or the default names changed), whatever the catalog did.
    pub fn camera_profiles_stamp(&self) -> u64 {
        let imported =
            self.camera_profiles.iter().fold(0u64, |a, (id, d)| a.wrapping_add(Hasher128::new().str(id).u64(d.fingerprint).finish().0 as u64));
        let f = &self.dcp_folders;
        // (a new scan, and every profile hidden or shown again, makes a new snapshot)
        let folders = Hasher128::new()
            .u64(f.generation())
            .u64(f.unusable_stamp())
            .u64(u64::from(f.settings.automatic))
            .str(&f.settings.default_name)
            .finish()
            .0 as u64;
        imported.wrapping_add(folders)
    }

    /// The camera profile folders' profile `p` develops with when no camera profile is chosen: one made for its
    /// camera ([`crate::dcp_folders::DcpFolders::automatic_for`], [`Self::camera_profile_of`]).
    pub fn auto_camera_profile(&self, p: &Photo) -> Option<&crate::dcp_folders::Entry> {
        self.dcp_folders.automatic_for(p).filter(|_| !super::uses_infrared(p, &p.develop))
    }

    /// What the source of `p` is decoded with under profile setting `profile_id`, as a number: the fingerprint of the
    /// camera profile ([`Self::camera_profile_of`]), 0 for none.
    pub(crate) fn decode_profile_salt(&self, p: &Photo, profile_id: &str) -> u64 {
        if let Some(d) = self.camera_profiles.get(profile_id) {
            return d.fingerprint;
        }
        folder_profile(&self.dcp_folders, p, profile_id, super::uses_infrared(p, &p.develop)).map_or(0, |e| self.dcp_folders.usable_fingerprint(e))
    }

    /// What a render of `p` with profile `profile_id` adds to its cache keys: the fingerprint of the camera profile it
    /// develops with ([`Self::camera_profile_of`]), 0 for none (also for a camera profile this library no longer has:
    /// it renders without it, as it does without a folder's profile made for another camera). For a creative profile (`.cube` LUT, profile read from XMP, [`Self::imported_profiles`];
    /// 0 when made for another camera than photo `p`'s) it is that profile's fingerprint, with the camera profile
    /// folders' automatic profile of the photo's camera ([`Self::auto_camera_profile`]) mixed in when there is one.
    /// A render job reads it while it takes its snapshot of the imported profiles ([`Self::with_profiles_for`]), so
    /// its key and its pixels come from the same content. Read from the index alone: no profile file is opened.
    pub fn camera_profile_salt(&self, p: &Photo, profile_id: &str) -> u128 {
        if crate::cmd::dcp_profiles::is_dcp_id(profile_id) {
            return u128::from(self.decode_profile_salt(p, profile_id));
        }
        let creative = self.imported_profiles.fingerprint_for(profile_id, crate::presets::photo_camera(&p.meta));
        match self.auto_camera_profile(p) {
            Some(e) => Hasher128::new().u64(creative as u64).u64((creative >> 64) as u64).u64(self.dcp_folders.usable_fingerprint(e)).finish().0,
            None => creative,
        }
    }

    /// Whether `a` uses the infrared mode and camera profile that settings of photo `p` need, and the photo's chosen
    /// lens (a raw's Remove Hot Pixels, which moves a single photosite, is not asked). An import look can have
    /// different settings from the photo's current edit.
    pub(crate) fn decoded_fits(&self, a: &DecodedSource, p: &Photo, settings: &DevelopSettings) -> bool {
        let infrared = super::uses_infrared(p, settings);
        let wanted = resolve_camera_profile(&self.camera_profiles, &self.dcp_folders, p, &settings.profile.id, infrared).map(|(tag, _)| tag);
        a.infrared == infrared && a.camera_profile.as_deref() == wanted.as_deref() && a.fits_lens(chosen_lens(p).as_deref())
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
