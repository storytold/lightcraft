//! The per-pixel stage: everything after the spatial planes are ready, in one parallel pass.

use lightcraft_color::luminance_2020;
use lightcraft_color::spline::{Lut1, MonotoneCurve};
use lightcraft_color::transfer::linear_to_srgb;
use lightcraft_develop::{DevelopSettings, LocalAdjustments, PointCurves, Process, ToneCurve, VignetteStyle};
use lightcraft_geom::Point;
use lightcraft_raster::{Plane, Rgb32f, Rgba8};

use crate::colorops::{ColorOps, PointK};
use crate::geometry::Frame;
use crate::local::{log_lum, log_mean};
use crate::mixer_stage::MaskMixer;
use crate::output::{DeepImage, DeepSamples, OutputDepth, OutputSpace, OutputTrc};
use crate::tone::ToneMap;
use crate::{Prepared, SourceInfo, for_rows};

pub use craft_develop::finish::{
    GAMUT_WARN, GRAIN_HASH, SHARPEN_GAIN, ValueGrain, gamut_map, gamut_map_to, grain_noise, pixel_sharpen_mask_weight, refine_saturation,
    sharpen_limit, sharpen_mask_weight, sharpen_term,
};

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Process V52's [`fit_peak`] and [`fit_peak_hue`] keep the saturation of a colour whose saturation,
/// `(max − min) / max`, is past the first of these, fully from the second: paler colours (skies, skin in highlights)
/// still roll off to white. `finish.wgsl` has these, [`KEEP_LUMA`], [`TONE_LOSS`] and [`OUTPUT_LOSS`].
const KEEP_SAT: (f32, f32) = (0.5, 0.9);
/// The tone step's roll-off to white, in fractions of the peak of the tone-mapped luminance: from the first, a colour
/// gives way to V48's desaturation, fully at the second, so a very bright light still reads as white-hot.
const KEEP_LUMA: (f32, f32) = (0.7, 1.0);
/// The tone step holds the OkLab hue except for blues, which keep V48's hue line (a constant-hue path takes a
/// violet-blue light to azure): by how far blue is the brightest channel, `(b − max(r, g)) / b`, fully held up to the
/// first, not at all from the second.
const HUE_BLUE: (f32, f32) = (0.0, 0.3);
/// Nor is it held for a colour with a channel below zero (a camera look's chroma can leave a yellow with negative blue),
/// whose constant-hue path darkens before it brightens: by how far the lowest channel is below zero, in fractions of the
/// brightest, fully held at the first, not at all from the second.
const HUE_NEGATIVE: (f32, f32) = (0.0, 0.15);
/// The greatest share of a colour's luminance the tone step takes to keep it saturated past the peak
/// ([`kept_luminance`]).
const TONE_LOSS: f32 = 0.3;
/// The same for the output and soft-proof maps.
const OUTPUT_LOSS: f32 = 0.3;

/// How much of `c`'s saturation the V52 peak maps keep ([`KEEP_SAT`]).
#[inline]
fn keep_sat(c: [f32; 3]) -> f32 {
    let mx = c[0].max(c[1]).max(c[2]);
    smooth(KEEP_SAT.0, KEEP_SAT.1, ((mx - c[0].min(c[1]).min(c[2])) / mx.max(1e-6)).clamp(0.0, 1.0))
}

/// The share of [`keep_sat`] the tone step keeps, for the tone-mapped luminance `o` ([`KEEP_LUMA`]).
#[inline]
fn tone_keep_weight(o: f32, peak: f32) -> f32 {
    1.0 - smooth(KEEP_LUMA.0, KEEP_LUMA.1, o / peak)
}

/// The luminance V52 gives a colour of luminance `y` that would have `ys` scaled down to the peak: at least `ys`, with
/// the loss follows `y - ys` at first, then levels off towards the share `budget` of `y`.
#[inline]
fn kept_luminance(y: f32, ys: f32, budget: f32) -> f32 {
    let (d, b) = (y - ys, budget * y);
    // (below this the loss is nil, and the squares would underflow)
    if b <= 1e-9 || d <= 1e-9 {
        return y;
    }
    y - d * b / (d * d + b * b).sqrt()
}

/// V48's map of `c`, whose brightest channel `mx` is past `peak`: desaturated towards its luminance `y` at constant
/// luminance.
#[inline]
fn pale_at_peak(c: [f32; 3], mx: f32, y: f32, peak: f32) -> [f32; 3] {
    let t = ((mx - peak) / (mx - y).max(1e-6)).clamp(0.0, 1.0);
    c.map(|v| v + (y - v) * t)
}

/// Process V52's output map: `c` with its brightest channel brought to `peak`, unchanged at or under it; `y`: its
/// luminance, `luma`: the weights of its space. A saturated colour ([`keep_sat`]) goes part of the way from V48's
/// desaturation to the colour scaled down to the peak, giving up the luminance [`kept_luminance`] allows
/// ([`OUTPUT_LOSS`]). Keep in sync with finish.wgsl.
#[inline]
fn fit_peak(c: [f32; 3], luma: [f32; 3], y: f32, peak: f32) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    if mx.is_nan() || mx <= peak {
        return c;
    }
    let y = y.clamp(0.0, peak);
    let pale = pale_at_peak(c, mx, y, peak);
    let scale = peak / mx;
    let ys = (luma[0] * c[0] + luma[1] * c[1] + luma[2] * c[2]) * scale;
    let w = straight_share(y, ys, kept_luminance(y, ys, OUTPUT_LOSS), peak) * keep_sat(c);
    std::array::from_fn(|i| pale[i] + (c[i] * scale - pale[i]) * w)
}

/// How far along the straight line from V48's colour (luminance `y`) to the colour scaled to the peak (`ys`) the
/// luminance is `target`.
#[inline]
fn straight_share(y: f32, ys: f32, target: f32, peak: f32) -> f32 {
    if y - ys > 1e-6 * peak { (y - target) / (y - ys) } else { 0.0 }
}

/// Process V52's map in the tone step: as [`fit_peak`] on Rec.2020, for the tone-mapped luminance `y`, but holding the
/// OkLab hue. The colour scaled down to the peak goes towards white in a straight line in cube-rooted LMS as far as the
/// luminance [`kept_luminance`] asks for, given that of V48's colour (`y`, but not after a per-channel curve)
/// ([`TONE_LOSS`], less as it nears the peak, [`KEEP_LUMA`]). Blues take [`fit_peak`]'s straight line to the same
/// luminance instead ([`HUE_BLUE`]), as do colours with a channel well below zero ([`HUE_NEGATIVE`]). `ks` blends from
/// V48's desaturation (0) to that (1). Keep in sync with finish.wgsl.
#[inline]
fn fit_peak_hue(c: [f32; 3], y: f32, peak: f32, ks: f32) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    if mx.is_nan() || mx <= peak {
        return c;
    }
    let y = y.clamp(0.0, peak);
    let pale = pale_at_peak(c, mx, y, peak);
    if ks <= 0.0 {
        return pale;
    }
    let ys = luminance_2020(c) * (peak / mx);
    // (V48's own luminance, never under `ys`: `y` after a per-channel curve can be, and the share would jump there)
    let yp = luminance_2020(pale);
    let target = kept_luminance(yp, ys, TONE_LOSS * tone_keep_weight(yp, peak));
    let g = straight_share(yp, ys, target, peak);
    let mut point: [f32; 3] = std::array::from_fn(|i| pale[i] + (c[i] * (peak / mx) - pale[i]) * g);
    // (0 when blue isn't the brightest channel)
    let mut hw = 1.0 - smooth(HUE_BLUE.0, HUE_BLUE.1, (c[2] - c[0].max(c[1])).max(0.0) / mx);
    hw *= 1.0 - smooth(HUE_NEGATIVE.0, HUE_NEGATIVE.1, (-c[0].min(c[1]).min(c[2])).max(0.0) / mx);
    if hw > 0.0 {
        let held = hue_held(c.map(|v| v / mx), luminance_2020(point) / peak).map(|v| v * peak);
        point = std::array::from_fn(|i| point[i] + (held[i] - point[i]) * hw);
    }
    std::array::from_fn(|i| pale[i] + (point[i] - pale[i]) * ks)
}

/// The colour with `c`'s OkLab hue, a brightest channel of 1 and the luminance `target`, on the way from `c` (brightest
/// channel 1) to white.
#[inline]
fn hue_held(c: [f32; 3], target: f32) -> [f32; 3] {
    let [to_lms, from_lms, ..] = lightcraft_color::perceptual::oklab_matrices();
    let lms = mul3(&to_lms, c).map(f32::cbrt);
    let at = |u: f32| {
        mul3(
            &from_lms,
            lms.map(|v| {
                let q = v + (1.0 - v) * u;
                q * q * q
            }),
        )
    };
    let top = |p: [f32; 3]| p[0].max(p[1]).max(p[2]);
    // the luminance, at a brightest channel of 1, rises with u
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..14 {
        let u = 0.5 * (lo + hi);
        let p = at(u);
        if luminance_2020(p) < target * top(p) {
            lo = u;
        } else {
            hi = u;
        }
    }
    let p = at(0.5 * (lo + hi));
    let scale = 1.0 / top(p);
    p.map(|v| v * scale)
}

/// V52's [`gamut_map_to`]: negative channels come in along the line to luminance as before, then [`fit_peak`]. The
/// returned scale is still [`gamut_map_to`]'s, so which colours the gamut warnings mark doesn't change.
#[inline]
pub(crate) fn gamut_fit_to(r: [f32; 3], luma: [f32; 3], peak: f32) -> ([f32; 3], f32) {
    let (_, t) = gamut_map_to(r, luma, peak);
    // (in gamut: as it is)
    if t >= 1.0 {
        return (r, t);
    }
    let y = (luma[0] * r[0] + luma[1] * r[1] + luma[2] * r[2]).clamp(0.0, peak);
    let low = r.iter().filter(|c| **c < 0.0).fold(1.0f32, |m, &c| m.min(y / (y - c).max(1e-9)));
    let c = if low < 1.0 { r.map(|v| y + (v - y) * low) } else { r };
    // No roll-off by luminance here: a natural bright yellow has a high luminance inside the gamut and must not be
    // whitened. That roll-off is the tone step's.
    (fit_peak(c, luma, y, peak), t)
}

/// The output map of a render: [`gamut_fit_to`] with `keep` ([`FinishParams::keep_saturation`]), else [`gamut_map_to`].
#[inline]
pub(crate) fn gamut_to(keep: bool, r: [f32; 3], luma: [f32; 3], peak: f32) -> ([f32; 3], f32) {
    if keep { gamut_fit_to(r, luma, peak) } else { gamut_map_to(r, luma, peak) }
}

/// Entries per tone-curve table ([`curve_luts`], [`local_curve_luts`]; the GPU kernel reads tables of this size).
pub const CURVE_LUT_N: usize = crate::curve::PARAM_LUT;

/// A point curve as a table over `0..1`.
fn point_lut(p: &[Point]) -> Lut1 {
    MonotoneCurve::new(&p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>()).to_lut(CURVE_LUT_N)
}

/// A mask's local Curve as tables: red, green and blue, `None` for a channel it leaves as it is.
pub type LocalCurve = [Option<Lut1>; 3];

/// A mask's local Curve as per-channel tables on encoded values (the RGB curve, then each colour
/// channel's own, as in the Tone Curve), or `None` while every channel is linear. A linear channel has
/// no table: one would hold its values to the table's range. The CPU stage and the GPU kernel both
/// take their tables from here.
pub fn local_curve_luts(c: &PointCurves) -> Option<LocalCurve> {
    let lut = |p: &[Point]| (!ToneCurve::point_curve_is_identity(p)).then(|| point_lut(p));
    let master = lut(&c.master);
    let luts = [&c.red, &c.green, &c.blue].map(|p| match (lut(p), &master) {
        (Some(ch), Some(m)) => Some(ch.compose_len(m, CURVE_LUT_N)),
        (ch, m) => ch.or_else(|| m.clone()),
    });
    luts.iter().any(Option::is_some).then_some(luts)
}

/// Curve table `l` on the encoded value `v`; for HDR renders (`hdr`) a value above SDR white continues with
/// slope 1 from the curve's end point.
#[inline]
fn eval_curve(l: &Lut1, v: f32, hdr: bool) -> f32 {
    if hdr && v > 1.0 { l.eval(1.0) + (v - 1.0) } else { l.eval(v) }
}

/// Curve tables `l` on encoded values `e` ([`eval_curve`]).
#[inline]
fn eval_curves(l: &[Lut1; 3], e: [f32; 3], hdr: bool) -> [f32; 3] {
    std::array::from_fn(|k| eval_curve(&l[k], e[k], hdr))
}

/// One mask's local Curve `l` on encoded values `e`, `a` of the way (above 1 it extrapolates: the mask's Amount goes to
/// 200 %). A channel without a table keeps its value, also one an earlier mask's Curve pushed past the range. One with
/// a table starts from the range the table covers (an SDR render's 0..1), or the extrapolation would turn back what
/// lies past it.
#[inline]
fn apply_local_curve(l: &LocalCurve, e: [f32; 3], a: f32, hdr: bool) -> [f32; 3] {
    std::array::from_fn(|k| match &l[k] {
        Some(l) => {
            let from = if hdr { e[k].max(0.0) } else { e[k].clamp(0.0, 1.0) };
            from + (eval_curve(l, from, hdr) - from) * a
        }
        None => e[k],
    })
}

/// Apply each HSL mixer to the current colour, scaled by its own alpha including Amount.
#[inline]
fn apply_mask_mixers(mut rgb: [f32; 3], masks: &[crate::masks::Evaluated], mixers: &[(usize, MaskMixer)], i: usize) -> [f32; 3] {
    for (index, mixer) in mixers {
        let alpha = masks[*index].alpha.data[i];
        if alpha > 0.0 {
            rgb = mixer.apply(rgb, alpha);
        }
    }
    rgb
}

/// The masks' local Curves (`local`: each mask with its tables, in mask order) on encoded values `e` at pixel `i`,
/// each weighted by its mask (feather, Amount, invert and combined components are all in the alpha).
#[inline]
fn apply_local_curves(local: &[(&crate::masks::Evaluated, &LocalCurve)], i: usize, mut e: [f32; 3], hdr: bool) -> [f32; 3] {
    for (m, l) in local {
        let a = m.alpha.data[i];
        if a > 0.0 {
            e = apply_local_curve(l, e, a, hdr);
        }
    }
    e
}

/// Parametric region curve (encoded domain) composed with the master point curve.
pub(crate) fn curve_luts(c: &ToneCurve) -> Option<[Lut1; 3]> {
    let parametric = c.highlights != 0.0 || c.lights != 0.0 || c.darks != 0.0 || c.shadows != 0.0;
    let master = !ToneCurve::point_curve_is_identity(&c.master);
    let chans = [&c.red, &c.green, &c.blue].map(|p| !ToneCurve::point_curve_is_identity(p));
    if !parametric && !master && !chans.iter().any(|b| *b) {
        return None;
    }
    const N: usize = CURVE_LUT_N;
    let mut base = crate::curve::ParametricCurve::new(c).to_lut();
    let to_pts = |p: &[Point]| p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>();
    if master {
        base = MonotoneCurve::new(&to_pts(&c.master)).to_lut(N).compose_len(&base, N);
    }
    let per = [&c.red, &c.green, &c.blue];
    Some(std::array::from_fn(|i| {
        if chans.get(i).copied().unwrap_or(false) {
            let pts = per.get(i).map(|&p| to_pts(p)).unwrap_or_default();
            MonotoneCurve::new(&pts).to_lut(N).compose_len(&base, N)
        } else {
            base.clone()
        }
    }))
}

/// `d` (linear Rec.2020) with each mask's Point Color samples (`points`, by mask) applied `alpha` of the way at pixel
/// `i`, in mask order (mixed in OkLab, which has no hue seam; an alpha above 1 extrapolates, as the slider terms do).
#[inline]
fn apply_masks_points(d: [f32; 3], masks: &[crate::masks::Evaluated], points: &[&[PointK]], i: usize) -> [f32; 3] {
    use lightcraft_color::perceptual::{lab_to_lch, lch_to_lab, oklab_from_2020, oklab_to_2020};
    let mut d = d;
    for (m, points) in masks.iter().zip(points) {
        let alpha = m.alpha.data[i];
        if points.is_empty() || alpha <= 0.0 {
            continue;
        }
        let lab = oklab_from_2020(d);
        let lch = points.iter().fold(lab_to_lch(lab), |lch, k| k.apply(lch));
        let to = lch_to_lab(lch);
        d = oklab_to_2020(std::array::from_fn(|c| lab[c] + alpha * (to[c] - lab[c])));
    }
    d
}

/// Apply each mask's grade in mask order, blending in OkLab with the evaluated mask's alpha.
#[inline]
fn apply_mask_grades(mut d: [f32; 3], grades: &[(&crate::masks::Evaluated, &crate::grading_stage::GradingStage)], i: usize) -> [f32; 3] {
    use lightcraft_color::perceptual::{oklab_from_2020, oklab_to_2020};
    for (mask, grade) in grades {
        let alpha = mask.alpha.data[i];
        if alpha > 0.0 {
            let lab = oklab_from_2020(d);
            let to = grade.apply(lab);
            d = oklab_to_2020(std::array::from_fn(|c| lab[c] + alpha * (to[c] - lab[c])));
        }
    }
    d
}

/// Vignette (post-crop) parameters.
#[derive(Clone, Copy, Debug)]
pub struct Vig {
    pub amount: f32,
    pub start: f32,
    pub width: f32,
    pub aspect_mix: f32,
    pub power: f32,
    pub highlights: f32,
    pub style: VignetteStyle,
    /// Paint renders as its own flat paint (process V24 and later); before that it renders like Color.
    pub paint_flat: bool,
    /// Darken only up to SDR white and keep the excess above it as it is: an HDR render with a profile made for SDR
    /// only ([`crate::imported::Registration::sdr_only`]), whose look's vignette must not take the headroom away.
    pub keep_headroom: bool,
}

/// A vignette's falloff over the summed per-axis terms, with the band edges raised to the power once.
#[derive(Clone, Copy, Debug)]
struct VigFalloff {
    power: f32,
    kx: f32,
    ky: f32,
    start: f32,
    end: f32,
    s0: f32,
    s1: f32,
}

impl VigFalloff {
    fn new(v: &Vig, aspect: f32) -> Self {
        let sx = 1.0 + (aspect - 1.0) * v.aspect_mix;
        let sy = 1.0 + (1.0 / aspect - 1.0) * v.aspect_mix;
        let m = sx.max(sy);
        let end = v.start + v.width;
        Self { power: v.power, kx: sx.max(1.0) / m, ky: sy.max(1.0) / m, start: v.start, end, s0: term(v.start, v.power), s1: term(end, v.power) }
    }

    /// One axis's share of the distance for a normalised coordinate `c` in -1..1 (`horizontal` picks the axis).
    fn axis(&self, c: f32, horizontal: bool) -> f32 {
        term((c * if horizontal { self.kx } else { self.ky }).abs(), self.power)
    }

    /// The vignette strength 0..1 from the summed axis terms.
    fn falloff(&self, s: f32) -> f32 {
        if s <= self.s0 {
            0.0
        } else if s >= self.s1 {
            1.0
        } else {
            let dist = if self.power == 2.0 { s.sqrt() } else { s.powf(1.0 / self.power) };
            smooth(self.start, self.end, dist)
        }
    }
}

/// `a` raised to the vignette power, for `a >= 0`.
#[inline]
fn term(a: f32, p: f32) -> f32 {
    if p == 2.0 { a * a } else { a.powf(p) }
}

/// Build the photo's post-crop vignette parameters, or `None` when Amount is 0 (no vignette).
fn vignette(s: &DevelopSettings) -> Option<Vig> {
    let v = &s.vignette;
    (v.amount != 0.0).then(|| {
        let r = (v.roundness / 100.0) as f32;
        Vig {
            amount: (v.amount / 100.0) as f32,
            start: 0.15 + (v.midpoint / 100.0) as f32 * 0.95,
            width: 0.05 + (v.feather / 100.0) as f32 * 1.1,
            aspect_mix: ((r + 1.0) / 2.0).clamp(0.0, 1.0),
            power: if r >= 0.0 { 2.0 } else { 2.0 + (-r) * 6.0 },
            highlights: (v.highlights / 100.0) as f32,
            style: v.style,
            paint_flat: s.process.process() >= Process::V24,
            keep_headroom: false,
        }
    })
}

/// The vignette's frame ([`Frame::vignette_frame`]) as the kernels read it, in f32, for a `w × h`
/// render: the whole output's without a vignette (nothing reads it), or where the f32 kernels
/// can't evaluate the crop's, as for a crop far below a pixel (#3621 review). A window decides
/// that on the whole output's frame and size, as the whole render does, so both show the same
/// vignette; the guard's headroom covers the window's own translated frame.
fn vig_frame(frame: &Frame, s: &DevelopSettings, (w, h): (usize, usize), vig: Option<&Vig>) -> ([f32; 6], [f32; 2]) {
    let f32s = |(a, (vw, vh)): (lightcraft_geom::Affine, (f64, f64))| (a.0.map(|v| v as f32), [vw as f32, vh as f32]);
    let (offset, full) = frame.output_vignette_frame(w, h);
    let whole = f32s((offset, full));
    let Some(v) = vig else { return whole };
    let Some((to_crop, size)) = frame.crop_vignette_frame(s, full) else { return whole };
    let (fw, fh) = (full.0 as usize, full.1 as usize);
    let (aff, size32) = f32s((to_crop, size));
    if !vig_frame_fits_f32(aff, size32, (fw, fh), v.power) {
        return whole;
    }
    let a = to_crop * offset;
    if a.0.iter().any(|v| !v.is_finite()) {
        return whole;
    }
    f32s((a, size))
}

