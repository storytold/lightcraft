//! Lightroom's global tone on Apple ProRAW (process V17).
//!
//! Apple ProRAW's DNG `ProfileToneCurve` is applied to RGB instead of luminance: in linear ProPhoto
//! RGB, the curve maps the largest and smallest channel, and the middle channel keeps its relative
//! position between them, so the hue holds and a contrasty curve saturates as it does in Lightroom.
//! Lightroom Classic's own global tone sits around it as closed-form operators with a few
//! coefficients each, fitted to Lightroom Classic 15.6 renders of a synthetic chart carrying a CC0
//! iPhone 12 Pro ProRAW's colour tags (its `ProfileToneCurve` swapped for an identity curve, so the
//! renders show Lightroom's operators themselves: a 46-patch grey ramp per setting), and Highlights /
//! Shadows to renders of the photo itself. Residuals are log2 RMS over the measured patches; "ΔE" is
//! how far the photo's mean CIEDE2000 to Lightroom's render moves from that of the measured
//! responses themselves, sampled on a grid (over its 91 reference renders, 1.176 → 1.178).
//!
//! Lightroom's chain, every stage hue-preserving in linear ProPhoto unless noted:
//! 1. a base operator on the scene-linear value after BaselineExposure + Exposure (a toe and a
//!    highlight shoulder, both depending on that total exposure: Exposure is not a plain gain):
//!    [`lr_base`];
//! 2. Highlights and Shadows, local ([`LrHs`]: measured on display values, carried back through
//!    the profile curve when Whites / Blacks follow, see [`ProRawMap::apply_rgb_hs`]);
//! 3. Whites ([`lr_whites`]), then Blacks ([`lr_blacks`]), as maps of the base output. Where they
//!    flatten tones (Whites < 0, Blacks > 0) Lightroom keeps the channel ratios (a luminance gain)
//!    instead: [`lr_wb_ratio`];
//! 4. the profile tone curve;
//! 5. Contrast ([`lr_contrast`]), as a map of display values after the curve (the same map at
//!    every exposure), adapting to the image ([`lr_key`]).
//!
//! Whites / Blacks were measured at the file's own exposure; at other exposures Lightroom's maps
//! shift somewhat (up to ~0.1 log2 on average at ±1 EV). The order of 2–5 comes from pairs of
//! sliders on the photo: each pair's combined render follows from the single ones in this order
//! only. Only Apple ProRAW was measured, so only it takes this chain ([`active`]), and only from
//! process V17: earlier processes keep the camera-curve path (`docs/process-versions.md`). An HDR
//! render keeps the chain up to white and lifts the highlights past it as it does a camera curve
//! (`camera_hdr_lift`), so its midtones match the SDR render.

use lightcraft_develop::{DevelopSettings, Process};

use crate::SourceInfo;
use crate::light_v3::{PRO_Y, prophoto_matrices};
use crate::tone::{GREY, LUT_MAX_EV, LUT_MIN_EV, LUT_N};

/// Knots of the evaluation grid [`LrLocal`] samples Highlights / Shadows on, from [`LR_KNOT0`] in
/// steps of [`LR_KNOT_STEP`] (log2 display luminance); the GPU reads the same grid.
pub const LR_KNOTS: usize = 105;
pub const LR_KNOT0: f32 = -12.0;
pub const LR_KNOT_STEP: f32 = 0.125;
/// Reference amount of the Highlights / Shadows curves (the photo was rendered at ±60; the change
/// scales linearly with the amount).
pub const LR_REF_LOCAL: f32 = 60.0;
/// Gaussian σ of the Highlights / Shadows neighbourhood, as a fraction of the long edge.
pub const LR_CONTEXT_SIGMA: f32 = 0.064;
/// Floor (log2) of the luminance statistic Contrast adapts to ([`lr_key`]).
pub const LR_KEY_FLOOR: f32 = -8.0;
/// The percentile of log2 luminance Contrast adapts to ([`lr_key`]): the photo's Contrast ±50 at
/// Exposure −1 / 0 / +1 matches at keys −3.9…−4.5 (mean: −3.42, 33rd percentile: −4.08).
pub const LR_KEY_PERCENTILE: f32 = 0.33;
/// The keys Contrast was measured at (charts on backgrounds from near black to near white); its
/// pivot holds its end values beyond them.
const LR_KEY_RANGE: (f32, f32) = (LR_KEY_FLOOR, -0.47);
/// The total exposures (EV) the base operator was measured at; its coefficients hold their end
/// values beyond them (the exposure itself still applies).
const LR_EV_RANGE: (f32, f32) = (-2.302, 1.698);
/// Most knots a [`ProRawTone`] holds; Apple ProRAW's `ProfileToneCurve` is sampled at this many
/// (within 0.03 L* of its 257-point curve).
pub const PRORAW_TONE_KNOTS: usize = 128;

/// Whether `s` renders `info` in Lightroom's tone chain, and the source's curve if so: Apple ProRAW
/// ([`SourceInfo::proraw`]), a raw, from process V17.
pub fn active<'a>(s: &DevelopSettings, info: &'a SourceInfo) -> Option<&'a ProRawTone> {
    if s.process.process() >= Process::V17 && info.raw { info.proraw.as_deref() } else { None }
}

// The existing camera HDR shoulder, applied only to the ProRAW chain's output. The shared
// camera tone map is still used unchanged for every other render.
fn camera_hdr_lift(whites: f64, peak: f32, ev: f32) -> f32 {
    const FROM_EV: f32 = 1.5;
    let top = (2.9 - 1.6 * (whites as f32 / 100.0) + peak.log2() + 1.0).max(FROM_EV + 0.5);
    let t = ((ev - FROM_EV) / (top - FROM_EV)).clamp(0.0, 1.0);
    (peak - 1.0) * (t * t * (3.0 - 2.0 * t))
}

/// ln(1 + eˣ), without overflow.
#[inline]
fn softplus(x: f32) -> f32 {
    x.max(0.0) + (-x.abs()).exp().ln_1p()
}

#[inline]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// Lightroom's base operator: scene-linear `x` (after all exposure) → its output at total exposure
/// `ev` (BaselineExposure + Exposure).
///
/// With l = log2 x and e = `ev` (clamped to the measured −2.3…+1.7 EV):
/// - a shoulder above the knee K(e): s = l − a(e)·d², d = min(max(l − K, 0), 1/(2a)) (past its flat
///   top the curve rises again as a gain, so it stays increasing up to white), with K a cubic in e
///   and a(e) = (a₀ + a₁e + a₂e²)·smoothstep((e + 1.0) / 0.5): no shoulder below −1 EV, a growing
///   one above;
/// - a toe subtracting a power of the result: y = 2ˢ − 2^(t(e) + g(e)·(s + 6)), t quadratic in e,
///   g(e) = g₀ − g₁·¼·softplus(4(e − e_g)) (a constant offset at high exposure, a softer toe below).
///
/// 14 coefficients, fitted to the grey ramp at 12 total exposures from −2.3 to +1.7 EV: residual
/// 0.003 log2 RMS at the file's own −0.3 EV, 0.011 within −1.3…+1 EV, 0.015 over all (worst at
/// −2.3 and +1.5 EV, where Lightroom's shoulder changes shape abruptly). ΔE −0.004 on the default
/// render, +0.021 / +0.035 at Exposure +1 / −1.
pub fn lr_base(x: f32, ev: f32) -> f32 {
    const T: [f32; 3] = [-8.51604, 0.548665, -0.0192987];
    const G: [f32; 3] = [0.197681, 0.176065, 0.210152];
    const A: [f32; 4] = [0.0852097, 0.0375456, -0.000335723, -0.998057];
    const K: [f32; 4] = [-2.00526, -0.607198, 0.774938, -0.193873];
    if x.is_nan() || x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let e = if ev.is_finite() { ev.clamp(LR_EV_RANGE.0, LR_EV_RANGE.1) } else { 0.0 };
    let toe = T[0] + e * (T[1] + e * T[2]);
    let g = G[0] - G[1] * 0.25 * softplus((e - G[2]) / 0.25);
    let on = ((e - A[3]) / 0.5).clamp(0.0, 1.0);
    let a = (A[0] + e * (A[1] + e * A[2])) * on * on * (3.0 - 2.0 * on);
    let knee = K[0] + e * (K[1] + e * (K[2] + e * K[3]));
    let l = x.log2();
    let mut d = (l - knee).max(0.0);
    if a > 0.0 {
        d = d.min(0.5 / a);
    }
    let s = l - a * d * d;
    (s.exp2() - (toe + g * (s + 6.0)).exp2()).clamp(0.0, 1.0)
}

