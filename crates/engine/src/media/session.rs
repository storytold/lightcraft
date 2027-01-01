use super::quick::{QuickJob, content_key, embedded_thumb_key, source_info, uses_infrared};
use super::render::{OriginalKeys, RenderJob, RenderResult};
use super::settings_hash::with_process;
use super::source::{PreviewLoader, RENDER_CACHE_VERSION, SourceLevel, SourceRef, THUMB_SIZES, face_edge, source_edge_needed, thumb_bucket};
use super::{Arc, DevelopSettings, Hash128, Hasher128, MediaKind, Op, Photo, PhotoId, RenderRequest, Rendered, Rgb32f, Source, SourceInfo};
use crate::wb_sample::{WbLoadJob, WbLoaded, WbSourceKey};

/// What one command read of the headers of each file, by its path: a photo and its virtual copies share one, and it is read
/// once for all of them. `None`: it couldn't be read. With each, the file's stamp from just before that read: the file there by
/// now can be another one.
pub(crate) type HeaderReads = std::collections::HashMap<String, (Option<crate::import::RestoreStamp>, Option<super::ProbeInfo>)>;

/// Every render uses the same interpretation, including original-cache fallback
/// and relative white balance. Keep the existing decoder-specific ORF identity.
pub(super) fn render_interpretation(p: &Photo, settings: &DevelopSettings) -> u64 {
    camera_interpretation(p, settings) ^ local_tone_salt(p, settings)
}

/// What earlier versions kept of a turned photo with the camera's local tone mapping has it in the wrong places
/// (#7278): only the renders of the photos that use it are made again.
fn local_tone_salt(p: &Photo, settings: &DevelopSettings) -> u64 {
    if settings.profile.camera_local_tone && p.develops_raw() { 0x7278_0000_0000_0001 } else { 0 }
}

/// [`render_interpretation`] without the local tone mapping's salt: what a picture that never went through the
/// sensor render (the camera's own JPEG) is kept under.
fn camera_interpretation(p: &Photo, settings: &DevelopSettings) -> u64 {
    let decoder = super::quick::decoder_key_for(p, settings);
    if decoder != 0 {
        return decoder;
    }
    // Preserve existing cache hits for sensor raws whose decoder did not change.
    match crate::smart::raw_interpretation(p) {
        Some(false) => Hasher128::new().str("raw-render").u64(0).finish().0 as u64 | 1,
        _ => 0,
    }
}

/// What the measured camera profiles add to the key of a picture on screen: a raw developed with others is another
/// picture, so a view that stays open renders it again.
fn profiles_on_screen(p: &Photo) -> u64 {
    if p.develops_raw() { crate::camera_profiles::profiles_key().rotate_left(53) } else { 0 }
}

/// What a profile salt ([`crate::media::MediaCache::camera_profile_salt`]) adds to a 128-bit cache key: its low half, as a camera
/// profile's 64-bit fingerprint always did, and its high half when it has one (an imported creative profile's 128-bit
/// fingerprint), so the keys of renders with a camera profile stay as they were. Nothing for no profile.
fn salt_profile(k: &mut Hasher128, salt: u128) {
    if salt != 0 {
        k.str("dcp").u64(salt as u64);
        let high = (salt >> 64) as u64;
        if high != 0 {
            k.u64(high);
        }
    }
}

/// A profile salt folded into the 64 bits of an in-memory request key.
fn fold_salt(salt: u128) -> u64 {
    salt as u64 ^ (salt >> 64) as u64
}

/// What the photo and its file add to an in-memory request key: two photos with the same settings and size must not
/// share a result (a view slot showing photo A would otherwise look current for photo B), and a file changed on disk
/// (Reload) renders afresh.
fn photo_key(id: PhotoId, content_key: &str) -> u64 {
    id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (Hasher128::new().str(content_key).finish().0 as u64).rotate_left(17)
}

impl crate::Session {
    /// A legacy Smart Preview can use the catalog's as-shot WB for its pixels. The original's
    /// decoder supplies its own WB, so leave the keys of online RAW sources and renders alone.
    fn smart_wb_key(&self, p: &Photo) -> u64 {
        self.source_wb_key(p, None)
    }

    fn source_wb_key(&self, p: &Photo, source: Option<&SourceRef>) -> u64 {
        let (Some(dir), Source::File { path }) = (&self.media.smart_dir, &p.source) else { return 0 };
        if !p.develops_raw() || p.relative_wb() {
            return 0;
        }
        let offline_proxy = || self.media.availability.is_offline(path) && self.media.smart_availability.exists(dir, p);
        let proxy = match source {
            // A cached image without decoder facts also takes its white balance from the catalog.
            Some(SourceRef::Loaded(decoded) | SourceRef::Fit { from: decoded, .. }) => {
                decoded.from_proxy || (decoded.info.is_none() && offline_proxy())
            }
            Some(SourceRef::Smart { .. }) => true,
            Some(_) => false,
            None => offline_proxy(),
        };
        if !proxy {
            // Keep the original's cached render available when there is no Smart Preview.
            return 0;
        }
        let (temp, tint) = p.as_shot_wb.unwrap_or((5500.0, 0.0));
        let mut key = Hasher128::new();
        key.str("smart-preview-wb").u64(temp.to_bits()).u64(tint.to_bits());
        if p.fitted_look() {
            key.str("legacy-relative-white-balance");
        }
        key.finish().0 as u64 | 1
    }

    fn with_smart_wb(ck: Hash128, smart_wb: u64) -> Hash128 {
        if smart_wb == 0 { ck } else { Hasher128::new().u64(ck.0 as u64).u64((ck.0 >> 64) as u64).str("smart-preview-wb").u64(smart_wb).finish() }
    }

