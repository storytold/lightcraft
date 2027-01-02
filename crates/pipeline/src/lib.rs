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
//!    (from process V18 the tone curves and Whites run between 3 and 4 instead, from V22 after the colour mixer:
//!    [`mixer_stage`], [`curve_stage`]; from process V41 a raw's Vibrance runs between 2 and 3: [`vibrance_stage`])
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
pub mod color_table;
pub mod colorops;
pub mod crystal;
pub mod cull;
pub mod curve;
pub mod curve_input;
pub mod curve_stage;
#[rustfmt::skip]
mod curve_stage_model;
pub mod default_tone;
#[rustfmt::skip]
mod default_tone_model;
pub mod dust;
pub mod film_dust;
pub mod finish;
pub mod geometry;
pub mod glow;
pub mod grading_stage;
#[rustfmt::skip]
mod grading_stage_model;
pub mod haze;
pub mod hs_range;
pub mod hue_sat;
pub mod imported;
pub mod lens_blur;
pub mod light_v3;
// generated (`light_v3_params.rs`), kept in its own compact layout
#[rustfmt::skip]
pub mod light_v3_params;
pub mod local;
pub mod local_tone;
pub mod looks;
pub mod lut;
pub mod mask_space;
pub mod masks;
pub mod mixer_stage;
#[rustfmt::skip]
mod mixer_stage_model;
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
pub mod vibrance_stage;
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
    /// `camera_tone` is an imported DNG camera profile's (`.dcp`) `ProfileToneCurve`: the tone map
    /// then runs per channel in linear ProPhoto RGB, as Adobe applies a profile's curve (DNG SDK
    /// `RefBaselineRGBTone`), instead of on luminance (issue #5147, [`default_tone::rgb_tone`]).
    pub camera_tone_rgb: bool,
    /// From process V22 the raw uses the fitted default curve for a curve-less imported profile
    /// or when a DNG's embedded edits make its preview unsuitable for a tone fit. The scene is shifted
    /// by this many stops, the camera's measured exposure offset ([`default_tone`]; 0 for a camera not measured).
    pub default_tone: Option<f32>,
    /// The raw has `default_tone` because the fit to its preview was discarded, as that may show the DNG's embedded
    /// edits. It then applies from process V18: 0.23.0, which shipped V18 and V19, had that fit there.
    pub fit_discarded: bool,
    /// Stops added to `default_tone` from process V49 on: the camera's offset when it was measured after V18
    /// ([`default_tone::camera_ev_later`]; 0 for other cameras and for a DNG).
    pub default_tone_later: f32,
    /// How the decoded pixels relate to the camera's own colour, for a camera with measured looks
    /// ([`looks::CameraRgb`]); `None`: the photo can't render one.
    pub camera_rgb: Option<Arc<looks::CameraRgb>>,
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
    /// The source's straight alpha (0..1), EXIF-oriented and the size of the source buffer, when it
    /// has transparency. The pixels handed to the renderer are flattened onto white in linear light
    /// (`lightcraft_codecs::to_working`, issue #1212); a render that keeps transparency
    /// ([`RenderRequest::alpha`]) resamples them together with this plane and recovers their colour
    /// after (`geometry::Frame::sample_with_alpha`, issue #2976).
    pub alpha: Option<Arc<Plane>>,
    /// Exact `(w, h)` (px) of the original photo when the source is a smaller copy (so mask
    /// limits match the original export without aspect-ratio rounding, #5527).
    pub native_size: Option<(usize, usize)>,
    /// From process V58 global Shadows takes the light of the photo from this picture. A raw has one that is developed the same
    /// way from the sensor's samples whatever size the source was decoded at (`docs/hs-range.md` names two exceptions among
    /// thumbnails), so that thumbnails, previews and exports lift it alike. A smart preview keeps it, and holds one of a rendered
    /// photo too, as its own pixels lack transparency and deep samples. `None`: the light is measured on the source.
    pub metering: Option<Metering>,
    /// `(w, h)` (px, upright) of the picture the decoder found in the file, however small it made the source. `None`
    /// when the source isn't a decode of a file's own picture. Unlike [`Self::native_size`] this never comes from the
    /// catalog, whose size may be wrong. No render reads it.
    pub decoded_size: Option<(usize, usize)>,
    /// The imported creative profiles a render can resolve a profile id to: the session's
    /// catalogue as it was when the render job was built ([`imported`]). The render reads an
    /// imported profile's LUT and look only from here, so what the session holds later (another
    /// library, the profile imported again) changes neither the job's pixels nor its cache keys.
    pub profiles: imported::ImportedProfiles,
    /// The pixels are the JPEG a camera embedded in a raw file, used because its raw data couldn't be decoded. It stays
    /// with a decoded source kept in memory, so an export can tell what it was made from.
    pub embedded_preview: bool,
}

/// A small picture of the whole photo, upright, as a source to measure its light on ([`SourceInfo::metering`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Metering {
    pub image: Arc<Rgb32f>,
    /// Its transparency, as [`SourceInfo::alpha`] is that of the source.
    pub alpha: Option<Arc<Plane>>,
}

impl Metering {
    /// What the renders of the source `src` measure the light of the photo on, made for a copy that will not have these pixels any
    /// more: the photo's own colours, and the alpha of one with the transparency `alpha`.
    pub fn colours(src: &Rgb32f, alpha: Option<&Plane>) -> (Rgb32f, Option<Plane>) {
        let whole = photo_frame(src, &SourceInfo::default(), &DevelopSettings::default());
        let frame = geometry::Frame { downscale: lightcraft_raster::resample::Filter::Lanczos3, ..whole };
        let (w, h) = RenderRequest::fit(hs_range::PROXY_EDGE, hs_range::PROXY_EDGE).size(&frame);
        match alpha.filter(|a| (a.width, a.height) == (src.width, src.height)) {
            Some(alpha) => {
                let (colours, alpha) = frame.sample_with_alpha(src, alpha, w.max(1), h.max(1));
                (colours, Some(alpha))
            }
            None => (frame.sample(src, w.max(1), h.max(1)), None),
        }
    }
}

impl SourceInfo {
    /// The transparency of `src`, the source or its [`Self::metering`] picture, where it has one of its size.
    pub(crate) fn alpha_of(&self, src: &Rgb32f) -> Option<&Arc<Plane>> {
        let metering = self.metering.as_ref().filter(|m| std::ptr::eq(&*m.image, src));
        let fits = |a: &&Arc<Plane>| (a.width, a.height) == (src.width, src.height) && a.width.checked_mul(a.height) == Some(a.data.len());
        metering.map_or(&self.alpha, |m| &m.alpha).as_ref().filter(fits)
    }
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
            camera_tone_rgb: false,
            default_tone: None,
            fit_discarded: false,
            default_tone_later: 0.0,
            camera_rgb: None,
            mattes: None,
            local_tone: None,
            proraw: None,
            native_long: None,
            alpha: None,
            metering: None,
            native_size: None,
            decoded_size: None,
            profiles: Default::default(),
            embedded_preview: false,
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
    /// Omit the 8-bit companion and histogram for a U16 or F32Linear render used only for encoding.
    /// U8 and F32Hdr still produce their usual image and histogram.
    pub omit_deep_preview: bool,
    /// Soft proofing (a proof against an output-device profile renders on the CPU; see [`Proof`]).
    pub proof: Option<Proof>,
    /// Render only this window of the output that `max_w × max_h` describes (a zoomed view):
    /// the result is that window's pixels, as in the whole render. See [`PixelWindow`].
    pub window: Option<PixelWindow>,
    /// Previews for a monitor with a display profile: render 8-bit into its primaries instead of
    /// `space` (see [`DisplaySpace`]; ignored by deep renders).
    pub display: Option<DisplaySpace>,
    /// The output keeps the source's transparency (exports to PNG, TIFF and WebP of a source with
    /// [`SourceInfo::alpha`]): the colour is developed without the white it is flattened onto, and
    /// [`Rendered::alpha`] carries the alpha through the same geometry (issue #2976).
    pub alpha: bool,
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
    // Every dab counts, including those outside a render window. The whole output has the
    // same scale as the window and needs no image proxies to count them.
    let (settings, _) = resolve_render_settings(src, info, s, req.overlay);
    let frame = frame_for(src, info, &settings, req.apply_crop);
    let (w, h) = req.size(&frame);
    for m in s.masks.iter().filter(|m| brush(m)) {
        for c in &m.components {
            if let lightcraft_develop::MaskShape::Brush { strokes } = &c.shape
                && masks::brush_over_budget(strokes, &frame.for_mask(m.on_photo), w, h)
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
            omit_deep_preview: false,
            proof: None,
            window: None,
            display: None,
            alpha: false,
            downscale: Downscale::Smooth,
        }
    }

