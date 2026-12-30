//! Global Whites and Blacks above 0 on raws from process V51 (`docs/levels.md`).
//!
//! - Whites moves the white point by an amount that depends on how bright the photo's tones reach: little on a photo that
//!   holds white, a lot on a dark one. [`FrameTones`] keeps the tones, [`FrameTones::reach`] measures them after Exposure and
//!   Highlights, and [`whites`] is the curve, which [`crate::curve_stage`] applies in place of V18's.
//! - Blacks lifts the scene before the base curve ([`BlacksLift`]), all three channels alike. One curve for every photo is a
//!   simplification (`docs/levels.md`, "Limits").
//!
//! Both read tones as the base curve sees them, so with the camera's measured exposure offset ([`curve_ev`]).
//!
//! Below 0 both stay as V50 has them, and so do rendered images, the Apple ProRAW chain and masks.

use lightcraft_color::spline::{Lut1, MonotoneCurve};
use lightcraft_develop::{DevelopSettings, Process};
use lightcraft_raster::Plane;

use crate::SourceInfo;
use crate::hs_range::HighlightCurve;
use crate::local::log_mean;

/// Whether the rules here cover `info` under `s`: a raw outside Apple ProRAW's chain, from process V51.
pub(crate) fn covers(s: &DevelopSettings, info: &SourceInfo) -> bool {
    info.raw && s.process.process() >= Process::V51 && crate::proraw::active(s, info).is_none()
}

/// Whether Whites follows the photo's tones in a render of `info` under `s`.
pub fn whites_follow(s: &DevelopSettings, info: &SourceInfo) -> bool {
    s.light.whites > 0.0 && covers(s, info)
}

/// Whether Blacks lifts the scene before the base curve ([`BlacksLift`]) instead of acting in or after it.
pub fn blacks_lift_scene(s: &DevelopSettings, info: &SourceInfo) -> bool {
    s.light.blacks > 0.0 && covers(s, info)
}

/// The exposure offset (stops) inside the base curve of `info` under `s` ([`crate::default_tone::camera_ev`]): the curve
/// applies it itself, so the scene before the curve does not hold it yet. 0 on a curve without one.
pub(crate) fn curve_ev(s: &DevelopSettings, info: &SourceInfo) -> f32 {
    info.default_tone.filter(|_| crate::default_tone::for_source(s, info).is_some()).unwrap_or(0.0)
}

/// Long edge (px) of the whole-photo render the tones are read from. The measure depends a little on the number of pixels,
/// so every render uses this size.
pub const TONES_EDGE: usize = 200;
/// Tones outside this range (stops from middle grey) count as its ends. What the sliders push past the upper one goes on
/// ([`FrameTones::reach`]).
const TONE_LO: f32 = -9.0;
const TONE_HI: f32 = 3.5;
/// The end of the axis, further than the sliders push a tone from [`TONE_HI`].
const TONE_TOP: f32 = 12.0;
/// The tones within this width of a place, on the axis of the cube root of the scene's light, count there.
const TONE_WIDTH: f32 = 0.004;
/// A place counts by its share of the pixels to this power, so what matters is which tones are there and hardly how many
/// pixels have them: a plain bright area acts alike whether it fills 2 % of the photo or half of it.
const SHARE_POW: f64 = 0.33;
/// The reach is the point with this share of all weights below it, averaged over [`REACH_SOFT`] to either side.
const REACH_AT: f64 = 0.85;
const REACH_SOFT: f64 = 0.05;

/// The tones of a photo at [`TONES_EDGE`], before Exposure, in stops from middle grey.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameTones {
    /// Per pixel its own tone (the mean of the three channels, not clipped at white), and its base layer, which Highlights reads.
    px: Vec<[f32; 2]>,
    /// The width of the photo's range, which sets how strong Highlights is on these tones.
    span: f32,
}

impl FrameTones {
    pub(crate) fn of(tones: &Plane, base: &Plane, span: f32) -> FrameTones {
        FrameTones { px: tones.data.iter().zip(&base.data).filter(|(t, b)| t.is_finite() && b.is_finite()).map(|(&t, &b)| [t, b]).collect(), span }
    }