/// Lightroom's Whites (−100..100) on the base output `v`, x = |amount| / 100:
/// - Whites < 0 lowers the highlights towards a gain G = −0.79x (log2) with a power-law onset:
///   log2(y / v) = G·(1 + 2^(−(l − c)/σ))^(−q·σ), l = log2 v, c and q linear in x;
/// - Whites > 0 raises them by a power of the value: y = v·(1 + c(x)·v^n(x)), c cubic (0 at 0),
///   n quadratic in x.
///
/// 12 coefficients; residual 0.005 log2 RMS within ±50, 0.014 within ±100 (0.036 at +100, where
/// most of the ramp clips). ΔE −0.015 / +0.018 at +50 / −50.
pub fn lr_whites(amount: f32, v: f32) -> f32 {
    const NEG: [f32; 6] = [-0.785028, -1.32562, 0.309281, 0.506906, 0.481801, 0.122073];
    const POS: [f32; 6] = [4.76257, -18.3376, 30.3492, 1.29896, -1.36983, 0.915893];
    if amount == 0.0 || v.is_nan() || v <= 0.0 {
        return v.max(0.0);
    }
    let x = (amount.abs() / 100.0).min(1.0);
    let y = if amount < 0.0 {
        let [g, c0, c1, q0, q1, s] = NEG;
        let onset = (1.0 + (-(v.log2() - (c0 + c1 * x)) / s).exp2()).powf(-(q0 + q1 * x) * s);
        v * (g * x * onset).exp2()
    } else {
        let [c1, c2, c3, n0, n1, n2] = POS;
        v * (1.0 + x * (c1 + x * (c2 + x * c3)) * v.powf(n0 + x * (n1 + x * n2)))
    };
    y.min(1.0)
}

/// Lightroom's Blacks (−100..100) on value `v` (after Whites), x = |amount| / 100, in the power
/// domain t = v^γ (γ quadratic in x):
/// - Blacks < 0 moves the black point to b (a cubic in x, 0 at 0): t' = (t − b^γ) / (1 − b^γ),
///   clipped at 0;
/// - Blacks > 0 lifts the shadows, fading towards white: t' = t + (1 − t)³·(d₀ + d₁t), d₀ and d₁
///   cubics in x (0 at 0); below the darkest value measured (2^−9.7) its gain holds, so black
///   stays black.
///
/// 14 coefficients; residual 0.009 log2 RMS within ±50, 0.012 within ±100 (most of it just above
/// the crushed blacks; 0.025 mean ΔL* on the ramp). ΔE +0.023 / +0.004 at +50 / −50.
pub fn lr_blacks(amount: f32, v: f32) -> f32 {
    const NEG: [f32; 6] = [1.0192, -0.334792, 0.0982776, 0.0216434, -0.0207681, 0.0293091];
    const POS: [f32; 8] = [1.00124, -0.660126, 0.210879, 0.0144894, 0.0099107, -0.19123, 1.25087, -0.704197];
    if amount == 0.0 || v.is_nan() || v <= 0.0 {
        return v.max(0.0);
    }
    let x = (amount.abs() / 100.0).min(1.0);
    let v = v.min(1.0);
    let y = if amount < 0.0 {
        let [i0, i1, i2, b1, b2, b3] = NEG;
        let gamma = i0 + x * (i1 + x * i2);
        let tb = (x * (b1 + x * (b2 + x * b3))).powf(gamma);
        ((v.powf(gamma) - tb) / (1.0 - tb)).max(0.0).powf(gamma.recip())
    } else {
        let [i0, i1, i2, a1, a3, b1, b2, b3] = POS;
        let gamma = i0 + x * (i1 + x * i2);
        let lift = |v: f32| {
            let t = v.powf(gamma);
            let fade = (1.0 - t) * (1.0 - t) * (1.0 - t);
            (t + fade * (x * (a1 + x * x * a3) + x * (b1 + x * (b2 + x * b3)) * t)).max(0.0).powf(gamma.recip())
        };
        const LOW: f32 = 0.00121;
        if v < LOW { v * lift(LOW) / LOW } else { lift(v) }
    };
    y.min(1.0)
}

/// Lightroom's Contrast (−100..100) on display value `v` after the profile curve: a Möbius S-curve
/// about a pivot p, in the power domain t = v^γ with γ = −1 / log2 p (so the pivot sits at t = ½).
/// Each half maps by u ↦ u·k / (1 − u + u·k) (u the position within the half; k on the lower
/// half, 1/k on the upper one), so 0, the pivot and white stay put.
/// - Contrast < 0: k = 2^x (x = |amount| / 100): exact on the measurements;
/// - Contrast > 0: k = 2^−(k₁x + k₂x²) and γ scaled by (1 − g·x).
///
/// It adapts to the image: log2 p = −0.683 + 0.345·key, `key` the image's statistic ([`lr_key`],
/// the reference chart's −2.50 without one; clamped to the measured −8…−0.47).
///
/// 5 coefficients; residual 0.012 log2 RMS within ±50 (0.003 below 0, 0.024 at +50), 0.040 within
/// ±100 (mostly the deepest shadows at +75 / +100), 0.012 over charts on 8 backgrounds (keys −8 to
/// −0.47) at ±50. ΔE +0.010 / +0.005 at +50 / −50, −0.010 / +0.053 at +35 / +70, 0.000 / +0.014
/// at −35 / −70.
pub fn lr_contrast(amount: f32, key: Option<f32>, v: f32) -> f32 {
    const GX: f32 = 0.662675;
    const K: [f32; 2] = [1.09321, -0.190232];
    const PIVOT: [f32; 2] = [-0.682744, 0.345154];
    const KEY_REF: f32 = -2.50154;
    if amount == 0.0 || v.is_nan() || v <= 0.0 {
        return v.max(0.0);
    }
    let x = (amount.abs() / 100.0).min(1.0);
    let key = key.filter(|k| k.is_finite()).unwrap_or(KEY_REF).clamp(LR_KEY_RANGE.0, LR_KEY_RANGE.1);
    let lp = PIVOT[0] + PIVOT[1] * key;
    let mut gamma = -lp.recip();
    let k = if amount < 0.0 {
        x.exp2()
    } else {
        gamma *= 1.0 - GX * x;
        (-(K[0] * x + K[1] * x * x)).exp2()
    };
    let tp = (lp * gamma).exp2();
    let t = v.min(1.0).powf(gamma);
    let mobius = |u: f32, k: f32| u * k / (1.0 - u + u * k);
    let out = if t < tp { tp * mobius(t / tp, k) } else { tp + (1.0 - tp) * mobius(((t - tp) / (1.0 - tp)).clamp(0.0, 1.0), k.recip()) };
    out.max(0.0).powf(gamma.recip()).min(1.0)
}

/// The image statistic Lightroom's Contrast adapts to: the [`LR_KEY_PERCENTILE`] percentile of
/// log2 luminance (floored at [`LR_KEY_FLOOR`]) of the image after the base operator at its own
/// exposure, from scene-linear Rec.2020 pixels that include the file's BaselineExposure
/// `baseline_ev`. `None` without pixels.
pub fn lr_key(pixels: &[[f32; 3]], baseline_ev: f32) -> Option<f32> {
    let table = tone_table(|x| lr_base(x, baseline_ev));
    let (to, _) = prophoto_matrices();
    let step = (pixels.len() / 250_000).max(1);
    let mut logs: Vec<f32> = pixels
        .iter()
        .step_by(step)
        .filter_map(|c| {
            let q = tone_rgb(&table, mul3(&to, *c));
            let y = PRO_Y[0] * q[0] + PRO_Y[1] * q[1] + PRO_Y[2] * q[2];
            y.is_finite().then(|| y.max(LR_KEY_FLOOR.exp2()).log2())
        })
        .collect();
    if logs.is_empty() {
        return None;
    }
    let at = ((logs.len() - 1) as f32 * LR_KEY_PERCENTILE) as usize;
    logs.select_nth_unstable_by(at, f32::total_cmp);
    logs.get(at).copied()
}

/// How much of Whites (`whites`) / Blacks moves colour by a luminance gain (channel ratios kept)
/// rather than hue-preserving like the curves: 1 where Lightroom keeps the ratios (Whites < 0,
/// most of Blacks > 0, growing with the amount), 0 where the channel spread follows the slope.
/// Fitted on the chart (Whites −25…−100 → 1.07, 0.99; Blacks +25 / +50 / +100 → 0.25 / 0.68 / 0.86).
pub fn lr_wb_ratio(whites: bool, amount: f32) -> f32 {
    match (whites, amount < 0.0) {
        (true, true) => 1.0,
        (false, false) => (amount / 100.0 * 1.4).clamp(0.0, 0.9),
        _ => 0.0,
    }
}

