//! The conversion [`LANES`] samples at a time, for hosts that convert whole images on every slider step.
//!
//! [`Converter::convert_with`] spends most of its time on the channels that cannot use the levels table (see
//! `MIN_TRANSITION_ENTRIES`): one `powf` a sample. On a scan of colour film that is the usual case, not the odd one, because the
//! orange mask leaves the blue layer near 0.05 and all of it falls in a corner of the table. Here every lane takes its power at
//! once. It is the arithmetic of [`Converter::convert_with`] in the same order, so a sample gets the same bits from both.

use crate::color::{self, Encoding};
use crate::power::power;
use crate::{Converter, EXACT_BELOW, LEVELS_CAP, Tables, film, lifted, lookup};

/// Samples per call of [`Converter::convert_lanes`].
pub const LANES: usize = 64;

/// One value per sample.
pub type Lane = [f32; LANES];

impl Converter {
    /// [`Converter::convert_with`] for the first `n` samples of `v`, one lane per channel, in place. What the rest hold
    /// afterwards is unspecified.
    pub fn convert_lanes(&self, t: &Tables, v: &mut [Lane; 3], n: usize) {
        let n = n.min(LANES);
        if self.enc == Encoding::Srgb || self.monochrome {
            for i in 0..n {
                let out = self.convert_with(t, [v[0][i], v[1][i], v[2][i]]);
                (v[0][i], v[1][i], v[2][i]) = (out[0], out[1], out[2]);
            }
            return;
        }
        for (ch, lane) in v.iter_mut().enumerate() {
            self.levelled_lane(t, ch, lane);
        }
        if let Some(h) = self.headroom {
            for i in 0..n {
                let p = self.graded::<true>([v[0][i], v[1][i], v[2][i]]);
                let out = lifted(p, self.toned_with(t, p), h);
                (v[0][i], v[1][i], v[2][i]) = (out[0], out[1], out[2]);
            }
            return;
        }
        self.colour.apply_lanes(v);
        for (ch, lane) in v.iter_mut().enumerate() {
            for x in lane.iter_mut() {
                *x = self.points::<false>(*x);
            }
            for x in lane.iter_mut() {
                *x = if *x < EXACT_BELOW { self.output_entry(*x, ch, t.folded) } else { lookup(&t.output[ch], *x) };
            }
        }
        if t.folded {
            return;
        }
        for i in 0..n {
            let out = self.toning.apply([v[0][i], v[1][i], v[2][i]]);
            (v[0][i], v[1][i], v[2][i]) = (out[0], out[1], out[2]);
        }
        for v in v.iter_mut().flatten() {
            *v = decoded(*v);
        }
    }

    /// The levels of channel `ch` on linear scan samples: the table where it holds, the power where it does not.
    fn levelled_lane(&self, t: &Tables, ch: usize, lane: &mut Lane) {
        let black = t.black[ch];
        if t.exact[ch] {
            let (t_black, exponent, scale) = (self.t_black[ch], self.exponent[ch], self.scale);
            let first_black = least_with_root(black);
            // `power` picks its exact cases by the exponent. Picked here, once a lane, they leave the loop without a branch.
            if exponent == 2.0 {
                levels(lane, t_black, 2.0, scale, first_black);
            } else if exponent == 1.0 {
                levels(lane, t_black, 1.0, scale, first_black);
            } else if exponent == 0.5 {
                levels(lane, t_black, 0.5, scale, first_black);
            } else {
                levels(lane, t_black, exponent, scale, first_black);
            }
            return;
        }
        for x in lane.iter_mut() {
            let u = libm::sqrtf(x.max(0.0));
            *x = if u >= black || u.is_nan() {
                0.0
            } else if u < EXACT_BELOW {
                self.levelled(*x, ch)
            } else {
                lookup(&t.levels[ch], u).max(0.0)
            };
        }
    }
}

