//! Highlights (process V18) and global Shadows (process V42) relative to the photo's own tones
//! (`docs/hs-range.md`).
//!
//! Up to V17 Highlights moves the base layer's log luminance by a fixed weight of its absolute level. From V18 it acts
//! relative to the frame: on a photo with a wide tonal range it reaches further down and works harder. It takes the
//! frame's range from the base layer's percentiles ([`FrameRange`]). From V42 global Shadows follows the frame too: it
//! sets in just below the frame's mean light ([`FrameLight`]) and works hardest most of the way down to its dark end
//! ([`ShadowRange`]). Shadows in masks keeps the fixed weight. From V44 Highlights follows the same tones: it sets in just
//! above the frame's mean tone and pulls by a constant amount per stop up to the bright end, more the further that end
//! lies above the start ([`LightHighlights`]).

use std::sync::Arc;

use lightcraft_develop::Process;
use lightcraft_raster::Plane;
use lightcraft_raster::resample::Filter;

/// The base layer's tonal range in log₂ luminance (exposure included): its 2nd and 99th percentile.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameRange {
    pub lo: f32,
    pub hi: f32,
    /// The width of the whole photo's range, for the Highlights that Shadows follows in a crop of it.
    pub photo_span: Option<f32>,
    /// The frame's light, where Shadows reads it ([`shadows_relative`]).
    pub light: Option<FrameLight>,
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
/// The bright end of a frame's light, as a percentile of its tones ([`P_LO`] is the dark one).
const L_TOP: f32 = 0.995;
/// The dark end Highlights fades out at (from V44), as a percentile of the frame's tones.
const L_LOW: f32 = 0.005;
/// The light is the mean without the tones less than `L_APART` stops below the bright end: a blank sky or a white backdrop
/// does not count, however large it is, unless a little of the photo is brighter still.
const L_APART: f32 = 0.25;
/// Shadows sets in `S_KNEE` stops below the light. From there down it grows by `S_SLOPE` stops per stop until `S_PEAK` of
/// the way to the dark end (which counts as at least `S_DEPTH_MIN` stops below), and then falls as steeply. Each corner is
/// rounded over about `S_ROUND` stops.
const S_KNEE: f32 = 0.3;
const S_PEAK: f32 = 0.75;
const S_DEPTH_MIN: f32 = 0.2;
pub const S_SLOPE: f32 = 0.68;
pub const S_ROUND: f32 = 0.45;
/// A faint rest comes on top, `S_TAIL · (top − knee) · (top − tone)` stops: it fades out from the knee up to the bright end,
/// with none above that, and below the knee it stays as it is there.
pub const S_TAIL: f32 = 0.0125;
/// Highlights lowers the frame's light by this share of what it changes at the knee.
const S_FOLLOW: f32 = 0.3;
/// Tones further than this from middle grey act as if they were there, so that an infinite base layer keeps a finite change.
pub const S_BOUND: f32 = 32.0;
/// Highlights from process V44 ([`LightHighlights`]), from the frame's dark end `low` (at least `HL_LOW_MIN`), its mean tone
/// `mid` and its bright end `top`: it sets in at `start = min(mid + HL_START, top − HL_START_GAP)`, then grows by
/// `max(HL_SLOPE_MIN, 1 − HL_REACH / (top − start))` stops per stop up to the bright end, so that at −100 the bright end lands
/// at most about `HL_REACH` stops above the start. Both corners are rounded over about `HL_ROUND` stops. Below the start a
/// tail of `HL_TAIL + HL_TAIL_SKEW · (2·mid − low − top)² / max(top − low, HL_SPAN_MIN)` stops, at most half the way from
/// `low` to the start, fades out towards `low` over at least `HL_TAIL_SPAN_MIN` stops: it only grows when the mean sits
/// close to one of the two ends. Fitted to measurements of Lightroom's output by @noddings (issue #523, pull request #6917,
/// `docs/hs-range.md`).
const HL_LOW_MIN: f32 = -9.5;
const HL_START: f32 = 0.4;
const HL_START_GAP: f32 = 0.2;
const HL_SLOPE_MIN: f32 = 0.42;
const HL_REACH: f32 = 2.75;
pub const HL_ROUND: f32 = 0.45;
const HL_TAIL: f32 = 0.06;
const HL_TAIL_SKEW: f32 = 0.21;
const HL_SPAN_MIN: f32 = 0.1;
pub const HL_TAIL_SPAN_MIN: f32 = 0.3;