    /// How bright the tones reach after Exposure (`ev` stops), Highlights (−1..1) and the base curve's own
    /// offset ([`curve_ev`], which Highlights does not see), as the cube root of the scene's light; `None` without pixels.
    ///
    /// The bound [`TONE_HI`] is the photo's own: it moves up with a tone that Exposure or Highlights brightens. If it did not,
    /// a bright sky pushed past it would fall onto one tone and all but stop to count, and Whites would jump to the strength
    /// it has on a dark photo.
    pub(crate) fn reach(&self, ev: f32, highlights: f32, curve_ev: f32) -> Option<f32> {
        let curve = HighlightCurve::of(self.span);
        reach(self.px.iter().map(|&[tone, base]| {
            let pushed = ev + curve.apply(highlights, base + ev);
            (tone + curve_ev + pushed).min(TONE_HI + pushed.max(0.0))
        }))
    }

    /// By how much of a stop per stop Exposure moves the tone that it moves least between `from` and `to`: Highlights below 0
    /// takes back part of it.
    fn least_move(&self, from: f32, to: f32, highlights: f32) -> f32 {
        let curve = HighlightCurve::of(self.span);
        let moved = |base: f32| 1.0 + (curve.apply(highlights, base + to) - curve.apply(highlights, base + from)) / (to - from);
        if highlights >= 0.0 { 1.0 } else { self.px.iter().map(|&[_, base]| moved(base)).fold(1.0, f32::min).max(0.0) }
    }

    /// The gain of Whites at `amount` (0..100) on this photo, with the other arguments of [`Self::reach`].
    ///
    /// On a dark, flat photo [`white_gain`] would fall faster than Exposure brightens a tone, and more Exposure would darken it
    /// (review on #6879). So on the way from Exposure 0, where the gain is the rule's own, it changes by at most [`GAIN_PER_EV`],
    /// or [`GAIN_PER_EV_FLAT`] without the default curve (`default_curve`), and by less where Highlights holds a tone back.
    pub(crate) fn white_gain(&self, amount: f64, ev: f32, highlights: f32, curve_ev: f32, default_curve: bool) -> Option<f64> {
        let reach = |at: f64| self.reach((at as f32).copysign(ev), highlights, curve_ev).map(f64::from);
        let [below, above] = if default_curve { GAIN_PER_EV } else { [GAIN_PER_EV_FLAT; 2] };
        // (the slider ends at 5; a file could hold any number)
        let (stops, up) = (f64::from(ev.abs()).min(10.0), ev > 0.0);
        let (mut at, mut from) = (0.0, reach(0.0)?);
        let mut gain = white_gain(amount, from);
        while at < stops {
            let next = (at + HELD_EVERY).min(stops);
            let to = reach(next)?;
            let least = f64::from(self.least_move((at as f32).copysign(ev), (next as f32).copysign(ev), highlights));
            let most = (if up { above } else { below } * least * (next - at) / f64::from(HELD_STEPS)).exp();
            for i in 1..=HELD_STEPS {
                let rule = white_gain(amount, from + (to - from) * f64::from(i) / f64::from(HELD_STEPS));
                gain = if up { rule.max(gain / most) } else { rule.min(gain * most) };
            }
            (at, from) = (next, to);
        }
        Some(gain)
    }
}

/// The cube root of the light at `tone`.
fn cube_root(tone: f32) -> f32 {
    (crate::tone::GREY * tone.exp2()).cbrt()
}