/// Whether the vignette kernels (CPU and GPU, in f32) stay finite and place every pixel in the
/// frame to within a small part of its size over a `w × h` render with this frame and power. A
/// coefficient that fits f32 can still overflow at the far edge, and a position that fits can
/// overflow when raised to the power (up to 8): WGSL leaves what overflow gives undefined. So this
/// bounds every value the kernels compute, in f64, from the f32 parameters:
/// - the affine's products and sums are at most `S = |a|·X + |c|·Y + |e|` over the pixel centres
///   (X, Y: the last ones), whatever their order or cancellation, so `|u| ≤ U = S / vw · 2 + 1`,
///   and `V` alike;
/// - one of `sx`, `sy` is at least 1 and neither exceeds `k = max(aspect, 1 / aspect)`: so the
///   scaled `u · max(sx, 1) ≤ U · k`, the axis `|u| · max(sx, 1) / max(sx, sy) ≤ U`, and the
///   powered sum `≤ U^p + V^p`;
/// - rounding the coefficients to f32, the products, the sums and the division (the GPU's to 2.5
///   ULP) errs by about ten unit roundoffs (2^-24) of `S`, also where they cancel, as for a tiny
///   crop far from the origin: `S / vw ≤ 2^16` keeps that within 1/25 of `vw`, and 1/12 for a
///   window, whose own translation can bring its sums to up to twice the whole output's. An
///   unturned crop of 2 pixels or more passes on any photo up to 65535 pixels at Roundness 0 or
///   above (power 2); at lower Roundness (a higher power), or for a smaller crop far from the
///   origin of a large photo, it may fall back.
///
/// Each overflow bound must stay 16× below `f32::MAX`, which covers the kernels' rounding, fused
/// multiply-adds and the GPU's approximate `pow`.
pub(crate) fn vig_frame_fits_f32(aff: [f32; 6], size: [f32; 2], (w, h): (usize, usize), power: f32) -> bool {
    const LIMIT: f64 = f32::MAX as f64 / 16.0;
    const PRECISE: f64 = 65536.0;
    let [a, b, c, d, e, f] = aff.map(f64::from);
    let [vw, vh, p] = [size[0], size[1], power].map(f64::from);
    let (x, y) = (w.saturating_sub(1) as f64 + 0.5, h.saturating_sub(1) as f64 + 0.5);
    let (su, sv) = (a.abs() * x + c.abs() * y + e.abs(), b.abs() * x + d.abs() * y + f.abs());
    let (u, v) = (su / vw * 2.0 + 1.0, sv / vh * 2.0 + 1.0);
    let k = (vw / vh).max(vh / vw);
    // (every comparison is false for NaN)
    vw > 0.0 && vh > 0.0 && su / vw <= PRECISE && sv / vh <= PRECISE && [su, sv, u * k, v * k, u.powf(p) + v.powf(p)].iter().all(|&m| m <= LIMIT)
}

/// A channel value split into the part a vignette darkens and the excess above SDR white it leaves alone
/// (`keep_headroom`), or the whole value and no excess.
#[inline]
fn split_headroom(c: f32, keep_headroom: bool) -> (f32, f32) {
    if keep_headroom { (c.min(1.0), (c - 1.0).max(0.0)) } else { (c, 0.0) }
}

/// Paint Overlay's own level (process V24 and later; before it, Paint renders like Color): where a painted corner settles, as a fraction of white. Not 0 or 1,
/// because the paint has a density of its own and never quite reaches the base, which is the
/// black-point lift (and the bright-side cap) that makes this style flatten a corner instead of
/// scaling it.
const PAINT_LEVEL: f32 = 0.08;

/// A render's film grain. The model follows the photo's process: changing it would change how
/// existing photos look, so the crystal grain came with process V4.
#[derive(Clone, Debug)]
pub enum GrainModel {
    /// V1 to V3: value noise.
    Value(ValueGrain),
    /// V4 and later: crystal layers ([`crate::crystal`]).
    Crystal(crate::crystal::CrystalGrain),
}

impl GrainModel {
    /// The grain `s` renders with at `px_per_long` output pixels per long edge (`None`: none);
    /// `draft`: for a drag ([`crate::crystal::CrystalGrain::draft`]).
    pub fn new(s: &DevelopSettings, px_per_long: f64, draft: bool) -> Option<GrainModel> {
        Self::with_amount(s, s.grain.amount, px_per_long, draft)
    }

    /// [`Self::new`] with the Amount `amount` (0..100) instead of the photo's: both models are linear
    /// in it, so one built at 100 serves every per-pixel amount (local grain, [`FinishParams::grain_local`]).
    pub fn with_amount(s: &DevelopSettings, amount: f64, px_per_long: f64, draft: bool) -> Option<GrainModel> {
        let g = &lightcraft_develop::Grain { amount, ..s.grain };
        match s.process.process() {
            Process::V1 | Process::V2 | Process::V3 | Process::V4 | Process::V5 | Process::V6 => (g.amount > 0.0).then(|| {
                let cell = (0.0006 + (g.size / 100.0) as f32 * 0.0024) * px_per_long as f32;
                GrainModel::Value(ValueGrain {
                    amt: (g.amount / 100.0) as f32 * 0.13,
                    cell: cell.max(0.6),
                    rough: (g.roughness / 100.0) as f32,
                    seed: g.seed,
                })
            }),
            Process::V7
            | Process::V8
            | Process::V10
            | Process::V13
            | Process::V14
            | Process::V15
            | Process::V16
            | Process::V17
            | Process::V18
            | Process::V19
            | Process::V22
            | Process::V23
            | Process::V24
            | Process::V26
            | Process::V28
            | Process::V30
            | Process::V31
            | Process::V37
            | Process::V41
            | Process::V48
            | Process::V49
            | Process::V50
            | Process::V52
            | Process::V53
            | Process::V58
                if draft =>
            {
                crate::crystal::CrystalGrain::draft(g, px_per_long).map(GrainModel::Crystal)
            }
            Process::V7
            | Process::V8
            | Process::V10
            | Process::V13
            | Process::V14
            | Process::V15
            | Process::V16
            | Process::V17
            | Process::V18
            | Process::V19
            | Process::V22
            | Process::V23
            | Process::V24
            | Process::V26
            | Process::V28
            | Process::V30
            | Process::V31
            | Process::V37
            | Process::V41
            | Process::V48
            | Process::V49
            | Process::V50
            | Process::V52
            | Process::V53
            | Process::V58 => crate::crystal::CrystalGrain::new(g, px_per_long).map(GrainModel::Crystal),
        }
    }
}

/// The crystal grain of output row `y` (`w` pixels) when its pixels are axis-aligned; empty
/// otherwise (and without crystal grain): the pixels then take it one by one.
fn crystal_row(fp: &FinishParams, y: usize, w: usize) -> Vec<f32> {
    let Some(GrainModel::Crystal(g)) = &fp.grain else { return Vec::new() };
    let long = fp.ow.max(fp.oh);
    let (a, b) = (fp.out_to_norm.apply(Point::new(0.5, y as f64 + 0.5)), fp.out_to_norm.apply(Point::new(1.5, y as f64 + 0.5)));
    let (gx, gy) = (a.x * fp.ow / long, a.y * fp.oh / long);
    let (dx, dy) = ((b.x - a.x) * fp.ow / long, (b.y - a.y) * fp.oh / long);
    let mut out = vec![0.0; w];
    if !g.row(gx, gy, dx, dy, &mut out) {
        out.clear();
    }
    out
}

/// Film grain on display-encoded colour `e` at output pixel `(x, y)`, the model of the photo's
/// process ([`GrainModel`]). `crystal_row`: that row's crystal grain ([`crystal_row`]; empty: the
/// pixel takes it alone). `scale`: the strength, 1 for the model's own Amount.
#[inline]
fn add_grain(fp: &FinishParams, crystal_row: &[f32], (x, y): (usize, usize), mut e: [f32; 3], scale: f32, hdr: bool) -> [f32; 3] {
    let (out_to_norm, long) = (fp.out_to_norm, fp.ow.max(fp.oh));
    match &fp.grain {
        Some(_) if scale <= 0.0 => {}
        Some(GrainModel::Value(g)) => {
            // V1/V2 (frozen): exactly the arithmetic those processes always had
            let n = out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let (gx, gy) = ((n.x * fp.ow) as f32 / long as f32, (n.y * fp.oh) as f32 / long as f32);
            let sc = fp.px_per_long as f32 / g.cell;
            let mut v = grain_noise(gx * sc, gy * sc, g.seed);
            v = v * (1.0 - g.rough * 0.5) + grain_noise(gx * sc * 2.3, gy * sc * 2.3, g.seed ^ 0x55) * g.rough * 0.7;
            let mut lum = 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
            if hdr {
                lum = lum.clamp(0.0, 1.0);
            }
            let k = g.amt * scale * v * (0.35 + 2.6 * lum * (1.0 - lum));
            if k.is_finite() {
                e = e.map(|v| v + k);
            }
        }
        Some(GrainModel::Crystal(g)) => match crystal_row.get(x) {
            Some(&f) => e = g.apply_field_scaled(e, f, scale),
            None => {
                let n = out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                e = g.apply_scaled(e, (n.x * fp.ow / long) as f32, (n.y * fp.oh / long) as f32, scale);
            }
        },
        None => {}
    }
    e
}

/// Number of per-mask terms in [`mask_terms`].
pub const MASK_TERMS: usize = 22;

/// Number of alpha-weighted terms at the start of [`mask_terms`].
pub const MASK_SUMS: usize = 18;

/// A mask's local adjustments as the per-pixel stage uses them (alpha-weighted sums), in order:
/// exposure, temp, tint, contrast, highlights, shadows, whites, blacks, texture, clarity, dehaze,
/// saturation, hue, sharpness, noise, moiré, defringe, grain, then the colour overlay: on (0/1), cos and
/// sin of its OkLCh hue, and its strength.
pub fn mask_terms(j: &LocalAdjustments) -> [f32; MASK_TERMS] {
    let (on, cos, sin, amt) = if j.color_sat > 0.0 {
        let hue = crate::colorops::oklch_hue_of_srgb_hue(j.color_hue);
        (1.0, hue.cos(), hue.sin(), (j.color_sat / 100.0) as f32)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    [
        j.exposure as f32,
        (j.temp / 100.0) as f32,
        (j.tint / 100.0) as f32,
        (j.contrast / 100.0) as f32,
        (j.highlights / 100.0) as f32,
        (j.shadows / 100.0) as f32,
        (j.whites / 100.0) as f32,
        (j.blacks / 100.0) as f32,
        (j.texture / 100.0) as f32,
        (j.clarity / 100.0) as f32,
        (j.dehaze / 100.0) as f32,
        (j.saturation / 100.0) as f32,
        (j.hue / 100.0) as f32 * 0.6,
        (j.sharpness / 100.0) as f32,
        (j.noise / 100.0) as f32,
        (j.moire / 100.0) as f32,
        (j.defringe / 100.0) as f32,
        (j.grain / 100.0) as f32,
        on,
        cos,
        sin,
        amt,
    ]
}

/// Process V28's camera-chroma bound (`monotone_chroma`).
#[derive(Clone, Copy, Debug)]
pub struct ChromaBound {
    /// Linear Rec.2020 → linear sRGB, the gamut the bound is taken against whatever the destination.
    pub reference: [[f32; 3]; 3],
    /// Largest rise and fall of the fitted chroma's slope: a ray that allows both keeps the fit.
    pub need: [f32; 2],
}

impl ChromaBound {
    fn new(tone: &ToneMap) -> Self {
        Self { reference: OutputSpace::Srgb.from_working(), need: chroma_slopes(tone) }
    }
}

/// Everything the per-pixel stage computes once per render: the CPU loop below and the GPU kernel
/// (`lightcraft-gpu`) both read their parameters from here, so the two cannot drift apart.
pub struct FinishParams {
    /// Process V48 blends the colour overlays of masks that reach the same pixel.
    pub blend_mask_colours: bool,
    /// Process V52 darkens a saturated colour past the peak somewhat and desaturates it less (`fit_peak_hue` in the
    /// tone step, `fit_peak` in the output map). Off on Apple ProRAW's tone chain.
    pub keep_saturation: bool,
    /// A `.cube` LUT profile and its amount (0..2), read as an sRGB one. Private: the LUT a render
    /// applies is [`Self::lut`] (this one, baked for an SDR output that isn't sRGB when the bake can give what it gives
    /// in sRGB, else the profile's colour table baked), so no reader can take this field for the whole answer.
    cube: Option<(std::sync::Arc<crate::lut::Lut3d>, f32)>,
    /// The colour table of the profile and the Amount it is baked at: [`Self::lut`] resamples it
    /// for `to_out` with its Amount baked in (amount 1), once `to_out` is final.
    pub table: Option<TableAt>,
    /// The bake of [`Self::table`] or of `cube`, made on first use ([`Self::lut`]) and forgotten when `to_out` changes
    /// ([`Self::for_display`]): a bake per Amount is what an Amount drag costs, so parameters built for
    /// the output space and then turned to a display's (or never asked for their LUT: colour
    /// sampling, curve input) don't bake one they don't use.
    baked: std::sync::OnceLock<Option<(std::sync::Arc<crate::lut::Lut3d>, f32)>>,
    /// A measured camera look, which replaces the tone map (CPU only: the GPU path isn't tried for one).
    pub look: Option<crate::looks::LookParams>,
    /// The camera colour of a source decoded for a look, whose starting colour this stage completes where it is
    /// rendered ([`crate::looks::Starting`]; CPU only, like the look).
    pub deferred: Option<std::sync::Arc<crate::looks::CameraRgb>>,
    /// The white balance applied before this stage, which the starting colour's table belongs before.
    pub rebalance: Option<crate::looks::Rebalance>,
    pub tone: ToneMap,
    /// V28's bound on the camera chroma along each colour ray. Absent on older
    /// processes, when the camera supplies no chroma correction and when the tone
    /// map applies per channel ([`Self::rgb_tone`]).
    pub chroma_bound: Option<ChromaBound>,
    /// The tone map applies hue preserving on linear ProPhoto channels ([`crate::default_tone::rgb_tone`]) instead
    /// of scaling by luminance: process V22 with the fitted default curve ([`crate::default_tone`]), or process V23
    /// with an imported profile's own curve ([`SourceInfo::camera_tone_rgb`]), which Adobe applies that way (#5147).
    pub rgb_tone: bool,
    /// A converted negative's roll-off into white ends the tone map, whose table is then open above white
    /// ([`ROLLOFF_KNEE`]).
    pub rolloff: bool,
    /// Process V41's Vibrance on a raw, on the scene's light right before the tone map (`ops.vibrance` is then 0).
    pub vibrance: Option<crate::vibrance_stage::VibranceStage>,
    /// Process V4's calibrated Contrast and Blacks on the camera-look path (from V31 with even Blacks, also on a
    /// generic raw), applied after the tone map (`None`: another process or path, or both at 0; see
    /// [`crate::light_v3`]).
    pub light: Option<crate::light_v3::LightOps>,
    /// Apple ProRAW's tone in Lightroom's chain for process V17 ([`crate::proraw`]). When present,
    /// CPU and GPU use its tables in place of the normal tone map.
    pub proraw: Option<crate::proraw::ProRawMap>,
    /// Highlights / Shadows as Lightroom applies them there, after the tone map; the base plane is
    /// then the neighbourhood blur ([`crate::proraw::LR_CONTEXT_SIGMA`]) and `hl` / `sh` are 0.
    pub lr_hs: Option<crate::proraw::LrHs>,
    pub ops: ColorOps,
    /// Calibration: primaries matrix (row-major, linear Rec.2020) and shadows tint (−1..1).
    pub calib: Option<[[f32; 3]; 3]>,
    pub shadow_tint: f32,
    /// Tone curves (parametric ∘ point, per channel) on encoded values, 1024 entries each.
    pub curves: Option<[Lut1; 3]>,
    /// Process V22's colour mixer (it replaces the mixer in `ops`).
    pub mixer_stage: Option<crate::mixer_stage::MixerStage>,
    /// The colour mixer runs ahead of the tone curves (from process V22, also when it is neutral): a picker reads its
    /// input there.
    pub mixer_before_curves: bool,
    /// Process V18's Whites and tone curves (they replace `curves`, which stays `None` from V18 on).
    pub curve_stage: Option<crate::curve_stage::CurveStage>,
    /// A curve-input sample ([`crate::curve_input`]) under V18 is taken where the curve stage reads: right after it, as
    /// sRGB-encoded linear ProPhoto, before the colour tools and the output.
    pub sample_at_curve_stage: bool,
    /// Refine Saturation as 0..1 (1 = the curves' own saturation).
    pub refine_sat: f32,
    /// Active local HSL mixers by index in the evaluated masks, in compositing order.
    pub mask_mixers: Vec<(usize, MaskMixer)>,
    /// The visible masks' own Point Color samples that change something, by [`crate::masks::Evaluated::id`]; empty
    /// for a photo without any (and for a black & white one, which has no Point Color), which then renders exactly
    /// as before.
    pub mask_points: Vec<(u32, Vec<PointK>)>,
    /// Color grades in evaluated mask order.
    mask_grades: Vec<Option<crate::grading_stage::GradingStage>>,
    pub vig: Option<Vig>,
    /// Linear Rec.2020 → linear output RGB, the output's luminance weights (gamut mapping) and its
    /// encoding curve (see [`crate::output`]).
    pub to_out: [[f32; 3]; 3],
    pub out_luma: [f32; 3],
    pub out_trc: OutputTrc,
    /// Soft proofing (the GPU kernel reads the same parameters).
    pub proof: Option<crate::output::ProofParams>,
    pub hl: f32,
    pub sh: f32,
    /// Process V22: Highlights acts relative to the frame's tonal range, exposure included ([`crate::hs_range`]); from
    /// process V58 global Shadows does too.
    pub hs_range: Option<crate::hs_range::FrameRange>,
    pub clar: f32,
    pub tex: f32,
    pub dehaze: f32,
    pub sharpen: f32,
    pub sharpen_mask: f32,
    /// V1/V2 retain their texture-band sharpening; V3 uses the pixel-scale plane.
    pub pixel_sharpen: bool,
    /// Soft-clip limit (stops) of the sharpening detail term: small damps halos (Detail 0), large keeps all (100).
    pub sharpen_limit: f32,
    /// Response compensation for a sharpening radius below one output pixel.
    pub sharpen_gain: f32,
    /// Airlight after and before exposure, exposure gain and EV (see [`crate::Prepared`]).
    pub air: f32,
    pub air_pre: f32,
    pub gain: f32,
    /// Process V22's Exposure on a display-referred source: the channel level past which a brightening gain (the
    /// global one, and a brush or mask's local Exposure) is compressed towards white instead of clipping
    /// ([`expose`], [`EXPOSURE_KNEE`]); 0 when off (raws, which have their tone curve's roll-off, renders whose peak
    /// is above 1 (HDR with headroom; HDR on with 0 EV of headroom has a peak of 1 and takes it), and processes
    /// before V22). A gain of 1 or less is a plain gain whatever the knee.
    pub expo_knee: f32,
    pub ev: f32,
    /// Film grain: the model of the photo's process ([`GrainModel`]).
    pub grain: Option<GrainModel>,
    /// A visible mask carries local grain: `grain` is then built at Amount 100 and each pixel scales it by
    /// `clamp(grain_base + Σ αᵢ·grainᵢ, 0, 1)`. Otherwise `grain` has the photo's own Amount (scale 1).
    pub grain_local: bool,
    /// The global Amount as 0..1 (0 when the Effects eye is off); read only with `grain_local`.
    pub grain_base: f32,
    /// Output px → normalized oriented coordinates.
    pub out_to_norm: lightcraft_geom::Affine,
    pub ow: f64,
    pub oh: f64,
    pub w: usize,
    pub h: usize,
    pub px_per_long: f64,
    /// The post-crop vignette's frame ([`Frame::vignette_frame`]): an affine from this render's
    /// pixels (centres at +0.5) to that frame's pixels, and the frame's size in them.
    pub vig_aff: [f32; 6],
    pub vig_size: [f32; 2],
    /// The full-output window offset and size for Dehaze and pixel-aligned dithering.
    pub view: [f32; 4],
    /// Peak linear output relative to SDR white: 1 for SDR renders; `2^max_ev` for an HDR render
    /// ([`OutputDepth::F32Hdr`] with HDR on), which keeps values above 1 instead of clipping them.
    pub peak: f32,
}

pub struct FinishParamsInput<'a> {
    pub settings: &'a DevelopSettings,
    pub frame: &'a Frame,
    pub info: &'a SourceInfo,
    pub image_size: (usize, usize),
    pub px_per_long: f64,
    pub air_pre: f32,
    /// The whole frame's tonal range before exposure ([`crate::Plan::hs_range`]).
    pub hs_range: Option<crate::hs_range::FrameRange>,
    pub space: OutputSpace,
    /// A draft render (a drag, [`crate::Quality::Draft`]): see [`GrainModel::new`].
    pub draft: bool,
    /// The profile's imported look put something in `settings` ([`crate::Plan::profile_look_applied`]).
    pub profile_look_applied: bool,
}

impl FinishParams {
    /// The weights of Highlights and Shadows that follow the frame's tones, worked out once for all pixels.
    fn range_curves(&self) -> crate::hs_range::RangeCurves {
        crate::hs_range::RangeCurves { highlights: self.hs_range.as_ref().map(|r| r.highlight_curve()), shadows: self.shadow_range() }
    }

    /// Where global Shadows acts in this render, on the tones Highlights left; `None`: it is off or keeps its fixed weight.
    pub fn shadow_range(&self) -> Option<crate::hs_range::ShadowRange> {
        let range = self.hs_range.as_ref().filter(|_| self.sh != 0.0)?;
        Some(crate::hs_range::ShadowRange::of(range.light.as_ref()?).after(&range.photo_highlight_curve(), self.hl))
    }

    /// What global Shadows adds to the base layer in row `y` before it reads its tone there
    /// ([`crate::hs_range::FrameLight::mean`]); empty when it keeps its fixed weight.
    fn shadow_mean(&self, range: &crate::hs_range::RangeCurves, y: usize) -> Vec<f32> {
        let [x, top, full_w, full_h] = self.view.map(f64::from);
        let view = crate::geometry::ViewWindow { x, y: top + y as f64, full_w, full_h };
        range.shadows.as_ref().map_or_else(Vec::new, |s| crate::local::context_window(&s.mean, view, self.w, 1).data)
    }