/// Whether `s` uses the frame's range: process V18 with Highlights, globally or in a visible mask, or process V42 with
/// global Shadows ([`shadows_relative`]).
pub fn wanted(s: &lightcraft_develop::DevelopSettings, lr_tone: bool) -> bool {
    (s.process.process() >= Process::V18 && moves_highlights(s)) || shadows_relative(s, lr_tone)
}

/// Whether `s` sets Highlights, globally or in a visible mask.
fn moves_highlights(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.light.highlights != 0.0 || s.masks.iter().any(|m| m.visible && !m.components.is_empty() && m.adjust.highlights != 0.0)
}

/// Whether `s` moves global Shadows relative to the frame: from process V42, except in Apple ProRAW's own chain
/// (`lr_tone`, [`crate::proraw::active`]), which has its own Shadows.
pub fn shadows_relative(s: &lightcraft_develop::DevelopSettings, lr_tone: bool) -> bool {
    s.process.process() >= Process::V42 && s.light.shadows != 0.0 && !lr_tone
}

/// The filter that shrinks the photo to the render its range is measured on. Up to V37 it is the `output`'s own, a softer one
/// for previews than for exports. From process V42 on it is that of exports, on which Shadows was measured, whatever the output
/// and the sliders: a preview renders like its export, and neither slider moves the other by leaving zero (reviews on #6877,
/// #6879).
pub(crate) fn proxy_filter(process: Process, output: Filter) -> Filter {
    if process >= Process::V42 { Filter::Lanczos3 } else { output }
}

/// Whether `s` moves Highlights relative to the frame's light ([`LightHighlights`]): from process V44, except in Apple
/// ProRAW's own chain (`lr_tone`), which has its own Highlights.
pub fn highlights_follow_light(s: &lightcraft_develop::DevelopSettings, lr_tone: bool) -> bool {
    s.process.process() >= Process::V44 && moves_highlights(s) && !lr_tone
}

/// Whether a slider under `s` reads the frame's light ([`FrameLight`]): global Shadows from V42 or Highlights from V44.
/// Only then is it measured, on the uncropped photo and with one fixed filter ([`PROXY_FILTER`]).
pub fn reads_light(s: &lightcraft_develop::DevelopSettings, lr_tone: bool) -> bool {
    shadows_relative(s, lr_tone) || highlights_follow_light(s, lr_tone)
}

impl FrameRange {
    /// The range after exposure `ev` (stops).
    pub fn shifted(self, ev: f32) -> FrameRange {
        FrameRange { lo: self.lo + ev, hi: self.hi + ev, light: self.light.map(|l| l.shifted(ev)), ..self }
    }

    /// The range of base-layer values `base` (log₂ luminance before exposure `ev`), from what [`counted`] of it;
    /// `None` without a finite value.
    pub fn of(base: &[f32], ev: f32) -> Option<FrameRange> {
        let (_, mut sample) = counted(base, base)?;
        let lo = percentile(&mut sample, P_LO) + ev;
        Some(FrameRange { lo, hi: percentile(&mut sample, P_HI) + ev, photo_span: None, light: None })
    }

    /// Takes what Shadows reads from `photo`, the whole photo this frame is a crop of: its light, and how strong V18's
    /// Highlights is there. V18's Highlights itself still follows the crop; from V44 Highlights reads the photo's light.
    pub(crate) fn measured_on(&mut self, photo: &FrameRange) {
        self.photo_span = Some(photo.hi - photo.lo);
        if let (Some(light), Some(whole)) = (&mut self.light, &photo.light) {
            (light.dark, light.low, light.mid, light.light, light.top) = (whole.dark, whole.low, whole.mid, whole.light, whole.top);
        }
    }

