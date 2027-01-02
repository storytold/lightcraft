//! Background rendering: engine [`RenderJob`]s run on a [`JobPool`]; results become textures.
//!
//! Each visible thing that needs pixels is a *slot* (a grid thumbnail, the loupe, the "before"
//! image…). Requests are deduplicated per slot (a newer request replaces a queued older one) and
//! prioritised (loupe first, then on-screen thumbnails, then prefetch); thumbnails scrolled far
//! out of view are dropped from the queue. Thumbnail jobs hit the engine's preview cache (memory +
//! disk) before rendering. On wasm the jobs run inline, one per frame, unless the host installs a
//! [`RenderOffload`] (the browser build's Web Workers): then queued jobs are handed to it as it has
//! room, and its results are collected every frame.
//!
//! Stand-ins ([`QuickJob`]s, once per photo and settings): [`Slot::Preview`] holds what the loupe
//! shows until [`Slot::Main`] has the photo's render (cached view render, embedded camera JPEG or
//! a thumbnail render); [`Slot::ThumbQuick`] holds a raw's embedded preview in the grid until its
//! rendered thumbnail arrives (a cached thumbnail found by the quick job becomes the
//! [`Slot::Thumb`] texture directly).

use std::collections::{HashMap, HashSet};

use lightcraft_catalog::PhotoId;
use lightcraft_engine::Session;
use lightcraft_engine::media::{QuickJob, QuickSource, RenderJob, RenderResult};
use lightcraft_engine::pipeline::StageCache;
use lightcraft_preview::{Hash128, Hasher128, JobPool, PreviewCache};
use lightcraft_raster::Histogram;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
    Thumb(PhotoId),
    /// A thumbnail's stand-in (embedded preview of an unedited raw).
    ThumbQuick(PhotoId),
    Main,
    /// The loupe zoomed past what `Main` can hold: the window of the frame that is on screen,
    /// rendered at the zoom scale and drawn over `Main` (see [`crate::region`]).
    Region,
    /// The Before side of a Before/After view zoomed the same way (see [`Slot::Region`]).
    RegionBefore,
    /// The loupe's stand-in until `Main` has the photo.
    Preview,
    Before,
    Compare(u8),
    /// Compare or Reference zoomed past what `Compare(i)` holds: the window of pane `i`'s frame
    /// that is on screen, drawn over it (see [`crate::region`] and `panels::compare`).
    CompareRegion(u8),
    /// Background preparation of a neighbouring photo (no texture: its decoded source and view
    /// render are cached by the engine). 0 = next, 1 = previous.
    Prefetch(u8),
    /// The loupe's stand-in for a photo the user is likely to step to next (the camera JPEG of an
    /// unedited raw, or a cached render), made ahead in the direction of travel so a step shows it
    /// at once: [`Renderer::request_quick`] takes the texture over into [`Slot::Preview`].
    QuickAhead(u8),
    /// The loupe zoomed in on an unedited raw: its camera JPEG at full size, drawn under the window
    /// render until that arrives (a focus check at 100 % without waiting for the raw).
    QuickFull,
    /// A variant thumbnail (profile / preset browsers), by its job key ([`Session::variant_job`]).
    /// Kept in a bounded LRU ([`VARIANT_TEXTURES`]).
    Variant(u64),
    /// The loupe while hovering a preset or profile: the photo with the hovered look (nothing is
    /// committed).
    Hover,
    /// An import candidate's thumbnail in the import review dialog (by index).
    Import(u32),
    /// The second window's view of the active photo.
    Second,
    /// Fitted Compare and Survey tiles in the second window have independent render sizes.
    SecondTile(usize),
    /// A slideshow slide (the one up, the one fading out, the next ones prepared in advance; see
    /// [`crate::panels::slideshow`]): a photo's, or a title screen.
    Slide(lightcraft_engine::slideshow::Item),
    /// The small composed slide in Settings ▸ Slideshow (the active photo with the layout being
    /// edited).
    SlidePreview,
    /// A slider drag's live HDR histogram: a small full-quality render of an HDR edit, beside the
    /// drafts (which have no HDR histogram), with no texture ([`Renderer::live_hdr_histogram`]).
    HdrHistogram,
    /// Input of the selected Tone Curve. Strict request identity, no displayed texture.
    CurveHistogram,
    /// A small render of the loupe's photo that the scopes under the histogram measure
    /// ([`Renderer::scope_frame`]), in the colour space they measure in
    /// ([`crate::state::UiState::scope_space`]); no texture. Never converted for the display
    /// profile: the scopes read the photo's values in that space.
    Scopes,
}

/// The image the scopes measure ([`Slot::Scopes`]).
pub struct ScopeFrame {
    pub photo: PhotoId,
    /// The render job's key: a new frame replaces the scopes' textures.
    pub key: u64,
    /// The colour space the image is rendered in, and so measured in.
    pub space: lightcraft_engine::pipeline::OutputSpace,
    /// The photo, in `space` (encoded 8-bit), small (its long edge about [`crate::panels::scopes::EDGE`]).
    pub image: Arc<lightcraft_raster::Rgba8>,
    /// The settings it was rendered with: the edit may have moved on since.
    pub develop: Arc<lightcraft_develop::DevelopSettings>,
    /// The perspective correction it was rendered with, when that is an automatic one the edit names but doesn't hold
    /// ([`RenderResult::solved_upright`]).
    pub upright: Option<lightcraft_pipeline::upright::Solved>,
}

/// The active plot and Lab histogram can be visible together. Share one
/// render, one measurement worker and one result for the same frame.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ScopeRequest {
    plot: Option<crate::state::Scope>,
    lab: bool,
}

/// What was measured of a [`ScopeFrame`]: the plot of one scope (its vectorscope at each zoom of
/// [`crate::state::VectorscopeSettings::ZOOMS`], or its waveform), the Lab histogram, or both. A
/// measurement with no plot holds only the Lab histogram. Measured off the UI thread
/// (several milliseconds a zoom), so it lags the frame while a newer one is measured and the plot
/// keeps the last one. [`Renderer::scope_measurements`] keeps the last one of each scope, and the
/// last one with no plot.
pub struct ScopeMeasurement {
    pub photo: PhotoId,
    /// The frame and the measured area together key the density texture.
    pub key: u64,
    request: ScopeRequest,
    pub lab: Option<lightcraft_raster::scope::LabHistogram>,
    pub area: Option<lightcraft_engine::scope::ScopeArea>,
    /// The measured frame's pixel boundaries, for positioning the hover marker.
    pub(crate) sampled_area: Option<lightcraft_engine::scope::ScopeArea>,
    /// The colour space of the frame it was measured in: it is only ever drawn against that space's graticule.
    pub space: lightcraft_engine::pipeline::OutputSpace,
    vectorscopes: Vec<(u8, Arc<lightcraft_raster::scope::Vectorscope>)>,
    waveform: Option<Arc<lightcraft_raster::scope::Waveform>>,
}

/// The plot of one scope: its vectorscopes or its waveform.
struct ScopePlot {
    vectorscopes: Vec<(u8, Arc<lightcraft_raster::scope::Vectorscope>)>,
    waveform: Option<Arc<lightcraft_raster::scope::Waveform>>,
    sampled_area: Option<lightcraft_engine::scope::ScopeArea>,
}

impl ScopePlot {
    fn of(
        scope: crate::state::Scope,
        space: lightcraft_engine::pipeline::OutputSpace,
        area: Option<lightcraft_engine::scope::ScopeArea>,
        image: &lightcraft_raster::Rgba8,
    ) -> Self {
        use lightcraft_raster::scope::{Vectorscope, Waveform};
        // Crop once on the measurement worker. Pixel Values still reads the whole frame.
        let cropped = area.map(|a| a.crop_with_bounds(image));
        let sampled_area = cropped.as_ref().map(|(_, bounds)| *bounds);
        let image = cropped.as_ref().map_or(image, |(part, _)| part);
        let measured_in = space.scope_space();
        let (mut vectorscopes, mut waveform) = (Vec::new(), None);
        match scope {
            crate::state::Scope::Vectorscope => {
                vectorscopes = crate::state::VectorscopeSettings::ZOOMS
                    .iter()
                    .map(|&z| {
                        (
                            z,
                            Arc::new(if z <= 1 {
                                Vectorscope::of(image, &measured_in)
                            } else {
                                Vectorscope::zoomed_in(image, f32::from(z), &measured_in)
                            }),
                        )
                    })
                    .collect();
            }
            crate::state::Scope::Waveform => waveform = Some(Arc::new(Waveform::of(image, &measured_in))),
        }
        Self { vectorscopes, waveform, sampled_area }
    }
}

/// What one run of the measurement worker came back with. The plot and the Lab histogram are
/// measured, and fail, each on its own.
struct ScopeOutcome {
    /// The parts that were made; `None` when none was.
    measurement: Option<ScopeMeasurement>,
    plot_failed: Option<(crate::state::Scope, String)>,
    lab_failed: Option<String>,
}

impl ScopeOutcome {
    fn measure(
        photo: PhotoId,
        key: u64,
        request: ScopeRequest,
        space: lightcraft_engine::pipeline::OutputSpace,
        area: Option<lightcraft_engine::scope::ScopeArea>,
        image: &lightcraft_raster::Rgba8,
    ) -> Self {
        use lightcraft_engine::guard::catch;
        let plot = request.plot.map(|scope| (scope, catch("Measuring the scopes", || ScopePlot::of(scope, space, area, image))));
        let lab =
            request.lab.then(|| catch("Measuring the Lab histogram", || lightcraft_raster::scope::LabHistogram::of(image, &space.scope_space())));
        Self::of_parts(photo, key, space, area, plot, lab)
    }

    fn of_parts(
        photo: PhotoId,
        key: u64,
        space: lightcraft_engine::pipeline::OutputSpace,
        area: Option<lightcraft_engine::scope::ScopeArea>,
        plot: Option<(crate::state::Scope, Result<ScopePlot, String>)>,
        lab: Option<Result<lightcraft_raster::scope::LabHistogram, String>>,
    ) -> Self {
        let (plot, plot_failed) = match plot {
            Some((scope, Ok(made))) => (Some((scope, made)), None),
            Some((scope, Err(e))) => (None, Some((scope, e))),
            None => (None, None),
        };
        let (lab, lab_failed) = match lab {
            Some(Ok(made)) => (Some(made), None),
            Some(Err(e)) => (None, Some(e)),
            None => (None, None),
        };
        let measurement = (plot.is_some() || lab.is_some()).then(|| {
            // (kept under its plot only when that was made: a failed plot must not replace the scope's last one)
            let request = ScopeRequest { plot: plot.as_ref().map(|p| p.0), lab: lab.is_some() };
            let area = plot.as_ref().and(area);
            let (vectorscopes, waveform, sampled_area) =
                plot.map_or_else(|| (Vec::new(), None, None), |(_, p)| (p.vectorscopes, p.waveform, p.sampled_area));
            ScopeMeasurement { photo, key, request, lab, area, sampled_area, space, vectorscopes, waveform }
        });
        Self { measurement, plot_failed, lab_failed }
    }
}

impl ScopeMeasurement {
    /// The vectorscope at `zoom`; unmagnified for a zoom it was not measured at.
    pub fn vectorscope(&self, zoom: u8) -> Option<&Arc<lightcraft_raster::scope::Vectorscope>> {
        self.vectorscopes.iter().find(|(z, _)| *z == zoom).or_else(|| self.vectorscopes.first()).map(|(_, v)| v)
    }

    /// The waveform, when the measurement was made for it.
    pub fn waveform(&self) -> Option<&Arc<lightcraft_raster::scope::Waveform>> {
        self.waveform.as_ref()
    }
}

/// Settings that can change the rendered frame. Colour-only edits, including temporarily
/// hidden grading wheels, must not discard a decoded RAW's actual aspect ratio.
pub(crate) fn geometry_look(settings: &lightcraft_develop::DevelopSettings) -> u64 {
    let geometry = lightcraft_develop::DevelopSettings {
        crop: settings.crop,
        orientation: settings.orientation,
        geometry: settings.geometry.clone(),
        optics: settings.optics,
        disabled_sections: settings.disabled_sections.iter().filter(|s| matches!(s.as_str(), "geometry" | "optics")).cloned().collect(),
        ..Default::default()
    };
    geometry.hash64()
}

/// Pixels retained for software painting. Opaque thumbnails can omit their constant alpha channel.
pub enum RetainedPixels {
    Rgb(Box<[[u8; 3]]>),
    Shared(Arc<egui::ColorImage>),
}

impl RetainedPixels {
    fn new(slot: Slot, color: &Arc<egui::ColorImage>, host_mirrors_textures: bool) -> Self {
        if !host_mirrors_textures && matches!(slot, Slot::Thumb(_) | Slot::ThumbQuick(_)) && color.pixels.iter().all(egui::Color32::is_opaque) {
            Self::Rgb(color.pixels.iter().map(|p| [p.r(), p.g(), p.b()]).collect())
        } else {
            Self::Shared(color.clone())
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Rgb(pixels) => std::mem::size_of_val(pixels.as_ref()),
            Self::Shared(color) => std::mem::size_of_val(color.pixels.as_slice()),
        }
    }
}

pub struct Tex {
    /// Frame geometry and crop mode captured when these pixels were requested.
    pub look: Option<(u64, bool)>,
    pub key: u64,
    pub photo: PhotoId,
    pub tex: egui::TextureHandle,
    pub size: [usize; 2],
    pub histogram: Option<Histogram>,
    pub ms: f64,
    /// Set for stand-ins: where the image came from.
    pub quick: Option<QuickSource>,
    /// These pixels are a native-resolution photo render, not a stand-in or a reduced view.
    pub full_res: bool,
    /// One unchanged texel lets a sampler change avoid uploading the whole image.
    pub first_pixel: Option<egui::Color32>,
    /// CPU copy of the pixels (only with [`Renderer::keep_pixels`]; for headless screenshots).
    pub pixels: Option<RetainedPixels>,
    /// Showing a render that stayed on the GPU ([`ScreenTextures`]): drawn by this id instead of `tex`.
    pub native: Option<egui::TextureId>,
    /// A composed slide's photo: the size of the render the slide was laid out with
    /// ([`RenderResult::slide_photo`]).
    pub slide_photo: Option<[usize; 2]>,
}

impl Tex {
    /// Draw this slot from the GPU-resident texture `id` from now on. On the switch from pixels, the egui texture
    /// (never drawn while `native` is set) drops its full-size image for a 1 × 1 placeholder, so a view slot on the
    /// GPU path doesn't keep a second copy of the picture until it is released (review of PR #1065).
    fn show_native(&mut self, id: egui::TextureId) {
        if self.native.is_none() {
            self.tex.set(egui::ColorImage::filled([1, 1], egui::Color32::BLACK), egui::TextureOptions::LINEAR);
        }
        self.native = Some(id);
        self.pixels = None;
    }

    /// The texture to draw.
    pub fn id(&self) -> egui::TextureId {
        self.native.unwrap_or_else(|| egui::TextureHandle::id(&self.tex))
    }

    /// Restore the pixel image for software painting.
    pub fn cpu_image(&self) -> Option<Arc<egui::ColorImage>> {
        match self.pixels.as_ref()? {
            RetainedPixels::Rgb(pixels) => {
                let pixels = pixels.iter().map(|&[r, g, b]| egui::Color32::from_rgb(r, g, b)).collect();
                Some(Arc::new(egui::ColorImage::new(self.size, pixels)))
            }
            RetainedPixels::Shared(color) => Some(color.clone()),
        }
    }

    /// What the texture takes: four bytes a pixel, as [`Renderer::memory`] counts it.
    fn bytes(&self) -> usize {
        self.size[0].saturating_mul(self.size[1]).saturating_mul(4)
    }
}

/// Draws renders that stayed on the GPU ([`lightcraft_engine::media::ScreenFrame`]): the window's
/// renderer registers their textures. Installed by a host whose GPU renderer runs on the window's
/// device (the desktop app); without one, every render comes back as pixels.
pub trait ScreenTextures {
    /// Show `frame` under `id` (one this returned before, updated in place) or a new id, sampled
    /// with `options` (nearest magnification for a native-resolution photo zoomed past 100 %,
    /// #2643); `None` when it can't be shown. Called again with the same frame and id when only
    /// `options` changed (the zoom crossed 100 % while the render stays).
    fn show(
        &mut self,
        frame: &lightcraft_engine::media::ScreenFrame,
        id: Option<egui::TextureId>,
        options: egui::TextureOptions,
    ) -> Option<egui::TextureId>;
    /// Release `id` (and the texture it shows).
    fn free(&mut self, id: egui::TextureId);
    /// The pixels `frame` holds, read back from the GPU for a headless screenshot. `None` when
    /// they can't be read (a headless screenshot that draws the view then fails as incomplete).
    fn read(&self, frame: &lightcraft_engine::media::ScreenFrame) -> Option<egui::ColorImage> {
        let _ = frame;
        None
    }
}

/// Runs render jobs outside this thread's job pool (the browser build: Web Workers, each with its
/// own wasm instance). The [`Renderer`] keeps the queue (priorities, per-slot de-duplication) and
/// hands jobs over one at a time.
pub trait RenderOffload {
    /// Start `job` if an executor is free; otherwise give it back (`Some`: it stays queued).
    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob>;
    /// Finished jobs since the last call: (slot, result, run time in ms).
    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)>;
}

/// A job's result as the pool hands it back: the render and its texture pixels, converted on the
/// worker (`None` for prefetches and failures). A 10 MP zoom window's conversion took a few ms of
/// the UI thread on every slider step.
struct Finished {
    look: Option<(u64, bool)>,
    result: RenderResult,
    color: Option<Arc<egui::ColorImage>>,
    full_res: bool,
}

/// Sampling inputs travel with the job, including late drafts and offloaded renders.
struct PhotoSampling {
    settings: Arc<lightcraft_develop::DevelopSettings>,
    request: lightcraft_pipeline::RenderRequest,
    info: lightcraft_pipeline::SourceInfo,
    source: Option<(usize, usize, bool)>,
    photo: bool,
}

impl PhotoSampling {
    fn new(job: &RenderJob) -> Self {
        let source = match &job.source {
            lightcraft_engine::media::SourceRef::Loaded(s) => Some((s.image.width, s.image.height, s.from_proxy || s.reduced)),
            _ => None,
        };
        let info = match &job.source {
            lightcraft_engine::media::SourceRef::Loaded(s) => s.info_or(job.info.clone()),
            _ => job.info.clone(),
        };
        Self { settings: job.settings.clone(), request: job.request, info, source, photo: job.slide.is_none() && job.preview_cut.is_none() }
    }

    fn full_res(&self, r: &RenderResult) -> bool {
        if !self.photo || r.quick.is_some() {
            return false;
        }
        let source = r.loaded.as_ref();
        let Some((w, h, proxy)) = source.map(|s| (s.image.width, s.image.height, s.from_proxy || s.reduced)).or(self.source) else { return false };
        if proxy || w == 0 || h == 0 {
            return false;
        }
        let info = source.map_or_else(|| self.info.clone(), |s| s.info_or(self.info.clone()));
        // A small original can fit in Thumb or Preview without losing any pixels. The cache
        // level alone is not proof of reduction; require its known native size at those levels.
        if info.native_long.is_some_and(|n| n > w.max(h)) || (r.level != lightcraft_engine::SourceLevel::Full && info.native_long != Some(w.max(h))) {
            return false;
        }
        let frame = lightcraft_pipeline::geometry::Frame::with_lens(w, h, &self.settings, self.request.apply_crop, info.lens.as_ref());
        let (fw, fh) = frame.fit(self.request.max_w, self.request.max_h);
        // Match the loupe's rounded long edge and aspect-derived short edge: rounding each
        // fractional crop side independently can differ from the requested render by a pixel.
        let [nw, nh] = crate::panels::detail::output_px(&frame);
        let native = crate::panels::detail::render_size(nw.max(nh), frame.aspect() as f32);
        let expected = self.request.window.map_or((fw, fh), |win| {
            let win = win.clamped(fw, fh);
            (win.w, win.h)
        });
        // a render that stayed on the GPU holds an empty image: its size is the frame's
        let size = r.frame.as_ref().map(|f| (f.width, f.height)).or_else(|| r.rendered.as_ref().ok().map(|x| (x.image.width, x.image.height)));
        (fw, fh) == native && r.rendered.is_ok() && size == Some(expected)
    }
}

/// How many job keys of a slot [`Renderer::want_preview_state`] remembers once their jobs are done; a job still
/// running or waiting is only forgotten past [`PREVIEW_ASKS_LIMIT`] keys.
const PREVIEW_ASKS_KEPT: usize = 256;

/// The most job keys of a slot [`Renderer::want_preview_state`] remembers, whatever their jobs are doing (a job
/// replaced while it waited never reports back).
const PREVIEW_ASKS_LIMIT: usize = 1024;

/// One job key a slot was asked for: whether it carried the Blending preview's saturated grading, and whether its
/// result has come back.
struct PreviewAsk {
    key: u64,
    saturated: bool,
    done: bool,
}

/// What one slot was asked for with the Blending preview: its recent job keys (oldest first), and whether the newest
/// ask has the saturated grading.
#[derive(Default)]
struct PreviewAsks {
    keys: std::collections::VecDeque<PreviewAsk>,
    saturated: bool,
}

/// Immutable identity captured when a request is submitted, not when its result is collected.
struct Requested {
    look: Option<(u64, bool)>,
    id: u64,
    source: Option<lightcraft_catalog::Source>,
}

struct Queued {
    slot: Slot,
    priority: u32,
    seq: u64,
    job: RenderJob,
}

/// The texture of a render: its pixels as egui wants them. Renders are opaque, so the common case
/// is a plain copy; only a pixel with alpha pays for premultiplying. (The generic conversion, on
/// the UI thread, was most of the time a 5 MP zoom window took to show.)
pub(crate) fn color_image(img: &lightcraft_raster::Rgba8) -> egui::ColorImage {
    let pixels = img
        .data
        .iter()
        .map(|p| if p[3] == 255 { egui::Color32::from_rgb(p[0], p[1], p[2]) } else { egui::Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]) })
        .collect();
    egui::ColorImage { size: [img.width, img.height], source_size: egui::vec2(img.width as f32, img.height as f32), pixels }
}

/// How far over the budget the open photo's window and before caches may run before they are cut.
const HARD_FACTOR: usize = 4;

/// Which stage caches to clear, in order, so that the rest fit `budget` bytes.
///
/// What nothing is looking at goes first, the cheapest to rebuild and least reused first (hover,
/// compare, second window, background work). The open photo's own views are what a slider drag
/// reuses on every tick, and a cache cleared every frame is rebuilt every frame (a drag on a
/// 2800 px canvas got 3.6x slower), so they stay — counted and reported — up to
/// [`HARD_FACTOR`] times the budget; past that (a runaway: 8:1 on a huge canvas, both sides of
/// Before/After) the before side's and the zoom window's go, the before side first. The
/// whole-frame view's cache is never named. Empty caches are never named.
pub(crate) fn stage_trim_order(sizes: &[(Slot, usize)], budget: usize) -> Vec<Slot> {
    let idle_rank = |s: Slot| match s {
        Slot::Hover => 0,
        Slot::Compare(_) | Slot::CompareRegion(_) => 2,
        Slot::Second | Slot::SecondTile(_) => 3,
        _ => 5,
    };
    let view_rank = |s: Slot| match s {
        Slot::RegionBefore => Some(0),
        Slot::Before => Some(1),
        Slot::Region => Some(2),
        _ => None,
    };
    let is_view = |s: Slot| matches!(s, Slot::Main) || view_rank(s).is_some();
    let mut held: usize = sizes.iter().map(|(_, b)| *b).fold(0, usize::saturating_add);
    let mut out = Vec::new();
    let mut idle: Vec<(Slot, usize)> = sizes.iter().copied().filter(|(s, b)| *b > 0 && !is_view(*s)).collect();
    idle.sort_by_key(|(s, _)| idle_rank(*s));
    for (slot, bytes) in idle {
        if held <= budget {
            break;
        }
        held = held.saturating_sub(bytes);
        out.push(slot);
    }
    let hard = budget.saturating_mul(HARD_FACTOR);
    let mut views: Vec<(Slot, usize, u8)> = sizes.iter().filter_map(|(s, b)| view_rank(*s).filter(|_| *b > 0).map(|r| (*s, *b, r))).collect();
    views.sort_by_key(|(_, _, r)| *r);
    for (slot, bytes, _) in views {
        if held <= hard {
            break;
        }
        held = held.saturating_sub(bytes);
        out.push(slot);
    }
    out
}

/// The share of the memory budget the per-view stage caches (the loupe's, the zoom window's, the
/// before / hover renders') may hold together before the idle ones are cleared (see
/// [`stage_trim_order`] for the open photo's own): they are the decoded-image sized buffers that the
/// engine's own caches do not count.
const STAGE_BUDGET_SHARE: usize = 4;

/// The share of the memory budget the thumbnail textures (the grid's and the filmstrip's) may hold
/// before the ones not on screen are dropped: with the stage caches' share, the part of the budget
/// that is the UI's own. A smaller budget keeps fewer pictures off screen, a larger one more.
const THUMB_BUDGET_SHARE: usize = 4;

/// How many failed grid thumbnails are remembered. A failure is remembered so the grid, which
/// asks every frame, doesn't send the same unreadable file back to the decoder; scrolling through
/// a whole library whose files can't be read (a drive that sleeps) would otherwise keep one
/// record, with its error text, for every photo passed. Past this many, the ones for photos
/// nothing shows go (the ones on screen count too, and stay).
const MAX_FAILED_THUMBS: usize = 1024;

/// How many thumbnail failures are logged as warnings in a row, and then how often one more may be.
const FAILURE_WARN_BURST: f64 = 20.0;
const FAILURE_WARN_INTERVAL_MS: f64 = 1000.0;

/// The share of the memory budget that finished import review thumbnails scrolled out of view may
/// hold, as [`STAGE_BUDGET_SHARE`] is the stage caches': an eighth, so 192 MiB (about fifty of the
/// largest, 1024 pixels, thousands of the smallest) at the default budget's 1.5 GiB cap, and 8 MiB
/// at the smallest budget (64 MiB). The pictures they are made from ([`run_import`]) may hold as much again.
const IMPORT_KEPT_SHARE: usize = 8;

/// Bytes of finished import review thumbnails scrolled out of view kept under a memory budget of
/// `budget` bytes ([`IMPORT_KEPT_SHARE`]).
pub fn import_kept_bytes(budget: usize) -> usize {
    budget / IMPORT_KEPT_SHARE
}

