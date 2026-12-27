//! Process V18's mixer stage ([`lightcraft_develop::Process::V18`]): from V45 Calibration's red, green and blue
//! primaries, then the colour mixer. `docs/mixer-stage.md` records
//! how the model was measured and fitted.
//!
//! - Each slider's effect comes from a fitted model (`mixer_stage_model`, written by `tools/lr_mixer_charts.py fit`):
//!   each band has a centre and a width on each side, shared by its Hue, Saturation and Luminance sliders; each kind
//!   of slider has a gain that grows faster than linearly with the amount and a dependence on the colour's chroma and
//!   lightness; each band scales them per slider and output ([`response`]).
//! - The bands differ from those of V17 and earlier: their centres sit elsewhere on the hue circle (Orange at OkLab hue 50, not 82), Blue
//!   is wider and Red and Magenta narrower.
//! - All 24 mixer sliders act on the same input colour: their hue and lightness changes add and their chroma changes
//!   multiply.
//! - Calibration's 6 sliders are a fitted 3 × 3 matrix on linear ProPhoto RGB that keeps greys grey
//!   ([`calibration_matrix`]), applied as that matrix (moved to linear Rec.2020) before the mixer.
//! - The mixer acts before the tone curves.
//!
//! The stage runs after the tone map and Process V4's calibrated Contrast and Blacks, before the curve stage
//! ([`crate::curve_stage`]). It replaces the mixer of V17 and earlier in [`crate::colorops::ColorOps`] and, from V45, the
//! calibration matrix of V1 to V41 before the tone map (`FinishParams::calib`); Calibration's Shadows tint stays V17's.

use lightcraft_color::perceptual::{lab_to_lch, lch_to_lab, oklab_from_2020, oklab_to_2020};
use lightcraft_develop::{DevelopSettings, Process, Treatment};

use crate::mixer_stage_model as m;

/// Hue bins per table row (5° each, from OkLab hue 0).
pub const HUES: usize = 72;
/// Table rows per output: 3 lightness levels × 3 chroma levels, lightness major.
pub const ROWS: usize = 9;
/// Outputs per row: hue shift, chroma, lightness change.
const OUTPUTS: usize = 3;
/// Values of the combined table: [`ROWS`] × outputs × [`HUES`].
pub const TABLE_LEN: usize = ROWS * OUTPUTS * HUES;
/// Mixer sliders: bands (red … magenta) × (hue, saturation, luminance).
const SLIDERS: usize = 24;
/// Calibration's sliders: the primaries (red, green, blue) × (hue, saturation).
const CAL_SLIDERS: usize = 6;
/// Where the combined table samples the model: OkLab lightness levels.
const LIGHT: [f32; 3] = [0.55, 0.78, 0.92];
/// The table's chroma levels per lightness level: bright colours reach less chroma, so their levels sit lower.
const CHROMA: [[f32; 3]; 3] = [[0.07, 0.13, 0.19], [0.045, 0.09, 0.14], [0.025, 0.05, 0.09]];

/// The stage's combined response table: per row (lightness level × 3 + chroma level), output and hue bin, the hue
/// shift (radians), the chroma factor and the lightness change of every slider together, sampled from the model.
#[derive(Clone, Debug)]
pub struct MixerStage {
    /// OkLab chroma of the table's chroma levels, per lightness level ([`CHROMA`]).
    pub chroma: [[f32; 3]; 3],
    /// OkLab lightness of the table's lightness levels ([`LIGHT`]).
    pub light: [f32; 3],
    /// Calibration's red, green and blue primaries as one matrix on linear Rec.2020, applied first (`None`: all at
    /// 0). Exact at every lightness and chroma, unlike a table sampled at [`LIGHT`].
    pub calibration: Option<[[f32; 3]; 3]>,
    /// The mixer, applied to calibration's result (`None`: neutral).
    pub table: Option<Box<[f32; TABLE_LEN]>>,
}