    /// The change in log₂ luminance that V18's Highlights (−1..1) makes at base-layer value `base`.
    pub fn highlights(&self, highlights: f32, base: f32) -> f32 {
        self.highlight_curve(false).apply(highlights, base, 0.0)
    }

    /// Highlights' weight in this frame: from the frame's light when `follow_light` ([`highlights_follow_light`]) and it
    /// is measured, else from its tonal range (V18).
    pub(crate) fn highlight_curve(&self, follow_light: bool) -> HighlightCurve {
        match self.light.as_ref().filter(|_| follow_light) {
            Some(light) => HighlightCurve::Light(LightHighlights::of(light)),
            None => HighlightCurve::range(self.hi - self.lo),
        }
    }

    /// The curve Highlights has on the whole photo ([`Self::measured_on`]), for the Shadows after it. The light is already
    /// the whole photo's.
    pub(crate) fn photo_highlight_curve(&self, follow_light: bool) -> HighlightCurve {
        match self.light.as_ref().filter(|_| follow_light) {
            Some(light) => HighlightCurve::Light(LightHighlights::of(light)),
            None => HighlightCurve::range(self.photo_span.unwrap_or(self.hi - self.lo)),
        }
    }
}

/// What counts in a small render (a proxy of [`PROXY_EDGE`] px holds about 100 000 pixels): its finite `tones` where its base
/// layer `base` is above [`BLACK`], or all of them when the whole of it is black, after their `base`; `None` without any.
fn counted(base: &[f32], tones: &[f32]) -> Option<(Vec<f32>, Vec<f32>)> {
    let finite = || base.iter().zip(tones).filter(|(b, t)| b.is_finite() && t.is_finite());
    let mut sample: (Vec<f32>, Vec<f32>) = finite().filter(|(b, _)| **b > BLACK).unzip();
    if sample.0.is_empty() {
        sample = finite().unzip();
    }
    (!sample.0.is_empty()).then_some(sample)
}

/// Percentile `q` (0..1) of `sample`, which is not empty: by selection, no sort of the whole proxy on every render.
fn percentile(sample: &mut [f32], q: f32) -> f32 {
    let last = sample.len() - 1;
    *sample.select_nth_unstable_by(((q * last as f32) as usize).min(last), f32::total_cmp).1
}

/// A frame's own light and its two ends, from process V42. It knows nothing of the slider that follows it: so far global
/// Shadows does ([`ShadowRange`]). Its tones are those of a base layer made from the mean of the three channels instead of
/// luminance (log₂ from middle grey, after Exposure and Dehaze): of two colours as light as each other, blue lies higher than
/// green.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameLight {
    /// The dark end: the 2nd percentile.
    pub dark: f32,
    /// For Highlights from process V44 ([`LightHighlights`]): the 0.5th percentile (before exposure at least
    /// `HL_LOW_MIN`), and the plain mean of the tones (an average in stops, not of the linear light).
    pub low: f32,
    pub mid: f32,
    /// The mean of the linear light, without the brightest tones.
    pub light: f32,
    /// The bright end: the 99.5th percentile.
    pub top: f32,
    /// How far the base layer of the channels' mean lies above the one of luminance, all over the frame (a small plane, read
    /// bilinearly): what to add to a render's base layer to read its tone.
    pub mean: Arc<Plane>,
}

