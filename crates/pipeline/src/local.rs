//! Scene-linear preparation: white balance + exposure, and the spatial planes the per-pixel stage
//! needs (edge-aware base layer for highlights/shadows, clarity/texture bands, dehaze veil),
//! backed by `craft_develop::local`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lightcraft_color::Xy;
use lightcraft_develop::DevelopSettings;
use lightcraft_raster::blur::{gauss_taps, gaussian, gaussian_taps};
use lightcraft_raster::{Plane, Rgb32f, par_join};

use crate::geometry::{Frame, ViewWindow};
use crate::{Plan, Prepared, Quality, SourceInfo, for_rows, masks, timed};

pub use craft_develop::local::{
    AIRLIGHT_STEP, BASE_COARSE_STEP, BASE_DETAIL, BASE_DETAIL_MAX, BASE_EPS, BaseKey, CHROMA_SIGMA, CLARITY_EPS, NRC_SAMPLES, NrColor, NrLum,
    NrcNoise, NrcParams, NrcPass, SHARPEN_SIGMA_MAX, SHARPEN_SIGMA_MIN, SharpenKey, airlight_of, base_detail_radius, dark_of, detail_scale,
    fit_nonneg_line, guided_fast_step, log_lum, plane_at, sharpen_gain, sharpen_sigma, texture_sigma,
};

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
            *p = if retain_signed { c.map(|v| v * gain) } else { c.map(|v| (v * gain).max(0.0)) };
        }
    });
}