// Highlights and Shadows (fitted on the photo at ±60): log2 changes of display-linear luminance,
// a luminance gain after the tone map, scaled linearly with the amount. They act locally: their
// curve is read at a blend of the pixel's and its neighbourhood's log luminance,
// m = l + α·(ctx − l), ctx being the tone-mapped Gaussian blur of log luminance at
// [`LR_CONTEXT_SIGMA`] of the long edge (what explains Lightroom's change best).

/// Lightroom's Highlights at ±[`LR_REF_LOCAL`] (`positive`: the sign) at blended log2 luminance
/// `m`: a low plateau that steps up around the highlights and tapers above them,
/// h(m) = a₀ + (a₁ + a₂(m − c))·σ((m − c)/s), negated (scaled by 1.04) for negative amounts.
/// 6 coefficients; the photo's per-pixel R² 0.90 / 0.89 (+60 / −60), as the measured curve itself
/// (0.91 / 0.89). ΔE +0.022 / −0.003 at +60 / −60.
pub fn lr_highlights(positive: bool, m: f32) -> f32 {
    const H: [f32; 6] = [0.0662053, 0.462386, -0.0884733, -3.46858, 0.325487, 1.03695];
    let h = H[0] + (H[1] + H[2] * (m - H[3])) * sigmoid((m - H[3]) / H[4]);
    if positive { h } else { -H[5] * h }
}

/// Lightroom's Shadows at ±[`LR_REF_LOCAL`] at blended log2 luminance `m`: a ramp of slope k between
/// c₀ and c₁ (rounded over w) plus a small step at c₂,
/// s(m) = τ·σ((c₂ − m)/s₂) + k·w·(softplus((c₁ − m)/w) − softplus((c₀ − m)/w)).
/// 7 coefficients per sign; the photo's per-pixel R² 0.96 / 0.93 (+60 / −60), as the measured
/// curve itself (0.96 / 0.93). ΔE −0.011 / +0.054 at +60 / −60.
pub fn lr_shadows(positive: bool, m: f32) -> f32 {
    const POS: [f32; 7] = [0.140006, -4.31535, 0.142819, 0.562307, -4.79569, -8.52322, 0.715742];
    const NEG: [f32; 7] = [-0.812942, -5.7573, 0.719523, -0.286009, -4.27656, -13.3291, 0.1];
    let [tau, c2, s2, k, c1, c0, w] = if positive { POS } else { NEG };
    tau * sigmoid((c2 - m) / s2) + k * w * (softplus((c1 - m) / w) - softplus((c0 - m) / w))
}

/// A local slider's curve on the [`LR_KNOTS`] evaluation grid (the CPU and the GPU interpolate the
/// same values) and its pixel / neighbourhood blend `alpha`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LrLocal {
    pub alpha: f32,
    pub tab: [f32; LR_KNOTS],
}

impl LrLocal {
    fn sample(alpha: f32, curve: impl Fn(f32) -> f32) -> LrLocal {
        LrLocal { alpha, tab: std::array::from_fn(|i| curve(LR_KNOT0 + LR_KNOT_STEP * i as f32)) }
    }
}

/// A curve on the [`LR_KNOTS`] grid at log2 luminance `l` (linear between knots, the end values
/// beyond them).
#[inline]
pub fn lr_knot(tab: &[f32; LR_KNOTS], l: f32) -> f32 {
    let f = ((l - LR_KNOT0) / LR_KNOT_STEP).clamp(0.0, (LR_KNOTS - 1) as f32);
    let i = (f as usize).min(LR_KNOTS - 2);
    let t = f - i as f32;
    let (a, b) = (tab.get(i).copied().unwrap_or(0.0), tab.get(i + 1).copied().unwrap_or(0.0));
    a + (b - a) * t
}

/// Lightroom's Highlights and Shadows for one render (curves and amounts relative to
/// [`LR_REF_LOCAL`]), `None` from [`LrHs::new`] when both are 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LrHs {
    /// Optional lower and upper limits on the neighbourhood shift, in stops.
    pub hl_bounds: Option<[f32; 2]>,
    pub hl: (LrLocal, f32),
    pub sh: (LrLocal, f32),
}

impl LrHs {
    /// From the sliders (−100..100).
    pub fn new(highlights: f64, shadows: f64) -> Option<LrHs> {
        if highlights == 0.0 && shadows == 0.0 {
            return None;
        }
        let (h, s) = (highlights as f32, shadows as f32);
        let hl = LrLocal::sample(0.45, |m| lr_highlights(h >= 0.0, m));
        let sh = LrLocal::sample(if s >= 0.0 { 0.3 } else { 0.5 }, |m| lr_shadows(s >= 0.0, m));
        Some(LrHs { hl_bounds: None, hl: (hl, h.abs() / LR_REF_LOCAL), sh: (sh, s.abs() / LR_REF_LOCAL) })
    }

    /// log2 gain for a pixel at display log2 luminance `l` (after the tone map) in a
    /// neighbourhood at `ctx`: each curve read at `l + α·(ctx − l)`; the result stays at or below
    /// white.
    #[inline]
    pub fn gain(&self, l: f32, ctx: f32) -> f32 {
        let mut out = l;
        let (s, ks) = &self.sh;
        let shadow = if *ks == 0.0 { 0.0 } else { ks * lr_knot(&s.tab, l + s.alpha * (ctx - l)) };
        let (h, kh) = &self.hl;
        if *kh != 0.0 {
            let shift = h.alpha * (ctx - l);
            // Compose the curves in lifted shadows. A steep shadow transition should not
            // reduce the available Highlights slope across the rest of the image.
            let at = match self.hl_bounds {
                Some([lo, hi]) => {
                    // For an isolated light, gradually return to the one-stop limit.
                    let lower = (lo + 0.18 * (lo - shift).max(0.0)).min(-1.0);
                    l + shift.clamp(lower, hi) + shadow.max(0.0)
                }
                None => l + shift,
            };
            out += kh * lr_knot(&h.tab, at);
        }
        if *ks != 0.0 {
            out += shadow;
        }
        out.min(l.max(0.0)) - l
    }
}

/// Apple ProRAW's DNG `ProfileToneCurve` with what Lightroom's chain needs of the file: knots are
/// scene / display-linear pairs (1.0 = white after exposure compensation), above the last one a
/// bounded shoulder continues it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "ProRawToneWire")]
pub struct ProRawTone {
    knots: Vec<[f32; 2]>,
    /// The file's BaselineExposure (EV), already in the decoded pixels: Lightroom's base tone
    /// depends on the total exposure ([`lr_base`]).
    baseline_ev: f32,
    /// The image statistic Lightroom's Contrast adapts to ([`lr_key`]), when known.
    key: Option<f32>,
    /// Scene-linear reference for negative Highlights. Older smart previews lack this statistic.
    #[serde(skip_serializing_if = "Option::is_none")]
    bright: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bright_local: Option<f32>,
}

/// [`ProRawTone`]'s serialised form, checked on the way in (smart previews carry it).
#[derive(serde::Deserialize)]
struct ProRawToneWire {
    knots: Vec<[f32; 2]>,
    #[serde(default)]
    baseline_ev: f32,
    #[serde(default)]
    key: Option<f32>,
    #[serde(default)]
    bright: Option<f32>,
    #[serde(default)]
    bright_local: Option<f32>,
}

impl TryFrom<ProRawToneWire> for ProRawTone {
    type Error = &'static str;
    fn try_from(w: ProRawToneWire) -> Result<Self, Self::Error> {
        let mut tone = ProRawTone::new(w.knots, w.baseline_ev, w.key).ok_or("invalid ProRAW tone curve")?;
        tone.bright = w.bright.filter(|y| y.is_finite() && *y > 0.0);
        tone.bright_local = w.bright_local.filter(|y| y.is_finite() && *y > 0.0);
        Ok(tone)
    }
}

impl ProRawTone {
    /// 2 to [`PRORAW_TONE_KNOTS`] knots, increasing in input, non-decreasing and below 1 in output;
    /// the file's BaselineExposure (non-finite reads as 0) and Contrast key (non-finite: unknown).
    pub fn new(knots: Vec<[f32; 2]>, baseline_ev: f32, key: Option<f32>) -> Option<Self> {
        if !(2..=PRORAW_TONE_KNOTS).contains(&knots.len()) {
            return None;
        }
        let mut previous = [0.0, 0.0];
        for p in &knots {
            if !p.iter().all(|v| v.is_finite()) || p[0] <= previous[0] || p[1] < previous[1] || p[1] >= 1.0 {
                return None;
            }
            previous = *p;
        }
        let baseline_ev = if baseline_ev.is_finite() { baseline_ev.clamp(-10.0, 10.0) } else { 0.0 };
        let key = key.filter(|k| k.is_finite()).map(|k| k.clamp(-30.0, 10.0));
        Some(Self { knots, baseline_ev, key, bright: None, bright_local: None })
    }