/// Priority of the import review's thumbnails in view.
pub const IMPORT_PRIORITY: u32 = 4;
/// Priority of those of the rows loaded ahead of the scrolling: below everything else the app renders.
pub const IMPORT_AHEAD_PRIORITY: u32 = 1;

/// How an import tile's file was last read.
struct ImportRead {
    /// The size it was read at.
    at: usize,
    /// Its picture's key in [`Renderer::import_pictures`].
    file: Hash128,
    /// The keys of its pictures of other sizes, which this one takes the place of.
    before: Vec<Hash128>,
    /// Whether the picture kept was made for that size, not only for a smaller tile: reading the file again gives no
    /// larger one.
    full: Arc<AtomicBool>,
}

/// The import thumbnail jobs that wait or run, shared with the workers: each is listed until its picture is ready or it
/// was dropped.
#[derive(Default)]
pub(crate) struct ImportJobs(std::sync::Mutex<ImportJobList>);

#[derive(Default)]
struct ImportJobList {
    /// The tiles in view.
    in_view: std::collections::HashSet<u32>,
    listed: HashMap<u64, ListedImport>,
}

struct ListedImport {
    tile: u32,
    /// Its review was closed: the tile of that number in the next one is another file's.
    closed: bool,
    /// Whether a worker has it.
    started: bool,
    /// Set while it runs as background work, until its tile is in view: setting it makes the work urgent
    /// ([`lightcraft_engine::memory::in_background_until`]).
    background: Option<Arc<AtomicBool>>,
}

impl ListedImport {
    fn is_in(&self, view: &std::collections::HashSet<u32>) -> bool {
        !self.closed && view.contains(&self.tile)
    }
}

impl ImportJobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, ImportJobList> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn list(self: &Arc<Self>, tile: u32) -> ImportJob {
        let id = lightcraft_preview::next_tick();
        self.lock().listed.insert(id, ListedImport { tile, closed: false, started: false, background: None });
        ImportJob(self.clone(), id)
    }

    /// The jobs whose tiles are not in `view`, those of a review closed since included.
    fn out_of(&self, view: &std::collections::HashSet<u32>) -> usize {
        self.lock().listed.values().filter(|job| !job.is_in(view)).count()
    }

    /// The tiles in view are these now. A job that runs as background work for one of them is urgent from now on: it may
    /// wait for memory at this moment. So is one of a closed review: the tile of its number can't load before it ends.
    pub(crate) fn show(&self, view: std::collections::HashSet<u32>) {
        let mut jobs = self.lock();
        for job in jobs.listed.values_mut().filter(|job| view.contains(&job.tile)) {
            if let Some(urgent) = job.background.take() {
                urgent.store(true, Ordering::Relaxed);
            }
        }
        jobs.in_view = view;
    }

    /// The review was closed: the next one can have the same tiles in view.
    pub(crate) fn close(&self) {
        self.lock().listed.values_mut().for_each(|job| job.closed = true);
    }
}

/// A job's entry in [`ImportJobs`].
pub(crate) struct ImportJob(Arc<ImportJobs>, u64);

impl ImportJob {
    /// Whether the job, about to run, is background work, which waits while others hold the memory: when its tile is out
    /// of view by now, and fewer than `most` jobs of such tiles run already. More than that
    /// were asked for while in view, and must not wait on the workers the tiles in view need. What is returned is set
    /// once the tile comes into view ([`ImportJobs::show`]).
    pub(crate) fn start_in_background(&self, most: usize) -> Option<Arc<AtomicBool>> {
        let mut jobs = self.0.lock();
        let ImportJobList { in_view, listed } = &mut *jobs;
        let room = listed.values().filter(|job| job.started && !job.is_in(in_view)).count() < most;
        let job = listed.get_mut(&self.1)?;
        job.started = true;
        job.background = (room && !job.is_in(in_view)).then(Arc::default);
        job.background.clone()
    }
}

impl Drop for ImportJob {
    fn drop(&mut self) {
        self.0.lock().listed.remove(&self.1);
    }
}

/// Make an import tile's picture at `edge` from the one `kept` under `file` when that is large enough, else from the
/// file, keeping what `job` made: the tile's other sizes then don't read the file again. Shrunk here rather than when
/// drawn, because textures have no smaller copies and would shimmer.
///
/// `first`, when there is one, renders only as large as this tile, which is quicker: it takes the place of `job`'s own
/// render while no picture is kept. Once the one kept is too small, `job`'s own makes it for all sizes, and `full` is set.
/// The camera JPEG is then not read again: it was asked for at the same size before, and found missing or too small. Should
/// the render fail, the picture kept stays.
fn run_import(
    mut job: QuickJob,
    first: Option<Box<RenderJob>>,
    kept: &Arc<PreviewCache>,
    generation: u64,
    file: Hash128,
    full: &AtomicBool,
    edge: usize,
) -> RenderResult {
    let least = job.minimum_embedded_edge.unwrap_or(0);
    let mut for_all_sizes = true;
    match kept.dims(file) {
        Some((w, h)) if w.max(h) >= least || full.load(Ordering::Relaxed) => job.cached.push((kept.clone(), file)),
        None if first.is_some() => {
            job.small = first;
            for_all_sizes = false;
        }
        Some(_) => {
            if let Some((_, loader, _)) = &mut job.embedded {
                let kept = kept.clone();
                *loader = Arc::new(move |_, _| kept.get_memory(file).map(Arc::unwrap_or_clone));
            }
        }
        None => {}
    }
    let mut result = kept.announced(|since| {
        let result = job.run();
        if let Ok(rendered) = &result.rendered
            && result.quick != Some(QuickSource::Cached)
        {
            kept.put_memory_since(since, generation, file, Arc::new(rendered.image.clone()));
            full.store(for_all_sizes, Ordering::Relaxed);
        }
        result
    });
    if let Ok(rendered) = &mut result.rendered
        && rendered.image.width.max(rendered.image.height) > edge
    {
        rendered.image = lightcraft_engine::media::fit_for_display(&rendered.image, edge, edge);
    }
    result
}

/// Variant thumbnails kept as textures (LRU), when nothing asks for more.
pub const VARIANT_TEXTURES: usize = 96;
/// The most a view can raise that to ([`Renderer::want_variants`]): a screenful of small faces is a few hundred pictures of
/// a few tens of kilobytes each.
pub const MAX_VARIANT_TEXTURES: usize = 800;
/// Priority of variant thumbnail jobs: below on-screen grid thumbnails and the loupe.
const VARIANT_PRIORITY: u32 = 6;
/// Native-resolution photo textures: shrinking blends, magnifying past 100 % shows each pixel as a block, so zooming in
/// shows what the file holds instead of a bilinear blur (#2643).
const PHOTO_TEXTURE: egui::TextureOptions = egui::TextureOptions { magnification: egui::TextureFilter::Nearest, ..egui::TextureOptions::LINEAR };

/// The camera-preview edge a loupe stand-in is made at (0: one that doesn't depend on the size).
fn quick_edge(job: &QuickJob) -> usize {
    job.embedded.as_ref().map_or(0, |e| e.2)
}

/// What [`WarnLimit::admit`] decides for one failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admit {
    /// Log it as a warning; `held_back` failures went unlogged since the last warning.
    Warn { held_back: u64 },
    /// Don't: the log already has its share.
    Held,
}

/// How many thumbnail failures reach the log as warnings (the grid asks for a thousand thumbnails a
/// second, so a folder whose files can't be read would write a line each). A burst of
/// [`FAILURE_WARN_BURST`] goes through, then one every [`FAILURE_WARN_INTERVAL_MS`]; the rest are
/// counted, and the next warning says how many (or, when the failures stop, a line of its own).
#[derive(Debug)]
struct WarnLimit {
    /// Warnings that may go out now: each takes one, and one more comes every interval.
    tokens: f64,
    /// When `tokens` was last topped up (monotonic milliseconds).
    at_ms: Option<f64>,
    /// Failures held back since the last warning.
    held_back: u64,
}

impl Default for WarnLimit {
    fn default() -> Self {
        WarnLimit { tokens: FAILURE_WARN_BURST, at_ms: None, held_back: 0 }
    }
}

impl WarnLimit {
    /// Whether a failure at `now_ms` (monotonic milliseconds) is logged. A time that doesn't go
    /// forward, or isn't a time, earns nothing.
    fn admit(&mut self, now_ms: f64) -> Admit {
        let now = if now_ms.is_finite() { now_ms } else { self.at_ms.unwrap_or(0.0) };
        let last = self.at_ms.unwrap_or(now);
        let now = now.max(last);
        self.at_ms = Some(now);
        self.tokens = (self.tokens + (now - last) / FAILURE_WARN_INTERVAL_MS).min(FAILURE_WARN_BURST);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Admit::Warn { held_back: std::mem::take(&mut self.held_back) }
        } else {
            self.held_back = self.held_back.saturating_add(1);
            Admit::Held
        }
    }

    /// The failures held back, once none has come for a whole interval: the next warning would
    /// have said how many, and when the failures have stopped none comes. Taken, so each is
    /// counted once. A time that isn't one says nothing.
    fn settle(&mut self, now_ms: f64) -> Option<u64> {
        let last = self.at_ms?;
        if self.held_back == 0 || !now_ms.is_finite() || now_ms - last < FAILURE_WARN_INTERVAL_MS {
            return None;
        }
        Some(std::mem::take(&mut self.held_back))
    }
}

pub struct Renderer {
    #[cfg(test)]
    pub(crate) thumb_jobs_built: usize,
    #[cfg(test)]
    pub(crate) import_jobs_built: usize,
    requests: HashMap<Slot, Requested>,
    /// Only jobs actually accepted by an offload: queued replacements retain identity in the job.
    offload_looks: HashMap<u64, ((u64, bool), PhotoSampling)>,
    #[cfg(test)]
    failure_messages: Vec<String>,
    /// The render decisions [`Self::decided`] logged.
    #[cfg(test)]
    decisions: Vec<String>,
    /// Request id of the pixels each interactive view (loupe, before, hover) shows: a draft that
    /// finishes after a newer request was made still replaces older pixels, so a long slider drag
    /// keeps updating the loupe instead of waiting for the drag to pause.
    shown_ids: HashMap<Slot, u64>,
    /// Requests made before this id belong to a library or preview cache that is gone.
    epoch: u64,
    preview_generation: Option<(std::sync::Weak<lightcraft_preview::PreviewCache>, u64)>,
    /// Last thumbnail inputs; weak identities do not retain photo histories or force deep clones.
    /// (photo, size bucket, job key, whether the request went through an embedded stand-in, and the
    /// priority of the caller that queued it — a stand-in's background render runs below that)
    thumb_inputs: HashMap<PhotoId, (std::sync::Weak<lightcraft_catalog::Photo>, usize, u64, bool, u32)>,
    /// The session's imported profiles as the thumbnail records above were last checked against
    /// ([`Self::follow_profiles`]): a profile's content changed since makes its photos' records stale.
    profiles_seen: Option<lightcraft_pipeline::imported::ImportedProfiles>,
    /// The same for the imported camera profiles: each one's fingerprint, by id.
    cameras_seen: HashMap<String, u64>,
    /// Photos whose grid thumbnail is the camera's embedded preview itself (no render behind it).
    embedded_thumbs: HashMap<PhotoId, (std::sync::Weak<lightcraft_catalog::Photo>, usize, u64)>,
    pool: JobPool<Slot, Finished>,
    /// The context the pool's workers wake (see [`Self::wake_pool_for`]).
    #[cfg(not(target_arch = "wasm32"))]
    woken: Option<egui::Context>,
    /// Jobs run elsewhere (see [`RenderOffload`]); `queue` holds the ones not started yet.
    offload: Option<Box<dyn RenderOffload>>,
    queue: Vec<Queued>,
    seq: u64,
    /// Slot → (key, priority) of the request in flight (queued or running).
    pending: HashMap<Slot, (u64, u32)>,
    pub textures: HashMap<Slot, Tex>,
    /// Each view owns its zoom; automatic Fit/Fill views default to linear.
    texture_zoom: HashMap<Slot, crate::state::Zoom>,
    /// The last [`Slot::HdrHistogram`] result: (photo, job key, histogram).
    pub live_hdr_histogram: Option<(PhotoId, u64, Histogram)>,
    /// For the slots that show the Blending preview ([`Slot::Main`], [`Slot::Region`], [`Slot::Scopes`], [`Slot::HdrHistogram`]):
    /// whether each recent job key was asked with its saturated grading, and whether the newest ask has it
    /// ([`Self::want_preview_state`]).
    preview_asks: HashMap<Slot, PreviewAsks>,
    /// Current curve diagnostic: photo, request key and unquantized input histogram.
    pub curve_histogram: Option<(PhotoId, u64, Histogram)>,
    /// The last [`Slot::Scopes`] result.
    pub scope_frame: Option<ScopeFrame>,
    /// The colour space and settings of each recent [`Slot::Scopes`] request, by job key (a finished frame
    /// is in the space it was asked for, which may no longer be the one wanted).
    scope_requests: Vec<(u64, lightcraft_engine::pipeline::OutputSpace, Arc<lightcraft_develop::DevelopSettings>)>,
    /// The last measurement of each scope (at most one per scope, of any frame, so a scope brought to the
    /// front shows its last plot while the new one is made), and the one being made on a worker thread
    /// ([`Renderer::advance_scope_measurement`]).
    pub scope_measurements: Vec<Arc<ScopeMeasurement>>,
    /// A running worker keeps its receiver even when its result key has been invalidated.
    scope_measuring: Option<(Option<u64>, std::sync::mpsc::Receiver<ScopeOutcome>)>,
    /// Per scope, the frame whose plot failed to measure (not tried again for that scope).
    scope_measure_failed: Vec<(crate::state::Scope, u64)>,
    /// The scopes whose plot was tried, the longest ago first: the order they take turns in.
    scope_turns: Vec<crate::state::Scope>,
    /// The frame whose Lab histogram failed to measure (not tried again).
    lab_measure_failed: Option<u64>,
    /// The scopes drawn now, so their frames are worth measuring (the pixel readout alone reads
    /// only the frame's pixels, and a scope behind a tab costs nothing); set every frame.
    pub measure_scopes: Vec<crate::state::Scope>,
    pub measure_lab: bool,
    pub scope_region: crate::state::ScopeRegion,
    /// Last diagnostic job, so idle frames do not clone and hash the full edit again.
    curve_input_request: Option<(u64, lightcraft_engine::pipeline::curve_input::CurveInput, RenderJob)>,
    pub last_main_ms: f64,
    /// Jobs finished since start (for inspect/perf).
    pub completed: u64,
    /// Finished jobs thrown away because a newer request for their slot had replaced them.
    pub discarded: u64,
    /// Photos given a grid thumbnail since start (a render replacing a stand-in isn't counted again):
    /// unlike [`Renderer::thumb_textures`] it never goes down when old thumbnails are evicted (for
    /// benchmarks).
    pub thumbs_made: u64,
    /// The photos [`Self::thumbs_made`] counted, by library (a hash of its folder) and id: a
    /// thumbnail made again after eviction, or after going to another library and back, is the
    /// same photo (photo ids are a library's own). Never cleared.
    thumbs_counted: std::collections::HashSet<(u64, PhotoId)>,
    /// Keep a CPU copy of every texture so the UI can be rasterized headlessly (set when the app
    /// is driven by the control channel).
    pub keep_pixels: bool,
    /// A software host keeps the full upload in its texture store. Share that allocation.
    pub(crate) host_mirrors_textures: bool,
    /// Per-view intermediate results (loupe and "before"), so slider drags redo only what changed.
    stages: HashMap<Slot, Arc<StageCache>>,
    /// Slot → key of the last quick job requested for it (each is tried once).
    quick_tried: HashMap<Slot, u64>,
    /// The tick of the last [`Self::retry_online_only`]: an online-only answer to a request made before it is stale
    /// (a build of previews or the loupe's download may have finished meanwhile) and is asked again, not remembered.
    online_only_retried_at: u64,
    /// Per photo, the tick of the last [`Self::retry_online_only`] for it, set even when no failure was recorded yet:
    /// a quick thumbnail's online-only answer still in flight when the photo opened is as stale as a remembered one.
    online_only_opened_at: HashMap<PhotoId, u64>,
    /// The camera-preview edge each loupe stand-in ([`Slot::Preview`], [`Slot::QuickAhead`]) was
    /// asked for (0: one that doesn't depend on the size): a stand-in made ahead for a smaller loupe
    /// isn't taken over by a larger one.
    quick_edge: HashMap<Slot, usize>,
    /// Jobs that failed (unreadable or missing file…), by slot and job key, with the error and
    /// the photo: not requested again until the key changes (an edit, another size) — the grid
    /// asks every frame.
    failed: HashMap<Slot, (u64, String, u64, PhotoId)>,
    /// Whether the thumbnail failures logged as warnings keep to their limit, see [`WarnLimit`].
    thumb_warnings: WarnLimit,
    /// The photos a thumbnail was asked for in this frame, and in the one before: the trim keeps
    /// them whoever asked, see [`Self::evict_thumbs`]. A frame is one that was drawn, see
    /// [`Self::frame_drawn`].
    thumbs_asked: std::collections::HashSet<PhotoId>,
    thumbs_asked_last: std::collections::HashSet<PhotoId>,
    /// The catalog revision seen at the last poll: a failure is retried once the catalog changes
    /// its photo (a relinked or re-imported file), see [`Self::follow_catalog`].
    catalog_rev: u64,
    /// The availability's `gone_generation` seen at the last poll: a file found gone or back.
    files_generation: u64,
    /// The failed photos whose files were known missing: when such a file is found back, its
    /// failures are dropped, see [`Self::follow_catalog`].
    missing_failed: std::collections::HashSet<PhotoId>,
    /// Photo → (the photo as it failed, the thumbnail buckets that failed for it since its failure first stood): see [`Self::thumb_failed_as_is`].
    thumb_failed_at: HashMap<PhotoId, (std::sync::Weak<lightcraft_catalog::Photo>, Vec<usize>)>,
    /// Prefetch slot → last key and photo submitted (each runs once).
    prefetched: HashMap<Slot, (u64, PhotoId)>,
    /// Thumbnail requests owned solely by loupe look-ahead, keyed by slot and request id.
    ahead_thumbnails: HashMap<Slot, u64>,
    /// Stand-ins asked for with permission to fall back to developing the original.
    ahead_fallback: std::collections::HashSet<Slot>,
    /// The working memory the look-ahead estimated for the job it asked for in a slot: a stand-in
    /// ([`Slot::QuickAhead`]), a prepared-ahead decode ([`Slot::Prefetch`]) or a thumbnail.
    ahead_cost: HashMap<Slot, u64>,
    /// Thumbnail requests made without the render to fall back to: slot → request id.
    fallback_deferred: HashMap<Slot, u64>,
    /// Look-ahead jobs no longer wanted while their worker was still running: request id → estimated
    /// working memory, held until that worker's result arrives (see [`Self::ahead_orphaned`]).
    ahead_orphans: HashMap<u64, u64>,
    /// Variant key → frame it was last asked for (LRU of [`Slot::Variant`] textures).
    variant_used: HashMap<u64, u64>,
    /// How many variants the last frame's views showed at once (see [`Self::want_variants`]).
    variant_want: usize,
    /// Frames polled so far.
    frame: u64,
    /// Slideshow slides may be held ([`Self::release_slides`] has something to do).
    slides_live: bool,
    /// The [`Slot::SecondTile`] index each photo shown in the second window keeps while it stays.
    second_tiles: HashMap<PhotoId, usize>,
    /// Thumbnails on the other display stay visible when the main grid scrolls.
    pub(crate) second_grid: std::collections::HashSet<PhotoId>,
    /// Stage caches cleared to stay in budget or after a long idle period.
    stages_trimmed: u64,
    /// A budget other than the memory budget's share (tests).
    #[cfg(test)]
    pub(crate) stage_budget_override: Option<usize>,
    /// The import review's pictures at the size its largest tile needs ([`run_import`]), in memory only and within
    /// [`import_kept_bytes`]; emptied with the review (another card can have the same paths).
    pub(crate) import_pictures: Arc<PreviewCache>,
    /// How each import tile's file was last read ([`Self::import_preview`]).
    import_reads: HashMap<u32, ImportRead>,
    /// The import thumbnail jobs and the tiles in view: a job looks here as it starts, so one queued while its tile was
    /// elsewhere still takes its memory as foreground or background work by where the tile is by then.
    import_jobs: Arc<ImportJobs>,
    /// Bytes of scrolled-away import thumbnails kept other than [`import_kept_bytes`] (tests).
    #[cfg(test)]
    pub(crate) import_kept_override: Option<usize>,
    /// The monitor profile textures are made for (`app.displayProfile`; `None`: sRGB).
    display: Option<Arc<lightcraft_engine::display::Display>>,
    /// Start of the current idle period and its next trim.
    #[cfg(not(target_arch = "wasm32"))]
    idle: Option<(Instant, IdleTrim)>,
    /// Draws GPU-resident renders; with it, interactive drafts of views stay on the GPU.
    screen: Option<Box<dyn ScreenTextures>>,
    /// The texture id each view slot shows GPU-resident renders under (one per slot, reused).
    natives: HashMap<Slot, egui::TextureId>,
    /// The GPU-resident render each of those shows, kept with [`Self::keep_pixels`]: a headless
    /// screenshot reads it back ([`Self::cpu_textures_for`]) instead of finding no pixels (a white
    /// photo, review of PR #1065).
    native_frames: HashMap<Slot, lightcraft_engine::media::ScreenFrame>,
    /// The GPU-resident render each view slot shows and the sampling it was shown with, so a zoom
    /// that crosses 100 % re-registers it with the other sampler without a new render (#2643).
    native_sampling: HashMap<Slot, (lightcraft_engine::media::ScreenFrame, egui::TextureOptions)>,
}

/// How many [`Slot::QuickAhead`] stand-ins the loupe keeps ready.
pub const AHEAD_SLOTS: u8 = 6;

/// After this long without renders the GPU renderer's pool of recycled buffers is freed.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_TRIM: Duration = Duration::from_secs(3);

/// After this long without renders the per-view stage caches are also cleared.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_STAGE_TRIM: Duration = Duration::from_secs(60);

#[cfg(not(target_arch = "wasm32"))]
enum IdleTrim {
    Pool,
    Stages,
    Done,
}

/// How soon a finished render asks for a frame. Not zero: egui draws two frames for an immediate
/// request and one for a delayed one, and renders that finish together share a frame.
#[cfg(not(target_arch = "wasm32"))]
const RESULT_WAKE: std::time::Duration = std::time::Duration::from_millis(4);

/// While renders are pending, the longest the window sleeps without a wake. A safety net only.
const PENDING_FALLBACK: std::time::Duration = std::time::Duration::from_millis(250);

impl Slot {
    /// Only native photo-view renders expose original pixels. Thumbnails and stand-ins stay
    /// linear even when a small original fits their cache entry without losing any pixels.
    /// Fit and Fill also stay smooth: only explicit zoom past 100% exposes the pixel grid.
    fn texture_options(self, full_res: bool, zoom: crate::state::Zoom) -> egui::TextureOptions {
        if full_res
            && matches!(zoom, crate::state::Zoom::Percent(p) if p > 100.0)
            && matches!(
                self,
                Self::Main
                    | Self::Before
                    | Self::Region
                    | Self::RegionBefore
                    | Self::Hover
                    | Self::Compare(_)
                    | Self::CompareRegion(_)
                    | Self::Second
            )
        {
            PHOTO_TEXTURE
        } else {
            egui::TextureOptions::LINEAR
        }
    }

    /// An interactive view of the open photo: slider drags redo only the stages they feed, and a
    /// draft that finishes late still replaces older pixels.
    pub fn is_view(self) -> bool {
        matches!(self, Slot::Main | Slot::Region | Slot::RegionBefore | Slot::Before | Slot::Hover | Slot::HdrHistogram | Slot::Scopes)
    }
}

/// Render workers of an app built by this crate's own tests. Most of them build an app, several
/// run at once, and a test needs a render or two at a time, not the machine's six (issue #3067:
/// sixteen tests at once ran about 96 render threads on 16 cores). A test that needs more asks
/// for them with [`Renderer::with_worker_threads`].
#[cfg(test)]
pub(crate) const TEST_WORKERS: usize = 2;

/// Render workers an app starts with: the machine's job-pool size, at most six (none on wasm).
#[cfg(not(test))]
fn default_workers() -> usize {
    if cfg!(target_arch = "wasm32") { 0 } else { JobPool::<Slot, Finished>::default_threads().min(6) }
}

/// Render workers an app starts with in this crate's tests: [`TEST_WORKERS`].
#[cfg(test)]
fn default_workers() -> usize {
    TEST_WORKERS
}

impl Default for Renderer {
    fn default() -> Self {
        Self::with_worker_threads(default_workers())
    }
}

