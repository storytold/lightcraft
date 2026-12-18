//! Convert Negative: a scan of a film negative rendered as a positive ([`lightcraft_film`]), the
//! first thing the scene-linear stage does, so every later stage (white balance, tone, colour,
//! masks) edits the positive.
//!
//! The film model works per channel on what the scanner saw, in the channels of the scan's own
//! rendering: the source (linear Rec.2020) is taken to linear sRGB, converted, and taken back. The
//! scan's measurement is part of the settings ([`Negative::measured`]), so a draft, a zoomed window
//! and a full-size export all convert with the same numbers.

use lightcraft_color::{Mat3, REC2020, SRGB};
use lightcraft_develop::{DevelopSettings, Negative, NegativeMeasurement};
use lightcraft_film::{Analysis, Converter, Encoding, Look, Measurement, Params, Preset, Sliders, Tables, Tone, WbPreset};
use lightcraft_raster::{Rgb32f, par_rows};

use crate::geometry::Frame;

pub use lightcraft_film as film;

fn to_srgb() -> Mat3 {
    REC2020.to_space(&SRGB)
}

fn to_rec2020() -> Mat3 {
    SRGB.to_space(&REC2020)
}

fn f32x3(v: [f64; 3]) -> [f32; 3] {
    v.map(|x| x as f32)
}

/// A scan sample inside 0..1 (not a number: 0).
fn unit(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Whether `s` converts a negative: switched on, and its section not switched off with its eye
/// (`develop.sectionEnabled`), which keeps the settings for switching it on again.
pub fn enabled(s: &DevelopSettings) -> bool {
    s.negative.enabled && s.section_enabled("negative")
}

/// The film preset `n` names (Standard for a name no preset has).
pub fn preset_of(n: &Negative) -> &'static Preset {
    Preset::parse(&n.preset).unwrap_or_else(Preset::default_preset)
}

/// The conversion parameters and levels of `n`: the preset with the sliders on top, the advanced
/// controls when the panel is in Advanced, and the levels from the measurement (with a picked film
/// base as black), else from the film base alone.
pub fn params(n: &Negative) -> (Params, Analysis) {
    // (numbers out of range or not numbers, and scan colours outside 0..1, never reach the film model)
    let n = &n.sanitized();
    let preset = preset_of(n);
    let f = |v: f64| v as f32;
    let sliders = Sliders {
        exposure: f(n.exposure),
        brightness: f(n.brightness),
        contrast: f(n.contrast),
        temp: f(n.temp),
        tint: f(n.tint),
        saturation: f(n.saturation),
    };
    let mut p = preset.params(&sliders);
    let picked = if n.advanced { n.base.map(f32x3) } else { None };
    if n.advanced {
        if let Some(t) = Tone::parse(&n.tone) {
            p.tone = t;
        }
        if let Some(l) = Look::parse(&n.look) {
            p.look = l;
        }
        if let Some(wb) = WbPreset::parse(&n.wb) {
            p.wb = wb;
        }
        p.lights = f(n.highlights);
        p.darks = f(n.shadows);
        p.whites = f(n.whites);
        p.blacks = f(n.blacks);
        p.fade = f(n.fade);
        p.glow = f(n.glow);
        p.range = f(n.range);
    }
    let measured = n.measured.and_then(|m| {
        let m = measurement_of(&m);
        Some((m.analysis(picked)?, m.balance))
    });
    let analysis = match measured {
        Some((a, balance)) => {
            // (a picked gray point states what is neutral: the scene-average balance, which acts
            // on the mid-tones after the white balance, would tint it again. One that can't be made
            // gray, on the film base for one, is ignored by the converter, and the balance stays)
            p.balance = if gray_used(n, &a, &p) { [1.0; 3] } else { balance };
            a
        }
        None => Analysis::from_base(picked.unwrap_or_else(|| preset.base_linear()), p.film_gamma),
    };
    (p, analysis)
}

/// Whether the converter uses the picked gray point of `n` (Advanced) to make that colour gray: it
/// can't for a sample that levels to black in a channel.
fn gray_used(n: &Negative, a: &Analysis, p: &Params) -> bool {
    n.advanced && n.gray.is_some_and(|g| Converter::new(a, p, Encoding::Linear, Some(f32x3(g))).neutral_used())
}

/// Whether the picked gray point of `n` replaces the measured balance: it is used (Advanced, and it
/// can be made gray).
pub fn gray_overrides_balance(n: &Negative) -> bool {
    let n = &n.sanitized();
    let (p, a) = params(n);
    gray_used(n, &a, &p)
}