impl FrameLight {
    /// The light of a frame by a small whole render of it, before Exposure's gain: `photo` holds its tones before Dehaze and
    /// Exposure's compression, `tones` those Shadows and Highlights read after them; `mean` as in [`Self::mean`]. `None`
    /// without a finite value.
    pub fn of(photo: &[f32], tones: &[f32], mean: Plane) -> Option<FrameLight> {
        // What counts is settled in `photo`: both stages push tones together, apart or into black, and a sky that started or
        // stopped to count in the middle of a drag would make the dark parts jump.
        let (photo, mut tones) = counted(photo, tones)?;
        let blank = percentile(&mut photo.clone(), L_TOP) - L_APART;
        let lit: Vec<f64> = photo.iter().zip(&tones).filter(|(p, _)| **p < blank).map(|(_, &t)| f64::from(t.exp2())).collect();
        let (dark, top) = (percentile(&mut tones, P_LO), percentile(&mut tones, L_TOP));
        let light = if lit.is_empty() { top } else { (lit.iter().sum::<f64>() / lit.len() as f64).log2() as f32 };
        // Highlights from V44 ([`LightHighlights`]): its dark end and the plain mean, in stops, of the same tones
        let low = percentile(&mut tones, L_LOW).max(HL_LOW_MIN);
        let mid = (tones.iter().map(|&v| f64::from(v)).sum::<f64>() / tones.len() as f64) as f32;
        Some(FrameLight { dark, low, mid, light, top, mean: Arc::new(mean) })
    }

    /// The light with every tone of the frame `ev` stops brighter.
    fn shifted(self, ev: f32) -> FrameLight {
        FrameLight { dark: self.dark + ev, low: self.low + ev, mid: self.mid + ev, light: self.light + ev, top: self.top + ev, ..self }
    }
}

/// Where global Shadows acts in a frame, from process V42, in the tones of its [`FrameLight`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShadowRange {
    /// Where the change sets in, just below the frame's light.
    pub knee: f32,
    /// Where it is largest.
    pub peak: f32,
    /// The frame's bright end, where it ends.
    pub top: f32,
    /// [`FrameLight::mean`].
    pub mean: Arc<Plane>,
}

impl ShadowRange {
    /// The range in a frame with this light.
    pub fn of(light: &FrameLight) -> ShadowRange {
        let knee = light.light - S_KNEE;
        let peak = knee - S_PEAK * (knee - light.dark).max(S_DEPTH_MIN);
        ShadowRange { knee, peak, top: light.top.max(knee + S_DEPTH_MIN), mean: light.mean.clone() }
    }

    /// The range after Highlights at `highlights` (−1..1) changed the frame by `curve`: Shadows reads the tones it left.
    /// Each of the two rises by less than a stop per stop, so one after the other they keep the order of tones; their plain
    /// sum could swap some in a photo with a wide range.
    pub(crate) fn after(self, curve: &HighlightCurve, highlights: f32) -> ShadowRange {
        let change = S_FOLLOW * curve.apply(highlights, self.knee, 0.0);
        ShadowRange { knee: self.knee + change, peak: self.peak + change, top: self.top + change, ..self }
    }

    /// The change in log₂ luminance that Shadows (−1..1) makes at tone `tone`: at full slider the result still rises by
    /// 0.32 stops per stop or more, so it never swaps two tones.
    #[inline]
    pub fn shadows(&self, shadows: f32, tone: f32) -> f32 {
        let tone = tone.clamp(-S_BOUND, S_BOUND);
        // `d` above 0, 0 below, with a round corner
        let above = |d: f32| 0.5 * (d + (d * d + S_ROUND * S_ROUND).sqrt());
        // the tone, held at the peak from below
        let held = self.peak + above(tone - self.peak);
        let tent = S_SLOPE * (above(self.knee - held) - (held - tone));
        let rest = S_TAIL * (self.top - self.knee) * (self.top - tone.max(self.knee)).max(0.0);
        shadows * (tent.max(0.0) + rest)
    }
}

/// The weights of a render that follow the frame's tones; `None`: the slider keeps its fixed weight.
pub(crate) struct RangeCurves {
    pub highlights: Option<HighlightCurve>,
    /// For global Shadows.
    pub shadows: Option<ShadowRange>,
}

/// Frame-dependent part of the highlight weight, shared by all pixels.
pub(crate) enum HighlightCurve {
    /// Process V18 to V42: from the frame's tonal range, on the base layer of luminance.
    Range { amp: f32, low: f32 },
    /// From process V44: from the frame's light, on the tones of the channels' mean.
    Light(LightHighlights),
}

