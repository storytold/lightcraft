//! The LightCraft develop pipeline (CPU reference implementation).
//!
//! Input: a scene-referred, linear Rec.2020 source image (already EXIF-oriented) at any resolution
//! (full size or a proxy), plus [`DevelopSettings`]. Output: a display-encoded sRGB image at the
//! requested size, and its histogram.
//!
//! Stage order (see `docs/pipeline.md`):
//! 1. geometry — user orientation, lens corrections (distortion, CA, vignetting), perspective, crop +
//!    straighten, flips; one resample at output resolution; then defringe
//! 2. scene-linear — Convert Negative (a film scan to a positive, [`negative`]), white balance, exposure, dehaze, local tone (highlights/shadows), texture,
//!    clarity, local adjustments (masks)
//! 3. tone map — contrast / whites / blacks filmic curve on luminance, highlight desaturation
//! 4. colour — colour mixer, Point Color, vibrance, saturation, local hue, B&W, colour grading (OkLCh)
//! 5. display — gamut map to the output space (sRGB unless [`RenderRequest::space`] says otherwise), encode, tone curves (parametric + point), vignette, grain
//!    (from process V18 the tone curves and Whites run between 3 and 4 instead: [`curve_stage`])
//!
//! Spatial parameters are specified relative to the image's long edge, so a 400 px preview and a
//! 60 MP export look alike.
//!
//! Exposure is a gain, so the spatial stages run on the un-exposed image and the per-pixel stage
//! applies it (filters on log luminance are shift-equivariant: identical result). With
//! [`render_cached`] each stage's output is reused while its inputs are unchanged ([`StageCache`]):
//! dragging a tone, colour or exposure slider re-runs only the per-pixel stage.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod auto;
pub mod blemish;
mod bridge;
pub mod colorops;
pub mod crystal;
pub mod cull;
pub mod curve;
pub mod curve_input;
pub mod curve_stage;
#[rustfmt::skip]
mod curve_stage_model;
pub mod dust;
pub mod finish;
pub mod geometry;
pub mod glow;
pub mod lens_blur;
pub mod light_v3;
// generated (`light_v3_params.rs`), kept in its own compact layout
#[rustfmt::skip]
pub mod light_v3_params;
pub mod local;
pub mod local_tone;
pub mod lut;
pub mod mask_space;
pub mod masks;
pub mod negative;
pub mod nrc_joint;
pub mod optics;
pub mod output;
pub mod profiles;
pub mod proraw;
pub mod redeye;
pub mod spots;
pub mod straighten;
pub mod tone;
pub mod transform;
pub mod upright;
pub mod visualize;

pub use curve::{PARAM_AMOUNTS, PARAM_LUT, ParametricCurve};
pub use curve_stage::ParametricGraph;
pub use output::{DeepImage, DeepSamples, DisplaySpace, OutputDepth, OutputSpace, OutputTrc, Proof, ProofLut, proof_profile, register_proof_profile};
pub use visualize::{MaskView, Overlay};

use lightcraft_develop::DevelopSettings;
use std::any::Any;
use std::borrow::Cow;
use std::sync::{Arc, Mutex, Weak};

use lightcraft_raster::{Histogram, Plane, Rgb32f, Rgba8, par_rows};

pub use tone::ToneMap;

/// A raw source's own colour model, for white balance: like Lightroom, a white balance
/// re-evaluates the camera's colour matrices at the chosen white (camera-space white balance, DNG
/// spec ch. 6) instead of adapting the as-shot rendering ([`local::wb_matrix_for`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CameraColor {
    /// The file's colour tags (its profile look left out: it is applied at load).
    pub tags: lightcraft_raw::ColorData,
    /// The white the source pixels were developed for.
    pub developed_for: lightcraft_color::Xy,
}

impl CameraColor {
    /// Retained camera model and heap tables, including spare vector capacity. Charge shared
    /// models conservatively to each cached source so independent decodes cannot evade eviction.
    pub fn bytes(&self) -> usize {
        let p = &self.tags.profile;
        let tables = p
            .hue_sat_map
            .iter()
            .flatten()
            .chain(p.look_table.iter())
            .fold(0_usize, |n, t| n.saturating_add(t.data.capacity().saturating_mul(std::mem::size_of::<[f32; 3]>())));
        std::mem::size_of::<Self>()
            .saturating_add(tables)
            .saturating_add(p.tone_curve.as_ref().map_or(0, |t| t.points.capacity().saturating_mul(std::mem::size_of::<[f32; 2]>())))
            .saturating_add(p.gain_table_map.as_ref().map_or(0, |m| m.gains.capacity().saturating_mul(std::mem::size_of::<f32>())))
            .saturating_add(self.tags.kelvin_presets.as_ref().map_or(0, |p| p.bytes()))
    }
}

/// Facts about the source the settings are interpreted against.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceInfo {
    /// Lens corrections embedded in the file (DNG opcodes), relative to the EXIF-oriented source.
    pub lens: Option<lightcraft_develop::EmbeddedLens>,
    /// Raw sources use absolute Kelvin white balance; rendered sources use a relative scale around
    /// their as-shot white.
    pub raw: bool,
    pub as_shot_temp: f64,
    pub as_shot_tint: f64,
    /// No measured camera illuminant: WB adjustments are relative to the camera's rendered look.
    pub relative_wb: bool,
    /// The Kelvin scale comes from matrices measured for the camera model, not from the file: before those were
    /// used for white balance, this source was edited on the relative scale (6500 K / 0 = as shot), so settings
    /// without a [`lightcraft_develop::WbScale`] are read that way ([`local::legacy_to_kelvin`]).
    pub legacy_relative_wb: bool,
    /// The camera's colour model (raw files with a colour matrix); `None`: white balance adapts
    /// the developed pixels (Bradford, linear Rec.2020).
    pub camera_color: Option<Arc<CameraColor>>,
    pub camera_tone: Option<tone::CameraTone>,
    /// Segmentation mattes stored in the file (DNG semantic masks): AI masks use them.
    pub mattes: Option<Arc<masks::Mattes>>,
    /// The raw's own local tone mapping (DNG `ProfileGainTableMap`), rendered only when the
    /// photo's Profile option asks for it ([`local_tone`]).
    pub local_tone: Option<Arc<local_tone::LocalTone>>,
    /// Apple ProRAW's profile tone curve and the file facts Lightroom's tone chain needs: the one
    /// camera that chain was measured on, so the only source that takes it ([`proraw::active`]).
    pub proraw: Option<Arc<proraw::ProRawTone>>,
    /// Long edge (px) of the original photo, when the source handed to the renderer is a smaller
    /// copy of it (the app's thumbnail and preview levels); `None`: the source is the original.
    /// Noise reduction sizes its radii in the original's pixels ([`Plan::detail_scale`]), so a
    /// preview looks like the full-size render scaled down (issue #960).
    pub native_long: Option<usize>,
}

impl Default for SourceInfo {
    fn default() -> Self {
        Self {
            raw: false,
            as_shot_temp: 6500.0,
            as_shot_tint: 0.0,
            lens: None,
            relative_wb: false,
            legacy_relative_wb: false,
            camera_color: None,
            camera_tone: None,
            mattes: None,
            local_tone: None,
            proraw: None,
            native_long: None,
        }
    }
}

/// How a render shrinks its source to the output size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Downscale {
    /// Mitchell–Netravali: soft, no visible ringing. Previews and thumbnails.
    #[default]
    Smooth,
    /// Lanczos-3: keeps the detail a smaller output can hold, as a dedicated downscale does
    /// (exports, #2970). Its slight overshoot at hard edges stays below the output sharpening's.
    Sharp,
}