impl Renderer {
    /// Explicit worker count for hosts and bounded validation runs (one to six on native).
    /// Browser hosts continue to use inline jobs or their installed worker offload.
    pub fn with_worker_threads(threads: usize) -> Self {
        let threads = if cfg!(target_arch = "wasm32") { 0 } else { threads.clamp(1, 6) };
        Renderer {
            #[cfg(test)]
            thumb_jobs_built: 0,
            #[cfg(test)]
            import_jobs_built: 0,
            requests: HashMap::new(),
            offload_looks: HashMap::new(),
            #[cfg(test)]
            failure_messages: Vec::new(),
            #[cfg(test)]
            decisions: Vec::new(),
            shown_ids: HashMap::new(),
            epoch: 0,
            preview_generation: None,
            pool: JobPool::new(threads),
            #[cfg(not(target_arch = "wasm32"))]
            woken: None,
            thumb_inputs: HashMap::new(),
            profiles_seen: None,
            cameras_seen: HashMap::new(),
            embedded_thumbs: HashMap::new(),
            offload: None,
            queue: Vec::new(),
            seq: 0,
            pending: HashMap::new(),
            textures: HashMap::new(),
            texture_zoom: HashMap::new(),
            live_hdr_histogram: None,
            preview_asks: HashMap::new(),
            curve_histogram: None,
            scope_frame: None,
            scope_requests: Vec::new(),
            scope_measurements: Vec::new(),
            scope_measuring: None,
            scope_measure_failed: Vec::new(),
            scope_turns: Vec::new(),
            lab_measure_failed: None,
            measure_scopes: Vec::new(),
            measure_lab: false,
            scope_region: crate::state::ScopeRegion::default(),
            curve_input_request: None,
            last_main_ms: 0.0,
            completed: 0,
            discarded: 0,
            thumbs_made: 0,
            thumbs_counted: Default::default(),
            keep_pixels: false,
            host_mirrors_textures: false,
            stages: HashMap::new(),
            quick_tried: HashMap::new(),
            online_only_retried_at: 0,
            online_only_opened_at: HashMap::new(),
            quick_edge: HashMap::new(),
            failed: HashMap::new(),
            thumb_warnings: WarnLimit::default(),
            thumbs_asked: Default::default(),
            thumbs_asked_last: Default::default(),
            catalog_rev: 0,
            files_generation: 0,
            missing_failed: std::collections::HashSet::new(),
            thumb_failed_at: HashMap::new(),
            prefetched: HashMap::new(),
            ahead_thumbnails: HashMap::new(),
            ahead_fallback: std::collections::HashSet::new(),
            ahead_cost: HashMap::new(),
            fallback_deferred: HashMap::new(),
            ahead_orphans: HashMap::new(),
            variant_used: HashMap::new(),
            variant_want: 0,
            frame: 0,
            slides_live: false,
            second_tiles: HashMap::new(),
            second_grid: Default::default(),
            stages_trimmed: 0,
            #[cfg(test)]
            stage_budget_override: None,
            import_pictures: Arc::new(PreviewCache::memory(import_kept_bytes(lightcraft_engine::memory::budget()))),
            import_reads: HashMap::new(),
            import_jobs: Default::default(),
            #[cfg(test)]
            import_kept_override: None,
            display: None,
            #[cfg(not(target_arch = "wasm32"))]
            idle: None,
            screen: None,
            natives: HashMap::new(),
            native_frames: HashMap::new(),
            native_sampling: HashMap::new(),
        }
    }
}

impl Renderer {
    /// The same choice drives uploads, retained samplers and software copies.
    fn texture_options(&self, slot: Slot, full_res: bool) -> egui::TextureOptions {
        slot.texture_options(full_res, self.texture_zoom.get(&slot).copied().unwrap_or_default())
    }

    /// Automatic Fit views can borrow Main while their own render is pending, but must not
    /// enlarge its explicit-zoom nearest sampler. Shrinking it is still linear and safe.
    pub fn main_for_fit(&self, photo: PhotoId, physical_bounds: [f32; 2]) -> Option<&Tex> {
        self.textures.get(&Slot::Main).filter(|t| {
            t.photo == photo
                && (self.texture_options(Slot::Main, t.full_res) == egui::TextureOptions::LINEAR
                    || physical_bounds[0] <= t.size[0] as f32
                    || physical_bounds[1] <= t.size[1] as f32)
        })
    }

    /// Refresh a view's sampler even while navigation keeps its existing render (SizeHold).
    /// egui has no sampler-only delta. Rewriting one unchanged texel updates its sampler
    /// without retaining or re-uploading a potentially large CPU image.
    pub fn set_texture_zoom(&mut self, slot: Slot, zoom: crate::state::Zoom) {
        let old = self.texture_zoom.insert(slot, zoom).unwrap_or_default();
        if let Some(t) = self.textures.get_mut(&slot) {
            let options = slot.texture_options(t.full_res, zoom);
            if options == slot.texture_options(t.full_res, old) {
                return;
            }
            if let Some(id) = t.native {
                // drawn from the GPU: the host registers the same texture with the other sampler
                if let (Some((frame, shown)), Some(screen)) = (self.native_sampling.get_mut(&slot), self.screen.as_mut())
                    && *shown != options
                    && screen.show(frame, Some(id), options).is_some()
                {
                    *shown = options;
                }
            } else if let Some(pixel) = t.first_pixel {
                t.tex.set_partial([0, 0], egui::ColorImage::filled([1, 1], pixel), options);
            }
        }
    }

    /// Would asking for this thumbnail again (at `priority`) change nothing?
    pub fn thumb_current(&self, photo: &Arc<lightcraft_catalog::Photo>, bucket: usize, priority: u32) -> bool {
        let Some(&(ref old, size, key, quick, _)) = self.thumb_inputs.get(&photo.id) else { return false };
        if old.as_ptr() != Arc::as_ptr(photo) {
            return false;
        }
        if self.thumb_failed_as_is(photo, bucket) {
            return true;
        }
        let slot = Slot::Thumb(photo.id);
        if size > bucket {
            // A larger thumbnail that has already arrived for this photo and settings serves a
            // smaller cell too (cells at different sizes share one photo). Asking for the smaller
            // bucket would replace the larger picture, and the larger cell would then ask for its
            // bucket back on the next frame: two print cells would alternate renders forever.
            // The photo identity above is the renderer's `Weak<Photo>`: `Catalog` edits through
            // `Arc::make_mut`, which (per std) moves the value to a new allocation whenever a
            // `Weak` exists, even with one strong reference. An edit therefore breaks this match,
            // and the key keeps an older picture of the same allocation from being reused. A
            // larger request still renders once (below), and while it is in flight
            // [`Self::thumb_pending_other_bucket`] holds the smaller callers.
            return self.textures.get(&slot).is_some_and(|t| t.key == key);
        }
        if size != bucket {
            return false;
        }
        if quick && !self.textures.contains_key(&slot) {
            // Stand-in path (`grid::request_thumb`): the embedded preview is still on its way, or
            // the real thumbnail is requested at the background priority whatever the caller's.
            let quick_slot = Slot::ThumbQuick(photo.id);
            if let Some(&(k, p)) = self.pending.get(&quick_slot)
                && k == key
            {
                return p == priority.saturating_add(1) || !self.is_queued(quick_slot);
            }
            return !self.request_needed(slot, key, crate::panels::grid::BACKGROUND_THUMB_PRIORITY);
        }
        !self.request_needed(slot, key, priority)
    }

    /// Whether this photo's thumbnail failed and nothing has changed since, so asking at `bucket`
    /// would fail too: the same photo (an edit makes another `Arc<Photo>`), no library change that
    /// retries it ([`Self::follow_catalog`]). A request in flight at another bucket doesn't change
    /// that: Compare would otherwise replace the filmstrip's request with its own failed one every
    /// frame, so neither ever finished. Without this, two callers at
    /// different buckets (the grid and the filmstrip, the filmstrip and the loupe's look-ahead,
    /// Compare and the filmstrip) each took the other's remembered failure for a different job and
    /// asked again, replacing it: a missing file failed and was logged once a frame for as long as
    /// the app was open.
    ///
    /// A failure stands only for the buckets that failed: each other bucket is asked once, because
    /// a failure can depend on the size (a brush budget counted at the output size, a camera
    /// preview read at the edge asked for) and another size can still be in the thumbnail cache;
    /// once every bucket shown has failed, none is asked again. An online-only answer depends on
    /// which sizes were kept, so it stands only for its own bucket, as before. Library changes and
    /// a missing file found back drop the failures, and with them this record.
    pub fn thumb_failed_as_is(&self, photo: &Arc<lightcraft_catalog::Photo>, bucket: usize) -> bool {
        let id = photo.id;
        self.thumb_failure_stands(id)
            && self.thumb_failed_at.get(&id).is_some_and(|(old, buckets)| old.as_ptr() == Arc::as_ptr(photo) && buckets.contains(&bucket))
    }

    /// Whether a failure of this photo's thumbnail (not an online-only answer) is remembered for
    /// the current library.
    fn thumb_failure_stands(&self, id: PhotoId) -> bool {
        [Slot::Thumb(id), Slot::ThumbQuick(id)]
            .iter()
            .any(|slot| self.failed.get(slot).is_some_and(|f| f.3 == id && f.2 == self.catalog_rev && f.1 != lightcraft_engine::media::ONLINE_ONLY))
    }

    /// Record the bucket a thumbnail just failed at (before the failure is stored in `failed`).
    fn note_thumb_failure(&mut self, slot: Slot, key: u64, error: &str) {
        if error == lightcraft_engine::media::ONLINE_ONLY {
            return; // stands only for its own bucket, through the slot's failure
        }
        let (id, weak, bucket) = match slot {
            Slot::Thumb(id) => match self.thumb_inputs.get(&id) {
                Some((weak, bucket, k, _, _)) if *k == key => (id, weak.clone(), *bucket),
                _ => return,
            },
            // (only camera previews that are final are recorded here: another's failure lets the real render run)
            Slot::ThumbQuick(id) => match self.embedded_thumbs.get(&id) {
                Some((weak, bucket, k)) if *k == key => (id, weak.clone(), *bucket),
                _ => return,
            },
            _ => return,
        };
        let standing = self.thumb_failure_stands(id);
        if self.thumb_failed_at.len() >= MAX_FAILED_THUMBS && !self.thumb_failed_at.contains_key(&id) {
            self.thumb_failed_at.retain(|_, (p, _)| p.strong_count() > 0);
            if self.thumb_failed_at.len() >= MAX_FAILED_THUMBS
                && let Some(old) = self.thumb_failed_at.keys().next().copied()
            {
                self.thumb_failed_at.remove(&old);
            }
        }
        let entry = self.thumb_failed_at.entry(id).or_insert_with(|| (weak.clone(), Vec::new()));
        if !standing || !entry.0.ptr_eq(&weak) {
            *entry = (weak, Vec::new());
        }
        if !entry.1.contains(&bucket) {
            entry.1.push(bucket);
        }
    }

    /// Remember the inputs of the thumbnail just requested (`quick`: through a stand-in).
    /// Whether the camera's embedded preview *is* this photo's thumbnail: its quick render arrived
    /// (so `Slot::ThumbQuick` holds the picture) and no edit has moved the photo on to a settings
    /// hash of its own. The grid stops here instead of decoding the raw behind a thumbnail the
    /// embedded JPEG already covers — see `grid::skips_the_real_render`. A preview that arrived at
    /// a larger bucket and is still held is final for a smaller cell too, so print cells at
    /// different sizes do not replace it every frame.
    pub fn thumb_quick_is_final(&self, photo: &Arc<lightcraft_catalog::Photo>, bucket: usize, priority: u32) -> bool {
        let Some((old, size, key)) = self.embedded_thumbs.get(&photo.id) else { return false };
        if old.as_ptr() != Arc::as_ptr(photo) || *size < bucket {
            return false;
        }
        let slot = Slot::ThumbQuick(photo.id);
        if *size > bucket {
            // A larger preview serves a smaller cell only when its pixels are actually here for
            // the recorded key. The same-bucket failure memoization below says "no" after a failed
            // job, but a missing larger preview is not a final picture: the smaller cell must ask
            // for its own bucket rather than stay blank until the catalog revision changes.
            return self.textures.get(&slot).is_some_and(|t| t.key == *key);
        }
        // The requested bucket itself: keep the failure memoization (`failed`) unchanged.
        !self.request_needed(slot, *key, priority)
    }

    /// Whether this photo's embedded-preview thumbnail is pending at the requested priority, or
    /// already running. A queued priority change must reach the grid's stand-in request.
    pub fn thumb_quick_pending(&self, photo: &Arc<lightcraft_catalog::Photo>, bucket: usize, priority: u32) -> bool {
        let Some((old, size, key, quick, _)) = self.thumb_inputs.get(&photo.id) else { return false };
        let slot = Slot::ThumbQuick(photo.id);
        old.as_ptr() == Arc::as_ptr(photo)
            && *size == bucket
            && *quick
            && self.pending.contains_key(&slot)
            && !self.request_needed(slot, *key, priority.saturating_add(1))
    }

    /// Whether a request for this photo's thumbnail is already in flight at another bucket and a
    /// caller asking at `bucket` should leave it there. Several cells can show one photo at
    /// different sizes at once (a print page's cells), and replacing `Slot::Thumb(id)` from each of
    /// them every frame restarts the render, so none of them ever gets a picture.
    ///
    /// A caller with a higher priority than the one that queued the request takes it over once;
    /// from then on the original caller coalesces behind that higher priority instead of replacing
    /// it back. Equal priorities keep the request that is in flight (the print cells' case). This
    /// only chooses which pending bucket survives; after it completes, a larger bucket is reused by
    /// smaller callers ([`Self::thumb_current`]) rather than being replaced every frame.
    ///
    /// A full render queued behind a stand-in is submitted at [`crate::panels::grid::BACKGROUND_THUMB_PRIORITY`],
    /// deliberately below an on-screen caller. That is not the caller's priority, so the comparison
    /// uses the priority recorded with the inputs: comparing the background slot's own priority
    /// would let two buckets keep replacing each other's background render every frame.
    ///
    /// A photo that changed (another `Arc<Photo>`) or a texture for the recorded job key is not
    /// coalesced: its callers ask for their own bucket as before. A stale texture from before an
    /// edit does not count — it is still displayed while the replacement renders, and comparing
    /// the key (not presence) keeps coalescing across buckets in the meantime.
    pub fn thumb_pending_other_bucket(&self, photo: &Arc<lightcraft_catalog::Photo>, bucket: usize, priority: u32) -> bool {
        let Some(&(ref old, size, key, _, requested_priority)) = self.thumb_inputs.get(&photo.id) else { return false };
        if old.as_ptr() != Arc::as_ptr(photo) || size == bucket {
            return false;
        }
        if self.textures.get(&Slot::Thumb(photo.id)).is_some_and(|t| t.key == key) {
            return false;
        }
        // (the inputs must belong to the request still in flight, not to one that already ended)
        let in_flight = self.pending.get(&Slot::ThumbQuick(photo.id)).is_some_and(|p| p.0 == key)
            || self.pending.get(&Slot::Thumb(photo.id)).is_some_and(|p| p.0 == key);
        in_flight && requested_priority >= priority
    }

    /// Remember that the camera's embedded preview is this photo's final thumbnail, so the grid's
    /// per-frame requests stop at it (the quick render's key, which [`Self::thumb_quick_is_final`]
    /// compares against).
    pub fn remember_embedded_thumb(&mut self, photo: &Arc<lightcraft_catalog::Photo>, bucket: usize, key: u64, priority: u32) {
        let slot = Slot::Thumb(photo.id);
        if self.pending.get(&slot).is_some_and(|(pending_key, _)| *pending_key != key) {
            // An edit can still be rendering when Undo restores this embedded-final thumbnail.
            // Retire its full-render identity before it can replace the correct stand-in.
            self.pending.remove(&slot);
            self.requests.remove(&slot);
            self.pool.reprioritize(|s, p| if *s == slot { None } else { Some(p) });
            self.queue.retain(|q| q.slot != slot);
        }
        self.remember_thumb(photo, bucket, key, true, priority);
        self.embedded_thumbs.insert(photo.id, (Arc::downgrade(photo), bucket, key));
    }

    pub fn remember_thumb(&mut self, photo: &Arc<lightcraft_catalog::Photo>, bucket: usize, key: u64, quick: bool, priority: u32) {
        if self.thumb_inputs.len() >= 1024 && !self.thumb_inputs.contains_key(&photo.id) {
            self.thumb_inputs.retain(|_, (p, _, _, _, _)| p.strong_count() > 0);
            if self.thumb_inputs.len() >= 1024
                && let Some(id) = self.thumb_inputs.keys().next().copied()
            {
                self.thumb_inputs.remove(&id);
            }
        }
        self.thumb_inputs.insert(photo.id, (Arc::downgrade(photo), bucket, key, quick, priority));
    }

    /// Views that render straight into the display profile's primaries (wide gamut); everything
    /// else is rendered for sRGB and converted ([`lightcraft_engine::display::present`]).
    fn renders_for_display(slot: Slot) -> bool {
        matches!(
            slot,
            Slot::Main
                | Slot::Region
                | Slot::Before
                | Slot::RegionBefore
                | Slot::Hover
                | Slot::Compare(_)
                | Slot::CompareRegion(_)
                | Slot::Second
                | Slot::SecondTile(_)
                | Slot::Slide(_)
                | Slot::CurveHistogram
        )
    }

    /// `job` as [`Self::request`] would run it for `slot` (its key included): views render for
    /// the display profile in use.
    pub fn job_for(&self, slot: Slot, job: RenderJob) -> RenderJob {
        if !Self::renders_for_display(slot) {
            return job;
        }
        let job = job.with_display(self.display.clone());
        // a drag's drafts are only drawn: they may stay on the GPU when the window can show them
        if self.screen.is_some() && job.request.quality == lightcraft_pipeline::Quality::Draft { job.on_screen() } else { job }
    }

    /// Show GPU-resident renders through `screen` from now on (the desktop app, once its GPU
    /// renderer runs on the window's device).
    pub fn set_screen_textures(&mut self, screen: Box<dyn ScreenTextures>) {
        self.screen = Some(screen);
    }

    /// Whether GPU-resident renders can be shown.
    pub fn has_screen_textures(&self) -> bool {
        self.screen.is_some()
    }

    pub fn curve_input_job(&mut self, job: RenderJob, input: lightcraft_engine::pipeline::curve_input::CurveInput) -> RenderJob {
        if let Some((key, channel, prepared)) = &self.curve_input_request
            && *key == job.key
            && *channel == input
            && prepared.origin == job.origin
        {
            return prepared.clone();
        }
        let key = job.key;
        let prepared = job.with_curve_input(input);
        self.curve_input_request = Some((key, input, prepared.clone()));
        prepared
    }

    /// The display profile in use (id).
    pub fn display_id(&self) -> Option<u64> {
        self.display.as_ref().map(|d| d.id())
    }

    /// The display profile textures are made for (`None`: sRGB).
    pub fn display(&self) -> Option<&Arc<lightcraft_engine::display::Display>> {
        self.display.as_ref()
    }

    /// Show previews through `display` from now on (`app.displayProfile`): when it changes, every
    /// texture is made again for the new one.
    pub fn set_display(&mut self, display: Option<Arc<lightcraft_engine::display::Display>>) {
        if display.as_ref().map(|d| d.id()) != self.display_id() {
            self.forget_all();
        }
        self.display = display;
    }

    /// Run `job` and make its image ready for `display` (on the worker thread).
    fn run_for(job: impl FnOnce() -> RenderResult, display: &Option<Arc<lightcraft_engine::display::Display>>) -> Finished {
        let mut r = job();
        if let Some(d) = display {
            lightcraft_engine::display::present(&mut r, d);
        }
        let color = r.rendered.as_ref().ok().map(|x| Arc::new(color_image(&x.image)));
        Finished { look: None, result: r, color, full_res: false }
    }

    fn request_needed(&self, slot: Slot, key: u64, priority: u32) -> bool {
        // A matching old texture must not mask a different newer request (e.g. undo).
        if let Some(&(k, p)) = self.pending.get(&slot) {
            return k != key || (p != priority && self.is_queued(slot));
        }
        !((slot == Slot::CurveHistogram && self.curve_histogram.as_ref().is_some_and(|h| h.1 == key))
            || (slot == Slot::Scopes && self.scope_frame.as_ref().is_some_and(|f| f.key == key))
            || self.textures.get(&slot).is_some_and(|t| t.key == key)
            || self.failed.get(&slot).is_some_and(|f| f.0 == key && f.2 == self.catalog_rev))
    }
    /// Free a view slot's texture and stage cache (the view is no longer shown).
    pub fn release(&mut self, slot: Slot) {
        self.textures.remove(&slot);
        self.stages.remove(&slot);
        // and its GPU-resident texture, which can be window-sized (review of PR #1065)
        self.free_native(slot);
    }

    /// Let go of `slot`'s GPU-resident texture: its registration with the window, and the frame
    /// kept for headless screenshots.
    fn free_native(&mut self, slot: Slot) {
        self.native_frames.remove(&slot);
        self.native_sampling.remove(&slot);
        if let Some(id) = self.natives.remove(&slot)
            && let Some(screen) = self.screen.as_mut()
        {
            screen.free(id);
        }
    }

    /// Run jobs through `offload` from now on (instead of the job pool / inline).
    pub fn set_offload(&mut self, offload: Box<dyn RenderOffload>) {
        self.offload = Some(offload);
    }

    fn is_queued(&self, slot: Slot) -> bool {
        self.queue.iter().any(|q| q.slot == slot) || self.pool.is_queued(slot)
    }

    /// Is the slot's current texture (or pending request) already for `key`?
    /// Key of what `slot` shows or is rendering next (the pending request wins).
    pub fn wanted(&self, slot: Slot) -> Option<u64> {
        self.pending.get(&slot).map(|p| p.0).or_else(|| self.textures.get(&slot).map(|t| t.key))
    }

    pub fn is_current(&self, slot: Slot, key: u64) -> bool {
        self.wanted(slot) == Some(key)
    }

    /// Request a render for `slot` (no-op if already current or pending at the same priority).
    pub fn request(&mut self, slot: Slot, job: RenderJob, priority: u32) {
        if matches!(slot, Slot::Slide(_)) {
            self.slides_live = true;
        }
        let mut job = self.job_for(slot, job);
        if !self.request_needed(slot, job.key, priority) {
            return;
        }
        self.note_request(slot, job.key, priority, "requested", || render_subject(slot, job.photo, Some(&job.origin)));
        let superseded = self.supersede_ahead(slot);
        let displaced = self.pending.get(&slot).map(|p| p.0);
        self.pending.insert(slot, (job.key, priority));
        if slot == Slot::Scopes {
            self.scope_requests.retain(|(k, ..)| *k != job.key);
            self.scope_requests.push((job.key, job.request.space, job.settings.clone()));
            let extra = self.scope_requests.len().saturating_sub(16);
            self.scope_requests.drain(..extra);
        }
        job.request_id = lightcraft_preview::next_tick();
        self.requests.insert(
            slot,
            Requested { look: Some((geometry_look(&job.settings), job.request.apply_crop)), id: job.request_id, source: Some(job.origin.clone()) },
        );
        // (an offload keeps its own per-view stage caches; the flag tells it to)
        let job = if slot.is_view() || slot == Slot::CurveHistogram { job.with_stages(self.stages.entry(slot).or_default().clone()) } else { job };
        if self.offload.is_some() {
            let replaced = self.enqueue(slot, job, priority);
            self.settle_superseded(superseded, replaced);
            if replaced {
                self.preview_ask_never_runs(slot, displaced);
            }
            self.dispatch(); // an idle worker starts now rather than next frame
            return;
        }
        let key = job.key;
        let background = matches!(slot, Slot::Thumb(_) | Slot::ThumbQuick(_) | Slot::Prefetch(_));
        // (the scopes measure their own colour space's values: their render is never converted for the display)
        let display = if slot == Slot::Scopes { None } else { self.display.clone() };
        let replaced = self.pool.submit(
            slot,
            key,
            priority,
            Box::new(move || {
                let look = Some((geometry_look(&job.settings), job.request.apply_crop));
                let sampling = PhotoSampling::new(&job);
                let run = || if background { lightcraft_engine::memory::in_background(|| job.run()) } else { job.run() };
                let mut done = Self::run_for(run, &display);
                done.full_res = sampling.full_res(&done.result);
                Finished { look, ..done }
            }),
        );
        self.settle_superseded(superseded, replaced);
        if replaced {
            self.preview_ask_never_runs(slot, displaced);
        }
    }

    /// Prepare an import preview at its size bucket, retaining a sharper existing texture. The file is read once for
    /// tiles up to `largest` pixels ([`run_import`]); one that isn't a raw is read at the tile's size first, since decoding
    /// it larger takes longer, and at `largest` once a larger tile asks for it. Returns whether that takes a new job.
    pub fn import_preview(
        &mut self,
        session: &mut Session,
        candidate: &lightcraft_engine::import::ImportCandidate,
        index: u32,
        edge: usize,
        largest: usize,
        priority: u32,
    ) -> bool {
        let slot = Slot::Import(index);
        let edge = edge.clamp(64, 1024);
        if candidate.error.is_some() || self.textures.get(&slot).is_some_and(|tex| tex.size.into_iter().max().unwrap_or(0) >= edge) {
            return false;
        }
        let key = lightcraft_engine::import::candidate_thumb_key(candidate, edge);
        // (a source smaller than the bucket gives a smaller texture: it is still the one this bucket makes,
        // also once its memo went with the tile scrolled away)
        if self.quick_tried.get(&slot) == Some(&key) || self.textures.get(&slot).is_some_and(|tex| tex.key == key) {
            return false;
        }
        #[cfg(test)]
        {
            self.import_jobs_built += 1;
        }
        let largest = largest.max(edge);
        let last = self.import_reads.get(&index);
        let read_at = match last {
            _ if candidate.kind == lightcraft_catalog::MediaKind::Raw => largest,
            None => edge,
            Some(last) if last.at >= edge => last.at,
            Some(_) => largest,
        };
        let file = Hasher128::new().str(&candidate.path).u64(candidate.file_size).u64(read_at as u64).finish();
        let mut before = last.map_or_else(Vec::new, |last| last.before.iter().copied().chain([last.file]).collect());
        before.retain(|other| *other != file);
        let full = last.filter(|last| last.file == file).map(|last| last.full.clone()).unwrap_or_default();
        self.import_reads.insert(index, ImportRead { at: read_at, file, before: before.clone(), full: full.clone() });
        let Some(mut job) = session.candidate_thumb_job(candidate, read_at, u64::from(index)) else { return false };
        job.key = key;
        // a camera JPEG that covers this tile is enough. Without one the raw is decoded, which takes long, at the size
        // this tile needs; the first larger tile it is too small for decodes it once more, for all sizes ([`run_import`])
        job.minimum_embedded_edge = job.minimum_embedded_edge.map(|least| least.min(edge));
        let first = if candidate.kind == lightcraft_catalog::MediaKind::Raw && read_at > edge && job.minimum_embedded_edge.is_some() {
            session.candidate_thumb_job(candidate, edge, u64::from(index)).and_then(|at_edge| at_edge.small)
        } else {
            None
        };
        let (kept, generation) = (self.import_pictures.clone(), self.import_pictures.generation());
        let (listed, most) = (Arc::new(self.import_jobs.list(index)), self.most_imports_ahead());
        self.request_quick_with(slot, job, priority, listed.clone(), move |job| {
            for other in before {
                kept.forget_memory_at(generation, other);
            }
            let run = || run_import(job, first, &kept, generation, file, &full, edge);
            match listed.start_in_background(most) {
                Some(urgent) => lightcraft_engine::memory::in_background_until(&urgent, run),
                None => run(),
            }
        });
        true
    }