    /// Render to a final size calculated from the original photo, even from a rounded proxy.
    pub fn exact(width: usize, height: usize) -> Self {
        Self { exact_size: true, ..Self::fit(width, height) }
    }

    /// Whether this request needs only the deep samples.
    pub fn deep_only(&self) -> bool {
        self.omit_deep_preview && matches!(self.depth, OutputDepth::U16 | OutputDepth::F32Linear)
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
    /// A [`RenderRequest::deep_only`] render has no companion (`0 × 0`, no pixels).
    pub image: Rgba8,
    /// A [`RenderRequest::deep_only`] render has no histogram (empty channels and zero total).
    pub histogram: Histogram,
    /// The high-bit-depth result when [`RenderRequest::depth`] asks for one.
    pub deep: Option<DeepImage>,
    /// Straight alpha (0..1) of the output, the size of `deep` when present or `image` otherwise.
    /// Present when the request keeps the source's transparency and the source has some ([`RenderRequest::alpha`]).
    pub alpha: Option<Plane>,
}

impl Rendered {
    /// Assemble finished deep samples and, when requested, their 8-bit companion and histogram.
    pub fn from_deep(deep: DeepImage, req: &RenderRequest) -> Self {
        let (image, histogram) = if req.deep_only() {
            (Rgba8::new(0, 0), Histogram { r: Vec::new(), g: Vec::new(), b: Vec::new(), luma: Vec::new(), total: 0, hdr: None, hdr_union: None })
        } else {
            let image = deep.to_rgba8();
            let histogram = Histogram::of_srgb8(&image);
            (image, histogram)
        };
        Self { image, histogram, deep: Some(deep), alpha: None }
    }
}

/// Everything the per-pixel stage needs, precomputed at output resolution.
///
/// The image and planes are computed *before exposure* (so they can be reused while exposure is
/// dragged): the per-pixel stage multiplies the image by `gain` and shifts log planes by `ev`.
/// Spatial filters on log luminance are shift-equivariant, so this equals filtering after exposure.
#[non_exhaustive]
pub struct Prepared {
    pub img: Arc<Rgb32f>,
    /// Log2 luminance relative to middle grey (before exposure: add `ev`).
    pub log_l: Arc<Plane>,
    pub base: Arc<Plane>,
    /// `base` of the photo's starting colour, for process V58's Shadows on a source decoded for a look ([`looks::Starting`]).
    pub starting_base: Option<Arc<Plane>>,
    pub clarity_blur: Option<Arc<Plane>>,
    pub texture_blur: Option<Arc<Plane>>,
    /// Log luminance blurred at the sharpen radius (the pixel-scale band sharpening boosts).
    pub sharpen_blur: Option<Arc<Plane>>,
    pub dark: Option<Arc<Plane>>,
    /// The whole-frame haze map for V30 Dehaze ([`Plan::haze`]).
    pub haze: Option<Arc<haze::HazeMap>>,
    /// Blurred chromaticity (`rgb / Y`) for local Moiré / Noise.
    pub chroma_blur: Option<Arc<Rgb32f>>,
    /// Airlight of `dark` (before exposure).
    pub air: f32,
    /// The whole frame's tonal range for process V22's Highlights and process V58's Shadows (before exposure; [`Plan::hs_range`]).
    pub hs_range: Option<hs_range::FrameRange>,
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
    frame.native_size = info.native_size.or_else(|| {
        let src_long = src.width.max(src.height);
        let nl = info.native_long.filter(|&n| n > src_long && src_long > 0)?;
        let scale = nl as f64 / src_long as f64;
        Some((((src.width as f64 * scale).round() as usize).max(1), ((src.height as f64 * scale).round() as usize).max(1)))
    });
    if s.optics.remove_ca && s.section_enabled("optics") {
        frame.add_lateral_ca(optics::estimate_lateral_ca(src));
        if apply_crop {
            // The estimated CA moves the colour planes too: keep the crop inside every one of them.
            frame.constrain_to_image(s.geometry.constrain_crop);
        }
    }
    frame
}

/// The frame of the whole photo with its lens corrections, without its crop, orientation and perspective.
fn photo_frame(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> geometry::Frame {
    let lens = DevelopSettings { process: s.process, optics: s.optics, disabled_sections: s.disabled_sections.clone(), ..Default::default() };
    frame_for(src, info, &lens, true)
}

/// Intermediate results of recent renders of one view, reused by [`render_cached`].
///
/// Each stage is keyed by exactly the inputs it depends on: the resampled source by the source
/// buffer, framing and output size; the white-balanced, retouched, denoised image by those plus
/// white balance, spots and noise reduction; each spatial plane by that plus its own radius; each
/// mask's alpha by its definition, the framing and, for masks that read them, that image and the
/// exposure ([`masks::alpha_key`]). Tone and colour edits can reuse the spatial stages, while an
/// exposure edit invalidates alphas that use exposure. Holds the last few output sizes (a
/// draft-size and a full-size render of the same view both stay warm).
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
            let bases = pl.base.iter().chain(&pl.starting_base).map(|x| &x.1);
            let planes = pl.log_l.iter().chain(bases).chain(pl.clarity.iter().map(|x| &x.1));
            let planes = planes.chain(pl.texture.iter().map(|x| &x.1)).chain(pl.sharpen.iter().map(|x| &x.1));
            for p in planes.chain(pl.dark.iter().map(|x| &x.1)).chain(e.masks.planes()) {
                add(Arc::as_ptr(p) as usize, size(p));
            }
            // the chroma plane of a Moiré or Noise mask is a whole colour image (#6007)
            if let Some((_, c)) = &pl.chroma {
                add(Arc::as_ptr(c) as usize, size(c));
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
    /// The noise at black the signed spot heal works in ([`black_noise`]), keyed by [`Plan::black_key`].
    black_noise: Option<(u64, Option<f32>)>,
    planes: local::Planes,
    /// Alphas of the last render's masks (kept across changes to the image: those of masks that
    /// don't read it stay valid).
    masks: masks::AlphaCache,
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
    /// The profile's imported look put something of its own in [`Self::settings`] ([`profiles::resolve`]): render-only
    /// state of this resolution, which can't be read from the resolved settings (a look's point curve applies only
    /// where the photo has none of its own, and the photo's own may equal it).
    pub profile_look_applied: bool,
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
    /// Key of the whole frame's noise at black ([`black_noise`]): what it is measured after, everything before
    /// noise reduction. Unlike [`Self::noise_key`] it leaves out the luminance NR settings, which it doesn't read.
    pub black_key: u64,
    /// Red eye / pet eye corrections with their detected pupils, in output pixels.
    pub eyes: Vec<redeye::EyeK>,
    /// The whole frame's dehaze airlight, for a windowed render (which can't see the whole frame).
    pub fixed_air: Option<f32>,
    /// V30 Dehaze's proxy of the whole output frame, shared across sizes and windows.
    pub haze: Option<Arc<haze::HazeMap>>,
    /// Process V22 with Highlights, or V58 with Shadows: the whole frame's tonal range ([`hs_range`]), from a small render of it so that
    /// every render of the photo (a window, a preview, an export) shares it. The light that Shadows follows is that of the uncropped
    /// photo, for a raw on [`SourceInfo::metering`].
    /// The ProRAW tone chain needs this range only for Highlights in a mask.
    pub hs_range: Option<hs_range::FrameRange>,
    /// A windowed render works on a larger window when spots reach into it (see
    /// [`spots::window_for_reads`]); this is the requested window inside the rendered one, which
    /// the result is cut to.
    pub keep: Option<PixelWindow>,
    /// The source's segmentation mattes ([`SourceInfo::mattes`]).
    pub mattes: Option<Arc<masks::Mattes>>,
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
    /// Set when Glow takes its light field from a separate whole-frame read ([`glow_field`]).
    /// The cache combines this key with source identity and any sampled alpha revision.
    pub glow_key: Option<u64>,
    alpha: bool,
    glow_size: (usize, usize),
    glow_source: Option<Weak<Rgb32f>>,
}

/// Long edge of the small render a windowed render estimates the whole frame's airlight from.
const AIRLIGHT_PROXY_EDGE: usize = 384;
/// Long edge of the small render a windowed render on Apple ProRAW reads Lightroom's Highlights /
/// Shadows neighbourhood from ([`local::frame_context`]).
const CONTEXT_PROXY_EDGE: usize = 512;

/// Resolve `s` against `src` for `req` (see [`Plan`]).
pub fn plan<'a>(src: &Rgb32f, info: &SourceInfo, s: &'a DevelopSettings, req: &RenderRequest) -> Plan<'a> {
    plan_with(Src::Borrowed(src), info, s, req, true)
}