impl Downscale {
    pub fn filter(self) -> lightcraft_raster::resample::Filter {
        match self {
            Downscale::Smooth => lightcraft_raster::resample::Filter::Mitchell,
            Downscale::Sharp => lightcraft_raster::resample::Filter::Lanczos3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Quality {
    /// Interactive drags: skips the most expensive refinements.
    Draft,
    #[default]
    Full,
}

#[derive(Clone, Copy, Debug)]
pub struct RenderRequest {
    /// Output must fit in `max_w × max_h` (aspect preserved).
    pub max_w: usize,
    pub max_h: usize,
    /// The box is the final export size, already fitted against the full-resolution photo.
    /// Reduced decode proxies must not fit it a second time.
    pub exact_size: bool,
    pub quality: Quality,
    /// Show the crop frame's content only (true) or the whole uncropped image (crop tool active).
    pub apply_crop: bool,
    /// A diagnostic view drawn over the result (e.g. Point Color's "visualize range").
    pub overlay: Overlay,
    /// Colour space of the result (exports; previews stay sRGB).
    pub space: OutputSpace,
    /// Sample format: 8-bit only, or also a 16-bit / linear float [`Rendered::deep`] (exports).
    pub depth: OutputDepth,
    /// Soft proofing (a proof against an output-device profile renders on the CPU; see [`Proof`]).
    pub proof: Option<Proof>,
    /// Render only this window of the output that `max_w × max_h` describes (a zoomed view):
    /// the result is that window's pixels, as in the whole render. See [`PixelWindow`].
    pub window: Option<PixelWindow>,
    /// Previews for a monitor with a display profile: render 8-bit into its primaries instead of
    /// `space` (see [`DisplaySpace`]; ignored by deep renders).
    pub display: Option<DisplaySpace>,
    /// Filter of the downscale to the output size.
    pub downscale: Downscale,
}

/// A window of the (virtual) full output, in its pixels: what a zoomed view needs, rendered
/// without materializing the whole frame. The output frame is the one `max_w × max_h` fits, after
/// crop, straighten and flips, as drawn. Out-of-range windows are clamped into it. Spatial stages
/// (clarity, dehaze, sharpening…) read their neighbours, so ask for a margin around what is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelWindow {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl PixelWindow {
    /// This window inside a `full_w × full_h` frame: at least one pixel, wholly inside.
    pub fn clamped(self, full_w: usize, full_h: usize) -> PixelWindow {
        let (fw, fh) = (full_w.max(1), full_h.max(1));
        let x = self.x.min(fw - 1);
        let y = self.y.min(fh - 1);
        PixelWindow { x, y, w: self.w.clamp(1, fw - x), h: self.h.clamp(1, fh - y) }
    }
}

/// The longest output side a render may be asked for (TIFF/PNG/JPEG all fit within it).
pub const MAX_OUTPUT_SIDE: usize = 65_535;
/// The most output pixels a render may be asked for (the box it fits into, ≈ 1.07 Gpx).
pub const MAX_OUTPUT_PIXELS: usize = 1 << 30;

/// Rejects an output box past [`MAX_OUTPUT_SIDE`] or [`MAX_OUTPUT_PIXELS`] before anything is
/// sized from it.
pub fn check_output_size(max_w: usize, max_h: usize) -> Result<(), String> {
    let pixels = max_w.checked_mul(max_h);
    if max_w > MAX_OUTPUT_SIDE || max_h > MAX_OUTPUT_SIDE || pixels.is_none_or(|n| n > MAX_OUTPUT_PIXELS) {
        return Err(format!("output size {max_w}×{max_h} is too large (at most {MAX_OUTPUT_SIDE} px per side and {MAX_OUTPUT_PIXELS} pixels)"));
    }
    Ok(())
}

/// Fails when a visible brush mask holds more dabs than its budget ([`masks::MAX_STROKE_DABS`]) at this render's
/// output size: the render would otherwise skip its later strokes and show a wrong mask.
pub fn check_brush_budget(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Result<(), String> {
    let brush =
        |m: &lightcraft_develop::Mask| m.visible && m.components.iter().any(|c| matches!(c.shape, lightcraft_develop::MaskShape::Brush { .. }));
    if !s.masks.iter().any(brush) {
        return Ok(());
    }
    let p = plan(src, info, s, req);
    for m in s.masks.iter().filter(|m| brush(m)) {
        for c in &m.components {
            if let lightcraft_develop::MaskShape::Brush { strokes } = &c.shape
                && masks::brush_over_budget(strokes, &p.frame.for_mask(m.on_photo), p.w, p.h)
            {
                return Err(format!("mask \"{}\": the brush strokes hold more than {} dabs at this size", m.name, masks::MAX_STROKE_DABS));
            }
        }
    }
    Ok(())
}

impl RenderRequest {
    pub fn fit(max_w: usize, max_h: usize) -> Self {
        Self {
            max_w,
            max_h,
            exact_size: false,
            quality: Quality::Full,
            apply_crop: true,
            overlay: Overlay::None,
            space: OutputSpace::Srgb,
            depth: OutputDepth::U8,
            proof: None,
            window: None,
            display: None,
            downscale: Downscale::Smooth,
        }
    }

    /// Render to a final size calculated from the original photo, even from a rounded proxy.
    pub fn exact(width: usize, height: usize) -> Self {
        Self { exact_size: true, ..Self::fit(width, height) }
    }

    /// The output size for `frame`. An exact box stands against a proxy that only rounds the photo's
    /// shape differently; a source of another shape (a raw's embedded preview) is fitted, not stretched.
    fn size(&self, frame: &geometry::Frame) -> (usize, usize) {
        let fitted = frame.fit(self.max_w, self.max_h);
        let exact = (self.max_w.max(1), self.max_h.max(1));
        let near = |a: usize, b: usize| a.abs_diff(b) <= b / 64 + 1;
        if self.exact_size && near(fitted.0, exact.0) && near(fitted.1, exact.1) { exact } else { fitted }
    }
}

pub struct Rendered {
    /// The result, 8-bit (for deep renders: `deep` reduced to 8 bits, display-encoded).
    pub image: Rgba8,
    pub histogram: Histogram,
    /// The high-bit-depth result when [`RenderRequest::depth`] asks for one.
    pub deep: Option<DeepImage>,
}

/// Everything the per-pixel stage needs, precomputed at output resolution.
///
/// The image and planes are computed *before exposure* (so they can be reused while exposure is
/// dragged): the per-pixel stage multiplies the image by `gain` and shifts log planes by `ev`.
/// Spatial filters on log luminance are shift-equivariant, so this equals filtering after exposure.
pub(crate) struct Prepared {
    pub img: Arc<Rgb32f>,
    /// Log2 luminance relative to middle grey (before exposure: add `ev`).
    pub log_l: Arc<Plane>,
    pub base: Arc<Plane>,
    pub clarity_blur: Option<Arc<Plane>>,
    pub texture_blur: Option<Arc<Plane>>,
    /// Log luminance blurred at the sharpen radius (the pixel-scale band sharpening boosts).
    pub sharpen_blur: Option<Arc<Plane>>,
    pub dark: Option<Arc<Plane>>,
    /// Blurred chromaticity (`rgb / Y`) for local Moiré / Noise.
    pub chroma_blur: Option<Arc<Rgb32f>>,
    /// Airlight of `dark` (before exposure).
    pub air: f32,
    pub masks: Vec<masks::Evaluated>,
    /// Output pixels per unit of the source long edge.
    pub px_per_long: f64,
}

/// Output size for a source of `src_w × src_h` under `s`, fitting `max_w × max_h`.
pub fn output_size(src_w: usize, src_h: usize, s: &DevelopSettings, req: &RenderRequest) -> (usize, usize) {
    req.size(&geometry::Frame::new(src_w, src_h, s, req.apply_crop))
}

/// Size of the cropped output of a `src_w × src_h` source under `s` at the source's own resolution
/// (what a full-size export produces).
pub fn native_output_size(src_w: usize, src_h: usize, s: &DevelopSettings) -> (f64, f64) {
    geometry::Frame::new(src_w, src_h, s, true).native_size()
}

/// The geometric frame `render` uses for `src` (lens data, automatic CA estimate included).
pub fn frame_for(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, apply_crop: bool) -> geometry::Frame {
    let mut frame = geometry::Frame::with_lens(src.width, src.height, s, apply_crop, info.lens.as_ref());
    if s.optics.remove_ca && s.section_enabled("optics") {
        frame.add_lateral_ca(optics::estimate_lateral_ca(src));
        if apply_crop {
            // The estimated CA moves the colour planes too: keep the crop inside every one of them.
            frame.constrain_to_image(s.geometry.constrain_crop);
        }
    }
    frame
}

/// Intermediate results of recent renders of one view, reused by [`render_cached`].
///
/// Each stage is keyed by exactly the inputs it depends on: the resampled source by the source
/// buffer, framing and output size; the white-balanced, retouched, denoised image by those plus
/// white balance, spots and noise reduction; each spatial plane by that plus its own radius. So a
/// tone or colour slider drag (or exposure) re-runs only the per-pixel stage, a clarity drag skips
/// resampling and noise reduction, and so on. Holds the last few output sizes (a draft-size and a
/// full-size render of the same view both stay warm).
pub struct StageCache {
    entries: Mutex<Vec<CacheEntry>>,
    capacity: usize,
    /// Another renderer's per-view state (the GPU renderer keeps its device-resident stages here).
    ext: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
    /// A source made for this view's renders that nothing else keeps (AI Defringe's corrected
    /// picture): held here so the view's renders keep finding their stages; counted by
    /// [`Self::bytes`], dropped by [`Self::clear`].
    kept: Mutex<Option<Arc<Rgb32f>>>,
}

impl Default for StageCache {
    fn default() -> Self {
        StageCache { entries: Mutex::new(Vec::new()), capacity: 2, ext: Mutex::new(None), kept: Mutex::new(None) }
    }
}

impl StageCache {
    /// Drop everything (e.g. when memory is needed).
    pub fn clear(&self) {
        self.lock().clear();
        *self.ext.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.kept.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Keep `source` alive with this view (replacing the one kept before), or keep none. For a
    /// source made per render that only weak memos point at, so it lives as long as the view shows it.
    pub fn keep_source(&self, source: Option<Arc<Rgb32f>>) {
        *self.kept.lock().unwrap_or_else(|e| e.into_inner()) = source;
    }

    /// Per-view state of type `T` kept alongside this cache (created on first use). Lets another
    /// renderer of the same view (e.g. `lightcraft-gpu`) keep its own stage cache with this one.
    pub fn extension<T: Any + Send + Sync + Default>(&self) -> Arc<T> {
        let mut g = self.ext.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.as_ref()
            && let Ok(t) = e.clone().downcast::<T>()
        {
            return t;
        }
        let t = Arc::new(T::default());
        *g = Some(t.clone());
        t
    }

    /// The per-view state of type `T` if there is one (unlike [`Self::extension`], never creates it).
    pub fn peek_extension<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.ext.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|e| e.clone().downcast::<T>().ok())
    }

    /// Bytes of the intermediate images held (each buffer counted once). The sources they were
    /// made from are not held, so they are not counted, except one kept with [`Self::keep_source`].
    pub fn bytes(&self) -> usize {
        fn size<T>(i: &lightcraft_raster::Image<T>) -> usize {
            i.data.len() * std::mem::size_of::<T>()
        }
        let mut seen: Vec<usize> = Vec::new();
        let mut total = 0;
        let mut add = |p: usize, n: usize| {
            if !seen.contains(&p) {
                seen.push(p);
                total += n;
            }
        };
        if let Some(k) = self.kept.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            add(Arc::as_ptr(k) as usize, size(k));
        }
        for e in self.lock().iter() {
            add(Arc::as_ptr(&e.sampled) as usize, size(&e.sampled));
            if let Some((_, l)) = &e.lin {
                add(Arc::as_ptr(l) as usize, size(l));
            }
            let pl = &e.planes;
            let planes = pl.log_l.iter().chain(pl.base.iter().map(|x| &x.1)).chain(pl.clarity.iter().map(|x| &x.1));
            for p in planes.chain(pl.texture.iter().map(|x| &x.1)).chain(pl.sharpen.iter().map(|x| &x.1)).chain(pl.dark.iter().map(|x| &x.1)) {
                add(Arc::as_ptr(p) as usize, size(p));
            }
        }
        total
    }

    /// Number of cached output sizes.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<CacheEntry>> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|e| e.src.strong_count() > 0); // entries of a freed source can never hit
        g
    }

