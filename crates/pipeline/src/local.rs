//! Scene-linear preparation: white balance + exposure, and the spatial planes the per-pixel stage
//! needs (edge-aware base layer for highlights/shadows, clarity/texture bands, dehaze veil),
//! backed by `craft_develop::local`.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lightcraft_color::Xy;
use lightcraft_develop::{DevelopSettings, Process, RedEye, Spot};
use lightcraft_raster::blur::{gauss_taps, gaussian, gaussian_owned, gaussian_taps};
use lightcraft_raster::{Plane, Rgb32f, par_join};

use crate::geometry::{Frame, ViewWindow};
use crate::{Plan, Prepared, Quality, SourceInfo, Src, for_rows, masks, timed};

pub use craft_develop::local::{
    AIRLIGHT_STEP, BASE_COARSE_STEP, BASE_DETAIL, BASE_DETAIL_MAX, BASE_EPS, BaseKey, CHROMA_SIGMA, CLARITY_EPS, NRC_SAMPLES, NrColor, NrLum,
    NrcNoise, NrcParams, NrcPass, SHARPEN_SIGMA_MAX, SHARPEN_SIGMA_MIN, SharpenKey, airlight_of, base_detail_radius, dark_of, detail_scale,
    fit_nonneg_line, guided_fast_step, log_lum, plane_at, sharpen_gain, sharpen_sigma, texture_sigma,
};

/// Floor `v` at the lowest of black and the two inputs, preserving signed colours that already exist.
#[inline]
pub(crate) fn no_lower(v: f32, a: f32, b: f32) -> f32 {
    v.max(a.min(b).min(0.0))
}

/// The sigma of the luminance a pixel's weight in the local chromaticity blur is measured against, as a share of
/// that blur's sigma ([`chroma_plane`]). Chosen on made-up flat patches with shot and read noise and on edges between
/// dark and bright and between saturated colours (#2866): wider and the colour of the brighter side of an edge
/// reaches further into the darker one than before V37; narrower and it no longer averages the noise.
pub const CHROMA_LUMA_SHARE: f32 = 0.125;

/// Whether local Moiré and positive local Noise blur luminance-weighted chromaticity ([`chroma_plane`], process V37,
/// #2866). Before, every pixel's `rgb / Y` counted alike, and in noisy shadows the darkest pixels, whose `rgb / Y` is
/// mostly noise over almost nothing, pulled the average of a mask's shadows towards a tint. Not for a blur of
/// `sigma` on a `w × h` image whose luminance blur ([`chroma_luma_sigma`]) blurs nothing, a render whose uncropped
/// frame is under about 1 160 px on its long edge at the render's scale (`sigma` follows that scale, not the crop's
/// size): there each pixel's weight would be 1 but a black pixel's 0, which V31 counts as any other, so those
/// renders keep V31's plane exactly.
pub fn chroma_weighted(s: &DevelopSettings, sigma: f32, w: usize, h: usize) -> bool {
    s.process.process() >= Process::V37
        && lightcraft_raster::blur::radii_for(chroma_luma_sigma(sigma), w, h).is_some_and(|r| r.iter().any(|&r| r > 0))
}

/// The key of the blurred-chromaticity plane: its sigma, and whether it is weighted ([`chroma_weighted`]).
pub fn chroma_key(sigma: f32, weighted: bool) -> u32 {
    // (a sigma is positive: its sign bit is free)
    sigma.to_bits() | (u32::from(weighted) << 31)
}

/// The sigma of the luminance [`chroma_weigh`] measures a pixel against, for a chromaticity blur of `sigma`. Below
/// about 0.6 px it blurs nothing (`lightcraft_raster::blur::box_radii`), and [`chroma_weighted`] keeps V31's plane.
/// That is a render whose uncropped frame is under about 1 160 px on its long edge at the render's scale, where
/// resampling has already averaged most of the noise.
pub fn chroma_luma_sigma(sigma: f32) -> f32 {
    sigma * CHROMA_LUMA_SHARE
}

/// Process V37's blurred chromaticity for local Moiré and Noise: each pixel's `rgb / Y` weighted by its luminance
/// over the luminance around it, `Y / Ŷ` ([`chroma_weigh`], [`chroma_weight`], [`chroma_unweigh`]). In a flat area this is the blur of
/// `rgb` over the blur of `Y`, so the area keeps its average colour however noisy its darkest pixels; across an edge
/// both sides weigh about 1, as every pixel did before V37, but for a band about as wide as `Ŷ`'s blur, where the
/// darker side takes up to about a fifth more of the brighter side's colour and the brighter side less of the
/// darker's. The GPU twin is `lightcraft_gpu`'s `prepare` (`map.wgsl::chroma_weigh_k`, `chroma_weight_k`,
/// `chroma_unweigh_k`).
pub fn chroma_plane(img: &Rgb32f, sigma: f32) -> Rgb32f {
    // (each plane is blurred in place and dropped once read: the plane holds about as much as V31's)
    let around = gaussian_owned(img.map(|c| lightcraft_color::luminance_2020(c).max(0.0)), chroma_luma_sigma(sigma));
    let w = img.width;
    let mut weight = Plane::new(w, img.height);
    for_rows(&mut weight.data, w, |y, row| {
        for (x, q) in row.iter_mut().enumerate() {
            let i = y * w + x;
            *q = chroma_weight(img.data[i], around.data[i]);
        }
    });
    let mut weighed = Rgb32f::new(w, img.height);
    for_rows(&mut weighed.data, w, |y, row| {
        for (x, q) in row.iter_mut().enumerate() {
            let i = y * w + x;
            // (a signed pixel at or below zero luminance has no chromaticity: it stays out of the blur, as in
            // `blurred_chromaticity`)
            *q = if lightcraft_color::luminance_2020(img.data[i]) > 0.0 { chroma_weigh(img.data[i], around.data[i]) } else { [0.0; 3] };
        }
    });
    drop(around);
    let weight = gaussian_owned(weight, sigma);
    let mut out = gaussian_owned(weighed, sigma);
    for_rows(&mut out.data, w, |y, row| {
        for (x, q) in row.iter_mut().enumerate() {
            *q = chroma_unweigh(*q, weight.data[y * w + x]);
        }
    });
    out
}

/// A pixel's chromaticity `rgb / Y` times its weight `Y / Ŷ` (`around`), that is `rgb / Ŷ`; none where `Ŷ` is 0,
/// which takes the pixel to be black too.
#[inline]
pub fn chroma_weigh(c: [f32; 3], around: f32) -> [f32; 3] {
    if around > 0.0 { [c[0] / around, c[1] / around, c[2] / around] } else { [0.0; 3] }
}

/// A pixel's weight `Y / Ŷ` for [`chroma_weigh`]; none where `Ŷ` is 0. It is at most one over the centre tap of `Ŷ`'s
/// blur: a pixel near black can't dominate.
#[inline]
pub fn chroma_weight(c: [f32; 3], around: f32) -> f32 {
    if around > 0.0 { lightcraft_color::luminance_2020(c).max(0.0) / around } else { 0.0 }
}

/// The weighted average chromaticity from blurs of [`chroma_weigh`] and [`chroma_weight`]; none (0) where no pixel
/// in reach is above black.
#[inline]
pub fn chroma_unweigh(q: [f32; 3], weight: f32) -> [f32; 3] {
    if weight > 0.0 { [q[0] / weight, q[1] / weight, q[2] / weight] } else { [0.0; 3] }
}

/// White balance (relative to the source's as-shot white) and exposure, in place.
pub fn scene_linear_pre(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings) {
    wb_gain(img, info, s, 2f32.powf(s.light.exposure as f32), false);
}

/// White balance only (exposure is applied by the per-pixel stage, see [`crate::Prepared`]).
pub fn white_balance(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings) {
    wb_gain(img, info, s, 1.0, false);
}

/// Keep the negative half of the sensor noise until the joint colour filter has averaged it.
pub(crate) fn white_balance_for_nr(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings, retain_signed: bool) {
    if retain_signed {
        wb_gain(img, info, s, 1.0, true);
    } else {
        white_balance(img, info, s);
    }
}