    /// Build a render job for `id` fitting `max_w × max_h`. `before` renders the unedited look.
    pub fn render_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, before: bool, apply_crop: bool) -> Option<RenderJob> {
        self.build_job(id, max_w, max_h, before, apply_crop, None)
    }

    /// A grid/filmstrip thumbnail job: the long edge is rounded up to one of [`THUMB_SIZES`]
    /// (≥ `long_edge`) and the result comes from / goes to the thumbnail cache (memory + disk).
    /// `None` for a video: the image decoders can't read one, so none is asked to (issue #2682).
    pub fn thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        let job = self.queued_thumb_job(id, long_edge)?;
        Some(self.single_job(job))
    }

    /// Keep a synchronous request usable even if its proxy is unlinked before the render.
    /// Batch jobs and the background UI must leave pixel loading to the worker.
    fn single_job(&self, job: RenderJob) -> RenderJob {
        #[cfg(not(target_arch = "wasm32"))]
        let job = {
            let mut job = job;
            if matches!(job.source, SourceRef::Smart { .. })
                && !self.media.smart_availability.is_background()
                && !job.cache_reads().any(|(cache, key)| cache.get_at(job.cache_generation, key).is_some())
                && job.cached_view().is_none()
                && let SourceRef::Smart { path, decoded } = &mut job.source
            {
                *decoded = path.load().ok().map(Box::new);
            }
            job
        };
        job
    }

    pub(crate) fn queued_thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        if self.catalog.photo(id).is_some_and(|p| p.is_video()) {
            return None;
        }
        let b = thumb_bucket(long_edge);
        let mut job = self.build_job(id, b, b, false, true, Some(b))?;
        // (a thumbnail may develop a smaller copy of the raw image that the file keeps, unless its look needs the
        // look's decode: such copies are in DNGs only, and looks are not)
        let for_look = self.catalog.photo(id).is_some_and(|p| self.media.for_look(p));
        if let SourceRef::File { reduced, .. } = &mut job.source
            && !for_look
        {
            reduced.clone_from(&self.media.reduced_loader);
        }
        Some(job)
    }

    /// A historical edit may need a different denoised source than the one indexed for the live edit.
    ///
    /// `temporary`: the render is a preview of settings the photo may never get (a preset hovered, a thumbnail of a
    /// preset or profile). A picture that differs from the photo's by Remove Hot Pixels alone is then only used when
    /// it is already made: such settings are common, and making it would run the whole model inside the render.
    fn snapshot_source(&mut self, p: &Photo, settings: &Arc<DevelopSettings>, level: SourceLevel, temporary: bool) -> (SourceRef, u64) {
        let mut q = p.clone();
        q.develop = settings.clone();
        // (another model, or Remove Hot Pixels switched the other way, has a denoised picture of its own: #5650)
        let other_model = settings.enhance.denoise_model != p.develop.enhance.denoise_model;
        if settings.denoise_amount() > 0.0 && (other_model || settings.removes_hot_pixels() != p.develop.removes_hot_pixels()) {
            self.denoise_refresh_active(false);
            let make_missing = self.denoise_auto() && (other_model || !temporary);
            let wanted = self.denoise_for_settings(&q, settings, make_missing).ok().flatten();
            let salt = wanted.as_ref().map_or(0, |(s, _)| Hasher128::new().str(&s.key).finish().0 as u64 | 1);
            let mut source = self.media.source_ref_uncached(&q, level);
            if let SourceRef::File { denoise, .. } = &mut source {
                *denoise = wanted;
            }
            (source, salt)
        } else {
            // (these settings are not the photo's own, so the source keeps the photo's own decode: a look decode for a
            // hovered look or a Before side without one, or a plain one for a hovered profile or a Before side with
            // a look, would replace the cached one and decode the raw again at the next ordinary render)
            (self.media.source_ref_temporary(p, &q, level), self.media.denoise_salt(p.id, settings))
        }
    }

    fn build_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        before: bool,
        apply_crop: bool,
        thumb_bucket: Option<usize>,
    ) -> Option<RenderJob> {
        self.steady_job(|s| s.build_job_once(id, max_w, max_h, before, apply_crop, thumb_bucket))
    }

    /// The job `make` makes, its source and its keys all by the same camera profiles, which it then says it stands for.
    fn steady_job(&mut self, mut make: impl FnMut(&mut Self) -> Option<RenderJob>) -> Option<RenderJob> {
        let (job, profiles) = crate::camera_profiles::steady(|| make(self));
        job.map(|job| RenderJob { profiles, ..job })
    }

    fn build_job_once(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        before: bool,
        apply_crop: bool,
        thumb_bucket: Option<usize>,
    ) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        let settings = if before { Arc::new(self.before_settings(&p)) } else { p.develop.clone() };
        let level = SourceLevel::for_size(if thumb_bucket.is_some() {
            max_w.max(max_h) // (grid thumbnails of tight crops stay cheap)
        } else {
            source_edge_needed(&p, &settings, apply_crop, max_w.max(max_h))
        });
        // the Before side develops with the Before settings' camera profile (or none), not the edit's, from the photo's
        // own decode (a photo with a look has the look's decode, whatever its Before settings name)
        let (source, denoise_salt) = if before {
            self.snapshot_source(&p, &settings, level, false)
        } else {
            (self.media.source_ref(&p, level), self.media.denoise_salt(id, &settings))
        };
        let request = RenderRequest { apply_crop, ..RenderRequest::fit(max_w, max_h) };
        // (the photo and its file's content are part of the key: `photo_key`)
        let content_key = content_key(&p);
        let source_key = super::quick::source_identity(&p, &settings);
        let decoder = render_interpretation(&p, &settings);
        // Temporary "before" settings must not replace the photo's cached develop hash.
        let settings_hash =
            if before { settings.hash64() ^ crate::files::hot_pixel_key(&settings) } else { self.media.settings_hashes.get(id, &settings) };
        // AI Defringe's correction, when it is on and made: its key is part of the render's
        let ai_defringe = if before { None } else { self.aidefringe_for_render(&p, &settings, false).ok().flatten() };
        let salt = denoise_salt ^ ai_defringe.as_ref().map_or(0, |a| a.key().rotate_left(11));
        let profile_salt = self.media.camera_profile_salt(&p, &settings.profile.id);
        let lens = super::quick::lens_key(&p);
        let smart_wb = self.source_wb_key(&p, Some(&source));
        let key = settings_hash
            ^ ((max_w as u64) << 40)
            ^ ((max_h as u64) << 20)
            ^ (apply_crop as u64)
            ^ (level as u64) << 60
            ^ photo_key(id, &content_key)
            ^ salt
            ^ self.denoise.texture_epoch(denoise_salt)
            ^ fold_salt(profile_salt).rotate_left(29)
            ^ lens.rotate_left(37)
            ^ decoder.rotate_left(43)
            ^ smart_wb.rotate_left(47)
            ^ profiles_on_screen(&p);
        let thumb_key = |b: usize, decoder: u64| {
            let mut k = Hasher128::new();
            k.str(&content_key).u64(settings_hash).u64(b as u64).u64(RENDER_CACHE_VERSION);
            with_process(&mut k, &settings).u64(crate::camera_profiles::cache_key());
            // (only a render that uses a denoised picture has it in its key, so every other thumbnail stays valid)
            if salt != 0 {
                k.u64(salt);
            }
            // (likewise an imported camera profile's file: deleted or replaced, the thumbnail renders afresh)
            salt_profile(&mut k, profile_salt);
            // (likewise a database lens profile: thumbnails of every other photo keep their keys)
            if lens != 0 {
                k.u64(lens);
            }
            if decoder != 0 {
                k.str("decoder").u64(decoder);
            }
            k.finish()
        };
        let cache = thumb_bucket.map(|b| (self.media.rendered.clone(), Self::with_smart_wb(thumb_key(b, decoder), smart_wb)));
        // (the camera JPEG standing for an unedited raw's thumbnail never went through the sensor render: it keeps its
        // key from before the local tone mapping's, #7278)
        let camera_decoder = camera_interpretation(&p, &settings);
        let original_keys = OriginalKeys {
            cache: thumb_bucket.filter(|_| smart_wb != 0).map(|b| thumb_key(b, decoder)),
            embedded: thumb_bucket.filter(|_| camera_decoder != decoder).map(|b| thumb_key(b, camera_decoder)),
            ..OriginalKeys::default()
        };
        // an online-only original is never read for a thumbnail: that would download it, and a grid scrolled through
        // a synced library would download it photo by photo (Build Previews still renders it). Whether it is one is
        // asked where the job runs, whatever source the job holds. What Build Previews kept, the largest size, may
        // answer a smaller one
        let cache_only = thumb_bucket.map(|b| {
            let largest = THUMB_SIZES[THUMB_SIZES.len() - 1];
            super::render::CacheOnly {
                check: self.media.online_only,
                larger: (b < largest).then(|| Self::with_smart_wb(thumb_key(largest, decoder), smart_wb)),
            }
        });
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            profiles: None,
            source_key: Some(source_key),
            last_read: self.reload_tickets.last_read(&p),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.media.with_profiles_for(&p, source_info(&p)),
            settings,
            request,
            key,
            cache,
            stages: None,
            view_cache: None,
            original_keys,
            display: None,
            on_screen: false,
            needs_look: false,
            slide: None,
            preview_cut: None,
            display_fit: None,
            ai_defringe,
            curve_input: None,
            cache_only,
            source_edge: None,
            shapes: self.media.shape_watch(&p, self.reload_tickets.watch(&p)),
        })
    }

    /// A render of `id` with `settings` in place of its own, fitting `max_w × max_h` (the loupe's
    /// temporary preview while hovering a preset or profile; nothing is committed or cached). The
    /// source is decoded for the photo's own profile, so a measured look previewed on a photo without
    /// one undoes the profile's table approximately (`MediaCache::for_look`) rather than replacing
    /// the photo's decode in memory.
    pub fn preview_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool, settings: &DevelopSettings) -> Option<RenderJob> {
        self.steady_job(|s| s.preview_job_once(id, max_w, max_h, apply_crop, settings))
    }

    fn preview_job_once(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool, settings: &DevelopSettings) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        // the source as these settings develop it: another camera profile (or none) decodes anew
        let mut p = (**self.catalog.photo(id)?).clone();
        job.settings = Arc::new(settings.clone());
        let (source, denoise_salt) = self.snapshot_source(&p, &job.settings, job.level, true);
        job.source = source;
        p.develop = job.settings.clone();
        job.source_key = Some(super::quick::source_identity(&p, settings));
        job.ai_defringe = self.aidefringe_for_render(&p, settings, false).ok().flatten();
        // (the imported camera profile's file is in the key, as in `render_job`'s: a profile file replaced under the
        // same id is a new picture)
        let profile_salt = self.media.camera_profile_salt(&p, &settings.profile.id);
        // (the photo's database lens profile stays part of it: a profile looked up again renders afresh)
        let lens = self.catalog.photo(id).map_or(0, |p| super::quick::lens_key(p));
        let decoder = render_interpretation(&p, settings);
        job.key = settings.hash64()
            ^ denoise_salt
            ^ self.denoise.texture_epoch(denoise_salt)
            ^ crate::files::hot_pixel_key(settings)
            ^ ((max_w as u64) << 40)
            ^ ((max_h as u64) << 20)
            ^ (apply_crop as u64)
            ^ (job.level as u64) << 60
            // (the photo too, as in `render_job`'s: the same look hovered on the next photo is another picture)
            ^ photo_key(id, &content_key(&p))
            ^ fold_salt(profile_salt).rotate_left(29)
            ^ lens.rotate_left(37)
            ^ decoder.rotate_left(43)
            ^ self.smart_wb_key(&p).rotate_left(47)
            ^ profiles_on_screen(&p)
            ^ job.ai_defringe.as_ref().map_or(0, |a| a.key().rotate_left(11));
        Some(job)
    }

    /// `ck` with AI Defringe's correction in it, when the render uses one: a thumbnail rendered before the correction
    /// was there is not taken for one with it.
    fn with_ai_defringe(ck: Hash128, a: Option<&crate::aidefringe::ForRender>) -> Hash128 {
        match a {
            Some(a) => {
                let mut k = Hasher128::new();
                k.u64(ck.0 as u64).u64((ck.0 >> 64) as u64).str("aidefringe").u64(a.key());
                k.finish()
            }
            None => ck,
        }
    }

    /// Cache key of a variant thumbnail ([`Self::variant_job`]).
    /// `profile_salt`: [`MediaCache::camera_profile_salt`] of `settings`' profile.
    pub fn variant_key(p: &Photo, settings: &DevelopSettings, edge: usize, profile_salt: u128) -> Hash128 {
        let mut k = Hasher128::new();
        k.str(&content_key(p))
            .str("variant")
            .u64(settings.hash64() ^ crate::files::hot_pixel_key(settings))
            .u64(edge as u64)
            .u64(RENDER_CACHE_VERSION);
        with_process(&mut k, settings).u64(crate::camera_profiles::cache_key());
        salt_profile(&mut k, profile_salt);
        let lens = super::quick::lens_key(p);
        if lens != 0 {
            k.u64(lens);
        }
        let decoder = render_interpretation(p, settings);
        if decoder != 0 {
            k.str("decoder").u64(decoder);
        }
        k.finish()
    }

    /// A thumbnail of `id` rendered with `settings` instead of its own (profile and preset
    /// browsers): from the thumbnail-level source, long edge `edge` (≤ 512), cropped. The result
    /// is cached (memory + the library's disk cache) under the photo's content and the settings
    /// hash, so a variant renders once; `key` is derived from the same hash, so a frontend can
    /// keep one texture per variant. Its source is decoded for the photo's own profile, as in
    /// [`Self::preview_job`].
    pub fn variant_job(&mut self, id: PhotoId, settings: &DevelopSettings, edge: usize) -> Option<RenderJob> {
        self.steady_job(|s| s.variant_job_once(id, settings, edge))
    }

    fn variant_job_once(&mut self, id: PhotoId, settings: &DevelopSettings, edge: usize) -> Option<RenderJob> {
        let mut p = (**self.catalog.photo(id)?).clone();
        let edge = edge.clamp(16, SourceLevel::Thumb.max_edge());
        let level = SourceLevel::Thumb;
        let settings = Arc::new(settings.clone());
        let (source, denoise_salt) = self.snapshot_source(&p, &settings, level, true);
        p.develop = settings.clone();
        // with AI Defringe's correction when these settings use it and it is made
        let ai_defringe = self.aidefringe_for_render(&p, &settings, false).ok().flatten();
        let base = Self::with_ai_defringe(
            Self::variant_key(&p, &settings, edge, self.media.camera_profile_salt(&p, &settings.profile.id)),
            ai_defringe.as_ref(),
        );
        let smart_wb = self.source_wb_key(&p, Some(&source));
        let denoised = |ck: Hash128| {
            if denoise_salt == 0 { ck } else { Hasher128::new().u64(ck.0 as u64).u64((ck.0 >> 64) as u64).str("denoise").u64(denoise_salt).finish() }
        };
        let ck = denoised(Self::with_smart_wb(base, smart_wb));
        let original_keys = OriginalKeys { cache: (smart_wb != 0).then(|| denoised(base)), ..OriginalKeys::default() };
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            profiles: None,
            source_key: Some(super::quick::source_identity(&p, &settings)),
            last_read: self.reload_tickets.last_read(&p),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.media.with_profile_for(&p, &settings.profile.id, source_info(&p)),
            settings,
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            key: (ck.0 as u64) ^ ((ck.0 >> 64) as u64) ^ self.denoise.texture_epoch(denoise_salt),
            cache: Some((self.media.rendered.clone(), ck)),
            stages: None,
            view_cache: None,
            original_keys,
            display: None,
            on_screen: false,
            needs_look: false,
            slide: None,
            preview_cut: None,
            display_fit: None,
            ai_defringe,
            curve_input: None,
            cache_only: None,
            source_edge: None,
            shapes: self.media.shape_watch(&p, self.reload_tickets.watch(&p)),
        })
    }

    /// A square close-up of `face` (normalized, in the photo's upright frame) for a People card: the
    /// photo's own look with its crop replaced by a square around the face (room for hair and chin),
    /// at least `edge` pixels across (rounded up to [`FACE_EDGE_STEP`], ≤ 512, so a tile size
    /// between two steps reuses the cached one). An unedited raw's tile is cut from the camera's
    /// embedded preview when that holds the square at [`crate::face_tiles::SOFT_LIMIT`] of the
    /// size asked or more ([`crate::face_tiles`]); else, and for every other photo, the source
    /// level is the smallest that keeps the face sharp, up to the preview. Cached (memory and the
    /// library's thumbnail cache on disk) like [`Self::variant_job`], and `key` likewise follows
    /// the content: a later launch shows the tile without reading the original.
    pub fn face_job(&mut self, id: PhotoId, face: lightcraft_geom::Rect, edge: usize) -> Option<RenderJob> {
        self.steady_job(|s| s.face_job_once(id, face, edge))
    }

    fn face_job_once(&mut self, id: PhotoId, face: lightcraft_geom::Rect, edge: usize) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        // `face` is on the upright (EXIF-oriented) photo; the crop below is in the frame after the
        // user's Rotate Left/Right, so carry the box (and the photo's size) over to it.
        let orient = p.develop.orientation;
        let face = orient.map_norm_rect(face);
        let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
        let (w, h) = if orient.swaps_axes() { (h, w) } else { (w, h) };
        let side = ((face.x1 - face.x0) * w).max((face.y1 - face.y0) * h) * 1.7;
        // finite, within the photo, and never wider than its short side (so the clamps below are valid)
        let side = if side.is_finite() { side.clamp(1.0, w.min(h)) } else { w.min(h) };
        let (cx, cy) = ((face.x0 + face.x1) / 2.0 * w, (face.y0 + face.y1) / 2.0 * h);
        let (cx, cy) = (if cx.is_finite() { cx } else { w / 2.0 }, if cy.is_finite() { cy } else { h / 2.0 });
        let (x0, y0) = (cx.clamp(side / 2.0, w - side / 2.0) - side / 2.0, cy.clamp(side / 2.0, h - side / 2.0) - side / 2.0);
        let rect = lightcraft_geom::Rect { x0: x0 / w, y0: y0 / h, x1: (x0 + side) / w, y1: (y0 + side) / h };
        let mut settings = (*p.develop).clone();
        settings.crop = lightcraft_develop::Crop { geometry: lightcraft_geom::CropGeometry { rect, angle: 0.0 }, ..Default::default() };
        let edge = face_edge(edge);
        // pixels along the long edge that leave `edge` across the crop
        let needed = (edge as f64 * w.max(h) / side).ceil().min(SourceLevel::Preview.max_edge() as f64);
        let level = SourceLevel::for_size(needed as usize);
        let source = self.media.source_ref(&p, level);
        // the photo's own look, so with its AI Defringe correction when it is on and made
        let ai_defringe = self.aidefringe_for_render(&p, &settings, false).ok().flatten();
        let base = Self::with_ai_defringe(
            Self::variant_key(&p, &settings, edge, self.media.camera_profile_salt(&p, &settings.profile.id)),
            ai_defringe.as_ref(),
        );
        let smart_wb = self.source_wb_key(&p, Some(&source));
        let ck = Self::with_smart_wb(base, smart_wb);
        let original_keys = OriginalKeys { cache: (smart_wb != 0).then_some(base), ..OriginalKeys::default() };
        // (a raw's embedded preview has no correction: a corrected tile is rendered)
        let preview_cut = if ai_defringe.is_some() { None } else { self.face_preview_cut(&p, rect, edge, needed as usize) };
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            profiles: None,
            source_key: Some(super::quick::source_identity(&p, &settings)),
            last_read: self.reload_tickets.last_read(&p),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.media.with_profiles_for(&p, source_info(&p)),
            settings: Arc::new(settings),
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            key: (ck.0 as u64) ^ ((ck.0 >> 64) as u64),
            cache: Some((self.media.rendered.clone(), ck)),
            stages: None,
            view_cache: None,
            original_keys,
            display: None,
            on_screen: false,
            needs_look: false,
            slide: None,
            preview_cut,
            display_fit: None,
            ai_defringe,
            curve_input: None,
            cache_only: None,
            source_edge: None,
            shapes: self.media.shape_watch(&p, self.reload_tickets.watch(&p)),
        })
    }

    /// How a face tile of `p` can come from its embedded preview ([`crate::face_tiles`]): only an
    /// unedited raw (whose grid thumbnail is that preview too) not known to be offline, upright as
    /// imported, with a preview loader installed. `rect` is the square around the face, `edge` the
    /// tile, `needed` the source's long edge the develop render would ask for.
    fn face_preview_cut(&self, p: &Photo, rect: lightcraft_geom::Rect, edge: usize, needed: usize) -> Option<crate::face_tiles::PreviewCut> {
        let (path, loader) = self.embedded_of(p)?;
        if p.develop.orientation != lightcraft_geom::Orientation::Normal || self.media.availability.is_offline(&path) || p.width == 0 || p.height == 0
        {
            return None;
        }
        let want = needed.max(edge).max(1);
        let min = (want as f64 * crate::face_tiles::SOFT_LIMIT).ceil() as usize;
        let aspect = f64::from(p.width) / f64::from(p.height);
        Some(crate::face_tiles::PreviewCut { path, loader, want, min, rect, aspect, edge })
    }

    /// Size-independent cache key of a photo's view render (loupe) for its current settings, and the
    /// original's key when that one is salted for an offline Smart Preview. The denoised picture, camera
    /// profile and lens profile in use are part of it (as of the render's own key, [`Self::variant_key`]):
    /// a view rendered before the photo's AI Denoise result was there is not shown as the denoised one.
    pub(crate) fn view_keys(&self, p: &Photo, apply_crop: bool) -> (Hash128, Option<Hash128>) {
        self.view_keys_for(p, apply_crop, None)
    }

    fn view_keys_for(&self, p: &Photo, apply_crop: bool, source: Option<&SourceRef>) -> (Hash128, Option<Hash128>) {
        let settings_hash = p.develop.hash64() ^ crate::files::hot_pixel_key(&p.develop);
        self.view_keys_with_hash(p, apply_crop, settings_hash, source)
    }

    /// The same keys when many photos share one settings hash.
    pub(crate) fn view_keys_with_hash(
        &self,
        p: &Photo,
        apply_crop: bool,
        settings_hash: u64,
        source: Option<&SourceRef>,
    ) -> (Hash128, Option<Hash128>) {
        let original = self.original_view_key(p, apply_crop, settings_hash, self.aidefringe_salt(p));
        let smart_wb = self.source_wb_key(p, source);
        (Self::with_smart_wb(original, smart_wb), (smart_wb != 0).then_some(original))
    }

    /// The first of [`Self::view_keys`]: where a render of `p` as it is now is kept.
    #[cfg(test)]
    pub(crate) fn view_key(&self, p: &Photo, apply_crop: bool) -> Hash128 {
        self.view_keys(p, apply_crop).0
    }

    /// The original's view key, the same whether or not it is offline, with the hash of `p`'s settings
    /// (`hash64() ^ hot_pixel_key`) already worked out: for the keys of many photos, most of which share their
    /// settings. `defringe` is what AI Defringe adds: the renderer's key takes [`Self::aidefringe_salt`] (the
    /// correction in memory now); what is kept across sessions takes [`Self::aidefringe_identity`] (the
    /// correction, wherever it is).
    pub(crate) fn original_view_key(&self, p: &Photo, apply_crop: bool, settings_hash: u64, defringe: u64) -> Hash128 {
        let salt = self.media.denoise_salt(p.id, &p.develop) ^ defringe.rotate_left(11);
        let profile_salt = self.media.camera_profile_salt(p, &p.develop.profile.id);
        let mut k = Hasher128::new();
        k.str(&content_key(p)).str("view").u64(settings_hash).u64(apply_crop as u64).u64(RENDER_CACHE_VERSION);
        with_process(&mut k, &p.develop).u64(crate::camera_profiles::cache_key());
        if salt != 0 {
            k.u64(salt);
        }
        salt_profile(&mut k, profile_salt);
        let lens = super::quick::lens_key(p);
        if lens != 0 {
            k.u64(lens);
        }
        let decoder = render_interpretation(p, &p.develop);
        if decoder != 0 {
            k.str("decoder").u64(decoder);
        }
        k.finish()
    }

    /// The loupe's render job: like [`Self::render_job`], and a full-quality result is kept as the
    /// photo's view preview (memory, and disk with a library) for [`Self::quick_view_job`].
    pub fn loupe_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        let job = self.queued_loupe_job(id, max_w, max_h, apply_crop)?;
        Some(self.single_job(job))
    }

    pub(crate) fn queued_loupe_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        self.steady_job(|s| s.queued_loupe_job_once(id, max_w, max_h, apply_crop))
    }

    fn queued_loupe_job_once(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        let p = self.catalog.photo(id)?;
        // The proxy can still be decoded in memory after a build invalidated its availability.
        let (key, original) = self.view_keys_for(p, apply_crop, Some(&job.source));
        job.view_cache = Some((self.media.rendered.clone(), key));
        job.original_keys.view = original;
        job.original_keys.views_outdated = self.media.decoded_shape_differs(p);
        Some(job)
    }

    /// A render of one window of the loupe's frame, for a view zoomed past what one whole-frame
    /// render can hold: the frame is `full_w × full_h` (the size the loupe would draw it at) and
    /// the result is `window`'s pixels of it, at that scale, from the source level that size needs.
    /// Nothing is cached here (a window is only worth keeping while it is on screen). `None`: no
    /// such photo, or the window reads (spots, Auto Mask strokes) more than one render can hold.
    pub fn region_job(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lightcraft_pipeline::PixelWindow,
        apply_crop: bool,
    ) -> Option<RenderJob> {
        self.region_job_of(id, full_w, full_h, window, apply_crop, false)
    }

    /// [`Self::region_job`] of the photo without its edits (its crop kept): the Before side.
    pub fn region_job_before(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lightcraft_pipeline::PixelWindow,
        apply_crop: bool,
    ) -> Option<RenderJob> {
        self.region_job_of(id, full_w, full_h, window, apply_crop, true)
    }

    fn region_job_of(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lightcraft_pipeline::PixelWindow,
        apply_crop: bool,
        before: bool,
    ) -> Option<RenderJob> {
        let mut job = self.render_job(id, full_w, full_h, before, apply_crop)?;
        // what the window's spots and Auto Mask strokes read must fit in one render: else the
        // caller keeps the whole-frame render (a window alone would come out wrong)
        let p = self.catalog.photo(id)?;
        let frame = lightcraft_pipeline::geometry::Frame::with_lens(
            p.width.max(1) as usize,
            p.height.max(1) as usize,
            &job.settings,
            apply_crop,
            p.embedded_lens.as_deref(),
        );
        let ppl = frame.px_per_long(full_w);
        lightcraft_pipeline::spots::window_for_reads_checked(&job.settings, &frame, full_w, full_h, ppl, window.clamped(full_w, full_h))?;
        job.request.window = Some(window);
        job.key = Hasher128::new()
            .u64(job.key)
            .str("window")
            .u64(window.x as u64)
            .u64(window.y as u64)
            .u64(window.w as u64)
            .u64(window.h as u64)
            .finish()
            .0 as u64;
        Some(job)
    }

    /// The embedded preview of an unedited raw (path, loader), when the app installed a loader.
    fn embedded_of(&self, p: &Photo) -> Option<(String, PreviewLoader)> {
        match (&p.source, &self.media.preview_loader) {
            (Source::File { path }, Some(l)) if p.kind == MediaKind::Raw && !uses_infrared(p, &p.develop) && crate::import::has_import_look(p) => {
                Some((path.clone(), l.clone()))
            }
            _ => None,
        }
    }

    /// Whether `p`'s thumbnail can be the camera's own JPEG, so a frontend can skip the sensor
    /// decode behind it.
    ///
    /// The grid shows this JPEG first in any case ([`QuickJob`]: "grid thumbnails of unedited raws
    /// likewise start from the embedded preview"), and then paid for a render of the raw to replace
    /// it. That render decodes the whole sensor — 50 of a 56 MB Fuji RAF's bytes — for a 512 px
    /// thumbnail the 4 416 × 2 944 embedded JPEG already covers, and on a share at 1.2 MB/s it is
    /// 45 s a photo: a 149-photo folder spent 8.3 GB of traffic on thumbnails, and the queue behind
    /// it delayed the render the user was waiting for.
    ///
    /// Only unedited raws answer `true`: any edit must be rendered, and `has_import_look` is what
    /// says the photo still looks the way it did at import. A photo the user edits re-renders
    /// through the ordinary path, because its thumbnail key (settings hash) changes.
    pub fn embedded_thumb_is_final(&self, p: &Photo) -> bool {
        self.embedded_of(p).is_some()
    }

    /// The camera's embedded preview of a raw file, for the face scan. Faces are read from the unedited picture, so the
    /// photo's edits do not matter, and the camera's own JPEG (oriented, display-ready) costs a fraction of decoding the
    /// raw. `None` for anything else, and where the host installed no loader.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn scan_preview_of(&self, p: &Photo) -> Option<(String, PreviewLoader)> {
        match (&p.source, &self.media.preview_loader) {
            (Source::File { path }, Some(l)) if p.kind == MediaKind::Raw => Some((path.clone(), l.clone())),
            _ => None,
        }
    }

    /// Something to show in the loupe right away for `id` (see [`QuickJob`]): its cached view
    /// render, else the embedded preview of an unedited raw, else a cached or fresh thumbnail.
    pub fn quick_view_job(&mut self, id: PhotoId, max_edge: usize, apply_crop: bool) -> Option<QuickJob> {
        let p = self.catalog.photo(id)?.clone();
        if p.is_video() {
            return None;
        }
        let small = if apply_crop { Some(Box::new(self.thumb_job(id, THUMB_SIZES[THUMB_SIZES.len() - 1])?)) } else { None };
        // (the thumbnail job itself starts with the cached thumbnail, after the sharper embedded preview)
        let profile_salt = self.media.camera_profile_salt(&p, &p.develop.profile.id);
        let (salted, original) = self.view_keys(&p, apply_crop);
        // (a view of the file that was there before is not the photo)
        let views = (!self.media.decoded_shape_differs(&p)).then_some((salted, original));
        let cached =
            views.into_iter().flat_map(|(salted, original)| original.into_iter().chain([salted])).map(|k| (self.media.rendered.clone(), k)).collect();
        // (the photo too: a virtual copy shares the file and, unedited, the settings)
        let h = Hasher128::new()
            .str(&content_key(&p))
            .str("quick")
            .u64(p.develop.hash64() ^ crate::files::hot_pixel_key(&p.develop))
            .u64(apply_crop as u64)
            .u64(id.0)
            .u64(fold_salt(profile_salt))
            .finish();
        let key = h.0 as u64 ^ render_interpretation(&p, &p.develop).rotate_left(43) ^ self.smart_wb_key(&p).rotate_left(47);
        let embedded = self.embedded_of(&p).map(|(path, l)| (path, l, max_edge.clamp(1, SourceLevel::Preview.max_edge())));
        let embedded_cache = embedded.as_ref().map(|(_, _, edge)| {
            let cache = self.media.rendered.clone();
            let generation = cache.generation();
            (cache, Hasher128::new().str(&content_key(&p)).str("embedded").u64(*edge as u64).finish(), generation)
        });
        Some(QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached,
            embedded,
            embedded_cache,
            embedded_on_disk: false,
            minimum_embedded_edge: None,
            small,
            cache_only: None,
            tone_reference: None,
            shapes: self.media.shape_watch(&p, self.reload_tickets.watch(&p)),
        })
    }

    /// The camera's embedded JPEG of an unedited raw at up to `max_edge` pixels (its full size for
    /// a camera that stores one), for the loupe zoomed to 100 % while LightCraft renders the window
    /// on screen: a focus check needs the pixels at once, and a 45 MP render of the window takes
    /// seconds. Not kept in any cache (a full-size picture is 180 MB). `None` for other photos.
    ///
    /// `match_view = Some(apply_crop)` matches the picture's low-frequency tone and colour to the
    /// photo's own view render ([`Self::view_keys`] in the rendered cache, where the loupe keeps
    /// it), so swapping to the camera JPEG and back does not flicker between two exposures (issue
    /// #5629). Without that view render kept (or with one of another shape) the job fails rather
    /// than show the camera's own look: ask [`Self::view_render_kept`] first. The match is part of
    /// the job's key.
    pub fn embedded_full_job(&mut self, id: PhotoId, max_edge: usize, match_view: Option<bool>) -> Option<QuickJob> {
        let p = self.catalog.photo(id)?.clone();
        let (path, l) = self.embedded_of(&p)?;
        let tone_reference = match_view.map(|crop| {
            let (key, original) = self.view_keys(&p, crop);
            (self.media.rendered.clone(), key, original)
        });
        let mut h = Hasher128::new();
        h.str(&content_key(&p)).str("embedded-full").u64(id.0).u64(max_edge as u64);
        match &tone_reference {
            Some((_, key, original)) => {
                h.str("matched");
                for k in original.iter().chain([key]) {
                    h.u64((k.0 >> 64) as u64).u64(k.0 as u64);
                }
            }
            None => {
                h.str("unmatched");
            }
        }
        let key = h.finish().0 as u64;
        Some(QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached: Vec::new(),
            embedded: Some((path, l, max_edge.max(1))),
            embedded_cache: None,
            embedded_on_disk: false,
            minimum_embedded_edge: None,
            small: None,
            cache_only: None,
            tone_reference,
            shapes: Default::default(),
        })
    }

    /// Whether the view render a matched [`Self::embedded_full_job`] needs is kept (memory, or a
    /// file on disk; nothing is loaded or reordered): a memory look-up, at worst a file header
    /// read, so the loupe can ask each frame instead of sending a job that fails.
    pub fn view_render_kept(&self, id: PhotoId, apply_crop: bool) -> bool {
        self.catalog.photo(id).is_some_and(|p| {
            let (key, original) = self.view_keys(p, apply_crop);
            original.into_iter().chain([key]).any(|k| self.media.rendered.dims(k).is_some())
        })
    }

    /// A first grid thumbnail for an unedited raw: the cached render for `job` (the real
    /// thumbnail job, from [`Self::thumb_job`]) if there is one — then the result carries
    /// [`QuickSource::Cached`] and `job.key` and is final — else its embedded preview, else `job`
    /// itself: the grid queues no render behind an unedited raw's quick thumbnail
    /// ([`Self::embedded_thumb_is_final`]), so a preview that can't be read must not leave the
    /// cell empty (issue #1448). `None` for other photos (render them directly).
    pub fn quick_thumb_job(&mut self, job: &RenderJob) -> Option<QuickJob> {
        let p = self.catalog.photo(job.photo)?.clone();
        if uses_infrared(&p, &job.settings) {
            return None;
        }
        let (path, l) = self.embedded_of(&p)?;
        let edge = job.request.max_w.max(job.request.max_h);
        Some(QuickJob {
            request_id: 0,
            photo: job.photo,
            key: job.key,
            cached: job.cache_reads().map(|(c, k)| (c.clone(), k)).collect(),
            embedded: Some((path, l, edge)),
            // the camera JPEG is this thumbnail (an unedited raw): kept with the rendered ones, under
            // a key of its own, so the folder's next visit reads it from the thumbnail cache
            embedded_cache: job
                .cache
                .as_ref()
                .map(|(c, k)| (c.clone(), embedded_thumb_key(job.original_keys.embedded.or(job.original_keys.cache).unwrap_or(*k)), c.generation())),
            embedded_on_disk: true,
            minimum_embedded_edge: None,
            small: Some(Box::new(job.clone())),
            cache_only: job.cache_only.zip(match &job.origin {
                Source::File { path } => Some(path.clone()),
                _ => None,
            }),
            tone_reference: None,
            shapes: job.shapes.clone(),
        })
    }

    /// Accept a finished job's loaded source into the cache. What the decode learnt about the file that the catalog
    /// has wrong is corrected too ([`Self::learn_as_shot_wb`]).
    pub fn accept(&mut self, r: &RenderResult) {
        if let Some(shape) = r.decoded {
            self.learn_shape(r.photo, r.source_key, r.last_read, shape);
        }
        if let Some(info) = self.cache_source(r) {
            self.learn_as_shot_wb(r.photo, info);
        }
        // (also after a render from a picture in memory: it may be of other settings than the one that found the difference)
        self.drop_outdated_views(r.photo);
    }

    /// Photo `id`'s original decoded to `shape`, on a worker whose job had `source_key` and `last_read`. (A decode of the
    /// file as it was before a reload says nothing about the photo now.)
    fn learn_shape(&mut self, id: PhotoId, source_key: Option<Hash128>, last_read: u64, shape: super::DecodedShape) {
        let Some(p) = self.catalog.photo(id) else { return };
        if source_key == Some(super::quick::source_identity(p, &p.develop)) && last_read == self.reload_tickets.last_read(p) {
            let known = self.media.decoded_shape_differs(p);
            self.media.learn_shape(id, shape);
            if !known {
                self.tell_same_file(id, shape);
            }
        }
    }

    /// Photo `id`'s original just decoded to `shape`. When that shows that its file is another than the catalog has, it is
    /// so for every other photo of that file, a virtual copy say: their crops warn too, and no view of the earlier file is
    /// shown for them, or kept by a render under way. (This looks through the whole catalog: only for a photo that wasn't
    /// known to differ before.)
    fn tell_same_file(&mut self, id: PhotoId, shape: super::DecodedShape) {
        let Some(p) = self.catalog.photo(id).filter(|p| self.media.decoded_shape_differs(p)) else { return };
        let others: Vec<PhotoId> = self.catalog.photos().filter(|o| o.id != id && o.source == p.source).map(|o| o.id).collect();
        for other in &others {
            self.media.learn_shape(*other, shape);
        }
        for other in others {
            self.drop_outdated_views(other);
        }
    }

    /// [`super::MediaCache::insert_source`], after which the other photos of the file know what the decode showed
    /// ([`Self::tell_same_file`]). The views kept of photo `id`'s earlier file go here too: a command that decodes the file
    /// may be the last to look at it in this session.
    fn insert_source(&mut self, id: PhotoId, level: SourceLevel, src: super::source::DecodedSource) -> bool {
        let known = self.catalog.photo(id).is_some_and(|p| self.media.decoded_shape_differs(p));
        let shape = src.shape().filter(|_| !known);
        let kept = self.media.insert_source(id, level, src);
        if let Some(shape) = shape.filter(|_| kept) {
            self.tell_same_file(id, shape);
        }
        self.drop_outdated_views(id);
        kept
    }

    /// Learn the shapes that preview builds decoded since the last call, as [`Self::accept`] does a render's: a photo that
    /// a build lists as `wrongSize` then says so everywhere, and none of its older views is shown.
    pub(crate) fn learn_built_shapes(&mut self) {
        let found = std::mem::take(&mut *self.media.built_shapes.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for (id, source_key, last_read, shape) in &found {
            self.learn_shape(*id, *source_key, *last_read, *shape);
        }
        for (id, ..) in found {
            self.drop_outdated_views(id);
        }
    }

    /// The photos with the content the catalog has for `p`, `p` too: with the same settings, they share their views.
    fn of_same_content<'a>(&'a self, p: &Photo) -> impl Iterator<Item = &'a Photo> + 'a {
        let content = content_key(p);
        self.catalog.photos().map(|o| &**o).filter(move |o| content_key(o) == content)
    }

    /// Whether what is kept of photo `p`'s file, as the catalog has it, is another photo's too: one with the same content
    /// in a file of its own, not known to be another by now. That photo may be offline and have nothing else to show.
    fn views_shared(&self, p: &Photo) -> bool {
        self.of_same_content(p).any(|o| o.source != p.source && !self.media.decoded_shape_differs(o))
    }

    /// Drop the views kept of photo `id` as it is edited now when its file turned out to be another than they were made
    /// from: a thumbnail may be what finds it, and a later session would show them until it decodes the file. While
    /// another photo needs them ([`Self::views_shared`]) they stay, and only photo `id` doesn't show them; once the last
    /// of those photos turns out to have another file too, the views of all of them go.
    fn drop_outdated_views(&self, id: PhotoId) {
        let Some(p) = self.catalog.photo(id).filter(|p| self.media.decoded_shape_differs(p) && !self.views_shared(p)) else { return };
        let cache = &self.media.rendered;
        for outdated in self.of_same_content(p).filter(|o| self.media.decoded_shape_differs(o)) {
            self.media.drop_earlier(outdated.id);
            for (own, original) in [true, false].map(|apply_crop| self.view_keys(outdated, apply_crop)) {
                original.into_iter().chain([own]).for_each(|key| cache.remove_at(cache.generation(), key));
            }
        }
    }

    /// For a read-only query: keep a finished job's loaded source as [`Self::accept`] would, without correcting the
    /// catalog. A source that has something to teach the catalog ([`Self::learn_as_shot_wb`]) is not kept, so the
    /// next ordinary render decodes the file again and its `accept` learns it.
    pub fn cache_source_read_only(&mut self, r: &RenderResult) {
        let teaches = r.loaded.as_ref().and_then(|src| src.original_info()).is_some_and(|info| self.as_shot_wb_to_learn(r.photo, info).is_some());
        if !teaches {
            self.cache_source(r);
        }
    }

    /// Keep a finished job's loaded source while its file, RAW interpretation and denoise still match.
    /// Return the original's decoder facts for [`Self::accept`] to correct the catalog with.
    fn cache_source<'r>(&mut self, r: &'r RenderResult) -> Option<&'r SourceInfo> {
        let src = r.loaded.as_ref()?;
        let p = self.catalog.photo(r.photo)?;
        // (the profiles as the decode found them, not as they were when the job was made)
        if !src.fits_profiles(crate::camera_profiles::profiles_key()) {
            return None;
        }
        // (a file put back as the catalog has it keeps the identity, but not what was decoded of the one in its place)
        let outdated = |key: Hash128| super::quick::source_identity(p, &p.develop) != key || self.reload_tickets.last_read(p) != r.last_read;
        if src.infrared != uses_infrared(p, &p.develop) || r.source_key.is_some_and(outdated) {
            return None;
        }
        self.keep_source(r.photo, r.level, src.clone()).then_some(())?;
        src.original_info()
    }

    /// Put a loaded source of photo `id` in the cache, when its denoised picture is still the photo's.
    fn keep_source(&mut self, id: PhotoId, level: SourceLevel, src: super::source::DecodedSource) -> bool {
        if let Some(twin) = &src.denoised {
            self.denoise_note_product(&twin.product_key);
        }
        if src.denoised.as_ref().map(|t| &t.product_key) != self.media.denoise.spec(id).map(|s| &s.key) {
            return false;
        }
        self.insert_source(id, level, src)
    }

    /// What photo `p` renders `src` against, as its decoder saw it.
    fn wb_facts(&self, p: &Photo, src: &super::source::DecodedSource) -> SourceInfo {
        src.info_or(self.media.with_profiles_for(p, source_info(p)))
    }

    /// The White Balance Selector's preview-level source of photo `id` and its facts, loading it now when it isn't in
    /// memory, and keeping it there so the loupe and the pick read the same pixels (the source the selector holds
    /// for the loupe, when the preview slot refused it, is read as it is, not loaded again; when none can be loaded,
    /// the photo's thumbnail-level source in memory is read instead, and the error is the load's only without one).
    /// `learn`: record what the decode
    /// read of the file in the catalog; without it (a read-only query) a source that would teach something is not
    /// kept, as in [`Self::cache_source_read_only`]. A read the camera profiles changed under is made again, and is an
    /// error when that is caught too.
    pub(crate) fn wb_source_now(&mut self, id: PhotoId, learn: bool) -> Result<(Arc<Rgb32f>, SourceInfo), String> {
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        // The source the loupe shows from the selector's held fallback is the one a pick and a sample read.
        if self.media.standing_source(&p, SourceLevel::Preview).is_none()
            && let Some(key) = self.wb_source_key(id)
            && let Some(src) = self.media.held_wb_source(&p, &key)
        {
            let facts = self.wb_facts(&p, &src);
            return Ok((src.image, facts));
        }
        let src = match self.media.wb_source_ref(&p).load_source() {
            // (read again when the camera profiles changed during the read; a second catch is an error, not a fallback)
            Ok(src) => read_fitting(src, || self.media.wb_source_ref(&p).load_source())?,
            // no preview-level source can be had: a thumbnail-level one in memory stands in, as it did for a pick
            // before the loupe (it is read as it is, and kept nowhere)
            Err(e) => {
                let thumb = self.media.standing_source(&p, SourceLevel::Thumb).ok_or(e)?;
                let facts = self.wb_facts(&p, &thumb);
                return Ok((thumb.image, facts));
            }
        };
        let (image, facts) = (src.image.clone(), self.wb_facts(&p, &src));
        let teaches = src.file_facts().is_some_and(|info| self.as_shot_wb_to_learn(id, info).is_some());
        let taught = src.file_facts().cloned().filter(|_| learn);
        // (what the cache refuses, the camera profiles changed since the check, teaches the catalog nothing)
        let kept = (learn || !teaches) && self.insert_source(id, SourceLevel::Preview, src);
        if kept && let Some(info) = taught {
            self.learn_as_shot_wb(id, &info);
        }
        Ok((image, facts))
    }

    /// [`Self::wb_source_now`] from memory alone: `None` when no preview-level source there stands in and the
    /// selector holds none for the photo's decode now (what loaded, or after a failed load the thumbnail-level source
    /// in memory: [`Self::wb_finish_load`]).
    pub(crate) fn wb_source_cached(&mut self, id: PhotoId) -> Option<(Arc<Rgb32f>, SourceInfo)> {
        let p = self.catalog.photo(id)?.clone();
        let src = match self.media.standing_source(&p, SourceLevel::Preview) {
            Some(src) => src,
            None => {
                let key = self.wb_source_key(id)?;
                self.media.held_wb_source(&p, &key)?
            }
        };
        let facts = self.wb_facts(&p, &src);
        Some((src.image, facts))
    }

    /// What selects the decode [`Self::wb_load_job`] makes of photo `id`; `None` when there is no such photo.
    pub fn wb_source_key(&self, id: PhotoId) -> Option<WbSourceKey> {
        let p = self.catalog.photo(id)?;
        Some(WbSourceKey {
            identity: super::quick::source_identity(p, &p.develop),
            last_read: self.reload_tickets.last_read(p),
            hot_pixels: p.develop.removes_hot_pixels(),
            hot_limit: crate::files::hot_pixel_key(&p.develop),
            lens: super::cache::chosen_lens(p),
            camera_profile: self.media.camera_profile_of(p).map(|(tag, _)| tag),
            profiles: profiles_on_screen(p),
            look: self.media.for_look(p),
            denoise: self.media.denoise.spec(id).map(|s| s.key.clone()),
        })
    }

    /// The load of photo `id`'s preview-level source, to run on another thread ([`WbLoadJob::load`]) and hand back
    /// to [`Self::wb_finish_load`].
    pub fn wb_load_job(&mut self, id: PhotoId) -> Option<WbLoadJob> {
        let key = self.wb_source_key(id)?;
        let p = self.catalog.photo(id)?.clone();
        Some(WbLoadJob { id, key, source: self.media.wb_source_ref(&p) })
    }

    /// Keep what a [`WbLoadJob`] loaded, when the photo is still decoded the way the job was made for (else it is
    /// dropped). A source the preview cache refuses (it lacks the denoised picture the photo has on record) is kept
    /// for the selector alone, so the loupe shows it, and no render stands on it. A load that failed leaves the
    /// photo's thumbnail-level source in memory, when one stands in, held the same way (the pick reads it too,
    /// [`Self::wb_source_now`]). The error is the load's own.
    pub fn wb_finish_load(&mut self, loaded: WbLoaded) -> Result<(), String> {
        let WbLoaded { id, key, result } = loaded;
        let src = match result {
            Ok(src) => src,
            Err(e) => {
                if self.wb_source_key(id).as_ref() == Some(&key)
                    && let Some(p) = self.catalog.photo(id).cloned()
                    && let Some(thumb) = self.media.standing_source(&p, SourceLevel::Thumb)
                {
                    self.media.hold_wb_source(id, key, thumb);
                }
                return Err(e);
            }
        };
        if self.wb_source_key(id).as_ref() == Some(&key) {
            if let Some(info) = src.file_facts() {
                self.learn_as_shot_wb(id, info);
            }
            let held = src.clone();
            if !self.keep_source(id, SourceLevel::Preview, src) {
                self.media.hold_wb_source(id, key, held);
            }
        }
        Ok(())
    }

    /// Record the as-shot white balance a decode of photo `id`'s file read (`info`) when the catalog has another:
    /// a raw imported before its camera's matrices gave it a Kelvin scale keeps 6500 / 0 (the relative scale's
    /// reference) until its file is next decoded (issue #730). Bookkeeping, not an undo step; the look does not
    /// change (the pipeline reads the stored settings against the real as-shot white either way), only what As Shot
    /// says and what a smart preview renders with. Only for raws edited in Kelvin.
    fn learn_as_shot_wb(&mut self, id: PhotoId, info: &SourceInfo) {
        let Some(read) = self.as_shot_wb_to_learn(id, info) else { return };
        if let Err(e) = self.apply_system(Op::SetAsShotWb { id, wb: Some(read) }) {
            log::warn!("photo {}: as-shot white balance not recorded: {e}", id.0);
        }
    }

    /// The as-shot white balance [`Self::learn_as_shot_wb`] would record from `info`; `None` when the catalog
    /// already has it or it doesn't apply.
    fn as_shot_wb_to_learn(&self, id: PhotoId, info: &SourceInfo) -> Option<(f64, f64)> {
        let p = self.catalog.photo(id)?;
        if !info.raw || info.relative_wb || !p.develops_raw() || p.relative_wb() {
            return None;
        }
        let read = (info.as_shot_temp, info.as_shot_tint);
        (read.0.is_finite() && read.1.is_finite() && p.as_shot_wb != Some(read)).then_some(read)
    }

    /// Read the headers of `ids` again where the catalog's as-shot white balance can't be right: an earlier build
    /// stored about 1691 K / −190 for some raws (issue #6754), and an edit of one white balance number made before
    /// the photo is decoded would start from it. Such a value lies outside the sliders' range, so no other photo's
    /// file is read. Each file is read once. Only one with the content hash the catalog has says something about the
    /// photo: another one can be at its path now, and without either hash nothing rules that out. One that can't
    /// be read now (offline, or online-only: reading it would download it) keeps its value; a later edit tries again,
    /// but not the rest of the same command or drag. Bookkeeping, not an undo step.
    /// Returns whether a value was recorded.
    pub(crate) fn recheck_as_shot_wb(&mut self, ids: &[PhotoId]) -> bool {
        self.recheck_as_shot_wb_with(ids, &mut HeaderReads::new())
    }

    /// [`Self::recheck_as_shot_wb`] for a command that asks photo by photo: with what it has `read` so far.
    pub(crate) fn recheck_as_shot_wb_with(&mut self, ids: &[PhotoId], read: &mut HeaderReads) -> bool {
        let mut recorded = false;
        let Some(probe) = self.media.file_probe.clone() else { return recorded };
        for &id in ids {
            let Some(p) = self.catalog.photo(id) else { continue };
            let impossible = p.as_shot_wb.is_some_and(|wb| !super::source::possible_as_shot(wb));
            let Source::File { path } = &p.source else { continue };
            if !impossible || !p.develops_raw() || p.relative_wb() || self.media.as_shot_unread.contains(&id) {
                continue;
            }
            // (without a hash to compare with, the read, which takes the whole file, could tell nothing)
            let Some(known) = crate::cmd::missing::stored_hash(p) else { continue };
            if self.media.availability.is_offline(path) || (self.media.online_only)(std::path::Path::new(path)) {
                self.media.as_shot_unread.insert(id);
                continue;
            }
            // (taken before the read: a file put there during it is read by a later edit)
            let stamp = read.get(path).map_or_else(|| crate::import::restore_stamp(path), |(stamp, _)| *stamp);
            if self.media.as_shot_rechecked.get(&id).is_some_and(|other| other.is_none() || *other == stamp) {
                self.media.as_shot_unread.insert(id);
                continue;
            }
            // (someone waits for the edit: the read doesn't queue behind background decodes)
            let (_, info) = read.entry(path.clone()).or_insert_with(|| (stamp, crate::memory::urgently(|| probe(path)).ok()));
            let Some(info) = info.as_ref() else {
                self.media.as_shot_unread.insert(id);
                continue;
            };
            let own = info.content_hash.as_deref() == Some(known);
            if own || stamp.is_some() {
                self.media.as_shot_rechecked.insert(id, stamp.filter(|_| !own));
            } else {
                // (another file, and nothing to tell by when it changes: a later edit reads it again)
                self.media.as_shot_unread.insert(id);
            }
            if !own {
                continue;
            }
            // (only the value: a file now read on another scale, which gives none here, is for Reload from Disk)
            let Some(Op::SetAsShotWb { wb: Some(wb), .. } | Op::SetSourceWb { wb: Some(wb), .. }) =
                crate::cmd::convert::reload_wb_op(p, info, &p.meta.camera, true)
            else {
                continue;
            };
            match self.apply_system(Op::SetAsShotWb { id, wb: Some(wb) }) {
                Ok(_) => recorded = true,
                Err(e) => log::warn!("photo {}: as-shot white balance not recorded: {e}", id.0),
            }
        }
        recorded
    }

    /// Synchronous render (CLI, MCP, tests).
    pub fn render_now(&mut self, id: PhotoId, max_w: usize, max_h: usize) -> Result<Rendered, String> {
        lightcraft_pipeline::check_output_size(max_w, max_h)?;
        let job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        let r = job.run();
        self.accept(&r);
        r.rendered
    }

    /// Synchronous render for export: like [`Self::render_now`], into colour space `space` with
    /// sample format `depth`.
    pub fn render_export(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lightcraft_pipeline::OutputSpace,
        depth: lightcraft_pipeline::OutputDepth,
    ) -> Result<Rendered, String> {
        let r = self.export_job(id, max_w, max_h, space, depth)?.run();
        self.accept(&r);
        r.rendered
    }

    /// The job [`Self::render_export`] runs, to run elsewhere (e.g. a background export thread).
    pub fn export_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lightcraft_pipeline::OutputSpace,
        depth: lightcraft_pipeline::OutputDepth,
    ) -> Result<RenderJob, String> {
        self.export_job_with_alpha(id, max_w, max_h, space, depth, false)
    }

    /// [`Self::export_job`]; with `alpha`, for a file that keeps transparency (PNG, TIFF, WebP): the
    /// render is of the source's colour without the white its transparent areas are flattened onto,
    /// with [`Rendered::alpha`] (issue #2976). A source without transparency renders as without.
    pub fn export_job_with_alpha(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lightcraft_pipeline::OutputSpace,
        depth: lightcraft_pipeline::OutputDepth,
        alpha: bool,
    ) -> Result<RenderJob, String> {
        lightcraft_pipeline::check_output_size(max_w, max_h)?;
        let mut job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        // An export develops from a source at least twice its size, so it is resized down with a good filter
        // rather than made from a preview just covering it (for a raw, a binned and box-reduced image)
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let level = SourceLevel::for_size(source_edge_needed(&p, &job.settings, true, max_w.max(max_h)).saturating_mul(2));
        if level.max_edge() > job.level.max_edge() {
            job.source = self.media.source_ref(&p, level);
            job.key ^= ((job.level as u64) << 60) ^ ((level as u64) << 60);
            job.level = level;
        }
        // An export renders the full image: never a thumbnail's source developed from a smaller copy of the raw
        // image that the file keeps (Lightroom's merged DNGs)
        let reduced = match &job.source {
            SourceRef::Loaded(s) => s.reduced,
            SourceRef::Fit { from, .. } => from.reduced,
            _ => false,
        };
        if reduced {
            let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
            job.source = self.media.source_ref_uncached(&p, job.level);
        }
        // An export is made from the denoised picture its Denoise amount asks for, made when the job runs if the
        // background queue has not got to it. (A source kept in memory may lack the picture, so the job reads the file.)
        if let Some(wanted) = self.denoise_for_export(id, &job.settings)? {
            let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
            job.source = self.media.source_ref_uncached(&p, job.level);
            if let SourceRef::File { denoise, .. } = &mut job.source {
                *denoise = Some(wanted);
            }
        }
        job.needs_look = true;
        // …and with AI Defringe's correction, made when the job runs if it isn't yet
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        job.ai_defringe = self.aidefringe_for_render(&p, &job.settings, true)?;
        job.request.space = space;
        job.request.depth = depth;
        job.request.alpha = alpha;
        // an export shrinks with a sharp filter: a preview's soft one leaves a small export blurred (#2970)
        job.request.downscale = lightcraft_pipeline::Downscale::Sharp;
        job.key ^=
            (space as u64 + 1).wrapping_mul(0xa076_1d64_78bd_642f) ^ (depth as u64 + 1).wrapping_mul(0xe703_7ed1_a0b4_28db) ^ 0x9e37_79b9_7f4a_7c15;
        if alpha {
            job.key ^= 0x8ebc_6af0_9c88_c6e3;
        }
        Ok(job)
    }

    /// Why photo `id` shows its starting look instead of the measured look its settings name: its original is offline
    /// and its smart preview, the source decoded now, can't render one. `None` when the look renders, or before anything
    /// is decoded.
    pub fn missing_look(&self, id: PhotoId) -> Option<crate::camera_looks::MissingLook> {
        let p = self.catalog.photo(id)?;
        crate::camera_looks::find(&p.develop.profile.id)?;
        let (info, from_proxy) = self.media.decoded_facts(id, source_info(p))?;
        crate::camera_looks::missing(&p.develop, &info, from_proxy)
    }

    /// Whether photo `id`'s file decoded to another shape than the catalog's size gives it: another picture took the
    /// file's place, or the size was read wrong at import. Crops are worked out from the catalog's size, so a 3:2 crop
    /// comes out as a strip (issue #7049); Reload from Disk reads the size again. `false` until the file is decoded, and
    /// for a preview-only raw, whose embedded preview may be trimmed.
    pub fn stored_shape_is_wrong(&self, id: PhotoId) -> bool {
        let Some(p) = self.catalog.photo(id).filter(|p| p.preview_only.is_none()) else { return false };
        self.media.decoded_shape_differs(p)
    }

    /// Prefer decoder facts to header-only metadata for pixel-statistics commands.
    pub fn source_info(&self, id: PhotoId) -> SourceInfo {
        self.catalog.photo(id).map_or_else(SourceInfo::default, |p| self.source_info_of(p))
    }

    /// [`Session::source_info`] of photo `photo` as given (its develop settings may not be the catalog's).
    fn source_info_of(&self, photo: &Photo) -> SourceInfo {
        let profile = self.media.camera_profile_of(photo).map(|(tag, _)| tag);
        let lens = super::cache::chosen_lens(photo);
        let facts = self.media.source_facts(photo, source_info(photo), profile.as_deref(), lens.as_deref());
        self.media.with_profiles_for(photo, facts)
    }

    /// The source proxy for pixel-statistics commands (auto tone/WB), loading synchronously. A read the camera profiles
    /// changed under is made again; when that is caught too, or the cache refuses the source for the same reason, it is
    /// an error that says to try again.
    pub fn source_now(&mut self, id: PhotoId, level: SourceLevel) -> Result<Arc<Rgb32f>, String> {
        self.source_now_with(id, level, |source| source.image.clone())
    }

    /// The sampling source with the same denoise mix and ready AI Defringe correction as the displayed photo.
    pub(crate) fn corrected_source_now(&mut self, id: PhotoId, level: SourceLevel) -> Result<Arc<Rgb32f>, String> {
        let photo = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let image = self.source_now_with(id, level, |source| source.image_for(photo.develop.denoise_amount()))?;
        match self.aidefringe_for_render(&photo, &photo.develop, false)? {
            Some(correction) => correction.apply(&image),
            None => Ok(image),
        }
    }

    fn source_now_with(
        &mut self,
        id: PhotoId,
        level: SourceLevel,
        image_for: impl FnOnce(&super::source::DecodedSource) -> Arc<Rgb32f>,
    ) -> Result<Arc<Rgb32f>, String> {
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let r = self.media.source_ref(&p, level).load_source()?;
        let r = read_fitting(r, || self.media.source_ref(&p, level).load_source())?;
        let image = image_for(&r);
        let facts = r.file_facts().cloned();
        // (refused when the profiles changed since the check: the caller asks for the photo's facts next, and would
        // pair these pixels with the header's)
        if !self.insert_source(id, level, r) {
            return Err(PROFILES_CHANGED.into());
        }
        if let Some(info) = facts {
            self.learn_as_shot_wb(id, &info);
        }
        Ok(image)
    }

    /// [`Session::source_now`] for several photos at once, each with the facts its decoder gave
    /// ([`Session::source_info`], read before another photo can push it out of the cache): the
    /// ones not in memory are decoded in parallel, so a selection costs about one decode per core,
    /// not one after another. In the order of `asked`. Callers pass a few at a time (all of them are
    /// held decoded until this returns; a read the camera profiles changed under is made again, from the file when it
    /// was served from memory, and is an error when that is caught too). Each photo is read as its develop settings (when given)
    /// would have it: the camera profile and the hot-pixel setting a source is decoded with come
    /// from them.
    pub(crate) fn sources_with(
        &mut self,
        asked: &[(PhotoId, Option<Arc<DevelopSettings>>)],
        level: SourceLevel,
    ) -> Vec<(PhotoId, Result<(Arc<Rgb32f>, SourceInfo), String>)> {
        use rayon::prelude::*;
        let reads = self.frame_reads(asked, level);
        let loaded: Vec<Result<super::source::DecodedSource, String>> = reads.par_iter().map(FrameRead::load).collect();
        loaded
            .into_iter()
            .zip(reads)
            .map(|(r, read)| {
                // (the ones the camera profiles changed under are read again here, one by one)
                let r = r.and_then(|r| read_fitting(r, || read.load_again(&mut self.media, level)));
                let FrameRead { id, photo, learns, stores, .. } = read;
                let r = r.map(|r| {
                    let image = r.image.clone();
                    let taught = r.file_facts().cloned().filter(|_| learns);
                    // read before the insert: the cache's budget may evict this very entry, and
                    // the header facts alone lack the decoder's camera colour
                    let facts = match r.info {
                        Some(_) => r.info_or(photo.as_deref().map(|p| self.media.with_profiles_for(p, source_info(p))).unwrap_or_default()),
                        None => photo.as_deref().map(|p| self.source_info_of(p)).unwrap_or_default(),
                    };
                    // (what the cache refuses, the camera profiles changed since the check, teaches the catalog nothing)
                    let kept = !stores || self.insert_source(id, level, r);
                    if kept && let Some(info) = taught {
                        self.learn_as_shot_wb(id, &info);
                    }
                    (image, facts)
                });
                (id, r)
            })
            .collect()
    }

    /// How to read each of `asked` at `level`, as [`Session::sources_with`] reads them, without reading any: the
    /// reads can run on another thread ([`FrameRead::load`]) while the session stays in use.
    pub(crate) fn frame_reads(&mut self, asked: &[(PhotoId, Option<Arc<DevelopSettings>>)], level: SourceLevel) -> Vec<FrameRead> {
        // (`learns`: whether the decode is of the photo as it is, so what it reads of the file is the file's: a camera
        // profile the photo doesn't have yet changes the as-shot white a decode reads)
        // (`stores`: whether the decode may take the photo's place in the cache. One made with another camera profile or
        // RAW decode setting than the photo has would evict its decoded pixels, and the next read of the photo as it is
        // would decode again, from a file that may be gone)
        let photos: Vec<(PhotoId, Option<Arc<Photo>>, bool, bool, bool)> = asked
            .iter()
            .map(|(id, develop)| {
                let (mut learns, mut stores, mut profiled) = (true, true, false);
                let photo = self.catalog.photo(*id).map(|p| match develop {
                    Some(d) if !Arc::ptr_eq(&p.develop, d) => {
                        let mut q = (**p).clone();
                        q.develop = d.clone();
                        let current_profile = self.media.camera_profile_of(p).map(|c| c.0);
                        let requested_profile = self.media.camera_profile_of(&q).map(|c| c.0);
                        profiled = current_profile != requested_profile && requested_profile.is_some();
                        learns = current_profile == requested_profile && uses_infrared(p, &p.develop) == uses_infrared(&q, d);
                        stores = learns && p.develop.removes_hot_pixels() == q.develop.removes_hot_pixels();
                        Arc::new(q)
                    }
                    _ => p.clone(),
                });
                (*id, photo, learns, stores, profiled)
            })
            .collect();
        // (a smart preview keeps the file's own colour, no camera profile: a read made with another profile than the
        // photo's isn't served from it, whether it stands in for an offline original or an unreadable file)
        photos
            .into_iter()
            .map(|(id, photo, learns, stores, other_profile)| {
                let source = photo.as_ref().map(|p| self.media.source_ref(p, level));
                FrameRead { id, photo, source, learns, stores, other_profile }
            })
            .collect()
    }

    /// Record what a worker's reads found of the photos' files that the catalog doesn't have yet (the as-shot white
    /// balance), as [`Session::sources_with`] does for its own: [`FrameRead::learned`] of each read. One made before the
    /// camera profiles changed is left out ([`super::source::DecodedSource::file_facts`]).
    pub(crate) fn learn_from_reads(&mut self, learned: &[LearnedFacts]) {
        for facts in learned.iter().filter(|f| !f.from_proxy && f.still_hold()) {
            self.learn_as_shot_wb(facts.id, &facts.info);
        }
    }
}

