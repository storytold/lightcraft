//! Highlights (process V22) and global Shadows (process V58) relative to the photo's own tones
//! (`docs/hs-range.md`).
//!
//! Up to V19 Highlights moves the base layer's log luminance by a fixed weight of its absolute level. From V22 it acts
//! relative to the frame: on a photo with a wide tonal range it reaches further down and works harder. It takes the
//! frame's range from the base layer's percentiles ([`FrameRange`]). From V58 global Shadows follows the frame too: it
//! sets in just below the frame's mean light ([`FrameLight`]) and works hardest most of the way down to its dark end
//! ([`ShadowRange`]). Shadows in masks keeps the fixed weight.

use std::sync::Arc;

use lightcraft_develop::Process;
use lightcraft_raster::resample::Filter;
use lightcraft_raster::{Plane, par_join};

/// The base layer's tonal range in log₂ luminance (exposure included): its 2nd and 99th percentile.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameRange {
    pub lo: f32,
    pub hi: f32,
    /// The width of the whole photo's range where that was measured apart ([`Self::measured_on`]), for the Highlights that Shadows
    /// follows.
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
/// A frame's light and its two ends: this share of the photo lies above the bright end, as [`P_LO`] of it lies below the dark
/// one.
const L_HI: f64 = 0.005;
/// The light is the mean without the tones less than `L_APART` stops below the bright end: a blank sky or a white backdrop
/// does not count, however large it is, unless a little of the photo is brighter still.
const L_APART: f64 = 0.25;
/// None of these limits is a line that a patch steps over: each is averaged from half to one and a half times its value, so what a
/// small change of the photo does to Shadows stays small (review on #6877).
const L_SOFT: (f64, f64) = (0.5, 1.5);
/// Around [`BLACK`] a tone starts to count over so many stops to either side.
const L_BLACK_SOFT: f32 = 1.0;
/// What a black pixel counts for: next to nothing, so that it decides only where the photo has hardly anything else.
const L_BLACK_AREA: f64 = 1e-6;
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

/// Whether the settings alone can require the frame's range, before accounting for the source's tone chain.
pub fn wanted(s: &lightcraft_develop::DevelopSettings) -> bool {
    wanted_for_source(s, false)
}

/// Process V22 with Highlights, globally or in a visible mask, or process V58 with global Shadows ([`shadows_relative`]).
/// The ProRAW chain (`lr_tone`) already handles both global sliders. Only masks still use the frame range there.
pub(crate) fn wanted_for_source(s: &lightcraft_develop::DevelopSettings, lr_tone: bool) -> bool {
    s.process.process() >= Process::V22
        && ((!lr_tone && s.light.highlights != 0.0)
            || shadows_relative(s, lr_tone)
            || s.masks.iter().any(|m| m.visible && !m.components.is_empty() && m.adjust.highlights != 0.0))
}

/// Whether `s` moves global Shadows relative to the frame: from process V58, except in Apple ProRAW's own chain
/// (`lr_tone`, [`crate::proraw::active`]), which has its own Shadows.
pub fn shadows_relative(s: &lightcraft_develop::DevelopSettings, lr_tone: bool) -> bool {
    s.process.process() >= Process::V58 && s.light.shadows != 0.0 && !lr_tone
}

/// The filter that shrinks the photo to the render its range is measured on. Up to V53 it is the `output`'s own, a softer one
/// for previews than for exports. From process V58 on it is that of exports, on which Shadows was measured, whatever the output
/// and the sliders: a preview renders like its export, and neither slider moves the other by leaving zero (reviews on #6877,
/// #6879).
pub(crate) fn proxy_filter(process: Process, output: Filter) -> Filter {
    if process >= Process::V58 { Filter::Lanczos3 } else { output }
}