impl HighlightCurve {
    /// V18's curve in a frame whose range is `span` stops wide.
    fn range(span: f32) -> HighlightCurve {
        let span = span.clamp(0.1, H_SPAN_MAX);
        HighlightCurve::Range { amp: (H_AMP * (span / H_SPAN).powf(H_POW)).max(H_AMP_MIN), low: -1.0 - H_REACH * (span - H_SPAN).max(0.0) }
    }

    /// The change in log₂ luminance that Highlights (−1..1) makes at base-layer value `base`; `mean` is what the
    /// channels' mean adds there ([`FrameLight::mean`]), which only the light's curve reads.
    #[inline]
    pub(crate) fn apply(&self, highlights: f32, base: f32, mean: f32) -> f32 {
        if highlights == 0.0 {
            return 0.0;
        }
        match self {
            HighlightCurve::Range { amp, low } => highlights * amp * smooth(*low, 2.8, base),
            HighlightCurve::Light(l) => l.highlights(highlights, base + mean),
        }
    }

    /// Whether the curve reads the channels' mean ([`FrameLight::mean`]).
    pub(crate) fn reads_tone(&self) -> bool {
        matches!(self, HighlightCurve::Light(_))
    }
}

/// Where Highlights acts in a frame from process V44, in the tones of its [`FrameLight`]: nothing much below a start
/// point just above the frame's mean tone, then a constant pull per stop up to the bright end, steeper the further that end
/// lies above the start, falling again as steeply above it, plus a faint tail below the start. Only distances between tones count, so Exposure moves it with the photo (but
/// for the floor under the dark end). Fitted by @noddings (issue #523, pull request #6917).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightHighlights {
    /// Where the pull sets in.
    pub start: f32,
    /// The frame's dark end, where the tail has faded out.
    pub dark: f32,
    /// The frame's bright end, where the pull stops growing.
    pub top: f32,
    /// The tail's height at the start (stops at full slider).
    pub tail: f32,
    /// How many stops per stop the pull grows above the start.
    pub slope: f32,
}

impl LightHighlights {
    /// Highlights in a frame with this light.
    pub fn of(light: &FrameLight) -> LightHighlights {
        let (low, mid, top) = (light.low, light.mid, light.top);
        let start = (mid + HL_START).min(top - HL_START_GAP);
        let slope = (1.0 - HL_REACH / (top - start).max(HL_SPAN_MIN)).max(HL_SLOPE_MIN);
        // (the cap at half the way from the dark end keeps an extremely flat frame's tones in order)
        let tail = (HL_TAIL + HL_TAIL_SKEW * (2.0 * mid - low - top).powi(2) / (top - low).max(HL_SPAN_MIN)).min((start - low).max(0.0) / 2.0);
        LightHighlights { start, dark: low, top, tail, slope }
    }

    /// The change in log₂ luminance that Highlights (−1..1) makes at tone `tone`: at full slider the result still rises
    /// by `1 − slope` stops per stop, so it never swaps two tones.
    #[inline]
    pub fn highlights(&self, highlights: f32, tone: f32) -> f32 {
        let tone = tone.clamp(-S_BOUND, S_BOUND);
        // `d` above 0, 0 below, with a round corner
        let above = |d: f32| 0.5 * (d + (d * d + HL_ROUND * HL_ROUND).sqrt());
        // the tone, held at the bright end from above
        let held = self.top - above(self.top - tone);
        let tent = (self.slope * (above(held - self.start) - (tone - held))).max(0.0);
        let tail = self.tail * ((tone.min(self.start) - self.dark) / (self.start - self.dark).max(HL_TAIL_SPAN_MIN)).clamp(0.0, 1.0);
        highlights * (tent + tail)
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

    /// A frame range from `lo` to `hi`, for Highlights.
    fn range(lo: f32, hi: f32) -> FrameRange {
        FrameRange { lo, hi, photo_span: None, light: None }
    }

    /// `n` tones evenly spaced from `lo` to `hi`.
    fn ramp(lo: f32, hi: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| lo + (hi - lo) * (i as f32 + 0.5) / n as f32).collect()
    }

    /// The light of a grey frame with these tones.
    fn light_of(tones: &[f32]) -> FrameLight {
        FrameLight::of(tones, tones, Plane::new(1, 1)).unwrap()
    }

