use super::quick::QuickSource;
use super::source::{DecodedSource, SourceLevel, SourceRef, VIEW_REUSE_SLACK};
use super::{
    Arc, DevelopSettings, Hash128, Histogram, PhotoId, PreviewCache, Quality, RenderRequest, Rendered, Rgb32f, Rgba8, Source, SourceInfo, StageCache,
};

#[cfg(test)]
thread_local! {
    /// Run once by this thread's next job that has a cached picture and is about to write it to disk (tests only).
    pub(crate) static BEFORE_WRITING_CACHED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Everything needed to render one photo, detached from the session.
#[derive(Clone)]
pub struct RenderJob {
    /// Assigned by a frontend to distinguish late completions, even for an identical render key.
    pub request_id: u64,
    pub cache_generation: u64,
    /// The camera profiles this job's cache keys stand for (`camera_profiles::steady`): a raw decoded with others is
    /// shown, but not kept under those keys. `None`: they stand for none, so nothing is kept.
    pub profiles: Option<u64>,
    /// Content identity for validating a decoded source returned after a reload.
    pub source_key: Option<Hash128>,
    /// The read of the photo's file its facts were last taken from, or the relink to it, when the job was made
    /// ([`crate::cmd::reload::Tickets`]): what the job decodes counts only while that is still the last one.
    pub last_read: u64,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub source: SourceRef,
    /// Where the photo's pixels come from (for executors that can't share `source`, e.g. a web
    /// worker).
    pub origin: Source,
    pub info: SourceInfo,
    pub settings: Arc<DevelopSettings>,
    pub request: RenderRequest,
    /// Identifies the result for caching: hash of settings + request.
    pub key: u64,
    /// Rendered-thumbnail cache and this job's key in it.
    pub cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// Intermediate results of this view's previous renders (set by the frontend for the loupe):
    /// slider drags then only redo the stages the changed setting feeds.
    pub stages: Option<Arc<StageCache>>,
    /// Keep a full-quality result here as the photo's view preview ([`crate::Session::loupe_job`]).
    pub view_cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// The original's keys in [`Self::cache`] and [`Self::view_cache`] ([`OriginalKeys`]).
    pub original_keys: OriginalKeys,
    /// Render for this monitor profile ([`Self::with_display`]).
    pub display: Option<Arc<crate::display::Display>>,
    /// Shown on screen at once and not kept: the result may stay on the GPU as a texture
    /// ([`Self::on_screen`]).
    pub on_screen: bool,
    /// An export: it fails when its source can't render the measured look its settings name, rather than come out with
    /// the starting look ([`crate::camera_looks::missing`]).
    pub needs_look: bool,
    /// Compose the render into a slideshow slide ([`Self::with_slide`]).
    pub slide: Option<Arc<crate::slide::SlideCompose>>,
    /// A face tile that can be cut from the raw's embedded preview, tried before `source`
    /// ([`crate::Session::face_job`]; `None` for every other job).
    pub preview_cut: Option<crate::face_tiles::PreviewCut>,
    /// Shrink a full-quality result to fit this size (physical pixels) with a Lanczos filter once
    /// it is rendered. The loupe renders a little larger than it is drawn (its edge is rounded up
    /// to a 64 px step) and the window would otherwise shrink the texture with 2-tap bilinear sampling, which blurs fine detail at
    /// small ratios and aliases it at large ones. The caches keep the full render.
    pub display_fit: Option<(usize, usize)>,
    /// AI Defringe's correction of the source picture ([`crate::aidefringe`]), when it is on and the photo has one
    /// (or, for an export, will make one).
    pub ai_defringe: Option<crate::aidefringe::ForRender>,
    /// A bounded diagnostic at a Tone Curve input, never a cached photo render.
    pub curve_input: Option<lightcraft_pipeline::curve_input::CurveInput>,
    /// Set for a grid thumbnail: when this says the job's original is online only ([`crate::cloud_files`]), only a
    /// picture already kept (the thumbnail cache) may answer the job and the original is never read, since reading it
    /// makes the cloud client download it ([`crate::Session::thumb_job`]). It is asked on the worker, and only
    /// when no picture is kept, so the grid's thread never looks at a file.
    pub cache_only: Option<CacheOnly>,
    /// Gates reuse of a cached view through the display fit: when set, a view that only covers
    /// [`Self::display_fit`] serves the job if its long edge also reaches this many pixels (within
    /// [`VIEW_REUSE_SLACK`]). It doesn't change [`Self::request`] or the size rendered
    /// ([`Self::with_source_edge`]).
    pub source_edge: Option<usize>,
    /// Tells while the job runs that the photo's file is another than its pictures show ([`super::ShapeWatch`]): then
    /// what it made of the earlier file is not kept.
    pub(crate) shapes: super::ShapeWatch,
}

/// The original's keys while this job's keys are salted for an offline Smart Preview; read first, never written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OriginalKeys {
    pub cache: Option<Hash128>,
    pub view: Option<Hash128>,
    /// The photo's file was known to be another than the kept views and thumbnails show when the job was made
    /// ([`crate::Session::stored_shape_is_wrong`]): none of them may answer it ([`RenderJob::views_outdated`]).
    pub views_outdated: bool,
    /// The thumbnail key the camera's own JPEG stands under, when it is not [`Self::cache`] or the job's own: a
    /// photo's local tone mapping salts the keys of its renders, not of a picture that never went through them.
    pub embedded: Option<Hash128>,
}

/// Whether the file at a path is online only ([`crate::cloud_files::path_is_placeholder`]).
pub type OnlineOnlyCheck = fn(&std::path::Path) -> bool;

/// What a grid thumbnail job needs to leave an online-only original unread ([`RenderJob::cache_only`]).
#[derive(Clone, Copy)]
pub struct CacheOnly {
    /// Whether the original is online only.
    pub check: OnlineOnlyCheck,
    /// The job's key in the thumbnail cache at the largest size, which Build Previews keeps: shrunk, it answers a
    /// job for a smaller size whose own picture is not kept.
    pub larger: Option<Hash128>,
}