    /// The file's BaselineExposure (EV) this curve was built with.
    pub fn baseline_exposure(&self) -> f32 {
        self.baseline_ev
    }

    /// The image statistic Lightroom's Contrast adapts to, when known.
    pub fn key(&self) -> Option<f32> {
        self.key
    }

    /// The same curve with Contrast's image statistic `key` ([`lr_key`]).
    pub fn with_key(self, key: Option<f32>) -> Self {
        Self { key: key.filter(|k| k.is_finite()).map(|k| k.clamp(-30.0, 10.0)), ..self }
    }

    /// Reuse a reference stored with a smart preview. Otherwise sample up to 16,384
    /// locations once at decode. Stagger samples to avoid repeatedly hitting the same
    /// columns. Store both states so toggling local tone never needs a new frame pass.
    pub fn with_highlight_reference(mut self, pixels: &[[f32; 3]], width: usize, local: Option<&crate::local_tone::LocalTone>) -> Self {
        use lightcraft_raw::gaintable::GainTableMapApply;
        if (self.bright.is_some() && (local.is_none() || self.bright_local.is_some()))
            || pixels.is_empty()
            || width == 0
            || !pixels.len().is_multiple_of(width)
        {
            return self;
        }
        let height = pixels.len() / width;
        let block = pixels.len().div_ceil(16_384);
        let eval = local.and_then(|lt| Some((lt.placement, lt.map.evaluator()?, prophoto_matrices().0)));
        let mut plain = Vec::new();
        let mut mapped = Vec::new();
        for (i, cells) in pixels.chunks(block).enumerate() {
            let fraction = (i as u32).wrapping_mul(0x9e37_79b9);
            let offset = ((u64::from(fraction) * cells.len() as u64) >> 32) as usize;
            let c = cells[offset];
            let y = lightcraft_color::luminance_2020(c);
            if !y.is_finite() || y <= 0.0 {
                continue;
            }
            plain.push(y);
            if let Some((placement, table, to)) = &eval {
                let at = i * block + offset;
                let (u, v) = placement.active(((at % width) as f64 + 0.5) / width as f64, ((at / width) as f64 + 0.5) / height as f64);
                let out = y * table.gain(mul3(to, c), u, v);
                if out.is_finite() && out > 0.0 {
                    mapped.push(out);
                }
            }
        }
        let high = |sample: &mut [f32]| {
            if sample.len() < 100 {
                return None;
            }
            let at = (sample.len() - 1) * 99 / 100;
            Some(*sample.select_nth_unstable_by(at, f32::total_cmp).1)
        };
        self.bright = self.bright.or_else(|| high(&mut plain));
        self.bright_local = self.bright_local.or_else(|| high(&mut mapped));
        self
    }

    /// Build the same table for both renderers. Keep cloud texture by giving neighbouring
    /// tones a common gain, but bound their influence across edges and around small lights.
    pub(crate) fn protect_midtones(&self, map: &ProRawMap, gain: f32, hs: &mut LrHs, local: bool) {
        let Some(bright) = (if local { self.bright_local.or(self.bright) } else { self.bright }) else { return };
        let top = map.apply_context(bright * gain).max(1e-6).log2();
        // Reference the lifted shoulder one stop below the bright end. This keeps the
        // highlight mask from following lifted midtones into the lower half of the image.
        let lift = hs.sh.1 * lr_knot(&hs.sh.0.tab, top - 1.0).max(0.0);
        let reach = 1.7 + 0.5 * (-top).clamp(0.0, 2.0) - lift;
        // Give dim highlights up to 3/4 stop of response at full slider travel.
        let floor = -0.75 * LR_REF_LOCAL / 100.0 * (-top - 2.0).clamp(0.0, 1.0);
        let smooth = |x: f32| {
            let t = x.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        hs.hl.0.alpha = 0.9;
        // Only widen the context range for dim scenes. This keeps texture in low
        // clouds against dark ground without changing the daylight response.
        hs.hl_bounds = Some([-1.0 - 0.5 * (-top - 1.5).clamp(0.0, 1.0), 1.5]);
        // A composed gain needs only its own slope bound, independent of Shadows.
        let limit = 0.68 * LR_KNOT_STEP * LR_REF_LOCAL / 100.0;
        let mut previous = 0.0;
        for (i, v) in hs.hl.0.tab.iter_mut().enumerate() {
            let d = LR_KNOT0 + LR_KNOT_STEP * i as f32 - top + reach;
            let target = (*v * smooth(d / 1.3)).min(floor * smooth(d / 2.1));
            *v = if i == 0 { target } else { target.max(previous - limit) };
            previous = *v;
        }
    }

    /// Display-linear output of the curve at scene-linear `y`.
    pub fn apply(&self, y: f32) -> f32 {
        if !y.is_finite() || y <= 0.0 {
            return 0.0;
        }
        let mut previous = [0.0, 0.0];
        for p in &self.knots {
            if y <= p[0] {
                let t = (y - previous[0]) / (p[0] - previous[0]);
                return previous[1] + t * (p[1] - previous[1]);
            }
            previous = *p;
        }
        let (Some(a), Some(b)) = (self.knots.len().checked_sub(2).and_then(|i| self.knots.get(i)), self.knots.last()) else {
            return 0.0;
        };
        // beyond the last knot: a continuous, bounded shoulder
        let slope = ((b[1] - a[1]) / (b[0] - a[0])).clamp(0.1, 16.0);
        1.0 - (1.0 - b[1]) * (-(y - b[0]) * slope / (1.0 - b[1]).max(0.01)).exp()
    }
}

/// Lightroom's tone in separate stages, needed when Whites or Blacks move colour by a luminance
/// gain (see the module docs): each table spans the same grid as the tone LUT. Lightroom's order:
/// the base operator, Highlights / Shadows ([`ProRawMap::apply_rgb_hs`]), Whites, Blacks, the
/// profile tone curve, Contrast (on its pairs of sliders, each order but this one misses
/// Lightroom's combined render by 0.02–0.06 log2 in the shadows).
#[derive(Clone, Debug)]
pub struct ToneStages {
    /// The base operator (hue-preserving).
    pub pre: Vec<f32>,
    /// Blacks and Whites: table and [`lr_wb_ratio`] (Whites runs first).
    pub blacks: Option<(Vec<f32>, f32)>,
    pub whites: Option<(Vec<f32>, f32)>,
    /// The profile tone curve, then Contrast unless it runs separately (hue-preserving).
    pub post: Vec<f32>,
    /// The profile tone curve alone and its inverse (Highlights / Shadows act on display values
    /// before Whites / Blacks), and the base operator with the curve (the neighbourhood they read).
    pub profile: Vec<f32>,
    pub profile_inv: Vec<f32>,
    pub context: Vec<f32>,
}

/// Lightroom's tone chain on Apple ProRAW for one render, applied per channel in linear ProPhoto.
#[derive(Clone, Debug)]
pub struct ProRawMap {
    /// The whole map on greys, and per channel when there are no [`ToneStages`].
    lut: Vec<f32>,
    stages: Option<Box<ToneStages>>,
    /// Contrast on its own, on display values ([`ProRawMap::apply_contrast_rgb`]): when Highlights /
    /// Shadows run between the profile tone curve and Contrast, as in Lightroom (`lut` and `stages`
    /// then end at the profile curve).
    contrast: Option<Vec<f32>>,
    /// Linear Rec.2020 → linear ProPhoto, and back.
    to: [[f32; 3]; 3],
    from: [[f32; 3]; 3],
    /// An HDR render's peak (> 1) and its highlight lift over scene luminance
    /// ([`ProRawMap::apply_hdr`]).
    hdr: Option<(f32, Vec<f32>)>,
}

#[inline]
fn mul3(m: &[[f32; 3]; 3], c: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2])
}

/// A tone table on the tone LUT's grid (`LUT_N` entries over `LUT_MIN_EV..LUT_MAX_EV` around grey),
/// kept monotone.
fn tone_table(f: impl Fn(f32) -> f32) -> Vec<f32> {
    let mut floor = 0.0f32;
    (0..LUT_N)
        .map(|i| {
            let ev = LUT_MIN_EV + (LUT_MAX_EV - LUT_MIN_EV) * i as f32 / (LUT_N - 1) as f32;
            floor = floor.max(f(GREY * ev.exp2()));
            floor
        })
        .collect()
}