    /// Parameters for a `w × h` render into `space`; `ev`/`air_pre` as in [`crate::Prepared`].
    pub fn new(input: FinishParamsInput<'_>) -> FinishParams {
        let FinishParamsInput { settings: s, frame, info, image_size: (w, h), px_per_long, air_pre, hs_range, space, draft, profile_look_applied } =
            input;
        let effects = s.section_enabled("effects");
        let (clar, tex, dehaze) = if effects {
            ((s.effects.clarity / 100.0) as f32, texture_slider(s.effects.texture, s.process.process()), (s.effects.dehaze / 100.0) as f32)
        } else {
            (0.0, 0.0, 0.0)
        };
        let ev = s.light.exposure as f32;
        let gain = 2f32.powf(ev);
        // A degenerate frame (zero-width crop, zero scale) has no finite grain mapping: skip grain (CPU and GPU).
        let out_to_norm = frame.out_to_norm(w, h);
        let finite_frame = px_per_long.is_finite()
            && px_per_long > 0.0
            && frame.ow.is_finite()
            && frame.oh.is_finite()
            && frame.ow.max(frame.oh) > 0.0
            && out_to_norm.0.iter().all(|v| v.is_finite());
        // Local grain is not gated by the Effects eye (it belongs to the mask); size, roughness and seed are global.
        let grain_local = finite_frame && s.masks.iter().any(|m| m.visible && !m.components.is_empty() && m.adjust.grain > 0.0);
        let grain_base = if effects { (s.grain.amount / 100.0).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let grain = if grain_local {
            GrainModel::with_amount(s, 100.0, px_per_long, draft)
        } else if effects && finite_frame {
            GrainModel::new(s, px_per_long, draft)
        } else {
            None
        };
        let calibration = s.section_enabled("calibration");
        let peak = s.hdr.peak();
        let expo_knee = exposure_knee(s, info);
        let l = &s.light;
        let lr = crate::proraw::active(s, info);
        let lr_hs = lr.and_then(|_| crate::proraw::LrHs::new(l.highlights, l.shadows));
        let proraw = lr.map(|t| crate::proraw::ProRawMap::new(t, l.exposure, l.contrast, l.whites, l.blacks, lr_hs.is_some(), peak));
        let look = if s.process.process() >= Process::V18 && proraw.is_none() && l.whites != 0.0 && crate::looks::is_look_profile(&s.profile.id) {
            // V18's curve stage applies Whites to both sides of the profile amount blend.
            let mut look_settings = s.clone();
            look_settings.light.whites = 0.0;
            crate::looks::LookParams::new(&look_settings, info)
        } else {
            crate::looks::LookParams::new(s, info)
        };
        let tone = base_tone(s, info, peak);
        // (from the job's snapshot of the imported profiles, never a later lookup)
        let cube = info.profiles.lut(&s.profile.id).map(|l| (l, (s.profile.amount / 100.0).clamp(0.0, 2.0) as f32));
        let table = if cube.is_some() { None } else { table_at(s, info) };
        let to_out = space.from_working();
        // from V23; `base_tone` takes the camera curve exactly when the source is a raw with one
        let profile_rgb = s.process.process() >= Process::V23 && info.raw && info.camera_tone.is_some() && info.camera_tone_rgb;
        let rgb_tone = profile_rgb || crate::default_tone::for_source(s, info).is_some();
        let vibrance = crate::vibrance_stage::VibranceStage::new(s, info, look.is_some());
        let mut ops = ColorOps::new(s);
        if vibrance.is_some() {
            ops.ops.vibrance = 0.0;
        }
        let vig = if effects {
            vignette(s).map(|v| {
                // Preserve HDR headroom when the snapshot includes an SDR-only profile that
                // contributes to this render, including the profile Amount and any curve override.
                let keep_headroom = peak > 1.0
                    && info.profiles.get(&s.profile.id).is_some_and(|p| p.sdr_only && p.applied_to(profile_look_applied, s.profile.amount));
                Vig { keep_headroom, ..v }
            })
        } else {
            None
        };
        let (vig_aff, vig_size) = vig_frame(frame, s, (w, h), vig.as_ref());
        FinishParams {
            blend_mask_colours: s.process.process() >= Process::V48,
            keep_saturation: s.process.process() >= Process::V52 && proraw.is_none(),
            peak,
            chroma_bound: (s.process.process() >= Process::V28 && !rgb_tone && tone.chroma_lut().iter().any(|&k| k != 1.0))
                .then(|| ChromaBound::new(&tone)),
            // the channel mixer and the calibration primaries, composed (each only when its section is on)
            calib: crate::colorops::scene_colour_matrix(s),
            shadow_tint: if calibration { (s.calibration.shadows_tint / 100.0) as f32 } else { 0.0 },
            tone,
            rgb_tone,
            rolloff: rolls_off(s, info, peak),
            vibrance,
            light: crate::light_v3::LightOps::new(s, info),
            cube,
            table,
            baked: std::sync::OnceLock::new(),
            look,
            deferred: info.camera_rgb.clone().filter(|c| c.deferred),
            rebalance: info.camera_rgb.as_ref().and_then(|_| crate::looks::Rebalance::new(s, info)),
            ops,
            curves: if s.process.process() < Process::V18 { curve_luts(&s.curve) } else { None },
            mixer_stage: crate::mixer_stage::MixerStage::new(s),
            mixer_before_curves: s.process.process() >= Process::V22,
            sample_at_curve_stage: false,
            curve_stage: curve_stage_for(s, proraw.is_some()),
            refine_sat: (s.curve.refine_saturation / 100.0).clamp(0.0, 1.0) as f32,
            mask_mixers: if crate::is_bw(s) {
                Vec::new()
            } else {
                crate::masks::evaluated(&s.masks, frame, w, h)
                    .enumerate()
                    .filter(|(_, m)| m.adjust.amount > 0.0 && m.section_enabled("mixer"))
                    .filter_map(|(index, m)| MaskMixer::new(&m.mixer, s.process.process()).map(|mixer| (index, mixer)))
                    .collect()
            },
            mask_points: if crate::is_bw(s) {
                Vec::new()
            } else {
                s.masks
                    .iter()
                    .filter(|m| m.visible && !m.components.is_empty())
                    .map(|m| (m.id, crate::colorops::mask_point_ks(&m.point_colors)))
                    .filter(|(_, k)| !k.is_empty())
                    .collect()
            },
            mask_grades: crate::masks::evaluated(&s.masks, frame, w, h)
                .map(|m| {
                    if m.adjust.amount > 0.0 && m.section_enabled("grading") {
                        crate::grading_stage::GradingStage::for_grade(&m.grading)
                    } else {
                        None
                    }
                })
                .collect(),
            vig,
            to_out,
            out_luma: space.luma(),
            out_trc: space.trc(),
            proof: None,
            hl: if proraw.is_some() { 0.0 } else { (s.light.highlights / 100.0) as f32 },
            sh: if proraw.is_some() { 0.0 } else { tone_slider(s.light.shadows, SHADOWS_EASE, s.process.process()) },
            hs_range: hs_range.filter(|_| crate::hs_range::wanted(s)).map(|r| r.shifted(ev)),
            proraw,
            lr_hs,
            clar,
            tex,
            dehaze,
            sharpen: (s.detail.sharpen_amount / 150.0) as f32,
            sharpen_mask: (s.detail.sharpen_masking / 100.0) as f32,
            pixel_sharpen: crate::local::pixel_sharpen(s),
            sharpen_limit: sharpen_limit(s.detail.sharpen_detail),
            sharpen_gain: crate::local::sharpen_gain(crate::local::sharpen_sigma_raw(
                s,
                px_per_long,
                info.native_long.unwrap_or(0).max(frame.ow.max(frame.oh) as usize).max(1) as f64,
            )),
            air: air_pre * gain,
            air_pre,
            gain,
            expo_knee,
            ev,
            grain,
            grain_local,
            grain_base,
            out_to_norm,
            ow: frame.ow,
            oh: frame.oh,
            w,
            h,
            px_per_long,
            vig_aff,
            vig_size,
            view: frame.view.map_or([0.0, 0.0, w as f32, h as f32], |v| [v.x as f32, v.y as f32, v.full_w as f32, v.full_h as f32]),
        }
    }

    /// Grade at the given position in the evaluated masks.
    pub fn mask_grade(&self, index: usize) -> Option<&crate::grading_stage::GradingStage> {
        self.mask_grades.get(index).and_then(Option::as_ref)
    }

    /// Render into a display's primaries (sRGB curve) instead of the output space, soft proof
    /// included (see [`crate::DisplaySpace`]).
    pub fn for_display(&mut self, d: &crate::DisplaySpace, proof: Option<crate::Proof>) {
        self.to_out = d.from_working;
        self.out_luma = d.luma;
        self.out_trc = OutputTrc::Srgb;
        self.proof = proof.map(|pr| pr.params_display(d));
        // (the table is baked for the display when the render reads it)
        self.baked = std::sync::OnceLock::new();
    }

    /// The LUT the render applies, with its amount: the `.cube` profile's, as it is for sRGB output, in HDR and where
    /// the bake couldn't give it as sRGB does ([`Self::lut_continue_space`]) and else baked for `to_out`, with its Amount in it
    /// ([`crate::color_table::ColorTable::bake_cube`]), or the colour table's: its raw 3D LUT in its own encoding for
    /// an HDR extending table ([`Self::lut_extends`]), else baked for `to_out`
    /// ([`crate::color_table::ColorTable::bake`]). It is made on first use.
    pub fn lut(&self) -> Option<&(std::sync::Arc<crate::lut::Lut3d>, f32)> {
        if self.cube.is_some() && !self.cube_baked() {
            return self.cube.as_ref();
        }
        let make = || {
            if let Some((l, k)) = &self.cube {
                return crate::color_table::ColorTable::of_cube(l.clone(), self.keep_saturation).bake_cube(&self.to_out, *k);
            }
            let t = self.table.as_ref()?;
            if self.lut_extends() {
                // In HDR, apply an Extend table directly in its own space and encoding so
                // the excess above 1 (and below 0) is carried over in the table's curve.
                return t.table.lut().map(|l| (l, t.k as f32));
            }
            t.table.bake(&self.to_out, t.k, t.top(self.peak)).map(|l| (l, 1.0))
        };
        self.baked.get_or_init(make).as_ref()
    }
}

impl FinishParams {
    /// Whether `lut` is a colour table that clips to its space ([`crate::color_table::Gamut::Clip`]):
    /// in HDR its result stays as it is (within the table's space), where a `.cube` LUT or an
    /// extending table carries the part of the colour above SDR white over. A profile made for
    /// SDR only ([`crate::imported::Registration::sdr_only`]) never clips the headroom away: its
    /// table shapes the range up to SDR white and the part above is carried over.
    pub fn lut_clips(&self) -> bool {
        self.table.as_ref().is_some_and(|t| !t.sdr_only && t.table.gamut == crate::color_table::Gamut::Clip)
    }

    /// For a colour table that clips ([`Self::lut_clips`]): the matrices an HDR render holds a colour to the table's
    /// space with before the lookup ([`crate::color_table::ClipSpace::hold`]); `None` for any other LUT.
    pub fn lut_clip_space(&self) -> Option<crate::color_table::ClipSpace> {
        self.table.as_ref().filter(|_| self.lut_clips()).map(|t| t.table.clip_space(&self.to_out))
    }

    /// Whether `lut` is an extending colour table applied directly in its own space and encoding
    /// (an HDR render with a profile that isn't SDR-only: [`crate::color_table::Gamut::Extend`]).
    /// In SDR, or for an SDR-only profile (whose headroom above SDR white is carried over in the
    /// output encoding), the table is baked into the output encoding instead.
    pub fn lut_extends(&self) -> bool {
        self.peak > 1.0 && self.table.as_ref().is_some_and(|t| !t.sdr_only && t.table.gamut == crate::color_table::Gamut::Extend)
    }

    /// For an extending colour table in HDR ([`Self::lut_extends`]): the space matrices and
    /// transfer curve used to apply the table's raw 3D LUT directly in its own encoding;
    /// `None` for any other LUT.
    pub fn lut_extend_space(&self) -> Option<crate::color_table::ExtendSpace> {
        self.table
            .as_ref()
            .filter(|_| self.lut_extends())
            .map(|t| crate::color_table::ExtendSpace { space: t.table.clip_space(&self.to_out), transfer: t.table.transfer })
    }

    /// For a `.cube` LUT in a render whose output isn't sRGB and that doesn't bake it ([`Self::cube_baked`]: HDR, or
    /// where the bake couldn't give it as sRGB does): what applies it in sRGB, as an sRGB render has it; `None` for any other LUT.
    pub fn lut_continue_space(&self) -> Option<crate::color_table::ContinueSpace> {
        let apart = self.cube.is_some() && self.to_out != OutputSpace::Srgb.from_working() && !self.cube_baked();
        apart.then(|| crate::color_table::ContinueSpace::new(&self.to_out, self.peak, self.keep_saturation))
    }

    /// Whether the `.cube` LUT is baked for `to_out` ([`crate::color_table::ColorTable::bake_cube`]): an SDR render
    /// to a space other than sRGB, with a LUT and Amount the bake can give as sRGB does
    /// ([`crate::color_table::cube_is_baked`]). Else it is looked up as it is, in sRGB.
    fn cube_baked(&self) -> bool {
        let srgb = self.to_out == OutputSpace::Srgb.from_working();
        self.cube.as_ref().is_some_and(|(l, k)| self.peak <= 1.0 && !srgb && crate::color_table::cube_is_baked(l, *k))
    }
}

/// A profile's colour table as a render applies it.
pub struct TableAt {
    pub table: std::sync::Arc<crate::color_table::ColorTable>,
    /// The Amount it is baked at.
    pub k: f64,
    /// Its profile is made for SDR only (see [`FinishParams::lut_clips`]).
    pub sdr_only: bool,
}

impl TableAt {
    /// The brightest linear output its bake covers in a render whose peak is `peak`
    /// ([`crate::color_table::ColorTable::bake`]): the peak, so a table that clips keeps the
    /// headroom of colours inside its space; SDR white for a profile made for SDR only (its table
    /// sees SDR values and the part above is carried over).
    pub fn top(&self, peak: f32) -> f32 {
        if self.sdr_only { 1.0 } else { peak }
    }
}

/// The colour table of `s`'s profile (from `info`'s snapshot of the imported profiles) and the
/// Amount it applies at (`None` at an Amount of 0).
fn table_at(s: &DevelopSettings, info: &SourceInfo) -> Option<TableAt> {
    let p = info.profiles.get(&s.profile.id)?;
    let t = p.table.clone()?;
    let k = t.amount_fraction(s.profile.amount);
    (k > 0.0).then_some(TableAt { table: t, k, sdr_only: p.sdr_only })
}

/// How much a full global Shadows (−100 or +100) eases off from V6's strength under V13: it acts at
/// `1 / (1 + SHADOWS_EASE)` of it.
pub const SHADOWS_EASE: f64 = 1.33;

/// A global Shadows slider (−100..100) as the strength the local tone operator takes (−1..1), with `ease` =
/// [`SHADOWS_EASE`].
///
/// Up to V10, and again from V22, the strength is the slider's, linearly. V13 to V19 ease it off as the amount grows,
/// `a / (1 + ease·|a|)`
/// for `a` = slider / 100: slope 1 at 0, so small amounts change least (Shadows +10 acts at 0.88 of V6's), and
/// `1 / (1 + ease)` of V6's at ±100.
/// Fitted to 56 Lightroom exports of real portrait edits (Canon raws, Shadows +40 to +100): V6 left their darkest
/// tones about 6 L* above the exports; the amounts that cancel that are about 0.6 of V6's at +52 and 0.43 at +100.
/// Global Highlights stays linear in every process: on the same edits V6 renders their brightest tones about 5 L*
/// too dark, but Lightroom's response to Highlights alone is close to linear and depends on the frame's content
/// (single-slider exports, #3923), which a fixed easing would not follow. Masks keep their linear amounts.
/// V22 renders on Lightroom's measured base curve ([`crate::default_tone`]) and curve stage, which already darken
/// those tones; easing on top of them left Shadows +50 and +100 too weak on held-out Panasonic S9 photos (tone error
/// 4.75 against Camera Raw, 3.27 linear; `docs/hs-range.md`).
pub fn tone_slider(value: f64, ease: f64, process: lightcraft_develop::Process) -> f32 {
    if process < lightcraft_develop::Process::V13 || process >= lightcraft_develop::Process::V22 {
        return (value / 100.0) as f32;
    }
    let a = (value / 100.0).clamp(-1.0, 1.0);
    if !a.is_finite() {
        return 0.0;
    }
    (a / (1.0 + ease * a.abs())) as f32
}

/// How much of V6's strength a global negative Texture keeps under V13.
pub const NEGATIVE_TEXTURE_V13: f64 = 0.67;

/// The global Texture slider (−100..100) as the strength of the texture band (−1..1).
///
/// From V13 a negative amount smooths at [`NEGATIVE_TEXTURE_V13`] of V6's strength: at Texture −27, V6 left the
/// 1–8 px detail of four full-size Lightroom exports of real Canon EOS R6 edits at 0.87–0.94 of the exports' and
/// 0.67 of the amount brings it to 0.94–1.02. Positive amounts, masks and V1 to V10 are unchanged.
pub fn texture_slider(value: f64, process: lightcraft_develop::Process) -> f32 {
    let t = value / 100.0;
    if process >= lightcraft_develop::Process::V13 && t < 0.0 { (t * NEGATIVE_TEXTURE_V13) as f32 } else { t as f32 }
}

/// The display-linear level up to which process V22's Exposure brightens a display-referred source (a JPEG, PNG,
/// TIFF) by the plain gain: about 73 % in sRGB, so shadows and midtones move by the full amount.
pub const EXPOSURE_KNEE: f32 = 0.5;

/// [`FinishParams::expo_knee`] for a render of `s`.
pub(crate) fn exposure_knee(s: &DevelopSettings, info: &SourceInfo) -> f32 {
    if s.process.process() >= Process::V22 && !info.raw && s.hdr.peak() <= 1.0 { EXPOSURE_KNEE } else { 0.0 }
}

/// A pixel brightened or darkened by Exposure's `gain`: `c · gain`, unless `knee` is on (> 0, [`FinishParams::expo_knee`])
/// and the pixel's largest channel passes it after the gain.
///
/// A plain gain clips everything the gain lifts past white: at +1 EV every tone above 50 % (73 % in sRGB) of a
/// JPEG turns flat white (issue #4586). Here the channel maximum `y = m·gain` follows the gain up to `knee` and then
/// an extended Reinhard shoulder, `knee + (1 − knee)·z·(1 + z / z_w²) / (1 + z)` for `z = (y − knee) / (1 − knee)` and
/// `z_w = (gain − knee) / (1 − knee)`: slope 1 at the knee (no kink), the source's white (`m = 1`) on white, every
/// brighter tone still brighter and spread over the highlights (no flat white), and the identity as the gain
/// approaches 1. A pixel already above white (a channel a warm white balance lifted past 1) keeps that excess and sees
/// it grow with the gain, `1 + (m − 1)·gain`, as a plain Exposure's would: its order is kept (a local darkening
/// after it brings the tones back apart), and raising Exposure never darkens a pixel. A tiny gain renders like
/// none. The pixel is scaled by `f / m`, keeping its hue and saturation.
pub fn expose(c: [f32; 3], gain: f32, knee: f32) -> [f32; 3] {
    compress_exposed(c.map(|v| v * gain), gain, knee)
}

/// [`expose`]'s compression towards white of a pixel `c` already multiplied by the plain `gain`.
pub fn compress_exposed(c: [f32; 3], gain: f32, knee: f32) -> [f32; 3] {
    let scale = exposure_scale(c, gain, knee);
    c.map(|v| v * scale)
}

/// The factor [`compress_exposed`] scales a pixel `c` (already multiplied by the plain `gain`) by; 1 when off.
///
/// The scene stage reads it off the pixel right after the plain gain and applies it after Dehaze, which divides out
/// an airlight scaled by the plain gain ([`FinishParams::air`]): Dehaze on a compressed pixel would take the gap
/// between the two for veil and darken the image as Exposure rises. A negative Dehaze, which adds haze, comes after
/// it instead, towards the airlight compressed the same way, so it can't swap two tones it brings close. The factor comes from the source's level, so
/// the source's white lands on white without Dehaze, and with Dehaze when the airlight is white (`air_pre` 1).
/// Otherwise Dehaze lifts white above 1, to `(1 − air_pre·(1 − t)) / t` for a transmission `t`. Dehaze (whose result
/// grows with the gain) keeps raising Exposure from darkening a pixel.
pub fn exposure_scale(c: [f32; 3], gain: f32, knee: f32) -> f32 {
    let y = c[0].max(c[1]).max(c[2]);
    if knee <= 0.0 || gain <= 1.0 || y <= knee {
        return 1.0;
    }
    let m = y / gain;
    let f = if m >= 1.0 {
        // (the shoulder puts white on white whatever the gain, so what is past it only grows)
        1.0 + (m - 1.0) * gain
    } else {
        let zw = (gain - knee) / (1.0 - knee);
        let z = (y - knee) / (1.0 - knee);
        knee + (1.0 - knee) * z * (1.0 + z / (zw * zw)) / (1.0 + z)
    };
    f / y
}

/// The base tone map (scene → display luminance, with Contrast, Whites and Blacks) of `s`'s
/// rendering process. This is where a new tone model branches: a retuned default tone curve (issue
/// #146) is a new [`Process`] with its own arm here, and V1's arm stays as it is, so photos edited
/// under V1 keep their look (`docs/process-versions.md`). CPU and GPU both take it from here.
/// From V4 the camera curve keeps V2 Whites; its Contrast and Blacks are the
/// calibrated operators that follow the tone map ([`crate::light_v3`], [`FinishParams::light`]). From V50 so is
/// Blacks below 0 on a rendered source, keeping hue; its Contrast stays in the tone map.
/// `peak` is the HDR render's peak relative to SDR white ([`lightcraft_develop::Hdr::peak`]); at 1.0 (SDR)
/// every arm is the SDR tone map. An HDR render keeps the camera's look through the midtones and
/// lifts its highlights past white ([`ToneMap::camera_hdr`]), so it matches the SDR render below them.
pub fn base_tone(s: &DevelopSettings, info: &SourceInfo, peak: f32) -> ToneMap {
    let l = &s.light;
    match s.process.process() {
        // V2 changes the Highlights/Shadows base (`local::tone_base`), not the tone map
        Process::V1 | Process::V2 | Process::V3 => match info.camera_tone.as_ref().filter(|_| info.raw) {
            Some(curve) => ToneMap::camera_hdr(curve, l.contrast, l.whites, l.blacks, peak),
            None if info.raw => ToneMap::hdr(l.contrast, l.whites, l.blacks, peak),
            None => ToneMap::display_hdr(l.contrast, l.whites, l.blacks, peak),
        },
        // Keep V2 Whites in the camera curve; calibrated Contrast and Blacks follow it.
        Process::V4 => match info.camera_tone.as_ref().filter(|_| info.raw) {
            Some(curve) => ToneMap::camera_hdr(curve, 0.0, l.whites, 0.0, peak),
            None if info.raw => ToneMap::hdr(l.contrast, l.whites, l.blacks, peak),
            None => ToneMap::display_hdr(l.contrast, l.whites, l.blacks, peak),
        },
        // V4, with a raw's tone curve rolling off into white in stops: a camera curve past its last
        // knot, the generic curve from half a stop below its white point instead of clipping (issue #1632)
        Process::V5
        | Process::V6
        | Process::V7
        | Process::V8
        | Process::V10
        | Process::V13
        | Process::V14
        | Process::V15
        | Process::V16
        | Process::V17 => match info.camera_tone.as_ref().filter(|_| info.raw) {
            Some(curve) => ToneMap::camera_rolloff_hdr(curve, 0.0, l.whites, 0.0, peak),
            None if info.raw => ToneMap::rolloff_hdr(l.contrast, l.whites, l.blacks, peak),
            None => ToneMap::display_hdr(l.contrast, l.whites, l.blacks, peak),
        },
        // V17, with Whites moved out of the tone map: the curve stage applies Whites (`crate::curve_stage`). A raw
        // whose profile has no tone curve gets the fitted default curve (`crate::default_tone`) instead of its own.
        // V31 (issue #1371): global Blacks on a generic raw leaves the tone map for the even operator that follows it
        // (`crate::light_v3::even_blacks`), as on a camera or default curve.
        // V50 (issue #7268): global Blacks below 0 on a rendered source leaves it for V4's calibrated operator that
        // follows it, keeping hue (`crate::light_v3::rendered_blacks`).
        Process::V18
        | Process::V19
        | Process::V22
        | Process::V23
        | Process::V24
        | Process::V26
        | Process::V28
        | Process::V30
        | Process::V31
        | Process::V37
        | Process::V41
        | Process::V48
        | Process::V49
        | Process::V50
        | Process::V52
        | Process::V53
        | Process::V58 => match crate::default_tone::for_source(s, info).or(info.camera_tone.filter(|_| info.raw)) {
            Some(curve) => ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, peak),
            None if crate::light_v3::even_blacks(s, info) => ToneMap::rolloff_hdr(l.contrast, 0.0, 0.0, peak),
            None if info.raw => ToneMap::rolloff_hdr(l.contrast, 0.0, l.blacks, peak),
            None => {
                let blacks = if crate::light_v3::rendered_blacks(s, info) { 0.0 } else { l.blacks };
                ToneMap::display_hdr(l.contrast, 0.0, blacks, if rolls_off(s, info, peak) { OPEN_PEAK } else { peak })
            }
        },
    }
}