/// Plan a render of an immutable shared source. What is measured on it, and Glow's source revision, can be reused while the photo is open.
pub fn plan_shared<'a>(src: &Arc<Rgb32f>, info: &SourceInfo, s: &'a DevelopSettings, req: &RenderRequest) -> Plan<'a> {
    plan_with(Src::Shared(src), info, s, req, true)
}

fn resolve_render_settings<'a>(src: &Rgb32f, info: &SourceInfo, s: &'a DevelopSettings, overlay: Overlay) -> (Cow<'a, DevelopSettings>, bool) {
    let (resolved, profile_look_applied) = profiles::resolve(s, info);
    let mut settings = match resolved {
        Cow::Borrowed(b) => upright::resolve(src, info, b),
        Cow::Owned(o) => Cow::Owned(upright::resolve(src, info, &o).into_owned()),
    };
    visualize::adjust_settings(overlay, &mut settings);
    (settings, profile_look_applied)
}

// Scene-linear taps use the frame without what is measured on it for the tone stages.
fn plan_with<'a>(source: Src<'_>, info: &SourceInfo, s: &'a DevelopSettings, req: &RenderRequest, measure: bool) -> Plan<'a> {
    let src = source.image();
    let (mut settings, profile_look_applied) = resolve_render_settings(src, info, s, req.overlay);
    let mut frame = frame_for(src, info, &settings, req.apply_crop);
    frame.downscale = req.downscale.filter();
    let (full_w, full_h) = req.size(&frame);
    let alpha = render_alpha(src, info, req.alpha).is_some();
    let (nw, nh) = frame.native_size();
    let native = ((nw.round() as usize).max(1), (nh.round() as usize).max(1));
    let downsized_glow = glow::active(&settings) && (native.0 > full_w || native.1 > full_h);
    let glow_size = if downsized_glow { native } else { (full_w, full_h) };
    // A window shares its spot sources with other windows of the whole frame.
    if req.window.is_some() && settings.spots.iter().any(|sp| sp.source_offset.is_none()) {
        let proxy = spots::SourceProxy::new(src, info, &settings);
        let picked: Vec<Option<lightcraft_geom::Point>> =
            settings.spots.iter().map(|sp| sp.source_offset.or_else(|| proxy.as_ref()?.pick(sp, None))).collect();
        for (sp, o) in settings.to_mut().spots.iter_mut().zip(picked) {
            sp.source_offset = o;
        }
    }
    let s = &*settings;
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
    let mut glow_proxy = downsized_glow;
    let haze = (measure && haze::wanted(s)).then(|| haze::for_frame(source, info, s, &frame));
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
            let mut work = reads_after_lin(s, masks::max_masks(&frame, full_w, full_h), full_w, full_h, px_per_long, detail_scale, work);
            // Glow scatters across the frame, so a zoom window must not change its highlight
            // extraction or clip its light trails. A small frame renders whole before cropping
            // (exact); a large one adds the light field of a whole-frame proxy ([`glow_field`]).
            if glow::active(s) {
                if full_w.saturating_mul(full_h) <= glow::EXACT_WINDOW_PIXELS {
                    work = PixelWindow { x: 0, y: 0, w: full_w, h: full_h };
                } else {
                    glow_proxy |= (work.w, work.h) != (full_w, full_h);
                }
            }
            // An exact Glow render measures its own neighbourhood and airlight before cropping.
            let exact_glow = glow::active(s) && (work.w, work.h) == (full_w, full_h);
            if !exact_glow {
                if !haze::active(s) && s.section_enabled("effects") && (s.effects.dehaze != 0.0 || s.masks.iter().any(|m| m.adjust.dehaze != 0.0)) {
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
            let frame = if exact_glow { frame } else { frame.window(full_w, full_h, work) };
            (frame, work.w, work.h)
        }
        None => (frame, full_w, full_h),
    };
    let geo = hash_of((format!("{frame:?}"), w, h));
    let (wb_t, wb_tint) = local::effective_wb(info, s);
    let eyes = redeye::resolve(src, s, &frame, w, h, px_per_long);
    let d = &s.detail;
    let signed_nr = uses_signed_nr(s, info, detail_scale);
    let pre_nr_base = hash_of((
        geo,
        // (the matrix holds the camera's colour model, which can change with the same pixels too)
        (
            [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
            local::wb_matrix_for(info, s).map(|m| m.map(|r| r.map(f32::to_bits))),
        ),
        // Updating or undoing the process can switch between legacy, checked and bounded Bradford WB.
        (local::checked_wb(s), local::smooth_wb_tint(s)),
        format!("{:?}", s.spots),
        // the process picks how spots heal (Update to Current Process, undo)
        (!s.spots.is_empty()).then(|| spots::HealMethod::of(s)),
        format!("{eyes:?}"),
        // defringe runs in this stage, and the Optics section's eye switches it off
        (s.section_enabled("optics"), format!("{:?}", s.optics)),
        // and the local tone mapping, by the map it applies, which can change with the same pixels, as can the kind of decode
        // they come from: one for a look leaves them signed (reviews on #6877)
        (local_tone::id(info, s), looks::deferred_id(info)),
        // and Convert Negative
        negative::cache_key(s),
        src_long,
        // and the lens blur (after noise reduction, but a draft must not reuse planes without it)
        lens_blur::key(s, masks::max_masks(&frame, w, h)),
        signed_nr,
    ));
    let nr = [d.nr_luminance, d.nr_detail, d.nr_contrast, d.nr_color, d.nr_color_detail, d.nr_color_smoothness].map(f64::to_bits);
    let glow_context = glow::active(s).then(|| {
        let limit = masks::max_masks(&full.0, full.1, full.2);
        let blur_scale = px_per_long.max(full.0.px_per_long(glow_size.0));
        let mattes = info.mattes.as_ref().filter(|_| lens_blur::blurs(s, limit, blur_scale)).map(|m| {
            use std::hash::{Hash, Hasher};
            let mut key = std::hash::DefaultHasher::new();
            for (kind, plane) in m.iter() {
                (kind.code(), plane.width, plane.height, &plane.data).hash(&mut key);
            }
            key.finish()
        });
        hash_of((
            (format!("{:?}", full.0), full.1, full.2, glow_size, native_long),
            local::wb_matrix_for(info, s).map(|m| m.map(|r| r.map(f32::to_bits))),
            format!("{:?}", (&s.process, &s.disabled_sections, &s.spots, &s.red_eye, &s.optics)),
            format!("{:?}", negative::enabled(s).then_some(&s.negative)),
            info.local_tone.as_ref().filter(|_| local_tone::enabled(info, s)).map(|lt| format!("{lt:?}")),
            // The field's input can run signed NR at a different scale from the output.
            (info.raw, signed_nr, looks::keeps_negatives(info), d.nr_outliers, alpha),
            lens_blur::key(s, limit),
            mattes,
            glow::key(s),
        ))
    });
    // Glow is downstream of the noise model. Cached linear images and their planes include Glow.
    let pre_nr_key = glow_context.map_or(pre_nr_base, |key| hash_of((pre_nr_base, key)));
    let lin_key = hash_of((pre_nr_key, nr, detail_scale.to_bits(), local::joint_colour_nr(s)));
    // The light field key is independent of the output window and all stages after Glow.
    let glow_key = glow_context.filter(|_| glow_proxy).map(|key| hash_of((key, nr, detail_scale.to_bits(), local::joint_colour_nr(s))));
    let noise_key = hash_of((pre_nr_base, [d.nr_luminance, d.nr_detail, d.nr_contrast].map(f64::to_bits), detail_scale.to_bits()));
    let black_key = hash_of((pre_nr_base, detail_scale.to_bits()));
    let mut plan = Plan {
        settings,
        profile_look_applied,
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
        black_key,
        eyes,
        fixed_air: None,
        haze,
        hs_range: None,
        keep,
        mattes: info.mattes.clone(),
        full,
        lr_tone,
        frame_context: None,
        origin,
        glow_key,
        alpha,
        glow_size,
        glow_source: match source {
            Src::Shared(shared) if glow_key.is_some() => Some(Arc::downgrade(shared)),
            _ => None,
        },
    };
    let retouched_apart = downsized_glow || measure && hs_range::shadows_relative(&plan.settings, lr_tone);
    if retouched_apart && req.window.is_none() && plan.settings.spots.iter().any(spots::uses_auto_source) {
        // Resolve on exactly the scene the spots read at output size. Both renderers, the
        // native Glow extraction and the small render that Shadows reads then use those same
        // source locations.
        let (mut scene, _) = sample_scene(src, render_alpha(src, info, alpha), &plan);
        prepare_spot_input(&mut scene, info, &plan);
        let method = spots::HealMethod::of(&plan.settings);
        spots::resolve_auto_sources(&scene, &mut plan.settings.to_mut().spots, &plan.frame, plan.px_per_long, method);
    }
    let (s, frame) = (&*plan.settings, &plan.full.0);
    // a proxy of one fixed size whatever the output's, so a thumbnail, a preview, a window and an export share the range
    let measured = |frame| {
        let (pw, ph) = RenderRequest::fit(hs_range::PROXY_EDGE, hs_range::PROXY_EDGE).size(frame);
        local::Measured { frame, size: (pw.max(1), ph.max(1)), whole: true, shown: true, straight: req.alpha, haze: None }
    };
    // Shadows follows the light of the whole photo. It is measured on the picture that comes with the source for it, and otherwise
    // on the source. Then one measure is enough when the render shows the whole photo (no crop, or the crop tool).
    let photo_source = info.metering.as_ref().map_or(source, |m| Src::Shared(&m.image));
    let photo = (measure && hs_range::shadows_relative(s, lr_tone))
        .then(|| geometry::Frame { downscale: frame.downscale, uncropped: frame.uncropped, ..photo_frame(photo_source.image(), info, s) })
        .filter(|photo| info.metering.is_some() || photo != frame);
    let mut hs_range = (measure && hs_range::wanted_for_source(s, lr_tone))
        .then(|| local::Measured { whole: photo.is_none(), haze: plan.haze.as_ref(), ..measured(frame) })
        .and_then(|of| local::frame_range(source, info, s, of));
    if let (Some(range), Some(photo)) = (&mut hs_range, &photo)
        && let Some(light) = local::frame_range(photo_source, info, s, local::Measured { shown: false, ..measured(photo) })
    {
        range.measured_on(&light);
    }
    plan.hs_range = hs_range;
    if air_proxy.is_some() || context_proxy.is_some() {
        // (Glow brightens what Dehaze and the neighbourhood see: the proxies take the whole frame's light)
        let field = glow_field(src, info, &plan);
        let (s, frame, field) = (&*plan.settings, &plan.full.0, field.as_deref());
        let air = air_proxy.map(|(pw, ph)| local::frame_airlight(source, info, s, frame, pw, ph, field));
        let context = context_proxy.map(|(pw, ph)| local::frame_context(source, info, s, frame, pw, ph, field));
        (plan.fixed_air, plan.frame_context) = (air, context);
    }
    plan
}

fn uses_signed_nr(s: &DevelopSettings, info: &SourceInfo, detail_scale: f32) -> bool {
    info.raw
        && s.process.process() >= lightcraft_develop::Process::V19
        && local::nr_params(s, detail_scale).1.is_some()
        && local::nrc_params(s, detail_scale).is_some()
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
fn reads_after_lin(
    s: &DevelopSettings,
    limit: usize,
    full_w: usize,
    full_h: usize,
    px_per_long: f64,
    detail_scale: f32,
    work: PixelWindow,
) -> PixelWindow {
    let work = lens_blur::window_for_reads(s, limit, full_w, full_h, px_per_long, work);
    reads_joint_nr(s, full_w, full_h, detail_scale, work)
}

fn reads_joint_nr(s: &DevelopSettings, full_w: usize, full_h: usize, detail_scale: f32, work: PixelWindow) -> PixelWindow {
    if local::joint_colour_nr(s)
        && let Some(params) = local::nrc_params(s, detail_scale)
    {
        // The joint diffusion reads a chain of neighbours across its scales. Keep
        // those reads outside the requested zoom window, just as spot reads are, at every depth.
        let halo = params.passes.last().map_or(0, |p| (6.0 * p.sigma).ceil() as usize).saturating_add(4);
        grow_read(work, full_w, full_h, halo)
    } else {
        work
    }
}

/// The light field behind a window of a large frame or a downsized render ([`Plan::glow_key`]).
/// It takes the stages before Glow through the source-resolution pixels, within the tile budget,
/// and can be reused for another window at the same view scale.
pub fn glow_field(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<Arc<glow::Field>> {
    static CACHE: GlowFields = Mutex::new(Vec::new());
    glow_field_in(&CACHE, src, info, p)
}

/// The shared source's allocation cannot be reused while its weak reference is held.
/// Making it mutable either creates a new allocation or dissociates the weak reference.
enum GlowSource {
    Shared(Weak<Rgb32f>),
    Pixels(u128),
}

impl GlowSource {
    fn new(src: &Rgb32f, shared: Option<&Weak<Rgb32f>>) -> Self {
        if let Some(shared) = shared
            && shared.upgrade().is_some_and(|image| std::ptr::eq(image.as_ref(), src))
        {
            return Self::Shared(shared.clone());
        }
        let mut digest = imported::Digest::new();
        digest.u64(src.width as u64).u64(src.height as u64);
        let mut bytes = [0; 4096];
        for channels in src.data.as_flattened().chunks(bytes.len() / 4) {
            for (channel, word) in channels.iter().zip(bytes.as_chunks_mut::<4>().0) {
                *word = channel.to_le_bytes();
            }
            digest.bytes(&bytes[..channels.len() * 4]);
        }
        Self::Pixels(digest.finish())
    }

    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shared(a), Self::Shared(b)) => a.ptr_eq(b),
            (Self::Pixels(a), Self::Pixels(b)) => a == b,
            _ => false,
        }
    }
}