/// The inverse of the increasing map `f` as a tone table (bisection in log2). Values above `f`'s
/// largest output map to where `f` first reaches it, not to the grid's top: a curve that ends
/// at 1 would otherwise send its brightest values (clipped highlights) far off the grid.
fn inverse_table(f: impl Fn(f32) -> f32) -> Vec<f32> {
    let top = f(GREY * LUT_MAX_EV.exp2());
    tone_table(|y| {
        let y = y.min(top);
        let (mut a, mut b) = (LUT_MIN_EV - 10.0, LUT_MAX_EV);
        for _ in 0..40 {
            let m = 0.5 * (a + b);
            if f(GREY * m.exp2()) < y {
                a = m;
            } else {
                b = m;
            }
        }
        GREY * (0.5 * (a + b)).exp2()
    })
}

/// Table `lut` at `y` (linear below the grid's first entry, the last value above it), as the tone
/// LUT is read (`ToneMap::apply`).
#[inline]
pub fn tone_eval(lut: &[f32], y: f32) -> f32 {
    if y <= 0.0 || lut.len() < 2 {
        return 0.0;
    }
    let ev = (y / GREY).log2();
    let f = ((ev - LUT_MIN_EV) / (LUT_MAX_EV - LUT_MIN_EV)).clamp(0.0, 1.0) * (lut.len() - 1) as f32;
    let i = (f as usize).min(lut.len() - 2);
    let t = f - i as f32;
    let (a, b) = (lut.get(i).copied().unwrap_or(0.0), lut.get(i + 1).copied().unwrap_or(0.0));
    let v = a + (b - a) * t;
    if ev < LUT_MIN_EV { v * (y / (GREY * LUT_MIN_EV.exp2())) } else { v }
}

/// Table `lut` on linear ProPhoto `p`, hue-preserving: the largest and smallest channel go through
/// it, the middle one keeps its relative position between them.
#[inline]
fn tone_rgb(lut: &[f32], p: [f32; 3]) -> [f32; 3] {
    let (hi, lo) = (p[0].max(p[1]).max(p[2]), p[0].min(p[1]).min(p[2]));
    let (th, tl) = (tone_eval(lut, hi), tone_eval(lut, lo));
    if hi - lo > 1e-9 { p.map(|v| tl + (th - tl) * (v - lo) / (hi - lo)) } else { [th; 3] }
}

/// Whites / Blacks on linear ProPhoto `p`: hue-preserving, moved towards a luminance gain (channel
/// ratios kept) by `ratio`.
#[inline]
fn tone_wb(lut: &[f32], ratio: f32, p: [f32; 3]) -> [f32; 3] {
    let curve = tone_rgb(lut, p);
    if ratio == 0.0 {
        return curve;
    }
    let y = PRO_Y[0] * p[0] + PRO_Y[1] * p[1] + PRO_Y[2] * p[2];
    let k = if y > 1e-9 { tone_eval(lut, y) / y } else { 0.0 };
    std::array::from_fn(|i| curve[i] + ratio * (p[i] * k - curve[i]))
}

impl ProRawMap {
    /// Lightroom's chain around the profile curve `curve`, with Exposure (EV, already applied to the
    /// pixels), Contrast, Whites and Blacks, for a render reaching `peak` (1: SDR; above, see
    /// [`ProRawMap::apply_hdr`]).
    ///
    /// `hs`: Highlights / Shadows run in this render. Lightroom runs them after the base operator,
    /// before Whites / Blacks and Contrast (with Contrast ±35 / ±70 and Highlights −36 or Shadows
    /// +39, Contrast applied to their result predicts Lightroom's combined render within 0.02 log2,
    /// the other order misses by up to 0.23). So Contrast becomes a separate last stage
    /// ([`ProRawMap::apply_contrast_rgb`]) and, with Whites / Blacks, Highlights / Shadows run
    /// inside the map ([`ProRawMap::apply_rgb_hs`]).
    pub fn new(curve: &ProRawTone, exposure: f64, contrast: f64, whites: f64, blacks: f64, hs: bool, peak: f32) -> ProRawMap {
        let ev = curve.baseline_ev + exposure as f32;
        let (c, w, b) = (contrast as f32, whites as f32, blacks as f32);
        let split = hs && c != 0.0;
        let base = |x: f32| lr_base(x, ev);
        let bk = |v: f32| lr_blacks(b, v);
        let wh = |v: f32| lr_whites(w, v);
        let con = |v: f32| lr_contrast(c, curve.key, v);
        let post = |v: f32| if split { curve.apply(v) } else { con(curve.apply(v)) };
        let lut = tone_table(|x| post(bk(wh(base(x)))));
        let stages = (b != 0.0 || w != 0.0).then(|| {
            // Highlights / Shadows' tables only when they run (between the base operator and
            // Whites / Blacks, see [`ProRawMap::apply_rgb_hs`])
            let profile = |v: f32| curve.apply(v);
            Box::new(ToneStages {
                pre: tone_table(base),
                blacks: (b != 0.0).then(|| (tone_table(bk), lr_wb_ratio(false, b))),
                whites: (w != 0.0).then(|| (tone_table(wh), lr_wb_ratio(true, w))),
                post: tone_table(post),
                profile: if hs { tone_table(profile) } else { Vec::new() },
                profile_inv: if hs { inverse_table(profile) } else { Vec::new() },
                context: if hs { tone_table(|x| curve.apply(base(x))) } else { Vec::new() },
            })
        });
        let (to, from) = prophoto_matrices();
        let hdr = (peak.is_finite() && peak > 1.0).then(|| (peak, tone_table(|x| camera_hdr_lift(whites, peak, (x / GREY).log2()))));
        ProRawMap { lut, stages, contrast: split.then(|| tone_table(con)), to, from, hdr }
    }

    /// An HDR render's peak and highlight lift table ([`ProRawMap::apply_hdr`]), if any.
    pub fn hdr(&self) -> Option<(f32, &[f32])> {
        self.hdr.as_ref().map(|(p, t)| (*p, t.as_slice()))
    }

    /// In an HDR render, the display value `d` of scene-linear `c` lifted past white as a camera
    /// curve's is (`camera_hdr_lift`, by the luminance ratio), its colour pulled towards
    /// its luminance where a channel would pass the peak; `d` itself in an SDR render.
    #[inline]
    pub fn apply_hdr(&self, c: [f32; 3], d: [f32; 3]) -> [f32; 3] {
        let Some((peak, lift)) = &self.hdr else {
            return d;
        };
        let up = tone_eval(lift, lightcraft_color::luminance_2020(c));
        if up <= 0.0 {
            return d;
        }
        let o = lightcraft_color::luminance_2020(d);
        let lifted = (o + up).min(*peak);
        let mut d = if o > 1e-9 { d.map(|v| v * lifted / o) } else { [lifted; 3] };
        let mx = d[0].max(d[1]).max(d[2]);
        if mx > *peak {
            let t = ((mx - peak) / (mx - lifted).max(1e-6)).clamp(0.0, 1.0);
            d = d.map(|v| v + (lifted - v) * t);
        }
        d
    }

    /// The whole map on greys (`LUT_N` entries on the tone LUT's grid).
    pub fn lut(&self) -> &[f32] {
        &self.lut
    }

    /// The separate stages [`ProRawMap::apply_rgb`] runs when Whites or Blacks are set.
    pub fn stages(&self) -> Option<&ToneStages> {
        self.stages.as_deref()
    }

    /// The separate Contrast table ([`ProRawMap::apply_contrast_rgb`]), if any.
    pub fn contrast_table(&self) -> Option<&[f32]> {
        self.contrast.as_deref()
    }

    /// Linear Rec.2020 → linear ProPhoto, and back.
    pub fn matrices(&self) -> ([[f32; 3]; 3], [[f32; 3]; 3]) {
        (self.to, self.from)
    }

    /// Scene luminance → display luminance on greys.
    #[inline]
    pub fn apply(&self, y: f32) -> f32 {
        tone_eval(&self.lut, y)
    }

    /// Scene-linear Rec.2020 → display-linear Rec.2020, per channel and hue-preserving: in linear
    /// ProPhoto RGB the largest and smallest channel go through the curve and the middle one keeps
    /// its relative position between them (Lightroom's Whites / Blacks partly as a luminance gain,
    /// see [`ToneStages`]).
    #[inline]
    pub fn apply_rgb(&self, c: [f32; 3]) -> [f32; 3] {
        self.apply_rgb_hs(c, |_| 0.0)
    }

