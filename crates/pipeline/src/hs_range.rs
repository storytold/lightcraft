//! Highlights relative to the photo's own tonal range (process V22, `docs/hs-range.md`).
//!
//! Up to V19 Highlights moves the base layer's log luminance by a fixed weight of its absolute level. From V22 it acts
//! relative to the frame: on a photo with a wide tonal range it reaches further down and works harder. It takes the
//! frame's range from the base layer's percentiles ([`FrameRange`]). Shadows keeps V17's rule (`docs/hs-range.md`).

use lightcraft_develop::Process;

/// The base layer's tonal range in log₂ luminance (exposure included): its 2nd and 99th percentile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameRange {
    pub lo: f32,
    pub hi: f32,
}

/// Long edge (px) of the whole-frame render the range is measured on, for every output size.
pub const PROXY_EDGE: usize = 384;
/// Percentiles of the base layer that span the frame's range.
const P_LO: f32 = 0.02;
const P_HI: f32 = 0.99;
/// Base-layer values at or below this (log₂ luminance from middle grey) are black no sensor records as tone: a
/// border, a clipped backdrop. They stay out of the percentiles, so they cannot stretch the range (`log_lum` floors
/// black at about −20.8).
const BLACK: f32 = -14.0;
/// Highlights: strength `H_AMP · (span / H_SPAN)^H_POW` (at least `H_AMP_MIN`), reaching down to
/// `−1 − H_REACH · (span − H_SPAN)` stops, with `span` at most `H_SPAN_MAX`: the fit's photos spanned 4.2 to 7.5
/// stops, and wider frames get the strength of the widest it was fitted on instead of an extrapolation.
pub const H_AMP: f32 = 0.7;
pub const H_SPAN: f32 = 5.0;
pub const H_POW: f32 = 2.4;
pub const H_REACH: f32 = 0.8;
pub const H_AMP_MIN: f32 = 0.2;
pub const H_SPAN_MAX: f32 = 8.0;

/// Whether the settings alone can require the frame's range, before accounting for the source's tone chain.
pub fn wanted(s: &lightcraft_develop::DevelopSettings) -> bool {
    wanted_for_source(s, false)
}

/// The ProRAW chain already handles global Highlights. Only masks still use the frame range there.
pub(crate) fn wanted_for_source(s: &lightcraft_develop::DevelopSettings, lr_tone: bool) -> bool {
    s.process.process() >= Process::V22
        && ((!lr_tone && s.light.highlights != 0.0) || s.masks.iter().any(|m| m.visible && !m.components.is_empty() && m.adjust.highlights != 0.0))
}

impl FrameRange {
    /// The range after exposure `ev` (stops).
    pub fn shifted(self, ev: f32) -> FrameRange {
        FrameRange { lo: self.lo + ev, hi: self.hi + ev }
    }

    /// The range of base-layer values `base` (log₂ luminance before exposure `ev`), from every value above
    /// [`BLACK`] (a proxy of [`PROXY_EDGE`] px holds about 100 000), or every value when all are black; `None`
    /// without a finite value.
    pub fn of(base: &[f32], ev: f32) -> Option<FrameRange> {
        let finite = || base.iter().copied().filter(|v| v.is_finite());
        let mut sample: Vec<f32> = finite().filter(|&v| v > BLACK).collect();
        if sample.is_empty() {
            sample = finite().collect();
        }
        if sample.is_empty() {
            return None;
        }
        // the two percentiles by selection: no sort of the whole proxy on every render
        let last = sample.len() - 1;
        let mut at = |q: f32| {
            let i = ((q * last as f32) as usize).min(last);
            *sample.select_nth_unstable_by(i, f32::total_cmp).1 + ev
        };
        let lo = at(P_LO);
        Some(FrameRange { lo, hi: at(P_HI) })
    }

    /// The change in log₂ luminance that Highlights (−1..1) makes at base-layer value `base`.
    pub fn highlights(&self, highlights: f32, base: f32) -> f32 {
        self.highlight_curve().apply(highlights, base)
    }

    pub(crate) fn highlight_curve(&self) -> HighlightCurve {
        let span = (self.hi - self.lo).clamp(0.1, H_SPAN_MAX);
        HighlightCurve { amp: (H_AMP * (span / H_SPAN).powf(H_POW)).max(H_AMP_MIN), low: -1.0 - H_REACH * (span - H_SPAN).max(0.0) }
    }
}

/// Frame-dependent part of the highlight weight, shared by all pixels.
pub(crate) struct HighlightCurve {
    amp: f32,
    low: f32,
}