/// [`FrameTones::reach`] of `tones`.
///
/// Both steps are averages, so that no tone steps over a line when a slider moves (review on #6879): a tone counts for every
/// place within half of [`TONE_WIDTH`] of it, whatever it is, where the bins of a histogram would split two close tones or not,
/// and the reach is the mean of all points around [`REACH_AT`], where a single point jumps across a gap between two groups of tones.
fn reach(tones: impl Iterator<Item = f32>) -> Option<f32> {
    let mut at: Vec<f32> = tones.filter(|t| t.is_finite()).map(|t| cube_root(t.clamp(TONE_LO, TONE_TOP))).collect();
    at.sort_unstable_by(f32::total_cmp);
    let half = f64::from(TONE_WIDTH) / 2.0;
    let enters = |i: usize| at.get(i).map_or(f64::INFINITY, |&x| f64::from(x) - half);
    let leaves = |i: usize| at.get(i).map_or(f64::INFINITY, |&x| f64::from(x) + half);
    // stretches of the axis with the same tones around them: start, end and weight
    let mut stretches = Vec::with_capacity(2 * at.len());
    let (mut entered, mut left, mut from) = (0, 0, enters(0));
    while left < at.len() {
        let to = enters(entered).min(leaves(left));
        if entered > left && to > from {
            let share = (entered - left) as f64 / at.len() as f64;
            stretches.push((from, to, (to - from) * share.powf(SHARE_POW)));
        }
        from = to;
        if enters(entered) <= to {
            entered += 1;
        } else {
            left += 1;
        }
    }
    let all: f64 = stretches.iter().map(|s| s.2).sum();
    let (lo, hi) = ((REACH_AT - REACH_SOFT) * all, (REACH_AT + REACH_SOFT) * all);
    let (mut below, mut sum, mut taken) = (0.0, 0.0, 0.0);
    for (from, to, weight) in stretches {
        let (a, b) = (lo.max(below), hi.min(below + weight));
        if b > a {
            sum += (b - a) * (from + (to - from) * ((a + b) / 2.0 - below) / weight);
            taken += b - a;
        }
        below += weight;
    }
    (taken > 0.0).then_some((sum / taken) as f32)
}

/// The gain of the white point at full Whites is `1 / (1 − K)²`, with `K` this cubic of the reach (constant term first).
const STRENGTH: [f64; 4] = [1.8002, -4.0288, 3.4589, -1.1387];
/// The reaches the cubic was fitted between.
const REACH_RANGE: (f64, f64) = (0.18, 1.1);
/// Below full Whites `K` scales by the slider to this power.
const WHITES_POW: f64 = 1.76;
/// `1 − K` stays at or above this: a photo with hardly any light has no white point to move to.
const WHITE_MIN: f64 = 0.22;

/// By how much Whites at `amount` (0..100) multiplies the bright tones of a photo with this reach.
fn white_gain(amount: f64, reach: f64) -> f64 {
    let x = reach.clamp(REACH_RANGE.0, REACH_RANGE.1);
    let strength = STRENGTH.iter().rev().fold(0.0, |sum, c| sum * x + c);
    (1.0 - strength * (amount / 100.0).clamp(0.0, 1.0).powf(WHITES_POW)).max(WHITE_MIN).powi(-2)
}

/// The gain's logarithm changes by at most this much per stop of Exposure ([`FrameTones::white_gain`]), below and above 0. Each base curve
/// brightens a tone by its own amount per stop: these hold on the default one, where they were measured ...
const GAIN_PER_EV: [f64; 2] = [0.7, 0.5];
/// ... and this one on every other, down to the flat generic curve.
const GAIN_PER_EV_FLAT: f64 = 0.35;
/// On its way from Exposure 0 to `ev` the gain is worked out from the photo's tones every this many stops, and in this many
/// steps in between.
const HELD_EVERY: f64 = 0.5;
const HELD_STEPS: u32 = 16;
/// Whites with this gain ([`FrameTones::white_gain`]) on sRGB-encoded linear ProPhoto values: the gain sets in from the dark tones up, and
/// a shoulder brings the result back to white. Black and white stay where they are.
pub(crate) fn whites(gain: f64, entries: usize) -> Lut1 {
    let onset = 0.36 * gain.powf(-1.351);
    // the shoulder's softness; near a gain of 1 it is a corner at white
    let soft = 0.136 * (gain - 1.0).powf(0.581) + 1e-4;
    let shoulder = |v: f64| v.min(1.0) - soft * (-(v - 1.0).abs() / soft).exp().ln_1p();
    let curve = |e: f64| {
        let lift = if e > 0.0 { (gain - 1.0) / (1.0 + (onset / e).powf(1.242)) } else { 0.0 };
        shoulder(e * (1.0 + lift))
    };
    // (the shoulder is a little below 0 at black and below its limit at white)
    let (black, white) = (curve(0.0), curve(1.0));
    Lut1::from_fn(entries, |e| ((curve(f64::from(e)) - black) / (white - black)).clamp(0.0, 1.0) as f32)
}