    /// How many import thumbnails out of view are worked on at a time: at most half the workers are given such ones, so
    /// that the others stay free for what is in view. A single worker does them too, once nothing in view waits: one it
    /// has begun is finished first when the view moves elsewhere.
    fn most_imports_ahead(&self) -> usize {
        (self.pool.threads() / 2).max(1)
    }

    /// The import tiles in view are these now. Returns how many thumbnails of tiles out of view may be asked for besides
    /// ([`Self::most_imports_ahead`]). Those that wait are taken back when there are too many (they were asked for while
    /// in view), before the workers go by the new view.
    pub fn show_imports(&mut self, in_view: &[u32]) -> usize {
        let view: std::collections::HashSet<u32> = in_view.iter().copied().collect();
        let most = self.most_imports_ahead();
        if self.import_jobs.out_of(&view) > most {
            let dropped = self.pool.reprioritize(|s, p| match s {
                Slot::Import(i) if !view.contains(i) => None,
                _ => Some(p),
            });
            for slot in dropped {
                self.pending.remove(&slot);
                self.requests.remove(&slot);
                self.quick_tried.remove(&slot);
            }
        }
        let ahead = self.import_jobs.out_of(&view);
        self.import_jobs.show(view);
        most.saturating_sub(ahead)
    }

    /// Request a stand-in for `slot` (once per job key). The loupe's [`Slot::Preview`] takes over
    /// a stand-in already made ahead for the same photo ([`Slot::QuickAhead`]) instead of making it
    /// again: shown in this frame when it is ready, or as soon as that job finishes.
    pub fn request_quick(&mut self, slot: Slot, job: QuickJob, priority: u32) {
        self.request_quick_with(slot, job, priority, (), QuickJob::run);
    }

    /// [`Self::request_quick`], the job run by `run_job`. `held` is dropped once the picture is ready to show, or with
    /// the job when that never runs.
    fn request_quick_with(
        &mut self,
        slot: Slot,
        mut job: QuickJob,
        priority: u32,
        held: impl Send + 'static,
        run_job: impl FnOnce(QuickJob) -> RenderResult + Send + 'static,
    ) {
        if self.quick_tried.get(&slot) == Some(&job.key) {
            if self.pending.get(&slot).is_some_and(|p| p.0 == job.key && p.1 != priority) {
                // Scrolling changes a stand-in's priority too. Keep the original closure and
                // request identity; running or completed work must never be started again.
                let mut queued = false;
                self.pool.reprioritize(|s, p| {
                    if *s == slot {
                        queued = true;
                        Some(priority)
                    } else {
                        Some(p)
                    }
                });
                if queued && let Some(p) = self.pending.get_mut(&slot) {
                    p.1 = priority;
                    if logs_decisions() {
                        let source = self.requests.get(&slot).and_then(|r| r.source.as_ref());
                        let line = format!("{}: still waiting, moved to priority {priority}", render_subject(slot, job.photo, source));
                        self.decided(|| line);
                    }
                }
            }
            return;
        }
        self.quick_tried.insert(slot, job.key);
        if matches!(slot, Slot::QuickAhead(_)) {
            if job.small.is_some() {
                self.ahead_fallback.insert(slot);
            } else {
                self.ahead_fallback.remove(&slot);
            }
        }
        if matches!(slot, Slot::Preview | Slot::QuickAhead(_)) {
            self.quick_edge.insert(slot, quick_edge(&job));
        }
        if slot == Slot::Preview && self.take_ahead(job.photo, job.key, quick_edge(&job)) {
            self.pending.remove(&slot);
            self.requests.remove(&slot);
            return;
        }
        let source = job
            .small
            .as_ref()
            .map(|job| job.origin.clone())
            .or_else(|| job.embedded.as_ref().map(|(path, _, _)| lightcraft_catalog::Source::File { path: path.clone() }));
        self.note_request(slot, job.key, priority, "stand-in requested", || render_subject(slot, job.photo, source.as_ref()));
        let superseded = self.supersede_ahead(slot);
        self.pending.insert(slot, (job.key, priority));
        job.request_id = lightcraft_preview::next_tick();
        self.requests.insert(
            slot,
            Requested { look: job.small.as_ref().map(|j| (geometry_look(&j.settings), j.request.apply_crop)), id: job.request_id, source },
        );
        let key = job.key;
        let display = self.display.clone();
        let background = matches!(slot, Slot::QuickAhead(_));
        let replaced = self.pool.submit(
            slot,
            key,
            priority,
            Box::new(move || {
                let _held = held;
                let run = || if background { lightcraft_engine::memory::in_background(|| run_job(job)) } else { run_job(job) };
                Self::run_for(run, &display)
            }),
        );
        self.settle_superseded(superseded, replaced);
    }

    /// With a new request about to replace the one in `slot`: when the look-ahead holds an estimate for
    /// the old one, that request and estimate (see [`Self::settle_superseded`]). Whoever asks (a
    /// view that takes over a request in flight, or the look-ahead itself), the old job's memory is
    /// not forgotten with its slot's entry.
    fn supersede_ahead(&mut self, slot: Slot) -> Option<(u64, u64)> {
        let cost = self.ahead_cost.remove(&slot)?;
        let old = self.requests.get(&slot)?.id;
        self.pending.contains_key(&slot).then_some((old, cost))
    }

    /// The new request has been queued: `replaced` says it took the place of a job that still waited
    /// (which never runs). Otherwise the old job has started, and goes on holding its memory, counted by
    /// [`Self::ahead_orphaned`] until its worker is done (decided by the queue, not by an earlier look:
    /// a worker can take the job in between).
    fn settle_superseded(&mut self, superseded: Option<(u64, u64)>, replaced: bool) {
        if let Some((request, cost)) = superseded
            && !replaced
        {
            self.ahead_orphans.insert(request, cost);
        }
    }

    /// Whether the stand-in asked for in `slot` is at least `edge` pixels (see `quick_edge`).
    fn ahead_covers(&self, slot: Slot, edge: usize) -> bool {
        self.quick_edge.get(&slot).copied().unwrap_or(0) >= edge
    }

    /// Move a [`Slot::QuickAhead`] texture of `photo` made for `key`, at least `edge` pixels, into
    /// [`Slot::Preview`].
    fn take_ahead(&mut self, photo: PhotoId, key: u64, edge: usize) -> bool {
        let Some(slot) = self
            .textures
            .iter()
            .find(|(s, t)| matches!(s, Slot::QuickAhead(_)) && t.photo == photo && t.key == key && self.ahead_covers(**s, edge))
            .map(|(s, _)| *s)
        else {
            return false;
        };
        let Some(tex) = self.textures.remove(&slot) else { return false };
        self.quick_tried.remove(&slot);
        self.textures.insert(Slot::Preview, tex);
        true
    }

    /// Make the loupe's stand-ins for the photos it is likely to be stepped to next (see
    /// [`Slot::QuickAhead`]), most likely first: `jobs[0]` gets `priority`, each next one less.
    /// A slot keeps a photo for as long as the photo stays wanted (made or being made, it is not
    /// made again when the user steps and the photos shift places); slots holding photos not
    /// wanted any more are freed for the new ones, and their queued jobs dropped. A job already
    /// running keeps its estimated memory (`jobs` carry it) counted in [`Self::ahead_orphaned`]
    /// until its worker is done, so the caller doesn't plan new work over it.
    ///
    /// This is [`Self::settle_ahead`] and then [`Self::submit_ahead`]; a caller that plans with the
    /// memory the first leaves held calls them apart.
    pub fn look_ahead(&mut self, jobs: Vec<(QuickJob, u64)>, priority: u32) {
        self.settle_ahead(&jobs);
        self.submit_ahead(jobs, priority);
    }

    /// The first half of [`Self::look_ahead`]: free the slots whose stand-ins `jobs` don't want
    /// (queued jobs dropped, running ones counted by [`Self::ahead_orphaned`]) and submit nothing.
    /// Returns the memory that stand-ins kept (or awaited by the loupe) still hold beyond what `jobs`
    /// charge for them: a running job keeps what its larger loupe size asked for.
    pub fn settle_ahead(&mut self, jobs: &[(QuickJob, u64)]) -> u64 {
        let slots: Vec<Slot> = (0..AHEAD_SLOTS).map(Slot::QuickAhead).collect();
        let held = |r: &Self, s: Slot| r.textures.get(&s).map(|t| t.key).or_else(|| r.quick_tried.get(&s).copied());
        // (a stand-in asked for at a smaller loupe size isn't kept for a larger one)
        let wanted: HashMap<u64, _> = jobs.iter().map(|(j, cost)| (j.key, (quick_edge(j), j.small.is_some(), *cost))).collect();
        let mut excess = 0u64;
        for &s in &slots {
            let key = held(self, s);
            let obsolete = key.is_none_or(|k| wanted.get(&k).is_none_or(|&(edge, ..)| !self.ahead_covers(s, edge)));
            let fallback_changed = !self.textures.contains_key(&s)
                && key.and_then(|k| wanted.get(&k)).is_some_and(|&(_, fallback, _)| fallback != self.ahead_fallback.contains(&s));
            if !obsolete
                && !fallback_changed
                && self.pending.contains_key(&s)
                && let (Some(&(.., charged)), Some(&running)) = (key.and_then(|k| wanted.get(&k)), self.ahead_cost.get(&s))
            {
                excess = excess.saturating_add(running.saturating_sub(charged));
            }
            if obsolete || fallback_changed {
                self.textures.remove(&s);
                // a job already running: its result is thrown away when it arrives (not left as a
                // hidden stand-in), unless the loupe is waiting for just that one (a step to the
                // photo): then the slot stays reserved for it until it arrives
                let preview_edge = self.quick_edge.get(&Slot::Preview).copied().unwrap_or(0);
                let loupe_waits =
                    key.is_some_and(|k| self.pending.get(&Slot::Preview).is_some_and(|p| p.0 == k)) && self.ahead_covers(s, preview_edge);
                if !self.drop_queued(s) && loupe_waits {
                    // (kept for the loupe: all of what it holds is spent, though the plan has no charge for it)
                    excess = excess.saturating_add(self.ahead_cost.get(&s).copied().unwrap_or(0));
                    continue;
                }
                self.orphan_ahead(s);
                self.quick_tried.remove(&s);
                self.pending.remove(&s);
                self.requests.remove(&s);
            }
        }
        excess
    }

    /// The second half of [`Self::look_ahead`]: ask for the stand-ins of `jobs` that no slot holds, in
    /// the free slots, and move the ones kept to their new place in the order.
    pub fn submit_ahead(&mut self, jobs: Vec<(QuickJob, u64)>, priority: u32) {
        let slots: Vec<Slot> = (0..AHEAD_SLOTS).map(Slot::QuickAhead).collect();
        let held = |r: &Self, s: Slot| r.textures.get(&s).map(|t| t.key).or_else(|| r.quick_tried.get(&s).copied());
        let have: HashMap<u64, Slot> = slots.iter().filter_map(|&s| held(self, s).map(|k| (k, s))).collect();
        let free: Vec<Slot> = slots.iter().copied().filter(|&s| held(self, s).is_none() && !self.pending.contains_key(&s)).collect();
        let mut free = free.into_iter();
        for (rank, (job, cost)) in jobs.into_iter().enumerate() {
            let priority = priority.saturating_sub(rank as u32);
            if let Some(&s) = have.get(&job.key) {
                // kept: a job still queued moves to its new place in the order
                if self.quick_tried.get(&s) == Some(&job.key) {
                    self.request_quick(s, job, priority);
                }
                continue;
            }
            let Some(slot) = free.next() else { break };
            self.request_quick(slot, job, priority);
            self.ahead_cost.insert(slot, cost);
        }
    }

    /// Whether the result of request `id` in `slot` is of a thumbnail asked for without the render to
    /// fall back to (see [`Self::note_deferred_fallback`]); that note is spent.
    fn take_deferred_fallback(&mut self, slot: Slot, id: u64) -> bool {
        let deferred = self.fallback_deferred.get(&slot) == Some(&id);
        if deferred {
            self.fallback_deferred.remove(&slot);
        }
        deferred
    }

    /// The camera preview of a thumbnail asked for without its fallback couldn't be read: no failure
    /// stands, so a view that shows the photo asks again, with the render.
    fn leave_unreadable_preview(&mut self, slot: Slot, photo: PhotoId, source: Option<&lightcraft_catalog::Source>) {
        self.decided(|| format!("{}: camera preview unreadable; the render was left to the grid", render_subject(slot, photo, source)));
        self.quick_tried.remove(&slot);
    }

    /// The id of the request in `slot` (queued, running), if any.
    pub(crate) fn request_id(&self, slot: Slot) -> Option<u64> {
        self.requests.get(&slot).map(|r| r.id)
    }

    /// The request just made in `slot` (when it is not the one `before` it) leaves out the render to
    /// fall back to; its failure is then no failure of the photo's thumbnail (see `collect`).
    pub(crate) fn note_deferred_fallback(&mut self, slot: Slot, before: Option<u64>) {
        // (a request cancelled, replaced or reset never completes: its note goes with it)
        let requests = &self.requests;
        self.fallback_deferred.retain(|s, id| requests.get(s).is_some_and(|r| r.id == *id));
        if let Some(id) = self.request_id(slot).filter(|id| Some(*id) != before) {
            self.fallback_deferred.insert(slot, id);
        }
    }

    /// Note the working memory (bytes) the look-ahead estimated for the job just asked for in `slot`
    /// (a stand-in, a prepared-ahead decode or a look-ahead thumbnail), for [`Self::ahead_orphaned`].
    pub(crate) fn note_ahead_cost(&mut self, slot: Slot, cost: u64) {
        self.ahead_cost.insert(slot, cost);
    }

    /// With the job of `slot` no longer wanted: when it is not queued but running (it cannot be
    /// stopped), remember its request and estimated memory in `ahead_orphans`, so the memory counts
    /// until the worker's result arrives, whoever wants the result.
    fn orphan_ahead(&mut self, slot: Slot) {
        let cost = self.ahead_cost.remove(&slot);
        if self.pending.contains_key(&slot)
            && let (Some(request), Some(cost)) = (self.requests.get(&slot), cost)
        {
            self.ahead_orphans.insert(request.id, cost);
        }
    }

    /// The running job of `slot` is wanted again: its memory is the plan's to count, not the orphans'.
    fn reclaim_ahead(&mut self, slot: Slot) {
        if self.pending.contains_key(&slot)
            && let Some(request) = self.requests.get(&slot)
            && let Some(cost) = self.ahead_orphans.remove(&request.id)
        {
            self.ahead_cost.insert(slot, cost);
        }
    }

    /// The estimated working memory (bytes) of look-ahead jobs (stand-ins, prepared-ahead decodes
    /// and thumbnails) let go while their workers still run: it stays spent until they finish,
    /// which the look-ahead takes off its allowance.
    pub(crate) fn ahead_orphaned(&self) -> u64 {
        self.ahead_orphans.values().fold(0, |sum, cost| sum.saturating_add(*cost))
    }

    /// Test seam: [`Self::look_ahead`] for jobs of unknown cost.
    #[cfg(test)]
    pub(crate) fn look_ahead_uncosted(&mut self, jobs: Vec<QuickJob>, priority: u32) {
        self.look_ahead(jobs.into_iter().map(|job| (job, 0)).collect(), priority);
    }

    /// Render a slideshow title screen into `slot` (once per screen key, like [`Self::request`]):
    /// a slide with no photo, composed on a worker (on wasm: the job pool's inline runs, not the
    /// offload, which only knows photo renders).
    pub fn request_title(&mut self, slot: Slot, compose: Arc<lightcraft_engine::slide_title::TitleCompose>, priority: u32) {
        if matches!(slot, Slot::Slide(_)) {
            self.slides_live = true;
        }
        let key = compose.key();
        if !self.request_needed(slot, key, priority) {
            return;
        }
        self.note_request(slot, key, priority, "title screen requested", || format!("render {slot:?}"));
        self.pending.insert(slot, (key, priority));
        let request_id = lightcraft_preview::next_tick();
        self.requests.insert(slot, Requested { look: None, id: request_id, source: None });
        let display = self.display.clone();
        self.pool.submit(slot, key, priority, Box::new(move || Self::run_for(|| compose.result(request_id), &display)));
    }

    /// Prepare a photo in the background (a [`Slot::Prefetch`] job runs once per key; a newer one
    /// replaces it while queued). Memory stays bounded by the engine's source caches.
    pub fn prefetch(&mut self, slot: Slot, mut job: RenderJob, priority: u32) {
        if self.prefetch_asked(slot, job.key) {
            return;
        }
        self.prefetched.insert(slot, (job.key, job.photo));
        // (an offload doesn't look for a kept view: it would render the photo again, only smaller)
        if self.offload.is_some() && job.has_cached_view() {
            if self.drop_queued(slot) {
                self.ahead_cost.remove(&slot);
            }
            return;
        }
        self.note_request(slot, job.key, priority, "prefetch requested", || render_subject(slot, job.photo, Some(&job.origin)));
        let superseded = self.supersede_ahead(slot);
        self.pending.insert(slot, (job.key, priority));
        job.request_id = lightcraft_preview::next_tick();
        self.requests.insert(
            slot,
            Requested { look: Some((geometry_look(&job.settings), job.request.apply_crop)), id: job.request_id, source: Some(job.origin.clone()) },
        );
        if self.offload.is_some() {
            let replaced = self.enqueue(slot, job, priority);
            self.settle_superseded(superseded, replaced);
            self.dispatch();
            return;
        }
        let key = job.key;
        let replaced = self.pool.submit(
            slot,
            key,
            priority,
            Box::new(move || Finished { look: None, result: lightcraft_engine::memory::in_background(|| job.run()), color: None, full_res: false }),
        );
        self.settle_superseded(superseded, replaced);
    }

    /// Prepared-ahead jobs ([`Slot::Prefetch`]) queued or running.
    pub fn prefetches_pending(&self) -> usize {
        self.pending.keys().filter(|s| matches!(s, Slot::Prefetch(_))).count()
    }

    /// Drop obsolete queued decodes. Let an already running one finish before admitting more; its
    /// memory counts in [`Self::ahead_orphaned`] until then.
    pub(crate) fn retain_prefetches(&mut self, keep: &[(Slot, PhotoId)]) -> bool {
        let mut waiting = false;
        let (mut obsolete, mut wanted) = (Vec::new(), Vec::new());
        for (&slot, &(_, photo)) in &self.prefetched {
            if self.pending.contains_key(&slot) {
                if keep.contains(&(slot, photo)) { wanted.push(slot) } else { obsolete.push(slot) }
            }
        }
        for slot in wanted {
            self.reclaim_ahead(slot);
        }
        for slot in obsolete {
            if self.drop_queued(slot) {
                self.prefetched.remove(&slot);
                self.ahead_cost.remove(&slot);
            } else {
                self.orphan_ahead(slot);
                waiting = true;
            }
        }
        !waiting
    }

    pub(crate) fn neighbours_pending(&self) -> bool {
        !self.ahead_orphans.is_empty()
            || self.pending.keys().any(|s| matches!(s, Slot::Prefetch(_) | Slot::QuickAhead(_)) || self.ahead_thumbnails.contains_key(s))
    }

    /// Whether another view (not the look-ahead) has a thumbnail request in flight for `id`. The
    /// look-ahead leaves it alone: its own request could take that one over, and a later replan
    /// would then cancel what the view still waits for.
    pub(crate) fn thumbnail_held_by_view(&self, id: PhotoId) -> bool {
        self.existing_thumbnails(id).iter().any(Option::is_some)
    }

    /// Snapshot the thumbnail requests that another view already owns.
    pub(crate) fn existing_thumbnails(&self, id: PhotoId) -> [Option<u64>; 2] {
        [Slot::Thumb(id), Slot::ThumbQuick(id)]
            .map(|slot| self.requests.get(&slot).filter(|r| self.ahead_thumbnails.get(&slot) != Some(&r.id)).map(|r| r.id))
    }

    /// Own the thumbnail requests just made for `id` that no view had (`existing`). `cost` is the
    /// working memory estimated for the photo's thumbnail: noted on the first request taken, which
    /// holds it until its worker is done (see [`Self::ahead_orphaned`]).
    ///
    /// A request kept from before (a job asked for with the render to fall back to stays as it was,
    /// whatever a later ask leaves out) keeps the larger of the memory it holds and `cost`.
    pub(crate) fn remember_ahead_thumbnails(&mut self, id: PhotoId, existing: [Option<u64>; 2], cost: u64) {
        // (what a request cancelled before it started held is nobody's)
        let pending = &self.pending;
        self.ahead_cost.retain(|slot, _| pending.contains_key(slot));
        let mut charged = false;
        for (slot, old) in [Slot::Thumb(id), Slot::ThumbQuick(id)].into_iter().zip(existing) {
            if let Some(request) = self.requests.get(&slot)
                && Some(request.id) != old
            {
                self.ahead_thumbnails.insert(slot, request.id);
                if !charged {
                    let held = self.ahead_cost.entry(slot).or_insert(0);
                    *held = (*held).max(cost);
                    charged = true;
                }
            }
        }
    }

    /// What the look-ahead's thumbnail requests that stay (`wanted`: the photo and what the plan
    /// charges for its thumbnail) still hold beyond that charge: a job asked for with the render
    /// to fall back to holds it though a later plan leaves it out.
    pub(crate) fn ahead_thumbnail_excess(&self, wanted: &[(PhotoId, u64)]) -> u64 {
        wanted.iter().fold(0, |sum, &(id, charged)| {
            let held = [Slot::Thumb(id), Slot::ThumbQuick(id)]
                .into_iter()
                .filter(|slot| self.pending.contains_key(slot) && self.ahead_thumbnails.contains_key(slot))
                .map(|slot| self.ahead_cost.get(&slot).copied().unwrap_or(0))
                .fold(0u64, u64::saturating_add);
            sum.saturating_add(held.saturating_sub(charged))
        })
    }

    /// Everything the look-ahead has an estimate for, running or not, and let go while running: the
    /// look-ahead plans again when it changes (a job done frees its room).
    pub(crate) fn ahead_held(&self) -> u64 {
        self.ahead_cost.values().fold(self.ahead_orphaned(), |sum, cost| sum.saturating_add(*cost))
    }

    /// Drop the look-ahead's queued thumbnail requests of photos not in `keep`; one already running
    /// stays ours, and its memory counts in [`Self::ahead_orphaned`] until its worker is done.
    pub(crate) fn retain_ahead_thumbnails(&mut self, keep: &[PhotoId]) {
        let owned = std::mem::take(&mut self.ahead_thumbnails);
        for (slot, request) in owned {
            let (Slot::Thumb(id) | Slot::ThumbQuick(id)) = slot else { continue };
            if self.requests.get(&slot).is_none_or(|r| r.id != request) {
                continue;
            }
            if keep.contains(&id) {
                self.reclaim_ahead(slot);
                self.ahead_thumbnails.insert(slot, request);
            } else if !self.drop_queued(slot) {
                self.orphan_ahead(slot);
                self.ahead_thumbnails.insert(slot, request);
            } else {
                self.ahead_cost.remove(&slot);
                if slot == Slot::ThumbQuick(id) {
                    self.forget_quick_note(id);
                }
            }
        }
    }

    /// Prepared-ahead slots asked for since the renderer last forgot everything.
    pub fn prefetch_slots_asked(&self) -> usize {
        self.prefetched.keys().filter(|s| matches!(s, Slot::Prefetch(_))).count()
    }

    /// Whether `slot` was last asked for the job of `key` (queued, running or done).
    pub fn prefetch_asked(&self, slot: Slot, key: u64) -> bool {
        self.prefetched.get(&slot).is_some_and(|&(k, _)| k == key)
    }

    /// The tile slot of each of `photos` in the second window: the one it had, else the lowest
    /// free one. Slots of photos no longer shown are freed (their renders forgotten), so a photo
    /// joining or leaving does not move the others' renders.
    pub(crate) fn assign_second_tiles(&mut self, photos: &[PhotoId]) -> Vec<usize> {
        let gone: Vec<usize> = self.second_tiles.iter().filter(|(id, _)| !photos.contains(id)).map(|(_, &i)| i).collect();
        self.second_tiles.retain(|id, _| photos.contains(id));
        for i in gone {
            self.forget(Slot::SecondTile(i));
        }
        let used: Vec<usize> = self.second_tiles.values().copied().collect();
        let mut free = (0..).filter(move |i| !used.contains(i));
        photos.iter().map(|id| *self.second_tiles.entry(*id).or_insert_with(|| free.next().unwrap_or_default())).collect()
    }

    /// Another mode or a closed window frees all tile slots.
    pub(crate) fn release_second_tiles(&mut self) {
        for (_, i) in std::mem::take(&mut self.second_tiles) {
            self.forget(Slot::SecondTile(i));
        }
    }

    /// Drop the slideshow slides other than `keep`: their textures and their requests that have
    /// not started (a slide that is no longer near is not worth rendering).
    pub fn release_slides(&mut self, keep: &[lightcraft_engine::slideshow::Item]) {
        if !self.slides_live {
            return;
        }
        let gone = |s: &Slot| matches!(s, Slot::Slide(id) if !keep.contains(id));
        self.abandon_pending(gone, "no longer near the slide shown");
        self.textures.retain(|s, _| !gone(s));
        let _ = self.pool.reprioritize(|s, p| if gone(s) { None } else { Some(p) });
        self.queue.retain(|q| !gone(&q.slot));
        // (a render already running finishes unclaimed: its result is dropped)
        self.pending.retain(|s, _| !gone(s));
        self.requests.retain(|s, _| !gone(s));
        self.failed.retain(|s, _| !gone(s));
        self.slides_live = !keep.is_empty();
    }