impl CacheOnly {
    /// The picture kept at the larger size, shrunk to `edge`: the one of the stored content, unless the file at `path` is
    /// known to be another (`outdated`), else the one made of that file.
    pub(super) fn kept_larger(&self, cache: &PreviewCache, edge: usize, path: &str, outdated: bool) -> Option<Rgba8> {
        let larger = self.larger?;
        let mut keys = (!outdated).then_some(larger).into_iter().chain([super::quick::replaced_file_key(larger, path)]);
        fit_cached(&*keys.find_map(|k| cache.get(k))?, edge, edge)
    }
}

/// Why a [`RenderJob::cache_only`] job without a kept picture has none.
pub const ONLINE_ONLY: &str = "the original is online only; it isn't downloaded for a thumbnail";

/// `img` shrunk to fit `max_w × max_h` with a Lanczos filter (see [`RenderJob::display_fit`]).
pub fn fit_for_display(img: &Rgba8, max_w: usize, max_h: usize) -> Rgba8 {
    use lightcraft_raster::resample::{Filter, fit};
    let f = lightcraft_raster::Image {
        width: img.width,
        height: img.height,
        data: img.data.iter().map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2]), f32::from(p[3])]).collect(),
    };
    let small = fit(&f, max_w.max(1), max_h.max(1), Filter::Lanczos3);
    let c = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    Rgba8 { width: small.width, height: small.height, data: small.data.iter().map(|p| [c(p[0]), c(p[1]), c(p[2]), c(p[3])]).collect() }
}

/// A render left on the GPU for the window to draw ([`RenderResult::frame`]).
#[cfg(not(target_arch = "wasm32"))]
pub type ScreenFrame = lightcraft_gpu::DisplayFrame;
/// A render left on the GPU for the window to draw (never, in the browser build).
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Debug)]
pub struct ScreenFrame {
    pub width: usize,
    pub height: usize,
}

pub struct RenderResult {
    pub request_id: u64,
    pub source_key: Option<Hash128>,
    /// The job's [`RenderJob::last_read`].
    pub last_read: u64,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub key: u64,
    pub rendered: Result<Rendered, String>,
    /// Set when this job's render was tried on the GPU and fell back to the CPU: why
    /// ([`lightcraft_gpu::Fallback::Failed`]). The result is the CPU render either way.
    pub gpu_fallback: Option<String>,
    /// A source that was loaded by this job (to be inserted into the cache).
    pub loaded: Option<DecodedSource>,
    /// The shape of the original a render worker decoded, whose pixels stay with the worker (`loaded` is `None`). It
    /// counts while the photo's source is still the one `source_key` and `last_read` name ([`super::Session::accept`]).
    pub decoded: Option<super::DecodedShape>,
    /// Set for a [`QuickJob`]'s stand-in: where the image came from.
    pub quick: Option<QuickSource>,
    /// The display profile (id) the image is encoded for; `None`: sRGB (see
    /// [`crate::display::present`]).
    pub display: Option<u64>,
    /// The result as a texture on the window's GPU device ([`RenderJob::on_screen`]); `rendered`
    /// then holds its histogram and an empty image.
    pub frame: Option<ScreenFrame>,
    /// A slide job's result: the size in pixels of the photo's render the slide was composed
    /// from, which sets where the slide's layout put the photo ([`RenderJob::with_slide`]).
    pub slide_photo: Option<[usize; 2]>,
    /// The automatic perspective correction the photo was rendered with, when the settings only name it.
    pub solved_upright: Option<lightcraft_pipeline::upright::Solved>,
}

impl RenderJob {
    /// Whether this view needs an original at full resolution. A cached render can answer
    /// the request without decoding, but the next render of the same view may need it.
    pub fn needs_full_source(&self) -> bool {
        self.level == SourceLevel::Full
            && match &self.source {
                SourceRef::Loaded(source) => !source.from_proxy,
                SourceRef::File { .. } | SourceRef::Demo { .. } => true,
                SourceRef::Fit { .. } | SourceRef::Smart { .. } => false,
            }
    }

    /// Whether the job reads the photo's file with its denoised picture, and shows it. When the source comes back without
    /// that picture (it can go after the job was made), what the job renders isn't what its keys stand for.
    pub fn reads_denoised(&self) -> bool {
        self.settings.denoise_amount() > 0.0 && matches!(self.source, SourceRef::File { denoise: Some(_), .. })
    }