/// The colour filter operates on signed samples, but stages after it still take nonnegative RGB.
pub(crate) fn clamp_after_nr(img: &mut Rgb32f) {
    let w = img.width;
    crate::for_rows(&mut img.data, w, |_, row| {
        for p in row {
            *p = p.map(|v| v.max(0.0));
        }
    });
}

fn wb_gain(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings, gain: f32, retain_signed: bool) {
    let m = wb_matrix_for(info, s);
    let deferred = crate::looks::keeps_negatives(info);
    let w = img.width;
    crate::for_rows(&mut img.data, w, |_, row| {
        for p in row.iter_mut() {
            let mut c = *p;
            if let Some(m) = &m {
                c = [
                    m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
                    m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
                    m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
                ];
            }
            let c = c.map(|v| v * gain);
            *p = if deferred {
                c.map(|v| if v.is_finite() { v } else { 0.0 })
            } else if retain_signed {
                c
            } else {
                c.map(|v| v.max(0.0))
            };
        }
    });
}

/// Whether `s` uses the checked Bradford white-balance adaptation (`Process::V10` on) instead
/// of the legacy matrix (V1 to V9, which stay frozen).
pub fn checked_wb(s: &DevelopSettings) -> bool {
    craft_develop::local::checked_wb(&crate::bridge::to_craft_settings(s))
}

/// Whether Bradford white balance bounds the cone responses before adapting the white point.
pub(crate) fn smooth_wb_tint(s: &DevelopSettings) -> bool {
    s.process.process() >= Process::V26
}

/// The white-balance matrix (linear Rec.2020) for the settings, or `None` when the as-shot white
/// is kept.
pub fn wb_matrix_for(info: &SourceInfo, s: &DevelopSettings) -> Option<[[f32; 3]; 3]> {
    let rebalance = |target: craft_color_transform::Xy| {
        let cc = info.camera_color.as_deref()?;
        lightcraft_raw::color::rebalance(&cc.tags, cc.developed_for, crate::bridge::from_craft_xy(target)).map(crate::bridge::to_craft_mat3)
    };
    let cb: Option<&dyn Fn(craft_color_transform::Xy) -> Option<craft_color_transform::Mat3>> =
        (info.camera_color.is_some() && info.raw && !info.relative_wb).then_some(&rebalance);
    let source = crate::bridge::to_craft_wb_source(info);
    let settings = crate::bridge::to_craft_settings(s);
    if smooth_wb_tint(s) {
        craft_develop::local::wb_matrix_for_with_smooth_tint(&source, &settings, cb)
    } else {
        craft_develop::local::wb_matrix_for_with(&source, &settings, cb)
    }
}

pub fn effective_wb(info: &SourceInfo, s: &DevelopSettings) -> (f64, f64) {
    craft_develop::local::effective_wb(&crate::bridge::to_craft_wb_source(info), &crate::bridge::to_craft_settings(s))
}

pub fn legacy_white(temp: f64, tint: f64, as_shot: (f64, f64)) -> Option<Xy> {
    craft_develop::local::legacy_white(temp, tint, as_shot).map(crate::bridge::from_craft_xy)
}

pub fn legacy_to_kelvin(temp: f64, tint: f64, as_shot: (f64, f64)) -> (f64, f64) {
    craft_develop::local::legacy_to_kelvin(temp, tint, as_shot)
}

pub fn kelvin_to_legacy(temp: f64, tint: f64, as_shot: (f64, f64)) -> Option<(f64, f64)> {
    craft_develop::local::kelvin_to_legacy(temp, tint, as_shot)
}

pub fn normalize_wb(d: &mut DevelopSettings, info: &SourceInfo) {
    let mut craft = crate::bridge::to_craft_settings(d);
    craft_develop::local::normalize_wb(&mut craft, &crate::bridge::to_craft_wb_source(info));
    d.wb.mode = crate::bridge::from_craft_wb_mode(craft.wb.mode);
    d.wb.temp = craft.wb.temp;
    d.wb.tint = craft.wb.tint;
    d.wb.scale = crate::bridge::from_craft_wb_scale(craft.wb.scale);
}

pub fn guided(p: &Plane, sigma: f32, eps: f32) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::guided(&crate::bridge::to_craft_plane(p), sigma, eps))
}

pub fn guided_fast(p: &Plane, sigma: f32, eps: f32) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::guided_fast(&crate::bridge::to_craft_plane(p), sigma, eps))
}

pub fn median_hv(p: &Plane, r: usize) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::median_hv(&crate::bridge::to_craft_plane(p), r))
}

pub fn tone_base_detail(s: &DevelopSettings, px_per_long: f64) -> usize {
    craft_develop::local::tone_base_detail(&crate::bridge::to_craft_settings(s), px_per_long)
}

pub fn tone_base(l: &Plane, sigma: f32, detail: usize, keeps_gaps: bool) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::tone_base(&crate::bridge::to_craft_plane(l), sigma, detail, keeps_gaps))
}

pub fn detail_free(l: &Plane, r: usize) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::detail_free(&crate::bridge::to_craft_plane(l), r))
}

pub fn nr_params(s: &DevelopSettings, scale: f32) -> (Option<NrLum>, Option<NrColor>) {
    craft_develop::local::nr_params(&crate::bridge::to_craft_settings(s), scale)
}

/// The Contrast slider as a 0..=1 weight. Hoisted out of the pixel loop, which used to divide by 100.
pub fn nr_contrast_weight(s: &DevelopSettings) -> f32 {
    let c = (s.detail.nr_contrast / 100.0) as f32;
    if c.is_finite() { c.clamp(0.0, 1.0) } else { 0.0 }
}

/// How much of a log-luminance residual noise reduction may still apply.
///
/// Contrast 0 returns 1, so the blend is the historical one. At 1 the knee is 0.04 stops and a
/// residual past about 0.08 stops is left alone.
pub fn nr_lum_keep(delta: f32, contrast: f32) -> f32 {
    if contrast == 0.0 {
        return 1.0;
    }
    let knee = 0.04 + (1.0 - contrast) * 0.2;
    1.0 - ((delta.abs() - knee) / knee).clamp(0.0, 1.0)
}

/// Luminance noise reduction with the contrast weight applied to the residual.
///
/// The guide is the log luminance of the pixel clamped to black, and a pixel whose luminance is at
/// or below zero keeps a gain of 1: both only matter for the signed samples process V19 keeps for
/// joint colour noise reduction (`Plan::signed_nr`). On nonnegative pixels (every process before
/// V19, and V19 without joint RAW colour noise reduction) this is the historical filter, bit for
/// bit. With the signed log luminance as the guide, a pixel at or below zero read as about 21 stops
/// below black (a pixel just above zero almost as far), the filter pulled it toward its
/// neighbours, and a gain of many stops multiplied whatever channel was positive into a bright
/// speck (#2598).
fn apply_luminance(img: &mut Rgb32f, nr: NrLum, contrast: f32) {
    let w = img.width;
    let l = img.map(|p| log_lum(p.map(|v| v.max(0.0))));
    let f = guided(&l, nr.sigma, nr.eps);
    crate::for_rows(&mut img.data, w, |y, row| {
        for (x, p) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let delta = f.data[i] - l.data[i];
            let d = delta * nr.k * nr_lum_keep(delta, contrast);
            let g = d.exp2();
            // (no gain where the signed luminance is at or below zero: there is no level to move)
            if lightcraft_color::luminance_2020(*p) > 0.0 {
                *p = p.map(|v| v * g);
            }
        }
    });
}

/// The chromaticity ([`masks::chromaticity`]) of `img` blurred by `sigma`. On signed samples (a look decode), a pixel at
/// or below zero luminance has none: its channels over the 1e-6 floor are hundreds of times the pixel, and would spill
/// into every neighbour. Such a pixel is left out of the average (the others weigh in by their share of it), and keeps
/// its own value where no pixel above zero is near. A nonnegative image is blurred as it is.
pub(crate) fn blurred_chromaticity(img: &Rgb32f, sigma: f32) -> Rgb32f {
    let chroma = img.map(masks::chromaticity);
    if !img.data.iter().flatten().any(|&v| v < 0.0) {
        return gaussian(&chroma, sigma);
    }
    let above = |p: [f32; 3]| lightcraft_color::luminance_2020(p) > 0.0;
    let mut kept = chroma.clone();
    for (c, p) in kept.data.iter_mut().zip(&img.data) {
        if !above(*p) {
            *c = [0.0; 3];
        }
    }
    let weight = img.map(|p| if above(p) { [1.0; 3] } else { [0.0; 3] });
    let (sum, norm) = (gaussian(&kept, sigma), gaussian(&weight, sigma));
    let data = sum
        .data
        .iter()
        .zip(&norm.data)
        .zip(&chroma.data)
        .map(|((s, n), c)| std::array::from_fn(|k| if n[k] > 1e-6 { s[k] / n[k] } else { c[k] }))
        .collect();
    Rgb32f { data, ..sum }
}