impl FrameRange {
    /// The range after exposure `ev` (stops).
    pub fn shifted(self, ev: f32) -> FrameRange {
        FrameRange { lo: self.lo + ev, hi: self.hi + ev, light: self.light.map(|l| l.shifted(ev)), ..self }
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
        Some(FrameRange { lo, hi: at(P_HI), photo_span: None, light: None })
    }

    /// Takes what Shadows reads from `photo`, a measure of the whole photo: its light, and how strong Highlights is there. This
    /// frame shows all of that photo or a crop of it, and Highlights itself still follows this frame.
    pub(crate) fn measured_on(&mut self, photo: &FrameRange) {
        self.photo_span = Some(photo.hi - photo.lo);
        if let (Some(light), Some(whole)) = (&mut self.light, &photo.light) {
            (light.dark, light.light, light.top) = (whole.dark, whole.light, whole.top);
        }
    }

    /// The change in log₂ luminance that Highlights (−1..1) makes at base-layer value `base`.
    pub fn highlights(&self, highlights: f32, base: f32) -> f32 {
        self.highlight_curve().apply(highlights, base)
    }

    pub(crate) fn highlight_curve(&self) -> HighlightCurve {
        HighlightCurve::of(self.hi - self.lo)
    }

    /// The curve Highlights has on the whole photo ([`Self::measured_on`]), for the Shadows after it.
    pub(crate) fn photo_highlight_curve(&self) -> HighlightCurve {
        HighlightCurve::of(self.photo_span.unwrap_or(self.hi - self.lo))
    }
}

/// A frame's own light and its two ends, from process V58. It knows nothing of the slider that follows it: so far global
/// Shadows does ([`ShadowRange`]). Its tones are those of a base layer made from the mean of the three channels instead of
/// luminance (log₂ from middle grey, after Exposure and Dehaze): of two colours as light as each other, blue lies higher than
/// green.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameLight {
    /// The dark end: around the 2nd percentile.
    pub dark: f32,
    /// The mean of the linear light, without an even area at the bright end.
    pub light: f32,
    /// The bright end: around the 99.5th percentile.
    pub top: f32,
    /// How far the base layer of the channels' mean lies above the one of luminance, all over the frame (a small plane, read
    /// bilinearly): what to add to a render's base layer to read its tone.
    pub mean: Arc<Plane>,
}

/// A pixel of the small render that a frame's light is measured on.
#[derive(Clone, Copy)]
struct Sample {
    /// Its tone before Dehaze and Exposure's compression.
    photo: f32,
    /// The tone that Shadows reads after them.
    tone: f32,
    /// How much of a pixel it counts for.
    area: f64,
}

/// The part of `sorted` between two shares of the area it covers: each sample with its own share of that part.
fn band(sorted: &[Sample], (from, to): (f64, f64)) -> Vec<(Sample, f64)> {
    let area: f64 = sorted.iter().map(|s| s.area).sum();
    let mut end = 0.0;
    let share = |s: &Sample| {
        let start = end;
        end += s.area / area;
        (*s, (end.min(to) - start.max(from)).max(0.0) / (to - from))
    };
    sorted.iter().map(share).filter(|(_, share)| *share > 0.0).collect()
}