/// What Blacks +100 adds (stops) at a tone (stops from middle grey, as the base curve sees it).
const BLACKS: [(f64, f64); 10] =
    [(-9.0, 1.72), (-7.0, 1.49), (-5.5, 1.16), (-4.0, 0.90), (-2.5, 0.68), (-1.25, 0.46), (-0.25, 0.26), (0.75, 0.13), (1.75, 0.02), (2.47, 0.0)];
/// Below 100 it scales by the slider to this power.
const BLACKS_POW: f64 = 1.1;
/// The scene's tones a [`BlacksLift`]'s table spans, before the base curve's own offset; it holds its end values outside them.
pub const BLACKS_LO: f32 = -9.0;
pub const BLACKS_HI: f32 = 2.47;
/// Entries of the table.
pub const BLACKS_N: usize = 256;

/// Blacks above 0: stops added to a scene colour by the mean of its channels, so that its hue and saturation stay. CPU and GPU
/// read the same table.
#[derive(Clone, Debug)]
pub struct BlacksLift {
    /// The stops at tones evenly spaced from [`BLACKS_LO`] to [`BLACKS_HI`], as the base curve sees them.
    pub table: Vec<f32>,
    /// What the base curve adds to a scene tone itself ([`curve_ev`]).
    pub curve_ev: f32,
}

impl BlacksLift {
    /// The lift of `s` on `info`; `None` where Blacks is not above 0 or keeps its older operator.
    pub fn new(s: &DevelopSettings, info: &SourceInfo) -> Option<BlacksLift> {
        blacks_lift_scene(s, info).then(|| BlacksLift::at(s.light.blacks, curve_ev(s, info)))
    }

    /// Blacks at `amount` for a base curve with the offset `curve_ev`.
    fn at(amount: f64, curve_ev: f32) -> BlacksLift {
        let curve = MonotoneCurve::new(&BLACKS);
        let k = (amount / 100.0).min(1.0).powf(BLACKS_POW);
        let (lo, hi) = (f64::from(BLACKS_LO), f64::from(BLACKS_HI));
        let tone = |i: usize| (lo + (hi - lo) * i as f64 / (BLACKS_N - 1) as f64).clamp(lo, hi);
        BlacksLift { table: (0..BLACKS_N).map(|i| (k * curve.eval(tone(i))) as f32).collect(), curve_ev }
    }

    /// The stops added at the scene tone `tone`.
    fn stops(&self, tone: f32) -> f32 {
        let at = ((tone + self.curve_ev - BLACKS_LO) / (BLACKS_HI - BLACKS_LO)).clamp(0.0, 1.0) * (BLACKS_N - 1) as f32;
        let i = (at as usize).min(BLACKS_N - 2);
        let (a, b) = (self.table.get(i).copied().unwrap_or(0.0), self.table.get(i + 1).copied().unwrap_or(0.0));
        a + (b - a) * (at - i as f32)
    }