/// What an error says when the camera profiles changed during a photo's read, twice.
const PROFILES_CHANGED: &str = "the camera profiles changed while the photo was read: try again";

/// `read`, a decode of a photo, as it is when its camera profiles are those there are now; else what `again` reads
/// (its pixels and the facts the decoder gave come from one decode, not one that is stale), or an error when that is
/// caught by a change as well.
fn read_fitting(
    read: super::source::DecodedSource,
    again: impl FnOnce() -> Result<super::source::DecodedSource, String>,
) -> Result<super::source::DecodedSource, String> {
    let fits = |r: &super::source::DecodedSource| r.fits_profiles(crate::camera_profiles::profiles_key());
    if fits(&read) {
        return Ok(read);
    }
    let again = again()?;
    if fits(&again) { Ok(again) } else { Err(PROFILES_CHANGED.into()) }
}

/// What a worker's read of photo `id` found of its file, for [`Session::learn_from_reads`].
pub(crate) struct LearnedFacts {
    id: PhotoId,
    info: SourceInfo,
    /// [`super::source::DecodedSource::developed_with`].
    profiles: Option<u64>,
    /// Read from a Smart Preview, whose stored facts interpret its pixels only ([`super::source::DecodedSource::original_info`]).
    from_proxy: bool,
}

