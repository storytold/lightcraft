//! Post-map Contrast and Blacks on camera looks and, from V19, Blacks on generic raws.

use std::ops::Deref;

use lightcraft_develop::{DevelopSettings, Process};

use crate::SourceInfo;

pub use craft_develop::light_v3::{FITS, Fit, LUT_N, Mode, Operator, PRO_Y, Unpacked, law, prophoto_matrices};

/// The active operators of a render, in order (Contrast, Blacks), and the conversions to
/// and from the space they work in.
#[derive(Clone, Debug)]
pub struct LightOps(pub craft_develop::light_v3::LightOps);

impl Deref for LightOps {
    type Target = craft_develop::light_v3::LightOps;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Whether the post-map operators apply (except Apple ProRAW from V17, whose
/// Contrast and Blacks run inside [`crate::proraw`]).
pub fn applies(s: &DevelopSettings, info: &SourceInfo) -> bool {
    crate::proraw::active(s, info).is_none()
        && ((info.raw && s.process.process() >= Process::V19)
            || craft_develop::light_v3::applies(&crate::bridge::to_craft_settings(s), info.raw, info.camera_tone.is_some()))
}

impl LightOps {
    pub fn new(s: &DevelopSettings, info: &SourceInfo) -> Option<LightOps> {
        if crate::proraw::active(s, info).is_some() {
            return None;
        }
        let camera = info.camera_tone.is_some();
        let amount = s.light.blacks;
        if info.raw && s.process.process() >= Process::V19 && amount.is_finite() && amount != 0.0 {
            // Generic raw Contrast is already in the tone map.
            let mut ops = Vec::with_capacity(2);
            if camera {
                ops.extend(Operator::new(FITS[0], s.light.contrast));
            }
            ops.push(linear_blacks(amount)?);
            let (to_pro, from_pro) = prophoto_matrices();
            return Some(LightOps(craft_develop::light_v3::LightOps { ops, to_pro, from_pro }));
        }
        craft_develop::light_v3::LightOps::new(&crate::bridge::to_craft_settings(s), info.raw, camera).map(LightOps)
    }
}

/// V19, issue #1371. Scale the fitted displacements directly in encoded ProPhoto.
/// Cap the negative knots at 0.16 (about 40 codes at full travel). This gives a
/// moving black point of about ten codes per quarter. Simply linearising the
/// fitted amount would already crush the bottom 25 codes at −25.
fn linear_blacks(amount: f64) -> Option<Operator> {
    let mut fit = FITS[1].unpack()?;
    let t = (amount.abs() / 100.0).min(1.0);
    fit.d_neg = fit.d_neg.map(|d| t * d.min(0.16));
    // The first fitted drop is nearly zero. Extend the capped toe to black
    // so the clipping point moves even before it reaches the second knot.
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
        craft_develop::light_v3::PreviewOps::new(&exact.0, encode).map(PreviewOps)
    }
}

#[test]
fn blacks_clipping_advances_evenly_from_zero() {
    // Count clipped inputs in the encoded table, including small moves near neutral.
    let clipped = [-5., -10., -15., -20.].map(|a| linear_blacks(a).unwrap().lut.partition_point(|&y| y == 0.0));
    let [a, b, c, d] = clipped;
    for step in [a, b - a, c - b, d - c] {
        assert!(step.abs_diff(d / 4) <= 1, "uneven clipping: {clipped:?}");
    }
}

#[test]
fn blacks_preserve_tone_and_slider_order() {
    let mut previous = [0.0; LUT_N];
    for amount in -100..=100 {
        let op = linear_blacks(f64::from(amount)).unwrap();
        assert!(op.lut.windows(2).all(|w| w[0] <= w[1]), "tone reversal at {amount}");
        assert!(op.lut.iter().zip(previous).all(|(&y, old)| y >= old), "slider reversal at {amount}");
        previous = *op.lut;
    }
}