/// The fitted response of mixer slider `slider` (band × 3 + kind) output `out` at amount `t` (−1 to 1) for OkLCh
/// chroma `c`, lightness `l` and hue `h` (degrees): a hue shift in degrees, a relative chroma change or a lightness
/// change. `amp · gain(t) · band(h) · level(dc, dl)` with the band's shape shared by its three sliders, and the gain
/// and level dependence shared by all bands' sliders of one kind (docs/mixer-stage.md).
fn response(slider: usize, out: usize, t: f64, c: f64, l: f64, h: f64) -> f64 {
    let (band, kind) = (slider / 3, slider % 3);
    let (Some(k), Some(amp)) = (m::KINDS.get(kind).and_then(|k| k.get(out)), m::AMPS.get(band).and_then(|a| a.get(kind)).and_then(|a| a.get(out)))
    else {
        return 0.0;
    };
    let [g1, g2, g3, g4, g5, g6, ac, al] = *k;
    let (at, dc, dl) = (t.abs(), (c - m::REF_CHROMA.0) / m::REF_CHROMA.1, (l - m::REF_LIGHT.0) / m::REF_LIGHT.1);
    let gain = if t < 0.0 { g1 * at + g2 * at * at + g3 * at * at * at } else { g4 * at + g5 * at * at + g6 * at * at * at };
    amp * gain * band_weight(band, h) * (ac * dc + al * dl).exp()
}

/// The fitted hue weight for one band at OkLCh hue `h` in degrees.
pub(crate) fn band_weight(band: usize, h: f64) -> f64 {
    let Some([centre, left, right]) = m::BANDS.get(band) else {
        return 0.0;
    };
    let d = (h - centre + 180.0).rem_euclid(360.0) - 180.0;
    let z = d / (if d < 0.0 { *left } else { *right }).exp();
    (-0.5 * z * z).exp()
}

/// Calibration's primaries as one 3 × 3 matrix on linear ProPhoto RGB: `I + Σ (A t + Q t²)` over the six sliders at
/// amounts `t` (−1 to 1), `Q` the slider's positive or negative curvature. Every row of `A` and `Q` sums to 0, so greys
/// stay grey ([`m::CALIBRATION`]).
fn calibration_matrix(primaries: &[f64; CAL_SLIDERS]) -> [[f64; 3]; 3] {
    let mut out = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for (fit, a) in m::CALIBRATION.iter().zip(primaries) {
        let t = (a / 100.0).clamp(-1.0, 1.0);
        if t == 0.0 || !t.is_finite() {
            continue;
        }
        let curve = if t > 0.0 { &fit[6..12] } else { &fit[12..18] };
        for (r, row) in out.iter_mut().enumerate() {
            let (a0, a1, q0, q1) = (fit[2 * r], fit[2 * r + 1], curve[2 * r], curve[2 * r + 1]);
            let d = [a0 * t + q0 * t * t, a1 * t + q1 * t * t];
            row[0] += d[0];
            row[1] += d[1];
            row[2] -= d[0] + d[1];
        }
    }
    out
}

/// Calibration's matrix moved to linear Rec.2020 (ProPhoto in, the matrix, Rec.2020 out). `None` when every primary
/// is 0.
fn calibration_2020(primaries: &[f64; CAL_SLIDERS]) -> Option<[[f32; 3]; 3]> {
    if primaries.iter().all(|v| *v == 0.0 || !v.is_finite()) {
        return None;
    }
    let cal = calibration_matrix(primaries);
    let (to, from) = crate::light_v3::prophoto_matrices();
    let f = |m: &[[f32; 3]; 3]| -> [[f64; 3]; 3] { m.map(|r| r.map(f64::from)) };
    let mul = |a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]| -> [[f64; 3]; 3] {
        std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
    };
    let m = mul(&f(&from), &mul(&cal, &f(&to)));
    Some(m.map(|r| r.map(|v| v as f32)))
}

