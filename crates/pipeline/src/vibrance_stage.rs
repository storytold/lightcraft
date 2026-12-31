//! Process V41's Vibrance on a raw: a stage of its own on the scene's light, right before the tone curve.
//! `docs/vibrance-stage.md` has the rule and where it comes from.
//!
//! Up to V37, and from V41 where [`VibranceStage::new`] gives none, Vibrance scales OkLCh chroma after the tone map
//! (`ColorOps::vibrance`).

use lightcraft_develop::{DevelopSettings, Process};

use crate::SourceInfo;

/// Vibrance resolved once per render; the CPU and the GPU kernel (`finish.wgsl::vibrance_stage`) both read it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VibranceStage {
    /// The slider, −1..1 and never 0.
    pub amount: f32,
    /// 2 to the exposure offset the default curve applies inside itself ([`crate::default_tone::curve`]): the rule
    /// reads the light as that curve does. 1 on every other curve.
    pub gain: f32,
    /// Below 0: how much of the saturation goes, and how much of the darkening applies (each 0..1).
    pub fade: f32,
    pub darken: f32,
}

impl VibranceStage {
    /// The stage of `s` on `info`: a raw from process V41 with Vibrance set. `None` on Apple ProRAW's tone chain, for
    /// a black & white photo and with a measured camera look (`look`: the selected one fits this raw, at any amount), where the rule was not
    /// measured or has no tone curve to come before: those keep the earlier Vibrance.
    pub fn new(s: &DevelopSettings, info: &SourceInfo, look: bool) -> Option<VibranceStage> {
        let on = crate::negative::raw_tone(s, info)
            && s.process.process() >= Process::V41
            && crate::proraw::active(s, info).is_none()
            && !crate::is_bw(s)
            && !look;
        let ev = if crate::default_tone::for_source(s, info).is_some() { info.default_tone.unwrap_or(0.0) } else { 0.0 };
        if on { Self::at(s.color.vibrance, ev) } else { None }
    }

    /// The rule at slider value `vibrance` (−100..100), for a curve shifted by `ev` stops.
    fn at(vibrance: f64, ev: f32) -> Option<VibranceStage> {
        let amount = (vibrance / 100.0).clamp(-1.0, 1.0) as f32;
        if amount == 0.0 || !amount.is_finite() {
            return None;
        }
        // Fitted at −50 and −100, and checked at −20 to −80 on other photos (`docs/vibrance-stage.md`).
        let a = (-amount).max(0.0);
        let fade = a * (1.0 + 0.22 * (1.0 - a));
        let darken = a * (1.0 - 0.14 * (1.0 - a));
        Some(VibranceStage { amount, gain: ev.exp2(), fade, darken })
    }

    /// The stage on scene-linear Rec.2020 (exposure and the local tone applied). A grey pixel comes back as it is.
    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let (to, from) = crate::default_tone::matrices();
        let p = crate::default_tone::mul3(to, c).map(|v| v.max(0.0) * self.gain);
        match self.rule(p) {
            Some(q) => crate::default_tone::mul3(from, q.map(|v| v / self.gain)),
            None => c,
        }
    }

    /// The rule on linear ProPhoto RGB, no channel below 0; `None` leaves the pixel alone.
    #[inline]
    fn rule(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        let hi = p[0].max(p[1]).max(p[2]);
        let lo = p[0].min(p[1]).min(p[2]);
        let span = hi - lo;
        // (a colour with a channel that isn't a finite number has no saturation to change)
        if !(span > 0.0 && hi.is_finite()) {
            return None;
        }
        let s = span / hi;
        let (s1, hi1) = if self.amount > 0.0 { self.raise(p, hi, lo, s) } else { self.lower(hi, s) };
        Some(p.map(|v| hi1 * (1.0 - s1 * ((hi - v) / span))))
    }

    /// Above 0: the new saturation and largest channel. Muted colours gain most, skin hues least, near black little.
    #[inline]
    fn raise(&self, p: [f32; 3], hi: f32, lo: f32, s: f32) -> (f32, f32) {
        let v = self.amount;
        let dark = 1.0 - (hi / 0.075).min(1.0);
        let lit = 1.0 - dark * dark;
        let share = 1.0 - skin(hue(p, hi, hi - lo)) * (1.0 - s * s) * (1.0 - 0.52 * v);
        let k = 0.85 * v * lit * share * (1.0 - lo).max(0.0);
        (s / (1.0 - k * (1.0 - s)), hi * (1.0 + 0.75 * k * s * (1.0 - s) * (1.0 - 0.75 * hi).max(0.0)))
    }

    /// Below 0: the new saturation and largest channel. Muted colours go nearly grey, strong ones keep a part, and
    /// colours get darker, most in the middle tones.
    #[inline]
    fn lower(&self, hi: f32, s: f32) -> (f32, f32) {
        let s1 = s * (1.0 - self.fade * (1.0 - 0.38 * s - 0.28 * s * s));
        // `hi² / (hi² + 0.02²)`, in a form that neither a very bright nor a nearly black channel overflows
        let t = 0.02 / hi.max(1e-9);
        let toe = 1.0 / (1.0 + t * t);
        let stops = -2.9 * self.darken * s * (1.0 - 0.9 * s) * (1.0 - 0.95 * hi.min(1.0)) * toe;
        (s1, hi * stops.exp2())
    }
}

/// The HSV hue of `p` in degrees, 0 to 360 (red 0, green 120, blue 240), for largest channel `hi` and `span` > 0.
#[inline]
fn hue([r, g, b]: [f32; 3], hi: f32, span: f32) -> f32 {
    let h = if r == hi {
        60.0 * (g - b) / span
    } else if g == hi {
        120.0 + 60.0 * (b - r) / span
    } else {
        240.0 + 60.0 * (r - g) / span
    };
    if h < 0.0 { h + 360.0 } else { h }
}

/// How far a hue counts as skin, 0 to 1.
#[inline]
fn skin(h: f32) -> f32 {
    if h < 45.0 { ((45.0 - h) / 15.0).min(1.0) } else { ((h - 285.0) / 75.0).max(0.0) }
}

#[cfg(test)]
#[path = "vibrance_stage_tests.rs"]
mod tests;