    /// Whether Highlights / Shadows run inside the map ([`ProRawMap::apply_rgb_hs`]): Whites /
    /// Blacks set, built for Highlights / Shadows.
    pub fn hs_inside(&self) -> bool {
        self.stages.as_ref().is_some_and(|s| !s.profile.is_empty())
    }

    /// The display luminance the neighbourhood of Highlights / Shadows is read at, for scene
    /// luminance `y`: before Whites / Blacks and Contrast when they run inside the map.
    #[inline]
    pub fn apply_context(&self, y: f32) -> f32 {
        match &self.stages {
            Some(s) if !s.context.is_empty() => tone_eval(&s.context, y),
            _ => tone_eval(&self.lut, y),
        }
    }

    /// [`ProRawMap::apply_rgb`] with Highlights / Shadows in Lightroom's place when they run inside
    /// the map ([`ProRawMap::hs_inside`]): `hs` gets the pixel's display luminance after the base
    /// operator and the profile curve, and returns a log2 gain on it, carried back through the
    /// profile curve onto the base operator's output before Whites and Blacks.
    #[inline]
    pub fn apply_rgb_hs(&self, c: [f32; 3], hs: impl Fn(f32) -> f32) -> [f32; 3] {
        let p = mul3(&self.to, c);
        let q = match &self.stages {
            Some(s) => {
                let mut q = tone_rgb(&s.pre, p);
                if !s.profile.is_empty() {
                    let shown = tone_rgb(&s.profile, q);
                    let yd = PRO_Y[0] * shown[0] + PRO_Y[1] * shown[1] + PRO_Y[2] * shown[2];
                    let k = if yd > 1e-9 { hs(yd) } else { 0.0 };
                    if k != 0.0 {
                        let at = tone_eval(&s.profile_inv, yd);
                        if at > 1e-12 {
                            let g = tone_eval(&s.profile_inv, yd * k.exp2()) / at;
                            q = q.map(|v| v * g);
                        }
                    }
                }
                for (lut, ratio) in [&s.whites, &s.blacks].into_iter().flatten() {
                    q = tone_wb(lut, *ratio, q);
                }
                tone_rgb(&s.post, q)
            }
            None => tone_rgb(&self.lut, p),
        };
        mul3(&self.from, q)
    }