/// The combined table of `(slider, amount)` pairs: hue and lightness changes add, chroma changes multiply.
fn combine(sliders: &[(usize, f32)]) -> Option<Box<[f32; TABLE_LEN]>> {
    let active: Vec<(usize, f64)> = sliders
        .iter()
        .filter(|(i, v)| *v != 0.0 && v.is_finite() && *i < SLIDERS)
        .map(|(i, v)| (*i, (f64::from(*v) / 100.0).clamp(-1.0, 1.0)))
        .collect();
    if active.is_empty() {
        return None;
    }
    let mut t = Box::new([0.0f32; TABLE_LEN]);
    for row in 0..ROWS {
        let (li, ci) = (row / 3, row % 3);
        let l = f64::from(LIGHT.get(li).copied().unwrap_or(0.0));
        let c = f64::from(CHROMA.get(li).and_then(|r| r.get(ci)).copied().unwrap_or(0.0));
        for out in 0..OUTPUTS {
            for bin in 0..HUES {
                let h = bin as f64 * (360.0 / HUES as f64);
                let mut acc = if out == 1 { 1.0 } else { 0.0 };
                for (slider, t) in &active {
                    let r = response(*slider, out, *t, c, l, h) as f32;
                    match out {
                        0 => acc += r.to_radians(),
                        1 => acc *= (1.0 + r).max(0.0),
                        _ => acc += r,
                    }
                }
                if let Some(slot) = t.get_mut((row * OUTPUTS + out) * HUES + bin) {
                    *slot = acc;
                }
            }
        }
    }
    Some(t)
}

/// How much each band (red … magenta) acts on OkLCh hue `h` (radians), 0 to 1: the bands' shape in [`response`]
/// (a centre and a width on each side). The targeted adjustment tool shares a drag out by it, so it moves the bands
/// that render that colour.
pub fn band_weights(h: f32) -> [f32; 8] {
    let h = f64::from(h).to_degrees();
    std::array::from_fn(|band| band_weight(band, h) as f32)
}

/// Position of `x` between the three levels `keys`: (lower, upper, weight of the upper), clamped.
fn level(keys: &[f32; 3], x: f32) -> (usize, usize, f32) {
    if x <= keys[0] {
        (0, 0, 0.0)
    } else if x <= keys[1] {
        (0, 1, (x - keys[0]) / (keys[1] - keys[0]))
    } else if x <= keys[2] {
        (1, 2, (x - keys[1]) / (keys[2] - keys[1]))
    } else {
        (2, 2, 0.0)
    }
}

/// Calibration's primaries as the stage applies them, on linear Rec.2020: from V45, with the section on and a primary
/// set (`None` otherwise). V18 to V41 keep V17's calibration matrix before the tone map
/// (`colorops::scene_colour_matrix`).
pub fn primaries_matrix(s: &DevelopSettings) -> Option<[[f32; 3]; 3]> {
    if s.process.process() < Process::V45 || !s.section_enabled("calibration") {
        return None;
    }
    let mut primaries = [0.0f64; CAL_SLIDERS];
    for (slot, v) in primaries.iter_mut().zip(s.calibration.primaries().iter().flat_map(|(h, sat)| [*h, *sat])) {
        *slot = v;
    }
    calibration_2020(&primaries)
}

impl MixerStage {
    /// The stage for `s`: `None` before V18, or when the mixer and (from V45) calibration's primaries are neutral. A
    /// B&W photo (B&W treatment or a monochrome profile, as `craft_develop::colorops::is_bw`) converts through its B&W
    /// mix in the colour stage: its colour mixer sliders are not shown and must not change the render, but from V45
    /// calibration's primaries still act before that mix, as V17's calibration matrix does.
    pub fn new(s: &DevelopSettings) -> Option<MixerStage> {
        let bw = s.treatment == Treatment::Bw || s.profile.id == "lc.mono" || s.profile.id.starts_with("lc.bw.");
        if s.process.process() < Process::V18 {
            return None;
        }
        let sliders: Vec<(usize, f32)> = if bw {
            Vec::new()
        } else {
            s.mixer.bands().iter().flat_map(|b| [b.hue, b.sat, b.lum]).enumerate().map(|(i, v)| (i, v as f32)).collect()
        };
        let (calibration, table) = (primaries_matrix(s), combine(&sliders));
        (calibration.is_some() || table.is_some()).then_some(MixerStage { chroma: CHROMA, light: LIGHT, calibration, table })
    }

    /// The (hue shift, chroma factor, lightness change) for OkLCh `l`, `c`, `h`: linear in hue, bilinear in the chroma
    /// and lightness levels, clamped to the table's. Below the lowest chroma level the lightness change fades
    /// out towards neutral.
    pub fn look(&self, l: f32, c: f32, h: f32) -> [f32; 3] {
        self.table.as_deref().map_or([0.0, 1.0, 0.0], |t| self.look_in(t, l, c, h))
    }