fn measurement_of(m: &NegativeMeasurement) -> Measurement {
    Measurement { base: f32x3(m.base), black: f32x3(m.black), white: f32x3(m.white), balance: f32x3(m.balance) }
}

/// The converter of `n`, for linear sRGB samples.
pub fn converter(n: &Negative) -> Converter {
    let n = &n.sanitized();
    let (p, a) = params(n);
    let neutral = if n.advanced { n.gray.map(f32x3) } else { None };
    Converter::new(&a, &p, Encoding::Linear, neutral)
}

/// The conversion of `s` one pixel at a time, for stages that read only some of the source's
/// pixels.
pub struct Pixels {
    converter: Converter,
    tables: Box<Tables>,
    into: [[f32; 3]; 3],
    back: [[f32; 3]; 3],
}

impl Pixels {
    /// `None` when the settings convert no negative.
    pub fn of(s: &DevelopSettings) -> Option<Pixels> {
        if !enabled(s) {
            return None;
        }
        let converter = converter(&s.negative);
        let mut tables = Box::new(Tables::blank());
        converter.tables(&mut tables);
        Some(Pixels { converter, tables, into: to_srgb().to_f32(), back: to_rec2020().to_f32() })
    }

    /// `px` (linear Rec.2020, a plain scan) as a positive.
    pub fn convert(&self, px: [f32; 3]) -> [f32; 3] {
        let mul = |m: &[[f32; 3]; 3], v: [f32; 3]| m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2]);
        let scan = mul(&self.into, px).map(unit);
        mul(&self.back, self.converter.convert_with(&self.tables, scan))
    }
}

/// Converts `img` (linear Rec.2020, a plain scan) in place when the settings convert a negative.
pub fn apply(img: &mut Rgb32f, s: &DevelopSettings) {
    apply_in(img, s, None);
}

/// [`apply`] for `img` as the output of `frame`: the blank canvas a lens or perspective warp leaves
/// around the photo is not film, so it stays as the warp made it. Coverage comes from the warp's
/// geometry, as in `local_tone::apply`, not from the pixel values.
pub fn apply_in(img: &mut Rgb32f, s: &DevelopSettings, frame: Option<&Frame>) {
    if !enabled(s) {
        return;
    }
    crate::timed("negative", || {
        let Some(pixels) = Pixels::of(s) else { return };
        let (w, h) = (img.width, img.height);
        let cover = frame.and_then(|f| f.warp.as_ref().map(|wp| (wp, f.out_to_oriented(w, h))));
        par_rows(&mut img.data, w, |y, row| {
            for (x, px) in row.iter_mut().enumerate() {
                if cover.as_ref().is_some_and(|(wp, o2t)| !wp.covers(o2t, x, y)) {
                    continue;
                }
                *px = pixels.convert(*px);
            }
        });
    });
}

/// The conversion of one source pixel (linear Rec.2020) to the positive the pipeline sees, for a
/// few samples (a picker): the identity while the settings convert no negative.
pub fn pixel_converter(s: &DevelopSettings) -> impl Fn([f32; 3]) -> [f32; 3] + use<> {
    let on = enabled(s).then(|| {
        let c = converter(&s.negative);
        let mut tables = Box::new(Tables::blank());
        c.tables(&mut tables);
        (c, tables)
    });
    let (into, back) = (to_srgb().to_f32(), to_rec2020().to_f32());
    move |px| {
        let Some((c, tables)) = &on else { return px };
        let mul = |m: &[[f32; 3]; 3], v: [f32; 3]| m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2]);
        mul(&back, c.convert_with(tables, mul(&into, px).map(unit)))
    }
}

/// `src` as the rest of the pipeline sees it: converted to a positive when the settings convert a
/// negative. For the automatic adjustments (Auto, auto white balance and its selector, the B&W
/// mix), which measure the source directly.
pub fn positive<'a>(src: &'a Rgb32f, s: &DevelopSettings) -> std::borrow::Cow<'a, Rgb32f> {
    if !enabled(s) {
        return std::borrow::Cow::Borrowed(src);
    }
    let mut img = src.clone();
    apply(&mut img, s);
    std::borrow::Cow::Owned(img)
}

/// The linear sRGB colour of one source pixel (linear Rec.2020), clamped to 0..1 as [`apply`] reads it. The
/// picker stores [`scan_colour_mean`] of a neighbourhood, built from this.
pub fn scan_colour(rec2020: [f32; 3]) -> [f64; 3] {
    to_srgb().apply(rec2020.map(f64::from)).map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
}