    /// Is a request for `slot` queued or running?
    /// Drop every texture and cached stage (another library was opened: photo ids changed meaning).
    pub fn forget_all(&mut self) {
        self.abandon_pending(|_| true, "the renderer started over (another library, or the previews were cleared)");
        // Queued jobs go first, so that one a worker takes meanwhile is not taken for queued: what
        // is then not dropped and has an estimate is running, and goes on holding its memory though
        // nothing waits for it.
        let mut dropped: std::collections::HashSet<Slot> = self.pool.reprioritize(|_, _| None).into_iter().collect();
        dropped.extend(self.queue.drain(..).map(|q| q.slot));
        let running: Vec<Slot> = self.ahead_cost.keys().copied().filter(|s| !dropped.contains(s)).collect();
        for slot in running {
            self.orphan_ahead(slot);
        }
        self.ahead_cost.clear();
        self.fallback_deferred.clear();
        self.requests.clear();
        self.offload_looks.clear();
        self.shown_ids.clear();
        self.epoch = lightcraft_preview::next_tick();
        self.preview_generation = None;
        self.pool.reprioritize(|_, _| None);
        self.thumb_inputs.clear();
        self.embedded_thumbs.clear();
        self.thumb_failed_at.clear();
        self.missing_failed.clear();
        self.thumbs_asked.clear();
        self.thumbs_asked_last.clear();
        self.second_grid.clear();
        self.textures.clear();
        self.curve_histogram = None;
        self.scope_frame = None;
        self.scope_requests.clear();
        self.scope_measurements.clear();
        if let Some((key, _)) = &mut self.scope_measuring {
            *key = None;
        }
        self.scope_measure_failed.clear();
        self.scope_turns.clear();
        self.lab_measure_failed = None;
        self.curve_input_request = None;
        self.stages.clear();
        lightcraft_pipeline::haze::clear_cache();
        self.quick_tried.clear();
        self.failed.clear();
        self.prefetched.clear();
        self.ahead_thumbnails.clear();
        self.ahead_fallback.clear();
        self.import_pictures.clear();
        self.import_reads.clear();
        self.import_jobs.close();
        self.pending.clear();
        self.queue.clear();
        self.free_natives();
    }

    /// Release every GPU-resident texture shown.
    fn free_natives(&mut self) {
        if let Some(screen) = self.screen.as_mut() {
            for (_, id) in self.natives.drain() {
                screen.free(id);
            }
        }
        self.natives.clear();
        self.native_frames.clear();
        self.native_sampling.clear();
        // a view drawn from a freed texture would show nothing: it is rendered again, as pixels
        self.textures.retain(|_, t| t.native.is_none());
    }