    fn get(&self, src: &Arc<Rgb32f>, geo: u64) -> Option<CacheEntry> {
        self.lock().iter().find(|e| e.geo == geo && std::ptr::eq(e.src.as_ptr(), Arc::as_ptr(src))).cloned()
    }

    fn put(&self, e: CacheEntry) {
        let mut v = self.lock();
        v.retain(|o| !(o.geo == e.geo && std::ptr::eq(o.src.as_ptr(), e.src.as_ptr())));
        v.push(e);
        while v.len() > self.capacity {
            v.remove(0);
        }
    }
}

#[derive(Clone)]
struct CacheEntry {
    /// Identifies the source without keeping it alive (a source its owner evicted is freed, and its entries go the next time the cache is looked at).
    src: Weak<Rgb32f>,
    geo: u64,
    sampled: Arc<Rgb32f>,
    lin: Option<(u64, Arc<Rgb32f>)>,
    /// The joint colour NR's noise model of the whole frame ([`colour_noise`]), keyed by [`Plan::noise_key`].
    colour_noise: Option<(u64, nrc_joint::JointNoise)>,
    /// The noise at black the signed spot heal works in ([`black_noise`]), keyed by [`Plan::noise_key`] too.
    black_noise: Option<(u64, Option<f32>)>,
    planes: local::Planes,
}

fn hash_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(parts)
}

/// What a render resolves to before any pixel work: the effective settings (profile and Upright
/// applied), the geometric frame, the output size and the stage-cache keys. Shared by the CPU
/// renderer and the GPU renderer (`lightcraft-gpu`), so both key their caches identically.
pub struct Plan<'a> {
    pub settings: Cow<'a, DevelopSettings>,
    pub frame: geometry::Frame,
    pub w: usize,
    pub h: usize,
    /// Output pixels per unit of the oriented source's long edge.
    pub px_per_long: f64,
    /// Long edge of the source buffer (px).
    pub src_long: usize,
    /// Long edge of the original photo, shared by sharpening and noise reduction.
    pub native_long: usize,
    /// Output pixels per pixel of the original photo ([`SourceInfo::native_long`], else the source
    /// buffer), at most 1: the scale of noise reduction, whose radii are in the original's pixels.
    pub detail_scale: f32,
    /// The joint colour filter sees signed sensor noise before the render clamps to black.
    pub signed_nr: bool,
    /// Key of the resampled source (together with the source buffer's identity).
    pub geo: u64,
    /// Key of the white-balanced, retouched, denoised image (and of the planes computed from it).
    pub lin_key: u64,
    /// [`Self::lin_key`] without the noise-reduction settings: draft renders reuse the smooth
    /// planes of an image that differs from this one only in its noise reduction.
    pub pre_nr_key: u64,
    /// Key of the whole frame's noise model for the joint colour NR ([`colour_noise`]): what it is
    /// measured after (everything before the colour NR), not the colour NR's own settings.
    pub noise_key: u64,
    /// Red eye / pet eye corrections with their detected pupils, in output pixels.
    pub eyes: Vec<redeye::EyeK>,
    /// The whole frame's dehaze airlight, for a windowed render (which can't see the whole frame).
    pub fixed_air: Option<f32>,
    /// A windowed render works on a larger window when spots reach into it (see
    /// [`spots::window_for_reads`]); this is the requested window inside the rendered one, which
    /// the result is cut to.
    pub keep: Option<PixelWindow>,
    /// The source's segmentation mattes ([`SourceInfo::mattes`]).
    pub mattes: Option<Arc<masks::Mattes>>,
    /// The whole photo's subject estimate a lens blur focuses on ([`lens_blur::subject_estimate`]).
    pub lens_subject: Option<Arc<lens_blur::SubjectEstimate>>,
    /// The whole frame and its output size (a windowed render's [`Self::frame`] is part of it).
    pub full: (geometry::Frame, usize, usize),
    /// Tone sliders as Lightroom applies them on Apple ProRAW ([`proraw::active`]).
    pub lr_tone: bool,
    /// The whole frame's neighbourhood for Lightroom's Highlights / Shadows on Apple ProRAW, at
    /// reduced size, for a windowed render (whose pixels hold a small part of it; see
    /// [`local::frame_context`]).
    pub frame_context: Option<Plane>,
    /// Top-left of the rendered window in the whole output (zero for a whole-frame render).
    pub origin: (usize, usize),
    /// Set when Glow must take its light field from a whole-frame proxy ([`glow_field`]) because
    /// only a window of a large frame is rendered; the key of everything that field depends on.
    pub glow_key: Option<u64>,
}

/// Long edge of the small render a windowed render estimates the whole frame's airlight from.
const AIRLIGHT_PROXY_EDGE: usize = 384;
/// Long edge of the small render a windowed render on Apple ProRAW reads Lightroom's Highlights /
/// Shadows neighbourhood from ([`local::frame_context`]).
const CONTEXT_PROXY_EDGE: usize = 512;