/// The light of a photo, `sorted` by [`Sample::photo`]: the mean of what lies below a cut, averaged in stops over all the cuts
/// from half to one and a half times [`L_APART`] below each of the tones `bright` around its bright end. Where a cut leaves less
/// than [`P_LO`] of the photo below it, its mean goes over into that of the whole photo, the light of an even one.
fn mean_light(sorted: &[Sample], bright: &[(Sample, f64)]) -> f64 {
    // the bright tones above a level, by how far they are above it: from the sums over each one and those after it
    let mut sums = vec![(0.0, 0.0)];
    for (b, share) in bright.iter().rev() {
        let (shares, tones) = sums[sums.len() - 1];
        sums.push((shares + share, tones + share * f64::from(b.photo)));
    }
    let over = |level: f64| {
        let (shares, tones) = sums[bright.len() - bright.partition_point(|(b, _)| f64::from(b.photo) <= level)];
        tones - shares * level
    };
    let (near, far) = (L_SOFT.0 * L_APART, L_SOFT.1 * L_APART);
    // the share of the cuts that lie above a tone
    let above = |tone: f64| ((over(tone + near) - over(tone + far)) / (far - near)).clamp(0.0, 1.0);

    let light = |s: &Sample| s.area * f64::from(s.tone).exp2();
    let (all, area) = sorted.iter().fold((0.0, 0.0), |(sum, area), s| (sum + light(s), area + s.area));
    let whole = (all / area).log2();
    let (mut mean, mut cuts) = (0.0, 1.0);
    let (mut sum, mut below) = (0.0, 0.0);
    for s in sorted {
        let left = above(f64::from(s.photo));
        if left < cuts {
            let part = f64::from(smooth(0.0, P_LO, (below / area) as f32));
            mean += (cuts - left) * if part > 0.0 { whole + part * ((sum / below).log2() - whole) } else { whole };
            cuts = left;
        }
        sum += light(s);
        below += s.area;
    }
    mean
}

impl FrameLight {
    /// The light of a frame by a small whole render of it, before Exposure's gain: `photo` holds its tones before Dehaze and
    /// Exposure's compression, `tones` those Shadows reads after them, `cover` how much of each pixel a transparent photo covers
    /// (all of it without); `mean` as in [`Self::mean`]. `None` without a finite value on a covered pixel.
    pub fn of(photo: &[f32], tones: &[f32], cover: Option<&[f32]>, mean: Plane) -> Option<FrameLight> {
        // What counts is settled in `photo`: both stages push tones together, apart or into black, and a sky that started or
        // stopped to count in the middle of a drag would make the dark parts jump.
        let sample = |(i, (&photo, &tone))| {
            let seen = f64::from(smooth(BLACK - L_BLACK_SOFT, BLACK + L_BLACK_SOFT, photo)).max(L_BLACK_AREA);
            Sample { photo, tone, area: seen * cover.map_or(1.0, |c| c.get(i).map_or(0.0, |&a| f64::from(a))) }
        };
        let counts = |s: &Sample| s.photo.is_finite() && s.tone.is_finite() && s.area > 0.0;
        let seen: Vec<Sample> = photo.iter().zip(tones).enumerate().map(sample).filter(counts).collect();
        if seen.is_empty() {
            return None;
        }
        let ends = [(L_SOFT.0 * f64::from(P_LO), L_SOFT.1 * f64::from(P_LO)), (1.0 - L_SOFT.1 * L_HI, 1.0 - L_SOFT.0 * L_HI)];
        let sorted = |level: fn(&Sample) -> f32| {
            let mut seen = seen.clone();
            seen.sort_unstable_by(|a, b| level(a).total_cmp(&level(b)));
            seen
        };
        let (by_tone, by_photo) = par_join(|| sorted(|s| s.tone), || sorted(|s| s.photo));
        let [dark, top] = ends.map(|end| band(&by_tone, end).iter().map(|(s, share)| share * f64::from(s.tone)).sum::<f64>() as f32);
        let light = mean_light(&by_photo, &band(&by_photo, ends[1])) as f32;
        Some(FrameLight { dark, light, top, mean: Arc::new(mean) })
    }

    /// The light with every tone of the frame `ev` stops brighter.
    fn shifted(self, ev: f32) -> FrameLight {
        FrameLight { dark: self.dark + ev, light: self.light + ev, top: self.top + ev, ..self }
    }
}

/// Where global Shadows acts in a frame, from process V58, in the tones of its [`FrameLight`].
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
        let change = S_FOLLOW * curve.apply(highlights, self.knee);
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
pub(crate) struct HighlightCurve {
    amp: f32,
    low: f32,
}