/// Where a converted negative's roll-off into white starts, as a fraction of white (about 95 % in sRGB).
pub const ROLLOFF_KNEE: f32 = 0.88;

/// The peak of a tone table that does not clip at white: far past what a conversion keeps, so the table's own shoulder
/// below its peak changes nothing there.
const OPEN_PEAK: f32 = 4096.0;

/// Whether a render of `s` ends in [`roll_off`]: a photo converted with its tones above white
/// ([`crate::negative::carried`]), whose tone map would clip them at white. A raw's tone curve has a roll-off of its
/// own, and an HDR render keeps them up to its peak.
fn rolls_off(s: &DevelopSettings, info: &SourceInfo, peak: f32) -> bool {
    peak <= 1.0 && !info.raw && crate::negative::carried(s)
}

/// The end of a converted negative's tone map: a colour `d` that the tone map left unclipped, brought under white. Up
/// to [`ROLLOFF_KNEE`] it is unchanged; past it the largest channel approaches white and never reaches it, and the
/// others keep their ratio to it, so tones past white stay apart and keep their hue. The knee joins with slope 1.
#[inline]
fn roll_off(d: [f32; 3]) -> [f32; 3] {
    let top = d[0].max(d[1]).max(d[2]);
    if top <= ROLLOFF_KNEE {
        return d;
    }
    let (over, room) = (top - ROLLOFF_KNEE, 1.0 - ROLLOFF_KNEE);
    let k = (ROLLOFF_KNEE + room * over / (over + room)) / top;
    d.map(|v| v * k)
}

/// The curve stage of `s` ([`crate::curve_stage`]). Apple ProRAW's chain applies Whites itself (`crate::proraw`), so
/// on ProRAW (`proraw`) the stage keeps only the curves. The render and the curve editor's input sample
/// ([`crate::curve_input`]) both build it here, so Whites applies once in each.
pub(crate) fn curve_stage_for(s: &DevelopSettings, proraw: bool) -> Option<crate::curve_stage::CurveStage> {
    if proraw && s.light.whites != 0.0 {
        let mut no_whites = s.clone();
        no_whites.light.whites = 0.0;
        crate::curve_stage::CurveStage::new(&no_whites)
    } else {
        crate::curve_stage::CurveStage::new(s)
    }
}

/// Finish the prepared pipeline stages into an 8-bit RGBA image in `space` (or `display`).
pub(crate) fn finish(p: &Prepared, plan: &crate::Plan<'_>, info: &SourceInfo, req: &crate::RenderRequest) -> Rgba8 {
    let (s, frame) = (&*plan.settings, &plan.frame);
    let (space, display, proof) = (req.space, req.display.as_ref(), req.proof);
    let (w, h) = (p.img.width, p.img.height);
    let draft = req.quality == crate::Quality::Draft;
    let mut fp = FinishParams::new(FinishParamsInput {
        settings: s,
        frame,
        info,
        image_size: (w, h),
        px_per_long: p.px_per_long,
        air_pre: p.air,
        hs_range: p.hs_range.clone(),
        space,
        draft,
        profile_look_applied: plan.profile_look_applied,
    });
    fp.proof = proof.map(|pr| pr.params(space));
    if let Some(d) = display {
        fp.for_display(d, proof);
    }
    let trc = fp.out_trc;
    let data = if trc == OutputTrc::Srgb
        && fp.peak == 1.0
        && fp.curves.is_none()
        && fp.grain.is_none()
        && fp.lut().is_none()
        && fp.proof.is_none()
        && p.masks.is_empty()
        && fp.light.is_none()
        && fp.ops.is_identity()
        && fp.vig.is_none()
        && fp.proraw.is_none()
        && fp.look.is_none()
        && fp.deferred.is_none()
    {
        finish_sdr_rows(p, &fp)
    } else {
        finish_with(p, &fp, false, Stop::Output, |x, y, e| {
            let d = bayer_dither_offset(x, y);
            match trc {
                OutputTrc::Srgb => [enc(e[0], d), enc(e[1], d), enc(e[2], d), 255],
                t => {
                    let c = e.map(|v| enc(t.encode(lightcraft_color::transfer::srgb_to_linear(v.clamp(0.0, 1.0))), d));
                    [c[0], c[1], c[2], 255]
                }
            }
        })
    };
    Rgba8 { width: w, height: h, data }
}

/// [`finish`] into 16-bit display-encoded or 32-bit float linear samples (output primaries).
pub(crate) fn finish_deep(p: &Prepared, plan: &crate::Plan<'_>, info: &SourceInfo, req: &crate::RenderRequest) -> DeepImage {
    let (s, frame) = (&*plan.settings, &plan.frame);
    use lightcraft_color::transfer::srgb_to_linear;
    let (space, depth, proof) = (req.space, req.depth, req.proof);
    let (w, h) = (p.img.width, p.img.height);
    let draft = req.quality == crate::Quality::Draft;
    let mut fp = FinishParams::new(FinishParamsInput {
        settings: s,
        frame,
        info,
        image_size: (w, h),
        px_per_long: p.px_per_long,
        air_pre: p.air,
        hs_range: p.hs_range.clone(),
        space,
        draft,
        profile_look_applied: plan.profile_look_applied,
    });
    fp.proof = proof.map(|pr| pr.params(space));
    let trc = fp.out_trc;
    let samples = match depth {
        OutputDepth::F32Linear => {
            let v = finish_with(p, &fp, true, Stop::Output, |_x, _y, e| e.map(|v| srgb_to_linear(v.clamp(0.0, 1.0))));
            DeepSamples::F32(v.into_flattened())
        }
        OutputDepth::F32Hdr => {
            // the sRGB curve extended past 1 (it is unbounded), so values up to `peak` survive
            let peak = fp.peak;
            let v = finish_with(p, &fp, true, Stop::Output, |_x, _y, e| e.map(|v| srgb_to_linear(v.max(0.0)).clamp(0.0, peak)));
            DeepSamples::F32(v.into_flattened())
        }
        _ => {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
            let v = finish_with(p, &fp, true, Stop::Output, |_x, _y, e| match trc {
                OutputTrc::Srgb => e.map(q),
                t => e.map(|v| q(t.encode(srgb_to_linear(v.clamp(0.0, 1.0))))),
            });
            DeepSamples::U16(v.into_flattened())
        }
    };
    DeepImage { width: w, height: h, space, samples }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Stop {
    Output,
    Curve,
    Color(crate::colorops::ColorInput),
    /// The colour entering Color Grading, after the photo's other colour tools.
    Grading,
}

/// What a colour probe ([`Stop::Color`] or [`Stop::Grading`]) reads at the photo's colour tools, for the colour `d` that enters them; `None` for
/// a render, and for a mask's Point Color, read further down.
fn color_probe(stop: Stop, ops: &ColorOps, d: [f32; 3], l_sat: f32, l_hue: f32) -> Option<[f32; 3]> {
    use crate::colorops::ColorInput;
    let input = match stop {
        Stop::Color(input) => input,
        Stop::Grading => return Some(ops.apply(d, l_sat, l_hue)),
        Stop::Output | Stop::Curve => return None,
    };
    match input {
        ColorInput::Mixer => Some(d),
        ColorInput::Point => Some(ops.apply(d, 0.0, 0.0)),
        // The B&W probe needs the band angle even at zero chroma.
        ColorInput::Bw => Some(ops.bw_input(d, l_sat, l_hue)),
        ColorInput::MaskPoint => None,
    }
}

/// The per-pixel stage: every output pixel's colour in the output primaries, encoded with the sRGB
/// curve (tone curves and grain applied; not clamped), handed to `store` for the final encoding.
/// `exact`: encode with the exact sRGB curve instead of the (8/10-bit accurate) table.
pub(crate) fn finish_with<T: Copy + Default + Send>(
    p: &Prepared,
    fp: &FinishParams,
    exact: bool,
    stop: Stop,
    store: impl Fn(usize, usize, [f32; 3]) -> T + Sync + Send,
) -> Vec<T> {
    if p.masks.is_empty() && fp.grain.is_none() && fp.light.is_none() && fp.ops.is_identity() {
        finish_pixels::<true, _>(p, fp, exact, stop, store)
    } else {
        finish_pixels::<false, _>(p, fp, exact, stop, store)
    }
}

// Resolve the common global-only case once. The same arithmetic runs for every
// enabled adjustment, with zero local terms visible to the optimizer.
fn finish_pixels<const GLOBAL_ONLY: bool, T: Copy + Default + Send>(
    p: &Prepared,
    fp: &FinishParams,
    exact: bool,
    stop: Stop,
    store: impl Fn(usize, usize, [f32; 3]) -> T + Sync + Send,
) -> Vec<T> {
    let (w, h) = (p.img.width, p.img.height);
    // (only a render to the output applies the LUT: curve samples and colour probes stop before it, so they never
    // decode or bake a profile's colour table they don't use)
    let p_lut = if stop == Stop::Output { fp.lut().cloned() } else { None };
    let lut_clip = fp.lut_clip_space();
    let lut_extend = fp.lut_extend_space();
    let lut_continue = fp.lut_continue_space();
    let lut_knees = p_lut.as_ref().map_or((0, 0), |(l, _)| {
        let (k0, k1) = crate::color_table::hdr_knees(l.size, &l.domain_min, &l.domain_max);
        (k0 as u32, k1 as u32)
    });
    let FinishParams { light, curves, vig, to_out, out_luma, grain_local, grain_base, .. } = fp;
    let terms: Vec<[f32; MASK_TERMS]> = p.masks.iter().map(|m| mask_terms(&m.adjust)).collect();
    let local_curves: Vec<_> = p.masks.iter().filter_map(|m| Some((m, m.curve.as_ref()?))).collect();
    // each evaluated mask's own Point Color samples (empty slice: none), in mask order; no list at all for a photo
    // without any, which then costs the per-pixel stage nothing
    let mut mask_points: Vec<&[PointK]> =
        p.masks.iter().map(|m| fp.mask_points.iter().find(|(id, _)| *id == m.id).map_or(&[][..], |(_, k)| k.as_slice())).collect();
    if mask_points.iter().all(|k| k.is_empty()) {
        mask_points.clear();
    }
    let mask_grades: Vec<_> = p.masks.iter().enumerate().filter_map(|(i, m)| fp.mask_grade(i).map(|g| (m, g))).collect();
    // Dithering uses the output origin, even when the vignette follows the crop.
    let [vx, vy, _, _] = fp.view;
    let haze = p.haze.as_deref().and_then(|map| crate::haze::Render::new(map, fp.gain, fp.expo_knee));
    let (vx_u, vy_u) = (vx.round() as usize, vy.round() as usize);
    let [va, vb, vc, vd, ve, vf] = fp.vig_aff;
    let [vw, vh] = fp.vig_size;

    let range_curves = fp.range_curves();
    let neutral_chroma = fp.tone.chroma_lut().iter().all(|&v| v == 1.0);
    let srgb = srgb_lut();
    let preview_light = if exact { None } else { light.as_ref().and_then(|lo| crate::light_v3::PreviewOps::new(lo, &|v| encode_srgb(srgb, v))) };
    let peak = fp.peak;
    let hdr = peak > 1.0;
    let to_pro = crate::light_v3::prophoto_matrices().0;
    let look = fp.look.as_ref().and_then(|l| crate::looks::LookRun::new(l, fp.gain, fp.rebalance));
    // a source decoded for a look: the starting colour is completed before any edit, where it is what renders (no look,
    // one whose camera colour can't be inverted, or the starting side of a look's amount)
    let starting = fp.deferred.as_deref().and_then(|c| crate::looks::Starting::new(c, fp.rebalance));
    let base_render = |(c, base)| match &fp.proraw {
        Some(map) => proraw_tone(map, fp.lr_hs.as_ref(), c, base),
        None => luminance_tone(fp, c, neutral_chroma),
    };
    let mut out = vec![T::default(); w * h];
    // For axis-aligned frames, compute each vignette column and row term once.
    let vig_fall = vig.as_ref().map(|v| VigFalloff::new(v, vw / vh));
    let vig_separable = vb == 0.0 && vc == 0.0;
    let vig_axes = vig_fall.as_ref().filter(|_| vig_separable);
    let vig_cols: Vec<f32> =
        vig_axes.map_or_else(Vec::new, |f| (0..w).map(|x| f.axis((va * (x as f32 + 0.5) + ve) / vw * 2.0 - 1.0, true)).collect());
    for_rows(&mut out, w, |y, row| {
        let vig_row = vig_axes.map_or(0.0, |f| f.axis((vd * (y as f32 + 0.5) + vf) / vh * 2.0 - 1.0, false));
        // the crystal grain of the whole row at once when its pixels are axis-aligned
        let crystal_row = if GLOBAL_ONLY { Vec::new() } else { crystal_row(fp, y, row.len()) };
        let shadow_mean = fp.shadow_mean(&range_curves, y);
        for (x, px) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let raw = p.img.data[i];
            let local = if GLOBAL_ONLY {
                PixelLocalTerms { values: [0.0; MASK_SUMS], tint: None }
            } else {
                pixel_local_terms(p, &terms, i, fp.blend_mask_colours)
            };
            let l_sat = local.values[11];
            let l_hue = local.values[12];
            // the scene-linear edits of a pixel, up to the tone map (`signed`: channels may lie below 0)
            let shared = SceneShared { range: &range_curves, haze: haze.as_ref() };
            let mean = shadow_mean.get(x).copied().unwrap_or(0.0);
            let scene = |raw: [f32; 3], signed: bool| scene_for_tone(p, fp, (i, mean), raw, &local, shared, signed);

            // A measured look replaces the tone map; its starting side uses the current process.
            let mut d = match (&look, &starting) {
                (Some(run), Some(start)) => run.apply(scene(raw, true).0, || base_render(scene(start.apply(raw), false))),
                (Some(run), None) => {
                    let c = scene(raw, false);
                    run.apply(c.0, || base_render(c))
                }
                (None, Some(start)) => base_render(scene(start.apply(raw), false)),
                (None, None) => base_render(scene(raw, false)),
            };

            // --- process V4: calibrated Contrast, Blacks (ProPhoto with the sRGB transfer)
            if !GLOBAL_ONLY {
                d = apply_light(d, light.as_ref(), preview_light.as_ref(), exact, srgb);
            }

            // --- the colour mixer's own input, ahead of V22's mixer stage and curves (a picker's sample; up to V19 the
            // colour stage, after the curves, applies the mixer and takes the sample)
            if stop == Stop::Color(crate::colorops::ColorInput::Mixer) && fp.mixer_before_curves {
                *px = store(vx_u + x, vy_u + y, d);
                continue;
            }

            // --- from process V22 the colour mixer, then V18's Whites and tone curves
            d = fp.mixer_stage.as_ref().map_or(d, |stage| stage.apply(d));
            d = fp.curve_stage.as_ref().map_or(d, |stage| if exact { stage.apply(d) } else { stage.apply_preview(d) });
            if stop == Stop::Curve && fp.sample_at_curve_stage {
                let pro = mul3(&to_pro, d);
                // (above SDR white stays above 1, beyond the curve's axes, as on the output path)
                *px = store(vx_u + x, vy_u + y, pro.map(|v| linear_to_srgb(v.max(0.0))));
                continue;
            }

            // --- colour
            // A colour probe uses the same resolved ops, truncated at its target.
            // The B&W mix and Color Grading follow the mask's saturation and hue.
            if let Some(value) = color_probe(stop, &fp.ops, d, l_sat, l_hue) {
                *px = store(vx_u + x, vy_u + y, value);
                continue;
            }
            if !GLOBAL_ONLY {
                d = fp.ops.apply(d, l_sat, l_hue);
            }
            if let Some(tint) = local.tint {
                let lab = lightcraft_color::perceptual::oklab_from_2020(d);
                d = lightcraft_color::perceptual::oklab_to_2020([lab[0], lab[1] + tint[0], lab[2] + tint[1]]);
            }

            d = apply_mask_mixers(d, &p.masks, &fp.mask_mixers, i);

            // the masks' own Point Color, in mask order, each weighted by its alpha
            d = apply_masks_points(d, &p.masks, &mask_points, i);
            if stop == Stop::Color(crate::colorops::ColorInput::MaskPoint) {
                *px = store(vx_u + x, vy_u + y, d);
                continue;
            }
            d = apply_mask_grades(d, &mask_grades, i);

            // --- vignette (display linear, post-crop)
            if let (Some(v), Some(f)) = (vig, &vig_fall) {
                let sum = if vig_separable {
                    vig_cols.get(x).copied().unwrap_or(0.0) + vig_row
                } else {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let u = (va * px + vc * py + ve) / vw * 2.0 - 1.0;
                    let vv = (vb * px + vd * py + vf) / vh * 2.0 - 1.0;
                    f.axis(u, true) + f.axis(vv, false)
                };
                d = apply_vignette(d, v, f.falloff(sum), hdr);
            }

            // --- gamut map to the output space (desaturate towards luminance until in range);
            // soft proofing maps into the proof space first and shows that in the output space
            let mut warn = None;
            let mut r = match &fp.proof {
                Some(pp) if pp.table.is_some() => {
                    let (q, dist) = pp.table.as_ref().map_or((d, 0.0), |t| t.sample(d));
                    if pp.dest_warning && dist > crate::output::PROOF_GAMUT_TOLERANCE {
                        warn = Some(crate::output::PROOF_DEST_WARNING);
                    }
                    mul3(to_out, q)
                }
                Some(pp) => {
                    let q0 = mul3(&pp.to_proof, d);
                    let (q, t) = gamut_to(fp.keep_saturation, q0, pp.luma, peak);
                    if pp.dest_warning && out_of_gamut(q0, t) {
                        warn = Some(crate::output::PROOF_DEST_WARNING);
                    }
                    mul3(&pp.proof_to_out, q)
                }
                None => mul3(to_out, d),
            };
            let (mapped, t) = gamut_to(fp.keep_saturation, r, *out_luma, peak);
            if fp.proof.as_ref().is_some_and(|pp| pp.display_warning) && warn.is_none() && out_of_gamut(r, t) {
                warn = Some(crate::output::PROOF_DISPLAY_WARNING);
            }
            r = mapped;
            // --- encode, curves, grain
            let mut e = if hdr {
                // HDR: the (unbounded) sRGB curve, so values above SDR white encode above 1
                r.map(|v| {
                    if v > 1.0 {
                        linear_to_srgb(v)
                    } else if exact {
                        linear_to_srgb(v.max(0.0))
                    } else {
                        encode_srgb(srgb, v)
                    }
                })
            } else if exact {
                r.map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))
            } else {
                r.map(|v| encode_srgb(srgb, v))
            };
            if let Some(l) = curves {
                let e0 = e;
                e = eval_curves(l, e, hdr);
                if fp.refine_sat < 1.0 {
                    e = refine_saturation(e0, e, fp.refine_sat);
                }
            }
            if stop == Stop::Curve {
                // A diagnostic supplies only the selected curve's predecessors. Do not include
                // grain, a LUT profile, proof warning colours or final output re-encoding.
                *px = store(vx_u + x, vy_u + y, e);
                continue;
            }
            // --- the masks' local Curves, in mask order, each weighted by its mask
            e = apply_local_curves(&local_curves, i, e, hdr);
            if !GLOBAL_ONLY {
                // 1 with the photo's own Amount; with local grain the per-pixel amount (the model is at 100)
                let grain_scale = if *grain_local { (*grain_base + local.values[17]).clamp(0.0, 1.0) } else { 1.0 };
                e = add_grain(fp, &crystal_row, (x, y), e, grain_scale, hdr);
            }
            let e = match &p_lut {
                Some((l, k)) if hdr => match (&lut_continue, &lut_extend) {
                    (Some(cube), _) => cube.apply(l, *k, e),
                    (None, Some(ext)) => ext.apply(l, *k, e),
                    (None, None) => lut_hdr(l, *k, e, lut_clip.as_ref(), lut_knees),
                },
                Some((l, k)) => match &lut_continue {
                    Some(cube) => cube.apply(l, *k, e),
                    None => {
                        let m = l.apply(e.map(|v| v.clamp(0.0, 1.0)));
                        [e[0] + (m[0] - e[0]) * k, e[1] + (m[1] - e[1]) * k, e[2] + (m[2] - e[2]) * k]
                    }
                },
                None => e,
            };
            *px = store(vx_u + x, vy_u + y, warn.unwrap_or(e));
        }
    });
    out
}