    /// Changes when [`Self::forget_all`] drops every texture and request: what was asked for before is gone.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn is_pending(&self, slot: Slot) -> bool {
        self.pending.contains_key(&slot)
    }

    /// Whether a stand-in was asked for in `slot` and not forgotten since: made, on its way, or
    /// failed ([`Self::request_quick`] asks once per key; [`Self::forget`] lets it ask again).
    pub fn quick_asked(&self, slot: Slot) -> bool {
        self.quick_tried.contains_key(&slot)
    }

    /// The app is closing: drop the jobs that have not started and wait up to `timeout` for the
    /// ones running on the worker threads. Returns whether all of them have ended. Nothing is
    /// rendered afterwards.
    pub fn shutdown(&mut self, timeout: std::time::Duration) -> bool {
        self.queue.clear();
        self.pool.shutdown(timeout)
    }

    /// Worker threads that are still alive (0 before the first render).
    pub fn live_workers(&self) -> usize {
        self.pool.live_workers()
    }

    /// The size bucket this photo's thumbnail was last asked for at (rendered or through the camera's
    /// embedded preview), while that thumbnail is here or on its way. A request that failed gives
    /// none, so a caller asks at its own size rather than behind the failure.
    pub fn thumb_bucket(&self, id: PhotoId) -> Option<usize> {
        let held = self.thumb(id).is_some() || self.is_pending(Slot::Thumb(id)) || self.is_pending(Slot::ThumbQuick(id));
        if !held {
            return None;
        }
        self.thumb_inputs.get(&id).map(|e| e.1).or_else(|| self.embedded_thumbs.get(&id).map(|e| e.1))
    }

    /// The texture to show for a grid/filmstrip thumbnail: the rendered one, else its stand-in.
    pub fn thumb(&self, id: PhotoId) -> Option<&Tex> {
        self.textures.get(&Slot::Thumb(id)).or_else(|| self.textures.get(&Slot::ThumbQuick(id)))
    }

    /// The rendered thumbnail of `photo` only when its pixels are a render of the photo as it is now: the last
    /// thumbnail job remembered for this photo was built from this very `Photo` (an edit, undo or reload moves it to
    /// a new allocation, see [`Self::thumb_current`]) and the texture is that job's result. Never a quick or
    /// embedded stand-in, nor a thumbnail kept from an older state of the photo.
    pub fn thumb_of_current(&self, photo: &Arc<lightcraft_catalog::Photo>) -> Option<&Tex> {
        let (old, _, key, _, _) = self.thumb_inputs.get(&photo.id)?;
        if old.as_ptr() != Arc::as_ptr(photo) {
            return None;
        }
        self.textures.get(&Slot::Thumb(photo.id)).filter(|t| t.key == *key && t.quick.is_none())
    }

    pub fn queued(&self) -> usize {
        self.pool.queued() + self.queue.len()
    }

    /// Queue `job` for the offload. Returns whether it took the place of one still queued for `slot`.
    fn enqueue(&mut self, slot: Slot, job: RenderJob, priority: u32) -> bool {
        self.seq += 1;
        let waiting = self.queue.len();
        self.queue.retain(|q| q.slot != slot);
        let replaced = self.queue.len() != waiting;
        self.queue.push(Queued { slot, priority, seq: self.seq, job });
        replaced
    }

    /// Hand queued jobs to the offload (best first) while it has room.
    fn dispatch(&mut self) {
        let Some(off) = self.offload.as_mut() else { return };
        while let Some(i) = self.queue.iter().enumerate().max_by_key(|(_, q)| (q.priority, q.seq)).map(|(i, _)| i) {
            let q = self.queue.swap_remove(i);
            // a view kept while it waited (by the photo's twin, say) makes its render needless
            if matches!(q.slot, Slot::Prefetch(_)) && q.job.has_cached_view() {
                self.pending.remove(&q.slot);
                self.requests.remove(&q.slot);
                self.ahead_cost.remove(&q.slot);
                continue;
            }
            let identity = (q.job.request_id, ((geometry_look(&q.job.settings), q.job.request.apply_crop), PhotoSampling::new(&q.job)));
            if let Some(job) = off.try_start(q.slot, q.job) {
                self.queue.push(Queued { job, ..q });
                break;
            }
            self.offload_looks.insert(identity.0, identity.1);
        }
    }

    /// Requests queued or running.
    pub fn in_flight(&self) -> usize {
        self.pending.len()
    }

    /// Requests queued or running, excluding background preparation of neighbouring photos.
    pub fn in_flight_without_prefetch(&self) -> usize {
        self.pending.keys().filter(|slot| !matches!(slot, Slot::Prefetch(_))).count()
    }

    /// Yield to native render workers until a result is ready or the timeout expires.
    /// The result remains queued for the next poll. Browser and offloaded renderers do not wait.
    /// Any native pending job, including prefetch, can satisfy the wait. A zero-worker test pool
    /// must run its jobs inline first, or this call can only time out.
    pub fn wait_for_worker(&mut self, timeout: std::time::Duration) -> bool {
        if cfg!(target_arch = "wasm32") || self.offload.is_some() || self.pending.is_empty() {
            return false;
        }
        self.pool.wait(timeout)
    }

    /// Test seam: a failure left by an earlier request of `slot` for `photo` (a key no later job has).
    #[cfg(test)]
    pub(crate) fn record_failure_for_test(&mut self, slot: Slot, photo: PhotoId) {
        self.failed.insert(slot, (0, "an earlier failure".into(), 0, photo));
    }

    /// Test seam: make the renderer look busy without starting a job (capture deadlines).
    #[cfg(test)]
    pub(crate) fn force_in_flight_for_test(&mut self, count: usize) {
        self.pending.clear();
        for i in 0..count {
            self.pending.insert(Slot::Prefetch((i % 256) as u8), (0, 0));
        }
    }

    /// Why the last render for `slot` failed (until a render with another key succeeds).
    pub fn failure(&self, slot: Slot) -> Option<&str> {
        self.failed.get(&slot).map(|f| f.1.as_str())
    }

    /// Why a photo has no grid thumbnail and won't get one. A current online-only answer of the embedded
    /// preview wins over an older error of the regular thumbnail (the cell shows its cloud). Otherwise: the
    /// thumbnail's own render failed, or the embedded preview failed and nothing else is on its way (an
    /// unedited raw asks for no other: see `request_thumb`). A new request of either kind (another size or
    /// look, a relinked file; an undone edit asks only for the embedded preview, under a key of its own) is
    /// on its way too; a retry of the very request that failed keeps the failure until it answers.
    pub fn thumb_failure(&self, id: PhotoId) -> Option<&str> {
        let (full, quick) = (Slot::Thumb(id), Slot::ThumbQuick(id));
        if let Some(e) = self.failure_of(quick, id).filter(|e| *e == lightcraft_engine::media::ONLINE_ONLY) {
            return Some(e);
        }
        if self.is_pending(full) && !self.retrying(full) {
            return None;
        }
        if let Some((key, why, ..)) = self.failed.get(&full) {
            // the full render failed: that stands unless a new embedded-preview request is on its way (it carries
            // its job's key, so the key that failed is the retry)
            return if self.pending.get(&quick).is_some_and(|p| p.0 != *key) { None } else { Some(why.as_str()) };
        }
        // else the embedded preview's failure, unless a new request of it is on its way
        if self.is_pending(quick) && !self.retrying(quick) { None } else { self.failure(quick) }
    }

    /// Why the last render of `photo` for `slot` failed: a view slot shows one photo after
    /// another, and another photo's error isn't this one's.
    pub fn failure_of(&self, slot: Slot, photo: PhotoId) -> Option<&str> {
        self.failed.get(&slot).filter(|f| f.3 == photo).map(|f| f.1.as_str())
    }

    /// A failed edit can leave a usable texture from another edit of the same photo.
    /// Only the failure of the requested render belongs over that texture.
    pub(crate) fn failure_for_key(&self, slot: Slot, photo: PhotoId, key: u64) -> Option<&str> {
        self.failed.get(&slot).filter(|f| f.3 == photo && f.0 == key).map(|f| f.1.as_str())
    }

    /// Whether `slot`'s pending render asks again for the key that last failed (a library change
    /// to its photo retries it): what is on screen stays what the failure left until it answers.
    pub fn retrying(&self, slot: Slot) -> bool {
        self.pending.get(&slot).zip(self.failed.get(&slot)).is_some_and(|(p, f)| p.0 == f.0)
    }

    /// Follow the library to `catalog`'s revision. A failure stands while its photo is unchanged:
    /// only the photos the ops since the last poll touched are tried again, and every photo when
    /// the catalog can't say which. So faces found or metadata written for other photos don't
    /// send each undecodable file back to the decoder (issue #2682: 37 tries each in 154 s idle).
    /// A quick thumbnail's online-only failure that goes stale here is asked for again (its
    /// `quick_tried` mark is dropped), as the full-size slots are by `request_needed`.
    /// A file `files` knows to be missing (its drive unplugged) is still tried at every change, so
    /// its photo comes back with the drive, as before. A missing file found back with no library
    /// change has its failures dropped, so it is tried again at every size; while it stays missing
    /// they stand, and other files' failures stand whatever is found gone or back.
    fn follow_catalog(&mut self, catalog: &lightcraft_catalog::Catalog, files: &lightcraft_engine::availability::Availability) {
        self.follow_files(catalog, files);
        let rev = catalog.revision;
        if rev == self.catalog_rev {
            return;
        }
        let old = self.catalog_rev;
        let touched = catalog.touched_since(old);
        let missing = |id| photo_file_missing(catalog, files, id);
        let mut retry = Vec::new();
        for (slot, f) in self.failed.iter_mut() {
            if f.2 != old {
                continue;
            }
            if touched.as_ref().is_some_and(|t| t.binary_search(&f.3).is_err() && !missing(f.3)) {
                f.2 = rev;
            } else if matches!(slot, Slot::ThumbQuick(_)) && f.1 == lightcraft_engine::media::ONLINE_ONLY {
                retry.push(*slot);
            }
        }
        for slot in retry {
            if !self.pending.contains_key(&slot) {
                self.quick_tried.remove(&slot);
            }
        }
        self.catalog_rev = rev;
    }

    /// Follow the session's imported profiles (`profiles`): a thumbnail record ([`Self::thumb_current`]) knows its
    /// photo by its `Arc`, which a profile imported again with other content doesn't change, so the records of photos
    /// whose profile now renders otherwise are dropped and their thumbnails asked for again (under the new content's
    /// keys). A profile imported again unchanged keeps its fingerprint: its photos' records, and their thumbnails,
    /// stay. The imported camera profiles are followed the same way: one loaded since (its file restored and imported
    /// again) or loaded from other bytes renders its photos otherwise.
    fn follow_profiles(
        &mut self,
        profiles: &lightcraft_pipeline::imported::ImportedProfiles,
        cameras: &HashMap<String, lightcraft_engine::media::LoadedCameraProfile>,
    ) {
        let cameras_now = || cameras.iter().map(|(id, c)| (id.clone(), c.fingerprint)).collect::<HashMap<_, _>>();
        let Some(seen) = self.profiles_seen.as_ref() else {
            self.profiles_seen = Some(profiles.clone());
            self.cameras_seen = cameras_now();
            return;
        };
        let seen_cameras = &self.cameras_seen;
        let same_cameras = seen_cameras.len() == cameras.len() && cameras.iter().all(|(id, c)| seen_cameras.get(id) == Some(&c.fingerprint));
        if seen == profiles && same_cameras {
            // (the same content: keep the newer snapshot, so the next look compares pointers)
            self.profiles_seen = Some(profiles.clone());
            return;
        }
        let cameras = (!same_cameras).then(cameras_now);
        let changed = |photo: &lightcraft_catalog::Photo| {
            let id = photo.develop.profile.id.as_str();
            if lightcraft_engine::cmd::dcp_profiles::is_dcp_id(id) {
                return cameras.as_ref().is_some_and(|now| seen_cameras.get(id) != now.get(id));
            }
            let camera = lightcraft_engine::presets::photo_camera(&photo.meta);
            seen.fingerprint_for(id, camera) != profiles.fingerprint_for(id, camera)
        };
        self.thumb_inputs.retain(|_, (photo, ..)| photo.upgrade().is_none_or(|p| !changed(&p)));
        self.embedded_thumbs.retain(|_, (photo, ..)| photo.upgrade().is_none_or(|p| !changed(&p)));
        // a thumbnail that failed under the old content may not fail under the new: its failure goes too, or Compare
        // and Survey, which skip a thumbnail that failed as is ([`Self::thumb_failed_as_is`]), never asked again
        let mut stale = Vec::new();
        self.thumb_failed_at.retain(|id, (photo, _)| {
            let keep = photo.upgrade().is_none_or(|p| !changed(&p));
            if !keep {
                stale.push(*id);
            }
            keep
        });
        for id in stale {
            for slot in [Slot::Thumb(id), Slot::ThumbQuick(id)] {
                self.failed.remove(&slot);
            }
            self.forget_quick_note(id);
        }
        self.profiles_seen = Some(profiles.clone());
        if let Some(now) = cameras {
            self.cameras_seen = now;
        }
    }

    /// Drop the note that `id`'s stand-in was tried ([`Self::request_quick`] asks once for each job),
    /// unless it is on its way. For where the thumbnail's failures go: the thumbnail's failure replaces
    /// its stand-in's ([`Self::note_failure`]), so the note can be all that is left of that one, and
    /// would keep the stand-in from being asked for again.
    fn forget_quick_note(&mut self, id: PhotoId) {
        let quick = Slot::ThumbQuick(id);
        if !self.pending.contains_key(&quick) {
            self.quick_tried.remove(&quick);
        }
    }

    /// Drop the failures of photos whose files were known missing and are now found back.
    fn follow_files(&mut self, catalog: &lightcraft_catalog::Catalog, files: &lightcraft_engine::availability::Availability) {
        let generation = files.gone_generation();
        if generation == self.files_generation {
            return;
        }
        self.files_generation = generation;
        let was = std::mem::take(&mut self.missing_failed);
        let mut back = Vec::new();
        for (slot, f) in &self.failed {
            if photo_file_missing(catalog, files, f.3) {
                self.missing_failed.insert(f.3);
            } else if was.contains(&f.3) {
                back.push(*slot);
            }
        }
        for slot in back {
            if let Slot::Thumb(id) | Slot::ThumbQuick(id) = slot {
                self.thumb_failed_at.remove(&id);
                self.forget_quick_note(id);
            }
            self.failed.remove(&slot);
            if !self.pending.contains_key(&slot) {
                self.quick_tried.remove(&slot);
            }
        }
    }

    /// The slots with a render pending (diagnostics: `ui.inspect`).
    pub fn pending_slots(&self) -> Vec<String> {
        self.pending.keys().map(|s| format!("{s:?}")).collect()
    }

    /// Thumbnail textures currently loaded.
    /// A variant thumbnail ([`Slot::Variant`]): its texture once rendered; until then the job is
    /// queued at low priority (below on-screen grid thumbnails). Call it every frame the variant
    /// is visible: variants not asked for during the last frames leave the queue, and textures
    /// beyond [`VARIANT_TEXTURES`] are evicted least recently used first.
    pub fn variant(&mut self, job: RenderJob) -> Option<&Tex> {
        let key = job.key;
        let slot = Slot::Variant(key);
        self.variant_used.insert(key, self.frame);
        if !self.textures.contains_key(&slot) {
            self.request(slot, job, VARIANT_PRIORITY);
        }
        self.textures.get(&slot)
    }

    /// A view that shows `n` variants at once (the People view's faces) says so each frame, so the cache holds them all:
    /// with a fixed budget a screen of more than [`VARIANT_TEXTURES`] pictures evicts, and re-requests, the same few every
    /// frame, and those tiles stay blank. The budget is the most asked for in the last frame, a quarter more, up to
    /// [`MAX_VARIANT_TEXTURES`].
    pub fn want_variants(&mut self, n: usize) {
        self.variant_want = self.variant_want.max(n);
    }

    /// How many variant textures are kept now.
    fn variant_budget(&self) -> usize {
        VARIANT_TEXTURES.max(self.variant_want + self.variant_want / 4).min(MAX_VARIANT_TEXTURES)
    }

    /// Variant thumbnail textures currently loaded.
    pub fn variant_textures(&self) -> usize {
        self.textures.keys().filter(|s| matches!(s, Slot::Variant(_))).count()
    }

    /// Drop variant jobs nobody asked for in the last frames, and the least recently used
    /// variant textures beyond the budget.
    fn evict_variants(&mut self) {
        let now = self.frame;
        let stale = |used: Option<&u64>| used.is_none_or(|f| now.saturating_sub(*f) > 2);
        let used = &self.variant_used;
        let dropped = self.pool.reprioritize(|s, p| match s {
            Slot::Variant(k) if stale(used.get(k)) => None,
            _ => Some(p),
        });
        for s in dropped {
            self.pending.remove(&s);
            self.requests.remove(&s);
        }
        let requests = &mut self.requests;
        let pending = &mut self.pending;
        self.queue.retain(|q| match q.slot {
            Slot::Variant(k) if stale(used.get(&k)) => {
                pending.remove(&q.slot);
                requests.remove(&q.slot);
                false
            }
            _ => true,
        });
        let budget = self.variant_budget();
        self.variant_want = 0;
        let n = self.variant_textures();
        if n > budget {
            let mut have: Vec<(u64, u64)> = self
                .textures
                .keys()
                .filter_map(|s| if let Slot::Variant(k) = s { Some((self.variant_used.get(k).copied().unwrap_or(0), *k)) } else { None })
                .collect();
            have.sort_unstable();
            for (_, k) in have.into_iter().take(n - budget) {
                self.textures.remove(&Slot::Variant(k));
                self.variant_used.remove(&k);
            }
        }
        if self.variant_used.len() > 4 * budget {
            let textures = &self.textures;
            let pending = &self.pending;
            self.variant_used.retain(|k, _| textures.contains_key(&Slot::Variant(*k)) || pending.contains_key(&Slot::Variant(*k)));
        }
    }

    pub fn thumb_textures(&self) -> usize {
        self.textures.keys().filter(|s| matches!(s, Slot::Thumb(_) | Slot::ThumbQuick(_))).count()
    }

    /// Bytes the thumbnail textures hold (the grid's, the filmstrip's and their stand-ins), counted
    /// as [`Self::memory`] counts a texture: four bytes a pixel.
    pub fn thumb_bytes(&self) -> usize {
        self.textures.iter().filter(|(s, _)| matches!(s, Slot::Thumb(_) | Slot::ThumbQuick(_))).map(|(_, t)| t.bytes()).fold(0, usize::saturating_add)
    }

    /// Bytes the thumbnail textures of photo `id` hold (counted as [`Self::thumb_bytes`] does).
    pub fn thumb_bytes_of(&self, id: PhotoId) -> usize {
        [Slot::Thumb(id), Slot::ThumbQuick(id)].iter().filter_map(|s| self.textures.get(s)).map(Tex::bytes).fold(0, usize::saturating_add)
    }

    /// Bytes the thumbnail textures may hold before the ones not on screen are dropped: a share
    /// ([`THUMB_BUDGET_SHARE`]) of the memory budget, so a smaller budget keeps fewer and a larger
    /// one more.
    pub fn thumb_budget(&self) -> usize {
        lightcraft_engine::memory::budget() / THUMB_BUDGET_SHARE
    }

    /// How many failed grid thumbnails are remembered (see [`MAX_FAILED_THUMBS`]).
    pub fn failed_thumbs(&self) -> usize {
        self.failed.keys().filter(|s| matches!(s, Slot::Thumb(_) | Slot::ThumbQuick(_))).count()
    }

    /// Whether [`Self::evict_thumbs`] has something to drop: the thumbnails hold more than their
    /// share of the budget, or more failures are remembered than [`MAX_FAILED_THUMBS`].
    pub fn thumbs_over_limit(&self) -> bool {
        self.thumb_bytes() > self.thumb_budget() || self.failed_thumbs() > MAX_FAILED_THUMBS
    }

    /// What the thumbnails hold (`ui.inspect` → `memory` → `thumbnails`): how many pictures, their
    /// bytes, the limit they are held to, and how many failures are remembered.
    pub fn thumbnail_memory(&self) -> serde_json::Value {
        serde_json::json!({
            "count": self.thumb_textures(),
            "bytes": self.thumb_bytes(),
            "budgetBytes": self.thumb_budget(),
            "failed": self.failed_thumbs(),
        })
    }

    /// Collect finished jobs into textures. Returns true if anything changed.
    pub fn poll(&mut self, ctx: &egui::Context, session: &mut Session) -> bool {
        let cache = &session.media.rendered;
        let generation = cache.generation();
        if self.preview_generation.as_ref().is_some_and(|(old, g)| old.as_ptr() != Arc::as_ptr(cache) || *g != generation) {
            self.forget_all();
        }
        self.preview_generation = Some((Arc::downgrade(cache), generation));
        self.follow_catalog(&session.catalog, &session.media.availability);
        self.follow_profiles(&session.media.imported_profiles, &session.media.camera_profiles);
        self.frame += 1;
        self.trim_stages();
        // before the results are collected: one that comes later wakes the window
        #[cfg(not(target_arch = "wasm32"))]
        self.wake_pool_for(ctx);
        // wasm: run one job per frame on this thread, timed with the host clock
        #[cfg(target_arch = "wasm32")]
        let inline_ms = {
            let t0 = crate::monotonic_ms();
            self.pool.run_inline(1);
            crate::monotonic_ms() - t0
        };
        #[cfg(not(target_arch = "wasm32"))]
        let inline_ms = 0.0;
        let changed = self.collect(ctx, session, inline_ms) | self.advance_scope_measurement(ctx);
        self.warn_held_back(ctx);
        self.evict_variants();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(delay) = self.trim_when_idle(Instant::now()) {
            ctx.request_repaint_after(delay);
        }
        if !self.pending.is_empty() {
            // (inline jobs run one per frame, and an offload isn't required to wake the window)
            let frame = cfg!(target_arch = "wasm32") || self.offload.is_some();
            ctx.request_repaint_after(if frame { std::time::Duration::from_millis(16) } else { PENDING_FALLBACK });
        }
        changed
    }

    /// Make the pool's workers wake `ctx` when a result is ready, so the window sleeps meanwhile.
    /// The root viewport is named: a plain request from another thread would go to whichever
    /// viewport is being drawn.
    #[cfg(not(target_arch = "wasm32"))]
    fn wake_pool_for(&mut self, ctx: &egui::Context) {
        if self.woken.as_ref() == Some(ctx) {
            return;
        }
        let wake = ctx.clone();
        self.pool.set_wake(Arc::new(move || wake.request_repaint_after_for(RESULT_WAKE, egui::ViewportId::ROOT)));
        self.woken = Some(ctx.clone());
    }

    /// In a slider drag, give the loupe's draft (just requested) until `budget` to finish, so that it
    /// is drawn in this frame rather than picked up at the start of the next one. Only when the last
    /// loupe render took well under the budget (a GPU draft takes a few milliseconds; a CPU render
    /// that would only make the frame late is not waited for).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait_for_draft(&mut self, ctx: &egui::Context, session: &mut Session, budget: std::time::Duration) {
        if self.offload.is_some() || self.last_main_ms * 1.5 >= budget.as_secs_f64() * 1e3 {
            return;
        }
        let Some(deadline) = std::time::Instant::now().checked_add(budget) else { return };
        while self.is_pending(Slot::Main) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || !self.pool.wait(left) {
                break;
            }
            self.collect(ctx, session, 0.0);
        }
    }

    /// The jobs the pool and the offload finished: (slot, result, texture pixels, look, native
    /// resolution, ms).
    #[allow(clippy::type_complexity)]
    fn take_finished(&mut self, inline_ms: f64) -> Vec<(Slot, RenderResult, Option<Arc<egui::ColorImage>>, Option<(u64, bool)>, bool, f64)> {
        let mut finished = Vec::new();
        while let Some(done) = self.pool.try_recv() {
            finished.push((
                done.slot,
                done.result.result,
                done.result.color,
                done.result.look,
                done.result.full_res,
                if done.ms > 0.0 { done.ms } else { inline_ms },
            ));
        }
        if let Some(off) = self.offload.as_mut() {
            finished.extend(off.finished().into_iter().map(|(slot, r, ms)| {
                let identity = self.offload_looks.remove(&r.request_id);
                let full_res = identity.as_ref().is_some_and(|(_, sampling)| sampling.full_res(&r));
                let look = identity.map(|(look, _)| look);
                (slot, r, None, look, full_res, ms)
            }));
        }
        finished
    }

    /// Keep the result of a slot that measures the photo instead of showing it
    /// ([`Slot::CurveHistogram`], [`Slot::HdrHistogram`], [`Slot::Scopes`]); whether it changed
    /// anything.
    fn keep_measurement(
        &mut self,
        slot: Slot,
        photo: PhotoId,
        key: u64,
        upright: Option<lightcraft_pipeline::upright::Solved>,
        rendered: lightcraft_pipeline::Rendered,
    ) -> bool {
        if slot != Slot::Scopes {
            return self.keep_histogram(slot, photo, key, rendered.histogram);
        }
        // (measured off the UI thread: [`Self::advance_scope_measurement`]; in the space it was asked in. A result too
        // old for that to be known is dropped, never guessed to be sRGB: the newest request's key is always known)
        let Some((_, space, develop)) = self.scope_requests.iter().rev().find(|(k, ..)| *k == key).cloned() else { return false };
        self.scope_frame = Some(ScopeFrame { photo, key, space, image: Arc::new(rendered.image), develop, upright });
        true
    }

    /// The last measurement of `scope`, of whichever frame.
    pub fn scope_measurement(&self, scope: crate::state::Scope) -> Option<&Arc<ScopeMeasurement>> {
        self.scope_measurements.iter().find(|m| m.request.plot == Some(scope))
    }

    pub(crate) fn lab_measurement(&self) -> Option<&ScopeMeasurement> {
        // Entries are kept per plot, so several can hold Lab data, of different edits. The newest
        // frame's comes first, whichever plot it was measured with (as `advance_scope_measurement`
        // counts it); until that frame is measured, the most recent one.
        let lab = || self.scope_measurements.iter().filter(|m| m.lab.is_some());
        let current = self.scope_frame.as_ref().and_then(|f| lab().find(|m| m.photo == f.photo && m.key == self.scope_key(f)));
        current.or_else(|| lab().next_back()).map(AsRef::as_ref)
    }

    /// Keep `m` as the last measurement of its scope.
    fn keep_scope_measurement(&mut self, m: ScopeMeasurement) {
        self.scope_measurements.retain(|old| old.request.plot != m.request.plot);
        self.scope_measurements.push(Arc::new(m));
    }

    /// Whether a scope frame is being measured on a worker thread.
    pub fn measuring_scopes(&self) -> bool {
        self.scope_measuring.is_some()
    }

    /// Undo can reuse a frame without a new render to clear a later edit's error.
    pub(crate) fn scope_render_failed(&self, key: u64) -> bool {
        self.failed.get(&Slot::Scopes).is_some_and(|f| f.0 == key) && !self.is_pending(Slot::Scopes)
    }

    /// Whether the scopes' render last asked for failed for `photo`: a frame kept from before shows an earlier edit,
    /// and no newer one is coming.
    pub(crate) fn newest_scope_render_failed(&self, photo: PhotoId) -> bool {
        let newest = self.preview_asks.get(&Slot::Scopes).and_then(|asks| asks.keys.back());
        newest.is_some_and(|ask| self.failure_for_key(Slot::Scopes, photo, ask.key).is_some())
    }

    /// The key of a measurement of `frame`: the frame and the measured area together.
    fn scope_key(&self, frame: &ScopeFrame) -> u64 {
        use std::hash::{Hash, Hasher};
        // (a plain hash: an egui id would keep a debug-name entry for every area a drag passes through)
        self.scope_region.for_photo(Some(frame.photo)).area.map_or(frame.key, |area| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            ("scope-area", frame.key, area.bounds().map(f32::to_bits)).hash(&mut h);
            h.finish()
        })
    }

    /// Whether measuring the newest scope frame for `scope` failed.
    pub fn scope_measure_failed(&self, scope: crate::state::Scope) -> bool {
        self.scope_frame.as_ref().is_some_and(|f| self.scope_measure_failed.contains(&(scope, self.scope_key(f))))
    }

    /// Whether measuring the Lab histogram of the newest scope frame failed.
    pub(crate) fn lab_measure_failed(&self) -> bool {
        self.scope_frame.as_ref().is_some_and(|f| self.lab_measure_failed == Some(self.scope_key(f)))
    }

    /// Keep what a measurement of the frame `key` made, and note what of it failed.
    fn keep_scope_outcome(&mut self, key: u64, outcome: ScopeOutcome) -> bool {
        let tried = outcome.plot_failed.as_ref().map(|f| f.0).or_else(|| outcome.measurement.as_ref().and_then(|m| m.request.plot));
        if let Some(scope) = tried {
            self.scope_turns.retain(|s| *s != scope);
            self.scope_turns.push(scope);
        }
        if let Some((scope, e)) = outcome.plot_failed {
            self.scope_measure_failed.retain(|f| f.0 != scope);
            self.scope_measure_failed.push((scope, key));
            log::warn!("scopes: {e}");
        }
        if let Some(e) = outcome.lab_failed {
            self.lab_measure_failed = Some(key);
            log::warn!("Lab histogram: {e}");
        }
        let Some(m) = outcome.measurement else { return false };
        self.keep_scope_measurement(m);
        true
    }

    /// Take a finished scope measurement, and start measuring the newest scope frame when
    /// a drawn scope has no measurement of it yet and nothing else is being measured: one worker at a time, one plot
    /// a run (the scope that has waited longest), which skips the frames that came while it worked. A frame asked for
    /// with the other Blending preview answer ([`Self::want_preview_state`]) is not measured: the next one replaces it.
    /// Whether a measurement arrived.
    fn advance_scope_measurement(&mut self, ctx: &egui::Context) -> bool {
        let mut arrived = false;
        if let Some((measuring, done)) = &self.scope_measuring {
            let measuring = *measuring;
            match done.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.scope_measuring = None,
                Ok(outcome) => {
                    self.scope_measuring = None;
                    if let Some(key) = measuring {
                        arrived = self.keep_scope_outcome(key, outcome);
                    }
                }
            }
        }
        if self.measure_scopes.is_empty() && !self.measure_lab {
            return arrived;
        }
        let Some(frame) = self.scope_frame.as_ref().filter(|f| !self.preview_superseded(Slot::Scopes, f.key)) else { return arrived };
        // (what this frame still lacks, leaving out what failed on it: an older frame's plot is shown meanwhile)
        let key = self.scope_key(frame);
        let current = |m: &ScopeMeasurement| m.photo == frame.photo && m.key == key;
        let plot = self
            .measure_scopes
            .iter()
            .copied()
            .filter(|&scope| {
                !self.scope_measure_failed.contains(&(scope, key))
                    && !self.scope_measurements.iter().any(|m| current(m) && m.request.plot == Some(scope))
            })
            // (never tried first, then the one tried longest ago)
            .min_by_key(|scope| self.scope_turns.iter().position(|s| s == scope).map_or(0, |at| at + 1));
        let lab = self.measure_lab && self.lab_measure_failed != Some(key) && !self.scope_measurements.iter().any(|m| current(m) && m.lab.is_some());
        if plot.is_none() && !lab {
            return arrived;
        }
        let request = ScopeRequest { plot, lab };
        let (photo, space, image) = (frame.photo, frame.space, frame.image.clone());
        let area = self.scope_region.for_photo(Some(photo)).area;
        let measure = move || ScopeOutcome::measure(photo, key, request, space, area, &image);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ctx.clone();
            let measure = measure.clone();
            let spawned = std::thread::Builder::new().name("lc-scopes".into()).spawn(move || {
                let _ = tx.send(measure());
                ctx.request_repaint();
            });
            match spawned {
                Ok(_) => {
                    self.scope_measuring = Some((Some(key), rx));
                    return arrived;
                }
                Err(e) => log::warn!("scopes: can't start a thread ({e}); measuring here"),
            }
        }
        // no worker will wake the UI: ask for the frame that shows this and measures the next scope
        ctx.request_repaint();
        let outcome = measure();
        self.keep_scope_outcome(key, outcome);
        true
    }

    /// Say whether the job `key` of `slot` ([`Slot::Main`], [`Slot::Region`], [`Slot::Scopes`] or [`Slot::HdrHistogram`]), about to be
    /// asked for, carries the Blending preview's saturated grading (`saturated`), or `None`: nothing is asked for
    /// now. A superseded draft of the slot is still taken ([`Self::is_newer_draft`]), except one that was asked with
    /// the other answer: pressing or releasing Alt must not show the old colours again until the new render
    /// arrives. Past [`PREVIEW_ASKS_KEPT`] keys the oldest one whose job is over is forgotten first (one whose job
    /// came back or was replaced while it waited), so a job still running keeps its answer however many keys come
    /// after it. The answer of what the slot shows (its texture, the stored HDR histogram or the scopes' frame) is
    /// never forgotten while it is shown. A stored HDR histogram of the other answer is dropped, and so is the measurement being made
    /// when the scopes' frame is of the other answer.
    pub fn want_preview_state(&mut self, slot: Slot, key: Option<u64>, saturated: bool) {
        // (what is shown keeps its answer: the checks of the shown colours read it)
        let live = match slot {
            Slot::HdrHistogram => self.live_hdr_histogram.as_ref().map(|l| l.1),
            Slot::Scopes => self.scope_frame.as_ref().map(|f| f.key),
            _ => None,
        };
        let shown = self.textures.get(&slot).map(|t| t.key).or(live);
        let replaces_another = self.pending.get(&slot).is_some_and(|(pending, _)| Some(*pending) != key);
        let asks = self.preview_asks.entry(slot).or_default();
        asks.saturated = saturated;
        if let Some(key) = key {
            // (the key of what is shown is asked for again every frame, and no job comes of it: it stays done. One does
            // while another key is awaited: [`Self::request_needed`])
            let done = Some(key) == shown && !replaces_another && asks.keys.iter().any(|ask| ask.key == key && ask.done);
            asks.keys.retain(|ask| ask.key != key);
            if asks.keys.len() >= PREVIEW_ASKS_KEPT {
                if let Some(at) = asks.keys.iter().position(|ask| ask.done && Some(ask.key) != shown) {
                    asks.keys.remove(at);
                } else if asks.keys.len() >= PREVIEW_ASKS_LIMIT {
                    asks.keys.pop_front();
                }
            }
            asks.keys.push_back(PreviewAsk { key, saturated, done });
        }
        if slot == Slot::HdrHistogram && self.live_hdr_histogram.as_ref().is_some_and(|l| self.preview_superseded(slot, l.1)) {
            self.live_hdr_histogram = None;
        }
        if slot == Slot::Scopes
            && self.scope_frame.as_ref().is_some_and(|f| self.preview_superseded(slot, f.key))
            && let Some((key, _)) = &mut self.scope_measuring
        {
            // (the worker may be measuring that frame: what it brings must not replace the plot of the colours now wanted)
            *key = None;
        }
    }

    /// Whether the job `key` of `slot` was asked with the other saturated-grading answer than the one wanted now.
    fn preview_superseded(&self, slot: Slot, key: u64) -> bool {
        self.preview_asks.get(&slot).is_some_and(|asks| asks.keys.iter().any(|ask| ask.key == key && ask.saturated != asks.saturated))
    }

    /// The queued job `key` of `slot` (if one) was replaced by a newer one before it ran, so it never reports back:
    /// its answer may be forgotten when room is needed.
    fn preview_ask_never_runs(&mut self, slot: Slot, key: Option<u64>) {
        if let Some(key) = key {
            self.preview_ask_done(slot, key);
        }
    }

    /// The result of the job `key` of `slot` has come back: its answer may be forgotten when room is needed.
    fn preview_ask_done(&mut self, slot: Slot, key: u64) {
        if let Some(ask) = self.preview_asks.get_mut(&slot).and_then(|asks| asks.keys.iter_mut().find(|ask| ask.key == key)) {
            ask.done = true;
        }
    }

    /// Say that Alt now wants (or no longer wants) the Blending preview's saturated grading, before the results of
    /// the jobs asked for under the other answer are collected: they are then judged against it, not against the
    /// answer of the previous frame.
    pub fn want_preview_states(&mut self, saturated: bool) {
        for slot in [Slot::Main, Slot::Region, Slot::Scopes] {
            self.want_preview_state(slot, None, saturated);
        }
    }

    /// Whether the texture `slot` shows was rendered with the saturated grading.
    pub fn texture_saturated(&self, slot: Slot) -> bool {
        let Some(tex) = self.textures.get(&slot) else { return false };
        self.preview_asks.get(&slot).is_some_and(|asks| asks.keys.iter().any(|ask| ask.key == tex.key && ask.saturated))
    }

    /// Note that the job of `slot` whose result is `r` is done, and drop the result when it is the newest request of
    /// the slot but was asked for with the other Blending preview answer than the one wanted now (Alt changed while
    /// it ran): its colours are not shown, and the request is over so the view asks again for what it wants. Whether
    /// the result was dropped.
    fn settle_preview(&mut self, slot: Slot, r: &RenderResult, session: &Session) -> bool {
        self.preview_ask_done(slot, r.key);
        if self.requests.get(&slot).map(|request| request.id) != Some(r.request_id) || !self.preview_superseded(slot, r.key) {
            return false;
        }
        self.completed += 1;
        self.ahead_orphans.remove(&r.request_id);
        self.requests.remove(&slot);
        self.ahead_cost.remove(&slot);
        if self.pending.get(&slot).is_some_and(|p| p.0 == r.key) {
            self.pending.remove(&slot);
        }
        self.discarded += 1;
        self.decided(|| {
            let source = session.catalog.photo(r.photo).map(|p| &p.source);
            format!("{}: abandoned, asked with the other Blending preview", render_subject(slot, r.photo, source))
        });
        true
    }

    /// Whether the stored [`Self::live_hdr_histogram`] was rendered with the saturated grading.
    pub fn live_hdr_histogram_saturated(&self) -> bool {
        let Some(live) = &self.live_hdr_histogram else { return false };
        self.preview_asks.get(&Slot::HdrHistogram).is_some_and(|asks| asks.keys.iter().any(|ask| ask.key == live.1 && ask.saturated))
    }

    /// Keep the result of a histogram-only slot ([`Slot::CurveHistogram`], [`Slot::HdrHistogram`]);
    /// whether it changed anything.
    fn keep_histogram(&mut self, slot: Slot, photo: PhotoId, key: u64, histogram: Histogram) -> bool {
        if slot == Slot::CurveHistogram {
            self.curve_histogram = Some((photo, key, histogram));
            return true;
        }
        // (a draft asked for before Alt was pressed or released: its colours are not the ones now wanted)
        if self.preview_superseded(Slot::HdrHistogram, key) {
            return false;
        }
        // (an HDR histogram slot whose render has no HDR histogram changes nothing)
        let hdr = histogram.hdr.is_some();
        if hdr {
            self.live_hdr_histogram = Some((photo, key, histogram));
        }
        hdr
    }

    /// The slot a finished job goes to. Made ahead for the photo the loupe is now waiting for, it is
    /// the loupe's stand-in (the loupe's own request for it, if one was started, is dropped when it
    /// arrives); also when the loupe's own request failed and it still wants that photo: the
    /// stand-in made ahead still shows, but never over another photo's request.
    fn stand_in_slot(&mut self, slot: Slot, r: &RenderResult) -> Slot {
        let waiting = self.pending.get(&Slot::Preview).is_some_and(|p| p.0 == r.key);
        let failed = !self.pending.contains_key(&Slot::Preview)
            && self.quick_tried.get(&Slot::Preview) == Some(&r.key)
            && self.failed.get(&Slot::Preview).is_some_and(|f| f.0 == r.key && f.3 == r.photo);
        if !matches!(slot, Slot::QuickAhead(_))
            || r.rendered.is_err()
            || !(waiting || failed)
            || !self.ahead_covers(slot, self.quick_edge.get(&Slot::Preview).copied().unwrap_or(0))
        {
            return slot;
        }
        self.pending.remove(&Slot::Preview);
        self.requests.remove(&Slot::Preview);
        self.quick_tried.remove(&slot);
        Slot::Preview
    }

    /// A superseded result an interactive view still takes: a draft newer than what it shows, and not one asked
    /// for with the other Blending preview answer ([`Self::want_preview_state`]).
    fn is_newer_draft(&self, slot: Slot, r: &RenderResult) -> bool {
        slot.is_view()
            && self.requests.contains_key(&slot)
            && !self.preview_superseded(slot, r.key)
            && r.request_id >= self.epoch
            && self.shown_ids.get(&slot).is_none_or(|shown| r.request_id > *shown)
            && r.rendered.is_ok()
    }

    /// Convert `slot`'s result `r` to the display profile in use; whether that changed it. The
    /// scopes' render stays sRGB: they measure the photo's values, not the display's.
    fn convert_for_display(&self, slot: Slot, r: &mut RenderResult) -> bool {
        let Some(d) = self.display.as_ref().filter(|_| slot != Slot::Scopes) else { return false };
        let before = r.display;
        lightcraft_engine::display::present(r, d);
        r.display != before
    }

    /// Show a render that stayed on the GPU (`r.frame`) in `slot`; whether it could be. When it
    /// can't, views come back as pixels from then on. `full_res` picks the sampler as for pixels:
    /// the host registers the texture with nearest magnification past 100 % (#2643).
    fn show_frame(&mut self, ctx: &egui::Context, slot: Slot, r: &RenderResult, look: Option<(u64, bool)>, full_res: bool, ms: f64) -> bool {
        let (Some(frame), Ok(rendered)) = (r.frame.as_ref(), r.rendered.as_ref()) else { return false };
        self.failed.remove(&slot);
        let options = self.texture_options(slot, full_res);
        let shown = self.screen.as_mut().and_then(|s| s.show(frame, self.natives.get(&slot).copied(), options));
        let Some(id) = shown else {
            // can't be shown: from now on views come back as pixels
            log::warn!("render {slot:?}: a GPU-resident render can't be shown; rendering pixels");
            self.free_natives();
            self.screen = None;
            return false;
        };
        self.natives.insert(slot, id);
        self.native_sampling.insert(slot, (frame.clone(), options));
        if self.keep_pixels {
            self.native_frames.insert(slot, frame.clone());
        } else {
            self.native_frames.remove(&slot);
        }
        let (size, histogram) = ([frame.width, frame.height], rendered.histogram.clone());
        match self.textures.get_mut(&slot) {
            Some(t) => {
                t.show_native(id);
                t.full_res = full_res;
                t.first_pixel = None;
                t.look = look;
                t.key = r.key;
                t.photo = r.photo;
                t.size = size;
                t.histogram = Some(histogram);
                t.ms = ms;
                t.quick = None;
                t.slide_photo = r.slide_photo;
            }
            None => {
                // (`tex` is never drawn while `native` is set)
                let blank = egui::ColorImage::filled([1, 1], egui::Color32::BLACK);
                let tex = ctx.load_texture(format!("{slot:?}"), blank, egui::TextureOptions::LINEAR);
                let t = Tex {
                    look,
                    key: r.key,
                    photo: r.photo,
                    tex,
                    size,
                    histogram: Some(histogram),
                    ms,
                    quick: None,
                    full_res,
                    first_pixel: None,
                    pixels: None,
                    native: Some(id),
                    slide_photo: r.slide_photo,
                };
                self.textures.insert(slot, t);
            }
        }
        if slot == Slot::Main {
            self.last_main_ms = ms;
        }
        true
    }

    /// Remember (and log) a render that failed.
    fn note_failure(&mut self, session: &Session, slot: Slot, photo: PhotoId, key: u64, source: Option<&lightcraft_catalog::Source>, e: String) {
        if matches!(slot, Slot::Prefetch(_) | Slot::QuickAhead(_)) {
            // (a prefetch only prepares: its failure is no warning, but the trace says how it ended)
            self.decided(|| format!("{}: prefetch failed: {e}", render_subject(slot, photo, source)));
            return;
        }
        let message = render_failure_message(slot, photo, source, &e);
        self.warn_failure(slot, message);
        self.note_thumb_failure(slot, key, &e);
        // (the newest answer wins: an older online-only quick one no longer hides this error)
        if let Slot::Thumb(id) = slot {
            self.failed.remove(&Slot::ThumbQuick(id));
        }
        // (a file already known missing: its failures are dropped when it is found back)
        if photo_file_missing(&session.catalog, &session.media.availability, photo) {
            self.missing_failed.insert(photo);
        }
        self.failed.insert(slot, (key, e, self.catalog_rev, photo));
    }

    /// Turn finished jobs into textures. Returns true if anything changed.
    fn collect(&mut self, ctx: &egui::Context, session: &mut Session, inline_ms: f64) -> bool {
        let mut finished = self.take_finished(inline_ms);
        // A render can finish between polls, leaving no pending work once its result is collected.
        #[cfg(not(target_arch = "wasm32"))]
        if !finished.is_empty() {
            self.idle = None;
        }
        finished.retain(|(slot, r, ..)| !self.settle_preview(*slot, r, session));
        self.dispatch();
        let mut changed = false;
        for (mut slot, mut r, mut color, completed_look, full_res, ms) in finished {
            self.completed += 1;
            // the worker is done with a stand-in nobody owned any more: its memory is free again
            self.ahead_orphans.remove(&r.request_id);
            // made for another display profile than the one in use: obsolete
            if r.display.is_some_and(|id| Some(id) != self.display_id()) {
                self.decided(|| {
                    let source = session.catalog.photo(r.photo).map(|p| &p.source);
                    format!("{}: abandoned, made for another display profile", render_subject(slot, r.photo, source))
                });
                continue;
            }
            // Ignore obsolete pixels, failures and decoded sources, even for the same render key;
            // an interactive view still takes a superseded draft that is newer than what it
            // shows, and the source it decoded: a drag supersedes every request before it
            // finishes, and a source thrown away with them is decoded again for every tick.
            let (source, look) = if self.requests.get(&slot).map(|request| request.id) != Some(r.request_id) {
                if !self.is_newer_draft(slot, &r) {
                    self.discarded += 1;
                    let replaced = self.requests.contains_key(&slot);
                    self.decided(|| {
                        let why = if replaced { "a newer request replaced it" } else { "no longer wanted when it finished" };
                        let source = session.catalog.photo(r.photo).map(|p| &p.source);
                        format!("{}: abandoned, {why}", render_subject(slot, r.photo, source))
                    });
                    continue;
                }
                session.accept(&r);
                (None, completed_look) // retain the geometry of these pixels, never borrow the newer request’s identity
            } else {
                let request = self.requests.remove(&slot);
                self.ahead_cost.remove(&slot);
                let look = request.as_ref().and_then(|request| request.look);
                let source = request.and_then(|request| request.source);
                session.accept(&r);
                (source, look)
            };
            // (a look-ahead thumbnail asked for without the render to fall back to)
            let deferred = self.take_deferred_fallback(slot, r.request_id);
            if slot.is_view() {
                self.shown_ids.insert(slot, r.request_id);
            }
            // (results from an offload, which doesn't know the display profile: converted here)
            if self.convert_for_display(slot, &mut r) {
                color = None; // converted after the worker made its texture pixels
            }
            if self.pending.get(&slot).is_some_and(|p| p.0 == r.key) {
                self.pending.remove(&slot);
            }
            slot = self.stand_in_slot(slot, &r);
            if slot == Slot::Main && r.rendered.is_ok() {
                // (opening a photo downloads an online-only original: its grid cell can have its thumbnail now)
                self.retry_online_only(Some(r.photo));
            }
            // a render that stayed on the GPU: drawn from its texture
            if r.frame.is_some() && r.rendered.is_ok() {
                changed |= self.show_frame(ctx, slot, &r, look, full_res, ms);
                continue;
            }
            let rendered = match r.rendered {
                Ok(x) => {
                    self.failed.remove(&slot);
                    if let Slot::Thumb(id) | Slot::ThumbQuick(id) = slot
                        && !self.thumb_failure_stands(id)
                    {
                        self.thumb_failed_at.remove(&id);
                    }
                    // (a stand-in that comes back after the thumbnail itself is thrown away below)
                    let unused = matches!(slot, Slot::ThumbQuick(id) if self.textures.contains_key(&Slot::Thumb(id)));
                    self.decided(|| {
                        let source = source.as_ref().or_else(|| session.catalog.photo(r.photo).map(|p| &p.source));
                        let subject = render_subject(slot, r.photo, source);
                        if unused {
                            format!("{subject}: abandoned, the thumbnail itself came first")
                        } else {
                            format!("{subject}: produced in {ms:.0} ms")
                        }
                    });
                    x
                }
                Err(e) if e == lightcraft_engine::media::ONLINE_ONLY && self.online_only_is_stale(r.photo, r.request_id) => {
                    // asked before the original was fetched or its previews built: the grid asks again
                    self.decided(|| {
                        format!("{}: online only, but asked before it changed; asking again", render_subject(slot, r.photo, source.as_ref()))
                    });
                    self.failed.remove(&slot);
                    self.quick_tried.remove(&slot);
                    if let Slot::Thumb(id) = slot {
                        self.forget_quick_note(id);
                    }
                    continue;
                }
                Err(_) if deferred => {
                    self.leave_unreadable_preview(slot, r.photo, source.as_ref());
                    continue;
                }
                Err(e) => {
                    self.note_failure(session, slot, r.photo, r.key, source.as_ref(), e);
                    continue;
                }
            };
            if matches!(slot, Slot::Prefetch(_)) {
                continue;
            }
            if matches!(slot, Slot::CurveHistogram | Slot::HdrHistogram | Slot::Scopes) {
                changed |= self.keep_measurement(slot, r.photo, r.key, r.solved_upright, rendered);
                continue;
            }
            if let Slot::ThumbQuick(id) = slot {
                if self.textures.contains_key(&Slot::Thumb(id)) {
                    continue; // the real thumbnail won the race
                }
                if r.quick == Some(QuickSource::Cached) {
                    // the photo's own cached thumbnail: final
                    slot = Slot::Thumb(id);
                }
            }
            // (a photo's first thumbnail: not a render replacing its stand-in, nor one made again)
            let first_thumb = match slot {
                Slot::Thumb(id) | Slot::ThumbQuick(id) => self.thumbs_counted.insert((library_key(session), id)),
                _ => false,
            };
            if let Slot::Thumb(id) = slot {
                self.textures.remove(&Slot::ThumbQuick(id));
            }
            let img = &rendered.image;
            let color = color.unwrap_or_else(|| Arc::new(color_image(img)));
            let pixels = self.keep_pixels.then(|| RetainedPixels::new(slot, &color, self.host_mirrors_textures));
            let name = format!("{slot:?}");
            let options = self.texture_options(slot, full_res);
            let first_pixel = color.pixels.first().copied();
            // pixels again: the slot's GPU-resident texture is let go
            self.free_native(slot);
            match self.textures.get_mut(&slot) {
                Some(t) => {
                    t.tex.set(color, options);
                    t.native = None;
                    t.full_res = full_res;
                    t.first_pixel = first_pixel;
                    t.pixels = pixels;
                    t.look = look;
                    t.key = r.key;
                    t.photo = r.photo;
                    t.size = [img.width, img.height];
                    t.histogram = Some(rendered.histogram);
                    t.ms = ms;
                    t.quick = r.quick;
                    t.slide_photo = r.slide_photo;
                }
                None => {
                    let tex = ctx.load_texture(name, color, options);
                    self.textures.insert(
                        slot,
                        Tex {
                            look,
                            key: r.key,
                            photo: r.photo,
                            tex,
                            size: [img.width, img.height],
                            histogram: Some(rendered.histogram),
                            ms,
                            quick: r.quick,
                            full_res,
                            first_pixel,
                            pixels,
                            native: None,
                            slide_photo: r.slide_photo,
                        },
                    );
                }
            }
            if first_thumb {
                self.thumbs_made += 1;
            }
            // (a preview taken from the cache says nothing about how long a render takes)
            if slot == Slot::Main && r.quick.is_none() {
                self.last_main_ms = ms;
            }
            changed = true;
        }
        changed
    }

    /// Trim recycled buffers first, then clear stage caches after a longer idle period. Return the
    /// time until the next trim so it can run even when the UI has nothing else to repaint.
    #[cfg(not(target_arch = "wasm32"))]
    fn trim_when_idle(&mut self, now: Instant) -> Option<Duration> {
        // Keep the device copy of the original ready for the next pan in any zoom window.
        let windows = [Slot::Region, Slot::RegionBefore, Slot::CompareRegion(0), Slot::CompareRegion(1)];
        if !self.pending.is_empty() || windows.iter().any(|slot| self.textures.contains_key(slot)) {
            self.idle = None;
            return None;
        }
        let (since, next) = self.idle.get_or_insert((now, IdleTrim::Pool));
        let deadline = match next {
            IdleTrim::Pool => IDLE_TRIM,
            IdleTrim::Stages => IDLE_STAGE_TRIM,
            IdleTrim::Done => return None,
        };
        let elapsed = now.duration_since(*since);
        if elapsed < deadline {
            return Some(deadline - elapsed);
        }
        let wake = if elapsed >= IDLE_STAGE_TRIM {
            for cache in self.stages.values() {
                if cache.bytes() > 0 || lightcraft_engine::gpu::stage_bytes(cache) > 0 {
                    cache.clear();
                    self.stages_trimmed += 1;
                }
            }
            lightcraft_pipeline::haze::clear_cache();
            *next = IdleTrim::Done;
            None
        } else {
            *next = IdleTrim::Stages;
            Some(IDLE_STAGE_TRIM - elapsed)
        };
        lightcraft_engine::gpu::trim_pool(0);
        lightcraft_engine::memory::release();
        wake
    }

    /// Bytes the per-view stage caches (CPU images and GPU buffers) may hold together.
    pub fn stage_budget(&self) -> usize {
        #[cfg(test)]
        if let Some(b) = self.stage_budget_override {
            return b;
        }
        lightcraft_engine::memory::budget() / STAGE_BUDGET_SHARE
    }

    /// Clear stage caches, least useful first, until what they hold fits [`Self::stage_budget`].
    fn trim_stages(&mut self) {
        let sizes: Vec<(Slot, usize)> = self.stages.iter().map(|(slot, c)| (*slot, c.bytes() + lightcraft_engine::gpu::stage_bytes(c))).collect();
        for slot in stage_trim_order(&sizes, self.stage_budget()) {
            if let Some(c) = self.stages.get(&slot) {
                c.clear();
                self.stages_trimmed += 1;
            }
        }
    }

    /// What the renderer holds: per-view stage caches (CPU images and GPU buffers) and textures.
    pub fn memory(&self) -> serde_json::Value {
        let cpu: usize = self.stages.values().map(|s| s.bytes()).sum();
        let gpu: usize = self.stages.values().map(|s| lightcraft_engine::gpu::stage_bytes(s)).sum();
        let tex = self.textures.values().map(Tex::bytes).fold(0, usize::saturating_add);
        let copies = self.textures.values().filter_map(|t| t.pixels.as_ref()).map(RetainedPixels::bytes).fold(0, usize::saturating_add);
        serde_json::json!({
            "stageCaches": {"count": self.stages.len(), "cpuBytes": cpu, "gpuBytes": gpu, "budgetBytes": self.stage_budget(), "trimmed": self.stages_trimmed, "sharedSourceBytes": lightcraft_engine::gpu::shared_source_bytes(), "hazeMapBytes": lightcraft_pipeline::haze::cache_bytes()},
            "textures": {"count": self.textures.len(), "bytes": tex, "cpuCopyBytes": copies},
        })
    }

    /// CPU copies of all current textures by id (see [`Self::keep_pixels`]), including readbacks
    /// of GPU-resident views.
    pub fn cpu_textures(&self) -> HashMap<egui::TextureId, crate::softpaint::CpuTexture> {
        self.collect_cpu_textures(|_| true)
    }

    /// Restore only the textures a screenshot's meshes use.
    pub(crate) fn cpu_textures_for(&self, ids: &HashSet<egui::TextureId>) -> HashMap<egui::TextureId, crate::softpaint::CpuTexture> {
        self.collect_cpu_textures(|id| ids.contains(&id))
    }

    /// Whether `ids` names a GPU-resident view that `pixels` has no copy of (its read-back
    /// failed): a screenshot painted from `pixels` would lack that photo.
    pub(crate) fn lacks_gpu_pixels(&self, ids: &HashSet<egui::TextureId>, pixels: &HashMap<egui::TextureId, crate::softpaint::CpuTexture>) -> bool {
        self.textures.values().any(|t| t.native.is_some() && ids.contains(&t.id()) && !pixels.contains_key(&t.id()))
    }

    fn collect_cpu_textures(&self, include: impl Fn(egui::TextureId) -> bool) -> HashMap<egui::TextureId, crate::softpaint::CpuTexture> {
        self.textures
            .iter()
            .filter_map(|(slot, t)| {
                let id = t.id();
                if !include(id) {
                    return None;
                }
                let pixels = t.cpu_image().or_else(|| {
                    t.native?;
                    let frame = self.native_frames.get(slot)?;
                    Some(Arc::new(self.screen.as_ref()?.read(frame)?))
                })?;
                let options = self.texture_options(*slot, t.full_res);
                Some((id, crate::softpaint::CpuTexture { image: pixels, magnification: options.magnification, minification: options.minification }))
            })
            .collect()
    }

    /// Forget everything about `slot`: its texture, its queued job, and that its stand-in was asked
    /// for (so asking again makes it again).
    pub fn forget(&mut self, slot: Slot) {
        self.drop_queued(slot);
        self.orphan_ahead(slot);
        self.pending.remove(&slot);
        self.requests.remove(&slot);
        self.quick_tried.remove(&slot);
        self.release(slot);
    }

    /// Drop `slot`'s job if it is still queued (a running one finishes). Returns whether one was.
    pub fn drop_queued(&mut self, slot: Slot) -> bool {
        let dropped = self.pool.reprioritize(|s, p| if *s == slot { None } else { Some(p) });
        let before = self.queue.len();
        self.queue.retain(|q| q.slot != slot);
        let any = !dropped.is_empty() || self.queue.len() != before;
        if any {
            self.pending.remove(&slot);
            self.requests.remove(&slot);
        }
        any
    }

    /// Ask again for the thumbnails whose last answer was only that the original is online only and no picture of it
    /// was kept ([`lightcraft_engine::media::ONLINE_ONLY`]): a build of previews fills the thumbnail cache without
    /// changing the catalog, so the failure remembered for the unchanged catalog would keep the cell on its cloud.
    /// `photo`: only that photo's (it was just opened, so downloaded); `None`: every photo's.
    pub fn retry_online_only(&mut self, photo: Option<PhotoId>) {
        let slots: Vec<Slot> = self
            .failed
            .iter()
            .filter(|(_, f)| f.1 == lightcraft_engine::media::ONLINE_ONLY && photo.is_none_or(|p| f.3 == p))
            .map(|(s, _)| *s)
            .collect();
        match photo {
            None => self.online_only_retried_at = lightcraft_preview::next_tick(),
            Some(p) => {
                self.online_only_opened_at.insert(p, lightcraft_preview::next_tick());
            }
        }
        for slot in slots {
            self.failed.remove(&slot);
            self.quick_tried.remove(&slot);
            if let Slot::Thumb(id) = slot {
                let quick = Slot::ThumbQuick(id);
                if !self.pending.contains_key(&quick) {
                    self.quick_tried.remove(&quick);
                }
            }
        }
    }

    /// Whether an online-only answer to request `request_id` for `photo` predates the last retry that covers it.
    fn online_only_is_stale(&self, photo: PhotoId, request_id: u64) -> bool {
        request_id < self.online_only_retried_at.max(self.online_only_opened_at.get(&photo).copied().unwrap_or(0))
    }

    /// Drop the import review thumbnails (a new review, or the dialog closed).
    pub fn forget_imports(&mut self) {
        self.retain_import_tiles(&Default::default(), 0);
        self.import_pictures.clear();
        self.import_reads.clear();
        self.import_jobs.close();
    }

    /// Bytes of import thumbnails kept outside the view, and as many again of the pictures they are made from.
    fn import_kept(&self) -> usize {
        #[cfg(test)]
        if let Some(kept) = self.import_kept_override {
            return kept;
        }
        import_kept_bytes(lightcraft_engine::memory::budget())
    }

    /// Whether no import thumbnail waits or runs, those of tiles scrolled away included.
    #[cfg(test)]
    pub(crate) fn imports_done(&self) -> bool {
        self.import_jobs.lock().listed.is_empty()
    }

    /// The import tiles in view.
    #[cfg(test)]
    pub(crate) fn imports_in_view(&self) -> std::collections::HashSet<u32> {
        self.import_jobs.lock().in_view.clone()
    }

    /// Whether the picture read for import tile `tile` is kept.
    #[cfg(test)]
    pub(crate) fn import_picture_kept(&self, tile: u32) -> bool {
        self.import_reads.get(&tile).is_some_and(|read| self.import_pictures.dims(read.file).is_some())
    }

    /// How many import tiles' pictures at `largest` pixels are kept for certain (square ones take the most).
    pub fn import_tiles_kept(&self, largest: usize) -> usize {
        self.import_kept() / largest.saturating_mul(largest).saturating_mul(4).saturating_add(64)
    }

    /// Start no job until [`Self::order_imports`]: the thumbnails are asked for one by one, and a worker free meanwhile
    /// would take one from the bottom of the view.
    pub fn hold_imports(&self) {
        self.pool.hold();
    }

    /// Load the import thumbnails still queued in this order; the first `in_view` are the tiles in view. The pictures
    /// kept for these tiles are the last to go when there is no room for more, those in view last of all.
    pub fn order_imports(&mut self, order: &[u32], in_view: usize) {
        for read in order.iter().rev().filter_map(|i| self.import_reads.get(i)) {
            self.import_pictures.get_memory(read.file);
        }
        let priority = |at: usize| if at < in_view { IMPORT_PRIORITY } else { IMPORT_AHEAD_PRIORITY };
        self.pool.arrange(order.iter().enumerate().map(|(at, i)| (Slot::Import(*i), priority(at))));
        self.pool.release();
    }

    /// Keep the work for the import tiles near the viewport only, and the finished thumbnails of
    /// the tiles scrolled away while they fit [`import_kept_bytes`], nearest first: scrolling back
    /// shows them again instead of reading every file again, and a whole card's large thumbnails
    /// still don't accumulate.
    pub fn retain_imports(&mut self, keep: &std::collections::HashSet<u32>) {
        let kept = self.import_kept();
        self.import_pictures.set_mem_budget(kept);
        self.retain_import_tiles(keep, kept);
    }

    fn retain_import_tiles(&mut self, keep: &std::collections::HashSet<u32>, kept: usize) {
        let retained = |s: &Slot| !matches!(s, Slot::Import(i) if !keep.contains(i));
        self.pool.reprioritize(|s, p| retained(s).then_some(p));
        self.queue.retain(|q| retained(&q.slot));
        self.pending.retain(|s, _| retained(s));
        self.requests.retain(|s, _| retained(s));
        self.quick_tried.retain(|s, _| retained(s));
        self.failed.retain(|s, _| retained(s));
        // the tiles in view are a contiguous run of the grid (body.rs adds the tiles near the view as
        // one run of indices), so a tile's distance is how far it is from that run; were they ever
        // two runs, the tiles between them would count as in view (distance 0) and go last. Tiles at
        // the same distance on either side of the run go in no particular order (`sort_unstable`).
        let (first, last) = (keep.iter().min().copied(), keep.iter().max().copied());
        let distance = |i: u32| match (first, last) {
            (Some(first), _) if i < first => first - i,
            (_, Some(last)) if i > last => i - last,
            (Some(_), _) => 0,
            _ => u32::MAX,
        };
        let mut away: Vec<(u32, Slot, usize)> = self
            .textures
            .iter()
            .filter_map(|(s, t)| match s {
                Slot::Import(i) if !keep.contains(i) => Some((distance(*i), *s, t.bytes())),
                _ => None,
            })
            .collect();
        if away.iter().map(|a| a.2).fold(0usize, usize::saturating_add) <= kept {
            return;
        }
        away.sort_unstable_by_key(|a| a.0);
        let mut held = 0usize;
        for (_, slot, size) in away {
            held = held.saturating_add(size);
            if held > kept {
                self.textures.remove(&slot);
            }
        }
    }

    /// Drop thumbnails that aren't in `keep` (bounded memory for huge libraries), and queued
    /// thumbnail jobs for photos that scrolled out of `keep`. The pictures not in `keep` go once
    /// the thumbnails hold more than their share of the memory budget ([`Self::thumb_budget`]);
    /// the failures remembered for photos not in `keep` go once there are more than
    /// [`MAX_FAILED_THUMBS`] of them, and a failure forgotten takes with it the note that the
    /// stand-in was tried ([`Self::request_quick`] asks once for each job), so the photo is asked
    /// for again when it comes back on screen. None of it takes a photo something asked a
    /// thumbnail of in this frame or the last ([`Self::thumb_asked`]), its queued job included:
    /// the Print dialog's cells draw after the grid, which trims, and a cell whose job went would
    /// build and ask for a new one every frame.
    pub fn evict_thumbs(&mut self, keep: &std::collections::HashSet<PhotoId>) {
        self.evict_thumbs_within(keep, self.thumb_budget());
    }

    /// Note that something shows `id`'s thumbnail (every caller of `grid::request_thumb`).
    pub fn thumb_asked(&mut self, id: PhotoId) {
        self.thumbs_asked.insert(id);
        // (a view's ask takes the request over: it is no longer the look-ahead's to keep or cancel. What the
        // job holds stays noted: a request that replaces it counts it as let go while it runs)
        self.ahead_thumbnails.remove(&Slot::Thumb(id));
        self.ahead_thumbnails.remove(&Slot::ThumbQuick(id));
    }

    /// A frame was drawn: what was asked for in it is the frame before's now. The host's UI pass
    /// calls this once it is laid out for good. [`Self::poll`] doesn't: it also runs on the logic
    /// ticks of a hidden window, where no view draws, and counting those would age the asks away
    /// before the first frame drawn after the window comes back.
    pub fn frame_drawn(&mut self) {
        std::mem::swap(&mut self.thumbs_asked, &mut self.thumbs_asked_last);
        self.thumbs_asked.clear();
    }

    /// Photos with recent thumbnail requests in either window or thumbnail work in flight.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn thumbnail_photos_in_use(&self) -> impl Iterator<Item = PhotoId> + '_ {
        let pending = self.pending.keys().filter_map(|slot| match *slot {
            Slot::Thumb(id) | Slot::ThumbQuick(id) => Some(id),
            _ => None,
        });
        self.thumbs_asked.iter().chain(&self.thumbs_asked_last).chain(&self.second_grid).copied().chain(pending)
    }

    /// Drop unused grid and filmstrip textures and allow evicted stand-ins to be requested again.
    /// This leaves the render queues alone.
    pub(crate) fn release_unused_thumbnail_textures(&mut self, keep: impl Fn(&PhotoId) -> bool) {
        self.textures.retain(|s, _| !matches!(s, Slot::Thumb(id) | Slot::ThumbQuick(id) if !keep(id)));
        // Keep the note for a known failure so returning to the photo doesn't retry it.
        let failed = &self.failed;
        self.quick_tried.retain(|s, k| !matches!(s, Slot::ThumbQuick(id) if !keep(id)) || failed.get(s).map(|f| f.0) == Some(*k));
    }

    /// [`Self::evict_thumbs`] with the bytes the thumbnails may hold given (the tests ask for 0:
    /// every picture nothing shows goes).
    pub(crate) fn evict_thumbs_within(&mut self, keep: &std::collections::HashSet<PhotoId>, max_bytes: usize) {
        // (a photo something asked a thumbnail of in this frame or the last stays too: its job, its
        // picture and its failure)
        let (asked, last) = (std::mem::take(&mut self.thumbs_asked), std::mem::take(&mut self.thumbs_asked_last));
        let second_grid = std::mem::take(&mut self.second_grid);
        let shown = |id: &PhotoId| keep.contains(id) || second_grid.contains(id) || asked.contains(id) || last.contains(id);
        self.thumb_inputs.retain(|id, _| shown(id));
        let dropped = self.pool.reprioritize(|s, p| match s {
            Slot::Thumb(id) | Slot::ThumbQuick(id) if !shown(id) && p <= 11 => None,
            _ => Some(p),
        });
        for s in dropped {
            self.pending.remove(&s);
            let request = self.requests.remove(&s);
            self.quick_tried.remove(&s);
            self.decided(|| abandoned_line(s, request.as_ref(), "scrolled out of view before it started"));
        }
        let mut gone = Vec::new();
        let requests = &mut self.requests;
        let pending = &mut self.pending;
        self.queue.retain(|q| match q.slot {
            Slot::Thumb(id) if !shown(&id) && q.priority <= 10 => {
                pending.remove(&q.slot);
                gone.push((q.slot, requests.remove(&q.slot)));
                false
            }
            _ => true,
        });
        for (s, request) in gone {
            self.decided(|| abandoned_line(s, request.as_ref(), "scrolled out of view before it started"));
        }
        if self.thumb_bytes() > max_bytes {
            self.release_unused_thumbnail_textures(shown);
        }
        // A failure is remembered so that the grid, which asks every frame, doesn't send the same
        // unreadable file back to the decoder: the cells on screen keep theirs. A stand-in is asked
        // for once for each job (`quick_tried`), so the note goes with its failure: left behind, it
        // would keep the photo from being asked for again, with no failure left to say why. The
        // thumbnail's failure takes the stand-in's note too ([`Self::forget_quick_note`] says why).
        if self.failed_thumbs() > MAX_FAILED_THUMBS {
            let (quick_tried, pending) = (&mut self.quick_tried, &self.pending);
            self.failed.retain(|s, f| {
                let forget = matches!(s, Slot::Thumb(id) | Slot::ThumbQuick(id) if !shown(id));
                if forget && quick_tried.get(s) == Some(&f.0) {
                    quick_tried.remove(s);
                }
                if let Slot::Thumb(id) = s
                    && forget
                    && !pending.contains_key(&Slot::ThumbQuick(*id))
                {
                    quick_tried.remove(&Slot::ThumbQuick(*id));
                }
                !forget
            });
            let failed = &self.failed;
            self.thumb_failed_at.retain(|id, _| failed.contains_key(&Slot::Thumb(*id)) || failed.contains_key(&Slot::ThumbQuick(*id)));
            if !self.missing_failed.is_empty() {
                let failed_photos: std::collections::HashSet<_> = failed.values().map(|f| f.3).collect();
                self.missing_failed.retain(|id| failed_photos.contains(id));
            }
        }
        let (textures, pending, failed) = (&self.textures, &self.pending, &self.failed);
        self.embedded_thumbs.retain(|id, _| {
            let slot = Slot::ThumbQuick(*id);
            shown(id) || textures.contains_key(&slot) || pending.contains_key(&slot) || failed.contains_key(&slot)
        });
        self.second_grid = second_grid;
        self.thumbs_asked = asked;
        self.thumbs_asked_last = last;
    }

    /// Log a failed render as a warning. Thumbnails share a limit ([`WarnLimit`]): a folder whose
    /// files can't be read fails a thumbnail per cell, and the log keeps the first ones and one a
    /// second after them. The failures held back are still logged at debug level
    /// ([`Self::decided`]), and the next warning says how many there were ([`Self::warn_held_back`]
    /// when none comes). A view the person is looking at (the loupe, Compare, a slide) always warns.
    fn warn_failure(&mut self, slot: Slot, message: String) {
        let mut held_back = 0;
        if matches!(slot, Slot::Thumb(_) | Slot::ThumbQuick(_)) {
            match self.thumb_warnings.admit(crate::monotonic_ms()) {
                Admit::Warn { held_back: n } => held_back = n,
                Admit::Held => {
                    self.decided(|| format!("{message} (not a warning: the log has its share of thumbnail failures)"));
                    return;
                }
            }
        }
        let message = if held_back > 0 {
            format!("{message} (thumbnail failures not logged since the last warning: {held_back}; LIGHTCRAFT_LOG=debug logs each one)")
        } else {
            message
        };
        self.log_warning(message);
    }

    /// Once the thumbnail failures stop (an interval with none) after some went unlogged, say how
    /// many: the next warning would have, and none comes. The host calls [`Self::poll`] every
    /// frame. Wake it at the end of the interval if the window would otherwise idle.
    fn warn_held_back(&mut self, ctx: &egui::Context) {
        if self.thumb_warnings.held_back == 0 {
            return;
        }
        let now = crate::monotonic_ms();
        if let Some(held_back) = self.thumb_warnings.settle(now) {
            self.log_warning(format!("thumbnail failures not logged since the last warning: {held_back}; LIGHTCRAFT_LOG=debug logs each one"));
        } else if let Some(last) = self.thumb_warnings.at_ms
            && now.is_finite()
        {
            let remaining = FAILURE_WARN_INTERVAL_MS - (now - last).max(0.0);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining / 1000.0));
        }
    }

    fn log_warning(&mut self, message: String) {
        #[cfg(test)]
        self.failure_messages.push(message.clone());
        log::warn!("{message}");
    }

    /// Log a render decision at debug level: each request, and how it ended when it ended without
    /// a picture or a failure (failures stay warnings, but the thumbnail failures past the log's
    /// share, see [`WarnLimit`], are lines here). One "requested" line per request tells a
    /// file asked for 37 times from one asked once and failing inside (issue #2682). `line` is only
    /// built when the log takes debug lines (`LIGHTCRAFT_LOG=debug`, or
    /// `RUST_LOG=lightcraft_ui_egui::render=debug`), so the grid's requests cost nothing more otherwise.
    fn decided(&mut self, line: impl FnOnce() -> String) {
        if !logs_decisions() {
            return;
        }
        let line = line();
        log::debug!("{line}");
        #[cfg(test)]
        self.decisions.push(line);
    }

    /// Log a new request for `slot`, and first what becomes of the one it replaces while that one
    /// still waits: a queue holds one job per slot, so a newer render drops it, and the same render
    /// is only moved to the new priority. One already running says so when its result comes back.
    fn note_request(&mut self, slot: Slot, key: u64, priority: u32, what: &str, subject: impl FnOnce() -> String) {
        if !logs_decisions() {
            return;
        }
        let waiting = self.pending.get(&slot).map(|p| p.0).filter(|_| self.is_queued(slot));
        if waiting == Some(key) {
            let line = format!("{}: still waiting, moved to priority {priority}", subject());
            self.decided(|| line);
            return;
        }
        if waiting.is_some() {
            let line = abandoned_line(slot, self.requests.get(&slot), "a newer request replaced it before it started");
            self.decided(|| line);
        }
        let again = if self.failed.get(&slot).is_some_and(|f| f.0 == key) { " again after a failure" } else { "" };
        let line = format!("{}: {what}{again}", subject());
        self.decided(|| line);
    }

    /// Log each request in `which` that still waits in a queue as abandoned (`why`), before they are
    /// dropped. One already running says so once, when its result comes back unclaimed.
    fn abandon_pending(&mut self, which: impl Fn(&Slot) -> bool, why: &str) {
        if !logs_decisions() {
            return;
        }
        let mut slots: Vec<Slot> = self.pending.keys().copied().filter(|s| which(s) && self.is_queued(*s)).collect();
        slots.sort_by_key(|s| format!("{s:?}"));
        for s in slots {
            let line = abandoned_line(s, self.requests.get(&s), why);
            self.decided(|| line);
        }
    }
}