impl HighlightCurve {
    #[inline]
    pub(crate) fn apply(&self, highlights: f32, base: f32) -> f32 {
        if highlights == 0.0 { 0.0 } else { highlights * self.amp * smooth(self.low, 2.8, base) }
    }
}

/// Hermite smooth step from `e0` to `e1`.
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::DevelopSettings;

    /// Settings on process `p` with Highlights at `h` (−100..100).
    fn on(p: Process, h: f64) -> DevelopSettings {
        let mut s = DevelopSettings { process: p.version(), ..Default::default() };
        s.light.highlights = h;
        s
    }

    #[test]
    fn only_v22_with_highlights_uses_the_range() {
        assert!(wanted(&on(Process::V22, -40.0)));
        assert!(!wanted(&on(Process::V22, 0.0)));
        assert!(!wanted(&on(Process::V17, -40.0)));
        assert!(!wanted(&on(Process::V19, -40.0)));
        assert!(!wanted(&on(Process::V7, -40.0)));
    }

    #[test]
    fn the_range_is_the_2nd_to_99th_percentile_and_exposure_shifts_it() {
        let base: Vec<f32> = (0..7000).map(|i| (i % 1000) as f32 / 100.0 - 5.0).collect();
        let r = FrameRange::of(&base, 0.0).unwrap();
        assert!((r.lo - -4.8).abs() < 0.05 && (r.hi - 4.9).abs() < 0.05, "{r:?}");
        assert_eq!(FrameRange::of(&base, 1.0).unwrap(), r.shifted(1.0));
        assert!(FrameRange::of(&[f32::NAN], 0.0).is_none());
    }

    #[test]
    fn a_thin_bright_stripe_does_not_flip_the_range_as_it_moves() {
        // a 350 px wide frame with a 3 px bright stripe (under 1 % of it), one column apart
        let frame = |x0: usize| -> Vec<f32> {
            (0..350 * 200).map(|i| if (x0..x0 + 3).contains(&(i % 350)) { 3.0 } else { (i % 350) as f32 / 350.0 * 4.0 - 4.0 }).collect()
        };
        let (a, b) = (FrameRange::of(&frame(140), 0.0).unwrap(), FrameRange::of(&frame(141), 0.0).unwrap());
        assert!((a.hi - b.hi).abs() < 1e-3 && (a.lo - b.lo).abs() < 1e-3, "{a:?} {b:?}");
    }

    #[test]
    fn a_wider_range_makes_highlights_stronger_and_reach_further_down() {
        let narrow = FrameRange { lo: -3.0, hi: 2.0 };
        let wide = FrameRange { lo: -6.0, hi: 2.0 };
        assert_eq!(narrow.highlights(0.0, 1.0), 0.0);
        // in the highlights
        assert!(wide.highlights(-1.0, 2.0) < narrow.highlights(-1.0, 2.0) && narrow.highlights(-1.0, 2.0) < 0.0);
        // below the narrow frame's reach (−1 stop), the wide frame's still acts
        assert_eq!(narrow.highlights(-1.0, -1.5), 0.0);
        assert!(wide.highlights(-1.0, -1.5) < 0.0);
    }

    #[test]
    fn a_black_border_does_not_stretch_the_range() {
        // a 6-stop gradient, then the same with a third of the frame at `log_lum`'s floor for black
        let photo: Vec<f32> = (0..6000).map(|i| (i % 600) as f32 / 100.0 - 4.0).collect();
        let bordered: Vec<f32> = photo.iter().copied().chain(std::iter::repeat_n(-20.8, 3000)).collect();
        let (a, b) = (FrameRange::of(&photo, 0.0).unwrap(), FrameRange::of(&bordered, 0.0).unwrap());
        assert!((a.lo - b.lo).abs() < 0.05 && (a.hi - b.hi).abs() < 0.05, "{a:?} {b:?}");
        assert!((a.highlights(-1.0, 0.0) - b.highlights(-1.0, 0.0)).abs() < 0.05);
        // an all-black frame still has a range
        assert!(FrameRange::of(&[-20.8; 100], 0.0).is_some());
    }

    #[test]
    fn a_range_wider_than_the_fit_acts_as_the_widest_fitted_one() {
        let widest = FrameRange { lo: -6.0, hi: 2.0 };
        let wider = FrameRange { lo: -18.0, hi: 2.0 };
        for base in [-4.0, -1.0, 0.0, 2.0] {
            assert_eq!(wider.highlights(-1.0, base), widest.highlights(-1.0, base), "{base}");
        }
        // full Highlights leaves the midtones within a stop and a half, even on the widest frame
        assert!(wider.highlights(-1.0, 0.0) > -1.5, "{}", wider.highlights(-1.0, 0.0));
    }
}