    /// Where Shadows acts in a grey frame with these tones.
    fn shadows_in(tones: &[f32]) -> ShadowRange {
        ShadowRange::of(&light_of(tones))
    }

    /// Settings on process `p` with Highlights at `h` (−100..100).
    fn on(p: Process, h: f64) -> DevelopSettings {
        let mut s = DevelopSettings { process: p.version(), ..Default::default() };
        s.light.highlights = h;
        s
    }

    #[test]
    fn only_v18_with_highlights_uses_the_range() {
        assert!(wanted(&on(Process::V18, -40.0), false));
        assert!(!wanted(&on(Process::V18, 0.0), false));
        assert!(!wanted(&on(Process::V17, -40.0), false));
        assert!(!wanted(&on(Process::V7, -40.0), false));
    }

    #[test]
    fn only_v42_with_global_shadows_uses_the_range() {
        let shadows = |p: Process| {
            let mut s = on(p, 0.0);
            s.light.shadows = 40.0;
            s
        };
        assert!(wanted(&shadows(Process::V42), false));
        assert!(!wanted(&shadows(Process::V37), false));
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
        let (narrow, wide) = (range(-3.0, 2.0), range(-6.0, 2.0));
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
        let (widest, wider) = (range(-6.0, 2.0), range(-18.0, 2.0));
        for base in [-4.0, -1.0, 0.0, 2.0] {
            assert_eq!(wider.highlights(-1.0, base), widest.highlights(-1.0, base), "{base}");
        }
        // full Highlights leaves the midtones within a stop and a half, even on the widest frame
        assert!(wider.highlights(-1.0, 0.0) > -1.5, "{}", wider.highlights(-1.0, 0.0));
    }

    #[test]
    fn shadows_sets_in_below_the_light_and_fades_again_at_the_dark_end() {
        let r = shadows_in(&ramp(-8.0, 2.0, 5000));
        let lift = |tone: f32| r.shadows(1.0, tone);
        // stronger from the light down to the peak, weaker again below it
        assert!(lift(-6.0) > lift(-4.0) && lift(-4.0) > lift(-2.0) && lift(-2.0) > lift(0.0) && lift(-6.0) > lift(-8.0));
        // the bright part hardly moves, and its brightest tone least of all
        assert!(lift(0.0) > 0.0 && lift(0.0) < 0.1 * lift(-6.0) && lift(2.0) < 0.01 * lift(-6.0), "{} {}", lift(0.0), lift(2.0));
        // the slider scales it both ways
        assert_eq!(r.shadows(-0.5, -4.0), -0.5 * lift(-4.0));
        assert!(lift(f32::INFINITY).is_finite() && lift(f32::NEG_INFINITY).is_finite());
    }

    #[test]
    fn shadows_follows_the_frame_not_a_fixed_tone() {
        // the same tones two stops brighter are lifted alike, also when Exposure brightens them
        let (dark, bright) = (light_of(&ramp(-6.0, 0.0, 5000)), light_of(&ramp(-4.0, 2.0, 5000)));
        for tone in [-6.0, -5.0, -3.0, -1.0] {
            let want = ShadowRange::of(&dark).shadows(1.0, tone);
            for brighter in [bright.clone(), dark.clone().shifted(2.0)] {
                assert!((ShadowRange::of(&brighter).shadows(1.0, tone + 2.0) - want).abs() < 1e-3, "{tone}");
            }
        }
        // one tone is a shadow in a bright frame and among the lights of a dark one
        assert!(shadows_in(&ramp(-8.0, 2.0, 5000)).shadows(1.0, -3.0) > 5.0 * shadows_in(&ramp(-8.0, -2.0, 5000)).shadows(1.0, -3.0));
    }