    /// The separate Contrast stage ([`ProRawMap::new`]) on display-linear Rec.2020 `d`,
    /// hue-preserving in linear ProPhoto like the rest of the map; `d` itself without one.
    #[inline]
    pub fn apply_contrast_rgb(&self, d: [f32; 3]) -> [f32; 3] {
        match &self.contrast {
            Some(t) => mul3(&self.from, tone_rgb(t, mul3(&self.to, d))),
            None => d,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_highlights_follow_the_gain_table_and_keep_both_references_on_reload() {
        use lightcraft_raw::gaintable::{GainTableMap, SourcePlacement};
        let map = GainTableMap {
            points_v: 1,
            points_h: 1,
            points_n: 2,
            spacing_v: 1.0,
            spacing_h: 1.0,
            origin_v: 0.0,
            origin_h: 0.0,
            weights: [0.25, 0.5, 0.25, 0.0, 0.0],
            gamma: 1.0,
            gains: vec![0.25, 0.25],
        };
        let placement = SourcePlacement { rect: [0.0, 0.0, 1.0, 1.0], orientation: lightcraft_geom::Orientation::Normal };
        let local = crate::local_tone::LocalTone { map, placement };
        let src = vec![[0.35; 3]; 512];
        let t = curve(64, |x| x.powf(0.6) * 0.98);
        let sample = t.clone().with_highlight_reference(&src, 32, Some(&local));
        assert!(sample.bright_local.unwrap() < sample.bright.unwrap());
        let serialized = serde_json::to_value(&sample).unwrap();
        assert_eq!(serde_json::from_value::<ProRawTone>(serialized).unwrap(), sample);
        let legacy = t.with_highlight_reference(&src, 32, None);
        assert_eq!(legacy.with_highlight_reference(&src, 32, Some(&local)), sample);
        let map = ProRawMap::new(&sample, -2.0, 0.0, 0.0, 0.0, true, 1.0);
        let top = map.apply_context(0.25 * sample.bright_local.unwrap()).log2();
        let response = |enabled| {
            let mut hs = LrHs::new(-100.0, 0.0).unwrap();
            sample.protect_midtones(&map, 0.25, &mut hs, enabled);
            hs.gain(top, top)
        };
        assert!(response(true) < response(false), "the local map lowered the effective white point");
    }

    #[test]
    fn lifting_shadows_does_not_flatten_the_highlight_response() {
        let t = curve(64, |x| x.powf(0.6) * 0.98).with_highlight_reference(&[[0.25; 3]; 256], 16, None);
        let map = ProRawMap::new(&t, 0.0, 0.0, 0.0, 0.0, true, 1.0);
        let top = map.apply_context(0.25).log2();
        let reduction = |shadows| {
            let mut hs = LrHs::new(-100.0, shadows).unwrap();
            t.protect_midtones(&map, 1.0, &mut hs, false);
            let base = LrHs::new(0.0, shadows).map_or(0.0, |s| s.gain(top, top));
            base - hs.gain(top, top)
        };
        let initial = reduction(0.0);
        assert!(initial > 0.1);
        assert!(reduction(100.0) > 0.9 * initial);
    }

    #[test]
    fn cloud_detail_keeps_its_contrast_over_a_darker_neighbourhood() {
        let t = curve(64, |x| x.powf(0.6) * 0.98).with_highlight_reference(&[[0.006; 3]; 256], 16, None);
        let map = ProRawMap::new(&t, 0.0, 0.0, 0.0, 0.0, true, 1.0);
        let top = map.apply_context(0.006).log2();
        let mut hs = LrHs::new(-100.0, 0.0).unwrap();
        t.protect_midtones(&map, 1.0, &mut hs, false);
        let ctx = top - 1.4;
        let output = |v| v + hs.gain(v, ctx);
        assert!(hs.gain(top, ctx) < -0.1);
        assert!(output(top + 0.05) - output(top - 0.05) > 0.09);
    }

    #[test]
    fn isolated_lights_keep_their_response_with_a_dark_neighbourhood() {
        let t = curve(64, |x| x.powf(0.6) * 0.98).with_highlight_reference(&[[0.006; 3]; 256], 16, None);
        let map = ProRawMap::new(&t, 0.0, 0.0, 0.0, 0.0, true, 1.0);
        let mut hs = LrHs::new(-100.0, 100.0).unwrap();
        t.protect_midtones(&map, 1.0, &mut hs, false);
        let top = map.apply_context(0.006).log2();
        let mut limited = hs;
        limited.hl_bounds = Some([-1.0, 1.5]);
        assert_eq!(hs.gain(top, top - 6.0), limited.gain(top, top - 6.0));
        for ctx in [-10.0, -8.0, -6.0, -4.0, -2.0] {
            let mut last = f32::NEG_INFINITY;
            for step in 0..=1200 {
                let x = -12.0 + step as f32 * 0.01;
                let out = x + hs.gain(x, ctx);
                assert!(out.is_finite() && out >= last - 1e-6, "reversal at {x} with fixed context {ctx}");
                last = out;
            }
        }
    }

    #[test]
    fn grey_steps_stay_ordered_across_different_neighbourhoods() {
        let t = curve(64, |x| x.powf(0.6) * 0.98).with_highlight_reference(&[[0.25; 3]; 250], 25, None);
        for ev in [-3.0, -2.0, 0.0, 1.0] {
            let map = ProRawMap::new(&t, ev, 0.0, 0.0, 0.0, true, 1.0);
            for sh in [-100.0, 0.0, 50.0, 100.0] {
                let mut hs = LrHs::new(-100.0, sh).unwrap();
                t.protect_midtones(&map, (ev as f32).exp2(), &mut hs, false);
                for gap in [-8.0, -2.0, -0.5, 0.0, 1.0, 3.0, 8.0] {
                    let mut last = f32::NEG_INFINITY;
                    for j in 0..=512 {
                        let x = -12.0 + j as f32 / 40.0;
                        let out = x + hs.gain(x, x + gap);
                        assert!(out.is_finite() && out >= last - 1e-6, "reversal at {x} in {gap} EV context");
                        last = out;
                    }
                }
            }
        }
    }

    #[test]
    fn selective_highlights_preserve_ramp_order_with_shadows_at_their_limits() {
        let tone = curve(64, |x| x.powf(0.6) * 0.98);
        let map = ProRawMap::new(&tone, 0.0, 0.0, 0.0, 0.0, true, 1.0);
        for i in -80..=8 {
            let t = ProRawTone { bright: Some((i as f32 / 8.0).exp2()), ..tone.clone() };
            for sh in [-100.0, 0.0, 100.0] {
                let mut hs = LrHs::new(-100.0, sh).unwrap();
                t.protect_midtones(&map, 1.0, &mut hs, false);
                let mut previous = f32::NEG_INFINITY;
                for j in 0..=4 * (LR_KNOTS - 1) {
                    let x = LR_KNOT0 + j as f32 * LR_KNOT_STEP / 4.0;
                    let output = x + hs.gain(x, x);
                    assert!(output.is_finite() && output >= previous - 1e-6, "reversal at {x}, {i}, {sh}");
                    previous = output;
                }
            }
        }
    }

    #[test]
    fn dim_sources_retain_control_of_their_brightest_tones() {
        for y in [0.04, 0.006] {
            let t = curve(64, |x| x.powf(0.6) * 0.98).with_highlight_reference(&[[y; 3]; 500], 1, None);
            let map = ProRawMap::new(&t, 0.0, 0.0, 0.0, 0.0, true, 1.0);
            let top = map.apply_context(y).log2();
            let old = LrHs::new(-100.0, 0.0).unwrap();
            let mut new = old;
            t.protect_midtones(&map, 1.0, &mut new, false);
            if y < 0.01 {
                assert!(top < -4.0, "fixture should reach the dim end after the camera curve");
                assert!(new.gain(top, top) < old.gain(top, top));
            } else {
                assert_eq!(new.gain(top, top), old.gain(top, top), "keep the native response where it already works");
            }
            assert!(new.gain(top - 3.0, top - 3.0) > old.gain(top - 3.0, top - 3.0));
        }
    }

    #[test]
    fn highlight_reference_ignores_black_and_a_single_hot_pixel() {
        let t = curve(64, |x| x.powf(0.6) * 0.98);
        let mut pixels = vec![[0.15; 3]; 2000];
        pixels[0] = [100.0; 3];
        pixels[1] = [f32::NAN; 3];
        pixels[2..500].fill([0.0; 3]);
        let measured = t.clone().with_highlight_reference(&pixels, 1, None);
        assert!(measured.bright.is_some_and(|v| v < 1.0 && v > 0.0));
        assert_eq!(t.clone().with_highlight_reference(&[], 1, None), t);
        assert_eq!(t.clone().with_highlight_reference(&[[0.0; 3]; 150], 1, None), t);
        let json = serde_json::to_value(&measured).unwrap();
        assert_eq!(serde_json::from_value::<ProRawTone>(json).unwrap(), measured);
        assert_eq!(measured.clone().with_highlight_reference(&[[1.0; 3]; 200], 1, None), measured);
    }

    fn curve(n: usize, f: impl Fn(f32) -> f32) -> ProRawTone {
        let last = (n - 1) as f32;
        let knots = (0..n)
            .map(|i| {
                let x = 2f32.powf(-12.0 + 12.0 * i as f32 / last);
                [x, f(x).min(0.9995)]
            })
            .collect();
        ProRawTone::new(knots, 0.0, None).unwrap()
    }

    /// A profile tone curve applied per channel keeps greys on the curve, keeps the hue (in
    /// ProPhoto, where it is applied), and adds the saturation a contrast curve gives over the
    /// same curve on luminance.
    #[test]
    fn per_channel_curve_keeps_hue_and_greys() {
        // an S-curve in linear light (darker shadows, brighter mids)
        let s_curve = curve(32, |x| x * x * (3.0 - 2.0 * x));
        // Lightroom's base operator at 0 EV (the exposure at which `lr_base` is near identity in the mids)
        let t = ProRawMap::new(&s_curve, 0.0, 0.0, 0.0, 0.0, false, 1.0);
        for g in [0.01f32, 0.18, 0.5, 0.9] {
            let out = t.apply_rgb([g; 3]);
            assert!(out.iter().all(|v| (v - t.apply(g)).abs() < 1e-4), "{g}: {out:?}");
        }
        let (to, _) = prophoto_matrices();
        let hue = |c: [f32; 3]| {
            let p = mul3(&to, c);
            let (hi, lo) = (p[0].max(p[1]).max(p[2]), p[0].min(p[1]).min(p[2]));
            let mid = p[0] + p[1] + p[2] - hi - lo;
            ((mid - lo) / (hi - lo), p.iter().position(|v| *v == hi), p.iter().position(|v| *v == lo))
        };
        let sat = |c: [f32; 3]| {
            let p = mul3(&to, c);
            let hi = p[0].max(p[1]).max(p[2]);
            (hi - p[0].min(p[1]).min(p[2])) / hi
        };
        for c in [[0.4f32, 0.2, 0.1], [0.05, 0.3, 0.12], [0.2, 0.25, 0.6]] {
            let out = t.apply_rgb(c);
            let (h0, h1) = (hue(c), hue(out));
            assert!((h0.0 - h1.0).abs() < 1e-3 && h0.1 == h1.1 && h0.2 == h1.2, "{c:?} → {out:?}");
            // an S-curve saturates where the same map on luminance keeps the ratios
            let y = lightcraft_color::luminance_2020(c);
            let by_luma = c.map(|v| v * t.apply(y) / y);
            assert!(sat(out) > sat(by_luma) + 0.01, "{c:?}: {} vs {}", sat(out), sat(by_luma));
        }
    }

    /// The curve and the file's facts survive serialisation (smart previews carry them), and a
    /// hostile curve is refused.
    #[test]
    fn the_curve_round_trips_and_refuses_bad_knots() {
        let t = curve(PRORAW_TONE_KNOTS, |x| x.powf(0.45)).with_key(Some(-4.08));
        let t = ProRawTone { baseline_ev: -0.302, ..t };
        let json = serde_json::to_value(&t).unwrap();
        assert_eq!(serde_json::from_value::<ProRawTone>(json).unwrap(), t);
        assert!(ProRawTone::new(vec![[0.5, 0.5]], 0.0, None).is_none(), "one knot");
        assert!(ProRawTone::new(vec![[0.1, 0.1]; PRORAW_TONE_KNOTS + 1], 0.0, None).is_none(), "too many knots");
        assert!(ProRawTone::new(vec![[0.2, 0.2], [0.1, 0.3]], 0.0, None).is_none(), "decreasing input");
        assert!(ProRawTone::new(vec![[0.1, 0.2], [0.2, 1.0]], 0.0, None).is_none(), "white reached");
        assert!(serde_json::from_value::<ProRawTone>(serde_json::json!({"knots": [[0.2, 0.2], [0.1, 0.3]]})).is_err());
        let odd = ProRawTone::new(vec![[0.1, 0.1], [0.2, 0.3]], f32::NAN, Some(f32::INFINITY)).unwrap();
        assert_eq!((odd.baseline_exposure(), odd.key()), (0.0, None));
    }

    /// Lightroom's chain on a profile curve: monotone and bounded for any slider mix and exposure;
    /// greys take the same path whether staged (Whites / Blacks set) or not; Whites < 0 keeps a
    /// colour's channel ratios (a luminance gain) where Whites > 0 spreads them like the curve;
    /// Exposure moves the base operator (not only a gain); Contrast adapts to the image's key.
    #[test]
    fn lightroom_chain_on_a_profile_curve() {
        let tone = ProRawTone { baseline_ev: -0.3, ..curve(64, |x| x.powf(0.8) * 0.98) };
        for (e, c, w, b) in
            [(0.0, 0.0, 0.0, 0.0), (0.0, 43.0, -56.0, 50.0), (-0.05, -35.0, -28.0, 22.0), (2.5, 100.0, 100.0, -100.0), (-3.0, -100.0, -100.0, 100.0)]
        {
            let t = ProRawMap::new(&tone, e, c, w, b, false, 1.0);
            assert_eq!(t.stages().is_some(), w != 0.0 || b != 0.0);
            let mut prev = -1.0;
            for i in 0..1500 {
                let y = 1e-6 * 1.012f32.powi(i);
                let o = t.apply(y);
                assert!((0.0..=1.0).contains(&o) && o >= prev - 1e-6, "{e} {c} {w} {b} at {y}: {o} after {prev}");
                prev = o;
                // (each stage's table interpolates on its own: up to ~1.5 % apart where Blacks −100
                // crushes the toe)
                let tol = if b.abs() >= 100.0 { 2e-2 } else { 2e-3 };
                let g = t.apply_rgb([y; 3]);
                assert!(g.iter().all(|v| (v - o).abs() < tol * o + 1e-5), "{e} {c} {w} {b} grey {y}: {g:?} vs {o}");
            }
        }
        let (to, _) = prophoto_matrices();
        let ratio = |c: [f32; 3]| {
            let p = mul3(&to, c);
            p[0] / p[2]
        };
        let colour = [0.3f32, 0.15, 0.08];
        let base = ProRawMap::new(&tone, 0.0, 0.0, 0.0, 0.0, false, 1.0).apply_rgb(colour);
        let lower = ProRawMap::new(&tone, 0.0, 0.0, -60.0, 0.0, false, 1.0).apply_rgb(colour);
        let higher = ProRawMap::new(&tone, 0.0, 0.0, 60.0, 0.0, false, 1.0).apply_rgb(colour);
        let moved = |c: [f32; 3]| (ratio(c) / ratio(base) - 1.0).abs();
        assert!(moved(higher) > 0.02 && moved(lower) < moved(higher) / 2.0, "{base:?} → lower {lower:?}, higher {higher:?}");
        // the same scene value comes out darker at +1 EV: the base operator's shoulder grows with
        // the exposure (Exposure is not a plain gain)
        let (e0, e1) = (ProRawMap::new(&tone, 0.0, 0.0, 0.0, 0.0, false, 1.0), ProRawMap::new(&tone, 1.0, 0.0, 0.0, 0.0, false, 1.0));
        assert!(e1.apply(0.8) < e0.apply(0.8) - 0.005, "{} vs {}", e1.apply(0.8), e0.apply(0.8));
        // Contrast adapts to the image: its pivot sits lower on a dark image, so +50 lowers a
        // shadow value less there than on a bright one; the image's key comes from its pixels
        let (dark, bright) = (vec![[0.01f32; 3]; 64], vec![[0.5f32; 3]; 64]);
        let (kd, kb) = (lr_key(&dark, -0.3), lr_key(&bright, -0.3));
        assert!(kd.zip(kb).is_some_and(|(d, b)| d < b - 2.0), "{kd:?} {kb:?}");
        let shadow = |key| ProRawMap::new(&tone.clone().with_key(key), 0.0, 50.0, 0.0, 0.0, false, 1.0).apply(0.02);
        assert!(shadow(kd) > shadow(kb) * 1.05, "{} vs {}", shadow(kd), shadow(kb));
        assert_eq!(lr_key(&[], -0.3), None);
    }

    /// The analytic Lightroom operators keep their fitted shape (values from the fit's own
    /// evaluation), leave values alone at amount 0, change continuously from it, and stay
    /// monotone and within 0..=1 for every amount, exposure and key.
    #[test]
    fn lightroom_operators_keep_their_fit() {
        let close = |got: f32, want: f32, what: &str| assert!((got - want).abs() <= 2e-3 * want.abs().max(0.05), "{what}: {got} vs {want}");
        for (x, ev, want) in
            [(0.05, -0.302, 0.046958), (0.5, -0.302, 0.481253), (0.9, 1.0, 0.662047), (0.02, -1.302, 0.0182911), (2.0, 1.698, 0.916261)]
        {
            close(lr_base(x, ev), want, &format!("base {x} at {ev} EV"));
        }
        assert_eq!(lr_base(0.001, -0.302), 0.0, "the toe crushes the deepest values");
        for (a, v, want) in [(-56.0, 0.3, 0.240347), (50.0, 0.2, 0.281909), (-28.0, 0.6, 0.515553)] {
            close(lr_whites(a, v), want, &format!("whites {a} at {v}"));
        }
        for (a, v, want) in [(50.0, 0.01, 0.0148142), (-50.0, 0.05, 0.0378851), (22.0, 0.2, 0.202382)] {
            close(lr_blacks(a, v), want, &format!("blacks {a} at {v}"));
        }
        for (a, v, key, want) in [(43.0, 0.1, -4.0, 0.077615), (-35.0, 0.05, -4.0, 0.0642664), (70.0, 0.6, -2.0, 0.669651)] {
            close(lr_contrast(a, Some(key), v), want, &format!("contrast {a} at {v}, key {key}"));
        }
        close(lr_highlights(true, -3.0), 0.406483, "highlights +");
        close(lr_highlights(false, -6.0), -0.06895, "highlights −");
        close(lr_shadows(true, -6.0), 0.874136, "shadows +");
        close(lr_shadows(false, -5.0), -0.417276, "shadows −");
        let ramp = |i: i32| 1e-5 * 1.013f32.powi(i);
        for v in (0..900).map(ramp).filter(|v| *v <= 1.0) {
            assert_eq!((lr_whites(0.0, v), lr_blacks(0.0, v), lr_contrast(0.0, None, v)), (v, v, v));
            for small in [-0.05f32, 0.05] {
                // (Blacks −0.05 moves the black point to ~1e-5)
                let near = |f: f32, what: &str| assert!((f - v).abs() <= 0.01 * v + 2e-5, "{what} {small} at {v}: {f}");
                near(lr_whites(small, v), "whites");
                near(lr_blacks(small, v), "blacks");
                near(lr_contrast(small, None, v), "contrast");
            }
        }
        let monotone = |f: &dyn Fn(f32) -> f32, what: &str| {
            let mut prev = 0.0f32;
            for v in (0..1200).map(ramp) {
                let o = f(v);
                assert!((0.0..=1.0).contains(&o) && o >= prev - 1e-6, "{what} at {v}: {o} after {prev}");
                prev = o;
            }
        };
        for ev in [-4.0f32, -2.302, -1.0, -0.302, 0.4, 1.0, 1.698, 3.0, f32::NAN] {
            monotone(&|x| lr_base(x, ev), &format!("base at {ev} EV"));
        }
        for a in [-100.0f32, -75.0, -50.0, -10.0, 10.0, 25.0, 60.0, 100.0] {
            monotone(&|v| lr_whites(a, v), &format!("whites {a}"));
            monotone(&|v| lr_blacks(a, v), &format!("blacks {a}"));
            for key in [None, Some(-12.0), Some(-4.0), Some(-0.2), Some(f32::NAN)] {
                monotone(&|v| lr_contrast(a, key, v), &format!("contrast {a}, key {key:?}"));
            }
        }
        assert!([f32::NAN, f32::INFINITY, -1.0, 0.0].iter().all(|x| lr_base(*x, 0.0) == 0.0));
        assert!(lr_whites(30.0, f32::NAN) == 0.0 && lr_blacks(-30.0, f32::NAN) == 0.0 && lr_contrast(30.0, None, f32::NAN) == 0.0);
    }

    /// A pixel at the top of a profile curve that ends at 1 (a clipped sky) read as a hair above 1
    /// by rounding inverts to the curve's top, not to the grid's end: Highlights inside the map
    /// divided by that and turned clipped skies black.
    #[test]
    fn inverting_past_the_curve_top_stays_on_the_curve() {
        let curve = |x: f32| (x / (x + 0.1) * 1.1).min(1.0);
        let inv = inverse_table(curve);
        let at_top = tone_eval(&inv, 1.0);
        for y in [1.0f32 + 1e-6, 1.0001, 1.5] {
            let got = tone_eval(&inv, y);
            // (within the grid's step around white, ~0.4 %)
            assert!((got - at_top).abs() <= 1e-2 * at_top, "inverse at {y}: {got} vs {at_top} at 1");
        }
        // and a gain read just below it stays near 1
        let g = tone_eval(&inv, (1.0 + 1e-6) * (-0.05f32).exp2()) / tone_eval(&inv, 1.0 + 1e-6);
        assert!(g > 0.5 && g < 1.0, "{g}");
    }

    /// Only Apple ProRAW raw sources from process V17 take the chain.
    #[test]
    fn only_v17_proraw_takes_the_chain() {
        let tone = std::sync::Arc::new(curve(PRORAW_TONE_KNOTS, |x| x.powf(0.6)));
        let info = SourceInfo { raw: true, proraw: Some(tone), ..Default::default() };
        let mut s = DevelopSettings::default();
        assert!(s.process.process() >= Process::V17);
        assert!(active(&s, &info).is_some(), "the latest process activates ProRAW");
        s.process = Process::V17.version();
        assert!(active(&s, &info).is_some(), "V17 activates ProRAW");
        s.process = Process::V16.version();
        assert!(active(&s, &info).is_none(), "V16 keeps the camera-curve path");
        s.process = lightcraft_develop::ProcessVersion(9);
        assert_eq!(s.process.process(), Process::V8);
        assert!(active(&s, &info).is_none(), "numeric 9 keeps the V8 fallback");
        s.process = Process::V17.version();
        assert!(active(&s, &SourceInfo { raw: false, ..info.clone() }).is_none());
        assert!(active(&s, &SourceInfo { proraw: None, ..info }).is_none());
    }
}