/// Resolve `s` against `src` for `req` (see [`Plan`]).
pub fn plan<'a>(src: &Rgb32f, info: &SourceInfo, s: &'a DevelopSettings, req: &RenderRequest) -> Plan<'a> {
    let mut settings: Cow<'a, DevelopSettings> = match profiles::effective(s) {
        Cow::Borrowed(b) => upright::resolve(src, info, b),
        Cow::Owned(o) => Cow::Owned(upright::resolve(src, info, &o).into_owned()),
    };
    visualize::adjust_settings(req.overlay, &mut settings);
    // a window must not choose a spot's source from the pixels it happens to hold: fix them
    // from a fixed-size render of the whole frame first
    if req.window.is_some() && settings.spots.iter().any(|sp| sp.source_offset.is_none()) {
        let proxy = spots::SourceProxy::new(src, info, &settings);
        let picked: Vec<Option<lightcraft_geom::Point>> =
            settings.spots.iter().map(|sp| sp.source_offset.or_else(|| proxy.as_ref()?.pick(sp, None))).collect();
        for (sp, o) in settings.to_mut().spots.iter_mut().zip(picked) {
            sp.source_offset = o;
        }
    }
    let s = &*settings;
    let mut frame = frame_for(src, info, s, req.apply_crop);
    frame.downscale = req.downscale.filter();
    let (full_w, full_h) = req.size(&frame);
    // sizes and scale are those of the whole output; a window only narrows what is drawn
    let px_per_long = frame.px_per_long(full_w);
    let src_long = src.width.max(src.height);
    // (an original reported smaller than the source is the source)
    let native_long = info.native_long.unwrap_or(0).max(src_long).max(1);
    let detail_scale = local::detail_scale(px_per_long, native_long);
    let lr_tone = proraw::active(s, info).is_some();
    // sizes of the small renders a window estimates the whole frame's airlight and ProRAW neighbourhood on
    let mut air_proxy = None;
    let mut context_proxy = None;
    let mut keep = None;
    let mut origin = (0, 0);
    let mut glow_proxy = false;
    let full = (frame.clone(), full_w, full_h);
    let (frame, w, h) = match req.window {
        Some(win) => {
            let win = win.clamped(full_w, full_h);
            let proxy = |edge: usize| {
                let k = (edge as f64 / full_w.max(full_h) as f64).min(1.0);
                (((full_w as f64 * k).round() as usize).max(1), ((full_h as f64 * k).round() as usize).max(1))
            };
            // (spots grow the rendered window of 8-bit renders, the lens blur that of every
            // render; a grown window is cut back to the request)
            let work = if req.depth == OutputDepth::U8 { spots::window_for_reads(s, &frame, full_w, full_h, px_per_long, win) } else { win };
            let mut work = reads_after_lin(s, full_w, full_h, px_per_long, detail_scale, work);
            // Glow scatters across the frame, so a zoom window must not change its highlight
            // extraction or clip its light trails. A small frame renders whole before cropping
            // (exact); a large one adds the light field of a whole-frame proxy ([`glow_field`]).
            if glow::active(s) {
                if full_w.saturating_mul(full_h) <= glow::EXACT_WINDOW_PIXELS {
                    work = PixelWindow { x: 0, y: 0, w: full_w, h: full_h };
                } else {
                    glow_proxy = (work.w, work.h) != (full_w, full_h);
                }
            }
            // A window that is the whole frame sees the whole frame itself, as a render of it does.
            if (work.w, work.h) != (full_w, full_h) {
                if s.section_enabled("effects") && (s.effects.dehaze != 0.0 || s.masks.iter().any(|m| m.adjust.dehaze != 0.0)) {
                    air_proxy = Some(proxy(AIRLIGHT_PROXY_EDGE));
                }
                if lr_tone && local::plane_sigmas(s, px_per_long, native_long as f64, req.quality, true).base.is_some() {
                    context_proxy = Some(proxy(CONTEXT_PROXY_EDGE));
                }
            }
            origin = (work.x, work.y);
            if work != win {
                keep = Some(PixelWindow { x: win.x - work.x, y: win.y - work.y, ..win });
            }
            (frame.window(full_w, full_h, work), work.w, work.h)
        }
        None => (frame, full_w, full_h),
    };
    let geo = hash_of((format!("{frame:?}"), w, h));
    let (wb_t, wb_tint) = local::effective_wb(info, s);
    let eyes = redeye::resolve(src, s, &frame, w, h, px_per_long);
    let d = &s.detail;
    let signed_nr = info.raw
        && s.process.process() >= lightcraft_develop::Process::V19
        && local::nr_params(s, detail_scale).1.is_some()
        && local::nrc_params(s, detail_scale).is_some();
    let pre_nr_base = hash_of((
        geo,
        [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
        // the process picks checked vs legacy Bradford WB (Update to Current Process, undo)
        local::checked_wb(s),
        format!("{:?}", s.spots),
        // the process picks how spots heal (Update to Current Process, undo)
        (!s.spots.is_empty()).then(|| spots::HealMethod::of(s)),
        format!("{eyes:?}"),
        // defringe runs in this stage
        format!("{:?}", s.optics),
        // and the local tone mapping
        local_tone::enabled(info, s),
        // and Convert Negative
        negative::enabled(s).then(|| format!("{:?}", s.negative)),
        src_long,
        // and the lens blur (after noise reduction, but a draft must not reuse planes without it)
        lens_blur::key(s, masks::max_masks(&frame, w, h)),
        signed_nr,
    ));
    // Glow runs after noise reduction, so only the plane-reuse key tracks it; the colour-noise
    // estimate is keyed from the Glow-independent base.
    let pre_nr_key = hash_of((pre_nr_base, glow::key(s)));
    let lin_key = hash_of((
        pre_nr_key,
        [d.nr_luminance, d.nr_detail, d.nr_contrast, d.nr_color, d.nr_color_detail, d.nr_color_smoothness].map(f64::to_bits),
        detail_scale.to_bits(),
        // the process picks the colour filter (Update to Current Process, undo)
        local::joint_colour_nr(s),
    ));
    // Window-independent key of the light field a proxy supplies: the frame, the stages before Glow
    // (all of them, whole-frame) and Glow's own settings.
    let glow_key = glow_proxy.then(|| {
        hash_of((
            format!("{:?}", full.0),
            (full.1, full.2),
            [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
            format!("{:?}", (&s.spots, &s.red_eye, &s.optics)),
            // the process picks the white balance and how spots heal; a section turned off
            // (Optics) keeps its sliders
            // (and Convert Negative, which runs before Glow; and the outlier photosites the source was developed
            // without: too few pixels for its sampled fingerprint to tell)
            format!("{:?}", (&s.process, &s.disabled_sections, signed_nr, negative::enabled(s).then_some(&s.negative), d.nr_outliers)),
            local_tone::enabled(info, s),
            src_long,
            // the field's noise reduction runs at the detail scale of the photo's native size
            native_long,
            lens_blur::key(s, masks::max_masks(&full.0, full.1, full.2)),
            [d.nr_luminance, d.nr_detail, d.nr_contrast, d.nr_color, d.nr_color_detail, d.nr_color_smoothness].map(f64::to_bits),
            local::joint_colour_nr(s),
            glow::key(s),
        ))
    });
    let lens_subject = lens_blur::subject_estimate(src, s, info.mattes.as_deref()).map(Arc::new);
    let noise_key = hash_of((pre_nr_base, [d.nr_luminance, d.nr_detail, d.nr_contrast].map(f64::to_bits), detail_scale.to_bits()));
    let mut plan = Plan {
        settings,
        frame,
        w,
        h,
        px_per_long,
        src_long,
        native_long,
        detail_scale,
        signed_nr,
        geo,
        lin_key,
        pre_nr_key,
        noise_key,
        eyes,
        fixed_air: None,
        keep,
        mattes: info.mattes.clone(),
        lens_subject,
        full,
        lr_tone,
        frame_context: None,
        origin,
        glow_key,
    };
    if air_proxy.is_some() || context_proxy.is_some() {
        // (Glow brightens what Dehaze and the neighbourhood see: the proxies take the whole frame's light)
        let field = glow_field(src, info, &plan);
        let (s, frame, field) = (&*plan.settings, &plan.full.0, field.as_deref());
        let air = air_proxy.map(|(pw, ph)| local::frame_airlight(src, info, s, frame, pw, ph, field));
        let context = context_proxy.map(|(pw, ph)| local::frame_context(src, info, s, frame, pw, ph, field));
        (plan.fixed_air, plan.frame_context) = (air, context);
    }
    plan
}

/// How many Glow light fields [`glow_field`] keeps (one per photo and view being zoomed into).
const GLOW_FIELDS_KEPT: usize = 2;
/// Edge of the tiles a Glow light field is extracted from, and how many are in memory at once.
const GLOW_TILE: usize = 1024;
const GLOW_TILE_BATCH: usize = 4;
/// Most pixels a light field runs through the stages before Glow at once: what a batch of tiles holds.
const GLOW_WHOLE_PIXELS: usize = GLOW_TILE * GLOW_TILE * GLOW_TILE_BATCH;

/// `work` (a window of the `full_w × full_h` output) grown by what noise reduction and lens blur read
/// around it, so those stages see the same neighbours in a window as in a render of the whole frame.
fn reads_after_lin(s: &DevelopSettings, full_w: usize, full_h: usize, px_per_long: f64, detail_scale: f32, work: PixelWindow) -> PixelWindow {
    let mut work = lens_blur::window_for_reads(s, full_w, full_h, px_per_long, work);
    if local::joint_colour_nr(s)
        && let Some(params) = local::nrc_params(s, detail_scale)
    {
        // The joint diffusion reads a chain of neighbours across its scales. Keep
        // those reads outside the requested zoom window, just as spot reads are, at every depth.
        let halo = params.passes.last().map_or(0, |p| (6.0 * p.sigma).ceil() as usize).saturating_add(4);
        let x = work.x.saturating_sub(halo);
        let y = work.y.saturating_sub(halo);
        let right = work.x.saturating_add(work.w).saturating_add(halo).min(full_w);
        let bottom = work.y.saturating_add(work.h).saturating_add(halo).min(full_h);
        work = PixelWindow { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) }.clamped(full_w, full_h);
    }
    work
}