    #[test]
    fn a_blank_bright_area_does_not_count_as_light() {
        // the light of a photo with a blown sky or a white backdrop over `share` of 10 000 px at `tone`
        let light = |share: usize, tone: f32| {
            let photo = ramp(-8.0, -1.0, 10_000 - share);
            light_of(&photo.into_iter().chain(std::iter::repeat_n(tone, share)).collect::<Vec<_>>()).light
        };
        let small = light(200, 2.0);
        assert!((light(5000, 2.0) - small).abs() < 0.1 && (light(5000, 0.0) - small).abs() < 0.1);
        // the same area within the photo's own tones does
        assert!(light(5000, -2.0) > small + 0.5, "{} {small}", light(5000, -2.0));
    }

    #[test]
    fn an_even_frame_and_a_black_one_stay_as_they_are() {
        assert!(shadows_in(&[-2.0; 100]).shadows(1.0, -2.0).abs() < 0.05);
        assert!(shadows_in(&[-20.8; 100]).shadows(1.0, -20.8).abs() < 0.05);
        assert!(FrameLight::of(&[f32::NAN], &[f32::NAN], Plane::new(1, 1)).is_none());
    }

    #[test]
    fn a_dark_area_that_dehaze_turns_black_still_counts() {
        let photo = [vec![-13.9; 300], ramp(-8.0, -1.0, 700)].concat();
        let dark_end = |by: f32| {
            let tones: Vec<f32> = photo.iter().map(|&t| if t < -10.0 { t - by } else { t }).collect();
            FrameLight::of(&photo, &tones, Plane::new(1, 1)).unwrap().dark
        };
        assert!((dark_end(0.2) - dark_end(0.0)).abs() < 1.0, "{} {}", dark_end(0.2), dark_end(0.0));
    }

    #[test]
    fn full_shadows_never_swaps_two_tones() {
        for (lo, hi) in [(-10.0, 2.0), (-6.0, 0.0), (-2.0, 2.0), (-1.0, -0.9)] {
            let r = shadows_in(&ramp(lo, hi, 5000));
            for amount in [-1.0, 1.0] {
                let out: Vec<f32> = ramp(-16.0, 8.0, 2400).into_iter().map(|t| t + r.shadows(amount, t)).collect();
                assert!(out.windows(2).all(|w| w[1] > w[0]), "Shadows {amount} from {lo} to {hi}");
            }
        }
    }

    /// Highlights from process V44 in a grey frame with these tones.
    fn highlights_in(tones: &[f32]) -> LightHighlights {
        LightHighlights::of(&light_of(tones))
    }

    #[test]
    fn v44_highlights_follow_the_light_and_v18_to_v42_the_range() {
        assert!(highlights_follow_light(&on(Process::V44, -40.0), false));
        assert!(!highlights_follow_light(&on(Process::V42, -40.0), false));
        // nor in Apple ProRAW's own chain, nor at 0, where nothing needs the light measured
        assert!(!highlights_follow_light(&on(Process::V44, -40.0), true));
        assert!(!highlights_follow_light(&on(Process::V44, 0.0), false) && !reads_light(&on(Process::V44, 0.0), false));
        let light = light_of(&ramp(-8.0, 2.0, 5000));
        let r = FrameRange { lo: -7.8, hi: 1.9, photo_span: None, light: Some(light) };
        assert!(matches!(r.highlight_curve(true), HighlightCurve::Light(_)));
        assert!(matches!(r.highlight_curve(false), HighlightCurve::Range { .. }));
        // without a measured light V44 keeps the range
        assert!(matches!(range(-7.8, 1.9).highlight_curve(true), HighlightCurve::Range { .. }));
    }

    #[test]
    fn v44_highlights_on_an_even_ramp_land_where_the_fit_put_them() {
        // the check values @noddings gave with the rule (pull request #6917): an even grey ramp from −8 to 2 stops
        let light = light_of(&ramp(-8.0, 2.0, 200_000));
        let h = LightHighlights::of(&light);
        let near = |a: f32, b: f32| (a - b).abs() < 0.005;
        assert!(near(light.low, -7.95) && near(light.mid, -3.0) && near(light.top, 1.95), "{light:?}");
        assert!(near(h.start, -2.6) && near(h.slope, 0.42) && near(h.tail, 0.06), "{h:?}");
        for (tone, want) in [(-2.0, 0.333), (0.0, 1.139), (2.0, 1.786)] {
            assert!((h.highlights(1.0, tone) - want).abs() < 0.005, "{tone}: {}", h.highlights(1.0, tone));
        }
        // above the bright end the pull falls again
        assert!((h.highlights(1.0, 4.0) - 1.094).abs() < 0.005, "{}", h.highlights(1.0, 4.0));
        // linear in the slider, both ways
        assert_eq!(h.highlights(-0.5, 0.0), -0.5 * h.highlights(1.0, 0.0));
        assert_eq!(h.highlights(0.0, 0.0), 0.0);
    }