/// The picker's colour for a neighbourhood of source pixels (linear Rec.2020): each pixel is taken
/// to linear sRGB and clamped to 0..1 as [`apply`] does before it converts, then the colours are
/// averaged. Clamping the average instead would store a colour no rendered pixel has.
pub fn scan_colour_mean(pixels: &[[f32; 3]]) -> [f64; 3] {
    let mut acc = [0.0f64; 3];
    for px in pixels {
        let c = scan_colour(*px);
        for i in 0..3 {
            acc[i] += c[i];
        }
    }
    acc.map(|v| v / pixels.len().max(1) as f64)
}

/// The scan's pixels as the measurement and the picker read them: linear sRGB, 0..1 (the space a
/// stored film base is in), for [`lightcraft_film::find_frame`].
pub fn scan_values(src: &Rgb32f) -> Vec<[f32; 3]> {
    let m = to_srgb().to_f32();
    src.data.iter().map(|v| m.map(|r| unit(r[0] * v[0] + r[1] * v[1] + r[2] * v[2]))).collect()
}

/// Measures `src` (linear Rec.2020: the area to measure, which the caller has cut from the scan, as the oriented
/// scan cropped to the photo's crop) as a negative, leaving `border` (a fraction of
/// each edge) out. `neutral` brings each channel's median to the common one (a grey scene
/// average); off, the scene keeps its own colour ([`Negative::measure_neutral`]).
///
/// `border` is 0 to 0.45 (the film model's limit); anything else, including not a number, is an
/// error.
pub fn measure(src: &Rgb32f, border: f64, neutral: bool) -> Result<NegativeMeasurement, String> {
    let mut roll = RollMeasure::new(neutral);
    roll.add(src, border)?;
    roll.finish()
}

/// The measurement of a roll: the frames' samples pooled into one ([`lightcraft_film::Pool`]), added one
/// frame at a time, so the pool keeps their histogram and not the scans. The engine reads up to `read_batch()`
/// scans at once and adds them in turn.
pub struct RollMeasure {
    pool: lightcraft_film::Pool,
    options: lightcraft_film::MeasureOptions,
}

impl RollMeasure {
    /// `neutral` is [`Negative::measure_neutral`] for the one measurement.
    pub fn new(neutral: bool) -> Self {
        Self { pool: lightcraft_film::Pool::new(), options: lightcraft_film::MeasureOptions { neutral, ..Default::default() } }
    }

    /// Adds the samples of `src` (as [`measure`] reads it) inside `border` of each of its edges: 0 to 0.45, else
    /// an error.
    pub fn add(&mut self, src: &Rgb32f, border: f64) -> Result<(), String> {
        use rayon::prelude::*;
        if !border.is_finite() || !(0.0..=0.45).contains(&border) {
            return Err(format!("the border must be between 0 and 0.45 of each edge, not {border}"));
        }
        let m = to_srgb().to_f32();
        let o = &self.options;
        // The film measurement reads at most `max_samples` pixels on a regular grid: convert only a
        // grid of that size (every `step`th pixel of every `step`th row), not the whole scan.
        let (w, h) = (src.width, src.height);
        let step = (((w as f64 * h as f64) / o.max_samples.max(1) as f64).sqrt().ceil() as usize).max(1);
        let (sw, sh) = (w.div_ceil(step), h.div_ceil(step));
        let px: Vec<[f32; 3]> = (0..sh)
            .into_par_iter()
            .flat_map_iter(|y| {
                let row = &src.data[(y * step * w).min(src.data.len())..];
                (0..sw).map(move |x| match row.get(x * step) {
                    Some(v) => m.map(|r| unit(r[0] * v[0] + r[1] * v[1] + r[2] * v[2])),
                    None => [0.0; 3],
                })
            })
            .collect();
        self.pool.add(&lightcraft_film::measure::Frame { pixels: &px, w: sw, h: sh, border: border as f32 }, o)
    }

    /// The one measurement of the frames added.
    pub fn finish(&self) -> Result<NegativeMeasurement, String> {
        let m = self.pool.finish(&self.options)?;
        let d = |v: [f32; 3]| v.map(f64::from);
        Ok(NegativeMeasurement { base: d(m.base), black: d(m.black), white: d(m.white), balance: d(m.balance) })
    }
}