pub fn denoise(img: &mut Rgb32f, s: &DevelopSettings, scale: f32, colour_noise: Option<&crate::nrc_joint::JointNoise>) {
    // Run luminance here so Contrast and V19's signed-sample guard apply, then use the
    // shared colour step wherever it preserves the input's sign policy.
    let (lum, col) = nr_params(s, scale);
    if let Some(nr) = lum {
        apply_luminance(img, nr, nr_contrast_weight(s));
    }
    if let Some(nr) = col
        && !joint_colour_nr(s)
        && img.data.iter().flatten().any(|&v| v < 0.0)
    {
        // The shared legacy filter floors each channel at black. A deferred camera decode
        // needs its signed chromaticity for the look's inverse transform.
        let chroma = img.map(masks::chromaticity);
        let blurred = blurred_chromaticity(img, nr.sigma);
        let w = img.width;
        for_rows(&mut img.data, w, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                let i = y * w + x;
                let yl = lightcraft_color::luminance_2020(*p);
                // (a pixel at or below zero luminance has no level to scale its chromaticity by: it stays, as in
                // `apply_luminance`)
                if yl <= 0.0 {
                    continue;
                }
                let a = chroma.data[i];
                let b = blurred.data[i];
                *p = std::array::from_fn(|k| no_lower((a[k] + (b[k] - a[k]) * nr.t) * yl, p[k], b[k] * yl));
            }
        });
        return;
    }
    let mut rest = s.clone();
    rest.detail.nr_luminance = 0.0;
    let mut craft = crate::bridge::take_craft_rgb32f(img);
    craft_develop::local::denoise(&mut craft, &crate::bridge::to_craft_settings(&rest), scale, colour_noise);
    crate::bridge::put_craft_rgb32f(img, craft);
}

/// Luminance noise reduction for the colour-noise model ([`apply_luminance`]).
pub(crate) fn apply_luminance_nr(img: &mut Rgb32f, lum: Option<NrLum>, contrast: f32) {
    if let Some(nr) = lum {
        apply_luminance(img, nr, contrast);
    }
}

pub fn apply_nr(img: &mut Rgb32f, lum: Option<NrLum>, col: Option<NrColor>) {
    let mut craft = crate::bridge::take_craft_rgb32f(img);
    craft_develop::local::apply_nr(&mut craft, lum, col);
    crate::bridge::put_craft_rgb32f(img, craft);
}

pub fn nrc_params(s: &DevelopSettings, scale: f32) -> Option<NrcParams> {
    craft_develop::local::nrc_params(&crate::bridge::to_craft_settings(s), scale)
}

pub fn joint_colour_nr(s: &DevelopSettings) -> bool {
    craft_develop::local::joint_colour_nr(&crate::bridge::to_craft_settings(s))
}

#[derive(Clone, Default)]
pub(crate) struct Planes {
    pub key: u64,
    pub pre_nr: u64,
    pub log_l: Option<Arc<Plane>>,
    pub base: Option<(BaseKey, Arc<Plane>)>,
    pub starting_base: Option<(BaseKey, Arc<Plane>)>,
    pub clarity: Option<(u32, Arc<Plane>)>,
    pub texture: Option<(u32, Arc<Plane>)>,
    pub sharpen: Option<(SharpenKey, Arc<Plane>)>,
    pub dark: Option<(u32, Arc<Plane>, f32)>,
    pub chroma: Option<(u32, Arc<Rgb32f>)>,
}

impl Planes {
    pub fn for_other_nr(self) -> Planes {
        Planes { key: 0, pre_nr: self.pre_nr, log_l: None, texture: None, sharpen: None, ..self }
    }
}

pub fn sharpen_key(s: &DevelopSettings, sigma: f32) -> SharpenKey {
    craft_develop::local::sharpen_key(&crate::bridge::to_craft_settings(s), sigma)
}

pub fn base_keeps_gaps(s: &DevelopSettings) -> bool {
    craft_develop::local::base_keeps_gaps(&crate::bridge::to_craft_settings(s))
}

pub fn pixel_sharpen(s: &DevelopSettings) -> bool {
    craft_develop::local::pixel_sharpen(&crate::bridge::to_craft_settings(s))
}

pub fn base_key(s: &DevelopSettings, sigma: f32, detail: usize) -> BaseKey {
    craft_develop::local::base_key(&crate::bridge::to_craft_settings(s), sigma, detail)
}

/// Radii (px) of the spatial planes the settings need (`None` = not needed).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlaneSigmas {
    /// Edge-aware base for highlights/shadows ([`tone_base`]: fast guided filter, [`BASE_EPS`]; from
    /// process V2 of a median at [`BASE_DETAIL`], from V8 of a detail-free plane), or with
    /// `base_gaussian` the Gaussian neighbourhood Lightroom's Highlights / Shadows read on Apple
    /// ProRAW ([`crate::proraw::LR_CONTEXT_SIGMA`]).
    pub base: Option<f32>,
    pub base_gaussian: bool,
    /// Median radius (px) of that base ([`tone_base_detail`]: 0 under V1).
    pub base_detail: usize,
    /// Clarity band (fast guided filter, [`CLARITY_EPS`]).
    pub clarity: Option<f32>,
    /// Texture / sharpening band (Gaussian).
    pub texture: Option<f32>,
    /// Sharpening blur (exact Gaussian, see [`sharpen_sigma`]).
    pub sharpen: Option<f32>,
    /// Dehaze dark channel (Gaussian).
    pub dark: Option<f32>,
    /// Chromaticity blur for local Moiré / colour noise (Gaussian).
    pub chroma: Option<f32>,
}

pub fn sharpen_sigma_raw(s: &DevelopSettings, px_per_long: f64, native_long: f64) -> f32 {
    craft_develop::local::sharpen_sigma_raw(&crate::bridge::to_craft_settings(s), px_per_long, native_long)
}

impl PlaneSigmas {
    /// The [`BaseKey`] of the base plane of `s`: its σ, negated for the Gaussian kind.
    pub fn base_key(&self, s: &DevelopSettings) -> Option<BaseKey> {
        self.base.map(|sg| base_key(s, if self.base_gaussian { -sg } else { sg }, self.base_detail))
    }
}

/// The planes `s` needs at `px_per_long` output px per unit of the source long edge. `lr_tone`:
/// the tone sliders run as Lightroom applies them on Apple ProRAW ([`crate::proraw::active`]).
pub fn plane_sigmas(s: &DevelopSettings, px_per_long: f64, native_long: f64, q: Quality, lr_tone: bool) -> PlaneSigmas {
    let inner =
        craft_develop::local::plane_sigmas(&crate::bridge::to_craft_settings(s), px_per_long, native_long, crate::bridge::to_craft_quality(q));
    let base = if lr_tone && inner.base.is_some() { Some((crate::proraw::LR_CONTEXT_SIGMA * px_per_long as f32).max(1.0)) } else { inner.base };
    PlaneSigmas {
        base,
        base_gaussian: lr_tone,
        base_detail: if lr_tone { 0 } else { inner.base_detail },
        clarity: inner.clarity,
        texture: inner.texture,
        sharpen: inner.sharpen,
        dark: if crate::haze::active(s) { None } else { inner.dark },
        chroma: inner.chroma,
    }
}