    #[test]
    fn v44_highlights_on_a_skewed_frame_land_where_the_fit_put_them() {
        // @noddings' second check (#6917), past the minimum slope and tail: 80 % of the tones evenly from −8 to −4,
        // 20 % from −4 to 3
        let tones: Vec<f32> = ramp(-8.0, -4.0, 160_000).into_iter().chain(ramp(-4.0, 3.0, 40_000)).collect();
        let light = light_of(&tones);
        let h = LightHighlights::of(&light);
        let near = |a: f32, b: f32| (a - b).abs() < 0.005;
        assert!(near(light.low, -7.975) && near(light.mid, -4.9) && near(light.top, 2.825), "{light:?}");
        assert!(near(h.start, -4.5) && near(h.slope, 0.625) && near(h.tail, 0.48), "{h:?}");
        for (tone, want) in [(-7.0, 0.144), (-5.0, 0.461), (-3.0, 1.427), (-1.0, 2.659), (1.0, 3.887), (3.0, 4.758)] {
            assert!(near(h.highlights(1.0, tone), want), "{tone}: {}", h.highlights(1.0, tone));
        }
    }

    #[test]
    fn v44_highlights_follow_the_frame_not_a_fixed_tone() {
        // the same tones two stops brighter, or Exposure +2, change alike two stops higher
        let dark = light_of(&ramp(-7.0, 1.0, 5000));
        for brighter in [light_of(&ramp(-5.0, 3.0, 5000)), dark.clone().shifted(2.0)] {
            for tone in [-5.0, -2.0, 0.0, 1.0] {
                let (a, b) = (LightHighlights::of(&dark).highlights(-1.0, tone), LightHighlights::of(&brighter).highlights(-1.0, tone + 2.0));
                assert!((a - b).abs() < 1e-3, "{tone}: {a} {b}");
            }
        }
        // the further the darks lie below the light, the lower it sets in
        let (wide, narrow) = (light_of(&ramp(-10.0, 2.0, 5000)), light_of(&ramp(-4.0, 2.0, 5000)));
        assert!(LightHighlights::of(&wide).start - wide.light < LightHighlights::of(&narrow).start - narrow.light);
    }

    #[test]
    fn full_v44_highlights_never_swaps_two_tones() {
        for (lo, hi) in [(-10.0, 2.0), (-6.0, 0.0), (-2.0, 2.0), (-1.0, -0.9), (-3.0, 5.0)] {
            let h = highlights_in(&ramp(lo, hi, 5000));
            for amount in [-1.0, 1.0] {
                let out: Vec<f32> = ramp(-16.0, 8.0, 2400).into_iter().map(|t| t + h.highlights(amount, t)).collect();
                assert!(out.windows(2).all(|w| w[1] > w[0]), "Highlights {amount} from {lo} to {hi}");
            }
        }
        let h = highlights_in(&ramp(-8.0, 2.0, 5000));
        assert!(h.highlights(-1.0, f32::INFINITY).is_finite() && h.highlights(-1.0, f32::NEG_INFINITY).is_finite());
    }

    #[test]
    fn an_even_frame_keeps_its_v44_highlights_in_bounds() {
        // a flat frame: the tail is capped at half the way from the dark end to the start
        for tones in [vec![-2.0; 100], vec![-20.8; 100]] {
            let h = highlights_in(&tones);
            assert!(h.tail <= (h.start - h.dark).max(0.0) / 2.0 + 1e-6, "{h:?}");
            assert!(h.highlights(-1.0, tones[0]).is_finite());
        }
    }
}
