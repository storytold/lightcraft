//! Process V4's Contrast and Blacks on the camera-look path, backed by `craft_develop::light_v3`, and from process
//! V31 the even global Blacks on every raw outside the ProRAW chain ([`even_blacks`], issue #1371), and from process
//! V50 V4's Blacks below 0 on rendered (non-raw) sources, keeping hue ([`rendered_blacks`], issue #7268).

use std::ops::Deref;

use lightcraft_develop::{DevelopSettings, Process};

use crate::SourceInfo;
use crate::negative::raw_tone;

pub use craft_develop::light_v3::{FITS, Fit, LUT_N, Mode, Operator, PRO_Y, Unpacked, law, prophoto_matrices};

/// The active operators of a render, in order (Contrast, Blacks), and the conversions to
/// and from the space they work in.
#[derive(Clone, Debug)]
pub struct LightOps {
    inner: craft_develop::light_v3::LightOps,
    /// The operators map only the largest and smallest ProPhoto channel; the middle one keeps its place between
    /// them ([`rendered_blacks`]).
    pub hue_preserving: bool,
}

impl Deref for LightOps {
    type Target = craft_develop::light_v3::LightOps;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// Whether `s` renders `info` with the V4 operators, V31's even Blacks or V50's rendered-source Blacks (except ProRAW
/// from process V17, whose Contrast and Blacks run inside [`crate::proraw`]). [`LightOps::new`] builds operators
/// exactly then.
pub fn applies(s: &DevelopSettings, info: &SourceInfo) -> bool {
    crate::proraw::active(s, info).is_none()
        && (even_blacks(s, info)
            || rendered_blacks(s, info)
            || craft_develop::light_v3::applies(&crate::bridge::to_craft_settings(s), raw_tone(s, info), camera_curve(s, info)))
}

/// Whether global Blacks on `info` is V31's even operator ([`linear_blacks`]): a raw from process V31 with Blacks
/// set, on its own camera curve, on the fitted default curve ([`crate::default_tone`]) or on the generic curve,
/// whose tone map then leaves Blacks out ([`crate::finish::base_tone`]). Never on the ProRAW chain.
pub(crate) fn even_blacks(s: &DevelopSettings, info: &SourceInfo) -> bool {
    raw_tone(s, info)
        && s.process.process() >= Process::V31
        && s.light.blacks.is_finite()
        && s.light.blacks != 0.0
        && crate::proraw::active(s, info).is_none()
}

/// Whether global Blacks on `info` is V4's Blacks operator on a rendered source (issue #7268): not a raw's scene
/// ([`raw_tone`]), from process V50, with Blacks below 0. The tone map then leaves Blacks out ([`crate::finish::base_tone`]); Contrast stays in it.
/// The operator keeps hue ([`LightOps::hue_preserving`]): per channel, the middle one of a dark saturated colour
/// reaches black early, which turns orange into red.
pub(crate) fn rendered_blacks(s: &DevelopSettings, info: &SourceInfo) -> bool {
    !raw_tone(s, info) && s.process.process() >= Process::V50 && s.light.blacks.is_finite() && s.light.blacks < 0.0
}

/// Whether `info` renders on a camera curve: its own tone, or (process V22) the fitted default curve, even when no
/// tone was fitted to its JPEG. [`applies`] and [`LightOps::new`] must agree on it.
fn camera_curve(s: &DevelopSettings, info: &SourceInfo) -> bool {
    info.camera_tone.is_some() || crate::default_tone::for_source(s, info).is_some()
}

impl LightOps {
    pub fn new(s: &DevelopSettings, info: &SourceInfo) -> Option<LightOps> {
        if crate::proraw::active(s, info).is_some() {
            return None;
        }
        let camera = camera_curve(s, info);
        let mut hue_preserving = false;
        let ops = if even_blacks(s, info) {
            // On a camera or default curve Contrast is V4's calibrated operator; on the generic curve it is
            // already in the tone map.
            let mut ops = Vec::with_capacity(2);
            if camera {
                ops.extend(Operator::new(FITS[0], s.light.contrast));
            }
            ops.push(linear_blacks(s.light.blacks)?);
            ops
        } else if rendered_blacks(s, info) {
            hue_preserving = true;
            vec![Operator::new(FITS[1], s.light.blacks)?]
        } else {
            let inner = craft_develop::light_v3::LightOps::new(&crate::bridge::to_craft_settings(s), raw_tone(s, info), camera);
            return inner.map(|inner| LightOps { inner, hue_preserving });
        };
        let (to_pro, from_pro) = prophoto_matrices();
        Some(LightOps { inner: craft_develop::light_v3::LightOps { ops, to_pro, from_pro }, hue_preserving })
    }