    /// [`MixerStage::look`] in the combined table `table`.
    fn look_in(&self, table: &[f32; TABLE_LEN], l: f32, c: f32, h: f32) -> [f32; 3] {
        let hd = h.to_degrees().rem_euclid(360.0) / 5.0;
        let i0 = (hd as usize) % HUES;
        let i1 = (i0 + 1) % HUES;
        let fh = hd - hd.floor();
        let (l0, l1, fl) = level(&self.light, l);
        let at = |row: usize, out: usize, bin: usize| table.get((row * OUTPUTS + out) * HUES + bin).copied().unwrap_or(0.0);
        // per lightness level: bilinear in its own chroma keys, the lightness change faded out below the lowest
        let per_level = |m: usize| {
            let keys = self.chroma.get(m).copied().unwrap_or([1.0; 3]);
            let (c0, c1, fc) = level(&keys, c);
            let mut r = [0.0f32; 3];
            for (out, v) in r.iter_mut().enumerate() {
                let hue = |row: usize| at(row, out, i0) * (1.0 - fh) + at(row, out, i1) * fh;
                *v = hue(m * 3 + c0) * (1.0 - fc) + hue(m * 3 + c1) * fc;
            }
            if c < keys[0] {
                r[2] *= (c / keys[0]).max(0.0);
            }
            r
        };
        let (a, b) = (per_level(l0), per_level(l1));
        std::array::from_fn(|k| a[k] * (1.0 - fl) + b[k] * fl)
    }