    /// Where the job's thumbnail may already be: under the original's key (see [`OriginalKeys`]), then its own, unless the
    /// photo's file is known to be another than they stand for; then where one made of such a file is ([`Self::kept_under`]).
    pub(crate) fn cache_reads(&self) -> impl Iterator<Item = (&Arc<PreviewCache>, Hash128)> + '_ {
        self.thumbnail_reads().map(|(cache, key, _)| (cache, key))
    }

    /// [`Self::cache_reads`], each with whether it has the stored shape.
    fn thumbnail_reads(&self) -> impl Iterator<Item = (&Arc<PreviewCache>, Hash128, bool)> + '_ {
        let first = if self.views_outdated() { &[false][..] } else { &[true, false] };
        self.cache.iter().flat_map(move |(cache, own)| {
            let keys = move || self.original_keys.cache.into_iter().chain([*own]);
            first.iter().flat_map(move |fits| keys().map(move |k| (cache, self.kept_under(*fits, k), *fits)))
        })
    }

    /// Where the job's thumbnail for `key` is kept: there when its source has the stored shape (`fits`), else under a key
    /// of the file's own, as another photo with the same stored content may have its file unchanged.
    pub(crate) fn kept_under(&self, fits: bool, key: Hash128) -> Hash128 {
        match &self.origin {
            lightcraft_catalog::Source::File { path } if !fits => super::quick::replaced_file_key(key, path),
            _ => key,
        }
    }

    /// [`Self::cache_reads`] for the view preview.
    pub(crate) fn view_reads(&self) -> impl Iterator<Item = (&Arc<PreviewCache>, Hash128)> + '_ {
        self.view_cache.iter().flat_map(move |(cache, own)| self.original_keys.view.into_iter().chain([*own]).map(move |k| (cache, k)))
    }

    /// Whether the photo's file is known to be another than the kept views show, since before the job was made or found
    /// since.
    pub(crate) fn views_outdated(&self) -> bool {
        self.original_keys.views_outdated || self.shapes.file_is_another()
    }

    /// Sample the selected curve's input using this job's source. Frontends start with a
    /// thumbnail job to reuse the thumbnail-level source. No rendered thumbnail or view cache is read
    /// or written; changing this curve or a later one retains the same diagnostic key.
    pub fn with_curve_input(mut self, input: lightcraft_pipeline::curve_input::CurveInput) -> Self {
        let salt = |c: lightcraft_pipeline::curve_input::CurveInput| (c as u64 + 1).wrapping_mul(0xa24b_aed4_963e_e407);
        if let Some(previous) = self.curve_input {
            self.key ^= previous.settings_key(&self.settings) ^ salt(previous);
        } else {
            self.key ^= self.settings.hash64();
        }
        self.key ^= input.settings_key(&self.settings) ^ salt(input);
        self.curve_input = Some(input);
        self.cache = None;
        self.view_cache = None;
        self.preview_cut = None;
        self.slide = None;
        self.display_fit = None;
        self
    }

    /// Render at draft quality (interactive drags). Gets its own result key.
    /// Shrink the full-quality result to fit `w × h` pixels with a Lanczos filter (see
    /// [`Self::display_fit`]). Gets its own result key, so a change of drawn size renders again.
    pub fn with_display_fit(mut self, w: usize, h: usize) -> Self {
        self.display_fit = Some((w, h));
        self.key ^= ((w as u64) << 32 | h as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self
    }

    /// Don't let a cached view whose long edge is below `edge` pixels serve this job through the
    /// display fit (see [`Self::source_edge`]). The request and its size are left as they are.
    pub fn with_source_edge(mut self, edge: usize) -> Self {
        self.source_edge = Some(edge);
        self
    }

    pub fn draft(mut self) -> Self {
        if self.request.quality != Quality::Draft {
            self.request.quality = Quality::Draft;
            self.key ^= 0x9e37_79b9_7f4a_7c15;
        }
        self
    }

    /// Draw a diagnostic overlay over the result (e.g. Point Color's visualized range). Gets its
    /// own result key.
    pub fn with_overlay(mut self, overlay: lightcraft_pipeline::Overlay) -> Self {
        if self.request.overlay != overlay {
            self.key ^= self.request.overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
            self.request.overlay = overlay;
            self.key ^= overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        // a diagnostic view (visualized range / spots) must never become the photo's cached preview
        if overlay != lightcraft_pipeline::Overlay::None {
            self.view_cache = None;
        }
        self
    }

    /// Render without the edits `overlay`'s own view leaves out ([`lightcraft_pipeline::visualize::adjust_settings`]:
    /// the dragged Colour Mixer band's) and draw nothing: for a measurement of the photo (the scopes) that must
    /// agree with the loupe's overlay preview. Settings the overlay does not touch leave the job as it is;
    /// otherwise it gets its own key and is never cached as the photo's preview or thumbnail.
    pub fn without_overlay_edits(self, overlay: lightcraft_pipeline::Overlay) -> Self {
        let mut settings = std::borrow::Cow::Borrowed(&*self.settings);
        lightcraft_pipeline::visualize::adjust_settings(overlay, &mut settings);
        match settings {
            std::borrow::Cow::Borrowed(_) => self,
            // (bit 4: the lower bits are the hidden wheels and the hidden masks)
            std::borrow::Cow::Owned(s) => self.view_settings(s, 1 << 4),
        }
    }

    /// Soft-proof the result (see [`lightcraft_pipeline::Proof`]). Gets its own result key and is
    /// never kept as the photo's cached preview.
    pub fn with_proof(mut self, proof: Option<lightcraft_pipeline::Proof>) -> Self {
        if self.request.proof != proof {
            let k = |p: Option<lightcraft_pipeline::Proof>| p.map_or(0, |p| p.key()).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
            self.key ^= k(self.request.proof) ^ k(proof);
            self.request.proof = proof;
        }
        if proof.is_some() {
            self.view_cache = None;
        }
        self
    }

    /// Render into `space` (8-bit). Gets its own result key (none changes for sRGB, and switching
    /// back restores it) and, in another space, is never kept as the photo's preview or thumbnail.
    pub fn with_space(mut self, space: lightcraft_pipeline::OutputSpace) -> Self {
        use lightcraft_pipeline::OutputSpace;
        if self.request.space != space {
            let k = |s: OutputSpace| if s == OutputSpace::Srgb { 0 } else { (s as u64 + 1).wrapping_mul(0xa076_1d64_78bd_642f) };
            self.key ^= k(self.request.space) ^ k(space);
            self.request.space = space;
        }
        if space != OutputSpace::Srgb {
            self.cache = None;
            self.view_cache = None;
        }
        self
    }

    /// The result is only drawn (an interactive draft of a view): when the GPU renderer runs on the
    /// window's device it may hand back a texture ([`RenderResult::frame`]) instead of reading the
    /// pixels back. Ignored where pixels are needed: thumbnails (cached), a full-quality render
    /// kept as the view preview, and a monitor profile that needs CMS correction.
    pub fn on_screen(mut self) -> Self {
        self.on_screen = true;
        self
    }

    /// Render with some colour grading wheels (shadows, midtones, highlights, global) switched off for
    /// viewing (the wheel eyes in the Edit panel). The photo's settings are untouched; the result
    /// gets its own key and is never cached as the photo's preview or thumbnail.
    pub fn with_hidden_grading(self, hidden: [bool; 4]) -> Self {
        if !hidden.iter().any(|h| *h) {
            return self;
        }
        let mut s = (*self.settings).clone();
        hide_grading_wheels(&mut s.grading, hidden);
        let bits = hidden.iter().enumerate().fold(0u64, |b, (i, h)| b | ((*h as u64) << i));
        self.view_settings(s, bits)
    }

    /// Preview Blending at full saturation for wheels that already have a tint.
    /// Like the wheel eyes, this affects only the view render and skips its persistent caches.
    pub fn with_saturated_grading(self) -> Self {
        let mut grading = self.settings.grading;
        for wheel in [&mut grading.shadows, &mut grading.midtones, &mut grading.highlights, &mut grading.global] {
            if wheel.sat > 0.0 {
                wheel.sat = 100.0;
            }
        }
        if grading == self.settings.grading {
            return self;
        }
        let s = DevelopSettings { grading, ..(*self.settings).clone() };
        self.view_settings(s, 1 << 5)
    }

    /// Preview the global edits alone. The masks and their individual visibility stay on the
    /// photo, and exporting or building a thumbnail still uses those original settings.
    pub fn without_masks(self) -> Self {
        if self.settings.masks.is_empty() {
            return self;
        }
        let mut s = (*self.settings).clone();
        // Global Lens Blur uses the shape of its focus mask even when that mask's own
        // adjustments are hidden. Removing the shape would refocus the photo.
        s.masks.retain_mut(|mask| {
            mask.visible = false;
            Some(mask.id) == s.lens_blur.focus_mask
        });
        // The four lower bits identify the hidden grading wheels.
        self.view_settings(s, 1 << 4)
    }

    /// A temporary view needs a distinct result key and must never populate the photo's caches.
    fn view_settings(mut self, s: DevelopSettings, bits: u64) -> Self {
        self.key ^= s.hash64() ^ self.settings.hash64() ^ bits.wrapping_mul(0xd6e8_feb8_6659_fd93);
        self.settings = Arc::new(s);
        self.cache = None;
        self.view_cache = None;
        self.preview_cut = None;
        self
    }

    /// Reuse `stages` across this view's renders.
    pub fn with_stages(mut self, stages: Arc<StageCache>) -> Self {
        self.stages = Some(stages);
        self
    }

    /// Render for a monitor profile: into the display's primaries (its gamut, not sRGB's), ready
    /// to show ([`RenderResult::display`]). The histogram and the cached view preview stay sRGB.
    /// Gets its own result key. Thumbnail jobs (rendered-thumbnail cache) are left as they are:
    /// [`crate::display::present`] converts their sRGB results.
    pub fn with_display(mut self, display: Option<Arc<crate::display::Display>>) -> Self {
        // (a slide is composed in sRGB, backdrop colours included; the frontend presents it)
        if self.cache.is_some() || self.slide.is_some() || self.request.depth != lightcraft_pipeline::OutputDepth::U8 {
            return self;
        }
        let k = |d: &Option<Arc<crate::display::Display>>| d.as_ref().map_or(0, |d| d.id()).wrapping_mul(0xd6e8_feb8_6659_fd93);
        self.key ^= k(&self.display) ^ k(&display);
        self.request.display = display.as_ref().map(|d| d.space);
        self.display = display;
        self
    }

    /// Render. A panic inside (a decoder or pipeline bug) is this job's failure: the view waiting
    /// for it is told, instead of waiting forever on a worker that died (the pool doesn't replace
    /// it, so a few such panics used to stop every render).
    pub fn run(self) -> RenderResult {
        self.run_checked(false, None)
    }

    /// [`Self::run`] for a staged export: `before_develop` runs once the source is loaded (decoded,
    /// denoised, defringed) and right before the develop step, so a caller can hold a scarce slot
    /// (the GPU's) for the develop step only. It says whether the GPU may be used for this render:
    /// `false` renders on the CPU, whatever the GPU's state when the render starts. Its error is
    /// this job's failure, and so is the app closing while it ran. It does not run when the job
    /// ends before developing. It is told whether this render keeps the source's transparency,
    /// which is only known once the source is loaded.
    pub(crate) fn run_staged(self, before_develop: &mut dyn FnMut(bool) -> Result<bool, String>) -> RenderResult {
        self.run_checked(false, Some(before_develop))
    }

    /// A preview build treats a thumbnail cache write failure as a render error.
    pub(crate) fn run_for_preview_build(self) -> RenderResult {
        self.run_checked(true, None)
    }

    fn run_checked(self, require_thumbnail: bool, before_develop: Option<&mut dyn FnMut(bool) -> Result<bool, String>>) -> RenderResult {
        let failed = self.failed(String::new());
        crate::guard::catch("the render", || self.run_unguarded(require_thumbnail, before_develop))
            .unwrap_or_else(|e| RenderResult { rendered: Err(e), ..failed })
    }

    /// This job's result when it fails with `e`.
    fn failed(&self, e: String) -> RenderResult {
        RenderResult {
            request_id: self.request_id,
            source_key: self.source_key,
            last_read: self.last_read,
            photo: self.photo,
            level: self.level,
            key: self.key,
            rendered: Err(e),
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            frame: None,
            slide_photo: None,
            decoded: None,
            solved_upright: None,
        }
    }

    /// Compose the render into a slideshow slide (layout, options, backdrop): the result is the
    /// slide, not the photo. Gets its own result key; the photo's cached view preview stays the
    /// photo. The slide stays sRGB ([`Self::with_display`] leaves it alone).
    pub fn with_slide(mut self, slide: Arc<crate::slide::SlideCompose>) -> Self {
        let k = |s: &Option<Arc<crate::slide::SlideCompose>>| s.as_ref().map_or(0, |s| s.key()).wrapping_mul(0xa24b_aed4_963e_e407);
        self.key ^= k(&self.slide);
        self.key ^= k(&Some(slide.clone()));
        self.slide = Some(slide);
        self
    }

    /// [`Self::run_photo`], composed into its slide when this is a slide job (inside [`Self::run`]'s guard).
    fn run_unguarded(self, require_thumbnail: bool, before_develop: Option<&mut dyn FnMut(bool) -> Result<bool, String>>) -> RenderResult {
        let slide = self.slide.clone();
        let mut r = self.run_photo(require_thumbnail, before_develop);
        if let (Some(slide), Ok(rendered)) = (slide, r.rendered.as_mut()) {
            r.slide_photo = Some([rendered.image.width, rendered.image.height]);
            rendered.image = slide.compose(&rendered.image);
            rendered.deep = None;
        }
        r
    }

    /// The view render kept for this job's photo and settings ([`Self::view_cache`]), fitted to the
    /// size asked for, when it is at least that big, or unchanged when it covers the job's display
    /// fit and reaches its [`Self::source_edge`] if one is set (else `None`: render). Only for what the cached
    /// view is: a full-quality, 8-bit, whole-frame SDR render (the cache holds sRGB; a display
    /// profile is applied to it like to any cached picture, [`crate::display::present`]).
    pub fn cached_view(&self) -> Option<Rgba8> {
        if !self.shows_cached_view() {
            return None;
        }
        self.view_reads().find_map(|(cache, key)| {
            let img = cache.get_at(self.cache_generation, key)?;
            fit_cached(&img, self.request.max_w, self.request.max_h)
                .or_else(|| self.covers_display_fit(img.width, img.height).then(|| Arc::unwrap_or_clone(img)))
        })
    }

    /// Whether [`Self::cached_view`] has a picture, told from its size: nothing is loaded or shrunk.
    pub fn has_cached_view(&self) -> bool {
        self.shows_cached_view()
            && self.view_reads().any(|(cache, key)| {
                cache.generation() == self.cache_generation
                    && cache
                        .dims(key)
                        .is_some_and(|(w, h)| cached_scale(w, h, self.request.max_w, self.request.max_h).is_some() || self.covers_display_fit(w, h))
            })
    }

    /// Whether the job renders what the view cache holds (see [`Self::cached_view`]).
    fn shows_cached_view(&self) -> bool {
        self.request.quality == Quality::Full
            && self.request.depth == lightcraft_pipeline::OutputDepth::U8
            && self.request.window.is_none()
            && !self.settings.hdr.enabled
            && self.slide.is_none()
            && !self.views_outdated()
    }

    /// The loupe at rest asks for at least the preview level and shows the render shrunk to the drawn
    /// size (the display fit): a cached `w × h` view that covers the drawn size is enough, unless a source
    /// edge was asked for explicitly: then the view must reach that edge.
    fn covers_display_fit(&self, w: usize, h: usize) -> bool {
        let Some((fw, fh)) = self.display_fit else { return false };
        let edge_met = self.source_edge.is_none_or(|edge| edge as f64 / w.max(h).max(1) as f64 <= 1.0 + VIEW_REUSE_SLACK);
        cached_scale(w, h, fw, fh).is_some() && edge_met
    }

    /// The photo's render (without slide composition).
    fn run_photo(mut self, require_thumbnail: bool, mut before_develop: Option<&mut dyn FnMut(bool) -> Result<bool, String>>) -> RenderResult {
        let keep_thumbnail = |kept: bool| {
            if !kept && require_thumbnail {
                log::warn!("building previews: the grid thumbnail could not be kept");
                Err("the grid thumbnail could not be kept".to_string())
            } else {
                Ok(())
            }
        };
        // the loupe: a cached view render of these settings at least this big is the render (built
        // previews and the photos prepared ahead are used, not rendered again; PERF-PREVIEW-REUSE)
        if let Some(mut image) = self.cached_view() {
            // as for a render: the histogram of the full picture, then the display fit
            let histogram = Histogram::of_srgb8(&image);
            if let Some((fw, fh)) = self.display_fit
                && (image.width > fw.max(1) || image.height > fh.max(1))
            {
                image = fit_for_display(&image, fw, fh);
            }
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                last_read: self.last_read,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Ok(Rendered { image, histogram, deep: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: Some(QuickSource::Cached),
                display: None,
                frame: None,
                slide_photo: None,
                decoded: None,
                solved_upright: None,
            };
        }
        let kept = self.thumbnail_reads().find_map(|(cache, key, fits)| {
            let img = cache.get_at(self.cache_generation, key)?;
            let saved = if require_thumbnail && cache.stored_dims(key).is_none() {
                // A failed disk write leaves a memory copy. Retry only under the job's writable key.
                if self.original_keys.cache.is_some_and(|original| self.kept_under(fits, original) == key) {
                    return None;
                }
                #[cfg(test)]
                if let Some(run) = BEFORE_WRITING_CACHED.take() {
                    run();
                }
                // (one that is no longer the photo's file is not kept: rendered again)
                let put = |since| keep_thumbnail(cache.put_since(since, self.cache_generation, key, img.clone()));
                self.shapes.keep(fits, cache, self.cache_generation, key, put)?
            } else {
                Ok(())
            };
            Some((img, saved))
        });
        if let Some((img, saved)) = kept {
            let image = Arc::unwrap_or_clone(img);
            let histogram = Histogram::of_srgb8(&image);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                last_read: self.last_read,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: saved.map(|()| Rendered { image, histogram, deep: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                slide_photo: None,
                decoded: None,
                solved_upright: None,
            };
        }
        if let (Some(only), lightcraft_catalog::Source::File { path }) = (self.cache_only, &self.origin)
            && (only.check)(std::path::Path::new(path))
        {
            if let Some((cache, _)) = &self.cache
                && let Some(image) = only.kept_larger(cache, self.request.max_w.max(self.request.max_h), path, self.views_outdated())
            {
                let histogram = Histogram::of_srgb8(&image);
                return RenderResult { rendered: Ok(Rendered { image, histogram, deep: None, alpha: None }), ..self.failed(String::new()) };
            }
            return self.failed(ONLINE_ONLY.to_string());
        }
        // a face tile of an unedited raw: cut from the camera's embedded preview when it is big enough
        // (the sensor data is never read for it), else rendered from `source` below
        if let Some(image) = self.preview_cut.as_ref().and_then(|c| c.cut()) {
            let saved = self.cache.as_ref().map_or(Ok(()), |(cache, key)| {
                let put = |since| keep_thumbnail(cache.put_since(since, self.cache_generation, *key, Arc::new(image.clone())));
                self.shapes.keep(true, cache, self.cache_generation, *key, put).unwrap_or(Ok(()))
            });
            let histogram = Histogram::of_srgb8(&image);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                last_read: self.last_read,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: saved.map(|()| Rendered { image, histogram, deep: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                slide_photo: None,
                decoded: None,
                solved_upright: None,
            };
        }
        let was_loaded = matches!(self.source, SourceRef::Loaded(_));
        // The app is closing (issue #620): nobody is left to show this, and quitting waits for the
        // jobs that are running. Without this, one that lost the GPU mid-way would render on the CPU.
        let closing = || lightcraft_gpu::shutting_down().then(|| "LightCraft is closing".to_string());
        let source = match closing() {
            Some(e) => Err(e),
            None => self.source.load_source().and_then(|s| closing().map_or(Ok(s), Err)),
        };
        match source {
            Ok(source) => {
                // the plain picture, or (Denoise amount above 0 and a denoised picture cached) the mix the amount asks for
                let src = &source.image_for(self.settings.denoise_amount());
                // …with AI Defringe's correction
                let corrected = match &self.ai_defringe {
                    Some(a) => match a.apply(src) {
                        Ok(img) => Some(img),
                        Err(e) => return self.failed(e),
                    },
                    None => None,
                };
                // The corrected picture is made per render and only weakly memoised, so the view's stage cache keeps
                // it (else every render re-corrects and misses the stages); a render without one lets the kept one go.
                if let Some(st) = &self.stages {
                    // (a correction that changed no pixel hands back the source itself: not kept, it is the media cache's)
                    st.keep_source(corrected.clone().filter(|c| !std::sync::Arc::ptr_eq(c, src)));
                }
                let src = corrected.as_ref().unwrap_or(src);
                let right_shape = source.fits_photo(&self.info);
                let info = source.info_or(std::mem::take(&mut self.info));
                let missing_look = crate::camera_looks::missing(&self.settings, &info, source.from_proxy);
                // (a preview build keeps the picture itself, and must not keep one without the look as the photo's)
                if let Some(why) = missing_look.as_ref().filter(|_| self.needs_look || require_thumbnail) {
                    return RenderResult {
                        request_id: self.request_id,
                        source_key: self.source_key,
                        last_read: self.last_read,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered: Err(why.to_string()),
                        gpu_fallback: None,
                        loaded: (!was_loaded).then_some(source),
                        quick: None,
                        display: None,
                        frame: None,
                        slide_photo: None,
                        decoded: None,
                        solved_upright: None,
                    };
                }
                let fits_alpha = |a: &lightcraft_raster::Plane, size| (a.width, a.height) == size && a.data.len() == a.width.saturating_mul(a.height);
                if self.request.alpha && info.alpha.as_ref().is_some_and(|a| !fits_alpha(a, (src.width, src.height))) {
                    return self.failed("the source transparency does not match the image".into());
                }
                if let Some(input) = self.curve_input {
                    // (an over-budget brush mask fails here, as below, rather than sampling a mask missing its later strokes)
                    let rendered = lightcraft_pipeline::curve_input::render(src, &info, &self.settings, &self.request, self.stages.as_deref(), input);
                    return RenderResult {
                        request_id: self.request_id,
                        source_key: self.source_key,
                        last_read: self.last_read,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered,
                        gpu_fallback: None,
                        loaded: (!was_loaded).then_some(source),
                        quick: None,
                        display: self.display.as_ref().map(|d| d.id()),
                        frame: None,
                        slide_photo: None,
                        decoded: None,
                        solved_upright: None,
                    };
                }
                // (an edited view keeps its own source: its stages are cached by it; an export shrinks sharply itself)
                let is_thumbnail =
                    self.level == SourceLevel::Thumb && self.stages.is_none() && self.request.downscale == lightcraft_pipeline::Downscale::Smooth;
                let (src, info) =
                    if is_thumbnail { super::source::thumbnail_source(src, info, &self.settings, &self.request) } else { (src.clone(), info) };
                let src = &src;
                // Views and exports use the GPU when there is one (waiting for the device if it is
                // still being created). Thumbnails (grid, filmstrip, preset and profile previews)
                // use it once it is ready - ~20-30 % faster than the CPU at 256 px with six jobs
                // side by side (`crates/gpu/tests/it/thumbs_bench.rs`), and the cores stay free for
                // decoding - but never wait for it: at startup they render on the CPU.
                let gpu = self.cache.is_none() || lightcraft_gpu::ready();
                // a clipping preview tests sRGB values, like the histogram, and the Colour Mixer range
                // classifies hues from them. Converting from sRGB below keeps the range consistent
                // across displays, but clips colours outside sRGB for the duration of the preview.
                let srgb_view = self.request.overlay.works_in_srgb();
                let request = RenderRequest {
                    alpha: self.request.alpha && info.alpha.is_some(),
                    display: if srgb_view { None } else { self.request.display },
                    ..self.request
                };
                if let Err(e) = lightcraft_pipeline::check_brush_budget(src, &info, &self.settings, &request) {
                    return RenderResult {
                        request_id: self.request_id,
                        source_key: self.source_key,
                        last_read: self.last_read,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered: Err(e),
                        gpu_fallback: None,
                        loaded: None,
                        quick: None,
                        display: None,
                        frame: None,
                        slide_photo: None,
                        decoded: None,
                        solved_upright: None,
                    };
                }
                // (from the analysis the render uses too, which is kept)
                let solved_upright = lightcraft_pipeline::upright::Solved::of(src, &info, &self.settings);
                let pixels_needed = self.cache.is_some()
                    || (self.view_cache.is_some() && self.request.quality == Quality::Full)
                    || (self.display.is_some() && self.slide.is_some());
                let frame = (self.on_screen && !pixels_needed && gpu && !request.alpha)
                    .then(|| develop_on_screen(src, &info, &self.settings, &request, self.stages.as_deref(), self.display.as_deref()))
                    .flatten();
                let mut gpu_allowed = true;
                if frame.is_none()
                    && let Some(hook) = before_develop.as_mut()
                {
                    // (the app may have started closing while the hook waited)
                    match hook(request.alpha).and_then(|allowed| closing().map_or(Ok(allowed), Err)) {
                        Ok(allowed) => gpu_allowed = allowed,
                        Err(e) => {
                            return RenderResult {
                                request_id: self.request_id,
                                source_key: self.source_key,
                                last_read: self.last_read,
                                photo: self.photo,
                                level: self.level,
                                key: self.key,
                                rendered: Err(e),
                                gpu_fallback: None,
                                loaded: None,
                                quick: None,
                                display: None,
                                frame: None,
                                slide_photo: None,
                                decoded: None,
                                solved_upright: None,
                            };
                        }
                    }
                }
                let (mut rendered, gpu_fallback) = match frame {
                    Some(OnScreen::Frame(frame, histogram, display)) => {
                        return RenderResult {
                            request_id: self.request_id,
                            source_key: self.source_key,
                            last_read: self.last_read,
                            photo: self.photo,
                            level: self.level,
                            key: self.key,
                            rendered: Ok(Rendered {
                                image: lightcraft_raster::Rgba8 { width: 0, height: 0, data: Vec::new() },
                                histogram,
                                deep: None,
                                alpha: None,
                            }),
                            gpu_fallback: None,
                            loaded: (!was_loaded).then_some(source),
                            quick: None,
                            display,
                            frame: Some(frame),
                            slide_photo: None,
                            decoded: None,
                            solved_upright,
                        };
                    }
                    Some(OnScreen::Pixels(r, fallback)) => (r, fallback),
                    None => develop_reporting(src, &info, &self.settings, &request, self.stages.as_deref(), gpu && gpu_allowed),
                };
                let size = rendered.deep.as_ref().map_or((rendered.image.width, rendered.image.height), |d| (d.width, d.height));
                if request.alpha && !rendered.alpha.as_ref().is_some_and(|a| fits_alpha(a, size)) {
                    return self.failed("the transparency did not follow the render".into());
                }
                // for a display profile: the image goes to the display's values, the histogram
                // and the cached view preview stay sRGB
                let mut srgb = None;
                let display = match (&self.display, self.request.display) {
                    // The histogram precedes the overlay, so range previews also omit the selected
                    // adjustment from the histogram. Diagnostic views bypass the view cache.
                    (Some(d), Some(_)) if self.request.overlay != lightcraft_pipeline::Overlay::None => {
                        let converted = if srgb_view { d.profile.from_srgb(&mut rendered.image) } else { d.profile.correct(&mut rendered.image) };
                        if let Err(e) = converted {
                            log::warn!("display profile: {e}");
                        }
                        Some(d.id())
                    }
                    (Some(d), Some(_)) => {
                        let keep = self.view_cache.is_some() && self.request.quality == Quality::Full;
                        let (s, h) = crate::display::finish_render(&mut rendered.image, d, keep);
                        // (an HDR edit's HDR histogram stays)
                        if let Some(h) = h.filter(|_| rendered.histogram.hdr.is_none()) {
                            rendered.histogram = h;
                        }
                        srgb = s;
                        Some(d.id())
                    }
                    _ => None,
                };
                // A product can disappear after this job gets its key. Show the plain fallback, but
                // keep it out of the slots reserved for the denoised render.
                let missing_denoise = self.reads_denoised() && source.denoised.is_none();
                // A Smart Preview used after a failed original read can use different
                // color facts. The job's keys were reserved for the original.
                let proxy_fallback = source.from_proxy && matches!(self.source, SourceRef::File { .. });
                // The camera profiles can change between making the job and reading the file.
                let same_profiles = self.profiles.is_some_and(|profiles| source.fits_profiles(profiles));
                let can_keep = !missing_denoise && !proxy_fallback && same_profiles && missing_look.is_none();
                let saved = if require_thumbnail && !same_profiles {
                    // (a preview build keeps the picture itself, and must not count this one as built)
                    Err("the camera profiles changed while the preview was built: build it again".into())
                } else if let Some((cache, key)) = &self.cache
                    && can_keep
                {
                    // (one of the earlier file is not kept once the file is known to be another: that is no failure)
                    let key = self.kept_under(right_shape, *key);
                    let put = |since| keep_thumbnail(cache.put_since(since, self.cache_generation, key, Arc::new(rendered.image.clone())));
                    self.shapes.keep(right_shape, cache, self.cache_generation, key, put).unwrap_or(Ok(()))
                } else {
                    Ok(())
                };
                // (one of another shape than stored is not kept. The views from before, the session drops once it learns
                // of the shape: only it can tell whether they are another photo's too)
                if let Some((cache, key)) = &self.view_cache
                    && right_shape
                    && can_keep
                    && self.request.quality == Quality::Full
                    && (display.is_none() || srgb.is_some())
                {
                    let put = |since| {
                        let view = srgb.unwrap_or_else(|| rendered.image.clone());
                        cache.put_deferred_since(since, self.cache_generation, *key, Arc::new(view));
                    };
                    self.shapes.keep(true, cache, self.cache_generation, *key, put);
                }
                // the display fit, after the caches have the full render
                if let Some((fw, fh)) = self.display_fit
                    && self.request.quality == Quality::Full
                {
                    let (w, h) = (rendered.image.width, rendered.image.height);
                    if w > fw.max(1) || h > fh.max(1) {
                        rendered.image = fit_for_display(&rendered.image, fw, fh);
                    }
                }
                RenderResult {
                    request_id: self.request_id,
                    source_key: self.source_key,
                    last_read: self.last_read,
                    photo: self.photo,
                    level: self.level,
                    key: self.key,
                    rendered: saved.map(|()| rendered),
                    gpu_fallback,
                    loaded: (!was_loaded).then_some(source),
                    quick: None,
                    display,
                    frame: None,
                    slide_photo: None,
                    decoded: None,
                    solved_upright,
                }
            }
            Err(e) => self.failed(e),
        }
    }
}

/// `img` fitted into `max_w × max_h` (its aspect kept), when it is big enough to need no
/// enlarging (within [`VIEW_REUSE_SLACK`]): as it is, or shrunk by averaging.
pub fn fit_cached(img: &Rgba8, max_w: usize, max_h: usize) -> Option<Rgba8> {
    let (w, h) = (img.width, img.height);
    let s = cached_scale(w, h, max_w, max_h)?;
    let (nw, nh) = (((w as f64 * s).round() as usize).clamp(1, w), ((h as f64 * s).round() as usize).clamp(1, h));
    if nw == w && nh == h {
        return Some(img.clone());
    }
    Some(shrink_rgba(img, nw, nh))
}

/// The scale that fits a `w × h` picture into `max_w × max_h`, when it needs no enlarging (within
/// [`VIEW_REUSE_SLACK`]).
fn cached_scale(w: usize, h: usize, max_w: usize, max_h: usize) -> Option<f64> {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    (s <= 1.0 + VIEW_REUSE_SLACK).then_some(s)
}

/// `img` shrunk to `nw × nh` (no larger than it), each pixel the average of the ones it covers.
fn shrink_rgba(img: &Rgba8, nw: usize, nh: usize) -> Rgba8 {
    let (w, h) = (img.width, img.height);
    let (nw, nh) = (nw.clamp(1, w.max(1)), nh.clamp(1, h.max(1)));
    // the source columns / rows each output column / row covers: [start, end)
    let spans = |n: usize, of: usize| -> Vec<(usize, usize)> {
        (0..n)
            .map(|i| {
                let a = i.saturating_mul(of) / n;
                let b = (i.saturating_add(1).saturating_mul(of) / n).max(a.saturating_add(1)).min(of);
                (a, b)
            })
            .collect()
    };
    let (xs, ys) = (spans(nw, w), spans(nh, h));
    let mut data = Vec::with_capacity(nw.saturating_mul(nh));
    let mut row = vec![[0u32; 4]; nw];
    for &(y0, y1) in &ys {
        row.iter_mut().for_each(|r| *r = [0; 4]);
        for y in y0..y1 {
            let Some(line) = img.data.get(y * w..(y + 1) * w) else { continue };
            for (acc, &(x0, x1)) in row.iter_mut().zip(&xs) {
                for px in line.get(x0..x1).unwrap_or(&[]) {
                    for (a, v) in acc.iter_mut().zip(px) {
                        *a += u32::from(*v);
                    }
                }
            }
        }
        for (acc, &(x0, x1)) in row.iter().zip(&xs) {
            let n = (x1.saturating_sub(x0).saturating_mul(y1.saturating_sub(y0))).max(1) as u32;
            data.push(acc.map(|a| ((a + n / 2) / n).min(255) as u8));
        }
    }
    Rgba8 { width: nw, height: nh, data }
}

/// Render `src`: on the GPU when `gpu` is set and a GPU is available (`lightcraft_gpu`), else on
/// the CPU, reusing `stages` either way. Both produce the same image within 1–3 LSB (see
/// `docs/gpu-pipeline.md`); `LIGHTCRAFT_GPU=0` or [`lightcraft_gpu::set_enabled`] forces the CPU.
pub fn develop(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, stages: Option<&StageCache>, gpu: bool) -> Rendered {
    develop_reporting(src, info, s, req, stages, gpu).0
}

/// [`develop`], also saying why the render fell back from the GPU to the CPU when it did (`None`:
/// it rendered on the GPU, or the GPU was not tried). The reason is this render's own, not the
/// process-wide [`lightcraft_gpu::last_fallback`].
pub fn develop_reporting(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
) -> (Rendered, Option<String>) {
    let (mut rendered, fallback) = develop_image(src, info, s, req, stages, gpu);
    // an HDR edit's preview is its SDR rendition: its histogram shows the HDR range instead
    if let Some(h) = lightcraft_pipeline::hdr_histogram(src, info, s, req) {
        rendered.histogram = h;
    }
    (rendered, fallback)
}

/// Render `src` with `s`: on the GPU when it handles the render, else on the CPU (with the reason the GPU fell back).
fn develop_image(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
) -> (Rendered, Option<String>) {
    // (LUT profiles, Refine Edges and soft proofs render on the GPU too)
    let fallback = if gpu && !req.alpha {
        match lightcraft_gpu::try_render(src, info, s, req, stages) {
            Ok(r) => return (r, None),
            Err(lightcraft_gpu::Fallback::Failed(why)) => Some(why),
            Err(lightcraft_gpu::Fallback::NotTried) => None,
        }
    } else {
        None
    };
    let rendered = match stages {
        Some(st) => lightcraft_pipeline::render_cached(src, info, s, req, st),
        None => lightcraft_pipeline::render(src, info, s, req),
    };
    (rendered, fallback)
}

/// What [`develop_on_screen`] made.
enum OnScreen {
    /// A texture on the window's device, and the histogram (never in the browser build).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Frame(ScreenFrame, Histogram, Option<u64>),
    /// Pixels (GPU or CPU).
    Pixels(Rendered, Option<String>),
}

/// [`develop`] for a render that is only drawn: a texture on the window's device when the GPU
/// renderer can hand one over, else the pixels. Returns `None` for a profile that uses the
/// regular pixel path.
fn develop_on_screen(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    display: Option<&crate::display::Display>,
) -> Option<OnScreen> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use lightcraft_gpu::{DisplayCorrection, Fallback, Output};
        let output = if let Some(d) = display {
            if req.quality != Quality::Draft
                || req.overlay != lightcraft_pipeline::Overlay::None
                || req.display.is_none_or(|space| space.id != d.id())
            {
                return None;
            }
            let preview = d.profile.gpu_preview()?;
            let correction = DisplayCorrection { id: d.id(), matrix: preview.matrix, srgb_tables: preview.srgb_tables, curves: preview.curves };
            lightcraft_gpu::render_profiled_display(src, info, s, req, stages, correction)
        } else {
            lightcraft_gpu::render_display(src, info, s, req, stages).ok_or(Fallback::NotTried)
        };
        Some(match output {
            // an HDR edit's histogram shows the HDR range, as `develop_reporting` gives it
            Ok(Output::Display { frame, histogram }) => {
                OnScreen::Frame(frame, lightcraft_pipeline::hdr_histogram(src, info, s, req).unwrap_or(histogram), display.map(|d| d.id()))
            }
            Ok(Output::Image(mut r)) => {
                if let Some(h) = lightcraft_pipeline::hdr_histogram(src, info, s, req) {
                    r.histogram = h;
                }
                OnScreen::Pixels(r, None)
            }
            Err(fallback) => OnScreen::Pixels(develop(src, info, s, req, stages, false), fallback.reason().map(str::to_owned)),
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        display.is_none().then(|| OnScreen::Pixels(develop(src, info, s, req, stages, false), None))
    }
}

fn hide_grading_wheels(g: &mut lightcraft_develop::ColorGrading, hidden: [bool; 4]) {
    for (off, wheel) in hidden.into_iter().zip([&mut g.shadows, &mut g.midtones, &mut g.highlights, &mut g.global]) {
        if off {
            *wheel = lightcraft_develop::Wheel::default();
        }
    }
}