/// A scan pixel (linear Rec.2020) whose channels sit at `u` between the default conversion's
/// black (0, the film base) and white (1), for tests of the stages that read the converted photo.
#[cfg(test)]
pub(crate) fn scan_of(u: [f32; 3]) -> [f32; 3] {
    let preset = preset_of(&Negative::default());
    let (base, gamma) = (preset.base_linear(), preset.scan_gamma());
    let srgb = [0, 1, 2].map(|ch| base[ch] * (-u[ch] * lightcraft_film::RANGE_STOPS * gamma[ch]).exp2());
    to_rec2020().to_f32().map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_film::{RANGE_STOPS, film};

    const BASE: [f32; 3] = [0.6, 0.35, 0.15];

    /// A negative of a grey ramp (left dark, right bright), in linear Rec.2020, with a border of
    /// unexposed film.
    fn scan(w: usize, h: usize) -> Rgb32f {
        let back = to_rec2020().to_f32();
        let mut img = Rgb32f::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= w / 10 && x < w - w / 10 && y >= h / 10 && y < h - h / 10;
                let s = x as f32 / (w - 1) as f32;
                let e = (s * RANGE_STOPS).exp2();
                let srgb = if inside { [0, 1, 2].map(|ch| film::transmittance(e, BASE[ch])) } else { BASE };
                img.data[y * w + x] = back.map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2]);
            }
        }
        img
    }

    #[test]
    fn off_leaves_the_image_alone() {
        let mut img = scan(60, 40);
        let before = img.clone();
        apply(&mut img, &DevelopSettings::default());
        assert_eq!(img.data, before.data);
    }

    #[test]
    fn a_measured_negative_turns_positive_and_grey_stays_grey() {
        let (w, h) = (120, 80);
        let mut img = scan(w, h);
        let measured = measure(&img, 0.12, true).unwrap();
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        s.negative.measured = Some(measured);
        apply(&mut img, &s);
        let at = |x: usize| img.data[h / 2 * w + x];
        let (dark, bright) = (at(w / 5), at(w - w / 5));
        let luma = |c: [f32; 3]| c[0] + c[1] + c[2];
        assert!(luma(bright) > luma(dark) + 0.3, "the denser side is the brighter one now: {dark:?} {bright:?}");
        let mid = at(w / 2);
        for (a, b) in [(0, 1), (1, 2), (0, 2)] {
            assert!((mid[a] - mid[b]).abs() < 0.03, "a grey scene stays grey: {mid:?}");
        }
        assert!(img.data.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn the_border_is_the_base_and_converts_to_black() {
        let (w, h) = (60, 40);
        let mut img = scan(w, h);
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        s.negative.advanced = true;
        s.negative.base = Some(scan_colour(img.data[0]));
        apply(&mut img, &s);
        assert!(img.data[0].iter().all(|v| v.abs() < 1e-3), "{:?}", img.data[0]);
        // The same base ignored by the Simple panel: the preset's base is not this scan's.
        let mut simple = scan(w, h);
        s.negative.advanced = false;
        apply(&mut simple, &s);
        let gap = simple.data[0].iter().zip(img.data[0]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(gap > 1e-4, "{:?} {:?}", simple.data[0], img.data[0]);
        let mid = scan(w, h).data[h / 2 * w + w / 2];
        let mut inner = scan(w, h);
        s.negative.advanced = true;
        apply(&mut inner, &s);
        assert!(inner.data[h / 2 * w + w / 2].iter().sum::<f32>() > 0.05, "the interior is not black (scan {mid:?})");
    }

    #[test]
    fn a_picked_gray_is_gray_in_advanced_and_ignored_in_simple() {
        let (w, h) = (60, 40);
        let at = w * h / 2 + w / 3;
        let raw = scan(w, h);
        let pick = scan_colour(raw.data[at]);
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        s.negative.gray = Some(pick);
        let spread = |c: [f32; 3]| c.iter().cloned().fold(f32::MIN, f32::max) - c.iter().cloned().fold(f32::MAX, f32::min);
        let (mut simple, mut adv) = (raw.clone(), raw.clone());
        apply(&mut simple, &s);
        s.negative.advanced = true;
        apply(&mut adv, &s);
        assert!(spread(adv.data[at]) < 0.02, "{:?}", adv.data[at]);
        let mut none = raw.clone();
        s.negative.advanced = false;
        s.negative.gray = None;
        apply(&mut none, &s);
        assert_eq!(simple.data, none.data, "Simple ignores the gray point");
    }

    /// With a measurement whose balance is not neutral, the picked gray still comes out gray.
    #[test]
    fn a_picked_gray_stays_gray_with_a_measured_balance() {
        let (w, h) = (60, 40);
        let at = w * h / 2 + w / 3;
        let raw = scan(w, h);
        let mut measured = measure(&raw, 0.12, true).unwrap();
        measured.balance = [0.8, 1.0, 1.25];
        let mut s = DevelopSettings {
            negative: Negative {
                enabled: true,
                advanced: true,
                measured: Some(measured),
                gray: Some(scan_colour(raw.data[at])),
                ..Negative::default()
            },
            ..DevelopSettings::default()
        };
        let spread = |c: [f32; 3]| c.iter().cloned().fold(f32::MIN, f32::max) - c.iter().cloned().fold(f32::MAX, f32::min);
        let mut img = raw.clone();
        apply(&mut img, &s);
        assert!(spread(img.data[at]) < 0.02, "{:?}", img.data[at]);
        // without the pick the balance is applied
        s.negative.gray = None;
        let mut balanced = raw.clone();
        apply(&mut balanced, &s);
        assert!(spread(balanced.data[at]) > 0.02, "{:?}", balanced.data[at]);
    }

    /// A gray point that can't be made gray (the film base levels to black) is ignored by the converter, so it
    /// leaves the measured balance as it is.
    #[test]
    fn a_gray_point_that_cannot_neutralise_keeps_the_measured_balance() {
        let raw = scan(60, 40);
        let mut measured = measure(&raw, 0.12, true).unwrap();
        measured.balance = [0.8, 1.0, 1.25];
        let base = measured.base.map(f64::from);
        let mut n = Negative { enabled: true, advanced: true, measured: Some(measured), gray: Some(base), ..Negative::default() };
        assert!(!gray_overrides_balance(&n), "the base is black: nothing to make gray");
        assert_eq!(params(&n).0.balance, f32x3([0.8, 1.0, 1.25].map(f64::from)));
        n.gray = Some(scan_colour(raw.data[60 * 40 / 2 + 20]));
        assert!(gray_overrides_balance(&n));
        assert_eq!(params(&n).0.balance, [1.0; 3]);
        n.advanced = false;
        assert!(!gray_overrides_balance(&n), "Simple ignores the gray point");
    }

    #[test]
    fn simple_ignores_the_advanced_choices_and_advanced_applies_them() {
        let raw = scan(60, 40);
        let run = |advanced: bool| {
            let mut img = raw.clone();
            let negative = Negative { enabled: true, advanced, tone: "linear".into(), blacks: 40.0, fade: 80.0, ..Negative::default() };
            apply(&mut img, &DevelopSettings { negative, ..DevelopSettings::default() });
            img
        };
        let plain = {
            let mut img = raw.clone();
            apply(&mut img, &DevelopSettings { negative: Negative { enabled: true, ..Negative::default() }, ..DevelopSettings::default() });
            img
        };
        assert_eq!(run(false).data, plain.data);
        assert_ne!(run(true).data, plain.data);
    }

    /// The Advanced flag alone changes nothing: with every Advanced-only choice at its default, Advanced converts as
    /// Simple does (what lets a flag-only edit leave an Auto white balance alone).
    #[test]
    fn the_advanced_flag_alone_leaves_the_positive_alone() {
        let raw = scan(60, 40);
        for preset in lightcraft_film::PRESETS.iter() {
            let run = |advanced: bool| {
                let mut img = raw.clone();
                let negative = Negative { enabled: true, advanced, preset: preset.name.into(), ..Negative::default() };
                apply(&mut img, &DevelopSettings { negative, ..DevelopSettings::default() });
                img
            };
            assert_eq!(run(true).data, run(false).data, "{}", preset.name);
        }
    }

    #[test]
    fn the_sections_eye_switches_the_conversion_off_and_keeps_it() {
        let raw = scan(30, 20);
        let mut s = DevelopSettings { negative: Negative { enabled: true, ..Negative::default() }, ..DevelopSettings::default() };
        assert!(enabled(&s));
        s.disabled_sections.push("negative".into());
        assert!(!enabled(&s), "the eye is off");
        assert!(matches!(positive(&raw, &s), std::borrow::Cow::Borrowed(_)), "the automatic adjustments see the scan");
        let mut img = raw.clone();
        apply(&mut img, &s);
        assert_eq!(img.data, raw.data, "renders show the scan");
        assert!(!crate::lin_needs_cpu_stage(&crate::SourceInfo::default(), &s));
        assert!(s.negative.enabled, "the conversion is kept for switching the section on again");
    }

    #[test]
    fn an_unknown_preset_is_standard() {
        let n = Negative { preset: "no such film".into(), ..Negative::default() };
        assert_eq!(preset_of(&n).name, preset_of(&Negative::default()).name);
    }

    #[test]
    fn positive_borrows_when_off_and_matches_apply_when_on() {
        let raw = scan(30, 20);
        assert!(matches!(positive(&raw, &DevelopSettings::default()), std::borrow::Cow::Borrowed(_)));
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        let mut applied = raw.clone();
        apply(&mut applied, &s);
        assert_eq!(positive(&raw, &s).data, applied.data);
    }

    #[test]
    fn the_picker_clamps_each_pixel_before_it_averages() {
        // two sRGB samples either side of the clamp: 1.8 renders as 1.0 and -0.4 as 0.0
        let back = to_rec2020().to_f32();
        let px = |g: f32| back.map(|r| (r[0] + r[1] + r[2]) * g);
        let mean = scan_colour_mean(&[px(1.8), px(-0.4)]);
        for c in mean {
            assert!((c - 0.5).abs() < 1e-5, "{mean:?}");
        }
        // clamping the average would give (1.8 - 0.4) / 2 = 0.7
        assert!(scan_colour([0, 1, 2].map(|i| (px(1.8)[i] + px(-0.4)[i]) / 2.0)).iter().all(|c| (c - 0.7).abs() < 1e-5));
    }

    #[test]
    fn a_pixel_converts_as_the_image_does() {
        let raw = scan(30, 20);
        let mut s = DevelopSettings::default();
        let off = pixel_converter(&s);
        assert_eq!(off(raw.data[40]), raw.data[40]);
        s.negative.enabled = true;
        let mut img = raw.clone();
        apply(&mut img, &s);
        let on = pixel_converter(&s);
        assert_eq!(on(raw.data[40]), img.data[40]);
    }

    #[test]
    fn the_cpu_stage_runs_for_a_negative_only_when_it_is_on() {
        let info = crate::SourceInfo::default();
        let mut s = DevelopSettings::default();
        assert!(!crate::lin_needs_cpu_stage(&info, &s) && !crate::lin_needs_cpu(&s, &info));
        s.negative.enabled = true;
        assert!(crate::lin_needs_cpu_stage(&info, &s) && crate::lin_needs_cpu(&s, &info));
    }

    #[test]
    fn measure_rejects_a_border_that_is_not_one_and_ignores_bad_pixels() {
        let mut img = scan(60, 40);
        for b in [f64::NAN, -0.1, 0.5, f64::INFINITY] {
            assert!(measure(&img, b, true).is_err(), "{b}");
        }
        img.data[100] = [f32::NAN, f32::INFINITY, -5.0];
        let m = measure(&img, 0.12, true).unwrap();
        for c in [m.base, m.black, m.white, m.balance].into_iter().flatten() {
            assert!(c.is_finite());
        }
    }

    #[test]
    fn hostile_settings_never_poison_the_image() {
        let mut img = scan(30, 20);
        img.data[3] = [f32::NAN, f32::INFINITY, -5.0];
        img.data[4] = [f32::NEG_INFINITY, f32::NAN, 1e30];
        let negative = Negative {
            enabled: true,
            advanced: true,
            preset: "no such film".into(),
            tone: "nope".into(),
            exposure: f64::NAN,
            range: f64::INFINITY,
            brightness: 1e300,
            contrast: f64::NEG_INFINITY,
            temp: f64::NAN,
            tint: -1e9,
            saturation: f64::INFINITY,
            highlights: f64::NAN,
            shadows: 1e9,
            whites: f64::NAN,
            blacks: -1e9,
            fade: f64::INFINITY,
            glow: f64::NAN,
            wb: "nope".into(),
            look: "nope".into(),
            base: Some([f64::NAN, -1.0, 1e30]),
            gray: Some([f64::NAN, 0.0, 9.0]),
            measured: Some(NegativeMeasurement { base: [0.0; 3], black: [f64::NAN; 3], white: [1.0; 3], balance: [f64::INFINITY; 3] }),
            measure_neutral: true,
            measure_border: f64::NAN,
        };
        apply(&mut img, &DevelopSettings { negative, ..DevelopSettings::default() });
        assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{:?}", &img.data[..6]);
        assert!(measure(&Rgb32f::new(0, 0), 0.08, true).is_err());
    }
}