/// LUT `l` at `k` on an HDR render's encoded colour `e` (above 1: above SDR white). A `.cube` LUT (for sRGB output)
/// or a table that extends its space sees SDR values and the part above SDR white is carried
/// over. A colour table that clips to its space (`clip`: the matrices to and from its space) gives all there is: its
/// bake covers its own space past SDR white and below 0 ([`crate::color_table::ColorTable::domain`],
/// [`crate::color_table::ColorTable::domain_below`]), so the colour is held to that space
/// ([`crate::color_table::ClipSpace::hold`]: never to the output's 0–1, nor to the bake's domain channel by channel,
/// first) and the table clips only what its space can't hold.
///
/// `knees` are where the bake's grid reaches 0 and SDR white ([`crate::color_table::hdr_knees`] of `l`, worked out
/// once per render).
pub(crate) fn lut_hdr(l: &crate::lut::Lut3d, k: f32, e: [f32; 3], clip: Option<&crate::color_table::ClipSpace>, knees: (u32, u32)) -> [f32; 3] {
    let clips = clip.is_some();
    let c: [f32; 3] = match clip {
        // (held to the table's space, which lies within the bake's domain; the domain still bounds a colour brighter
        // than the render's peak)
        Some(space) => {
            let h = space.hold(e);
            std::array::from_fn(|i| h[i].clamp(l.domain_min[i], l.domain_max[i].max(l.domain_min[i])))
        }
        None => e.map(|v| v.clamp(0.0, 1.0)),
    };
    // (a bake past SDR white has the SDR bake's grid up to it and a coarser one above: the colour is placed on it)
    let at = if clips && crate::color_table::hdr_grid(&l.domain_min, &l.domain_max) {
        std::array::from_fn(|i| crate::color_table::hdr_axis(c[i], l.size as u32, knees, l.domain_min[i], l.domain_max[i]))
    } else {
        c
    };
    let m = l.apply(at);
    let base = if clips { c } else { e };
    [base[0] + (m[0] - c[0]) * k, base[1] + (m[1] - c[1]) * k, base[2] + (m[2] - c[2]) * k]
}

#[inline]
fn apply_vignette(mut d: [f32; 3], v: &Vig, t: f32, hdr: bool) -> [f32; 3] {
    if t > 0.0 {
        let lum = luminance_2020(d).clamp(0.0, 1.0);
        let flat_paint = v.paint_flat && v.style == VignetteStyle::PaintOverlay;
        if v.amount < 0.0 {
            // darkening picks `c * scale + base`; the flat paint settles on its own level instead of scaling towards zero
            let (scale, base) = if flat_paint {
                let k = (-v.amount) * t;
                (1.0 - k, PAINT_LEVEL * k)
            } else {
                let mut f = 1.0 + v.amount * t;
                if v.style == VignetteStyle::HighlightPriority {
                    f += (1.0 - f) * v.highlights * smooth(0.4, 1.0, lum);
                }
                (f, 0.0)
            };
            d = d.map(|c| {
                // with the headroom kept, the part up to SDR white darkens and the excess above it stays
                let (part, excess) = split_headroom(c, v.keep_headroom);
                part * scale + base + excess
            });
        } else if flat_paint {
            let k = v.amount * t;
            let flat = 1.0 - PAINT_LEVEL;
            // never pulls a pixel down, so anything brighter than the paint (HDR highlights included)
            // is left alone
            d = d.map(|c| c + (flat - c).max(0.0) * k);
        } else if hdr {
            // lighten towards SDR white; never pull HDR highlights down to it
            d = d.map(|c| c + (1.0 - c).max(0.0) * v.amount * t * 0.85);
        } else {
            d = d.map(|c| c + (1.0 - c) * v.amount * t * 0.85);
        }
    }
    d
}

#[inline]
fn apply_light(
    color: [f32; 3],
    light: Option<&crate::light_v3::LightOps>,
    preview: Option<&crate::light_v3::PreviewOps>,
    exact: bool,
    srgb: &[f32; SRGB_LUT_N + 1],
) -> [f32; 3] {
    if let Some(lo) = preview {
        lo.apply(color)
    } else if let Some(lo) = light {
        if exact { lo.apply(color, &linear_to_srgb) } else { lo.apply(color, &|v| encode_srgb(srgb, v)) }
    } else {
        color
    }
}

/// What the scene stage of every pixel of a render shares: Highlights' and Shadows' range curves and the Dehaze model.
#[derive(Clone, Copy)]
struct SceneShared<'a> {
    range: &'a crate::hs_range::RangeCurves,
    haze: Option<&'a crate::haze::Render<'a>>,
}

/// The scene colour of pixel `i` after its local tone, and its base layer; `mean` from [`FinishParams::shadow_mean`].
#[inline]
fn scene_for_tone(
    p: &Prepared,
    fp: &FinishParams,
    (i, mean): (usize, f32),
    raw: [f32; 3],
    local: &PixelLocalTerms,
    shared: SceneShared<'_>,
    signed: bool,
) -> ([f32; 3], f32) {
    let SceneShared { range, haze } = shared;
    let l_pre = p.log_l.data[i];
    let l0 = l_pre + fp.ev;
    let (mut c, l1) = adjust_scene_pixel(p, fp, i, raw, local, haze, signed);

    // --- local tone in log luminance
    let shift = l1 - l0;
    let base = p.base.data[i] + fp.ev + shift;
    // Of a source decoded for a look, Shadows reads the starting colour. What the edits add to its tone is read off this
    // pixel: off its mean while its channels are signed, since a saturated blue may have no luminance then.
    let shadows = mean
        + p.starting_base.as_ref().map_or(base, |starting| {
            let level = if signed { log_mean } else { log_lum };
            starting.data[i] + fp.ev + level(c) - level(raw.map(|v| v * fp.gain))
        });
    let delta = local_tone_delta(p, fp, i, &ToneLevels { base, shadows, own: l1 }, local, range);
    if delta != 0.0 {
        let g = delta.exp2();
        c = c.map(|v| v * g);
    }

    // --- calibration (scene linear, before the tone map)
    if fp.calib.is_some() || fp.shadow_tint != 0.0 {
        let mut matrix = fp.calib.as_ref();
        if signed {
            // Keep out-of-gamut channels for the inverse camera transform.
            if let Some(m) = matrix.take() {
                c = mul3(m, c);
            }
        }
        c = crate::colorops::calibrate(c, matrix, fp.shadow_tint);
    }

    (c, base)
}

/// Stage global SDR pixels together. This keeps the matrix and
/// transfer loops independent of the scene and tone lookup dependencies.
fn finish_sdr_rows(p: &Prepared, fp: &FinishParams) -> Vec<[u8; 4]> {
    #[cfg(test)]
    tests::SDR_ROW_RENDERS.with(|n| n.set(n.get() + 1));
    let w = p.img.width;
    let mut out = vec![[0; 4]; p.img.len()];
    let neutral = fp.tone.chroma_lut().iter().all(|&v| v == 1.0);
    let range_curves = fp.range_curves();
    let range = &range_curves;
    let local = PixelLocalTerms { values: [0.0; MASK_SUMS], tint: None };
    let lut = srgb_lut();
    let haze = p.haze.as_deref().and_then(|map| crate::haze::Render::new(map, fp.gain, fp.expo_knee));
    let [vx, vy, _, _] = fp.view;
    let (vx, vy) = (vx.round() as usize, vy.round() as usize);
    for_rows(&mut out, w, |y, row| {
        let phase = &BAYER_F32[(vy + y) & 7];
        let shadow_mean = fp.shadow_mean(range, y);
        for (block, dst) in row.chunks_mut(32).enumerate() {
            let x0 = block * 32;
            let start = y * w + x0;
            let mut lanes = [[0.0; 3]; 32];
            let lanes = &mut lanes[..dst.len()];
            let mut luma = [0.0; 32];
            let mut delta = [0.0; 32];
            for (j, (c, l1)) in lanes.iter_mut().zip(&mut luma).enumerate() {
                (*c, *l1) = adjust_scene_pixel(p, fp, start + j, p.img.data[start + j], &local, haze.as_ref(), false);
            }
            let mut bases = [0.0; 32];
            for (j, base) in bases[..lanes.len()].iter_mut().enumerate() {
                let i = start + j;
                let l0 = p.log_l.data[i] + fp.ev;
                *base = p.base.data[i] + fp.ev + (luma[j] - l0);
            }
            let means = shadow_mean.get(x0..x0 + lanes.len()).unwrap_or(&[]);
            global_tone_deltas(p, fp, start, (&bases[..lanes.len()], means), &mut delta[..lanes.len()], range);
            for (c, d) in lanes.iter_mut().zip(delta) {
                if d != 0.0 {
                    let gain = d.exp2();
                    *c = c.map(|v| v * gain);
                }
            }
            if fp.calib.is_some() || fp.shadow_tint != 0.0 {
                for c in &mut *lanes {
                    *c = crate::colorops::calibrate(*c, fp.calib.as_ref(), fp.shadow_tint);
                }
            }
            for c in &mut *lanes {
                *c = luminance_tone(fp, *c, neutral);
            }
            if let Some(stage) = &fp.mixer_stage {
                for c in &mut *lanes {
                    *c = stage.apply(*c);
                }
            }
            if let Some(stage) = &fp.curve_stage {
                for c in &mut *lanes {
                    *c = stage.apply_preview(*c);
                }
            }
            for c in &mut *lanes {
                *c = gamut_to(fp.keep_saturation, mul3(&fp.to_out, *c), fp.out_luma, 1.0).0;
            }
            for (j, (o, c)) in dst.iter_mut().zip(lanes).enumerate() {
                let d = phase[(vx + j) & 7];
                let [r, g, b] = c.map(|v| enc(encode_srgb(lut, v), d));
                *o = [r, g, b, 255];
            }
        }
    });
    out
}

/// Apply each enabled global adjustment to a pixel block in scalar pipeline order; `means` from
/// [`FinishParams::shadow_mean`].
fn global_tone_deltas(
    p: &Prepared,
    fp: &FinishParams,
    start: usize,
    (bases, means): (&[f32], &[f32]),
    deltas: &mut [f32],
    range: &crate::hs_range::RangeCurves,
) {
    let highlights = fp.hl;
    let shadows = fp.sh;

    if highlights != 0.0 || shadows != 0.0 {
        if let Some(curve) = &range.highlights {
            for (d, &base) in deltas.iter_mut().zip(bases) {
                *d += curve.apply(highlights, base);
            }
        } else {
            for (d, &base) in deltas.iter_mut().zip(bases) {
                *d += highlight_delta(highlights, base);
            }
        }
        if let Some(curve) = &range.shadows {
            // (`deltas` holds what Highlights changed)
            for (d, (&base, &mean)) in deltas.iter_mut().zip(bases.iter().zip(means)) {
                *d += curve.shadows(shadows, base + mean + *d);
            }
        } else {
            for (d, &base) in deltas.iter_mut().zip(bases) {
                *d += shadow_delta(shadows, base);
            }
        }
    }
    let log = &p.log_l.data[start..start + deltas.len()];
    let clarity = fp.clar;
    if clarity != 0.0
        && let Some(blur) = &p.clarity_blur
    {
        for (j, d) in deltas.iter_mut().enumerate() {
            *d += clarity_delta(clarity, log[j] - blur.data[start + j], bases[j]);
        }
    }
    let texture = fp.tex;
    if texture != 0.0
        && let Some(blur) = &p.texture_blur
    {
        for (j, d) in deltas.iter_mut().enumerate() {
            let detail = log[j] - blur.data[start + j];
            *d += texture_delta(texture, detail);
        }
    }
    let sharpen = fp.sharpen;
    if sharpen != 0.0 {
        if fp.pixel_sharpen {
            if let Some(blur) = &p.sharpen_blur {
                for (j, d) in deltas.iter_mut().enumerate() {
                    *d += sharpen * fp.sharpen_gain * sharpen_term(log[j] - blur.data[start + j], fp.sharpen_limit, fp.sharpen_mask);
                }
            }
        } else if let Some(blur) = &p.texture_blur {
            for (j, d) in deltas.iter_mut().enumerate() {
                let detail = log[j] - blur.data[start + j];
                *d += legacy_sharpen_delta(sharpen, fp.sharpen_mask, detail);
            }
        }
    }
}

struct PixelLocalTerms {
    values: [f32; MASK_SUMS],
    tint: Option<[f32; 2]>,
}

fn pixel_local_terms(p: &Prepared, terms: &[[f32; MASK_TERMS]], index: usize, blend_colours: bool) -> PixelLocalTerms {
    let mut values = [0.0; MASK_SUMS];
    let mut tint = None;
    let mut longest = 0.0_f32;
    for (mask, terms) in p.masks.iter().zip(terms) {
        let alpha = mask.alpha.data[index];
        if alpha <= 0.0 {
            continue;
        }
        for (sum, term) in values.iter_mut().zip(terms.iter().take(MASK_SUMS)) {
            *sum += alpha * term;
        }
        if terms[MASK_SUMS] > 0.0 {
            let amount = alpha * terms[MASK_SUMS + 3];
            let shift = [terms[MASK_SUMS + 1] * 0.08 * amount, terms[MASK_SUMS + 2] * 0.08 * amount];
            if blend_colours {
                longest = longest.max(shift[0].hypot(shift[1]));
                let sum = tint.get_or_insert([0.0; 2]);
                sum[0] += shift[0];
                sum[1] += shift[1];
            } else {
                tint = Some(shift);
            }
        }
    }
    if blend_colours && let Some(sum) = tint.as_mut() {
        let length = sum[0].hypot(sum[1]);
        if length > longest {
            let scale = longest / length;
            *sum = [sum[0] * scale, sum[1] * scale];
        }
    }
    PixelLocalTerms { values, tint }
}

/// Noise, haze, exposure and white balance edits of scene colour `raw`, and its log luminance after them. `signed`: a
/// source decoded for a look, whose channels may lie below 0 and stay there.
#[inline(always)]
fn adjust_scene_pixel(
    p: &Prepared,
    fp: &FinishParams,
    index: usize,
    raw: [f32; 3],
    local: &PixelLocalTerms,
    haze: Option<&crate::haze::Render<'_>>,
    signed: bool,
) -> ([f32; 3], f32) {
    let clip = |v: f32| if signed { v } else { v.max(0.0) };
    let [l_exp, l_temp, l_tint, _, _, _, _, _, _, _, l_dehaze, _, _, _, l_noise, l_moire, l_defringe, _] = local.values;
    // The plain gain here. Process V22's compression towards white is read off this pixel (`exposure_scale`, so the
    // source's white lands on white also with Dehaze on) and applied after Dehaze, so Moiré, Defringe and Dehaze see
    // the plain gain's pixel exactly as V19's, and V22 is V19's result compressed instead of clipped. A negative
    // Dehaze is the exception: it adds its haze after the compression. A brush or mask's local Exposure takes the
    // same shoulder on its own gain, after it.
    let mut color = if fp.gain == 1.0 { raw } else { raw.map(|value| value * fp.gain) };
    let mut shoulder = exposure_scale(color, fp.gain, fp.expo_knee);

    let moire = (l_moire + 0.5 * l_noise.max(0.0)).clamp(-1.0, 1.0);
    if moire != 0.0
        && let Some(blur) = &p.chroma_blur
    {
        let (luminance, original, blurred) = (luminance_2020(color), crate::masks::chromaticity(raw), blur.data[index]);
        // (a signed pixel at or below zero luminance has no level to scale its chromaticity by, and one below it would
        // come out sign-flipped and amplified: it stays)
        if !signed || luminance > 0.0 {
            color = std::array::from_fn(|channel| clip((original[channel] + (blurred[channel] - original[channel]) * moire) * luminance));
        }
    }
    let defringe = l_defringe.clamp(0.0, 1.0);
    if defringe > 0.0
        && let Some(blur) = &p.texture_blur
    {
        let amount = defringe * defringe_weight(color, p.log_l.data[index] - blur.data[index]);
        if amount > 0.0 {
            let luminance = luminance_2020(color);
            color = color.map(|value| value + (luminance - value) * amount);
        }
    }

    let dehaze = fp.dehaze + l_dehaze;
    if dehaze != 0.0
        && let Some(haze) = haze
        && dehaze.is_finite()
    {
        let [vx, vy, vw, vh] = fp.view;
        let (x, y) = (index % p.img.width, index / p.img.width);
        let (nx, ny) = ((vx + x as f32 + 0.5) / vw, (vy + y as f32 + 0.5) / vh);
        color = if signed { dehaze_signed(haze, color, dehaze, (nx, ny), shoulder) } else { haze.apply(color, dehaze, nx, ny, shoulder) };
        if dehaze < 0.0 {
            shoulder = 1.0;
        }
    } else if dehaze != 0.0
        && let Some(dark) = &p.dark
    {
        // Limit the estimated veil to the pixel's own minimum channel. This avoids crushing bright
        // neighbours when the dark-channel blur spans the edge of a local window.
        let min_channel = color[0].min(color[1]).min(color[2]);
        let veil = (if fp.air_pre > 0.0 { dark.data[index] / fp.air_pre } else { 0.0 })
            .min(if fp.air > 0.0 { min_channel / fp.air } else { 0.0 })
            .clamp(0.0, 1.0);
        if dehaze > 0.0 {
            let transmission = (1.0 - 0.95 * dehaze.min(1.0) * veil).max(0.12);
            color = color.map(|value| clip((value - fp.air * (1.0 - transmission)) / transmission));
        } else {
            let amount = (-dehaze).min(1.0) * 0.7 * (0.35 + 0.65 * veil);
            // Adding haze pulls every pixel towards one level, so it comes after the compression, towards the airlight
            // compressed the same way: the factor read before it is larger for a darker pixel, and applied after it
            // would lift that pixel past a brighter neighbour the haze had brought close.
            let air = fp.air * exposure_scale([fp.air; 3], fp.gain, fp.expo_knee);
            color = color.map(|value| value * shoulder);
            shoulder = 1.0;
            color = color.map(|value| value + (air * 0.9 - value) * amount);
        }
    }
    if shoulder != 1.0 {
        color = color.map(|value| value * shoulder);
    }

    if l_exp != 0.0 {
        // a brush or mask's brightening takes the same shoulder as the global Exposure
        let gain = l_exp.exp2();
        color = compress_exposed(color.map(|value| value * gain), gain, fp.expo_knee);
    }
    if l_temp != 0.0 || l_tint != 0.0 {
        let luminance_before = luminance_2020(color);
        color = [color[0] * (1.0 + 0.3 * l_temp), color[1] * (1.0 - 0.22 * l_tint), color[2] * (1.0 - 0.3 * l_temp).max(0.0)];
        let luminance_after = luminance_2020(color);
        if !signed {
            let luminance_after = luminance_after.max(1e-9);
            color = color.map(|value| value * luminance_before / luminance_after);
        } else if luminance_before > 0.0 && luminance_after > 1e-9 {
            // (a signed colour at or below zero luminance, before or after the matrix, has no level to keep: the 1e-9
            // floor would scale it by up to 1e5, and flip its sign when it is negative)
            color = color.map(|value| value * luminance_before / luminance_after);
        }
    }

    let l0 = p.log_l.data[index] + fp.ev;
    // (Exposure's compression towards white changes the pixel's luminance from `l0`'s plain gain)
    let log_luminance = if dehaze != 0.0 || l_exp != 0.0 || (fp.expo_knee > 0.0 && fp.gain > 1.0) { log_lum(color) } else { l0 };
    (color, log_luminance)
}

/// Dehaze on a pixel whose channels may lie below 0 ([`crate::looks::keeps_negatives`]): the model floors every channel at
/// black, so what the pixel has below it stays, scaled as the model scales its input.
fn dehaze_signed(haze: &crate::haze::Render<'_>, color: [f32; 3], dehaze: f32, (nx, ny): (f32, f32), shoulder: f32) -> [f32; 3] {
    if !color.iter().any(|&v| v < 0.0) {
        return haze.apply(color, dehaze, nx, ny, shoulder);
    }
    let kept = if dehaze < 0.0 { shoulder } else { 1.0 };
    let below = color.map(|v| v.min(0.0) * kept);
    let lit = haze.apply(color.map(|v| v.max(0.0)), dehaze, nx, ny, shoulder);
    std::array::from_fn(|channel| lit[channel] + below[channel])
}