/// Whether render decisions are logged ([`Renderer::decided`]): the log takes debug lines from this
/// module, or a test is looking.
fn logs_decisions() -> bool {
    cfg!(test) || log::log_enabled!(log::Level::Debug)
}

/// Whether `id`'s file is known to be missing (its drive unplugged): unknown counts as there.
fn photo_file_missing(catalog: &lightcraft_catalog::Catalog, files: &lightcraft_engine::availability::Availability, id: PhotoId) -> bool {
    matches!(catalog.photo(id).map(|p| &p.source), Some(lightcraft_catalog::Source::File { path }) if files.is_offline(path))
}

/// How the log names a render: its slot, its photo and that photo's source, for every
/// catalog-backed render slot (#1890). Debug-format paths so whitespace/control characters cannot
/// forge another log entry.
fn render_subject(slot: Slot, photo: PhotoId, source: Option<&lightcraft_catalog::Source>) -> String {
    match source {
        Some(lightcraft_catalog::Source::File { path }) => format!("render {slot:?}, {photo:?}, file {path:?}"),
        Some(lightcraft_catalog::Source::Demo { scene }) => format!("render {slot:?}, {photo:?}, demo scene {scene}"),
        None => format!("render {slot:?}, {photo:?}, source unavailable"),
    }
}

/// Include the source identity in diagnostics ([`render_subject`]).
fn render_failure_message(slot: Slot, photo: PhotoId, source: Option<&lightcraft_catalog::Source>, error: &str) -> String {
    format!("{}: {error}", render_subject(slot, photo, source))
}