    /// The operators on a linear Rec.2020 pixel; `encode`: linear → sRGB-encoded on 0..1. When
    /// [`Self::hue_preserving`], each acts on the largest and smallest ProPhoto channel and the middle one keeps
    /// its place between them in linear light.
    #[inline]
    pub fn apply(&self, d: [f32; 3], encode: &impl Fn(f32) -> f32) -> [f32; 3] {
        if !self.hue_preserving {
            return self.inner.apply(d, encode);
        }
        let mut p = crate::default_tone::mul3(&self.inner.to_pro, d);
        for op in &self.inner.ops {
            let (mut hi, mut lo) = (0, 0);
            for k in 1..3 {
                if p[k] > p[hi] {
                    hi = k;
                }
                if p[k] < p[lo] {
                    lo = k;
                }
            }
            let (a, b) = (p[hi], p[lo]);
            let (fa, fb) = (op.channel(a, encode), op.channel(b, encode));
            p = std::array::from_fn(|k| if a > b { fb + (fa - fb) * (p[k] - b) / (a - b) } else { fa });
        }
        crate::default_tone::mul3(&self.inner.from_pro, p)
    }
}

/// Process V31's global raw Blacks (issue #1371): V4's fitted Blacks displacements, scaled in proportion to the
/// slider directly in sRGB-encoded ProPhoto instead of through the fitted amount law, so each quarter of travel
/// moves the shadows by about the same step. The negative knots are capped at 0.16 (about 40 8-bit codes at full
/// travel) before scaling, and the first knot takes the second's drop, so the black point advances by about ten
/// codes per quarter from the first step (linearising the fitted amount alone would crush the bottom 25 codes at
/// −25).
fn linear_blacks(amount: f64) -> Option<Operator> {
    let mut fit = FITS[1].unpack()?;
    let t = (amount.abs() / 100.0).min(1.0);
    fit.d_neg = fit.d_neg.map(|d| t * d.min(0.16));
    // The first fitted drop is nearly zero: extend the capped toe to black so the clipping point moves even
    // before it reaches the second knot.
    fit.d_neg[0] = fit.d_neg[1];
    fit.d_pos = fit.d_pos.map(|d| t * d);
    // Evaluate at full strength to bypass the fitted amount law.
    let mut lut = Box::new([0.0; LUT_N]);
    for (i, slot) in lut.iter_mut().enumerate() {
        let v = i as f64 / (LUT_N - 1) as f64;
        let y = fit.curve(amount.signum() * 100.0, v);
        *slot = lightcraft_color::transfer::srgb_to_linear(y as f32);
    }
    let (mode, weight) = if amount < 0.0 { (Mode::PerChannel, 1.0) } else { (Mode::Mix, fit.weights.0 as f32) };
    Some(Operator { mode, weight, lut })
}

/// CPU preview tables for per-channel operations, built once per render.
pub(crate) struct PreviewOps(craft_develop::light_v3::PreviewOps);

impl Deref for PreviewOps {
    type Target = craft_develop::light_v3::PreviewOps;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PreviewOps {
    pub(crate) fn new(exact: &LightOps, encode: &impl Fn(f32) -> f32) -> Option<Self> {
        // Composed per-channel tables would lose the hue: those renders take [`LightOps::apply`] with the shared table.
        if exact.hue_preserving {
            return None;
        }
        craft_develop::light_v3::PreviewOps::new(&exact.inner, encode).map(PreviewOps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v31_blacks_clipping_advances_evenly_from_zero() {
        // Count clipped inputs in the encoded table, including small moves near neutral.
        let clipped = [-5., -10., -15., -20.].map(|a| linear_blacks(a).unwrap().lut.partition_point(|&y| y == 0.0));
        let [a, b, c, d] = clipped;
        for step in [a, b - a, c - b, d - c] {
            assert!(step.abs_diff(d / 4) <= 1, "uneven clipping: {clipped:?}");
        }
    }

    #[test]
    fn v31_blacks_preserve_tone_and_slider_order() {
        let mut previous = [0.0; LUT_N];
        for amount in -100..=100 {
            let op = linear_blacks(f64::from(amount)).unwrap();
            assert!(op.lut.windows(2).all(|w| w[0] <= w[1]), "tone reversal at {amount}");
            assert!(op.lut.iter().zip(previous).all(|(&y, old)| y >= old), "slider reversal at {amount}");
            previous = *op.lut;
        }
    }
}