/// The spatial planes and mask alphas the per-pixel stage needs for `img` (white-balanced, before
/// exposure), reusing whatever `planes` and `alphas` already hold for it. Missing planes are
/// computed side by side (each one alone scales poorly: the guided filters work on small
/// subsampled grids). On Apple ProRAW a windowed render reads Highlights / Shadows' neighbourhood
/// from the whole frame ([`Plan::frame_context`]).
pub(crate) fn prepare(
    img: Arc<Rgb32f>,
    info: &SourceInfo,
    plan: &Plan<'_>,
    q: Quality,
    planes: &mut Planes,
    alphas: Option<&mut masks::AlphaCache>,
) -> Prepared {
    let (s, frame, px_per_long, mattes) = (&*plan.settings, &plan.frame, plan.px_per_long, plan.mattes.as_ref());
    let log_l = planes.log_l.get_or_insert_with(|| Arc::new(timed("log_l", || img.map(log_lum)))).clone();
    let sigmas = plane_sigmas(s, px_per_long, plan.native_long as f64, q, plan.lr_tone);
    let base_key = sigmas.base_key(s);
    let PlaneSigmas {
        base: base_sigma,
        base_gaussian,
        base_detail,
        clarity: clarity_sigma,
        texture: texture_sigma,
        sharpen: sharpen_sigma_px,
        dark: dark_sigma,
        chroma: chroma_sigma,
    } = sigmas;
    let whole = plan.frame_context.as_ref().zip(frame.view).filter(|_| base_gaussian);

    let Planes { base: sb, starting_base: ssb, clarity: sc, texture: st, sharpen: ss, dark: sd, chroma: sch, .. } = planes;
    let chroma_blur = chroma_sigma.map(|sg| {
        let weighted = chroma_weighted(s, sg, img.width, img.height);
        let key = chroma_key(sg, weighted);
        match sch {
            Some((k, c)) if *k == key => c.clone(),
            _ => {
                let c = timed("chroma", || Arc::new(if weighted { chroma_plane(&img, sg) } else { blurred_chromaticity(&img, sg) }));
                *sch = Some((key, c.clone()));
                c
            }
        }
    });
    let l = &log_l;
    // The luminance of a source decoded for a look can lie at or below 0, where it says nothing of the light: Shadows reads
    // the tones of the starting colour, whatever the look and its amount, as a plain decode has them (review on #6877).
    let starting = crate::looks::Starting::of(s, info).filter(|_| crate::hs_range::shadows_relative(s, plan.lr_tone));
    let starting_base = starting.zip(base_sigma.zip(base_key)).map(|(starting, (sg, key))| {
        plane_at(ssb, key, || timed("starting base", || tone_base(&img.map(|c| log_lum(starting.apply(c))), sg, base_detail, base_keeps_gaps(s))))
    });
    let (base, (clarity_blur, ((texture_blur, sharpen_blur), dark))) = par_join(
        || {
            base_sigma.zip(base_key).map(|(sg, key)| {
                plane_at(sb, key, || {
                    timed("base", || match whole {
                        Some((ctx, view)) => context_window(ctx, view, img.width, img.height),
                        None if base_gaussian => gaussian(l, sg),
                        None => tone_base(l, sg, base_detail, base_keeps_gaps(s)),
                    })
                })
            })
        },
        || {
            par_join(
                || clarity_sigma.map(|sg| plane_at(sc, sg.to_bits(), || timed("clarity", || guided_fast(l, sg, CLARITY_EPS)))),
                || {
                    par_join(
                        || {
                            par_join(
                                || texture_sigma.map(|sg| plane_at(st, sg.to_bits(), || timed("texture", || gaussian(l, sg)))),
                                || {
                                    sharpen_sigma_px
                                        .map(|sg| plane_at(ss, sharpen_key(s, sg), || timed("sharpen", || gaussian_taps(l, &gauss_taps(sg)))))
                                },
                            )
                        },
                        || {
                            dark_sigma.map(|sg| match sd {
                                Some((k, d, air)) if *k == sg.to_bits() => (d.clone(), *air),
                                _ => {
                                    let d = timed("dehaze", || Arc::new(gaussian(&img.map(dark_of), sg)));
                                    let air = airlight(&d);
                                    *sd = Some((sg.to_bits(), d.clone(), air));
                                    (d, air)
                                }
                            })
                        },
                    )
                },
            )
        },
    );
    let base = base.unwrap_or_else(|| log_l.clone());
    let (dark, air) = match dark {
        Some((d, air)) => (Some(d), air),
        None => (None, 1.0),
    };
    let ev = s.light.exposure as f32;
    let masks = timed("masks", || match alphas {
        Some(cache) => {
            let keys = masks::AlphaKeys { geo: plan.geo, image: plan.lin_key };
            masks::evaluate_cached(&s.masks, frame, (&img, &log_l), ev, mattes, keys, cache)
        }
        None => masks::evaluate(&s.masks, frame, img.width, img.height, &img, &log_l, ev, mattes.map(Arc::as_ref)),
    });
    Prepared {
        img,
        log_l,
        base,
        starting_base,
        clarity_blur,
        texture_blur,
        sharpen_blur,
        dark,
        haze: plan.haze.clone(),
        chroma_blur,
        air,
        hs_range: None,
        masks,
        px_per_long,
    }
}

/// What was measured on the last sources, for their next renders. A source is known by its buffer: a sampled
/// [`fingerprint`](crate::optics::fingerprint) takes two photos that differ between its samples for one (review on #6877),
/// and to read all of its pixels would slow every frame of a drag. The weak reference keeps the buffer's address from
/// being used again, and its pixels from being changed in place.
pub(crate) struct SourceCache<K, V> {
    entries: Mutex<Vec<(Weak<Rgb32f>, K, V)>>,
    capacity: usize,
}

impl<K: PartialEq, V: Clone> SourceCache<K, V> {
    pub(crate) const fn new(capacity: usize) -> Self {
        SourceCache { entries: Mutex::new(Vec::new()), capacity }
    }

    /// What is kept, least recently used first.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Vec<(Weak<Rgb32f>, K, V)>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|e| e.0.strong_count() > 0); // entries of a freed source can never hit
        entries
    }

    /// What `measure` gives for `src`, kept under `key`: everything else it depends on. A borrowed source can't be known
    /// again, so it is measured every time.
    pub(crate) fn get(&self, src: Src<'_>, key: K, measure: impl FnOnce() -> V) -> V {
        let Src::Shared(src) = src else { return measure() };
        let same = |e: &(Weak<Rgb32f>, K, V)| std::ptr::eq(e.0.as_ptr(), Arc::as_ptr(src)) && e.1 == key;
        {
            let mut entries = self.lock();
            if let Some(i) = entries.iter().position(same) {
                let hit = entries.remove(i);
                let value = hit.2.clone();
                entries.push(hit);
                return value;
            }
        }
        let value = measure();
        let mut entries = self.lock();
        entries.retain(|e| !same(e)); // (a render at the same time may have kept it too)
        entries.push((Arc::downgrade(src), key, value.clone()));
        if entries.len() > self.capacity {
            entries.remove(0);
        }
        value
    }
}

/// A number for something a photo brings to its renders besides its pixels, such as its gain map, for the keys of what is made
/// with it: the same for as long as it is the same buffer, and never given to another. As in [`SourceCache`], the weak
/// reference keeps the buffer's address from being used again, and its content from being changed in place.
pub(crate) fn id_of<T: Any + Send + Sync>(part: &Arc<T>) -> u64 {
    static KNOWN: Mutex<(u64, Vec<(Weak<dyn Any + Send + Sync>, u64)>)> = Mutex::new((0, Vec::new()));
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let (last, parts) = &mut *known;
    parts.retain(|(p, _)| p.strong_count() > 0);
    if let Some((_, id)) = parts.iter().find(|(p, _)| std::ptr::addr_eq(p.as_ptr(), Arc::as_ptr(part))) {
        return *id;
    }
    let part: Arc<dyn Any + Send + Sync> = part.clone();
    *last += 1;
    parts.push((Arc::downgrade(&part), *last));
    *last
}