/// The light field of the whole frame behind a windowed render of `p` ([`Plan::glow_key`]), computed
/// from the frame's full-resolution pixels through the stages before Glow, and kept for
/// the next window of the same view: panning or zooming reuses it. `None` when `p` renders the whole
/// frame (Glow then scatters its own pixels, [`glow::apply`]).
pub fn glow_field(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<Arc<glow::Field>> {
    static CACHE: GlowFields = Mutex::new(Vec::new());
    glow_field_in(&CACHE, src, info, p)
}

/// Light fields by source pixels, [`Plan::glow_key`] and source facts (colour model, mattes, tone map..., which the
/// stages before Glow read and the key leaves out), oldest first.
type GlowFields = Mutex<Vec<(u64, u64, SourceInfo, Arc<glow::Field>)>>;

fn glow_field_in(cache: &GlowFields, src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<Arc<glow::Field>> {
    let key = p.glow_key?;
    let source = optics::fingerprint(src);
    let lock = || cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(e) = lock().iter().find(|e| e.0 == source && e.1 == key && e.2 == *info) {
        return Some(e.3.clone());
    }
    let keep = |field: glow::Field| {
        let field = Arc::new(field);
        let mut c = lock();
        c.push((source, key, info.clone(), field.clone()));
        if c.len() > GLOW_FIELDS_KEPT {
            c.remove(0);
        }
        Some(field)
    };
    let s = &*p.settings;
    let (full, fw, fh) = &p.full;
    // The seed is thresholded on full-resolution radiance, tile by tile, so an isolated 1-2 px lamp
    // lights its surroundings in a window as it does in a render of the whole frame. Each tile goes
    // through every stage before Glow (the whole frame's red-eye corrections, noise reduction with
    // the whole frame's colour-noise model, lens blur) on a copy grown by what those stages read,
    // and only its own pixels are extracted, so every pixel counts once. Tiles are cut a few
    // batches at a time to bound memory; the scattering itself runs on the low-resolution grid.
    let mut extraction = glow::Extraction::new(s, (*fw, *fh))?;
    // luminance NR (a guided filter: two chained blurs) and defringe (min/max filters) read
    // neighbours too; reads_after_lin leaves them out for every window, the light field must not
    let halo = |sigma: f32| (6.0 * sigma).ceil() as usize + 4;
    let (lum, colour) = local::nr_params(s, p.detail_scale);
    // (the joint colour NR's halo is already in reads_after_lin; the legacy chroma blur's is not)
    let legacy_colour = if local::joint_colour_nr(s) { None } else { colour };
    let lum_halo = lum.map_or(0, |nr| halo(nr.sigma)) + legacy_colour.map_or(0, |nr| halo(nr.sigma));
    let defringe_halo = optics::defringe_params(s, p.px_per_long / optics::DEFRINGE_REF_LONG).map_or(0, |d| d.radius);
    let grown = |w: PixelWindow, halo: usize| {
        let (x, y) = (w.x.saturating_sub(halo), w.y.saturating_sub(halo));
        let right = w.x.saturating_add(w.w).saturating_add(halo).min(*fw);
        let bottom = w.y.saturating_add(w.h).saturating_add(halo).min(*fh);
        PixelWindow { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) }
    };
    let whole = PixelWindow { x: 0, y: 0, w: *fw, h: *fh };
    let mut tiles = Vec::new();
    for y in (0..*fh).step_by(GLOW_TILE) {
        for x in (0..*fw).step_by(GLOW_TILE) {
            let t = PixelWindow { x, y, w: GLOW_TILE.min(*fw - x), h: GLOW_TILE.min(*fh - y) };
            // grown back through the stages, last first: lens blur and colour NR, luminance NR,
            // what spots read, defringe
            let after_lin = grown(reads_after_lin(s, *fw, *fh, p.px_per_long, p.detail_scale, t), lum_halo);
            tiles.push(spots::window_for_reads_checked(s, full, *fw, *fh, p.px_per_long, after_lin).map(|r| (t, grown(r, defringe_halo))));
        }
    }
    // a spot whose source is too far for a tile, or Lens Blur (its grid follows the image's size
    // and its masks blur one after another): the whole frame, once, as one tile, or reduced to fit
    // in what a batch of tiles holds
    let tiled = !lens_blur::blurs(s, masks::max_masks(full, *fw, *fh), p.px_per_long);
    let tiles: Vec<(PixelWindow, PixelWindow)> = match tiles.into_iter().collect::<Option<_>>().filter(|_| tiled) {
        Some(tiles) => tiles,
        None if fw.saturating_mul(*fh) <= GLOW_WHOLE_PIXELS => vec![(whole, whole)],
        None => return keep(reduced_glow_field(src, info, p)?),
    };
    let eyes = redeye::resolve(src, s, full, *fw, *fh, p.px_per_long);
    let noise = colour_noise(src, info, p);
    let black = black_noise(src, info, p);
    // (the source is turned and prefiltered once, for every batch)
    let mut sampler = full.window_sampler(src);
    for batch in tiles.chunks(GLOW_TILE_BATCH) {
        let grown: Vec<PixelWindow> = batch.iter().map(|(_, g)| *g).collect();
        let sampled = sampler.sample(*fw, *fh, &grown);
        for ((t, g), mut img) in batch.iter().zip(sampled) {
            let tile = Plan {
                settings: Cow::Borrowed(s),
                frame: if (g.w, g.h) == (*fw, *fh) { full.clone() } else { full.window(*fw, *fh, *g) },
                w: g.w,
                h: g.h,
                eyes: eyes.iter().map(|e| redeye::shifted(e, g.x as f32, g.y as f32)).collect(),
                fixed_air: None,
                keep: None,
                mattes: p.mattes.clone(),
                lens_subject: p.lens_subject.clone(),
                full: p.full.clone(),
                origin: (g.x, g.y),
                glow_key: None,
                frame_context: None,
                ..*p
            };
            lin_cpu(&mut img, info, &tile, black);
            local::denoise(&mut img, s, p.detail_scale, noise.as_ref());
            if p.signed_nr {
                local::clamp_after_nr(&mut img);
            }
            lens_blur::apply_with(&mut img, s, &tile.frame, p.px_per_long, tile.mattes.as_deref(), tile.lens_subject.as_deref());
            let own = if (g.x, g.y, g.w, g.h) == (t.x, t.y, t.w, t.h) { img } else { img.crop(t.x - g.x, t.y - g.y, t.w, t.h) };
            extraction.add_tile(&own, (t.x, t.y));
        }
    }
    keep(extraction.finish(s, p.px_per_long)?)
}

/// [`glow_field`] of a frame too large to run through the stages before Glow whole at full resolution:
/// extracted from a render of the whole frame reduced to [`GLOW_WHOLE_PIXELS`].
// shortcut: a lamp smaller than the reduction is averaged with its surroundings before the extraction
// knee, so it lights less than at full resolution; extract tile by tile once Lens Blur can run on tiles.
fn reduced_glow_field(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<glow::Field> {
    let s = &*p.settings;
    let (full, fw, fh) = &p.full;
    let k = (GLOW_WHOLE_PIXELS as f64 / fw.saturating_mul(*fh).max(1) as f64).sqrt().min(1.0);
    let (w, h) = (((*fw as f64 * k) as usize).max(1), ((*fh as f64 * k) as usize).max(1));
    let px_per_long = full.px_per_long(w);
    let reduced = Plan {
        settings: Cow::Borrowed(s),
        frame: full.clone(),
        w,
        h,
        px_per_long,
        detail_scale: local::detail_scale(px_per_long, p.native_long),
        eyes: redeye::resolve(src, s, full, w, h, px_per_long),
        fixed_air: None,
        keep: None,
        mattes: p.mattes.clone(),
        lens_subject: p.lens_subject.clone(),
        full: (full.clone(), w, h),
        origin: (0, 0),
        glow_key: None,
        frame_context: None,
        ..*p
    };
    let mut img = full.sample(src, w, h);
    lin_cpu(&mut img, info, &reduced, black_noise(src, info, &reduced));
    local::denoise(&mut img, s, reduced.detail_scale, colour_noise(src, info, &reduced).as_ref());
    if p.signed_nr {
        local::clamp_after_nr(&mut img);
    }
    // (the masks the frame itself is blurred with: the reduced one would allow more)
    let limit = masks::max_masks(full, *fw, *fh);
    lens_blur::apply_up_to(&mut img, s, full, px_per_long, reduced.mattes.as_deref(), reduced.lens_subject.as_deref(), limit);
    glow::field(&img, s, (*fw, *fh), p.px_per_long)
}

/// Glow on the scene-linear image `img` of `p`'s render: scattered from its own pixels for a
/// whole-frame render, from the whole frame's light field for a window of a large frame.
pub fn apply_glow(img: &mut Rgb32f, src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    match glow_field(src, info, p) {
        Some(f) => f.add_to(img, p.origin, (p.full.1, p.full.2)),
        None => glow::apply(img, &p.settings, p.px_per_long),
    }
}

/// The joint colour NR's noise model of the whole frame, measured on fixed tiles of it
/// ([`nrc_joint::tiles`]) so that every window of it is filtered alike. The tiles are resampled,
/// tone-mapped, white-balanced and luminance-denoised like the frame; the retouching and defringing
/// are left out. `None` when the joint colour NR is off, or when the render is the whole frame and
/// that is a single tile: the noise is then measured on the image itself, as the CPU and the GPU do.
pub fn colour_noise(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<nrc_joint::JointNoise> {
    let s = &*p.settings;
    if !local::joint_colour_nr(s) || local::nrc_params(s, p.detail_scale).is_none() {
        return None;
    }
    let (full, fw, fh) = &p.full;
    let windows = nrc_joint::tiles(*fw, *fh);
    if (p.w, p.h) == (*fw, *fh) && windows.len() == 1 {
        return None;
    }
    let t = profiling().then(std::time::Instant::now);
    let (lum, _) = local::nr_params(s, p.detail_scale);
    // the source oriented and prefiltered once for all tiles
    let sampled = full.sample_windows(src, *fw, *fh, &windows);
    let tiles: Vec<Rgb32f> = windows
        .into_iter()
        .zip(sampled)
        .map(|(t, mut img)| {
            let frame = if (t.w, t.h) == (*fw, *fh) { full.clone() } else { full.window(*fw, *fh, t) };
            let tile = Plan {
                settings: Cow::Borrowed(s),
                frame,
                w: t.w,
                h: t.h,
                eyes: Vec::new(),
                fixed_air: None,
                keep: None,
                mattes: None,
                lens_subject: None,
                full: p.full.clone(),
                frame_context: None,
                glow_key: None,
                ..*p
            };
            negative::apply_in(&mut img, s, Some(&tile.frame));
            local_tone::apply(&mut img, info, &tile);
            local::white_balance_for_nr(&mut img, info, s, p.signed_nr);
            local::apply_luminance_nr(&mut img, lum, local::nr_contrast_weight(s));
            img
        })
        .collect();
    let noise = nrc_joint::noise_of_tiles(&tiles);
    if let Some(t) = t {
        eprintln!("    nr colour noise model ({} tiles): {:.0} ms", tiles.len(), t.elapsed().as_secs_f64() * 1e3);
    }
    Some(noise)
}

/// The noise at black of the whole frame before noise reduction, linear: the scale of the signed log
/// the spot heal works in under process V19 ([`Plan::signed_nr`], [`spots::apply_signed`]). Measured
/// like [`colour_noise`], on the same fixed tiles of the frame (resampled, tone-mapped and
/// white-balanced keeping the sign, before the retouching and noise reduction), so every window of
/// the frame heals alike: the per-channel deviation of the fitted noise model (Y plus the mean of
/// R−Y and B−Y) at the level where the signal equals its own noise, `c² = V(c)`. The intercept at
/// black alone is often zero (shot noise dominates, the fit is a line through the origin), which
/// would collapse the scale to the log floor while the shadows are really noisy; with a positive
/// intercept and no slope this is that intercept's deviation. `None` unless the plan keeps signed
/// samples and has spots, and when no tile gave samples to measure.
pub fn black_noise(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<f32> {
    let s = &*p.settings;
    if !p.signed_nr || s.spots.is_empty() {
        return None;
    }
    let (full, fw, fh) = &p.full;
    let windows = nrc_joint::tiles(*fw, *fh);
    let sampled = full.sample_windows(src, *fw, *fh, &windows);
    let tiles: Vec<Rgb32f> = windows
        .into_iter()
        .zip(sampled)
        .map(|(t, mut img)| {
            let frame = if (t.w, t.h) == (*fw, *fh) { full.clone() } else { full.window(*fw, *fh, t) };
            let tile = Plan {
                settings: Cow::Borrowed(s),
                frame,
                w: t.w,
                h: t.h,
                eyes: Vec::new(),
                fixed_air: None,
                keep: None,
                mattes: None,
                lens_subject: None,
                full: p.full.clone(),
                frame_context: None,
                ..*p
            };
            negative::apply_in(&mut img, s, Some(&tile.frame));
            local_tone::apply(&mut img, info, &tile);
            local::white_balance_for_nr(&mut img, info, s, true);
            img
        })
        .collect();
    let n = nrc_joint::noise_of_tiles(&tiles);
    if n.ymax.iter().all(|y| *y <= 0.0) {
        return None;
    }
    // (V is non-decreasing and affine up to `ymax`, so the fixed-point iteration settles)
    let var = |y: f32| n.var(0, y) + 0.5 * (n.var(1, y) + n.var(2, y));
    let c = (0..64).fold(var(0.0).sqrt().max(1e-6), |c, _| var(c).sqrt());
    Some(c).filter(|c| c.is_finite() && *c > 0.0)
}

/// Whether the scene-linear stage needs work only the CPU does (defringe, spot removal, Convert Negative).
pub fn lin_needs_cpu(s: &DevelopSettings, info: &SourceInfo) -> bool {
    let o = &s.optics;
    let defringe = s.section_enabled("optics") && (o.defringe_purple_amount > 0.0 || o.defringe_green_amount > 0.0);
    defringe || !s.spots.is_empty() || lin_needs_cpu_stage(info, s)
}

/// Whether a GPU render runs the whole scene-linear stage through [`lin_cpu`]: the camera's local
/// tone mapping and Convert Negative are CPU-only and come before the white balance, so the
/// stages after them cannot be split between the two.
pub fn lin_needs_cpu_stage(info: &SourceInfo, s: &DevelopSettings) -> bool {
    local_tone::enabled(info, s) || negative::enabled(s)
}

/// The white-balanced, defringed, retouched image (before noise reduction): the CPU part of the
/// scene-linear stage, in place. `black`: [`black_noise`] of the source for this plan.
pub fn lin_cpu(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>, black: Option<f32>) {
    let s = &*p.settings;
    // (the negative becomes a positive before anything edits it)
    negative::apply_in(img, s, Some(&p.frame));
    // (before the white balance: the gain's input is the as-shot development, as in the file)
    local_tone::apply(img, info, p);
    local::white_balance_for_nr(img, info, s, p.signed_nr);
    optics::defringe(img, s, p.px_per_long / optics::DEFRINGE_REF_LONG);
    // (a plan that keeps signed samples heals them signed at its measured noise at black; without a
    // measurement, as before V19)
    let black = black.filter(|_| p.signed_nr);
    spots::apply_signed(img, &s.spots, &p.frame, p.px_per_long, spots::HealMethod::of(s), black);
    redeye::apply(img, &p.eyes);
}

/// The picture the AI Defringe model reads ([`lightcraft_denoise::defringe`], docs/ai-defringe.md): `s` rendered for
/// `req` up to the Defringe stage (resampled, white balance, exposure, lateral chromatic aberration corrected), with
/// the Defringe sliders left out; and the frame it was sampled through, whose [`geometry::Frame::source_map`] says which
/// source pixel each plane of each of its pixels came from.
pub fn defringe_tap(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> (Rgb32f, geometry::Frame) {
    let effective = s.effective();
    let mut rendition = settings_for(&effective, req).into_owned();
    rendition.optics.defringe_purple_amount = 0.0;
    rendition.optics.defringe_green_amount = 0.0;
    rendition.optics.remove_ca = true;
    let plan = plan(src, info, &rendition, req);
    let mut img = plan.frame.sample(src, plan.w, plan.h);
    // `lin_cpu` up to the Defringe stage: retouching and red-eye come after it
    negative::apply_in(&mut img, &plan.settings, Some(&plan.frame));
    local_tone::apply(&mut img, info, &plan);
    local::white_balance(&mut img, info, &plan.settings);
    (img, plan.frame)
}

/// The settings a render of `s` for `req` uses: the HDR edit for an [`OutputDepth::F32Hdr`]
/// render, otherwise its SDR rendition (see [`DevelopSettings::sdr_rendition`]). Every renderer
/// (CPU and GPU) goes through this, so an SDR render of an HDR edit looks the same everywhere.
pub fn settings_for<'a>(s: &'a DevelopSettings, req: &RenderRequest) -> std::borrow::Cow<'a, DevelopSettings> {
    if req.depth == OutputDepth::F32Hdr { std::borrow::Cow::Borrowed(s) } else { s.sdr_rendition() }
}

/// Long edge (pixels) of the small HDR render [`hdr_histogram`] measures.
pub const HDR_HISTOGRAM_EDGE: usize = 384;

/// Long edge of the render that gives a slider drag its live HDR histogram (drafts have none: a
/// second render per tick would slow them down), run beside the drafts by the UI.
pub const HDR_HISTOGRAM_DRAG_EDGE: usize = 192;

/// The histogram of an HDR edit's HDR rendition for a preview request `req`: a small float HDR
/// render of the same framing ([`HDR_HISTOGRAM_EDGE`]), binned with SDR on the left half and the
/// whole HDR range ([`Hdr::MAX_EV_LIMIT`](lightcraft_develop::Hdr::MAX_EV_LIMIT) stops above SDR
/// white, whatever the headroom limit, so the scale stays put) on the right ([`Histogram::of_hdr`]). A preview of
/// an HDR edit shows its SDR rendition; this says how far its highlights go. `None` for SDR edits,
/// high-bit-depth, windowed and proofed requests (their histogram stays the image's).
pub fn hdr_histogram(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Option<Histogram> {
    // a drag's drafts keep their own histogram: a second render per tick would slow them down
    if !s.hdr.enabled || req.depth != OutputDepth::U8 || req.window.is_some() || req.proof.is_some() || req.quality == Quality::Draft {
        return None;
    }
    let k = (HDR_HISTOGRAM_EDGE as f64 / req.max_w.max(req.max_h).max(1) as f64).min(1.0);
    let size = |v: usize| ((v as f64 * k).round() as usize).max(1);
    let hreq = RenderRequest {
        max_w: size(req.max_w),
        max_h: size(req.max_h),
        depth: OutputDepth::F32Hdr,
        overlay: Overlay::None,
        proof: None,
        window: None,
        display: None,
        ..*req
    };
    let deep = render(src, info, s, &hreq).deep?;
    let DeepSamples::F32(v) = &deep.samples else { return None };
    Some(Histogram::of_hdr(v.as_chunks::<3>().0, lightcraft_develop::Hdr::MAX_EV_LIMIT as f32))
}

/// Render `src` with settings `s`.
pub fn render(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Rendered {
    render_impl(Src::Borrowed(src), info, s, req, None, None)
}

/// [`render`], reusing (and refreshing) the intermediate results in `cache`. The output is
/// identical to [`render`]'s.
pub fn render_cached(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, cache: &StageCache) -> Rendered {
    render_impl(Src::Shared(src), info, s, req, Some(cache), None)
}

enum Src<'a> {
    Borrowed(&'a Rgb32f),
    Shared(&'a Arc<Rgb32f>),
}

impl Src<'_> {
    fn image(&self) -> &Rgb32f {
        match self {
            Src::Borrowed(r) => r,
            Src::Shared(a) => a,
        }
    }
}

// `Instant::now()` panics on wasm32-unknown-unknown: only read the clock when profiling.
fn lap(what: &str, t: &mut Option<std::time::Instant>) {
    if let Some(t) = t {
        eprintln!("  {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        *t = std::time::Instant::now();
    }
}

fn prepare_cpu(
    src: &Src<'_>,
    info: &SourceInfo,
    plan: &Plan<'_>,
    req: &RenderRequest,
    cache: Option<&StageCache>,
    t: &mut Option<std::time::Instant>,
) -> Prepared {
    let src_img = src.image();
    let Plan { ref frame, w, h, px_per_long, detail_scale, geo, lin_key, .. } = *plan;
    let s = &*plan.settings;

    let shared = match (src, cache) {
        (Src::Shared(a), Some(c)) => Some((*a, c)),
        _ => None,
    };
    let cached = shared.and_then(|(a, c)| c.get(a, geo));
    let sampled = match &cached {
        Some(e) => e.sampled.clone(),
        None => Arc::new(frame.sample(src_img, w, h)),
    };
    lap("sample", t);

    let mut colour_noise = cached.as_ref().and_then(|e| e.colour_noise).filter(|(k, _)| *k == plan.noise_key);
    let mut black = cached.as_ref().and_then(|e| e.black_noise).filter(|(k, _)| *k == plan.noise_key);
    let lin = match cached.as_ref().and_then(|e| e.lin.clone()).filter(|(k, _)| *k == lin_key) {
        Some((_, img)) => img,
        None => {
            // Without a cache the resampled buffer is ours: work on it in place.
            let mut img = if shared.is_some() { (*sampled).clone() } else { Arc::unwrap_or_clone(sampled.clone()) };
            let (_, b) = *black.get_or_insert_with(|| (plan.noise_key, black_noise(src_img, info, plan)));
            lin_cpu(&mut img, info, plan, b);
            if colour_noise.is_none() {
                colour_noise = self::colour_noise(src_img, info, plan).map(|n| (plan.noise_key, n));
            }
            local::denoise(&mut img, s, detail_scale, colour_noise.as_ref().map(|c| &c.1));
            if plan.signed_nr {
                local::clamp_after_nr(&mut img);
            }
            lens_blur::apply_with(&mut img, s, frame, px_per_long, plan.mattes.as_deref(), plan.lens_subject.as_deref());
            apply_glow(&mut img, src_img, info, plan);
            Arc::new(img)
        }
    };
    lap("wb/spots/nr", t);
    let mut planes = match cached.map(|e| e.planes) {
        Some(p) if p.key == lin_key => p,
        // A draft while noise reduction changes (a slider drag): the wide, edge-aware planes of the
        // image before the change stand in (noise reduction barely moves a blur that wide); the
        // per-pixel log luminance and the fine texture band are redone. Keyed so a full-quality
        // render never takes them.
        Some(p) if req.quality == Quality::Draft && p.pre_nr == plan.pre_nr_key => p.for_other_nr(),
        _ => local::Planes { key: lin_key, pre_nr: plan.pre_nr_key, ..Default::default() },
    };
    let mut prep = local::prepare(lin.clone(), plan, req.quality, &mut planes);
    if let Some(a) = plan.fixed_air {
        prep.air = a;
    }
    lap("prepare", t);
    if let Some((a, c)) = shared {
        c.put(CacheEntry { src: Arc::downgrade(a), geo, sampled, lin: Some((lin_key, lin)), colour_noise, black_noise: black, planes });
    }
    prep
}

fn render_impl(
    src: Src<'_>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    cache: Option<&StageCache>,
    input: Option<curve_input::CurveInput>,
) -> Rendered {
    // sections switched off with their eye render as if at their defaults (issue #316)
    let effective = s.effective();
    let edit: &DevelopSettings = &effective;
    let rendition = settings_for(edit, req);
    let s: &DevelopSettings = &rendition;
    let mut t = profiling().then(std::time::Instant::now);
    let src_img = src.image();
    let plan = plan(src_img, info, s, req);
    let prep = prepare_cpu(&src, info, &plan, req, cache, &mut t);
    let frame = &plan.frame;
    let s = &*plan.settings;
    if let Some(input) = input {
        return curve_input::finish(&prep, s, frame, info, req, input);
    }
    if req.depth != OutputDepth::U8 {
        let deep = finish::finish_deep(&prep, s, frame, info, req);
        let deep = match plan.keep {
            Some(k) => deep.crop(k.x, k.y, k.w, k.h),
            None => deep,
        };
        let image = deep.to_rgba8();
        let histogram = Histogram::of_srgb8(&image);
        lap("finish (deep)", &mut t);
        return Rendered { image, histogram, deep: Some(deep) };
    }
    let image = finish::finish(&prep, s, frame, info, req);
    lap("finish", &mut t);
    let cut = |i: &Rgba8| match plan.keep {
        Some(k) => i.crop(k.x, k.y, k.w, k.h),
        None => i.clone(),
    };
    let histogram = match plan.keep {
        Some(_) => Histogram::of_srgb8(&cut(&image)),
        None => Histogram::of_srgb8(&image),
    };
    lap("histogram", &mut t);
    let mut image = image;
    let mask = overlay_alpha(req.overlay, &plan, &prep);
    let masks = overlay_alphas_all(req.overlay, &plan, &prep);
    let refs: Option<Vec<&Plane>> = masks.as_ref().map(|m| m.iter().map(|c| c.as_ref()).collect());
    visualize::apply_borrowed(&mut image, req.overlay, &plan, mask.as_ref(), refs.as_deref());
    let mut image = if plan.keep.is_some() { cut(&image) } else { image };
    if req.overlay == Overlay::HdrRange && edit.hdr.enabled {
        // the HDR rendition of the same request says how far above SDR white each pixel goes
        let hreq = RenderRequest { depth: OutputDepth::F32Hdr, overlay: Overlay::None, proof: None, ..*req };
        if let Some(hdr) = render(src_img, info, edit, &hreq).deep {
            visualize::hdr_range(&mut image, &hdr, req.space.luma());
        }
        lap("visualize hdr", &mut t);
    }
    Rendered { image, histogram, deep: None }
}

/// The colour a colour-range mask would sample at normalized image point `p` (OkLab of the
/// exposed scene colours, as [`MaskShape::ColorRange`](lightcraft_develop::MaskShape) compares
/// them), averaged over 3 × 3 pixels of a render fitting `req`. `None` outside the image.
pub fn color_range_sample(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, p: lightcraft_geom::Point) -> Option<[f64; 3]> {
    // Pick from the same settings as the render: disabled panels contribute nothing, and an
    // SDR preview of an HDR edit includes the SDR rendition's exposure offset.
    let effective = s.effective();
    let rendition = settings_for(&effective, req);
    let plan = plan(src, info, &rendition, req);
    let mut img = plan.frame.sample(src, plan.w, plan.h);
    lin_cpu(&mut img, info, &plan, black_noise(src, info, &plan));
    if plan.signed_nr {
        local::clamp_after_nr(&mut img);
    }
    let o = plan.frame.norm_to_out(plan.w, plan.h).apply(p);
    let (cx, cy) = (o.x.floor() as i64, o.y.floor() as i64);
    if cx < 0 || cy < 0 || cx >= plan.w as i64 || cy >= plan.h as i64 {
        return None;
    }
    let gain = (plan.settings.light.exposure as f32).exp2();
    let mut acc = [0f64; 3];
    let mut n = 0.0;
    for y in (cy - 1).max(0)..=(cy + 1).min(plan.h as i64 - 1) {
        for x in (cx - 1).max(0)..=(cx + 1).min(plan.w as i64 - 1) {
            let c = img.data[y as usize * plan.w + x as usize].map(|v| v * gain);
            let lab = lightcraft_color::perceptual::oklab_from_2020(masks::tonemap_for_select(c));
            for k in 0..3 {
                acc[k] += lab[k] as f64;
            }
            n += 1.0;
        }
    }
    Some(acc.map(|v| v / n))
}

/// The plane an overlay shows: a sharpening view's detail plane, or the alpha of a mask overlay
/// (the one the render evaluated, or for a hidden mask a fresh evaluation).
fn overlay_alpha(o: Overlay, plan: &Plan<'_>, prep: &Prepared) -> Option<Plane> {
    if o.reads_detail() {
        let band = if local::pixel_sharpen(&plan.settings) { &prep.sharpen_blur } else { &prep.texture_blur };
        return visualize::sharpen_plane(o, &plan.settings, &prep.log_l, band.as_deref(), plan.px_per_long, plan.native_long as f64);
    }
    let m = o.mask(&plan.settings)?;
    if let Some(e) = prep.masks.iter().find(|e| e.id == m.id) {
        return Some(e.alpha.clone());
    }
    let ev = plan.settings.light.exposure as f32;
    Some(masks::evaluate_one(m, &plan.frame, plan.w, plan.h, &prep.img, &prep.log_l, ev, plan.mattes.as_deref()))
}

/// The alpha planes an `Overlay::AllMasks` shows: one per visible mask that has components,
/// borrowing the render's own evaluation where available (a fresh evaluation otherwise), so no plane is copied twice.
fn overlay_alphas_all<'a>(o: Overlay, plan: &Plan<'_>, prep: &'a Prepared) -> Option<Vec<Cow<'a, Plane>>> {
    if !matches!(o, Overlay::AllMasks { .. }) {
        return None;
    }
    let ev = plan.settings.light.exposure as f32;
    let mut out = Vec::new();
    // the same first `max_masks` the render evaluates, so an over-cap document shows the same masks on every backend
    for m in masks::evaluated(&plan.settings.masks, &plan.frame, prep.img.width, prep.img.height) {
        if let Some(e) = prep.masks.iter().find(|e| e.id == m.id) {
            out.push(Cow::Borrowed(&e.alpha));
        } else {
            out.push(Cow::Owned(masks::evaluate_one(m, &plan.frame, plan.w, plan.h, &prep.img, &prep.log_l, ev, plan.mattes.as_deref())));
        }
    }
    Some(out)
}

/// Convenience: render a before/after pair side by side is up to the UI; this renders "before"
/// (default look, keeping the crop so framing matches, under the photo's own rendering process).
pub fn before_settings(s: &DevelopSettings) -> DevelopSettings {
    let mut b = DevelopSettings { crop: s.crop, orientation: s.orientation, process: s.process, ..DevelopSettings::default() };
    b.wb = lightcraft_develop::WhiteBalance { mode: lightcraft_develop::WbMode::AsShot, ..b.wb };
    b
}

/// `LIGHTCRAFT_PROFILE` is set: print per-stage timings to stderr.
pub fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIGHTCRAFT_PROFILE").is_some())
}

/// Run `f`, printing its duration under `LIGHTCRAFT_PROFILE`.
pub(crate) fn timed<R>(what: &str, f: impl FnOnce() -> R) -> R {
    if !profiling() {
        return f();
    }
    let t = std::time::Instant::now();
    let r = f();
    eprintln!("    {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    r
}

pub(crate) fn for_rows<T: Send>(data: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync + Send) {
    par_rows(data, w, f)
}

/// `plan` must keep the output box the caller (export) already decided instead of
/// re-fitting it: `Frame::fit` passes a box through unchanged only when it matches
/// the *decoded* frame's aspect within rounding slack (geometry.rs:189-191), so a
/// reduced source whose aspect rounds differently (a 149 x 100 proxy of a 240 x 160
/// photo) makes `plan` return a size a pixel off from the box (issue #1042).
#[cfg(test)]
#[test]
fn plan_preserves_matching_box_size() {
    let src = Rgb32f::from_fn(149, 100, |_, _| [0.5; 3]);
    let info = SourceInfo { native_long: Some(240), ..SourceInfo::default() };
    let s = DevelopSettings::default();
    let fitted = plan(&src, &info, &s, &RenderRequest::fit(240, 160));
    assert_eq!((fitted.w, fitted.h), (238, 160));
    let req = RenderRequest::exact(240, 160);
    let p = plan(&src, &info, &s, &req);
    assert_eq!((p.w, p.h), (240, 160));
    // an embedded preview of another shape keeps its shape: an exact box must not stretch it
    let preview = Rgb32f::from_fn(120, 100, |_, _| [0.5; 3]);
    let p = plan(&preview, &info, &s, &req);
    assert_eq!((p.w, p.h), (192, 160));
}

/// Glow runs after noise reduction: a Glow-only edit must keep the colour-noise cache key
/// (so the whole-frame estimate is not recomputed) yet still change the plane-reuse key.
#[cfg(test)]
#[test]
fn glow_edit_keeps_noise_key() {
    let src = Rgb32f::from_fn(64, 48, |_, _| [0.5; 3]);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(64, 48);
    let base = DevelopSettings::default();
    let mut glowing = base.clone();
    glowing.effects.glow.amount = 60.0;
    let (a, b) = (plan(&src, &info, &base, &req), plan(&src, &info, &glowing, &req));
    assert_eq!(a.noise_key, b.noise_key);
    assert_ne!(a.pre_nr_key, b.pre_nr_key);
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_geometry;
#[cfg(test)]
mod tests_grain;
#[cfg(test)]
mod tests_hdr;
#[cfg(test)]
mod tests_legacy;
#[cfg(test)]
mod tests_light;
#[cfg(test)]
mod tests_local;
#[cfg(test)]
mod tests_mask_geometry;
#[cfg(test)]
mod tests_nr_scale;
#[cfg(test)]
mod tests_proraw;
#[cfg(test)]
mod tests_sharpen;
#[cfg(test)]
mod tests_signed_retouch;
#[cfg(test)]
mod tests_tone;
#[cfg(test)]
mod tests_window;