/// The global stages of [`adjust_scene_pixel`] that move the tones of a frame unevenly, not all by one gain, before Highlights
/// and Shadows read them: Exposure's gain where it compresses towards white (1 elsewhere), and Dehaze (−1..1).
pub(crate) fn uneven_stages(s: &DevelopSettings, info: &SourceInfo) -> (f32, f32) {
    let gain = if exposure_knee(s, info) > 0.0 { 2f32.powf(s.light.exposure as f32).max(1.0) } else { 1.0 };
    (gain, if s.section_enabled("effects") { (s.effects.dehaze / 100.0) as f32 } else { 0.0 })
}

/// How many stops [`uneven_stages`] move each pixel of `img`, a white-balanced render of a whole frame; `haze` is the
/// frame's map where Dehaze is on. `None` where both are off.
pub(crate) fn uneven_shift(img: &Rgb32f, (gain, dehaze): (f32, f32), haze: Option<&crate::haze::HazeMap>) -> Option<Plane> {
    let haze = haze.and_then(|map| crate::haze::Render::new(map, gain, EXPOSURE_KNEE));
    if gain == 1.0 && haze.is_none() {
        return None;
    }
    let (w, h) = (img.width, img.height);
    let mut out = Plane::new(w, h);
    for_rows(&mut out.data, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let plain = img.data[y * w + x].map(|v| v * gain);
            let shoulder = exposure_scale(plain, gain, EXPOSURE_KNEE);
            let color = match &haze {
                Some(haze) => haze.apply(plain, dehaze, (x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32, shoulder),
                None => plain,
            };
            // (a negative Dehaze has compressed it already)
            let color = if haze.is_some() && dehaze < 0.0 { color } else { color.map(|v| v * shoulder) };
            *o = log_lum(color) - log_lum(plain);
        }
    });
    Some(out)
}

/// The derivative of x*k(x) is linear on each interval, so its extrema
/// are at the two ends. Compute them once to skip the search on safe rays.
/// Past the last knot the slope is the final scale itself.
fn chroma_slopes(tone: &ToneMap) -> [f32; 2] {
    let mut rise = tone.chroma_lut()[crate::tone::CHROMA_N - 1];
    let mut fall = 0.0f32;
    for (i, k) in tone.chroma_lut().windows(2).enumerate() {
        let delta = k[1] - k[0];
        let left = k[0] + i as f32 * delta;
        let right = k[1] + (i + 1) as f32 * delta;
        rise = rise.max(left).max(right);
        fall = fall.max(-left).max(-right);
    }
    [rise, fall]
}

/// Process V28. On a fixed ray each channel is o + r*q(o), with r = channel/Y - 1
/// and q(o) = o*k(o) for the fitted scale k. The bound is taken against linear
/// sRGB, s = reference*r, whatever the destination: R = 1/max(-s) and F = 1/max(s).
/// While a colour is inside sRGB's lower boundary (k <= R) q may rise no faster
/// than R, and outside it k may not rise. While it is inside sRGB's top
/// (q/(P-o) <= F, P the peak) q may fall no faster than F, and outside it q/(P-o)
/// may not fall. The result is the greatest q at or below the fit that satisfies
/// both ([`chroma_envelope`]), then V26's highlight roll on the working channels.
///
/// Guarantee: after [`gamut_map_to`] into any destination containing sRGB, no
/// channel falls as o rises. There is no black floor and no clip to that gamut
/// here, so colours the destination cannot hold stay out of gamut until that map
/// (and soft-proof warnings see them). Later edits can reorder channels.
///
/// That guarantee is V28 to V48's, with [`gamut_map_to`]. With `keep` (V52) the colour isn't limited by scaling q to
/// the peak but taken through [`fit_peak_hue`], which keeps its hue and more of its saturation there (by the ray's
/// own saturation), giving up at most [`TONE_LOSS`] of its luminance, none as o nears the peak ([`KEEP_LUMA`]). A
/// colour that keeps none of its saturation comes out as with the limit.
///
/// Work in node units on both axes. Keep in sync with finish.wgsl.
#[inline]
fn monotone_chroma(tone: &ToneMap, bound: &ChromaBound, ray: [f32; 3], o: f32, peak: f32, keep: bool) -> [f32; 3] {
    let s = mul3(&bound.reference, ray);
    let rise = 1.0 / (-s[0].min(s[1]).min(s[2])).max(1e-9);
    let fall = 1.0 / s[0].max(s[1]).max(s[2]).max(1e-9);
    let n = (crate::tone::CHROMA_N - 1) as f32;
    let x = o * n;
    // Nonnegative weights preserve even a tiny last knot at and above SDR
    // white. The legacy a + (b - a) * t can round it to zero at t = 1.
    let knots = tone.chroma_lut();
    let i = (x as usize).min(crate::tone::CHROMA_N - 2);
    let f = x.min(n) - i as f32;
    let mut q = x * ((1.0 - f) * knots[i] + f * knots[i + 1]);
    let bounded = rise < bound.need[0] || fall < bound.need[1];
    if bounded {
        q = chroma_envelope(knots, q, x, peak * n, rise, fall);
    }
    if !keep {
        let top = ray[0].max(ray[1]).max(ray[2]);
        q = q.min((peak - o).max(0.0) * n / top.max(1e-9));
        return ray.map(|r| o + r * (q / n));
    }
    // With no saturation kept, `fit_peak_hue`'s desaturation at constant luminance o (the ray's luminance is 0) takes
    // the top channel to the peak, which is the colour of the q limit above.
    let d = ray.map(|r| o + r * (q / n));
    fit_peak_hue(d, o, peak, keep_sat(ray.map(|r| 1.0 + r)))
}

/// The greatest q at x, at most `fit`, under [`monotone_chroma`]'s rule; `p` is the
/// peak, all in node units. Every t left of x bounds q by
/// max(q(t) + rise*(x-t), x*k(t)), every t right of it by
/// max(q(t) + fall*(t-x), (p-x)*q(t)/(p-t)). With k >= 0 the least of these over
/// an interval is at a node, except where q' = rise on a rising interval left of x:
/// the two arms of a max slope the same way where they cross, q/(p-t) has no
/// minimum inside an interval, and q' cannot be -fall where k rises. Past the last
/// node k is constant and adds no bound.
fn chroma_envelope(knots: &[f32], fit: f32, x: f32, p: f32, rise: f32, fall: f32) -> f32 {
    let mut q = fit;
    let mut prev = 0.0;
    for (j, &k) in knots.iter().enumerate() {
        let t = j as f32;
        if x > t {
            q = q.min((t * k + (x - t) * rise).max(x * k));
        } else if t < p {
            // (at t = p the second arm is unbounded)
            q = q.min((t * k + (t - x) * fall).max((p - x) * (t * k) / (p - t)));
        }
        let delta = k - prev;
        if j > 0 && delta > 0.0 && x > t - 1.0 {
            // At t-u, q' = k + (t - 2u)*delta.
            let u = (k + t * delta - rise) / (2.0 * delta);
            if u > 0.0 && u < 1.0 && x >= t - u {
                // (k < rise there, so the first arm is the larger one)
                q = q.min((t - u) * (k - u * delta) + (x - (t - u)) * rise);
            }
        }
        prev = k;
    }
    q
}

/// Process V41's Vibrance on the scene's light, then the tone map on luminance, with the curve's chroma scale and
/// desaturation above `peak`.
#[inline]
fn luminance_tone(fp: &FinishParams, c: [f32; 3], neutral_chroma: bool) -> [f32; 3] {
    let (tone, peak) = (&fp.tone, fp.peak);
    let c = fp.vibrance.as_ref().map_or(c, |v| v.apply(c));
    let yl = luminance_2020(c);
    if let Some(bound) = &fp.chroma_bound {
        return if yl > 1e-9 { monotone_chroma(tone, bound, c.map(|v| v / yl - 1.0), tone.apply(yl), peak, fp.keep_saturation) } else { [0.0; 3] };
    }
    let mut mapped = None;
    let mut output_luma = || *mapped.get_or_insert_with(|| tone.apply(yl));
    // V22's fitted default curve and V23's imported profile curve apply hue preserving on linear ProPhoto
    // channels ([`FinishParams::rgb_tone`]) instead of scaling by the luminance change
    let mut d = if fp.rgb_tone {
        crate::default_tone::rgb_tone(c, |v| tone.apply(v))
    } else if yl > 1e-9 {
        let o = output_luma();
        c.map(|v| v * o / yl)
    } else {
        [0.0; 3]
    };
    let k = if neutral_chroma { 1.0 } else { tone.chroma_scale(output_luma()) };
    if k != 1.0 {
        let o = output_luma();
        d = d.map(|v| o + (v - o) * k);
    }
    if fp.rolloff {
        return roll_off(d);
    }
    let mx = d[0].max(d[1]).max(d[2]);
    if mx > peak {
        let o = output_luma();
        if fp.keep_saturation {
            return fit_peak_hue(d, o, peak, keep_sat(d));
        }
        let t = ((mx - peak) / (mx - o).max(1e-6)).clamp(0.0, 1.0);
        d = d.map(|v| v + (o - v) * t);
    }
    d
}

/// Apple ProRAW's tone in Lightroom's chain on scene-linear `c` ([`crate::proraw::ProRawMap`]),
/// with Highlights / Shadows as Lightroom applies them there: a luminance gain read at the pixel's
/// and its neighbourhood's display luminance (`base`: the base plane, log2 relative to grey after
/// exposure), before Whites / Blacks (inside the map when those are set) and Contrast.
#[inline]
fn proraw_tone(map: &crate::proraw::ProRawMap, lr_hs: Option<&crate::proraw::LrHs>, c: [f32; 3], base: f32) -> [f32; 3] {
    let Some(lr) = lr_hs else {
        return map.apply_hdr(c, map.apply_rgb(c));
    };
    let ctx = map.apply_context(crate::tone::GREY * base.exp2()).max(1e-6).log2();
    if map.hs_inside() {
        return map.apply_hdr(c, map.apply_contrast_rgb(map.apply_rgb_hs(c, |y| lr.gain(y.max(1e-6).log2(), ctx))));
    }
    let mut d = map.apply_rgb(c);
    let k = lr.gain(luminance_2020(d).max(1e-6).log2(), ctx);
    if k != 0.0 {
        let g = k.exp2();
        d = d.map(|v| v * g);
    }
    map.apply_hdr(c, map.apply_contrast_rgb(d))
}

/// The log₂ luminances a pixel's local tone reads.
struct ToneLevels {
    base: f32,
    /// The base layer as global Shadows reads it ([`FinishParams::shadow_mean`]).
    shadows: f32,
    /// The pixel's own.
    own: f32,
}

#[inline(always)]
fn local_tone_delta(
    p: &Prepared,
    fp: &FinishParams,
    index: usize,
    levels: &ToneLevels,
    local: &PixelLocalTerms,
    range: &crate::hs_range::RangeCurves,
) -> f32 {
    let (base, l1) = (levels.base, levels.own);
    let [_, _, _, l_con, l_hl, l_sh, l_wh, l_bl, l_tex, l_clar, _, _, _, l_sharp, l_noise, _, _, _] = local.values;
    let mut delta = 0.0;
    let highlights = fp.hl + l_hl;
    if highlights != 0.0 || fp.sh != 0.0 || l_sh != 0.0 {
        delta += match &range.highlights {
            Some(r) => r.apply(highlights, base),
            None => highlight_delta(highlights, base),
        };
        delta += match &range.shadows {
            // Shadows in masks keeps the fixed weight, of the tone that the global one left: the plain sum of both could swap two
            // tones (review on #6917)
            Some(r) => {
                let global = r.shadows(fp.sh, levels.shadows + delta);
                global + shadow_delta(l_sh, base + global)
            }
            None => shadow_delta(fp.sh + l_sh, base),
        };
    }
    if l_wh != 0.0 {
        delta += l_wh * 0.8 * smooth(0.5, 3.0, l1);
    }
    if l_bl != 0.0 {
        delta += l_bl * 0.8 * (1.0 - smooth(-6.0, -1.5, l1));
    }
    if l_con != 0.0 {
        delta += l_con * 0.14 * l1.clamp(-6.0, 4.0);
    }
    let clarity = fp.clar + l_clar;
    if clarity != 0.0
        && let Some(blur) = &p.clarity_blur
    {
        delta += clarity_delta(clarity, p.log_l.data[index] - blur.data[index], base);
    }
    let texture = fp.tex + l_tex;
    if texture != 0.0
        && let Some(blur) = &p.texture_blur
    {
        let detail = p.log_l.data[index] - blur.data[index];
        delta += texture_delta(texture, detail);
    }
    let sharpen = l_sharp * 0.6 + fp.sharpen;
    if fp.pixel_sharpen {
        if sharpen != 0.0
            && let Some(blur) = &p.sharpen_blur
        {
            delta += sharpen * fp.sharpen_gain * sharpen_term(p.log_l.data[index] - blur.data[index], fp.sharpen_limit, fp.sharpen_mask);
        }
    } else if sharpen != 0.0
        && let Some(blur) = &p.texture_blur
    {
        let detail = p.log_l.data[index] - blur.data[index];
        delta += legacy_sharpen_delta(sharpen, fp.sharpen_mask, detail);
    }
    if l_noise != 0.0
        && let Some(blur) = &p.texture_blur
    {
        let detail = p.log_l.data[index] - blur.data[index];
        delta -= l_noise.clamp(-1.0, 1.0) * 0.9 * detail * (1.0 - smooth(0.1, 0.5, detail.abs()));
    }
    delta
}

#[inline]
fn shadow_delta(shadows: f32, base: f32) -> f32 {
    let weight = 1.0 - smooth(-4.8, 0.3, base);
    shadows * 1.7 * weight * weight.sqrt()
}
#[inline]
fn highlight_delta(highlights: f32, base: f32) -> f32 {
    highlights * 1.7 * smooth(-1.0, 2.8, base)
}
#[inline]
fn clarity_delta(clarity: f32, detail: f32, base: f32) -> f32 {
    let midtone = (-(base / 3.2).powi(2)).exp();
    clarity * 0.85 * detail.clamp(-2.5, 2.5) * (0.35 + 0.65 * midtone)
}
#[inline]
fn texture_delta(texture: f32, detail: f32) -> f32 {
    let tame = 1.0 - 0.6 * smooth(0.4, 1.6, detail.abs());
    texture * 1.1 * detail.clamp(-1.0, 1.0) * tame
}
#[inline]
fn legacy_sharpen_delta(sharpen: f32, mask: f32, detail: f32) -> f32 {
    sharpen * 1.3 * detail.clamp(-0.8, 0.8) * sharpen_mask_weight(mask, detail)
}

/// For the gamut warnings: `r` needed desaturating by `t` to fit, and isn't simply a neutral
/// beyond white or below black (that's clipping, which the clipping warnings show).
#[inline]
fn out_of_gamut(r: [f32; 3], t: f32) -> bool {
    let (lo, hi) = (r[0].min(r[1]).min(r[2]), r[0].max(r[1]).max(r[2]));
    t < GAMUT_WARN && (hi - lo) > 0.02 * hi.abs().max(1e-3) && hi - lo > 1e-3 && (lo < -1e-3 || (hi > 1.0 && lo < 1.0))
}

#[inline]
fn mul3(m: &[[f32; 3]; 3], d: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * d[0] + m[0][1] * d[1] + m[0][2] * d[2],
        m[1][0] * d[0] + m[1][1] * d[1] + m[1][2] * d[2],
        m[2][0] * d[0] + m[2][1] * d[1] + m[2][2] * d[2],
    ]
}

/// Local Defringe weight of a scene-linear colour `c` whose log luminance differs by `det` from
/// its fine blur: high on strong edges with a purple or green cast.
#[inline]
pub fn defringe_weight(c: [f32; 3], det: f32) -> f32 {
    let y = luminance_2020(c).max(1e-6);
    let purple = (c[0].min(c[2]) - c[1]) / y;
    let green = (c[1] - c[0].max(c[2])) / y;
    smooth(0.04, 0.3, det.abs()) * smooth(0.02, 0.2, purple).max(smooth(0.02, 0.2, green))
}

pub const SRGB_LUT_N: usize = 4096;

/// Linear → sRGB-encoded table (`SRGB_LUT_N + 1` entries over 0..1), interpolated linearly.
pub fn srgb_lut() -> &'static [f32; SRGB_LUT_N + 1] {
    static LUT: std::sync::OnceLock<Box<[f32; SRGB_LUT_N + 1]>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = Box::new([0.0f32; SRGB_LUT_N + 1]);
        for (i, v) in t.iter_mut().enumerate() {
            *v = linear_to_srgb(i as f32 / SRGB_LUT_N as f32);
        }
        t
    })
}

/// Linear → sRGB-encoded (clamped to 0..1) by an interpolated table: within 2e-5 of the exact
/// curve (≪ one 8-bit or 10-bit step), several times faster than `powf`.
#[inline]
pub(crate) fn encode_srgb(lut: &[f32; SRGB_LUT_N + 1], v: f32) -> f32 {
    let f = v.clamp(0.0, 1.0) * SRGB_LUT_N as f32;
    let i = (f as usize).min(SRGB_LUT_N - 1);
    let t = f - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * t
}

/// sRGB-encoded → linear table (`SRGB_LUT_N + 1` entries over 0..1), interpolated linearly.
pub fn srgb_decode_lut() -> &'static [f32; SRGB_LUT_N + 1] {
    static LUT: std::sync::OnceLock<Box<[f32; SRGB_LUT_N + 1]>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = Box::new([0.0f32; SRGB_LUT_N + 1]);
        for (i, v) in t.iter_mut().enumerate() {
            *v = lightcraft_color::transfer::srgb_to_linear(i as f32 / SRGB_LUT_N as f32);
        }
        t
    })
}

/// sRGB-encoded → linear (clamped to 0..1) by an interpolated table: the decoding curve is smooth, so this is within
/// 1e-7 of the exact one, and several times faster than `powf`. (The same interpolation as [`encode_srgb`], on the
/// decoding table.)
#[inline]
pub(crate) fn decode_srgb(lut: &[f32; SRGB_LUT_N + 1], v: f32) -> f32 {
    encode_srgb(lut, v)
}

#[rustfmt::skip]
const BAYER_8X8: [u8; 64] = [
     0, 32,  8, 40,  2, 34, 10, 42,
    48, 16, 56, 24, 50, 18, 58, 26,
    12, 44,  4, 36, 14, 46,  6, 38,
    60, 28, 52, 20, 62, 30, 54, 22,
     3, 35, 11, 43,  1, 33,  9, 41,
    51, 19, 59, 27, 49, 17, 57, 25,
    15, 47,  7, 39, 13, 45,  5, 37,
    63, 31, 55, 23, 61, 29, 53, 21,
];

const BAYER_F32: [[f32; 8]; 8] = {
    let mut phases = [[0.0; 8]; 8];
    let mut i = 0;
    while i < 64 {
        phases[i / 8][i % 8] = (BAYER_8X8[i] as f32 + 0.5) / 64.0;
        i += 1;
    }
    phases
};

/// Returns the ordered Bayer 8×8 dither threshold offset in `0..1` for pixel `(x, y)`.
#[inline]
pub(crate) fn bayer_dither_offset(x: usize, y: usize) -> f32 {
    BAYER_F32[y & 7][x & 7]
}