/// The airlight of the whole output frame, estimated on a small render of it (`proxy_w` px wide)
/// with the whole frame's Glow light (`glow`, [`crate::glow_field`]).
pub(crate) fn frame_airlight(
    src: Src<'_>,
    info: &SourceInfo,
    s: &DevelopSettings,
    frame: &Frame,
    proxy_w: usize,
    proxy_h: usize,
    glow: Option<&crate::glow::Field>,
) -> f32 {
    let mut img = Rgb32f::clone(&frame_proxy(src, frame, proxy_w, proxy_h));
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    white_balance(&mut img, info, s);
    if let Some(f) = glow {
        f.add_to(&mut img, (0, 0), (proxy_w, proxy_h));
    }
    let sigma = (0.02 * frame.px_per_long(proxy_w)).max(1.0) as f32;
    airlight(&gaussian(&img.map(dark_of), sigma))
}

/// The tonal range of the whole output frame for process V22's Highlights and process V58's Shadows ([`crate::hs_range`]):
/// measured in the base layer of a small render of it (`proxy_w` × `proxy_h`), so that a window, a preview and an export of
/// one photo share it. Before exposure, like [`Prepared::base`](crate::Prepared), and after the same stages before it that
/// change tone: Convert Negative when it is on, the camera's local tone mapping when it is on, then the white balance (as
/// `lin_cpu`). The light that Shadows reads is measured on the tones after Dehaze and Exposure's compression too.
///
/// Cached on what it depends on (the source, frame and proxy size, the process, the base layer's detail settings, the
/// white balance, the local tone map, what a decode for a look left out, Convert Negative and, where Shadows reads the light,
/// the source's transparency and the stages that move the light), so the renders of one slider drag measure it once (review on
/// #4100), but for a drag of Dehaze, or of Exposure on a rendered source, with Shadows set. What Shadows reads pixel by pixel is
/// kept apart for a photo with a retouch or Glow, so none of these drags does those again, and one of theirs does nothing else.
pub(crate) fn frame_range(src: Src<'_>, info: &SourceInfo, s: &DevelopSettings, of: Measured<'_>) -> Option<crate::hs_range::FrameRange> {
    type Light = ((f32, f32), Option<(u64, bool)>);
    type Key = (Frame, usize, usize, Process, usize, bool, Option<[[u32; 3]; 3]>, [Option<u64>; 2], Option<String>, Option<Light>);
    static CACHE: SourceCache<Key, Option<crate::hs_range::FrameRange>> = SourceCache::new(FRAME_RANGES_KEPT);
    static SHOWN: SourceCache<(Key, Vec<Spot>, Vec<RedEye>, String), Arc<Plane>> = SourceCache::new(FRAME_PROXIES_KEPT);
    let frame = &Frame { downscale: crate::hs_range::proxy_filter(s.process.process(), of.frame.downscale), ..of.frame.clone() };
    let of = Measured { frame, ..of };
    let ppl = frame.px_per_long(of.size.0);
    let stages = if of.whole { crate::finish::uneven_stages(s, info) } else { (1.0, 0.0) };
    let key = |stages| -> Key {
        (
            frame.clone(),
            of.size.0,
            of.size.1,
            s.process.process(),
            tone_base_detail(s, ppl),
            base_keeps_gaps(s),
            wb_matrix_for(info, s).map(|m| m.map(|r| r.map(f32::to_bits))),
            [crate::local_tone::id(info, s), crate::looks::deferred_id(info)],
            crate::negative::cache_key(s),
            reads_light(info, s).then(|| (stages, info.alpha_of(src.image()).map(|alpha| (id_of(alpha), of.straight)))),
        )
    };
    let mut range = CACHE.get(src, key(stages), || frame_range_uncached(src, info, s, of, stages))?;
    // A render retouches the photo and adds Glow before Shadows reads a tone in it. So a light that a spot cloned out must leave no
    // mark here (review on #6917), and a halo has its own colour. The light itself stays that of the photo as it was taken: a
    // retouch changes nothing in the rest of it.
    if let Some(light) = &mut range.light
        && of.shown
        && !(s.spots.is_empty() && s.red_eye.is_empty() && !crate::glow::active(s))
    {
        let key = (key((1.0, 0.0)), s.spots.clone(), s.red_eye.clone(), crate::glow::key(s));
        light.mean = SHOWN.get(src, key, || Arc::new(shown_mean(src, info, s, of)));
    }
    Some(range)
}

/// The render that [`frame_range`] measures.
#[derive(Clone, Copy)]
pub(crate) struct Measured<'a> {
    pub frame: &'a Frame,
    /// Its width and height.
    pub size: (usize, usize),
    /// This measure gives Shadows the light of the whole photo. Any other one takes it from there
    /// ([`crate::hs_range::FrameRange::measured_on`]), so the stages that move only the light are left out for it.
    pub whole: bool,
    /// The render shows this frame, and reads [`crate::hs_range::FrameLight::mean`] in it.
    pub shown: bool,
    /// The output keeps the source's transparency ([`crate::RenderRequest::alpha`]): its pixels have their straight colour.
    pub straight: bool,
    /// This frame's map where the caller has built it. Those of a borrowed source are not kept, so asking
    /// [`crate::haze::for_frame`] for it again would build it twice (review on #6877).
    pub haze: Option<&'a Arc<crate::haze::HazeMap>>,
}

/// Whether a slider reads the light of [`frame_range`]: global Shadows, so far.
fn reads_light(info: &SourceInfo, s: &DevelopSettings) -> bool {
    crate::hs_range::shadows_relative(s, crate::proraw::active(s, info).is_some())
}

/// How many frame ranges [`frame_range`] keeps (a few bytes each, under 0.6 MB where Shadows reads the light).
const FRAME_RANGES_KEPT: usize = 16;

/// `img`, a small render of the whole `frame`, after the stages that change tone before its base layer.
fn prepared(mut img: Rgb32f, info: &SourceInfo, s: &DevelopSettings, frame: &Frame) -> Rgb32f {
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    crate::local_tone::apply_in(&mut img, info, s, frame);
    white_balance(&mut img, info, s);
    img
}

/// The base layer of such a render at `ppl` pixels per long edge, from its log plane `l`.
fn range_base(l: &Plane, s: &DevelopSettings, ppl: f64) -> Plane {
    tone_base(l, (0.015 * ppl as f32).max(1.0), tone_base_detail(s, ppl), base_keeps_gaps(s))
}

/// [`crate::hs_range::FrameLight::mean`] of the picture that a render shows, with its spots and red eyes retouched and its Glow.
fn shown_mean(src: Src<'_>, info: &SourceInfo, s: &DevelopSettings, of: Measured<'_>) -> Plane {
    let (frame, (w, h)) = (of.frame, of.size);
    let ppl = frame.px_per_long(w);
    // (without its transparency the output shows the source as it is, flattened onto white)
    let own = info.alpha_of(src.image()).filter(|_| of.straight).map(|alpha| straight_proxy(src, alpha, frame, w, h));
    let (img, mut alpha) = match &own {
        Some(own) => (own.0.clone(), Some(own.1.clone())),
        None => (Rgb32f::clone(&frame_proxy(src, frame, w, h)), None),
    };
    let mut img = prepared(img, info, s, frame);
    let eyes = crate::redeye::resolve(src.image(), s, frame, w, h, ppl);
    crate::retouch(&mut img, alpha.as_mut(), info, s, (frame, ppl), &eyes, None);
    if let Some(glow) = crate::glow::field_with_frame(&img, alpha.as_ref(), s, of.size, ppl, Some(frame)) {
        glow.add_to(&mut img, (0, 0), of.size);
    }
    if let Some(starting) = crate::looks::Starting::of(s, info) {
        img = img.map(|c| starting.apply(c));
    }
    range_base(&img.map(log_mean), s, ppl).zip_map(&range_base(&img.map(log_lum), s, ppl), |m, l| m - l)
}