impl LearnedFacts {
    /// Whether the camera profiles are still those the file was read with, if it was with any.
    pub(crate) fn still_hold(&self) -> bool {
        self.profiles.is_none_or(|profiles| profiles == crate::camera_profiles::profiles_key())
    }
}

/// One photo's read of a source at a level, made ready by [`Session::frame_reads`] to run without the session.
pub(crate) struct FrameRead {
    pub id: PhotoId,
    photo: Option<Arc<Photo>>,
    source: Option<SourceRef>,
    /// The decode is of the photo as it is (see [`Session::frame_reads`]).
    learns: bool,
    stores: bool,
    other_profile: bool,
}

impl FrameRead {
    /// What `source`, this read's, can teach the catalog.
    pub fn learned(&self, source: &super::source::DecodedSource) -> Option<LearnedFacts> {
        let info = source.info.clone().filter(|_| self.learns)?;
        Some(LearnedFacts { id: self.id, info, profiles: source.developed_with(), from_proxy: source.from_proxy })
    }

    /// Decode the source.
    pub fn load(&self) -> Result<super::source::DecodedSource, String> {
        self.load_from(self.source.clone())
    }

    /// [`Self::load`] after the camera profiles changed: where to read from is worked out again, so a decode in memory
    /// that they caught is not served once more (the cache lets go of it first).
    fn load_again(&self, media: &mut crate::media::MediaCache, level: SourceLevel) -> Result<super::source::DecodedSource, String> {
        self.load_from(self.photo.as_deref().map(|p| media.source_ref(p, level)))
    }

    fn load_from(&self, source: Option<SourceRef>) -> Result<super::source::DecodedSource, String> {
        let mut r = source.ok_or_else(|| "no such photo".to_string())?;
        if self.other_profile {
            without_proxy(&mut r)?;
        }
        r.load_source()
    }
}

/// Take away what would serve a read from a smart preview: its file, a decoded source made from one. An error when
/// nothing else is left to read, so the read fails with a reason.
fn without_proxy(r: &mut SourceRef) -> Result<(), String> {
    const WHY: &str = "only a smart preview is available, and it can't show the camera profile asked for";
    match r {
        SourceRef::Smart { .. } => Err(WHY.into()),
        SourceRef::Loaded(d) if d.from_proxy => Err(WHY.into()),
        SourceRef::Fit { from, .. } if from.from_proxy => Err(WHY.into()),
        SourceRef::File { fallback, .. } => {
            *fallback = None;
            Ok(())
        }
        _ => Ok(()),
    }
}