/// Quantizes display-curve-encoded value `v` (0..1) to 8-bit integer with 8×8 ordered Bayer dithering.
#[inline]
pub(crate) fn enc(v: f32, dither: f32) -> u8 {
    let y = v.clamp(0.0, 1.0) * 255.0;
    // Guard against floating point rounding error (e.g. sRGB <-> Rec.2020 matrix conversion)
    // where numerical white (1.0) evaluates to ~254.95.
    if y >= 254.9 {
        return 255;
    }
    (y + dither).clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::Process;

    thread_local! {
        /// How many renders on this thread took the 32-pixel global SDR path ([`finish_sdr_rows`]).
        pub(super) static SDR_ROW_RENDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn neutral_mask_keeps_global_render_float_bits() {
        let src = lightcraft_raster::Rgb32f::from_fn(83, 17, |x, y| [x as f32 / 69.0, y as f32 / 13.0, (x + y) as f32 / 97.0]);
        let mut settings = DevelopSettings::default();
        settings.light.highlights = -30.0;
        settings.light.exposure = 0.3;
        settings.effects.clarity = 15.0;
        let req = crate::RenderRequest { depth: crate::OutputDepth::F32Linear, ..crate::RenderRequest::fit(83, 17) };
        let plain = crate::render(&src, &SourceInfo::default(), &settings, &req);
        use lightcraft_develop::{Mask, MaskComponent, MaskShape};
        let shape = MaskShape::Linear { start: lightcraft_geom::Point::new(0.1, 0.5), end: lightcraft_geom::Point::new(0.9, 0.5) };
        settings
            .masks
            .push(Mask { components: vec![MaskComponent { name: None, op: Default::default(), invert: false, shape }], ..Default::default() });
        let masked = crate::render(&src, &SourceInfo::default(), &settings, &req);
        assert_eq!(plain.image, masked.image);
        let bits = |deep: Option<crate::DeepImage>| match deep.map(|image| image.samples) {
            Some(crate::DeepSamples::F32(values)) => values.into_iter().map(f32::to_bits).collect::<Vec<_>>(),
            _ => panic!("expected linear float samples"),
        };
        assert_eq!(bits(plain.deep), bits(masked.deep));
    }

    /// Issue #5147: from V23 an imported profile's curve runs per channel in linear ProPhoto, as Adobe applies it
    /// (`RefBaselineRGBTone`), not on luminance: under an S-shaped curve a saturated red comes out more saturated.
    /// V1 to V22 keep it on luminance.
    #[test]
    fn an_imported_profile_curve_runs_per_channel() {
        // an S-shaped curve with a toe, like a camera profile's `ProfileToneCurve`
        let s = |x: f32| x.powf(1.6) / (x.powf(1.6) + 0.25f32.powf(1.6));
        let curve = crate::tone::CameraTone::new(std::array::from_fn(|i| {
            let x = 2f32.powf(-12.0 + 12.0 * i as f32 / 31.0);
            [x, (s(x) / s(1.0)).min(0.9995)]
        }))
        .unwrap();
        let src = lightcraft_raster::Rgb32f::from_fn(8, 8, |_, _| [0.30, 0.06, 0.03]);
        let red = |process: Process, per_channel| {
            let info = SourceInfo { raw: true, camera_tone: Some(curve), camera_tone_rgb: per_channel, ..Default::default() };
            let s = DevelopSettings { process: process.version(), ..Default::default() };
            crate::render(&src, &info, &s, &crate::RenderRequest::fit(8, 8)).image.get(4, 4)
        };
        let saturation = |p: [u8; 4]| {
            let (max, min) = (p[0].max(p[1]).max(p[2]), p[0].min(p[1]).min(p[2]));
            f32::from(max - min) / f32::from(max.max(1))
        };
        let (rgb, lum) = (red(Process::V23, true), red(Process::V23, false));
        assert!(saturation(rgb) > saturation(lum) + 0.02, "per channel {rgb:?}, on luminance {lum:?}");
        assert_eq!(red(Process::V22, true), red(Process::V22, false), "V22 keeps the curve on luminance");
    }

    #[test]
    fn global_sdr_chunks_keep_the_window_dither_phase() {
        use lightcraft_develop::{Mask, MaskComponent, MaskShape};
        let src = lightcraft_raster::Rgb32f::from_fn(61, 29, |x, y| [x as f32 / 77.0, y as f32 / 39.0, (x + y) as f32 / 101.0]);
        let mut settings = DevelopSettings::default();
        settings.light.highlights = -27.0;
        settings.light.exposure = 0.3;
        settings.light.shadows = 19.0;
        settings.effects.texture = -22.0;
        settings.effects.clarity = 31.0;
        settings.effects.dehaze = 14.0;
        settings.detail.sharpen_amount = 65.0;
        let mut masked = settings.clone();
        let shape = MaskShape::Linear { start: Point::new(0.1, 0.5), end: Point::new(0.9, 0.5) };
        masked
            .masks
            .push(Mask { components: vec![MaskComponent { name: None, op: Default::default(), invert: false, shape }], ..Default::default() });
        // a camera curve with a chroma correction, which takes V28's bound in the tone stage
        let knots = std::array::from_fn(|i| [(i + 1) as f32 / 33.0; 2]);
        let curve = crate::tone::CameraTone::new(knots).unwrap().with_chroma([1.3, 1.2, 1.1, 1.0, 0.9, 0.7, 0.5, 0.4]);
        let camera = SourceInfo { raw: true, camera_tone: curve, ..Default::default() };
        settings.process = Process::V28.version();
        masked.process = Process::V28.version();
        for info in [SourceInfo::default(), camera] {
            for w in [1, 7, 8, 9, 23, 31, 32, 33, 55] {
                let req = crate::RenderRequest { window: Some(crate::PixelWindow { x: 3, y: 5, w, h: 13 }), ..crate::RenderRequest::fit(61, 29) };
                let render = |s| crate::render(&src, &info, s, &req).image;
                let before = SDR_ROW_RENDERS.with(std::cell::Cell::get);
                let fast = render(&settings);
                assert_eq!(SDR_ROW_RENDERS.with(std::cell::Cell::get), before + 1, "the unmasked render takes the 32-pixel path, width {w}");
                let general = render(&masked);
                assert_eq!(SDR_ROW_RENDERS.with(std::cell::Cell::get), before + 1, "the masked render takes the general path, width {w}");
                assert_eq!(fast, general, "width {w}, raw {}", info.raw);
            }
        }
    }

    /// Raising Exposure never darkens a pixel: below white, at white and above it (a channel a warm white balance
    /// lifted past 1), at every gain.
    #[test]
    fn raising_exposure_never_darkens_a_pixel() {
        for m in [0.05f32, 0.3, 0.5, 0.7, 0.9, 0.99, 1.0, 1.01, 1.3, 2.0, 4.0] {
            let mut last = m;
            for step in 1..=60 {
                let gain = 1.0 + step as f32 * 0.25;
                let y = expose([m, m * 0.5, 0.0], gain, EXPOSURE_KNEE)[0];
                assert!(y >= last - 1e-5, "{m} at gain {gain}: {y} after {last}");
                last = y;
            }
        }
    }

    /// With Dehaze on, raising Exposure on a display-referred source still never darkens a pixel: Dehaze divides
    /// out an airlight scaled by the plain gain, so it has to see the plain gain's colour too.
    #[test]
    fn raising_exposure_with_dehaze_never_darkens_a_pixel() {
        let src = lightcraft_raster::Rgb32f::from_fn(256, 4, |x, _| [(0.2 + 0.8 * x as f32 / 255.0).powf(2.2); 3]);
        let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
        s.effects.dehaze = 100.0;
        let row = |s: &mut DevelopSettings, ev: f64| {
            s.light.exposure = ev;
            let r = crate::render(&src, &SourceInfo::default(), s, &crate::RenderRequest::fit(256, 4));
            (0..256).map(|x| r.image.get(x, 2)).collect::<Vec<_>>()
        };
        let mut last = row(&mut s, 0.0);
        for ev in [0.25, 0.5, 1.0, 2.0] {
            let next = row(&mut s, ev);
            for (x, (a, b)) in last.iter().zip(&next).enumerate() {
                assert!((0..3).all(|c| u16::from(b[c]) + 2 >= u16::from(a[c])), "x {x} at +{ev} EV: {b:?} after {a:?}");
            }
            last = next;
        }
    }

    /// A negative Dehaze pulls the tones together, and with Exposure raised on a JPEG it still keeps them in order: a
    /// darker patch stays darker than the brighter frame around it, as on V19.
    #[test]
    fn negative_dehaze_keeps_the_tones_in_order_with_exposure_raised() {
        let inside = |x: usize, y: usize| (26..38).contains(&x) && (26..38).contains(&y);
        let src = lightcraft_raster::Rgb32f::from_fn(64, 64, |x, y| [if inside(x, y) { 0.45 } else { 0.5 }; 3]);
        let mean = |r: &crate::Rendered, patch: bool| {
            let (mut sum, mut n) = (0.0, 0.0);
            for y in 0..64 {
                for x in 0..64 {
                    let core = (29..35).contains(&x) && (29..35).contains(&y);
                    let far = !(18..46).contains(&x) || !(18..46).contains(&y);
                    if (patch && core) || (!patch && far) {
                        sum += f64::from(r.image.get(x, y)[1]);
                        n += 1.0;
                    }
                }
            }
            sum / n
        };
        for process in [Process::V19, Process::V22] {
            let mut s = DevelopSettings { process: process.version(), ..Default::default() };
            s.light.exposure = 1.0;
            s.effects.dehaze = -100.0;
            let r = crate::render(&src, &SourceInfo::default(), &s, &crate::RenderRequest::fit(64, 64));
            let (patch, around) = (mean(&r, true), mean(&r, false));
            assert!(patch < around, "{process:?}: the darker patch renders at {patch:.1}, its brighter frame at {around:.1}");
        }
    }

    #[test]
    fn exposure_compresses_towards_white_instead_of_clipping() {
        let (gain, knee) = (2f32, EXPOSURE_KNEE);
        // below the knee: the plain gain
        assert_eq!(expose([0.1, 0.2, 0.05], gain, knee), [0.2, 0.4, 0.1]);
        // the source's white lands on white, not past it
        let white = expose([1.0, 1.0, 1.0], gain, knee);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 1e-6), "{white:?}");
        // every brighter tone stays brighter (no flat highlight) and nothing passes white
        let mut last = 0.0;
        for i in 1..=100 {
            let v = expose([i as f32 / 100.0; 3], gain, knee)[0];
            assert!(v > last && v <= 1.0 + 1e-6, "{i}: {v} after {last}");
            last = v;
        }
        // hue kept: the channels keep their ratios
        let c = expose([0.9, 0.45, 0.3], gain, knee);
        assert!((c[1] / c[0] - 0.5).abs() < 1e-5 && (c[2] / c[0] - 1.0 / 3.0).abs() < 1e-5);
        // the identity as the gain approaches 1, and off (knee 0) a plain gain
        let near = expose([0.8, 0.6, 0.95], 1.0001, knee);
        assert!(near.iter().zip([0.8, 0.6, 0.95]).all(|(a, b)| (a - b).abs() < 1e-3), "{near:?}");
        assert_eq!(expose([0.9, 0.9, 0.9], gain, 0.0), [1.8, 1.8, 1.8]);
        // past the source's white (white balance can lift a channel there): still rising, so the order stays, and
        // the identity as the gain approaches 1
        let (a, b) = (expose([1.1; 3], gain, knee)[0], expose([1.3; 3], gain, knee)[0]);
        assert!(1.0 < a && a < b, "{a} {b}");
        let near = expose([1.3, 1.1, 0.9], 1.0001, knee);
        assert!(near.iter().zip([1.3, 1.1, 0.9]).all(|(a, b)| (a - b).abs() < 1e-3), "{near:?}");
        // no kink at the knee: the slope just past it is the gain's
        let (a, b) = (expose([0.25; 3], gain, knee)[0], expose([0.2501; 3], gain, knee)[0]);
        assert!(((b - a) / 0.0001 - gain).abs() < 0.01);
    }

    #[test]
    fn local_tone_sees_the_compressed_luminance_with_or_without_a_mask() {
        // Highlights after a compressing Exposure: a mask with a negligible local Exposure over the whole frame
        // must not change the render (the local tone took the plain gain's luminance without one, the compressed
        // pixel's with one)
        use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
        let src = lightcraft_raster::Rgb32f::from_fn(256, 4, |x, _| [(x as f32 / 255.0).powf(2.2); 3]);
        let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
        s.light.exposure = 1.5;
        s.light.highlights = -60.0;
        let req = crate::RenderRequest::fit(256, 4);
        let plain = crate::render(&src, &SourceInfo::default(), &s, &req).image;
        s.masks.push(Mask {
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: lightcraft_geom::Point::new(0.5, 0.5), rx: 4.0, ry: 4.0, angle: 0.0, feather: 0.0, invert: false },
            }],
            adjust: LocalAdjustments { exposure: 0.001, ..Default::default() },
            ..Default::default()
        });
        let masked = crate::render(&src, &SourceInfo::default(), &s, &req).image;
        let worst = (0..256).map(|x| plain.get(x, 2)[1].abs_diff(masked.get(x, 2)[1])).max().unwrap_or(0);
        assert!(worst <= 2, "a negligible mask moved a tone by {worst} codes");
    }

    #[test]
    fn above_white_from_white_balance_keeps_its_order_under_local_darkening() {
        // a warm white balance lifts a bright JPEG's red past white before Exposure, and a mask darkening the whole
        // frame brings it back below: the shoulder keeps those tones apart, and a tiny Exposure renders like none
        use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, WbMode};
        let src = lightcraft_raster::Rgb32f::from_fn(256, 4, |x, _| [(0.6 + 0.4 * x as f32 / 255.0).powf(2.2); 3]);
        let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
        (s.wb.mode, s.wb.temp) = (WbMode::Custom, 12000.0);
        s.masks.push(Mask {
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: lightcraft_geom::Point::new(0.5, 0.5), rx: 4.0, ry: 4.0, angle: 0.0, feather: 0.0, invert: false },
            }],
            adjust: LocalAdjustments { exposure: -1.5, ..Default::default() },
            ..Default::default()
        });
        let row = |s: &mut DevelopSettings, ev: f64| {
            s.light.exposure = ev;
            let r = crate::render(&src, &SourceInfo::default(), s, &crate::RenderRequest::fit(256, 4));
            (0..256).map(|x| r.image.get(x, 2)).collect::<Vec<_>>()
        };
        let (zero, tiny, up) = (row(&mut s, 0.0), row(&mut s, 0.01), row(&mut s, 0.5));
        let worst = zero.iter().zip(&tiny).flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c]))).max().unwrap_or(0);
        assert!(worst <= 2, "a tiny Exposure moved a tone by {worst} codes");
        // the brightest quarter (red past white after the white balance) stays a gradient after the darkening
        let red: Vec<u8> = up[192..].iter().map(|p| p[0]).collect();
        assert!(red.windows(2).all(|p| u16::from(p[1]) + 1 >= u16::from(p[0])), "{red:?}");
        assert!(red.last().copied().unwrap_or(0) > red[0].saturating_add(8), "flattened: {red:?}");
    }

    #[test]
    fn only_v22_brightening_a_display_source_compresses() {
        let knee = |p: Process, raw: bool, ev: f64| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            s.light.exposure = ev;
            let frame = crate::geometry::Frame::new(64, 8, &s, false);
            let info = SourceInfo { raw, ..Default::default() };
            FinishParams::new(FinishParamsInput {
                settings: &s,
                frame: &frame,
                info: &info,
                image_size: (64, 8),
                px_per_long: 64.0,
                air_pre: 0.0,
                hs_range: None,
                space: OutputSpace::Srgb,
                draft: false,
                profile_look_applied: false,
            })
            .expo_knee
        };
        assert_eq!(knee(Process::V22, false, 1.0), EXPOSURE_KNEE);
        assert_eq!(knee(Process::V22, true, 1.0), 0.0, "raws keep their tone curve's roll-off");
        // (the knee is on for a local Exposure too: a gain of 1 or less is a plain gain in `exposure_scale`)
        assert_eq!(knee(Process::V22, false, -1.0), EXPOSURE_KNEE);
        assert_eq!(expose([0.9; 3], 0.5, EXPOSURE_KNEE), [0.45; 3], "darkening is a plain gain");
        for p in Process::ALL.into_iter().filter(|p| *p < Process::V22) {
            assert_eq!(knee(p, false, 1.0), 0.0, "{p:?} keeps its plain gain");
        }
    }

    #[test]
    fn a_local_exposure_brush_keeps_the_highlights_too() {
        // a mask over the whole frame brightening a display-referred ramp by +1.5 EV, Exposure at 0: V19 turns the
        // upper part flat white, V22 keeps it a gradient
        use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
        let src = lightcraft_raster::Rgb32f::from_fn(256, 4, |x, _| [(x as f32 / 255.0).powf(2.2); 3]);
        let row = |p: Process| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            s.masks.push(Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Radial {
                        center: lightcraft_geom::Point::new(0.5, 0.5),
                        rx: 4.0,
                        ry: 4.0,
                        angle: 0.0,
                        feather: 0.0,
                        invert: false,
                    },
                }],
                adjust: LocalAdjustments { exposure: 1.5, ..Default::default() },
                ..Default::default()
            });
            let r = crate::render(&src, &SourceInfo::default(), &s, &crate::RenderRequest::fit(256, 4));
            (0..256).map(|x| r.image.get(x, 2)[1]).collect::<Vec<u8>>()
        };
        let (before, v22) = (row(Process::V19), row(Process::V22));
        let white = |r: &[u8]| r.iter().filter(|v| **v >= 254).count();
        assert!(white(&before) > 80 && white(&v22) * 4 < white(&before), "flat white: V19 {}, V22 {}", white(&before), white(&v22));
        assert!(v22.windows(2).all(|p| u16::from(p[1]) + 1 >= u16::from(p[0])), "V22 stays a ramp: {v22:?}");
    }

    #[test]
    fn a_brightened_jpeg_keeps_its_highlights() {
        // a display-referred ramp from black to white at +1.5 EV: V19 turns its whole upper part flat white, V22
        // keeps it a gradient up to white, and both treat the darks alike
        let src = lightcraft_raster::Rgb32f::from_fn(256, 4, |x, _| [(x as f32 / 255.0).powf(2.2); 3]);
        let row = |p: Process| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            s.light.exposure = 1.5;
            let r = crate::render(&src, &SourceInfo::default(), &s, &crate::RenderRequest::fit(256, 4));
            (0..256).map(|x| r.image.get(x, 2)[1]).collect::<Vec<u8>>()
        };
        let (before, v22) = (row(Process::V19), row(Process::V22));
        let white = |r: &[u8]| r.iter().filter(|v| **v >= 254).count();
        assert!(white(&before) > 80 && white(&v22) * 4 < white(&before), "flat white: V19 {}, V22 {}", white(&before), white(&v22));
        // (8-bit output is dithered: one code of slack)
        assert!(v22.windows(2).all(|p| u16::from(p[1]) + 1 >= u16::from(p[0])), "V22 stays a ramp: {v22:?}");
        assert!((0..60).all(|x| before[x].abs_diff(v22[x]) <= 1), "the darks move alike");
    }

    /// Every process before V13, which renders global Shadows, negative Texture and the Global wheel as before.
    fn before_v13() -> impl Iterator<Item = Process> {
        Process::ALL.into_iter().filter(|p| *p < Process::V13)
    }

    #[test]
    fn hdr_chroma_keeps_a_small_last_scale_on_saturated_rays() {
        let knots = std::array::from_fn(|i| [(i + 1) as f32 / 33.0; 2]);
        let mut k = [4.0; 8];
        k[7] = 1e-7;
        let curve = crate::tone::CameraTone::new(knots).unwrap().with_chroma(k).unwrap();
        let tone = ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, 4.0);
        // Signed wide-gamut RGB with very little luminance. At the final knot,
        // 4 + (1e-7 - 4) rounds to zero and loses the red contribution.
        let ray = [1e6, -1e6 * (0.2627 / 0.678), 0.0];
        let bound = ChromaBound::new(&tone);
        let at = |o| monotone_chroma(&tone, &bound, ray, o, 4.0, false);
        for space in OutputSpace::ALL {
            let m = space.from_working();
            let shown = |o| gamut_map_to(mul3(&m, at(o)), space.luma(), 4.0).0;
            let mut prev = shown(0.75);
            for i in 1..=256 {
                let c = shown(0.75 + i as f32 / 512.0);
                assert!(prev.iter().zip(c).all(|(a, b)| b >= a - 2e-6), "{space:?} {i}: {prev:?} to {c:?}");
                prev = c;
            }
        }
        assert!((at(1.0)[0] - 1.1).abs() < 1e-6);
    }

    #[test]
    fn chroma_preserves_valid_scales_and_bounds_the_whole_interval() {
        let knots = std::array::from_fn(|i| [(i + 1) as f32 / 33.0; 2]);
        let curve = crate::tone::CameraTone::new(knots).unwrap();
        // A rising scale with the minimum of q(t) - rise*t strictly between
        // nodes. Checking the knots alone would leave a reversal here.
        let curve = curve.with_chroma([0.6, 0.6, 0.6, 0.6, 0.7, 1.0, 0.1, 1.3]).unwrap();
        let tone = ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, 4.0);
        let bound = ChromaBound::new(&tone);
        let spaces = OutputSpace::ALL.map(|space| (space, space.from_working(), space.luma()));
        for rgb in [[1.0, 1.0, 0.1], [1.0, 0.4, 0.2], [0.1, 0.2, 1.0], [1.0, 0.1, -0.1], [0.98, 1.0, 1.01]] {
            let ray = rgb.map(|v| v / luminance_2020(rgb) - 1.0);
            let mut previous = [[0.0f32; 3]; OutputSpace::ALL.len()];
            for i in 0..=4096 {
                let o = i as f32 / 1024.0;
                let c = monotone_chroma(&tone, &bound, ray, o, 4.0, false);
                for ((space, m, luma), prev) in spaces.iter().zip(&mut previous) {
                    let out = gamut_map_to(mul3(m, c), *luma, 4.0).0;
                    assert!(prev.iter().zip(out).all(|(a, b)| b >= a - 4e-6), "{rgb:?} {space:?} at {o}: {prev:?} to {out:?}");
                    *prev = out;
                }
                assert!((luminance_2020(c) - o).abs() < 2e-6);
                if rgb[0] == 0.98 && o < 3.5 {
                    for (v, r) in c.into_iter().zip(ray) {
                        assert!((v - o * (1.0 + r * tone.chroma_scale(o))).abs() < 1e-6);
                    }
                }
            }
        }
    }

    /// The search visits a few t per interval; its result is the greatest q under
    /// the rule over every t, never above the fit, and the fit for a constant k.
    #[test]
    fn chroma_envelope_matches_a_dense_search_over_every_t() {
        let scale = |k: &[f32; 8], t: f32| {
            let i = (t as usize).min(6);
            let f = t.min(7.0) - i as f32;
            (1.0 - f) * k[i] + f * k[i + 1]
        };
        let fits = [
            [1.15, 1.1, 1.05, 1.0, 0.9, 0.55, 0.45, 0.8],
            [1.0, 1.0, 1.0, 1.0, 1.0, 0.9, 0.2, 0.1],
            [0.6, 0.6, 0.6, 0.6, 0.7, 1.0, 0.1, 1.3],
            [0.2, 2.0, 0.3, 1.8, 0.2, 1.5, 0.1, 0.0],
            [0.7; 8],
        ];
        for k in fits {
            // past the last node no t adds a bound
            let grid: Vec<(f32, f32)> = (0..=14_000).map(|i| i as f32 / 2000.0).map(|t| (t, scale(&k, t))).collect();
            // the peak in node units: SDR and 2 stops of HDR
            for p in [7.0f32, 28.0] {
                for (rise, fall) in [(0.6, 0.4), (1.1, 1.0), (2.5, 0.2)] {
                    for j in 1..40 {
                        let x = p * j as f32 / 40.0;
                        let fit = x * scale(&k, x);
                        let dense = grid.iter().fold(fit, |q, &(t, kt)| {
                            if t <= x {
                                q.min((t * kt + (x - t) * rise).max(x * kt))
                            } else if t < p {
                                q.min((t * kt + (t - x) * fall).max((p - x) * (t * kt) / (p - t)))
                            } else {
                                q
                            }
                        });
                        let q = chroma_envelope(&k, fit, x, p, rise, fall);
                        assert!(q <= fit && q <= dense + 1e-4 && q >= dense - 5e-3, "{k:?} {p} {rise} {fall} at {x}: {q} vs {dense}");
                        if k == [0.7; 8] {
                            assert!(q >= fit - 1e-5 * fit, "constant scale at {x}: {q} vs {fit}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn separable_vignette_matches_the_direct_formula() {
        let (vx, vy, vw, vh) = (0.0f32, 0.0f32, 61.0f32, 41.0f32);
        let (mut zero, mut mid, mut one) = (false, false, false);
        let vigs = [(2.0, 1.0, 0.25, 0.6), (2.0, 0.5, 0.3, 0.8), (5.0, 1.0, 0.3, 0.5), (5.0, 0.0, 0.4, 0.7)];
        for aspect in [1.5f32, 0.6] {
            for (power, aspect_mix, start, width) in vigs {
                let v = Vig {
                    amount: -0.5,
                    start,
                    width,
                    aspect_mix,
                    power,
                    highlights: 0.0,
                    style: VignetteStyle::default(),
                    paint_flat: false,
                    keep_headroom: false,
                };
                let f = VigFalloff::new(&v, aspect);
                for y in 0..vh as usize {
                    for x in 0..vw as usize {
                        let u = (vx + x as f32 + 0.5) / vw * 2.0 - 1.0;
                        let vv = (vy + y as f32 + 0.5) / vh * 2.0 - 1.0;
                        let sx = 1.0 + (aspect - 1.0) * v.aspect_mix;
                        let sy = 1.0 + (1.0 / aspect - 1.0) * v.aspect_mix;
                        let (ax, ay) = ((u * sx.max(1.0) / sx.max(sy)).abs(), (vv * sy.max(1.0) / sx.max(sy)).abs());
                        let dist = (ax.powf(v.power) + ay.powf(v.power)).powf(1.0 / v.power);
                        let t_ref = smooth(v.start, v.start + v.width, dist);
                        let t = f.falloff(f.axis(u, true) + f.axis(vv, false));
                        assert!((t - t_ref).abs() < 1e-4, "{power} {aspect} at {x},{y}: {t} vs {t_ref}");
                        zero |= t == 0.0;
                        one |= t == 1.0;
                        mid |= t > 0.0 && t < 1.0;
                    }
                }
            }
        }
        assert!(zero && mid && one, "the grid covers the whole falloff");
    }

    #[test]
    fn tone_sliders_ease_off_from_v13_only() {
        for v in [-100.0, -52.0, 0.0, 13.0, 100.0, 250.0] {
            for p in before_v13() {
                assert_eq!(tone_slider(v, SHADOWS_EASE, p), (v / 100.0) as f32, "{p:?} keeps the linear amount");
            }
        }
        let v13 = |v: f64| tone_slider(v, SHADOWS_EASE, Process::V13);
        assert_eq!(v13(0.0), 0.0);
        assert!((v13(1.0) - 0.01).abs() < 2e-4, "slope 1 at 0");
        // eases off more as the amount grows: a small amount keeps most of the linear strength, a full one less
        let share = |v: f64| v13(v) / (v / 100.0) as f32;
        assert!(share(10.0) < 1.0 && share(10.0) > share(52.0) && share(52.0) > share(100.0) && share(100.0) > 0.0);
        assert_eq!(v13(-100.0), -v13(100.0), "symmetric");
        assert_eq!(v13(250.0), v13(100.0), "clamped to the slider's range");
        assert_eq!(v13(f64::NAN), 0.0);
        let mut last = -1.0;
        for i in -100..=100 {
            let y = v13(i as f64);
            assert!(y > last, "monotonic at {i}");
            last = y;
        }
    }

    #[test]
    fn v22_takes_the_shadows_amount_linearly_again() {
        for v in [-100.0, -52.0, 0.0, 13.0, 100.0] {
            assert_eq!(tone_slider(v, SHADOWS_EASE, Process::V22), (v / 100.0) as f32);
            // V18 and V19 keep the easing that 0.23.0 shipped them with (#7576)
            assert_eq!(tone_slider(v, SHADOWS_EASE, Process::V19), tone_slider(v, SHADOWS_EASE, Process::V13));
        }
        assert!(tone_slider(100.0, SHADOWS_EASE, Process::V19) < tone_slider(100.0, SHADOWS_EASE, Process::V22));
    }

    #[test]
    fn v13_eases_negative_texture_only() {
        for v in [-100.0, -27.0, 0.0, 35.0] {
            for p in before_v13() {
                assert_eq!(texture_slider(v, p), (v / 100.0) as f32, "{p:?} keeps the linear amount");
            }
        }
        let (eased, linear) = (texture_slider(-27.0, Process::V13), -0.27f32);
        assert!(eased < 0.0 && eased > linear, "a negative Texture still smooths, less: {eased}");
        assert_eq!(texture_slider(35.0, Process::V13), 0.35, "positive amounts unchanged");
        assert_eq!(texture_slider(0.0, Process::V13), 0.0);
    }

    #[test]
    fn v13_shadows_lift_less_than_v10() {
        let src = lightcraft_raster::Rgb32f::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
        let mean = |p: Process, shadows: f64| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            s.light.shadows = shadows;
            let r = crate::render(&src, &SourceInfo::default(), &s, &crate::RenderRequest::fit(64, 8));
            r.image.data.iter().take(24).map(|px| px[1] as f32).sum::<f32>() / 24.0
        };
        let (base, v10, v13) = (mean(Process::V13, 0.0), mean(Process::V10, 80.0), mean(Process::V13, 80.0));
        assert!(v13 > base && v13 < v10, "Shadows still lifts the darks, less than V10: none {base}, V10 {v10}, V13 {v13}");
        assert_eq!(mean(Process::V10, 0.0), base, "without Shadows V13 renders as V10");
    }

    #[test]
    fn a_render_takes_the_eased_shadows_and_linear_highlights() {
        let params = |p: Process, highlights: f64, shadows: f64| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            (s.light.highlights, s.light.shadows) = (highlights, shadows);
            let frame = crate::geometry::Frame::new(64, 8, &s, false);
            let info = SourceInfo::default();
            let fp = FinishParams::new(FinishParamsInput {
                settings: &s,
                frame: &frame,
                info: &info,
                image_size: (64, 8),
                px_per_long: 64.0,
                air_pre: 0.0,
                hs_range: None,
                space: OutputSpace::Srgb,
                draft: false,
                profile_look_applied: false,
            });
            (fp.hl, fp.sh)
        };
        for (highlights, shadows) in [(0.0, 52.0), (-100.0, 100.0), (-48.0, 0.0)] {
            let linear = ((highlights / 100.0) as f32, (shadows / 100.0) as f32);
            assert_eq!(params(Process::V13, highlights, shadows), (linear.0, tone_slider(shadows, SHADOWS_EASE, Process::V13)));
            for p in before_v13() {
                assert_eq!(params(p, highlights, shadows), linear, "{p:?} {highlights}/{shadows}");
            }
        }
    }

    #[test]
    fn curve_luts_keep_1024_entries_when_composing_master_and_channel_curves() {
        let c = ToneCurve {
            highlights: -25.0,
            shadows: 20.0,
            master: vec![Point::new(0.0, 0.04), Point::new(0.5, 0.56), Point::new(1.0, 0.96)],
            red: vec![Point::new(0.0, 0.0), Point::new(0.4, 0.46), Point::new(1.0, 1.0)],
            blue: vec![Point::new(0.0, 0.0), Point::new(0.6, 0.54), Point::new(1.0, 1.0)],
            ..ToneCurve::default()
        };
        let luts = curve_luts(&c).expect("active curves");
        for lut in &luts {
            assert_eq!(lut.v.len(), 1024);
        }
        let param = crate::curve::ParametricCurve::new(&c).to_lut();
        let master = MonotoneCurve::new(&[(0.0, 0.04), (0.5, 0.56), (1.0, 0.96)]).to_lut(1024);
        let red = MonotoneCurve::new(&[(0.0, 0.0), (0.4, 0.46), (1.0, 1.0)]).to_lut(1024);
        let blue = MonotoneCurve::new(&[(0.0, 0.0), (0.6, 0.54), (1.0, 1.0)]).to_lut(1024);
        let x = 512.0 / 1023.0;
        let base_mid = master.eval(param.eval(x));
        assert!((luts[1].v[512] - base_mid).abs() < 1e-4, "green/master-only mismatch");
        assert!((luts[0].v[512] - red.eval(base_mid)).abs() < 1e-3, "red composition mismatch");
        assert!((luts[2].v[512] - blue.eval(base_mid)).abs() < 1e-3, "blue composition mismatch");
        assert!((luts[0].v[512] - luts[1].v[512]).abs() > 0.01, "red must differ from master");
        assert!((luts[2].v[512] - luts[1].v[512]).abs() > 0.01, "blue must differ from master");
    }

    #[test]
    fn a_straight_point_curve_with_its_ends_moved_in_holds_flat_past_them() {
        // On the diagonal, but from (0.2, 0.2) to (0.8, 0.8): darker than 0.2 is held at 0.2, and
        // lighter than 0.8 at 0.8, as the curve is drawn. Not a linear curve.
        let ends = vec![Point::new(0.2, 0.2), Point::new(0.8, 0.8)];
        let c = ToneCurve { master: ends.clone(), ..ToneCurve::default() };
        let luts = curve_luts(&c).expect("ends moved in change the picture");
        assert!((luts[1].v[0] - 0.2).abs() < 1e-3, "black held at 0.2: {}", luts[1].v[0]);
        assert!((luts[1].v[1023] - 0.8).abs() < 1e-3, "white held at 0.8: {}", luts[1].v[1023]);
        // On a channel too.
        let c = ToneCurve { red: ends, ..ToneCurve::default() };
        let luts = curve_luts(&c).expect("ends moved in change the picture");
        assert!((luts[0].v[0] - 0.2).abs() < 1e-3);
        assert!(luts[1].v[0].abs() < 1e-3, "green untouched");
        // Points on the diagonal that reach both corners are linear.
        let c = ToneCurve { master: vec![Point::new(0.0, 0.0), Point::new(0.5, 0.5), Point::new(1.0, 1.0)], ..ToneCurve::default() };
        assert!(curve_luts(&c).is_none());
    }

    #[test]
    fn shared_tone_and_finish_match_pinned_legacy_values_at_neutral_highlights_and_channel_edges() {
        let disp = ToneMap::display(0.0, 0.0, 0.0);
        assert_eq!(disp.apply(0.0), 0.0);
        assert!((disp.apply(0.18) - 0.18).abs() < 2e-3);
        assert!((disp.apply(1.0) - 1.0).abs() < 2e-3);

        let roll = ToneMap::rolloff_hdr(20.0, 30.0, -10.0, 1.0);
        let (y_neutral, y_hi1, y_hi4) = (roll.apply(0.18), roll.apply(1.0), roll.apply(4.0));
        assert!(y_neutral.is_finite() && y_hi1 > y_neutral && y_hi4 > y_hi1 && y_hi4 <= 1.0);

        let lim = sharpen_limit(50.0);
        assert!((lim - 0.03 * 50f32.sqrt()).abs() < 1e-6);
        let st = sharpen_term(0.1, lim, 0.5);
        assert!(st.is_finite() && st > 0.0);

        let (mapped, t) = gamut_map_to([1.6, 0.05, 0.02], [0.2627, 0.6780, 0.0593], 1.0);
        assert!(t < GAMUT_WARN && mapped.iter().all(|&c| (0.0..=1.0).contains(&c)));
        assert!(mapped[0] > mapped[1] && mapped[1] >= mapped[2]);

        // Pinned real render covering neutral (0.18), highlights (4.0), and channel edges.
        let mut src = lightcraft_raster::Rgb32f::filled(8, 8, [0.18, 0.18, 0.18]);
        for x in 0..8 {
            src.data[x] = [4.0, 4.0, 4.0]; // row 0: highlight
            src.data[8 + x] = [1.6, 0.05, 0.02]; // row 1: red edge
            src.data[16 + x] = [0.01, 1.5, 0.02]; // row 2: green edge
            src.data[24 + x] = [0.02, 0.05, 1.8]; // row 3: blue edge
        }
        // the legacy pipeline: from V22 Highlights scales with the frame's tonal range (`crate::hs_range`), which
        // this 8 px chart barely has, so -30 no longer pulls the green edge out of the clip
        let mut s = DevelopSettings { process: Process::V16.version(), ..Default::default() };
        s.light.highlights = -30.0;
        s.light.shadows = 20.0;
        s.curve.master = vec![Point::new(0.0, 0.04), Point::new(0.5, 0.56), Point::new(1.0, 0.96)];
        s.curve.red = vec![Point::new(0.0, 0.0), Point::new(0.4, 0.46), Point::new(1.0, 1.0)];
        s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.6, 0.54), Point::new(1.0, 1.0)];
        s.curve.refine_saturation = 25.0;
        s.detail.sharpen_amount = 40.0;
        s.vignette.amount = -20.0;
        s.grain.amount = 15.0;
        let out = crate::render(&std::sync::Arc::new(src), &SourceInfo::default(), &s, &crate::RenderRequest::fit(8, 8)).image;
        let px = |row: usize, col: usize| out.data[row * 8 + col];
        let (hi, r_edge, g_edge, b_edge, neutral) = (px(0, 4), px(1, 4), px(2, 4), px(3, 4), px(5, 4));
        assert!(hi[0] > neutral[0] && hi[1] > neutral[1] && hi[2] > neutral[2]);
        assert!(r_edge[0] > r_edge[1] && r_edge[0] > r_edge[2]);
        assert!(g_edge[1] > g_edge[0] && g_edge[1] > g_edge[2]);
        assert!(b_edge[2] > b_edge[0] && b_edge[2] > b_edge[1]);
    }

    /// Both V52 peak maps, as the pipeline calls them: the output map and the tone step.
    fn peak_maps(c: [f32; 3], peak: f32) -> [[f32; 3]; 2] {
        let y = luminance_2020(c);
        [fit_peak(c, lightcraft_color::LUMA_2020, y, peak), fit_peak_hue(c, y, peak, keep_sat(c))]
    }

    #[test]
    fn fit_peak_is_continuous_at_the_peak_and_stays_under_it() {
        for peak in [1.0f32, 4.0] {
            for rest in [[0.0, 0.0], [0.1, 0.05], [0.6, 0.3], [0.99, 0.98]] {
                for map in 0..2 {
                    let at = |mx: f32| peak_maps([mx, rest[0] * peak, rest[1] * peak], peak)[map];
                    let (under, over) = (at(peak * 0.9999), at(peak * 1.0001));
                    assert!(under.iter().zip(over).all(|(a, b)| (a - b).abs() < peak * 1e-3), "{map} {peak} {rest:?}: {under:?} to {over:?}");
                    for i in 1..=64 {
                        let out = at(peak * (1.0 + i as f32 / 4.0));
                        assert!(out.iter().all(|&v| v <= peak * 1.000_01), "{map} {peak} {rest:?} {i}: {out:?}");
                    }
                }
            }
        }
    }

    /// #7541 review: a tone curve applied per channel gives a luminance `y` that isn't the colour's own.
    #[test]
    fn fit_peak_hue_is_continuous_at_the_peak_after_a_per_channel_curve() {
        for rest in [[0.082, 0.063], [0.35, 0.02], [0.03, 0.9]] {
            for off in [0.8, 1.2, 1.5] {
                let at = |mx: f32| {
                    let c = [mx, rest[0], rest[1]];
                    fit_peak_hue(c, luminance_2020(c) * off, 1.0, 1.0)
                };
                let (under, over) = (at(0.9999), at(1.0001));
                assert!(under.iter().zip(over).all(|(a, b)| (a - b).abs() < 2e-3), "{rest:?} x{off}: {under:?} to {over:?}");
            }
        }
    }

    #[test]
    fn fit_peak_hue_does_not_jump_past_the_peak_after_a_per_channel_curve() {
        for rest in [[0.082, 0.063], [0.35, 0.02], [0.5, 0.1]] {
            for off in [0.8, 1.2, 1.5] {
                let at = |mx: f32| {
                    let c = [1.0, rest[0], rest[1]].map(|v| v * mx);
                    fit_peak_hue(c, luminance_2020(c) * off, 1.0, 1.0)
                };
                // the brightest channel from just past the peak to 1.6 times it, in steps so fine that only a jump, not
                // a steep slope, moves a channel by the limit
                let mut last = at(1.0001);
                for i in 1..=12_000 {
                    let out = at(1.0001 + i as f32 * 0.00005);
                    assert!(last.iter().zip(out).all(|(a, b)| (a - b).abs() < 0.01), "{rest:?} x{off} step {i}: {last:?} to {out:?}");
                    last = out;
                }
            }
        }
    }

    #[test]
    fn fit_peak_keeps_less_saturation_the_further_past_the_peak() {
        let saturation = |c: [f32; 3]| (c[0] - c[2]) / c[0];
        for map in 0..2 {
            let at = |stops: f32| saturation(peak_maps([1.0, 0.05, 0.02].map(|v| v * 2f32.powf(stops)), 1.0)[map]);
            assert!(at(1.0) < at(0.25) - 0.01, "{map}");
            assert!(at(2.0) < at(1.0) - 0.01, "{map}");
        }
    }

    #[test]
    fn fit_peak_takes_no_more_luminance_than_its_budget() {
        // red, orange, yellow, green, blue, magenta
        for ratios in [[1.0, 0.03, 0.02], [1.0, 0.35, 0.02], [1.0, 0.9, 0.02], [0.03, 1.0, 0.05], [0.02, 0.05, 1.0], [1.0, 0.03, 0.9]] {
            for peak in [1.0f32, 4.0] {
                for (map, budget) in [OUTPUT_LOSS, TONE_LOSS].into_iter().enumerate() {
                    let mut brightest = 0.0f32;
                    // the brightest channel from the peak to four stops past it
                    for i in 0..=64 {
                        let c = ratios.map(|v| v * peak * 2f32.powf(i as f32 / 16.0));
                        let out = luminance_2020(peak_maps(c, peak)[map]);
                        let y = luminance_2020(c).min(peak);
                        assert!(out >= y * (1.0 - budget) - peak * 1e-4, "{map} {ratios:?} step {i}: {out} of {y}");
                        assert!(out >= brightest - peak * 1e-4, "{map} {ratios:?} step {i}: {out} after {brightest}");
                        brightest = brightest.max(out);
                    }
                }
            }
        }
    }

    #[test]
    fn grain_noise_is_finite_for_degenerate_coordinates() {
        for (x, y) in [(f32::NAN, 1.0), (1.0, f32::INFINITY), (f32::NEG_INFINITY, f32::NAN)] {
            assert_eq!(grain_noise(x, y, 7), 0.0);
        }
    }

    #[test]
    fn refine_saturation_restores_the_pre_curve_saturation() {
        let before = [0.5, 0.3, 0.2];
        let after = [0.7, 0.35, 0.15]; // a contrasty curve: more saturated
        assert_eq!(refine_saturation(before, after, 1.0), after);
        let r = refine_saturation(before, after, 0.0);
        let sat = |e: [f32; 3]| (e[0] - e[2]) / (0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2]);
        assert!((sat(r) - sat(before)).abs() < 1e-4, "{r:?}");
        let half = refine_saturation(before, after, 0.5);
        assert!(sat(half) > sat(before) && sat(half) < sat(after));
        // luma is kept
        let y = |e: [f32; 3]| 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
        assert!((y(r) - y(after)).abs() < 1e-5);
    }

    #[test]
    fn srgb_table_matches_the_exact_curve() {
        let lut = srgb_lut();
        let mut worst = 0.0f32;
        for i in 0..=200_000 {
            // dense near black, where the curve bends most
            let v = (i as f32 / 200_000.0).powi(3);
            worst = worst.max((encode_srgb(lut, v) - linear_to_srgb(v)).abs());
        }
        assert!(worst < 2e-5, "{worst}");
        assert_eq!(encode_srgb(lut, -1.0), 0.0);
        assert!((encode_srgb(lut, 2.0) - 1.0).abs() < 1e-6);
    }

    /// Verifies 8x8 Bayer dithering preserves endpoints, exact 8-bit quantization steps, and fractional levels.
    #[test]
    fn bayer_dithering_preserves_extremes_and_dithers_smoothly() {
        for y in 0..8 {
            for x in 0..8 {
                let d = bayer_dither_offset(x, y);
                // Zero is strictly 0 across all dither offsets
                assert_eq!(enc(0.0, d), 0);
                // One is strictly 255 across all dither offsets
                assert_eq!(enc(1.0, d), 255);
                // Exact 8-bit quantization steps have zero spatial noise
                for k in 0..=255 {
                    assert_eq!(enc(k as f32 / 255.0, d), k);
                }
            }
        }

        // Fractional level: 128.5 / 255.0 should dither equally between 128 and 129
        let v = 128.5 / 255.0;
        let mut sum = 0u32;
        let mut count_128 = 0;
        let mut count_129 = 0;
        for y in 0..8 {
            for x in 0..8 {
                let val = enc(v, bayer_dither_offset(x, y));
                sum += val as u32;
                if val == 128 {
                    count_128 += 1;
                } else if val == 129 {
                    count_129 += 1;
                }
            }
        }
        assert_eq!(count_128, 32);
        assert_eq!(count_129, 32);
        assert_eq!(sum, 32 * 128 + 32 * 129);

        // Fractional highlight level: 254.5 / 255.0 should dither equally between 254 and 255
        let v = 254.5 / 255.0;
        let mut sum_hl = 0u32;
        let mut count_254 = 0;
        let mut count_255 = 0;
        for y in 0..8 {
            for x in 0..8 {
                let val = enc(v, bayer_dither_offset(x, y));
                sum_hl += val as u32;
                if val == 254 {
                    count_254 += 1;
                } else if val == 255 {
                    count_255 += 1;
                }
            }
        }
        assert_eq!(count_254, 32);
        assert_eq!(count_255, 32);
        assert_eq!(sum_hl, 32 * 254 + 32 * 255);
    }
}