/// The plan keys the pre-Glow stages. Weak references track shared RGB and alpha revisions
/// without keeping their pixels alive.
struct GlowFieldKey {
    plan: u64,
    source: GlowSource,
    alpha: Option<Weak<Plane>>,
}

impl GlowFieldKey {
    fn matches(&self, other: &Self) -> bool {
        self.plan == other.plan
            && self.source.matches(&other.source)
            && match (&self.alpha, &other.alpha) {
                (Some(a), Some(b)) => a.ptr_eq(b),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Cached light fields, oldest first.
type GlowFields = Mutex<Vec<(GlowFieldKey, Arc<glow::Field>)>>;

fn glow_field_in(cache: &GlowFields, src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<Arc<glow::Field>> {
    let key = GlowFieldKey {
        plan: p.glow_key?,
        source: GlowSource::new(src, p.glow_source.as_ref()),
        alpha: info.alpha.as_ref().filter(|_| p.alpha).map(Arc::downgrade),
    };
    let lock = || cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, field)) = lock().iter().find(|(k, _)| k.matches(&key)) {
        return Some(field.clone());
    }
    let keep = |field: glow::Field| {
        let mut c = lock();
        if let Some((_, field)) = c.iter().find(|(k, _)| k.matches(&key)) {
            return Some(field.clone());
        }
        let field = Arc::new(field);
        c.push((key, field.clone()));
        if c.len() > GLOW_FIELDS_KEPT {
            c.remove(0);
        }
        Some(field)
    };

    let s = &*p.settings;
    let (full, fw, fh) = &p.full;
    let limit = masks::max_masks(full, *fw, *fh);
    let (iw, ih) = p.glow_size;
    let input = glow_input_plan(src, info, p, iw, ih);
    let batches = match glow_tile_batches(&input, limit) {
        Some(batches) => batches,
        None if iw.saturating_mul(ih) <= GLOW_WHOLE_PIXELS => {
            let whole = PixelWindow { x: 0, y: 0, w: iw, h: ih };
            vec![vec![(whole, whole)]]
        }
        None => return keep(reduced_glow_field(src, info, p)?),
    };
    // Threshold full-resolution radiance so an isolated 1-2 px lamp still lights its surroundings.
    // Each read includes the neighbours its stages need; only the tile itself contributes to the seed.
    let mut extraction = glow::Extraction::at_size(s, (*fw, *fh), (iw, ih))?;
    let noise = colour_noise(src, info, &input);
    let black = black_noise(src, info, &input);
    let subject = if lens_blur::blurs(s, limit, input.px_per_long) { lens_blur::subject_estimate(src, s, p.mattes.as_deref()) } else { None };
    let mut sampler = full.window_sampler_with_alpha(src, render_alpha(src, info, p.alpha));
    for batch in batches {
        let reads: Vec<PixelWindow> = batch.iter().map(|(_, read)| *read).collect();
        let sampled = sampler.sample_with_alpha(iw, ih, &reads);
        for ((t, g), (mut img, mut alpha)) in batch.into_iter().zip(sampled) {
            let tile = Plan {
                settings: Cow::Borrowed(s),
                frame: if (g.w, g.h) == (iw, ih) { full.clone() } else { full.window(iw, ih, g) },
                w: g.w,
                h: g.h,
                eyes: input.eyes.iter().map(|e| redeye::shifted(e, g.x as f32, g.y as f32)).collect(),
                full: input.full.clone(),
                mattes: input.mattes.clone(),
                frame_context: None,
                haze: None,
                hs_range: None,
                glow_source: None,
                origin: (g.x, g.y),
                ..input
            };
            if let Some(a) = &alpha {
                geometry::bleed_colour(&mut img, a);
            }
            lin_cpu_with_alpha(&mut img, alpha.as_mut(), info, &tile, black);
            denoise_and_blur(&mut img, info, &tile, noise.as_ref(), subject.as_ref(), limit);
            if g != t {
                let (x, y) = (t.x - g.x, t.y - g.y);
                img = img.into_crop(x, y, t.w, t.h);
                alpha = alpha.map(|a| a.into_crop(x, y, t.w, t.h));
            }
            extraction.add_covered_tile(&img, alpha.as_ref(), (t.x, t.y), Some(full));
        }
    }
    keep(extraction.finish(s, p.px_per_long)?)
}

/// Row-major tile reads grouped by their combined pixel cost. A single oversized read or an
/// active blur pass needs the whole-frame fallback so neither clips a source patch at a tile edge.
fn glow_tile_batches(p: &Plan<'_>, lens_limit: usize) -> Option<Vec<Vec<(PixelWindow, PixelWindow)>>> {
    let s = &*p.settings;
    if lens_blur::blurs(s, lens_limit, p.px_per_long) {
        return None;
    }
    let (full, fw, fh) = &p.full;
    let halo = |sigma: f32| (6.0 * sigma).ceil() as usize + 4;
    let (lum, colour) = local::nr_params(s, p.detail_scale);
    let legacy_colour = if local::joint_colour_nr(s) { None } else { colour };
    let nr_halo = lum.map_or(0, |nr| halo(nr.sigma)) + legacy_colour.map_or(0, |nr| halo(nr.sigma));
    let defringe_halo = optics::defringe_params(s, p.px_per_long / optics::DEFRINGE_REF_LONG).map_or(0, |d| d.radius);
    let bleed_halo = if p.alpha { geometry::BLEED_RINGS } else { 0 };
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut batch_pixels = 0;
    for y in (0..*fh).step_by(GLOW_TILE) {
        for x in (0..*fw).step_by(GLOW_TILE) {
            let tile = PixelWindow { x, y, w: GLOW_TILE.min(*fw - x), h: GLOW_TILE.min(*fh - y) };
            // Work backwards: joint chroma and legacy NR, spot patches, defringe, and alpha bleed.
            let read = reads_joint_nr(s, *fw, *fh, p.detail_scale, tile);
            let read = grow_read(read, *fw, *fh, nr_halo);
            let read = spots::window_for_spot_reads(s, full, *fw, *fh, p.px_per_long, read)?;
            let read = grow_read(read, *fw, *fh, defringe_halo + bleed_halo);
            let pixels = read.w.saturating_mul(read.h);
            if pixels > GLOW_WHOLE_PIXELS {
                return None;
            }
            if batch.len() == GLOW_TILE_BATCH || batch_pixels + pixels > GLOW_WHOLE_PIXELS {
                batches.push(std::mem::take(&mut batch));
                batch_pixels = 0;
            }
            batch.push((tile, read));
            batch_pixels += pixels;
        }
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    Some(batches)
}

fn grow_read(win: PixelWindow, full_w: usize, full_h: usize, halo: usize) -> PixelWindow {
    let x = win.x.saturating_sub(halo);
    let y = win.y.saturating_sub(halo);
    let right = win.x.saturating_add(win.w).saturating_add(halo).min(full_w);
    let bottom = win.y.saturating_add(win.h).saturating_add(halo).min(full_h);
    PixelWindow { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) }.clamped(full_w, full_h)
}

/// [`glow_field`] of a frame too large to run through the stages before Glow whole at full resolution:
/// extracted from a render of the whole frame reduced to [`GLOW_WHOLE_PIXELS`].
// shortcut: a lamp smaller than the reduction is averaged with its surroundings before the extraction
// knee, so it lights less than at full resolution; extract tile by tile once Lens Blur can run on tiles.
fn reduced_glow_field(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<glow::Field> {
    let s = &*p.settings;
    let (full, fw, fh) = &p.full;
    let (iw, ih) = p.glow_size;
    let k = (GLOW_WHOLE_PIXELS as f64 / iw.saturating_mul(ih).max(1) as f64).sqrt().min(1.0);
    let w = ((iw as f64 * k) as usize).clamp(1, GLOW_WHOLE_PIXELS);
    let h = ((ih as f64 * k) as usize).clamp(1, GLOW_WHOLE_PIXELS / w);
    let reduced = glow_input_plan(src, info, p, w, h);
    let (mut img, mut alpha) = sample_scene(src, render_alpha(src, info, p.alpha), &reduced);
    lin_cpu_with_alpha(&mut img, alpha.as_mut(), info, &reduced, black_noise(src, info, &reduced));
    // The fallback uses the same mask limit as the render it stands in for.
    let limit = masks::max_masks(full, *fw, *fh);
    let subject = lens_blur::subject_estimate(src, s, reduced.mattes.as_deref());
    denoise_and_blur(&mut img, info, &reduced, colour_noise(src, info, &reduced).as_ref(), subject.as_ref(), limit);
    glow::field_with_frame(&img, alpha.as_ref(), s, (*fw, *fh), p.px_per_long, Some(full))
}

/// Scale the pre-Glow stages to their own input frame. This subplan only runs the stages that seed the field.
fn glow_input_plan<'a>(src: &Rgb32f, info: &SourceInfo, p: &'a Plan<'_>, w: usize, h: usize) -> Plan<'a> {
    let s = &*p.settings;
    let full = &p.full.0;
    let px_per_long = full.px_per_long(w);
    let detail_scale = local::detail_scale(px_per_long, p.native_long);
    Plan {
        settings: Cow::Borrowed(s),
        frame: full.clone(),
        w,
        h,
        px_per_long,
        detail_scale,
        signed_nr: uses_signed_nr(s, info, detail_scale),
        eyes: redeye::resolve(src, s, full, w, h, px_per_long),
        fixed_air: None,
        keep: None,
        mattes: p.mattes.clone(),
        full: (full.clone(), w, h),
        origin: (0, 0),
        glow_key: None,
        glow_source: None,
        haze: None,
        hs_range: None,
        frame_context: None,
        ..*p
    }
}

/// Add Glow to the rendered scene-linear image. Reuse a whole-frame field where the render
/// itself doesn't contain all the full-resolution pixels.
pub fn apply_glow(img: &mut Rgb32f, src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    apply_glow_with_alpha(img, None, src, info, p);
}

/// Apply Glow using the rendered image's post-retouch opacity when it preserves transparency.
fn apply_glow_with_alpha(img: &mut Rgb32f, alpha: Option<&Plane>, src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    if let Some(f) = glow_field(src, info, p) {
        f.add_to(img, p.origin, (p.full.1, p.full.2));
    } else {
        let size = (img.width, img.height);
        if let Some(f) = glow::field_with_frame(img, alpha, &p.settings, size, p.px_per_long, Some(&p.frame)) {
            f.add_to(img, (0, 0), size);
        }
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
    let mut tiles = timed("noise tile sampling", || full.sample_windows(src, *fw, *fh, &windows));
    // Each batch writes disjoint tiles in place. The fit still sees frame order.
    const BATCH: usize = 4;
    timed("noise tile preparation", || {
        for_rows(&mut tiles, BATCH, |batch, chunk| {
            for (img, t) in chunk.iter_mut().zip(&windows[batch * BATCH..]) {
                let frame = if (t.w, t.h) == (*fw, *fh) { full.clone() } else { full.window(*fw, *fh, *t) };
                let tile = Plan {
                    settings: Cow::Borrowed(s),
                    frame,
                    w: t.w,
                    h: t.h,
                    eyes: Vec::new(),
                    fixed_air: None,
                    haze: None,
                    hs_range: None,
                    keep: None,
                    mattes: None,
                    full: p.full.clone(),
                    frame_context: None,
                    glow_source: None,
                    ..*p
                };
                negative::apply_in(img, s, Some(&tile.frame));
                local_tone::apply(img, info, &tile);
                local::white_balance_for_nr(img, info, s, p.signed_nr);
                local::apply_luminance_nr(img, lum, local::nr_contrast_weight(s));
            }
        })
    });
    let noise = timed("noise tile fit", || nrc_joint::noise_of_owned_tiles(tiles));
    if let Some(t) = t {
        eprintln!("    nr colour noise model ({} tiles): {:.0} ms", windows.len(), t.elapsed().as_secs_f64() * 1e3);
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
                haze: None,
                hs_range: None,
                keep: None,
                mattes: None,
                full: p.full.clone(),
                frame_context: None,
                glow_source: None,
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
    lin_cpu_with_alpha(img, None, info, p, black);
}

/// [`lin_cpu`] of an image that keeps transparency: retouching moves its `alpha` with the colour.
fn lin_cpu_with_alpha(img: &mut Rgb32f, alpha: Option<&mut Plane>, info: &SourceInfo, p: &Plan<'_>, black: Option<f32>) {
    let s = &*p.settings;
    prepare_spot_input(img, info, p);
    // (a plan that keeps signed samples heals them signed at its measured noise at black; without a
    // measurement, as before V19)
    retouch(img, alpha, info, s, (&p.frame, p.px_per_long), &p.eyes, black.filter(|_| p.signed_nr));
}

/// The retouching of `img`, a render of a frame at so many pixels per long edge: its spots, then its red `eyes`. The spots
/// move `alpha` with the colour, and heal samples that were kept signed with their noise at `black`.
pub(crate) fn retouch(
    img: &mut Rgb32f,
    alpha: Option<&mut Plane>,
    info: &SourceInfo,
    s: &DevelopSettings,
    (frame, px_per_long): (&geometry::Frame, f64),
    eyes: &[redeye::EyeK],
    black: Option<f32>,
) {
    // A measured look needs signed healing even without colour NR. With no noise
    // estimate, LogSpace::signed uses its minimum scale.
    let black = black.or(looks::keeps_negatives(info).then_some(0.0));
    spots::apply_with_alpha(img, alpha, &s.spots, frame, px_per_long, spots::HealMethod::of(s), black);
    redeye::apply(img, eyes);
}

/// The scene that spot removal reads, before any spot has written to it.
fn prepare_spot_input(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    let s = &*p.settings;
    // The negative becomes a positive first. The camera's gain takes the as-shot development.
    negative::apply_in(img, s, Some(&p.frame));
    local_tone::apply(img, info, p);
    local::white_balance_for_nr(img, info, s, p.signed_nr);
    optics::defringe_for_source(img, s, p.px_per_long / optics::DEFRINGE_REF_LONG, looks::keeps_negatives(info));
}

fn denoise_and_blur(
    img: &mut Rgb32f,
    info: &SourceInfo,
    p: &Plan<'_>,
    noise: Option<&nrc_joint::JointNoise>,
    subject: Option<&lens_blur::SubjectEstimate>,
    limit: usize,
) {
    denoise_scene(img, info, p, noise);
    lens_blur::apply_up_to(img, p, subject, limit, None);
}

fn denoise_scene(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>, noise: Option<&nrc_joint::JointNoise>) {
    local::denoise(img, &p.settings, p.detail_scale, noise);
    // Clamp signed samples after denoising so dark neutral areas keep their colour (#5639).
    if p.signed_nr && !looks::keeps_negatives(info) {
        local::clamp_after_nr(img);
    }
}

fn render_alpha<'a>(src: &Rgb32f, info: &'a SourceInfo, keep: bool) -> Option<&'a Plane> {
    info.alpha_of(src).filter(|_| keep).map(Arc::as_ref)
}

fn sample_scene(src: &Rgb32f, alpha: Option<&Plane>, p: &Plan<'_>) -> (Rgb32f, Option<Plane>) {
    if let Some(a) = alpha {
        let (mut img, alpha) = p.frame.sample_with_alpha(src, a, p.w, p.h);
        // Fill hidden colour so spatial stages can read across transparent edges.
        geometry::bleed_colour(&mut img, &alpha);
        (img, Some(alpha))
    } else {
        (p.frame.sample(src, p.w, p.h), None)
    }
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
    let plan = plan_with(src.into(), info, &rendition, req, false);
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
pub fn hdr_histogram<'s>(src: impl Into<Src<'s>>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Option<Histogram> {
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
        overlay: req.overlay.for_hdr_histogram(),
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
pub fn render<'s>(src: impl Into<Src<'s>>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Rendered {
    render_impl(src.into(), info, s, req, None, None)
}

/// [`render`], reusing (and refreshing) the intermediate results in `cache`. The output is
/// identical to [`render`]'s.
pub fn render_cached(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, cache: &StageCache) -> Rendered {
    render_impl(Src::Shared(src), info, s, req, Some(cache), None)
}

/// The source of a render. What a render measures on a shared one is kept for its next renders, which know it by its
/// buffer; a borrowed one is measured by each of them.
#[derive(Clone, Copy)]
pub enum Src<'a> {
    Borrowed(&'a Rgb32f),
    Shared(&'a Arc<Rgb32f>),
}

impl<'a> From<&'a Rgb32f> for Src<'a> {
    fn from(src: &'a Rgb32f) -> Self {
        Src::Borrowed(src)
    }
}

impl<'a> From<&'a Arc<Rgb32f>> for Src<'a> {
    fn from(src: &'a Arc<Rgb32f>) -> Self {
        Src::Shared(src)
    }
}

impl<'a> Src<'a> {
    fn image(self) -> &'a Rgb32f {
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

/// Run the whole-frame CPU stages of an existing render plan, including mask
/// evaluation. A GPU finish can then consume arbitrary rows without halos.
pub fn prepare_for_finish(src_img: &Rgb32f, info: &SourceInfo, plan: &Plan<'_>, req: &RenderRequest) -> Prepared {
    prepare_cpu(&Src::Borrowed(src_img), info, plan, req, None, &mut None).0
}

fn prepare_cpu(
    src: &Src<'_>,
    info: &SourceInfo,
    plan: &Plan<'_>,
    req: &RenderRequest,
    cache: Option<&StageCache>,
    t: &mut Option<std::time::Instant>,
) -> (Prepared, Option<Plane>) {
    let src_img = src.image();
    let Plan { ref frame, w, h, geo, lin_key, .. } = *plan;
    let s = &*plan.settings;

    // an output that keeps transparency: the flattened pixels and their alpha are resampled
    // together and unflattened after (`Frame::sample_with_alpha`, issue #2976)
    let alpha_src = render_alpha(src_img, info, plan.alpha);
    let shared = match (src, cache) {
        // (the straight colour is this render's own: no stage of an earlier render applies to it)
        (Src::Shared(a), Some(c)) if alpha_src.is_none() => Some((*a, c)),
        _ => None,
    };
    let cached = shared.and_then(|(a, c)| c.get(a, geo));
    let (sampled, mut alpha) = match &cached {
        Some(e) => (e.sampled.clone(), None),
        None => {
            let (img, alpha) = sample_scene(src_img, alpha_src, plan);
            (Arc::new(img), alpha)
        }
    };
    let cache_target = shared.map(|(source, cache)| (source, cache, Arc::clone(&sampled)));
    lap("sample", t);

    let mut colour_noise = cached.as_ref().and_then(|e| e.colour_noise).filter(|(k, _)| *k == plan.noise_key);
    let mut black = cached.as_ref().and_then(|e| e.black_noise).filter(|(k, _)| *k == plan.black_key);
    let lin = match cached.as_ref().and_then(|e| e.lin.clone()).filter(|(k, _)| *k == lin_key) {
        Some((_, img)) => img,
        None => {
            // Without a cache the resampled buffer is ours: work on it in place.
            let mut img = Arc::unwrap_or_clone(sampled);
            let (_, b) = *black.get_or_insert_with(|| (plan.black_key, black_noise(src_img, info, plan)));
            lin_cpu_with_alpha(&mut img, alpha.as_mut(), info, plan, b);
            if colour_noise.is_none() {
                colour_noise = self::colour_noise(src_img, info, plan).map(|n| (plan.noise_key, n));
            }
            // (made only here: a render that finds this stage cached, as in an exposure drag, doesn't read it)
            let subject = lens_blur::subject_estimate(src_img, s, plan.mattes.as_deref());
            denoise_and_blur(&mut img, info, plan, colour_noise.as_ref().map(|c| &c.1), subject.as_ref(), masks::max_masks(frame, w, h));
            apply_glow_with_alpha(&mut img, alpha.as_ref(), src_img, info, plan);
            Arc::new(img)
        }
    };
    lap("wb/spots/nr", t);
    let (planes, mut alphas) = cached.map_or_else(|| (None, masks::AlphaCache::default()), |e| (Some(e.planes), e.masks));
    let mut planes = match planes {
        Some(p) if p.key == lin_key => p,
        // A draft while noise reduction changes (a slider drag): the wide, edge-aware planes of the
        // image before the change stand in (noise reduction barely moves a blur that wide); the
        // per-pixel log luminance and the fine texture band are redone. Keyed so a full-quality
        // render never takes them.
        Some(p) if req.quality == Quality::Draft && p.pre_nr == plan.pre_nr_key => p.for_other_nr(),
        _ => local::Planes { key: lin_key, pre_nr: plan.pre_nr_key, ..Default::default() },
    };
    let alpha_cache = cache_target.as_ref().map(|_| &mut alphas);
    let mut prep = local::prepare(lin.clone(), info, plan, req.quality, &mut planes, alpha_cache);
    if let Some(a) = plan.fixed_air {
        prep.air = a;
    }
    prep.hs_range.clone_from(&plan.hs_range);
    lap("prepare", t);
    if let Some((a, c, sampled)) = cache_target {
        c.put(CacheEntry {
            src: Arc::downgrade(a),
            geo,
            sampled,
            lin: Some((lin_key, lin)),
            colour_noise,
            black_noise: black,
            planes,
            masks: alphas,
        });
    }
    (prep, alpha)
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
    let plan = match &src {
        Src::Borrowed(src) => plan(src, info, s, req),
        Src::Shared(src) => plan_shared(src, info, s, req),
    };
    let (prep, alpha) = prepare_cpu(&src, info, &plan, req, cache, &mut t);
    if let Some(input) = input {
        return curve_input::finish(&prep, &plan, info, req, input);
    }
    let alpha = match (alpha, plan.keep) {
        (Some(a), Some(k)) => Some(a.crop(k.x, k.y, k.w, k.h)),
        (a, _) => a,
    };
    if req.depth != OutputDepth::U8 {
        let deep = finish::finish_deep(&prep, &plan, info, req);
        let deep = match plan.keep {
            Some(k) => deep.crop(k.x, k.y, k.w, k.h),
            None => deep,
        };
        let rendered = Rendered { alpha, ..Rendered::from_deep(deep, req) };
        lap("finish (deep)", &mut t);
        return rendered;
    }
    let image = finish::finish(&prep, &plan, info, req);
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
        if let Some(hdr) = render(src, info, edit, &hreq).deep {
            visualize::hdr_range(&mut image, &hdr, req.space.luma());
        }
        lap("visualize hdr", &mut t);
    }
    Rendered { image, histogram, deep: None, alpha }
}

/// The colour a colour-range mask would sample at normalized image point `p` (OkLab of the
/// exposed scene colours, as [`MaskShape::ColorRange`](lightcraft_develop::MaskShape) compares
/// them), averaged over 3 × 3 pixels of a render fitting `req`. `None` outside the image.
pub fn color_range_sample(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, p: lightcraft_geom::Point) -> Option<[f64; 3]> {
    ColorRangePicker::new(src, info, s, req, None).point(p)
}

/// Points of the sampling grid across each side of an area ([`color_range_sample_area`]).
const AREA_GRID: usize = 32;

/// The colours a colour range already holds, and its Refine (0..100): what an area leaves out.
#[derive(Debug, Clone, Copy)]
pub struct Covered<'a> {
    pub colors: &'a [[f64; 3]],
    pub refine: f64,
}

/// What [`color_range_sample_area`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AreaColors {
    /// The representative colours, at most the `max` asked for.
    pub colors: Vec<[f64; 3]>,
    /// Colours not covered by `near` were left out because their group is under 5 % of the area.
    pub specks: bool,
    /// Colours not covered by `near` were left out because `max` was reached.
    pub capped: bool,
}

/// The colours a colour-range mask would sample over the rectangle with opposite corners `a` and
/// `b` (normalized image points, as [`color_range_sample`] takes them): at most `max`
/// representative ones, leaving out what the colours in `near` (already sampled) select fully at
/// their Refine.
///
/// The rectangle is axis-aligned in output pixels, the photo as it is shown (cropped and
/// straightened), so it is exactly the rectangle drawn on screen, also with a rotated crop. It is
/// clipped to the image; `None` when nothing of it is on the image. An empty list with a
/// non-empty `near` means everything there is already covered, unless `specks` says that the
/// colours that are not were too small to keep.
pub fn color_range_sample_area(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    area: [lightcraft_geom::Point; 2],
    near: Covered<'_>,
    max: usize,
) -> Option<AreaColors> {
    ColorRangePicker::new(src, info, s, req, None).area(area, near, max)
}

/// The scene guide a Color Range mask samples, with the exposure gain used for colour comparison.
pub struct ColorRangePicker {
    img: Rgb32f,
    frame: geometry::Frame,
    gain: f32,
}

impl ColorRangePicker {
    /// A mask used by Lens Blur picks from the input of its first blur pass. Other masks pick
    /// after Glow. Pass `None` for the ordinary mask guide.
    pub fn new(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, mask: Option<u32>) -> Self {
        // Match the render's section eyes and HDR/SDR exposure.
        let effective = s.effective();
        let rendition = settings_for(&effective, req);
        let plan = plan_with(src.into(), info, &rendition, req, false);
        let (mut img, mut alpha) = sample_scene(src, render_alpha(src, info, plan.alpha), &plan);
        lin_cpu_with_alpha(&mut img, alpha.as_mut(), info, &plan, black_noise(src, info, &plan));

        let limit = masks::max_masks(&plan.frame, plan.w, plan.h);
        let stop_before = mask.filter(|&id| lens_blur::reads_mask(&plan.settings, limit, id));
        let glow = glow::active(&plan.settings);
        if glow || stop_before.is_some() || plan.signed_nr {
            denoise_scene(&mut img, info, &plan, colour_noise(src, info, &plan).as_ref());
        }
        if glow || stop_before.is_some() {
            let subject = lens_blur::subject_estimate(src, &plan.settings, plan.mattes.as_deref());
            lens_blur::apply_up_to(&mut img, &plan, subject.as_ref(), limit, stop_before);
        }
        if glow && stop_before.is_none() {
            apply_glow_with_alpha(&mut img, alpha.as_ref(), src, info, &plan);
        }
        let gain = (plan.settings.light.exposure as f32).exp2();
        Self { img, frame: plan.frame, gain }
    }

    /// Pick a point as in [`color_range_sample`].
    pub fn point(&self, p: lightcraft_geom::Point) -> Option<[f64; 3]> {
        let (w, h) = (self.img.width, self.img.height);
        let o = self.frame.norm_to_out(w, h).apply(p);
        let (cx, cy) = (o.x.floor() as i64, o.y.floor() as i64);
        if cx < 0 || cy < 0 || cx >= w as i64 || cy >= h as i64 {
            return None;
        }
        Some(select_lab_3x3(&self.img, 0..w, 0..h, cx as usize, cy as usize, self.gain))
    }

    /// Pick representative colours as in [`color_range_sample_area`].
    pub fn area(&self, [a, b]: [lightcraft_geom::Point; 2], near: Covered<'_>, max: usize) -> Option<AreaColors> {
        let (w, h) = (self.img.width, self.img.height);
        let to_out = self.frame.norm_to_out(w, h);
        let (a, b) = (to_out.apply(a), to_out.apply(b));
        if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite()) {
            return None;
        }
        // the pixels touched on one axis, as a start and a count (at least one)
        let span = |u: f64, v: f64, len: usize| {
            let (lo, hi) = (u.min(v), u.max(v));
            if len == 0 || hi < 0.0 || lo >= len as f64 {
                return None;
            }
            let first = lo.max(0.0).floor() as usize;
            let past = (hi.min(len as f64).ceil() as usize).max(first + 1).min(len);
            Some((first, past - first))
        };
        let (x0, nx) = span(a.x, b.x, w)?;
        let (y0, ny) = span(a.y, b.y, h)?;
        // evenly spread: each pixel once when there are no more than the grid has
        let at = |first: usize, len: usize, i: usize| first + (2 * i + 1) * len / (2 * len.min(AREA_GRID));
        let mut points = Vec::with_capacity(nx.min(AREA_GRID) * ny.min(AREA_GRID));
        for j in 0..ny.min(AREA_GRID) {
            for i in 0..nx.min(AREA_GRID) {
                // (nothing outside the rectangle is averaged in)
                let lab = select_lab_3x3(&self.img, x0..x0 + nx, y0..y0 + ny, at(x0, nx, i), at(y0, ny, j), self.gain);
                if lab.iter().all(|v| v.is_finite()) {
                    points.push(lab);
                }
            }
        }
        Some(representative_colors(points, near, max))
    }
}

/// The mean selection-space OkLab of the 3 × 3 pixels around (`cx`, `cy`), those of them within the
/// columns `xs` and rows `ys` of the image, which hold that pixel.
fn select_lab_3x3(img: &Rgb32f, xs: std::ops::Range<usize>, ys: std::ops::Range<usize>, cx: usize, cy: usize, gain: f32) -> [f64; 3] {
    let mut acc = [0f64; 3];
    let mut n = 0.0;
    for y in cy.saturating_sub(1).max(ys.start)..(cy + 2).min(ys.end) {
        for x in cx.saturating_sub(1).max(xs.start)..(cx + 2).min(xs.end) {
            let c = img.data[y * img.width + x].map(|v| v * gain);
            let lab = lightcraft_color::perceptual::oklab_from_2020(masks::tonemap_for_select(c));
            for k in 0..3 {
                acc[k] += lab[k] as f64;
            }
            n += 1.0;
        }
    }
    acc.map(|v| v / n)
}

/// Up to `max` colours standing for `points`: first those `near` selects fully at its Refine are
/// dropped, then the largest group within reach of one point is taken and one colour is kept for
/// it: its mean, or that point where the mean would not select it fully or `near` already selects
/// the mean. The points the kept colour selects fully are done with and the rest are grouped again,
/// until none are left or the groups get too small to matter. Ties go to the first point, so the
/// result is deterministic.
fn representative_colors(mut points: Vec<[f64; 3]>, near: Covered<'_>, max: usize) -> AreaColors {
    let dist = |a: &[f64; 3], b: &[f64; 3]| masks::color_range_distance(a.map(|v| v as f32), b.map(|v| v as f32));
    // what a sample selects fully at the mask's Refine: a colour beyond it is not covered
    let covered = masks::color_range_tolerance(near.refine) * 0.5;
    // grouping stays at what a sample selects fully at the default Refine
    let radius = masks::color_range_tolerance(50.0) * 0.5;
    let within = |a: &[f64; 3], b: &[f64; 3]| dist(a, b) <= radius;
    let total = points.len();
    points.retain(|p| !near.colors.iter().any(|s| dist(p, s) <= covered));
    let mut found = AreaColors::default();
    loop {
        let mut best: Option<([f64; 3], usize)> = None;
        for p in &points {
            let count = points.iter().filter(|q| within(q, p)).count();
            if best.is_none_or(|(_, most)| count > most) {
                best = Some((*p, count));
            }
        }
        let Some((centre, count)) = best else { break };
        // a speck (under 5 % of the area) is left out, unless it is all there is to start with: that is also what one
        // line of the grid along a hard edge comes to, whose 3 × 3 means blend the colours on both sides
        if count * 20 < total && !(found.colors.is_empty() && near.colors.is_empty()) {
            found.specks = true;
            break;
        }
        if found.colors.len() >= max {
            found.capped = true;
            break;
        }
        let mut sum = [0f64; 3];
        let mut n = 0.0;
        for q in points.iter().filter(|q| within(q, &centre)) {
            for k in 0..3 {
                sum[k] += q[k];
            }
            n += 1.0;
        }
        // (the group holds `centre` itself, so `n` is at least 1)
        let mean = sum.map(|v| v / n);
        // a group's mean can select none of its members fully, or be a colour `near` already selects
        // while no member is: the point they gathered round stands for them then
        let stands = dist(&centre, &mean) <= covered && !near.colors.iter().any(|s| dist(&mean, s) <= covered);
        let kept = if stands { mean } else { centre };
        // members the kept colour does not select fully stay, for a group of their own
        // (`centre` always goes, so this ends)
        points.retain(|q| dist(q, &kept) > covered);
        found.colors.push(kept);
    }
    found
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
        return Some(e.alpha.as_ref().clone());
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
            out.push(Cow::Borrowed(e.alpha.as_ref()));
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

/// Whether the photo renders in black & white (treatment, or one of the B&W profiles): it has no Point Color.
pub fn is_bw(s: &DevelopSettings) -> bool {
    s.treatment == lightcraft_develop::Treatment::Bw || s.profile.id == "lc.mono" || s.profile.id.starts_with("lc.bw.")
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
#[test]
fn glow_field_cache_tracks_sampled_alpha_without_retaining_it() {
    let (w, h) = (32, 24);
    let src = Arc::new(Rgb32f::filled(w, h, [0.5; 3]));
    let mut info = SourceInfo { alpha: Some(Arc::new(Plane::filled(w, h, 0.5))), ..Default::default() };
    let mut settings = DevelopSettings::default();
    settings.effects.glow.amount = 100.0;
    settings.effects.glow.range = 100.0;
    let cache = GlowFields::default();
    let field = |info: &SourceInfo, alpha| {
        let req = RenderRequest { alpha, ..RenderRequest::fit(w / 2, h / 2) };
        let p = plan_shared(&src, info, &settings, &req);
        glow_field_in(&cache, &src, info, &p).expect("a downsized render's light field")
    };
    let flattened = field(&info, false);
    let straight = field(&info, true);
    assert!(Arc::ptr_eq(&straight, &field(&info, true)));

    let alpha = info.alpha.as_mut().expect("the source alpha");
    Arc::make_mut(alpha).data.fill(1.0);
    let alpha = Arc::downgrade(alpha);
    assert!(Arc::ptr_eq(&flattened, &field(&info, false)));
    let changed = field(&info, true);
    let light = |field: &glow::Field| {
        let mut pixel = Rgb32f::new(1, 1);
        field.add_to(&mut pixel, (w / 4, h / 4), (w / 2, h / 2));
        pixel.get(0, 0)[0]
    };
    assert!(light(&changed) > light(&straight), "alpha changes the unflattened highlights");

    drop(info);
    assert!(alpha.upgrade().is_none(), "cached fields must release their source alpha");
}

#[cfg(test)]
fn downsized_clone(highlight: f32) -> (Rgb32f, DevelopSettings, RenderRequest) {
    use lightcraft_develop::{GlowStyle, Spot, SpotMode};
    use lightcraft_geom::Point;

    let src = Rgb32f::from_fn(512, 256, |x, y| if x.abs_diff(264) < 7 && y.abs_diff(136) < 7 { [highlight; 3] } else { [0.02; 3] });
    let mut s = DevelopSettings::default();
    s.effects.glow.style = GlowStyle::Bloom;
    s.effects.glow.range = 0.0;
    s.spots.push(Spot { mode: SpotMode::Clone, points: vec![Point::new(16.5 / 32.0, 8.5 / 16.0)], size: 0.001, feather: 0.0, ..Spot::default() });
    (src, s, RenderRequest::fit(32, 16))
}

#[cfg(test)]
#[test]
fn downsized_glow_below_the_knee_keeps_the_automatic_clone() {
    let (src, mut s, req) = downsized_clone(0.45);
    let info = SourceInfo::default();
    let cloned = render(&src, &info, &s, &req).image;
    let mut without_clone = s.clone();
    without_clone.spots.clear();
    assert_ne!(cloned, render(&src, &info, &without_clone, &req).image);

    s.effects.glow.amount = 100.0;
    assert_eq!(cloned, render(&src, &info, &s, &req).image);
}

#[cfg(test)]
#[test]
fn native_glow_uses_the_patch_picked_at_output_size() {
    let (src, mut s, req) = downsized_clone(8.0);
    let info = SourceInfo::default();
    let p = plan(&src, &info, &s, &req);
    let (mut img, _) = sample_scene(&src, None, &p);
    prepare_spot_input(&mut img, &info, &p);
    let l = spots::layout(&s.spots[0], &p.frame, p.w, p.h, p.px_per_long).expect("a visible clone");
    let (dx, dy) = spots::auto_source(&img, l.pts[0], l.r);
    let (w, h) = (p.w, p.h);

    s.effects.glow.amount = 100.0;
    let light = |s: &DevelopSettings| {
        let p = plan(&src, &info, s, &req);
        let field = glow_field_in(&GlowFields::default(), &src, &info, &p).expect("a native light field");
        let mut img = Rgb32f::new(p.w, p.h);
        field.add_to(&mut img, (0, 0), (p.w, p.h));
        img
    };
    let auto = light(&s);
    s.spots[0].source_offset = Some(lightcraft_geom::Point::new(f64::from(dx.round()) / w as f64, f64::from(dy.round()) / h as f64));
    assert_eq!(auto, light(&s));

    // The bright patch covers the entire search at native size. Copying within it leaves more light.
    s.spots[0].source_offset = Some(lightcraft_geom::Point::ZERO);
    let total = |img: &Rgb32f| img.data.iter().map(|p| p[0]).sum::<f32>();
    assert!(total(&auto) < total(&light(&s)));
}

#[cfg(test)]
#[test]
fn brush_budget_does_not_sample_the_glow_or_spot_proxies() {
    use lightcraft_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};

    let (src, mut s, mut req) = downsized_clone(0.45);
    s.effects.glow.amount = 100.0;
    s.masks.push(Mask {
        visible: true,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::default(),
            invert: false,
            shape: MaskShape::Brush { strokes: vec![BrushStroke { points: vec![lightcraft_geom::Point::new(0.5, 0.5)], ..BrushStroke::default() }] },
        }],
        ..Mask::default()
    });
    // Dab counts need the geometry, so they can be validated before the pixels are available.
    let dimensions_only = Rgb32f { data: Vec::new(), ..src };
    let info = SourceInfo::default();
    assert!(check_brush_budget(&dimensions_only, &info, &s, &req).is_ok());
    req.window = Some(PixelWindow { x: 14, y: 6, w: 5, h: 5 });
    assert!(check_brush_budget(&dimensions_only, &info, &s, &req).is_ok());
}

#[cfg(test)]
mod color_table_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_blacks;
#[cfg(test)]
mod tests_dehaze;
#[cfg(test)]
mod tests_dehaze_v30;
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
mod tests_local_curve;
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
mod tests_v19;
#[cfg(test)]
mod tests_window;