    /// Calibration's primaries (their matrix, negative channels clipped), then the colour mixer (through OkLCh), on
    /// linear Rec.2020.
    pub fn apply(&self, d: [f32; 3]) -> [f32; 3] {
        let d = match &self.calibration {
            Some(m) => std::array::from_fn(|r| (m[r][0] * d[0] + m[r][1] * d[1] + m[r][2] * d[2]).max(0.0)),
            None => d,
        };
        let Some(t) = self.table.as_deref() else {
            return d;
        };
        let [l, c, h] = lab_to_lch(oklab_from_2020(d));
        let [dh, k, dl] = self.look_in(t, l, c, h);
        oklab_to_2020(lch_to_lab([(l + dl).max(0.0), c * k, h + dh]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::{Hsl, ProcessVersion};

    /// Default settings on process V45, the first with Calibration's primaries in the stage.
    fn v45() -> DevelopSettings {
        DevelopSettings { process: Process::V45.version(), ..Default::default() }
    }

    /// OkLCh of a linear Rec.2020 colour (`h` in radians).
    fn lch_of(d: [f32; 3]) -> [f32; 3] {
        lab_to_lch(oklab_from_2020(d))
    }

    /// Linear Rec.2020 of OkLCh (`h` in degrees).
    fn colour(l: f32, c: f32, h: f32) -> [f32; 3] {
        oklab_to_2020(lch_to_lab([l, c, h.to_radians()]))
    }

    /// Hue change from `a` to `b` in degrees, in -180..180.
    fn hue_shift(a: [f32; 3], b: [f32; 3]) -> f32 {
        let d = (lch_of(b)[2] - lch_of(a)[2]).to_degrees();
        (d + 180.0).rem_euclid(360.0) - 180.0
    }

    /// Every slider's fitted response stays finite and within plausible ranges over the colours the table samples,
    /// and is 0 at amount 0.
    #[test]
    fn the_fitted_responses_stay_plausible() {
        for slider in 0..SLIDERS {
            for out in 0..OUTPUTS {
                // Blue Luminance −100 darkens pale blues and raises their chroma severalfold
                let limit = [180.0, 8.0, 0.5][out];
                for t in [-1.0, -0.6, -0.25, 0.3, 0.75, 1.0] {
                    for (li, row) in CHROMA.iter().enumerate() {
                        for c in row {
                            for bin in 0..HUES {
                                let r = response(slider, out, t, f64::from(*c), f64::from(LIGHT[li]), bin as f64 * 5.0);
                                assert!(r.is_finite() && r.abs() <= limit, "slider {slider} out {out} at {t}: {r}");
                            }
                        }
                    }
                }
                assert_eq!(response(slider, out, 0.0, 0.1, 0.7, 50.0), 0.0);
            }
        }
    }

    /// Calibration keeps greys grey at any setting, and is the identity at 0.
    #[test]
    fn calibration_keeps_greys_grey() {
        let m = calibration_matrix(&[40.0, -70.0, 100.0, 25.0, -100.0, 60.0]);
        for row in m {
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-12, "{m:?}");
        }
        assert_eq!(calibration_matrix(&[0.0; CAL_SLIDERS]), [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert!(calibration_2020(&[0.0; CAL_SLIDERS]).is_none());
    }

    /// Each band acts around its own centre: a slider moves colours at its band's centre more than colours half the
    /// hue circle away.
    #[test]
    fn each_band_acts_around_its_own_centre() {
        for (band, [centre, ..]) in m::BANDS.iter().enumerate() {
            let at = |h: f64| response(band * 3 + 1, 1, 1.0, 0.09, 0.75, h).abs();
            assert!(at(*centre) > 5.0 * at(centre + 180.0), "band {band}: {} vs {}", at(*centre), at(centre + 180.0));
        }
    }

    #[test]
    fn band_weights_peak_at_each_band_and_follow_its_shape() {
        // a skin tone (OkLCh hue about 50) lies in Orange, not Red
        let skin = band_weights(50f32.to_radians());
        let top = skin.iter().copied().fold(0.0f32, f32::max);
        assert_eq!(skin[1], top, "{skin:?}");
        assert!(skin[0] < 0.5 * top, "{skin:?}");
        // every band weighs most at its own centre
        for (band, [centre, ..]) in m::BANDS.iter().enumerate() {
            let w = band_weights((*centre as f32).to_radians());
            assert!((w[band] - 1.0).abs() < 1e-4 && w.iter().all(|v| *v <= w[band]), "{band}: {w:?}");
        }
    }

    #[test]
    fn only_v18_with_a_mixer_or_calibration_gets_the_stage() {
        assert!(MixerStage::new(&v45()).is_none());
        let mut s = v45();
        s.calibration.shadows_tint = 30.0;
        assert!(MixerStage::new(&s).is_none(), "the shadows tint keeps the earlier operator");
        s.calibration.blue_hue = -20.0;
        let cal = MixerStage::new(&s).expect("calibration's primaries have a model");
        assert!(cal.calibration.is_some() && cal.table.is_none());
        s.mixer.orange.sat = 30.0;
        let both = MixerStage::new(&s).expect("stage");
        assert!(both.calibration.is_some() && both.table.is_some());
        s.process = Process::V17.version();
        assert!(MixerStage::new(&s).is_none());
    }

    /// V18 to V41 keep Calibration's primaries as the matrix before the tone map: the stage carries the mixer only,
    /// and the scene colour matrix carries the primaries. From V45 it is the other way round.
    #[test]
    fn calibration_joins_the_stage_from_v45() {
        let mut s = v45();
        s.calibration.blue_hue = -20.0;
        for p in [Process::V18, Process::V28, Process::V30, Process::V31, Process::V37, Process::V41] {
            s.process = p.version();
            assert!(MixerStage::new(&s).is_none(), "{p:?}: calibration alone gets no stage");
            assert!(crate::colorops::scene_colour_matrix(&s).is_some(), "{p:?}: the matrix before the tone map");
            let mut m = s.clone();
            m.mixer.orange.sat = 30.0;
            assert!(MixerStage::new(&m).is_some_and(|st| st.calibration.is_none() && st.table.is_some()), "{p:?}");
        }
        for reserved in [29, 32, 33, 42, 43, 44] {
            s.process = ProcessVersion(reserved);
            assert!(MixerStage::new(&s).is_none(), "{reserved} is reserved and renders as an earlier process");
        }
        s.process = Process::V45.version();
        assert!(MixerStage::new(&s).is_some_and(|st| st.calibration.is_some()));
        assert!(crate::colorops::scene_colour_matrix(&s).is_none(), "the primaries no longer act before the tone map");
    }

    /// `main` saves edits on V41 (and V37 before it): their Calibration keeps the matrix before the tone map, as on
    /// V31, until Update to Current Process moves them to V45.
    #[test]
    fn photos_saved_on_v41_keep_their_calibration_until_updated() {
        use crate::{RenderRequest, SourceInfo, render};
        let src = lightcraft_raster::Rgb32f::from_fn(96, 64, |x, y| {
            let v = 0.02 + 0.01 * x as f32;
            [v * 1.3, v * (0.5 + y as f32 / 64.0), v * 0.6]
        });
        let shot = |p: Process| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            (s.calibration.red_hue, s.calibration.blue_sat) = (40.0, -50.0);
            render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(96, 64)).image
        };
        for p in [Process::V37, Process::V41] {
            assert!(shot(p) == shot(Process::V31), "{p:?} renders Calibration as V31");
        }
        assert!(shot(Process::V45) != shot(Process::V41), "V45 moves the primaries to the mixer stage");
    }

    /// A B&W photo converts through its B&W mix: the colour mixer's sliders, kept from colour mode, leave it alone.
    #[test]
    fn a_bw_photo_gets_no_stage() {
        let mut s = v45();
        s.mixer.orange.sat = 30.0;
        assert!(MixerStage::new(&s).is_some());
        s.treatment = Treatment::Bw;
        assert!(MixerStage::new(&s).is_none(), "B&W treatment");
        s.treatment = Treatment::Color;
        s.profile.id = "lc.mono".into();
        assert!(MixerStage::new(&s).is_none(), "monochrome profile");
    }

    /// Calibration's primaries act before the B&W mix, so a B&W photo keeps them while its mixer sliders drop out.
    #[test]
    fn a_bw_photo_keeps_calibration() {
        let mut s = v45();
        s.treatment = Treatment::Bw;
        s.mixer.orange.sat = 30.0;
        s.calibration.blue_sat = 60.0;
        let bw = MixerStage::new(&s).expect("calibration stays in B&W");
        let mut c = v45();
        c.calibration.blue_sat = 60.0;
        let calibration_only = MixerStage::new(&c).expect("stage");
        let orange = colour(0.6, 0.12, 60.0);
        let blue = colour(0.5, 0.12, 265.0);
        for d in [orange, blue] {
            assert_eq!(bw.apply(d), calibration_only.apply(d), "{d:?}");
        }
    }

    #[test]
    fn calibration_moves_its_primary_and_leaves_grey() {
        let one = |f: &dyn Fn(&mut DevelopSettings)| {
            let mut s = v45();
            f(&mut s);
            MixerStage::new(&s).expect("stage")
        };
        // Blue Saturation +60 makes a saturated blue more colourful and leaves a grey grey
        let blue = colour(0.5, 0.12, 265.0);
        let more = one(&|s| s.calibration.blue_sat = 60.0);
        assert!(lch_of(more.apply(blue))[1] > lch_of(blue)[1] * 1.05, "{:?}", lch_of(more.apply(blue)));
        let grey = [0.2f32; 3];
        assert!(lch_of(more.apply(grey))[1] < 0.005);
        // Red Hue +50 turns a red towards orange
        let red = colour(0.55, 0.15, 25.0);
        assert!(hue_shift(red, one(&|s| s.calibration.red_hue = 50.0).apply(red)) > 2.0);
        // the section switch turns calibration off with it
        let mut s = v45();
        s.calibration.blue_sat = 60.0;
        s.disabled_sections.push("calibration".into());
        assert!(MixerStage::new(&s).is_none());
    }

    #[test]
    fn calibration_acts_on_a_dark_colour_as_on_the_same_colour_brighter() {
        let mut s = v45();
        s.calibration.blue_sat = 80.0;
        let stage = MixerStage::new(&s).expect("stage");
        // a deep blue in the shadows (OkLab L about 0.14) and the same colour with 64 times the light (4× the L)
        let bright = colour(0.56, 0.12, 265.0);
        let dark = bright.map(|v| v / 64.0);
        let ratio = |d: [f32; 3]| lch_of(stage.apply(d))[0] / lch_of(d)[0];
        assert!((ratio(dark) - ratio(bright)).abs() < 1e-3, "{} {}", ratio(dark), ratio(bright));
        let (hd, hb) = (hue_shift(dark, stage.apply(dark)), hue_shift(bright, stage.apply(bright)));
        assert!((hd - hb).abs() < 0.1, "{hd} {hb}");
    }

    #[test]
    fn a_band_moves_its_own_colours_and_leaves_the_others() {
        let mut s = v45();
        s.mixer.orange = Hsl { hue: 0.0, sat: -60.0, lum: 0.0 };
        let st = MixerStage::new(&s).expect("stage");
        // the Orange band's centre sits near OkLab hue 51
        let orange = colour(0.7, 0.1, 55.0);
        let out = st.apply(orange);
        assert!(lch_of(out)[1] < lch_of(orange)[1] * 0.7, "{:?} -> {:?}", lch_of(orange), lch_of(out));
        let blue = colour(0.6, 0.1, 255.0);
        let b = lch_of(st.apply(blue));
        assert!((b[1] / lch_of(blue)[1] - 1.0).abs() < 0.03 && (b[0] - lch_of(blue)[0]).abs() < 0.005, "{b:?}");
    }

    #[test]
    fn hue_and_luminance_follow_the_measured_direction() {
        let mut s = v45();
        s.mixer.blue.hue = -100.0;
        let st = MixerStage::new(&s).expect("stage");
        let blue = colour(0.6, 0.1, 255.0);
        // Blue Hue −100 turns blue towards aqua (lower OkLab hue)
        assert!(hue_shift(blue, st.apply(blue)) < -10.0, "{}", hue_shift(blue, st.apply(blue)));
        let mut s = v45();
        s.mixer.green.lum = -80.0;
        let st = MixerStage::new(&s).expect("stage");
        let green = colour(0.7, 0.1, 140.0);
        assert!(lch_of(st.apply(green))[0] < lch_of(green)[0] - 0.03);
    }

    #[test]
    fn amounts_interpolate_and_grow_with_the_slider() {
        let shift = |v: f64| {
            let mut s = v45();
            s.mixer.yellow.hue = v;
            let st = MixerStage::new(&s).expect("stage");
            let c = colour(0.85, 0.1, 100.0);
            hue_shift(c, st.apply(c)).abs()
        };
        let (a, b, c, d) = (shift(10.0), shift(25.0), shift(60.0), shift(100.0));
        assert!(a < b && b < c && c < d, "{a} {b} {c} {d}");
        assert!(a < b * 0.5, "a small amount does little: {a} vs {b}");
    }

    #[test]
    fn sliders_combine_on_the_same_input() {
        let one = |f: &dyn Fn(&mut DevelopSettings)| {
            let mut s = v45();
            f(&mut s);
            MixerStage::new(&s).expect("stage")
        };
        let a = one(&|s| s.mixer.orange.sat = 40.0);
        let b = one(&|s| s.mixer.orange.lum = -30.0);
        let both = one(&|s| {
            s.mixer.orange.sat = 40.0;
            s.mixer.orange.lum = -30.0;
        });
        // on a table node (lightness and chroma level 1, hue bin 11), where no interpolation blurs the rule
        let (l, c, h) = (a.light[1], a.chroma[1][1], 55f32.to_radians());
        let (ra, rb, r) = (a.look(l, c, h), b.look(l, c, h), both.look(l, c, h));
        assert!((r[1] - ra[1] * rb[1]).abs() < 1e-5, "chroma changes multiply: {ra:?} {rb:?} {r:?}");
        assert!((r[2] - ra[2] - rb[2]).abs() < 1e-5, "lightness changes add");
    }

    #[test]
    fn near_neutral_colours_keep_their_lightness() {
        let mut s = v45();
        s.mixer.red.lum = 100.0;
        s.mixer.blue.sat = 60.0;
        let st = MixerStage::new(&s).expect("stage");
        for g in [0.02f32, 0.18, 0.7] {
            let out = st.apply([g; 3]);
            assert!(out.iter().all(|v| (v - g).abs() < 5e-4 * g.max(0.1)), "{g}: {out:?}");
        }
    }
}