impl HighlightCurve {
    /// The curve in a frame whose range is `span` stops wide.
    fn of(span: f32) -> HighlightCurve {
        let span = span.clamp(0.1, H_SPAN_MAX);
        HighlightCurve { amp: (H_AMP * (span / H_SPAN).powf(H_POW)).max(H_AMP_MIN), low: -1.0 - H_REACH * (span - H_SPAN).max(0.0) }
    }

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
        FrameLight::of(tones, tones, None, Plane::new(1, 1)).unwrap()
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
    fn only_v22_with_highlights_uses_the_range() {
        assert!(wanted(&on(Process::V22, -40.0)));
        assert!(!wanted(&on(Process::V22, 0.0)));
        assert!(!wanted(&on(Process::V17, -40.0)));
        assert!(!wanted(&on(Process::V19, -40.0)));
        assert!(!wanted(&on(Process::V7, -40.0)));
    }

    #[test]
    fn only_v58_with_global_shadows_uses_the_range() {
        let shadows = |p: Process| {
            let mut s = on(p, 0.0);
            s.light.shadows = 40.0;
            s
        };
        assert!(wanted(&shadows(Process::V58)));
        assert!(!wanted(&shadows(Process::V53)));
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

    /// A blank sky does not count (above), a patch that is brighter still brings it in, and a deep area moves the dark end: all
    /// of it bit by bit, by the tone of an area and by its size. A cut at one level and a percentile switched the light by five
    /// stops there (review on #6877).
    #[test]
    fn no_small_change_of_a_photo_switches_its_light() {
        // the review's photo: a deep area, a dark one, an even sky, and a small patch in it
        let frame = |deep: (f32, usize), dark: usize, patch: (f32, usize)| {
            let areas = [deep, (-5.0, dark), (0.0, 4000 - deep.1 - dark - patch.1), patch];
            light_of(&areas.iter().flat_map(|&(tone, n)| std::iter::repeat_n(tone, n)).collect::<Vec<_>>())
        };
        let lift = |light: FrameLight| ShadowRange::of(&light).shadows(1.0, -5.0);
        let sweeps: [(&str, Vec<f32>); 5] = [
            ("the patch gets brighter", (0..=300).map(|i| lift(frame((-9.0, 100), 1100, (0.002 * i as f32, 40)))).collect()),
            ("the patch grows", (0..=80).map(|n| lift(frame((-9.0, 100), 1100, (1.0, n)))).collect()),
            ("the deep area grows", (0..=200).map(|n| lift(frame((-9.0, n), 1100, (1.0, 40)))).collect()),
            ("the deep area turns black", (0..=800).map(|i| lift(frame((-12.0 - 0.005 * i as f32, 200), 1100, (1.0, 40)))).collect()),
            ("something appears in an even photo", (0..=200).map(|n| frame((-9.0, 0), n, (0.0, 0)).light).collect()),
        ];
        for (what, values) in sweeps {
            let (low, high) = values.iter().fold((f32::MAX, f32::MIN), |(low, high), v| (low.min(*v), high.max(*v)));
            let step = values.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
            assert!(high - low > 0.5 && step < 0.1 * (high - low), "{what}: {step} of {} stops at once", high - low);
        }
    }

    #[test]
    fn an_even_frame_and_a_black_one_stay_as_they_are() {
        assert!(shadows_in(&[-2.0; 100]).shadows(1.0, -2.0).abs() < 0.05);
        assert!(shadows_in(&[-20.8; 100]).shadows(1.0, -20.8).abs() < 0.05);
        assert!(FrameLight::of(&[f32::NAN], &[f32::NAN], None, Plane::new(1, 1)).is_none());
    }

    #[test]
    fn a_dark_area_that_dehaze_turns_black_still_counts() {
        let photo = [vec![-13.9; 300], ramp(-8.0, -1.0, 700)].concat();
        let dark_end = |by: f32| {
            let tones: Vec<f32> = photo.iter().map(|&t| if t < -10.0 { t - by } else { t }).collect();
            FrameLight::of(&photo, &tones, None, Plane::new(1, 1)).unwrap().dark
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
}