/// The levels of a lane of linear scan samples, by the power: black from `first_black` on.
#[inline(always)]
fn levels(lane: &mut Lane, t_black: f32, exponent: f32, scale: f32, first_black: f32) {
    for x in lane.iter_mut() {
        let e = power(t_black / x.max(film::MIN_TRANSMITTANCE), exponent);
        // Black starts at the same square root as in `convert_with`, not where the power reaches 1: the two are a rounding
        // apart, and a low gamma makes that visible. Non-finite input reads as the black point, as in
        // `film::exposure_encoded`: `max` alone would take it for the densest film.
        let lit = x.is_finite() & (*x < first_black);
        *x = if lit { ((e - 1.0) * scale).clamp(0.0, LEVELS_CAP) } else { 0.0 };
    }
}

/// The least `x` whose rounded square root reaches `root`, so that `x < least_with_root(root)` is `sqrtf(x) < root` without
/// the root of every sample.
fn least_with_root(root: f32) -> f32 {
    let mut x = root * root;
    while libm::sqrtf(x) >= root {
        x = x.next_down();
    }
    while libm::sqrtf(x) < root {
        x = x.next_up();
    }
    x
}

/// [`color::srgb_decode`] on a value already in 0..1, with no branch around the power, so a loop of it vectorises.
#[inline(always)]
pub(crate) fn decoded(v: f32) -> f32 {
    let curve = power((v + 0.055) / 1.055, 2.4);
    if v <= color::SRGB_KNEE_ENCODED { v / 12.92 } else { curve }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Analysis, Look, Params, Tone};
    use std::boxed::Box;
    use std::vec::Vec;

    /// Every sample of `scan` comes out of the lanes with the bits it gets from `convert_with`, in runs of every length.
    fn assert_same(c: &Converter, t: &Tables, scan: &[[f32; 3]], what: &str) {
        let (mut rest, mut n) = (scan, 1);
        while !rest.is_empty() {
            let (run, after) = rest.split_at(n.min(rest.len()));
            let mut lanes: [Lane; 3] = [0, 1, 2].map(|ch| core::array::from_fn(|i| run.get(i).map_or(0.02, |s| s[ch])));
            c.convert_lanes(t, &mut lanes, run.len());
            for (i, neg) in run.iter().enumerate() {
                let (got, alone) = ([lanes[0][i], lanes[1][i], lanes[2][i]], c.convert_with(t, *neg));
                assert_eq!(got.map(f32::to_bits), alone.map(f32::to_bits), "{what}: {neg:?} gives {got:?}, alone {alone:?}");
            }
            (rest, n) = (after, n % LANES + 1);
        }
    }

    #[test]
    fn lanes_convert_every_sample_as_convert_with_does() {
        let steep = Params { brightness: 50.0, balance: [0.4, 1.0, 2.5], contrast: 50.0, exposure: -2.0, blacks: -20.0, ..Params::default() };
        let coloured =
            Params { presat: 5.0, temp: 15.0, tint: -10.0, saturation: 40.0, lows_blue: 30.0, highs_red: 20.0, blacks: 20.0, ..Params::default() };
        let weighted = Params { look: Look::Print, saturation: 40.0, mids_red: 25.0, mids_blue: -15.0, blacks: 20.0, ..Params::default() };
        let grey = Params { monochrome: true, balance: [0.8, 1.0, 1.3], ..Params::default() };
        let cases = [Params::default(), Params { tone: Tone::Linear, ..Params::default() }, steep, coloured, weighted, grey];
        // Black and white scan values, and which channels they leave without a levels table: blue on colour film, all on a flat
        // scan, none on a dense one.
        let films = [
            ([0.57, 0.33, 0.048], [0.09, 0.04, 0.003], [false, false, true]),
            ([0.5, 0.45, 0.4], [0.44, 0.38, 0.35], [true; 3]),
            ([0.9, 0.8, 0.7], [0.06, 0.04, 0.05], [false; 3]),
        ];
        // Not transmittances: what a damaged file, or a caller that skips the pipeline's own clean-up, can hold.
        let odd = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.2, -0.0, 0.0, f32::MIN_POSITIVE / 4.0, 1.0, 4.0, f32::MAX];
        let mut t = Box::new(Tables::blank());
        for (p, (black, white, exact)) in cases.iter().flat_map(|p| films.iter().map(move |f| (p, *f))) {
            for enc in [Encoding::Linear, Encoding::Srgb] {
                let a = Analysis::from_scan_values(enc.encode3(black), enc.encode3(black), enc.encode3(white), enc).unwrap();
                let c = Converter::new(&a, p, enc, None);
                c.tables(&mut t);
                if enc == Encoding::Linear {
                    assert_eq!(t.exact, exact, "{p:?} no longer takes the paths it is here for");
                }
                // From past the black point to past the white one, closest together near black, each channel at its own pace.
                let mut samples: Vec<[f32; 3]> = (0..LANES * 18)
                    .map(|i| {
                        let f = [1, 7, 31].map(|k| (i * k % 1151) as f32 / 1150.0);
                        [0, 1, 2].map(|ch| enc.encode(1.02 * black[ch] * libm::powf(white[ch] / black[ch], 1.3 * f[ch] * f[ch])))
                    })
                    .collect();
                for (k, v) in odd.into_iter().enumerate() {
                    for (m, channels) in [&[0][..], &[1], &[2], &[0, 2], &[0, 1, 2]].into_iter().enumerate() {
                        for &ch in channels {
                            samples[k * 101 + m * 7][ch] = v;
                        }
                    }
                }
                assert_same(&c, &t, &samples, &std::format!("{enc:?} {p:?}, exact {:?}", t.exact));
            }
        }
    }

    /// Where a stage clips at 0, a difference in the last bit decides between black and not black, and a low gamma shows it.
    #[test]
    fn samples_about_to_clip_convert_as_they_do_alone() {
        let low = Params { range: 6.0, brightness: 50.0, balance: [0.4; 3], tone: Tone::Linear, ..Params::default() };
        let film = |base| Analysis { base: [base; 3], black: [1.0; 3], white: [32.0; 3] };
        let cases = [
            // The black point moved down: `points` subtracts it from the levels.
            (film(0.01), Params { blacks: -42.0, ..low }, [0.003_986_627_3; 3]),
            // The pre-saturation takes red to 0 with green and blue still over it.
            (film(0.05), Params { presat: 5.0, ..low }, [0.027_442_802, 0.017_974, 0.017_974]),
            // Both, through the colour matrix and the shadow weights of a film look.
            (film(0.05), Params { presat: 5.0, blacks: -20.0, look: Look::Print, ..low }, [0.021, 0.0174, 0.0174]),
        ];
        let mut t = Box::new(Tables::blank());
        for (a, p, near) in cases {
            let c = Converter::new(&a, &p, Encoding::Linear, None);
            c.tables(&mut t);
            // Find where red clips, as the pixel's light changes, and walk the floats on both sides of it.
            let red = |k: f32| c.convert_with(&t, near.map(|v| v * k))[0];
            let (mut dark, mut light) = (1.25f32, 0.75f32);
            assert!(red(dark) == 0.0 && red(light) > 0.0, "{p:?}: red does not clip near {near:?}");
            while light.next_up() < dark {
                let k = (dark + light) / 2.0;
                if red(k) > 0.0 { light = k } else { dark = k }
            }
            let mut scan = Vec::new();
            for ch in 0..3 {
                for d in -400i32..400 {
                    let mut s = near.map(|v| v * light);
                    s[ch] = f32::from_bits(s[ch].to_bits().wrapping_add_signed(d));
                    scan.push(s);
                }
            }
            scan.push(near);
            assert_same(&c, &t, &scan, &std::format!("{p:?}"));
        }
    }

    #[test]
    fn a_sample_at_the_clip_of_an_exact_power_stays_on_its_side() {
        // Stops shown over a measured range of five that make the exponent 2, 1 and ½, and a sample one bit from the clip of each.
        // With the square at 6.292 instead of 6.291_999_8 the first one leaves 8e-9, which the low gamma lifts to 0.024.
        for (range, exponent, v, black) in [(6.0, 2.0, 0.003_986_627_3, true), (3.0, 1.0, 0.006_297_229_3, true), (1.5, 0.5, 0.007_514_474_4, false)]
        {
            let p = Params { range, brightness: 50.0, balance: [0.4; 3], tone: Tone::Linear, blacks: -42.0, ..Params::default() };
            let c = Converter::new(&Analysis { base: [0.01; 3], black: [1.0; 3], white: [32.0; 3] }, &p, Encoding::Linear, None);
            assert_eq!(c.exponent, [exponent; 3]);
            let mut t = Box::new(Tables::blank());
            c.tables(&mut t);
            let mut lanes: [Lane; 3] = [[v; LANES]; 3];
            c.convert_lanes(&t, &mut lanes, LANES);
            let all = [c.convert([v; 3]), c.convert_with(&t, [v; 3]), lanes.map(|l| l[0])];
            assert!(all.iter().flatten().all(|&x| (x == 0.0) == black), "exponent {exponent}: {all:?}");
            let around = std::vec::Vec::from_iter((-400i32..400).map(|d| [f32::from_bits(v.to_bits().wrapping_add_signed(d)); 3]));
            assert_same(&c, &t, &around, "around the clip");
        }
    }

    #[test]
    fn a_short_run_converts_only_its_own_samples_in_black_and_white() {
        let a = Analysis::from_scan_values([0.5; 3], [0.5; 3], [0.05; 3], Encoding::Linear).unwrap();
        let c = Converter::new(&a, &Params { monochrome: true, ..Params::default() }, Encoding::Linear, None);
        let mut t = Box::new(Tables::blank());
        c.tables(&mut t);
        let mut lanes: [Lane; 3] = [[0.2; LANES]; 3];
        c.convert_lanes(&t, &mut lanes, 5);
        let converted = |i: usize| lanes[0][i] != 0.2;
        assert!((0..5).all(converted) && !(5..LANES).any(converted), "{lanes:?}");
    }

    #[test]
    fn lanes_and_convert_with_turn_black_at_the_same_sample() {
        // Low gammas on a flat film, where a rounding error in the levels shows most; no channel has a levels table.
        let low = Params { brightness: 50.0, balance: [0.4; 3], tone: Tone::Linear, ..Params::default() };
        let (black, white) = ([0.5f32, 0.47, 0.43], [0.44, 0.41, 0.38]);
        let a = Analysis::from_scan_values(black, black, white, Encoding::Linear).unwrap();
        let mut t = Box::new(Tables::blank());
        for p in [Params::default(), low, Params { exposure: 5.0, ..low }] {
            let c = Converter::new(&a, &p, Encoding::Linear, None);
            c.tables(&mut t);
            assert_eq!(t.exact, [true; 3]);
            for ch in 0..3 {
                let mut lanes: [Lane; 3] = white.map(|w| [1.05 * w; LANES]);
                // The black point, the 31 samples past it and the 32 before it, one float after another.
                lanes[ch] = core::array::from_fn(|i| f32::from_bits(c.t_black[ch].to_bits() + 31 - i as u32));
                let scan: [[f32; 3]; LANES] = core::array::from_fn(|i| [lanes[0][i], lanes[1][i], lanes[2][i]]);
                assert_same(&c, &t, &scan, &std::format!("{p:?}, channel {ch}"));
            }
        }
    }

    #[test]
    fn least_with_root_splits_samples_where_their_square_root_does() {
        for i in 1..=4000 {
            let root = i as f32 / 3001.0;
            let first = least_with_root(root);
            let (mut below, mut above) = (first, first);
            for _ in 0..8 {
                assert!(libm::sqrtf(above) >= root, "{above:?} is past {root:?}");
                below = below.next_down();
                above = above.next_up();
                assert!(libm::sqrtf(below) < root, "{below:?} is before {root:?}");
            }
        }
    }
}