/// The log line for a request dropped before its result came back, named by the source it was
/// requested from. A grid slot names its photo; a view or slide slot shows whichever photo is open,
/// so its file names it.
fn abandoned_line(slot: Slot, request: Option<&Requested>, why: &str) -> String {
    let source = request.and_then(|r| r.source.as_ref());
    match (slot, source) {
        (Slot::Thumb(id) | Slot::ThumbQuick(id), _) => format!("{}: abandoned, {why}", render_subject(slot, id, source)),
        (_, Some(lightcraft_catalog::Source::File { path })) => format!("render {slot:?}, file {path:?}: abandoned, {why}"),
        (_, Some(lightcraft_catalog::Source::Demo { scene })) => format!("render {slot:?}, demo scene {scene}: abandoned, {why}"),
        (_, None) => format!("render {slot:?}: abandoned, {why}"),
    }
}

#[cfg(test)]
mod thumbnail_tests;

#[test]
fn lab_histogram_recovers_when_undo_reuses_a_good_frame() {
    use crate::{LightcraftApp, Services, headless::Headless};
    use serde_json::json;
    use std::time::Duration;

    let app = LightcraftApp::new(Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.view.ctx.enable_accesskit();
    let r = h.request("ui.set", json!({"view":"detail","right":"edit","histogramMode":"lab"}), Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
    let frame = h.app.renderer.scope_frame.as_ref().unwrap();
    let (photo, key) = (frame.photo, frame.key);
    let measured = |h: &Headless| {
        h.view.accesskit.as_ref().unwrap().nodes.iter().any(|(_, n)| n.description().is_some_and(|d| d.contains("L*") && d.contains("a*")))
    };
    assert!(measured(&h));

    // A failed edit leaves the previous frame in place. Undo can reuse that frame
    // without another successful render to displace the error.
    let renderer = &mut h.app.renderer;
    renderer.failed.insert(Slot::Scopes, (key.wrapping_add(1), "failed edit".into(), renderer.catalog_rev, photo));
    h.step();
    assert!(measured(&h), "the cached edit still has a valid Lab measurement");
}

#[test]
fn lab_and_plot_results_follow_the_frame_and_fail_on_their_own() {
    use crate::state::Scope;
    use lightcraft_engine::pipeline::OutputSpace::Srgb;
    let (photo, image) = (PhotoId(1), lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[255; 4]] });
    let mut r = Renderer::default();
    let frame = |key| Some(ScopeFrame { photo, key, space: Srgb, image: Arc::new(image.clone()), develop: Default::default(), upright: None });
    let measure = |key, plot, lab| ScopeOutcome::measure(photo, key, ScopeRequest { plot, lab }, Srgb, None, &image);
    let shown = |r: &Renderer| r.lab_measurement().map(|m| m.key);

    r.keep_scope_outcome(1, measure(1, None, true));
    r.keep_scope_outcome(2, measure(2, Some(Scope::Vectorscope), true));
    r.scope_frame = frame(2);
    assert_eq!(shown(&r), Some(2), "a newer edit measured under another plot");
    r.keep_scope_outcome(2, measure(2, Some(Scope::Waveform), false));
    r.measure_scopes = vec![Scope::Waveform];
    assert_eq!(shown(&r), Some(2), "the plot in front has no Lab data, another has this frame's");

    r.measure_lab = true;
    r.scope_frame = frame(3);
    let lab = lightcraft_raster::scope::LabHistogram::of(&image, &Srgb.scope_space());
    r.keep_scope_outcome(3, ScopeOutcome::of_parts(photo, 3, Srgb, None, Some((Scope::Waveform, Err("plot".into()))), Some(Ok(lab))));
    assert!(r.scope_measure_failed(Scope::Waveform) && !r.lab_measure_failed());
    assert_eq!(shown(&r), Some(3));
    assert_eq!(r.scope_measurement(Scope::Waveform).map(|m| m.key), Some(2), "the scope keeps its last plot");

    r.scope_frame = frame(4);
    let plot = ScopePlot::of(Scope::Waveform, Srgb, None, &image);
    r.keep_scope_outcome(4, ScopeOutcome::of_parts(photo, 4, Srgb, None, Some((Scope::Waveform, Ok(plot))), Some(Err("lab".into()))));
    assert!(r.lab_measure_failed() && !r.scope_measure_failed(Scope::Waveform));
    assert_eq!(r.scope_measurement(Scope::Waveform).map(|m| m.key), Some(4));
}

#[test]
fn forgetting_scopes_waits_for_the_worker_and_discards_its_outcome() {
    use crate::state::Scope::Waveform;
    use lightcraft_engine::pipeline::OutputSpace::Srgb;

    let (photo, key) = (PhotoId(1), 1);
    let image = Arc::new(lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[255; 4]] });
    let (tx, rx) = std::sync::mpsc::channel();
    let mut r = Renderer { scope_measuring: Some((Some(key), rx)), ..Default::default() };
    let ctx = egui::Context::default();

    r.forget_all();
    // A different library can reuse the same photo id and frame key.
    r.scope_frame = Some(ScopeFrame { photo, key, space: Srgb, image: image.clone(), develop: Default::default(), upright: None });
    r.measure_scopes = vec![Waveform];
    assert!(!r.advance_scope_measurement(&ctx));
    let stale = ScopeOutcome::measure(photo, key, ScopeRequest { plot: Some(Waveform), lab: false }, Srgb, None, &image);
    assert!(tx.send(stale).is_ok(), "the original receiver is still held");
    r.measure_scopes.clear();
    assert!(!r.advance_scope_measurement(&ctx));
    assert!(!r.measuring_scopes());
    assert!(r.scope_measurement(Waveform).is_none());
}

#[test]
fn a_plot_of_the_other_blending_preview_answer_does_not_replace_the_last_one() {
    use crate::state::Scope::Waveform;
    use lightcraft_engine::pipeline::OutputSpace::Srgb;

    let photo = PhotoId(1);
    let (normal, saturated) = (1, 2);
    let image = Arc::new(lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[255; 4]] });
    let measure = |key| ScopeOutcome::measure(photo, key, ScopeRequest { plot: Some(Waveform), lab: false }, Srgb, None, &image);
    let ctx = egui::Context::default();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut r = Renderer { measure_scopes: vec![Waveform], ..Default::default() };
    r.want_preview_state(Slot::Scopes, Some(normal), false);
    r.keep_scope_outcome(normal, measure(normal));
    // Alt is pressed, and its frame is still being measured when Alt is released
    r.want_preview_state(Slot::Scopes, Some(saturated), true);
    r.scope_frame = Some(ScopeFrame { photo, key: saturated, space: Srgb, image: image.clone(), develop: Default::default(), upright: None });
    r.scope_measuring = Some((Some(saturated), rx));
    r.want_preview_states(false);
    assert!(tx.send(measure(saturated)).is_ok());
    assert!(!r.advance_scope_measurement(&ctx));
    assert_eq!(r.scope_measurement(Waveform).map(|m| m.key), Some(normal), "the last plot stays");
    assert!(!r.measuring_scopes(), "the frame of the other answer is not measured again");
    // Alt is held again: the frame is wanted, so it is measured
    r.want_preview_states(true);
    r.advance_scope_measurement(&ctx);
    assert!(r.measuring_scopes());

    // the same while so many jobs still run that asking for one more forgets the answer of one that is over
    let (tx, rx) = std::sync::mpsc::channel();
    let mut r = Renderer { measure_scopes: vec![Waveform], ..Default::default() };
    r.keep_scope_outcome(normal, measure(normal));
    for running in 1..PREVIEW_ASKS_KEPT as u64 {
        r.want_preview_state(Slot::Scopes, Some(saturated + running), false);
    }
    r.want_preview_state(Slot::Scopes, Some(saturated), true);
    r.preview_ask_done(Slot::Scopes, saturated);
    r.scope_frame = Some(ScopeFrame { photo, key: saturated, space: Srgb, image: image.clone(), develop: Default::default(), upright: None });
    r.scope_measuring = Some((Some(saturated), rx));
    r.want_preview_state(Slot::Scopes, Some(0), true);
    r.want_preview_states(false);
    assert!(tx.send(measure(saturated)).is_ok());
    assert!(!r.advance_scope_measurement(&ctx));
    assert_eq!(r.scope_measurement(Waveform).map(|m| m.key), Some(normal), "the last plot stays with a full history");
}

#[test]
fn the_shown_frame_asked_for_again_while_another_is_awaited_keeps_its_preview_answer() {
    let photo = PhotoId(1);
    let (shown, awaited) = (1, 2);
    let image = Arc::new(lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[255; 4]] });
    let space = lightcraft_engine::pipeline::OutputSpace::Srgb;
    let mut r = Renderer::default();
    r.want_preview_state(Slot::Scopes, Some(shown), true);
    r.preview_ask_done(Slot::Scopes, shown);
    r.scope_frame = Some(ScopeFrame { photo, key: shown, space, image, develop: Default::default(), upright: None });
    r.pending.insert(Slot::Scopes, (awaited, 0));
    assert!(r.request_needed(Slot::Scopes, shown, 0), "it is rendered again");
    r.want_preview_state(Slot::Scopes, Some(shown), true);
    r.scope_frame = None;
    for later in 0..PREVIEW_ASKS_KEPT as u64 {
        r.want_preview_state(Slot::Scopes, Some(awaited + later), true);
    }
    r.want_preview_states(false);
    assert!(r.preview_superseded(Slot::Scopes, shown), "its render still runs");
}

#[test]
fn drawn_scopes_take_turns_and_a_failure_blocks_only_its_own() {
    use crate::state::Scope::{Vectorscope, Waveform};
    use lightcraft_engine::pipeline::OutputSpace::Srgb;
    let (photo, image) = (PhotoId(1), lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[255; 4]] });
    let frame = |key| Some(ScopeFrame { photo, key, space: Srgb, image: Arc::new(image.clone()), develop: Default::default(), upright: None });
    let ctx = egui::Context::default();
    // Waits for the worker under way; what it starts next is left running.
    let arrive = |r: &mut Renderer| {
        for _ in 0..10_000 {
            if r.advance_scope_measurement(&ctx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("no measurement arrived");
    };
    let mut r = Renderer { measure_scopes: vec![Vectorscope, Waveform], scope_frame: frame(1), ..Default::default() };
    r.advance_scope_measurement(&ctx);
    // a newer frame comes while each run works, as during a slider drag
    let mut order = Vec::new();
    for key in 2..6 {
        r.scope_frame = frame(key);
        arrive(&mut r);
        order.push(r.scope_measurements.last().and_then(|m| m.request.plot));
    }
    assert!(order.windows(2).all(|w| w[0] != w[1]), "neither is starved: {order:?}");

    let mut r = Renderer { measure_scopes: vec![Vectorscope, Waveform], scope_frame: frame(1), ..Default::default() };
    r.keep_scope_outcome(1, ScopeOutcome::of_parts(photo, 1, Srgb, None, Some((Vectorscope, Err("plot".into()))), None));
    r.advance_scope_measurement(&ctx);
    arrive(&mut r);
    assert!(r.scope_measure_failed(Vectorscope) && !r.scope_measure_failed(Waveform));
    assert_eq!(r.scope_measurement(Waveform).map(|m| m.key), Some(1), "the other is still measured");
    r.keep_scope_outcome(1, ScopeOutcome::of_parts(photo, 1, Srgb, None, Some((Waveform, Err("plot".into()))), None));
    assert!(r.scope_measure_failed(Vectorscope), "one failure does not forget the other");
    r.advance_scope_measurement(&ctx);
    assert!(!r.measuring_scopes(), "neither failing scope is tried again on that frame");
}

#[cfg(test)]
mod thumbnail_memory_tests;

#[cfg(test)]
mod stage_budget_tests {
    use super::*;

    const MB: usize = 1 << 20;

    #[cfg(not(target_arch = "wasm32"))]
    fn idle_test_texture(ctx: &egui::Context) -> Tex {
        let tex = ctx.load_texture("photo", egui::ColorImage::filled([8, 8], egui::Color32::GRAY), Default::default());
        Tex {
            look: None,
            key: 1,
            photo: PhotoId(1),
            tex,
            native: None,
            size: [8, 8],
            histogram: None,
            ms: 0.0,
            quick: None,
            full_res: false,
            first_pixel: Some(egui::Color32::GRAY),
            pixels: None,
            slide_photo: None,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn populated_stage_cache() -> Arc<StageCache> {
        let cache = Arc::new(StageCache::default());
        cache.keep_source(Some(Arc::new(lightcraft_raster::Rgb32f::new(8, 8))));
        cache
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn idle_trims_the_pool_then_the_stages_while_keeping_the_photo() {
        let ctx = egui::Context::default();
        let mut r = Renderer::default();
        let mut view = idle_test_texture(&ctx);
        view.native = Some(egui::TextureId::User(7));
        let (id, key) = (view.id(), view.key);
        r.textures.insert(Slot::Main, view);
        r.stages.insert(Slot::Main, populated_stage_cache());
        r.stages.insert(Slot::Hover, populated_stage_cache());
        r.stages.insert(Slot::Before, Arc::default());

        let start = Instant::now();
        assert_eq!(r.trim_when_idle(start), Some(IDLE_TRIM));
        assert_eq!(r.trim_when_idle(start + IDLE_TRIM), Some(IDLE_STAGE_TRIM - IDLE_TRIM));
        assert_eq!(r.stages_trimmed, 0, "the pool trim leaves the stages warm");
        assert!(r.stages[&Slot::Main].bytes() > 0);

        assert_eq!(r.trim_when_idle(start + IDLE_STAGE_TRIM), None, "the stage trim needs no further wake");
        assert!(r.stages.values().all(|cache| cache.bytes() == 0));
        assert_eq!(r.stages_trimmed, 2, "only populated caches were trimmed");
        assert_eq!(r.textures[&Slot::Main].id(), id);
        assert_eq!(r.wanted(Slot::Main), Some(key));
        assert_eq!(r.trim_when_idle(start + IDLE_STAGE_TRIM + IDLE_TRIM), None);
        assert_eq!(r.stages_trimmed, 2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn work_finished_between_idle_checks_restarts_the_idle_period() {
        use lightcraft_engine::slide_title::Title;

        let ctx = egui::Context::default();
        let mut session = Session::new();
        let mut r = Renderer { pool: JobPool::new(0), ..Default::default() };
        r.stages.insert(Slot::Main, populated_stage_cache());
        let start = Instant::now();
        let _ = r.trim_when_idle(start);
        let _ = r.trim_when_idle(start + IDLE_TRIM);

        r.request_title(Slot::SlidePreview, session.title_compose(Title::Intro, 8, 8), 1);
        assert_eq!(r.pool.run_inline(1), 1);
        assert!(r.collect(&ctx, &mut session, 0.0));
        assert!(r.pending.is_empty());

        let restart = start + IDLE_STAGE_TRIM;
        assert_eq!(r.trim_when_idle(restart), Some(IDLE_TRIM));
        assert!(r.stages[&Slot::Main].bytes() > 0);
        assert_eq!(r.trim_when_idle(restart + IDLE_STAGE_TRIM), None);
        assert_eq!(r.stages_trimmed, 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pending_work_and_zoom_windows_protect_stages() {
        let ctx = egui::Context::default();
        let mut r = Renderer::default();
        r.stages.insert(Slot::Main, populated_stage_cache());
        let mut now = Instant::now();

        let _ = r.trim_when_idle(now);
        r.pending.insert(Slot::Main, (1, 1));
        now += IDLE_STAGE_TRIM;
        assert_eq!(r.trim_when_idle(now), None);
        assert!(r.stages[&Slot::Main].bytes() > 0);
        r.pending.remove(&Slot::Main);

        for slot in [Slot::Region, Slot::RegionBefore, Slot::CompareRegion(1)] {
            assert_eq!(r.trim_when_idle(now), Some(IDLE_TRIM));
            r.textures.insert(slot, idle_test_texture(&ctx));
            now += IDLE_STAGE_TRIM;
            assert_eq!(r.trim_when_idle(now), None, "{slot:?} protects the zoom source");
            assert!(r.stages[&Slot::Main].bytes() > 0);
            r.release(slot);
        }
        assert_eq!(r.trim_when_idle(now), Some(IDLE_TRIM));
        assert_eq!(r.trim_when_idle(now + IDLE_STAGE_TRIM), None);
        assert_eq!(r.stages_trimmed, 1);
    }

    // Given views drawn from GPU-resident frames, freeing those frames (the screen can't show one any more) drops
    // the views that point at them, so they are rendered again as pixels; a view held as pixels stays
    #[test]
    fn freeing_gpu_frames_drops_the_views_drawn_from_them() {
        let ctx = egui::Context::default();
        let mut r = Renderer::default();
        let tex = |name: &str| ctx.load_texture(name, egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]), Default::default());
        let view = |tex, native| Tex {
            look: None,
            key: 1,
            photo: PhotoId(1),
            tex,
            native,
            size: [64, 48],
            histogram: None,
            ms: 0.0,
            quick: None,
            full_res: false,
            first_pixel: None,
            pixels: None,
            slide_photo: None,
        };
        r.textures.insert(Slot::Before, view(tex("before"), Some(egui::TextureId::User(7))));
        r.textures.insert(Slot::Compare(0), view(tex("compare"), Some(egui::TextureId::User(8))));
        r.textures.insert(Slot::Main, view(tex("main"), None));
        r.free_natives();
        assert!(!r.textures.contains_key(&Slot::Before), "its frame is gone");
        assert!(!r.textures.contains_key(&Slot::Compare(0)), "its frame is gone");
        assert!(r.textures.contains_key(&Slot::Main), "pixels stay");
    }

    /// A view slot switching from pixels to a GPU-resident texture lets go of its pixel image (it is never drawn
    /// while the native texture is set): before, the full-size image stayed in egui's texture manager.
    #[test]
    fn a_view_switching_to_a_gpu_texture_drops_its_pixel_image() {
        let ctx = egui::Context::default();
        let image = Arc::new(egui::ColorImage::filled([64, 48], egui::Color32::GRAY));
        let mut t = Tex {
            look: None,
            key: 1,
            photo: PhotoId(1),
            tex: ctx.load_texture("main", image.clone(), Default::default()),
            native: None,
            size: [64, 48],
            histogram: None,
            ms: 0.0,
            quick: None,
            full_res: false,
            first_pixel: None,
            pixels: Some(RetainedPixels::Shared(image)),
            slide_photo: None,
        };
        t.show_native(egui::TextureId::User(7));
        assert_eq!(t.tex.size(), [1, 1], "the pixel image is released");
        assert_eq!((t.native, t.pixels.is_none()), (Some(egui::TextureId::User(7)), true));
        t.show_native(egui::TextureId::User(8));
        assert_eq!((t.native, t.tex.size()), (Some(egui::TextureId::User(8)), [1, 1]));
    }

    // Given stage caches within the budget, nothing is cleared
    #[test]
    fn nothing_is_trimmed_within_the_budget() {
        let sizes = [(Slot::Main, 300 * MB), (Slot::Region, 100 * MB)];
        assert_eq!(stage_trim_order(&sizes, 512 * MB), vec![]);
    }

    // Given too much held, the caches nothing is looking at go first (a hover render's, a compare
    // tile's: rebuilt cheaply), the least useful first, and only as many as needed
    #[test]
    fn the_idle_caches_go_first_and_only_as_many_as_needed() {
        let sizes =
            [(Slot::Main, 300 * MB), (Slot::Hover, 100 * MB), (Slot::Second, 80 * MB), (Slot::Compare(0), 60 * MB), (Slot::Compare(1), 60 * MB)];
        // 600 held, 500 allowed: the hover render's 100 is enough
        assert_eq!(stage_trim_order(&sizes, 500 * MB), vec![Slot::Hover]);
        // 400 allowed: the compare tiles' too (380 left), then, at 350, the second window's
        assert_eq!(stage_trim_order(&sizes, 400 * MB), vec![Slot::Hover, Slot::Compare(0), Slot::Compare(1)]);
        assert_eq!(stage_trim_order(&sizes, 350 * MB), vec![Slot::Hover, Slot::Compare(0), Slot::Compare(1), Slot::Second]);
    }

    // Given the open photo's views over the budget, they are not trimmed: they are what a slider
    // drag reuses on every tick, and clearing them every frame costs far more than the memory
    // (issue #323 review: 3.6x slower drags on a 2800 px canvas). They are counted and reported,
    // and only a runaway (more than HARD_FACTOR times the budget) cuts the window and before
    // caches, never the whole-frame view's.
    #[test]
    fn the_open_photos_views_are_trimmed_only_in_a_runaway_and_never_the_whole_frame() {
        let views = [(Slot::Main, 400 * MB), (Slot::Region, 500 * MB), (Slot::RegionBefore, 500 * MB), (Slot::Before, 100 * MB)];
        assert_eq!(stage_trim_order(&views, 400 * MB), vec![], "1.5 GB against a 400 MB budget is a busy Before/After, not a runaway");
        // against a 100 MB budget (HARD_FACTOR 4 = 400 MB) it is: the before side goes first, then the window
        assert_eq!(stage_trim_order(&views, 100 * MB), vec![Slot::RegionBefore, Slot::Before, Slot::Region]);
        let mut with_idle = views.to_vec();
        with_idle.push((Slot::Hover, 50 * MB));
        assert_eq!(stage_trim_order(&with_idle, 400 * MB), vec![Slot::Hover]);
        // a whole-frame view of any size stays
        assert_eq!(stage_trim_order(&[(Slot::Main, 9000 * MB)], MB), vec![]);
    }

    // Given caches of slots that hold nothing, they are never "trimmed"
    #[test]
    fn empty_caches_are_left_alone() {
        assert_eq!(stage_trim_order(&[(Slot::Hover, 0), (Slot::Second, 900 * MB)], 100 * MB), vec![Slot::Second]);
    }

    /// The scrolled-away import thumbnails kept are a share of the memory budget, as the stage
    /// caches' are: a small budget (down to `memory::set_budget`'s 64 MiB, or WASM's) keeps few.
    #[test]
    fn import_thumbnails_kept_follow_the_memory_budget() {
        for budget in [64usize << 20, 256 << 20, 3 << 29] {
            let kept = import_kept_bytes(budget);
            assert!(kept <= budget / 8, "{kept} bytes kept under a budget of {budget}");
            assert!(kept >= budget / 16, "{kept} bytes kept under a budget of {budget}");
        }
    }

    // Given real stage caches over the budget, the renderer clears them (the open photo's last)
    #[test]
    fn the_renderer_trims_real_stage_caches() {
        use lightcraft_engine::pipeline::{RenderRequest, SourceInfo, render_cached};
        let src = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(320, 240, |x, y| [x as f32 / 320.0, y as f32 / 240.0, 0.3]));
        let mut r = Renderer::default();
        for slot in [Slot::Main, Slot::Hover] {
            let cache: Arc<StageCache> = Default::default();
            let mut s = lightcraft_engine::develop::DevelopSettings::default();
            s.effects.clarity = 50.0;
            render_cached(&src, &SourceInfo::default(), &s, &RenderRequest::fit(320, 240), &cache);
            assert!(cache.bytes() > 0);
            r.stages.insert(slot, cache);
        }
        let total: usize = r.stages.values().map(|c| c.bytes()).sum();
        r.stage_budget_override = Some(total * 3 / 4);
        r.trim_stages();
        assert_eq!(r.stages[&Slot::Hover].bytes(), 0, "the hover render's cache went");
        assert!(r.stages[&Slot::Main].bytes() > 0, "the open photo's stayed");
        assert_eq!(r.stages_trimmed, 1);
        r.stage_budget_override = Some(0);
        r.trim_stages();
        assert!(r.stages[&Slot::Main].bytes() > 0, "the open photo's view is never trimmed");
        r.trim_stages();
        assert_eq!(r.stages_trimmed, 1, "and nothing is trimmed again");
    }

    // The renderer counts and trims what it holds, and says so
    #[test]
    fn the_renderer_reports_its_stage_budget() {
        let r = Renderer::default();
        let m = r.memory();
        assert!(m["stageCaches"]["budgetBytes"].as_u64().unwrap() > 0, "{m}");
        assert_eq!(m["stageCaches"]["trimmed"], 0);
        assert!(m["stageCaches"]["sharedSourceBytes"].is_u64(), "the one device copy of a big original is reported: {m}");
    }
}

#[cfg(test)]
mod color_image_tests {
    use super::*;

    // The texture a render becomes is what egui would make of its bytes, whatever the alpha
    #[test]
    fn the_fast_conversion_equals_eguis() {
        let img = lightcraft_raster::Rgba8::from_fn(37, 29, |x, y| {
            let a = match (x + y) % 5 {
                0 => 0,
                1 => 17,
                2 => 128,
                _ => 255,
            };
            [(x * 7) as u8, (y * 9) as u8, (x * y) as u8, a]
        });
        let want = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes());
        let got = color_image(&img);
        assert_eq!(got.size, want.size);
        assert_eq!(got.pixels, want.pixels);
    }

    // Given a finished render, the worker hands back its texture pixels with it (the UI thread no
    // longer converts a 10 MP window on every slider step); a failed render has none
    #[test]
    fn the_worker_converts_the_texture_pixels() {
        let image = lightcraft_raster::Rgba8::from_fn(5, 3, |x, y| [(x * 40) as u8, (y * 80) as u8, 7, 255]);
        let result = |rendered| RenderResult {
            request_id: 1,
            source_key: None,
            last_read: 0,
            photo: PhotoId(1),
            level: lightcraft_engine::SourceLevel::Preview,
            key: 1,
            rendered,
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            frame: None,
            slide_photo: None,
            decoded: None,
            solved_upright: None,
        };
        let histogram = Histogram::of_srgb8(&image);
        let ok = Renderer::run_for(|| result(Ok(lightcraft_pipeline::Rendered { image: image.clone(), histogram, deep: None, alpha: None })), &None);
        assert_eq!(ok.color.map(|c| c.pixels.clone()), Some(color_image(&image).pixels));
        let failed = Renderer::run_for(|| result(Err("unreadable".into())), &None);
        assert!(failed.color.is_none());
    }

    #[test]
    fn an_empty_image_is_an_empty_texture() {
        let img = lightcraft_raster::Rgba8::new(0, 0);
        assert!(color_image(&img).pixels.is_empty());
    }
}

/// Which library `session` has open, for [`Renderer::thumbs_made`]: a hash of its folder (the same
/// library opened again is the same), 0 with none.
fn library_key(session: &Session) -> u64 {
    use std::hash::{Hash, Hasher};
    let Some(lib) = session.library.as_ref() else { return 0 };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    lib.dir.hash(&mut h);
    h.finish()
}