/// [`frame_range`], measured, with the light after the [`uneven_stages`](crate::finish::uneven_stages) `stages`.
fn frame_range_uncached(
    src: Src<'_>,
    info: &SourceInfo,
    s: &DevelopSettings,
    of: Measured<'_>,
    stages: (f32, f32),
) -> Option<crate::hs_range::FrameRange> {
    let (frame, (w, h)) = (of.frame, of.size);
    let ppl = frame.px_per_long(w);
    let layer = |l: &Plane| range_base(l, s, ppl);
    let img = prepared(Rgb32f::clone(&frame_proxy(src, frame, w, h)), info, s, frame);
    let base = layer(&img.map(log_lum));
    let range = crate::hs_range::FrameRange::of(&base.data, 0.0)?;
    if !reads_light(info, s) {
        return Some(range);
    }
    // A transparent source comes flattened onto white. The light is that of its own colours, as far as they cover the frame, and
    // not of that white (review on #6877). All outputs measure it so: a preview stays flattened, but keeps the Shadows of an
    // export with transparency.
    let proxy = info.alpha_of(src.image()).map(|alpha| straight_proxy(src, alpha, frame, w, h));
    let own = proxy.as_ref().map(|p| prepared(p.0.clone(), info, s, frame));
    let cover = proxy.as_ref().map(|p| &p.1);
    // A source decoded for a look lacks part of the photo's starting colour, and its channels may lie below 0. The light is
    // that of the completed colour, whatever the look and its amount (review on #6877).
    let starting = crate::looks::Starting::of(s, info);
    let own = match (&starting, own) {
        (Some(starting), own) => Some(own.as_ref().unwrap_or(&img).map(|c| starting.apply(c))),
        (None, own) => own,
    };
    let photo = own.as_ref().unwrap_or(&img);
    let mean = layer(&photo.map(log_mean));
    let to_mean = match &own {
        Some(own) if of.straight || starting.is_some() => mean.zip_map(&layer(&own.map(log_lum)), |m, l| m - l),
        Some(_) => layer(&img.map(log_mean)).zip_map(&base, |m, l| m - l),
        None => mean.zip_map(&base, |m, l| m - l),
    };
    // Shadows reads the tones that Exposure and Dehaze leave, so its light is measured on them.
    let haze = (stages.1 != 0.0).then(|| of.haze.cloned().unwrap_or_else(|| crate::haze::for_frame(src, info, s, frame)));
    let shift = crate::finish::uneven_shift(photo, stages, haze.as_deref());
    let shifted = shift.map(|shift| mean.zip_map(&shift, |t, d| t + d));
    let tones = shifted.as_ref().unwrap_or(&mean);
    let light = crate::hs_range::FrameLight::of(&mean.data, &tones.data, cover.as_ref().map(|c| c.data.as_slice()), to_mean);
    Some(crate::hs_range::FrameRange { light, ..range })
}

/// log₂ of the mean of a colour's three channels (linear Rec.2020) from middle grey, as [`log_lum`] is of its luminance.
pub(crate) fn log_mean(c: [f32; 3]) -> f32 {
    ((c[0] + c[1] + c[2]).max(3e-7) / (3.0 * crate::tone::GREY)).log2()
}

/// The whole output frame's neighbourhood for Lightroom's Highlights / Shadows on Apple ProRAW
/// (log luminance blurred by [`crate::proraw::LR_CONTEXT_SIGMA`] of the long edge, as the base plane
/// of a whole render), estimated on a small render of it (`proxy_w` × `proxy_h`): its σ spans far
/// more than a zoomed window holds, so a windowed render reads it from here ([`context_window`]).
/// `glow`: the whole frame's Glow light ([`crate::glow_field`]).
pub(crate) fn frame_context(
    src: Src<'_>,
    info: &SourceInfo,
    s: &DevelopSettings,
    frame: &Frame,
    proxy_w: usize,
    proxy_h: usize,
    glow: Option<&crate::glow::Field>,
) -> Plane {
    let mut img = Rgb32f::clone(&frame_proxy(src, frame, proxy_w, proxy_h));
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    // (with the camera's local tone mapping, as the whole render's source has it)
    crate::local_tone::apply_in(&mut img, info, s, frame);
    white_balance(&mut img, info, s);
    if let Some(f) = glow {
        f.add_to(&mut img, (0, 0), (proxy_w, proxy_h));
    }
    let sigma = (crate::proraw::LR_CONTEXT_SIGMA as f64 * frame.px_per_long(proxy_w)).max(1.0) as f32;
    gaussian(&img.map(log_lum), sigma)
}

/// [`frame_context`] at the pixels of a `w` × `h` window at `view` of the whole output (bilinear,
/// clamped to the frame).
pub fn context_window(ctx: &Plane, view: ViewWindow, w: usize, h: usize) -> Plane {
    let (cw, ch) = (ctx.width, ctx.height);
    if cw == 0 || ch == 0 || ctx.data.len() < cw * ch {
        return Plane { width: w, height: h, data: vec![0.0; w * h] };
    }
    let (kx, ky) = (cw as f64 / view.full_w.max(1.0), ch as f64 / view.full_h.max(1.0));
    // proxy coordinate of a window pixel: its integer part and fraction
    let at = |o: f64, i: usize, k: f64, n: usize| {
        let f = ((o + i as f64 + 0.5) * k - 0.5).clamp(0.0, (n - 1) as f64);
        let i0 = (f as usize).min(n - 1);
        (i0, (i0 + 1).min(n - 1), (f - i0 as f64) as f32)
    };
    let cols: Vec<(usize, usize, f32)> = (0..w).map(|x| at(view.x, x, kx, cw)).collect();
    let mut data = vec![0.0f32; w * h];
    let px = |r: usize, c: usize| ctx.data.get(r * cw + c).copied().unwrap_or(0.0);
    for_rows(&mut data, w, |y, row| {
        let (y0, y1, ty) = at(view.y, y, ky, ch);
        for (o, &(x0, x1, tx)) in row.iter_mut().zip(&cols) {
            let top = px(y0, x0) + (px(y0, x1) - px(y0, x0)) * tx;
            let bottom = px(y1, x0) + (px(y1, x1) - px(y1, x0)) * tx;
            *o = top + (bottom - top) * ty;
        }
    });
    Plane { width: w, height: h, data }
}

/// How many airlight proxies [`frame_proxy`] keeps (one per photo and frame being zoomed into; each ≤ 1.8 MB).
const FRAME_PROXIES_KEPT: usize = 4;

fn frame_proxy(src: Src<'_>, frame: &Frame, w: usize, h: usize) -> Arc<Rgb32f> {
    static CACHE: SourceCache<(Frame, usize, usize), Arc<Rgb32f>> = SourceCache::new(FRAME_PROXIES_KEPT);
    CACHE.get(src, (frame.clone(), w, h), || Arc::new(frame.sample(src.image(), w, h)))
}

/// How far around a transparent pixel [`straight_proxy`] looks for colours (the σ of a Gaussian, in pixels of the proxy): about as
/// far as the local base smooths where the proxy shows the whole photo.
const SURROUNDINGS_SIGMA: f32 = 11.0;

/// [`frame_proxy`] of a transparent source in its own colours, and how much each of its pixels counts. The less one counts, the
/// more it has the mean colour of its surroundings instead, in which each pixel counts as much. So a part of the photo that turns
/// visible comes in little by little, in the light and in the local base of the pixels beside it.
fn straight_proxy(src: Src<'_>, alpha: &Arc<Plane>, frame: &Frame, w: usize, h: usize) -> Arc<(Rgb32f, Plane)> {
    static CACHE: SourceCache<(Frame, usize, usize, u64), Arc<(Rgb32f, Plane)>> = SourceCache::new(FRAME_PROXIES_KEPT);
    CACHE.get(src, (frame.clone(), w, h, id_of(alpha)), || {
        let (mut img, alpha) = frame.sample_with_alpha(src.image(), alpha, w, h);
        let share = alpha.map(crate::geometry::counted);
        let taps = gauss_taps(SURROUNDINGS_SIGMA);
        // (a mean in stops: a light farther away does not outshine the dark right beside the pixel)
        let stops = img.zip_map(&share, |c, s| if s > 0.0 { c.map(|v| s * v.clamp(1e-5, 1e5).log2()) } else { [0.0; 3] });
        let (stops, reach) = (gaussian_taps(&stops, &taps), gaussian_taps(&share, &taps));
        for (((c, stops), &reach), &share) in img.data.iter_mut().zip(&stops.data).zip(&reach.data).zip(&share.data) {
            if reach > 0.0 {
                *c = [0, 1, 2].map(|i| share * c[i] + (1.0 - share) * (stops[i] / reach).exp2());
            }
        }
        Arc::new((img, alpha.zip_map(&share, |a, share| a * share)))
    })
}