/// Whether `s` uses the checked Bradford white-balance adaptation (`Process::V10` on) instead
/// of the legacy matrix (V1 to V9, which stay frozen).
pub fn checked_wb(s: &DevelopSettings) -> bool {
    craft_develop::local::checked_wb(&crate::bridge::to_craft_settings(s))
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
    craft_develop::local::wb_matrix_for_with(&crate::bridge::to_craft_wb_source(info), &crate::bridge::to_craft_settings(s), cb)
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

pub fn denoise(img: &mut Rgb32f, s: &DevelopSettings, scale: f32, colour_noise: Option<&crate::nrc_joint::JointNoise>) {
    // The shared developer's blend with its luminance step here ([`apply_luminance`]: at Contrast 0
    // the same filter, which also keeps V19's signed samples from turning into specks), then its
    // colour step, unchanged, including joint colour NR.
    let (lum, _) = nr_params(s, scale);
    if let Some(nr) = lum {
        apply_luminance(img, nr, nr_contrast_weight(s));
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
        dark: inner.dark,
        chroma: inner.chroma,
    }
}

/// The spatial planes the per-pixel stage needs for `img` (white-balanced, before exposure),
/// reusing whatever `planes` already holds for it. Missing planes are computed side by side (each
/// one alone scales poorly: the guided filters work on small subsampled grids). On Apple ProRAW a
/// windowed render reads Highlights / Shadows' neighbourhood from the whole frame
/// ([`Plan::frame_context`]).
pub(crate) fn prepare(img: Arc<Rgb32f>, plan: &Plan<'_>, q: Quality, planes: &mut Planes) -> Prepared {
    let (s, frame, px_per_long, mattes) = (&*plan.settings, &plan.frame, plan.px_per_long, plan.mattes.as_deref());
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

    let Planes { base: sb, clarity: sc, texture: st, sharpen: ss, dark: sd, chroma: sch, .. } = planes;
    let chroma_blur = chroma_sigma.map(|sg| match sch {
        Some((k, c)) if *k == sg.to_bits() => c.clone(),
        _ => {
            let c = timed("chroma", || Arc::new(gaussian(&img.map(masks::chromaticity), sg)));
            *sch = Some((sg.to_bits(), c.clone()));
            c
        }
    });
    let l = &log_l;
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
    let masks = timed("masks", || masks::evaluate(&s.masks, frame, img.width, img.height, &img, &log_l, ev, mattes));
    Prepared { img, log_l, base, clarity_blur, texture_blur, sharpen_blur, dark, chroma_blur, air, masks, px_per_long, bright_key: plan.bright_key }
}

/// The airlight of the whole output frame, estimated on a small render of it (`proxy_w` px wide).
pub(crate) fn frame_airlight(src: ProxySource<'_>, info: &SourceInfo, s: &DevelopSettings, frame: &Frame, proxy_w: usize, proxy_h: usize) -> f32 {
    let mut img = src.proxy(frame, proxy_w, proxy_h);
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    white_balance(&mut img, info, s);
    let sigma = (0.02 * frame.px_per_long(proxy_w)).max(1.0) as f32;
    airlight(&gaussian(&img.map(dark_of), sigma))
}

/// The whole output frame's neighbourhood for Lightroom's Highlights / Shadows on Apple ProRAW
/// (log luminance blurred by [`crate::proraw::LR_CONTEXT_SIGMA`] of the long edge, as the base plane
/// of a whole render), estimated on a small render of it (`proxy_w` × `proxy_h`): its σ spans far
/// more than a zoomed window holds, so a windowed render reads it from here ([`context_window`]).
pub(crate) fn frame_context(src: ProxySource<'_>, info: &SourceInfo, s: &DevelopSettings, frame: &Frame, proxy_w: usize, proxy_h: usize) -> Plane {
    let mut img = src.proxy(frame, proxy_w, proxy_h);
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    // (with the camera's local tone mapping, as the whole render's source has it)
    crate::local_tone::apply_in(&mut img, info, s, frame);
    white_balance(&mut img, info, s);
    let sigma = (crate::proraw::LR_CONTEXT_SIGMA as f64 * frame.px_per_long(proxy_w)).max(1.0) as f32;
    gaussian(&img.map(log_lum), sigma)
}

/// Fraction of the frame's pixels at or above its bright key ([`frame_bright_key`]).
pub const BRIGHT_KEY_TAIL: f32 = 0.02;

/// The whole output frame's bright key from process V20: the log2 luminance over middle grey (before
/// Exposure) that the brightest [`BRIGHT_KEY_TAIL`] of the frame reaches, measured on a small render
/// of the whole frame (`proxy_w` × `proxy_h`, white-balanced, with the camera's local tone mapping,
/// blurred over about 1 % of its long edge so single specular pixels don't set it). The same small
/// render for a whole render, a zoomed window, a preview and an export, so they all key alike.
/// `None` when the frame holds no finite luminance.
///
/// The small render comes from `src` itself ([`ProxySource`]): sampled on the spot, or from a
/// view's store, which knows the source by its exact identity, so two sources that differ anywhere
/// never share a key. A store also keeps the measured key for the inputs it depends on (source,
/// frame, proxy size, white balance, the camera's local tone mapping): Exposure and every other
/// slider leave it, so a drag does no proxy work.
pub(crate) fn frame_bright_key(
    src: ProxySource<'_>,
    info: &SourceInfo,
    s: &DevelopSettings,
    frame: &Frame,
    proxy_w: usize,
    proxy_h: usize,
) -> Option<f32> {
    let measure = || {
        let mut img = src.proxy(frame, proxy_w, proxy_h);
        crate::local_tone::apply_in(&mut img, info, s, frame);
        white_balance(&mut img, info, s);
        let sigma = (0.01 * proxy_w.max(proxy_h) as f64).max(1.0) as f32;
        let mut levels = img.map(log_lum);
        // A warp can leave bright blank canvas around a dark photo. Exclude it from both
        // the percentile and the blur, normalizing edge pixels by the covered weight.
        if let Some(warp) = &frame.warp {
            let o2t = frame.out_to_oriented(proxy_w, proxy_h);
            let coverage = Plane::from_fn(proxy_w, proxy_h, |x, y| f32::from(warp.covers(&o2t, x, y)));
            if coverage.data.contains(&0.0) {
                for (v, &weight) in levels.data.iter_mut().zip(&coverage.data) {
                    *v *= weight;
                }
                let mut blurred = gaussian(&levels, sigma);
                let weights = gaussian(&coverage, sigma);
                for ((v, weight), covered) in blurred.data.iter_mut().zip(weights.data).zip(coverage.data) {
                    *v = if covered > 0.0 && weight > 0.0 { *v / weight } else { f32::NAN };
                }
                return bright_percentile(&blurred.data, BRIGHT_KEY_TAIL);
            }
        }
        let blurred = gaussian(&levels, sigma);
        bright_percentile(&blurred.data, BRIGHT_KEY_TAIL)
    };
    match src {
        ProxySource::Direct(_) => measure(),
        ProxySource::Stored(a, store) => {
            let inputs = KeyInputs {
                src: Arc::downgrade(a),
                frame: frame.clone(),
                w: proxy_w,
                h: proxy_h,
                local_tone: info.local_tone.as_ref().filter(|_| crate::local_tone::enabled(info, s)).map(Arc::downgrade),
                wb: wb_matrix_for(info, s).map(|m| m.map(|r| r.map(f32::to_bits))),
            };
            store.bright_key(inputs, measure)
        }
    }
}

/// The value at or above which the top `tail` of the finite `values` lie (`None`: no finite values).
pub(crate) fn bright_percentile(values: &[f32], tail: f32) -> Option<f32> {
    let mut v: Vec<f32> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    let tail = if tail.is_finite() { tail.clamp(0.0, 1.0) } else { 0.0 };
    let rank = (((v.len() - 1) as f32) * (1.0 - tail)).round() as usize;
    let rank = rank.min(v.len() - 1);
    let (_, x, _) = v.select_nth_unstable_by(rank, f32::total_cmp);
    Some(*x)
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

/// Where the whole-frame measurements ([`frame_bright_key`], [`frame_airlight`], [`frame_context`])
/// take their small render of the source from.
#[derive(Clone, Copy)]
pub(crate) enum ProxySource<'a> {
    /// Sampled from the source on every call (exports, the CLI, renders without a stage cache).
    Direct(&'a Rgb32f),
    /// From a view's store ([`crate::StageCache`]), which knows the source by its identity.
    Stored(&'a Arc<Rgb32f>, &'a FrameProxies),
}

impl ProxySource<'_> {
    /// The source.
    pub(crate) fn image(&self) -> &Rgb32f {
        match self {
            ProxySource::Direct(src) => src,
            ProxySource::Stored(src, _) => src,
        }
    }

    /// The source resampled through `frame` to `w` × `h` (the same pixels either way).
    fn proxy(&self, frame: &Frame, w: usize, h: usize) -> Rgb32f {
        match self {
            ProxySource::Direct(src) => frame.sample(src, w, h),
            ProxySource::Stored(src, store) => Rgb32f::clone(&store.proxy(src, frame, w, h)),
        }
    }
}

/// How many small renders a [`FrameProxies`] keeps (one per source, frame and size; each ≤ 3.2 MB).
const FRAME_PROXIES_KEPT: usize = 4;
/// How many measured bright keys a [`FrameProxies`] keeps.
const BRIGHT_KEYS_KEPT: usize = 4;

/// A small render of a whole frame of one source.
struct ProxyEntry {
    /// The source, by identity: a live `Weak` keeps its allocation, so its address can't be
    /// reused by another source while the entry exists, and it doesn't keep the pixels.
    src: Weak<Rgb32f>,
    frame: Frame,
    w: usize,
    h: usize,
    img: Arc<Rgb32f>,
}

/// Everything a [`frame_bright_key`] depends on (besides the settings that decide whether one is
/// measured at all).
pub(crate) struct KeyInputs {
    src: Weak<Rgb32f>,
    frame: Frame,
    w: usize,
    h: usize,
    /// The camera's local tone mapping when it applies (by identity, as the source).
    local_tone: Option<Weak<crate::local_tone::LocalTone>>,
    /// The white-balance matrix's bits (`None`: as shot).
    wb: Option<[[u32; 3]; 3]>,
}

impl KeyInputs {
    fn same(&self, o: &KeyInputs) -> bool {
        let lt = match (&self.local_tone, &o.local_tone) {
            (None, None) => true,
            (Some(a), Some(b)) => Weak::ptr_eq(a, b),
            _ => false,
        };
        Weak::ptr_eq(&self.src, &o.src) && self.frame == o.frame && (self.w, self.h) == (o.w, o.h) && lt && self.wb == o.wb
    }

    fn live(&self) -> bool {
        self.src.strong_count() > 0 && self.local_tone.as_ref().is_none_or(|l| l.strong_count() > 0)
    }
}

/// A view's small renders of whole frames, and the bright keys measured on them, kept with its
/// [`crate::StageCache`]. Keyed by the source's exact identity (not its content), so a slider drag
/// resamples nothing and two sources never share an entry.
#[derive(Default)]
pub(crate) struct FrameProxies {
    proxies: Mutex<Vec<ProxyEntry>>,
    keys: Mutex<Vec<(KeyInputs, Option<f32>)>>,
    /// How many small renders were sampled (tests).
    #[cfg(test)]
    pub(crate) samples: std::sync::atomic::AtomicUsize,
}

impl FrameProxies {
    fn lock_proxies(&self) -> MutexGuard<'_, Vec<ProxyEntry>> {
        let mut proxies = self.proxies.lock().unwrap_or_else(PoisonError::into_inner);
        proxies.retain(|e| e.src.strong_count() > 0);
        proxies
    }

    fn lock_keys(&self) -> MutexGuard<'_, Vec<(KeyInputs, Option<f32>)>> {
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        keys.retain(|(i, _)| i.live());
        keys
    }

    /// `src` resampled through `frame` to `w` × `h`, from the store or sampled into it.
    fn proxy(&self, src: &Arc<Rgb32f>, frame: &Frame, w: usize, h: usize) -> Arc<Rgb32f> {
        let at = Arc::as_ptr(src);
        let hit = |e: &ProxyEntry| std::ptr::eq(e.src.as_ptr(), at) && e.frame == *frame && (e.w, e.h) == (w, h);
        if let Some(e) = self.lock_proxies().iter().find(|e| hit(e)) {
            return e.img.clone();
        }
        // (sampled without the lock: another view's thread may be measuring too)
        let img = Arc::new(frame.sample(src, w, h));
        #[cfg(test)]
        self.samples.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut v = self.lock_proxies();
        v.retain(|e| !hit(e));
        v.push(ProxyEntry { src: Arc::downgrade(src), frame: frame.clone(), w, h, img: img.clone() });
        while v.len() > FRAME_PROXIES_KEPT {
            v.remove(0);
        }
        img
    }

    /// The bright key for `inputs`: kept, or `measure`d and kept.
    fn bright_key(&self, inputs: KeyInputs, measure: impl FnOnce() -> Option<f32>) -> Option<f32> {
        if let Some((_, k)) = self.lock_keys().iter().find(|(i, _)| i.same(&inputs)) {
            return *k;
        }
        let k = measure();
        let mut v = self.lock_keys();
        v.retain(|(i, _)| !i.same(&inputs));
        v.push((inputs, k));
        while v.len() > BRIGHT_KEYS_KEPT {
            v.remove(0);
        }
        k
    }

    /// Bytes of the small renders held.
    pub(crate) fn bytes(&self) -> usize {
        self.lock_proxies().iter().map(|e| std::mem::size_of_val(e.img.data.as_slice())).sum()
    }

    pub(crate) fn clear(&self) {
        self.lock_proxies().clear();
        self.lock_keys().clear();
    }
}

/// Airlight estimate: bright end of the dark channel.
pub fn airlight(dark: &Plane) -> f32 {
    craft_develop::local::airlight(&crate::bridge::to_craft_plane(dark))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let plain = frame_airlight(ProxySource::Direct(&scan), &info, &s, &frame, 48, 32);
        s.negative.enabled = true;
        let converted = frame_airlight(ProxySource::Direct(&scan), &info, &s, &frame, 48, 32);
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
        let plain = frame_context(ProxySource::Direct(&scan), &info, &s, &frame, 48, 32);
        s.negative.enabled = true;
        let converted = frame_context(ProxySource::Direct(&scan), &info, &s, &frame, 48, 32);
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