    /// The linear Rec.2020 scene colour `c`, lifted.
    #[inline]
    pub(crate) fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let gain = self.stops(log_mean(c)).exp2();
        c.map(|v| v * gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` tones evenly spaced from `lo` to `hi`.
    fn ramp(lo: f32, hi: f32, n: usize) -> impl Iterator<Item = f32> {
        (0..n).map(move |i| lo + (hi - lo) * (i as f32 + 0.5) / n as f32)
    }

    /// The rule's own numbers, worked out by a separate program (`docs/levels.md`): they tie the code to what was measured.
    #[test]
    fn the_rule_is_the_one_that_was_measured() {
        let near = |got: f32, want: f32, what: &str| assert!((got - want).abs() < 2e-3, "{what}: {got}, not {want}");
        near(reach(ramp(-8.0, 2.0, 26_600)).unwrap(), 0.7436, "reach of a long ramp");
        near(reach(ramp(-4.0, 0.0, 26_600)).unwrap(), 0.5081, "reach of a short one");
        let patch = ramp(-8.0, -1.0, 21_280).chain(std::iter::repeat_n(2.0, 5_320));
        near(reach(patch).unwrap(), 0.3956, "reach of a dark ramp beside a bright patch");
        for (x, amount, want) in [
            (0.3, 50.0, [0.0577, 0.2920, 0.6400, 0.9207, 0.9949]),
            (0.3, 100.0, [0.5367, 0.9884, 0.9999, 1.0, 1.0]),
            (0.5, 50.0, [0.0525, 0.2351, 0.5023, 0.7729, 0.9690]),
            (0.5, 100.0, [0.1213, 0.6479, 0.9702, 0.9987, 0.9999]),
            (0.7, 50.0, [0.0511, 0.2156, 0.4475, 0.6840, 0.9121]),
            (0.7, 100.0, [0.0599, 0.3131, 0.6838, 0.9451, 0.9967]),
            (0.9, 50.0, [0.0506, 0.2074, 0.4225, 0.6402, 0.8585]),
            (0.9, 100.0, [0.0524, 0.2336, 0.4983, 0.7667, 0.9668]),
        ] {
            let curve = whites(white_gain(amount, x), 1024);
            for (e, want) in [0.05, 0.2, 0.4, 0.6, 0.8].into_iter().zip(want) {
                near(curve.eval(e), want, &format!("Whites {amount} at reach {x}, {e}"));
            }
        }
        for (tone, full, half) in [(-6.0, 1.272, 0.593), (-3.0, 0.755, 0.352), (0.0, 0.223, 0.104), (1.0, 0.098, 0.046)] {
            near(BlacksLift::at(100.0, 0.0).stops(tone), full, &format!("Blacks +100 at {tone}"));
            near(BlacksLift::at(50.0, 0.0).stops(tone), half, &format!("Blacks +50 at {tone}"));
        }
    }

    /// The camera's offset moves the whole lift: past its bright end nothing is added, and its dark end is reached.
    #[test]
    fn the_cameras_offset_shifts_the_lift_with_its_ends() {
        let plain = BlacksLift::at(100.0, 0.0);
        for ev in [-0.1, 0.35] {
            let lift = BlacksLift::at(100.0, ev);
            for tone in [-12.0, -9.2, -5.0, 0.0, 2.4, 2.5, 3.0, 9.0] {
                assert_eq!(lift.stops(tone), plain.stops(tone + ev), "{ev} at {tone}");
            }
            assert_eq!(lift.stops(3.0), 0.0, "{ev}");
        }
    }

    #[test]
    fn whites_works_harder_the_less_far_the_tones_reach_and_never_swaps_two() {
        for amount in [1.0, 10.0, 50.0, 100.0] {
            let curves: Vec<Lut1> = [0.0, 0.3, 0.5, 0.7, 0.9, 1.1, 1.3].map(|x| whites(white_gain(amount, x), 1024)).into();
            for c in &curves {
                assert!(c.v.windows(2).all(|w| w[0] <= w[1]) && c.eval(0.0) == 0.0 && c.eval(1.0) == 1.0, "{amount}");
            }
            assert!(curves.windows(2).all(|w| w[0].eval(0.4) >= w[1].eval(0.4)) && curves[1].eval(0.4) > curves[4].eval(0.4), "{amount}");
        }
    }

    #[test]
    fn a_bright_area_counts_by_its_tone_not_by_its_size() {
        let with = |share: usize| reach(ramp(-8.0, -2.0, 20_000 - share).chain(std::iter::repeat_n(1.5, share))).unwrap();
        let (none, small, large) = (with(0), with(400), with(10_000));
        assert!((large - small).abs() < 0.03, "{small} {large}");
        // tones in between, however few, reach further
        let bright = reach(ramp(-8.0, -2.0, 19_000).chain(ramp(-2.0, 1.5, 1_000))).unwrap();
        assert!(bright > none + 0.2 && bright > large + 0.2, "{none} {large} {bright}");
    }

    #[test]
    fn exposure_and_highlights_move_the_reach() {
        let px: Vec<f32> = ramp(-7.0, 2.0, 20_000).collect();
        let plane = Plane { width: px.len(), height: 1, data: px };
        let tones = FrameTones::of(&plane, &plane, 9.1);
        let at = |ev: f32, highlights: f32| tones.reach(ev, highlights, 0.0).unwrap();
        assert!(at(-1.0, 0.0) < at(0.0, 0.0) - 0.1 && at(0.0, -1.0) < at(0.0, 0.0) - 0.05);
        let none = Plane { width: 1, height: 1, data: vec![f32::NAN] };
        assert!(FrameTones::of(&none, &none, 9.1).reach(0.0, 0.0, 0.0).is_none());
    }

    #[test]
    fn a_sky_pushed_far_past_white_still_counts() {
        // a dark foreground below a bright sky
        let px: Vec<f32> = ramp(-8.0, -2.0, 14_000).chain(ramp(2.0, 2.4, 12_000)).collect();
        let plane = Plane { width: px.len(), height: 1, data: px };
        let tones = FrameTones::of(&plane, &plane, 9.1);
        let gain = |ev: f32, highlights: f32| white_gain(100.0, tones.reach(ev, highlights, 0.35).unwrap().into());
        for other in [-0.6, 0.0, 0.6, 1.0] {
            let exposure: Vec<f64> = (-20..=50).map(|i| gain(i as f32 / 10.0, other)).collect();
            let highlights: Vec<f64> = (-20..=20).map(|i| gain(other, i as f32 / 20.0)).collect();
            for drag in [exposure, highlights] {
                assert!(drag.windows(2).all(|w| w[1] < 1.03 * w[0]), "{other}: {drag:?}");
            }
        }
        // the photo's own tones are held where the rule was fitted
        let far = |hi: f32| {
            let px: Vec<f32> = ramp(-4.0, 3.0, 9_000).chain(ramp(3.6, hi, 1_000)).collect();
            let plane = Plane { width: px.len(), height: 1, data: px };
            FrameTones::of(&plane, &plane, 9.1).reach(0.0, 0.0, 0.0)
        };
        assert_eq!(far(4.0), far(6.0));
    }

    /// Few bright samples that are close together, above a dark photo and a wide gap (review on #6879).
    #[test]
    fn a_small_step_of_exposure_changes_whites_little() {
        let groups = |n: usize, second: f32| {
            let px: Vec<f32> = [(-4.0, 20_000 - 2 * n), (1.9, n), (second, n)].into_iter().flat_map(|(t, n)| std::iter::repeat_n(t, n)).collect();
            let plane = Plane { width: px.len(), height: 1, data: px };
            FrameTones::of(&plane, &plane, 9.1)
        };
        for (n, second) in [(50, 1.906), (30, 1.906), (10, 1.92), (100, 1.92), (500, 1.906)] {
            let tones = groups(n, second);
            let out: Vec<f32> =
                (-100..=100).map(|i| whites(tones.white_gain(100.0, i as f32 / 100.0, 0.0, 0.0, true).unwrap(), 1024).eval(0.2)).collect();
            let step = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
            assert!(step < 0.01, "{n} at {second}: {step}");
        }
    }

    #[test]
    fn full_blacks_never_swaps_two_tones_and_keeps_the_colour() {
        let lift = BlacksLift::at(100.0, 0.0);
        let out: Vec<f32> = ramp(-14.0, 5.0, 2000).map(|t| t + lift.stops(t)).collect();
        assert!(out.windows(2).all(|w| w[1] > w[0]));
        let c = [0.004, 0.002, 0.001];
        let lifted = lift.apply(c);
        assert!(lifted[0] > 1.5 * c[0] && (lifted[0] / lifted[2] - 4.0).abs() < 1e-4, "{lifted:?}");
        assert!(lift.apply([0.0; 3]) == [0.0; 3] && lift.apply([2.0; 3]) == [2.0; 3]);
    }
}