/// Airlight estimate: bright end of the dark channel.
pub fn airlight(dark: &Plane) -> f32 {
    craft_develop::local::airlight(&crate::bridge::to_craft_plane(dark))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What [`frame_range`] measures on a small render of the whole photo `frame`.
    fn whole(frame: &Frame) -> Measured<'_> {
        Measured { frame, size: (96, 64), whole: true, shown: true, straight: false, haze: None }
    }

    /// Colour noise reduction on a look decode's signed samples leaves a pixel whose luminance is at or below zero as it
    /// is: its chromaticity (divided by a 1e-6 floor) times a negative luminance would flip its channels and scale them up.
    #[test]
    fn colour_nr_leaves_signed_pixels_at_or_below_zero_luminance_alone() {
        use lightcraft_develop::{DevelopSettings, Process};
        let dark = [0.0003, -0.0002, 0.0001];
        assert!(lightcraft_color::luminance_2020(dark) < 0.0);
        let mut img = Rgb32f::from_fn(24, 24, |x, y| if (x + y) % 3 == 0 { [0.2, 0.1, 0.05] } else { dark });
        let before = img.clone();
        let mut s = DevelopSettings { process: Process::V5.version(), ..Default::default() };
        s.detail.nr_color = 100.0;
        assert!(!joint_colour_nr(&s) && nr_params(&s, 1.0).1.is_some());
        denoise(&mut img, &s, 1.0, None);
        for (a, b) in img.data.iter().zip(&before.data) {
            if lightcraft_color::luminance_2020(*b) <= 0.0 {
                assert_eq!(a, b);
            }
            assert!(a.iter().all(|v| v.is_finite() && *v < 0.5));
        }
    }

    /// Highlights' range is measured on the tones it adjusts: with the camera's local tone mapping on, the range proxy
    /// gets the same gain as the render before its base (review on #4100).
    #[test]
    fn the_range_is_measured_after_the_local_tone_map() {
        use lightcraft_develop::{DevelopSettings, Process};
        use lightcraft_raw::gaintable::{GainTableMap, SourcePlacement};
        let src = Rgb32f::from_fn(192, 128, |x, y| {
            let t = 0.02 + 0.2 * ((x * 5 + y * 3) % 192) as f32 / 192.0;
            [t, t, t]
        });
        // a gain rising from 1 at the left of the frame to 4 at the right
        let local_tone = crate::local_tone::LocalTone {
            map: GainTableMap {
                points_v: 1,
                points_h: 2,
                points_n: 1,
                spacing_v: 1.0,
                spacing_h: 1.0,
                origin_v: 0.0,
                origin_h: 0.0,
                weights: [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0, 0.0],
                gamma: 1.0,
                gains: vec![1.0, 4.0],
            },
            placement: SourcePlacement { rect: [0.0, 0.0, 1.0, 1.0], orientation: lightcraft_geom::Orientation::Normal },
        };
        let mut info = SourceInfo { raw: true, local_tone: Some(Arc::new(local_tone)), ..Default::default() };
        let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
        s.light.highlights = -60.0;
        let range = |on: bool| {
            let mut s = s.clone();
            s.profile.camera_local_tone = on;
            let frame = crate::frame_for(&src, &info, &s, true);
            frame_range(Src::Borrowed(&src), &info, &s, whole(&frame)).expect("a range")
        };
        let (off, on) = (range(false), range(true));
        // the brightened right lifts the top of the range by up to log2(4) = 2 stops, the dark end by less
        assert!(on.hi - off.hi > 1.0, "{off:?} -> {on:?}");
        assert!(on.hi - off.hi > on.lo - off.lo, "{off:?} -> {on:?}");

        // another map is measured again, and so are the pixels made with it: neither is kept from the one before, also when it
        // was changed in place (reviews on #6877)
        s.profile.camera_local_tone = true;
        let src = Arc::new(src);
        let frame = crate::frame_for(&src, &info, &s, true);
        let (req, stages) = (crate::RenderRequest::fit(96, 64), crate::StageCache::default());
        let warm = |info: &SourceInfo| {
            let range = frame_range(Src::Shared(&src), info, &s, whole(&frame)).expect("a range");
            (range, crate::render_cached(&src, info, &s, &req, &stages).image)
        };
        let (before, old) = warm(&info);
        Arc::make_mut(info.local_tone.as_mut().expect("a map")).map.gains = vec![1.0, 1.0];
        let (after, new) = warm(&info);
        assert!(before.hi - after.hi > 1.0, "{before:?} -> {after:?}");
        // (a copy of the pixels: nothing measured on `src` is kept for it)
        let fresh = crate::render(&Rgb32f::clone(&src), &info, &s, &req).image;
        assert!(old != new && new == fresh, "the render keeps pixels of the map before");
    }

    /// The cached frame range is always the one the settings would measure: a white balance or crop change measures
    /// again, and so does the first move of Shadows, which reads the light too, and what moves that light: Dehaze, and
    /// Exposure on a rendered source. Any other exposure change (which the range does not depend on) reuses it.
    #[test]
    fn the_cached_range_follows_what_it_depends_on() {
        use lightcraft_develop::{DevelopSettings, Process};
        let src = Arc::new(Rgb32f::from_fn(192, 128, |x, y| {
            let t = 0.01 + 0.4 * ((x * 7 + y * 5) % 192) as f32 / 192.0;
            [t, t * 0.8, t * 0.5]
        }));
        let base = DevelopSettings { process: Process::V22.version(), ..Default::default() };
        let mut variants = vec![base.clone()];
        for change in [
            (|s: &mut DevelopSettings| s.light.exposure = 1.5) as fn(&mut DevelopSettings),
            |s| s.wb.temp = 3200.0,
            |s| s.wb.tint = 40.0,
            |s| s.crop.flip_h = true,
            |s| s.process = Process::V58.version(),
            |s| (s.process, s.light.shadows) = (Process::V58.version(), 40.0),
            |s| (s.process, s.light.shadows, s.light.exposure) = (Process::V58.version(), 40.0, 1.5),
            |s| (s.process, s.light.shadows, s.effects.dehaze) = (Process::V58.version(), 40.0, 60.0),
        ] {
            let mut s = base.clone();
            change(&mut s);
            variants.push(s);
        }
        for raw in [true, false] {
            let info = SourceInfo { raw, ..Default::default() };
            for s in variants.iter().chain(variants.iter()) {
                let frame = crate::frame_for(&src, &info, s, true);
                let range = |src: Src<'_>| frame_range(src, &info, s, whole(&frame));
                assert_eq!(range(Src::Shared(&src)), range(Src::Borrowed(&src)));
            }
        }
    }

    /// How transparent a part of a photo is does not move the light of the rest, though the source has it flattened onto white
    /// (review on #6877). A flattened output takes the light of one that keeps the transparency, and another transparency of
    /// the same source is measured again.
    #[test]
    fn the_light_of_a_transparent_photo_is_that_of_its_own_colours() {
        use lightcraft_develop::{DevelopSettings, Process};
        let mut s = DevelopSettings { process: Process::V58.version(), ..Default::default() };
        s.light.shadows = 100.0;
        // four grey bands from dark to bright, and the last one bright, half clear or gone
        let alpha_at = |x: usize, last: f32| if x < 72 { 1.0 } else { last };
        let photo = |last: f32| {
            let white = 1.0 - last;
            Arc::new(Rgb32f::from_fn(96, 64, |x, _| {
                let own = [0.0012, 0.0097, 0.2, 0.2][x / 24];
                [if x < 72 { own } else { own * last + white }; 3]
            }))
        };
        let light = |src: &Arc<Rgb32f>, last: f32, straight: bool| {
            let alpha = Arc::new(Plane::from_fn(96, 64, |x, _| alpha_at(x, last)));
            let info = SourceInfo { alpha: Some(alpha), ..Default::default() };
            let frame = crate::frame_for(src, &info, &s, true);
            let light = frame_range(Src::Shared(src), &info, &s, Measured { straight, ..whole(&frame) }).unwrap().light.unwrap();
            [light.dark, light.light, light.top]
        };
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.05);
        let opaque = light(&photo(1.0), 1.0, true);
        for last in [0.25, 0.0] {
            let src = photo(last);
            let kept = light(&src, last, true);
            assert!(near(kept, opaque), "alpha {last}: {kept:?}, opaque {opaque:?}");
            assert_eq!(light(&src, last, false), kept);
            // read as opaque, the same pixels are a photo with a white band
            assert!(!near(light(&src, 1.0, true), kept), "alpha {last}: kept from the transparency before");
        }
    }

    /// A background next to nothing is seen of starts to count little by little, however large it is: a 16-bit file's alpha of
    /// 64 is the first that gives it colours of its own, and Shadows does to a small opaque subject what it did at 63 (review on
    /// #6877). Nor does anything set in at once where it starts to count in full.
    #[test]
    fn a_faint_background_fades_into_the_light_of_a_transparent_photo() {
        use lightcraft_develop::{DevelopSettings, Process};
        let mut s = DevelopSettings { process: Process::V58.version(), ..Default::default() };
        s.light.shadows = 100.0;
        // the light of a photo given by its grey and 16-bit alpha, and its middle after Shadows
        let render = |photo: &dyn Fn(usize, usize) -> (f32, u16)| {
            let alpha = Plane::from_fn(512, 384, |x, y| f32::from(photo(x, y).1) / 65535.0);
            let src = Arc::new(Rgb32f::from_fn(512, 384, |x, y| [photo(x, y).0 * alpha.get(x, y) + 1.0 - alpha.get(x, y); 3]));
            let info = SourceInfo { alpha: Some(Arc::new(alpha)), ..Default::default() };
            let frame = crate::frame_for(&src, &info, &s, true);
            let light = frame_range(Src::Shared(&src), &info, &s, Measured { size: (384, 288), ..whole(&frame) }).unwrap().light.unwrap();
            let image = crate::render(&src, &info, &s, &crate::RenderRequest::fit(512, 384)).image;
            ([light.dark, light.light, light.top], image.get(256, 192)[1])
        };
        let apart = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        let subject = |x: usize, y: usize| (224..288).contains(&x) && (160..224).contains(&y);
        for bands in [[0.002, 0.02], [0.6, 0.9]] {
            let [(below, dim), (above, same), (seen, _)] =
                [63, 64, 257].map(|alpha| render(&|x, y| if subject(x, y) { (0.01, u16::MAX) } else { (bands[x / 64 % 2], alpha) }));
            assert!(apart(below, above) < 0.02 && apart(below, seen) > 0.3, "{bands:?}: {below:?}, {above:?} and {seen:?}");
            assert!(dim.abs_diff(same) <= 1, "{bands:?}: the subject jumps from {dim} to {same}");
        }
        // a bright half that counts in part, beside a dark one that comes to count in full
        let [(part, _), (full, _)] = [254, 257].map(|alpha| render(&|x, _| if x < 256 { (0.5, 127) } else { (0.005, alpha) }));
        assert!(apart(part, full) < 0.05, "{part:?} and {full:?}");
    }

    /// The renders of a drag measure their source once. Another buffer is measured even with the same pixels, and a
    /// borrowed one every time.
    #[test]
    fn a_shared_source_is_measured_once() {
        let cache = SourceCache::new(2);
        let measured = std::cell::Cell::new(0);
        let get = |src: Src<'_>| cache.get(src, "key", || measured.replace(measured.get() + 1));
        let photo = || Arc::new(Rgb32f::from_fn(1, 1, |_, _| [0.5; 3]));
        let (a, b) = (photo(), photo());
        let shared = [&a, &a, &b, &a].map(|src| get(Src::Shared(src)));
        assert_eq!(shared, [0, 0, 1, 0]);
        assert_eq!([get(Src::Borrowed(&a)), get(Src::Borrowed(&a))], [2, 3]);
    }

    /// A zoomed window of a converted negative estimates the airlight from the positive, as the
    /// whole-frame render it stands in for does.
    #[test]
    fn the_airlight_proxy_of_a_negative_is_the_positive() {
        let info = SourceInfo::default();
        let scan = Rgb32f::from_fn(300, 200, |x, _| {
            let t = 0.08 + 0.5 * x as f32 / 300.0;
            [t, t * 0.6, t * 0.3]
        });
        let mut s = DevelopSettings::default();
        let frame = crate::frame_for(&scan, &info, &s, true);
        let plain = frame_airlight(Src::Borrowed(&scan), &info, &s, &frame, 48, 32, None);
        s.negative.enabled = true;
        let converted = frame_airlight(Src::Borrowed(&scan), &info, &s, &frame, 48, 32, None);
        let mut positive = frame.sample(&scan, 48, 32);
        crate::negative::apply_in(&mut positive, &s, Some(&frame));
        white_balance(&mut positive, &info, &s);
        let want = airlight(&gaussian(&positive.map(dark_of), (0.02 * frame.px_per_long(48)).max(1.0) as f32));
        assert_eq!(converted.to_bits(), want.to_bits());
        assert_ne!(converted.to_bits(), plain.to_bits());
    }

    /// The frame context of a converted negative is read from the positive, as the whole-frame
    /// render it stands in for does.
    #[test]
    fn the_context_proxy_of_a_negative_is_the_positive() {
        let info = SourceInfo::default();
        let scan = Rgb32f::from_fn(300, 200, |x, _| {
            let t = 0.08 + 0.5 * x as f32 / 300.0;
            [t, t * 0.6, t * 0.3]
        });
        let mut s = DevelopSettings::default();
        let frame = crate::frame_for(&scan, &info, &s, true);
        let plain = frame_context(Src::Borrowed(&scan), &info, &s, &frame, 48, 32, None);
        s.negative.enabled = true;
        let converted = frame_context(Src::Borrowed(&scan), &info, &s, &frame, 48, 32, None);
        let mut positive = frame.sample(&scan, 48, 32);
        crate::negative::apply_in(&mut positive, &s, Some(&frame));
        white_balance(&mut positive, &info, &s);
        let want = gaussian(&positive.map(log_lum), (crate::proraw::LR_CONTEXT_SIGMA as f64 * frame.px_per_long(48)).max(1.0) as f32);
        assert!(converted.data.iter().zip(&want.data).all(|(a, b)| a.to_bits() == b.to_bits()));
        assert!(converted.data.iter().zip(&plain.data).any(|(a, b)| a.to_bits() != b.to_bits()));
    }

    #[test]
    fn nr_lum_keep_pins_the_contrast_curve() {
        // Contrast 0 leaves every residual in the blend.
        assert_eq!(nr_lum_keep(0.01, 0.0), 1.0);
        assert_eq!(nr_lum_keep(1.0, 0.0), 1.0);
        // Contrast 100 (weight 1): knee 0.04. A small residual is fully reduced; 0.08 stops is held.
        assert!((nr_lum_keep(0.01, 1.0) - 1.0).abs() < 1e-5);
        assert!(nr_lum_keep(0.08, 1.0).abs() < 1e-5);
        // Contrast 50 (weight 0.5): knee 0.14. Halfway to twice the knee is half the blend.
        assert!((nr_lum_keep(0.01, 0.5) - 1.0).abs() < 1e-5);
        assert!((nr_lum_keep(0.21, 0.5) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn nr_contrast_keeps_fine_texture() {
        let src = Rgb32f::from_fn(48, 16, |x, y| {
            let n = if (x + y) % 2 == 0 { 0.12 } else { -0.12 };
            [0.3 + n; 3]
        });
        let mut flat = DevelopSettings::default();
        flat.detail.nr_luminance = 100.0;
        let mut held = flat.clone();
        held.detail.nr_contrast = 100.0;
        let mut a = src.clone();
        let mut b = src.clone();
        denoise(&mut a, &flat, 1.0, None);
        denoise(&mut b, &held, 1.0, None);
        let spread = |img: &Rgb32f| {
            let row: Vec<f32> = (8..40).map(|x| img.get(x, 8)[0]).collect();
            let mean = row.iter().sum::<f32>() / row.len() as f32;
            row.iter().map(|v| (v - mean).abs()).sum::<f32>()
        };
        assert!(spread(&b) > spread(&a) * 1.4, "contrast {} vs flat {}", spread(&b), spread(&a));
    }
}
