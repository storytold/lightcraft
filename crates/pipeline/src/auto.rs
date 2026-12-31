//! Auto tone and auto white balance, backed by `craft_develop::auto`.

use lightcraft_develop::DevelopSettings;
use lightcraft_raster::Rgb32f;

use crate::SourceInfo;

pub use craft_develop::auto::AutoTone;

/// Auto samples the source before WB, just as a small render does. Matrix products
/// clamp negative channels, so transforming first changes the average in a box.
fn proxy(src: &Rgb32f) -> Rgb32f {
    use lightcraft_raster::resample::{Filter, fit};

    // fit clamps each axis to at least one, inventing a black pixel for an empty source.
    if src.data.is_empty() {
        return src.clone();
    }
    let img = fit(src, 512, 512, Filter::Box);
    if img.data.iter().flatten().all(|v| v.is_finite()) {
        return img;
    }
    // Damaged input only: resample validity with RGB so a bad channel removes
    // exactly one source pixel, not the entire box or just that channel.
    let weighted = src.map(|[r, g, b]| if r.is_finite() && g.is_finite() && b.is_finite() { [r, g, b, 1.0] } else { [0.0; 4] });
    fit(&weighted, 512, 512, Filter::Box).map(|[r, g, b, weight]| if weight > 1e-6 { [r / weight, g / weight, b / weight] } else { [f32::NAN; 3] })
}

/// The shared B&W estimator counts every cell toward mean lightness. Give empty
/// cells that same mean and zero chroma so they contribute to no hue band.
fn exclude_empty_cells(img: &mut Rgb32f) {
    let valid = |p: &[f32; 3]| p.iter().all(|v| v.is_finite());
    let count = img.data.iter().filter(|p| valid(p)).count();
    if count == img.len() {
        return;
    }
    let lab = craft_color_transform::oklab::OkLab::for_space(&craft_color_transform::REC2020);
    let sum: f64 = img.data.iter().filter(|p| valid(p)).map(|p| f64::from(lab.from_rgb(*p)[0])).sum();
    let neutral = lab.to_rgb([(sum / count.max(1) as f64) as f32, 0.0, 0.0]);
    for p in &mut img.data {
        if !valid(p) {
            *p = neutral;
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Measurement {
    Tone,
    Bw,
}

/// The shared estimator has no camera-space WB callback or Channel Mixer.
/// Supply the render's scene colours, then ask it to measure them unchanged.
/// Tone estimates exposure from scratch. B&W uses the current exposure once.
fn measure<T>(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    kind: Measurement,
    run: fn(&craft_develop::raster::Rgb32f, &craft_develop::local::WbSource, &craft_develop_model::DevelopSettings) -> T,
) -> T {
    let user = s.effective();
    let s = crate::profiles::effective(&user, info);
    let mut settings = crate::bridge::to_craft_settings(&s);
    let source = crate::bridge::to_craft_wb_source(info);
    let matrix = crate::colorops::scene_colour_matrix(&s);
    let wb = crate::local::wb_matrix_for(info, &s);
    // The shared B&W estimator applies Exposure twice, so a non-zero one is applied here instead.
    let exposed_bw = kind == Measurement::Bw && s.light.exposure != 0.0;
    if matrix.is_none() && wb.is_none() && !exposed_bw {
        return run(&crate::bridge::to_craft_rgb32f(src), &source, &settings);
    }

    let gain = if kind == Measurement::Bw { 2f32.powf(s.light.exposure as f32) } else { 1.0 };
    let mut img = proxy(src);
    img.map_in_place(|p| {
        if !p.iter().all(|v| v.is_finite()) {
            return p;
        }
        let balanced = match &wb {
            Some(m) => crate::colorops::calibrate(p, Some(m), 0.0),
            None => p.map(|v| v.max(0.0)),
        };
        crate::colorops::calibrate(balanced.map(|v| v * gain), matrix.as_ref(), 0.0)
    });
    if kind == Measurement::Bw {
        exclude_empty_cells(&mut img);
    }
    settings.wb.mode = craft_develop_model::WbMode::AsShot;
    settings.light.exposure = 0.0;
    run(&crate::bridge::take_craft_rgb32f(&mut img), &source, &settings)
}

/// Log-average luminance after white balance and the scene colour matrix, in EV relative to middle grey.
pub fn scene_log_mean(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<f64> {
    measure(src, info, s, Measurement::Tone, craft_develop::auto::scene_log_mean)
}

/// Auto tone settings for `src`. Those of a scene are made for a raw: they give its flat, unexposed light an exposure
/// and contrast. The positive of a negative ([`crate::negative::carried`]) has its white and the film's contrast from
/// the conversion, so it keeps them, and Auto only makes up for the mid-tones a long Dynamic Range darkens
/// ([`crate::negative::range_lift`]).
pub fn auto_tone(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> AutoTone {
    let mut a = measure(src, info, s, Measurement::Tone, craft_develop::auto::auto_tone);
    if crate::negative::carried(s) {
        let exposure = (crate::negative::range_lift(s, info.raw) * 100.0).round() / 100.0;
        a = AutoTone { exposure, vibrance: a.vibrance, saturation: a.saturation, ..AutoTone::default() };
    }
    let mut deltas = crate::profiles::slider_deltas(
        s,
        info,
        [
            "light.exposure",
            "light.contrast",
            "light.highlights",
            "light.shadows",
            "light.whites",
            "light.blacks",
            "color.vibrance",
            "color.saturation",
        ],
    );
    if crate::negative::carried(s) {
        // (what a profile adds to the light is part of the light Auto keeps)
        deltas[..6].fill(0.0);
    }
    let [exp, con, hi, sh, wh, bl, vib, sat] = deltas;
    a.exposure = (a.exposure - exp).clamp(-5.0, 5.0);
    a.contrast = (a.contrast - con).clamp(-100.0, 100.0);
    a.highlights = (a.highlights - hi).clamp(-100.0, 100.0);
    a.shadows = (a.shadows - sh).clamp(-100.0, 100.0);
    a.whites = (a.whites - wh).clamp(-100.0, 100.0);
    a.blacks = (a.blacks - bl).clamp(-100.0, 100.0);
    a.vibrance = (a.vibrance - vib).clamp(-100.0, 100.0);
    a.saturation = (a.saturation - sat).clamp(-100.0, 100.0);
    a
}

/// Auto B&W mix for `src`.
pub fn auto_bw_mix(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> [f64; 8] {
    let mut mix = measure(src, info, s, Measurement::Bw, craft_develop::auto::auto_bw_mix);
    let deltas =
        crate::profiles::slider_deltas(s, info, ["bw.red", "bw.orange", "bw.yellow", "bw.green", "bw.aqua", "bw.blue", "bw.purple", "bw.magenta"]);
    for (v, d) in mix.iter_mut().zip(deltas) {
        *v = (*v - d).clamp(-100.0, 100.0);
    }
    mix
}

/// Auto white balance `(temp, tint)` for `src`.
pub fn auto_wb(src: &Rgb32f, info: &SourceInfo) -> (f64, f64) {
    let craft_src = crate::bridge::to_craft_rgb32f(src);
    let wb_src = crate::bridge::to_craft_wb_source(info);
    let neutral = |rgb: [f64; 3]| {
        let cc = info.camera_color.as_deref()?;
        lightcraft_raw::color::neutral_white(&cc.tags, cc.developed_for, rgb).map(crate::bridge::to_craft_xy)
    };
    let cb: Option<&dyn Fn([f64; 3]) -> Option<craft_color_transform::Xy>> =
        (info.camera_color.is_some() && info.raw && !info.relative_wb).then_some(&neutral);
    craft_develop::auto::auto_wb_with(&craft_src, &wb_src, cb)
}

/// Current white balance `(temp, tint)` for `info` and `s`.
pub fn current_wb(info: &SourceInfo, s: &DevelopSettings) -> (f64, f64) {
    craft_develop::auto::current_wb(&crate::bridge::to_craft_wb_source(info), &crate::bridge::to_craft_settings(s))
}

/// Smallest colour cast Auto Fix corrects: a white balance closer than this to the current one
/// (in mireds, and in tint units) is left as it is, so a photo that is already neutral, or one
/// fixed before, keeps its white balance.
const CAST_MIRED: f64 = 8.0;
const CAST_TINT: f64 = 4.0;

/// Auto Fix: light and colour in one step. The colour cast is neutralised with [`auto_wb`] when it
/// is clear enough (see [`CAST_MIRED`]), then the tone of Auto Settings ([`auto_tone`]) is worked
/// out under that white balance. Applying it again changes nothing: the white balance it chose is
/// within the threshold of itself, and the tone depends only on the pixels and the white balance.
pub fn auto_fix(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> DevelopSettings {
    let mut d = s.clone();
    // a negative is measured as the positive it converts to, as Auto Settings does
    let src = &*crate::negative::positive(src, info, s);
    let (temp, tint) = auto_wb(src, info);
    let (now_temp, now_tint) = current_wb(info, s);
    let mired = |t: f64| 1.0e6 / t.max(1.0);
    let cast = (mired(temp) - mired(now_temp)).abs() >= CAST_MIRED || (tint - now_tint).abs() >= CAST_TINT;
    if cast && temp.is_finite() && tint.is_finite() {
        crate::local::normalize_wb(&mut d, info);
        d.wb.mode = lightcraft_develop::WbMode::Auto;
        d.wb.temp = temp.clamp(2000.0, 50000.0);
        d.wb.tint = tint.clamp(-150.0, 150.0);
    }
    let a = auto_tone(src, info, &d);
    d.light.exposure = a.exposure;
    d.light.contrast = a.contrast;
    d.light.highlights = a.highlights;
    d.light.shadows = a.shadows;
    d.light.whites = a.whites;
    d.light.blacks = a.blacks;
    d.color.vibrance = a.vibrance;
    d.color.saturation = a.saturation;
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::{MixRow, WbMode};

    fn raw() -> SourceInfo {
        SourceInfo { raw: true, as_shot_temp: 5200.0, ..Default::default() }
    }

    #[test]
    fn empty_input_stays_empty_with_scene_transforms() {
        let info = raw();
        let plain = DevelopSettings::default();
        let mut s = plain.clone();
        s.channel_mixer.green = MixRow { red: 100.0, ..Default::default() };
        for (w, h) in [(0, 0), (0, 5), (5, 0)] {
            let src = Rgb32f::new(w, h);
            assert_eq!(scene_log_mean(&src, &info, &s), None);
            assert_eq!(auto_tone(&src, &info, &s).exposure, 0.0);
            assert_eq!(auto_bw_mix(&src, &info, &s), auto_bw_mix(&src, &info, &plain));
        }
    }

    /// A negative of a scene `stops` long, evenly spread from black to white, converted in `process`.
    fn negative_of(stops: f32, process: lightcraft_develop::Process) -> (Rgb32f, DevelopSettings) {
        let src = Rgb32f::from_fn(256, 32, |x, _| [0.6 * (-0.6 * stops * x as f32 / 255.0).exp2(); 3]);
        let mut s = DevelopSettings { process: process.version(), ..Default::default() };
        s.negative.enabled = true;
        s.negative.measured = Some(crate::negative::measure(&src, crate::negative::Channels::of(&s, false), 0.0, false).unwrap());
        (src, s)
    }

    /// Auto leaves a positive as light as the conversion made it, or lighter when its range is long. The light of an
    /// imported profile stays too.
    #[test]
    fn auto_never_darkens_a_converted_photo() {
        use lightcraft_develop::Process;
        let mut info = SourceInfo::default();
        let mut look = DevelopSettings::default();
        (look.light.exposure, look.light.contrast) = (0.7, 30.0);
        let look = crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, true)), ..Default::default() };
        info.profiles.set("test:light", look);
        let auto_with = |profile: &str, stops: f32, process: Process| {
            let (src, mut s) = negative_of(stops, process);
            if !profile.is_empty() {
                s.profile.id = profile.into();
            }
            let a = auto_tone(&crate::negative::positive(&src, &info, &s), &info, &s);
            let mut after = s.clone();
            after.light = lightcraft_develop::Light {
                exposure: a.exposure,
                contrast: a.contrast,
                highlights: a.highlights,
                shadows: a.shadows,
                whites: a.whites,
                blacks: a.blacks,
            };
            let mean = |s: &DevelopSettings| {
                let img = crate::render(&src, &info, s, &crate::RenderRequest::fit(256, 32)).image;
                img.data.iter().map(|p| f64::from(p[1])).sum::<f64>() / img.data.len() as f64
            };
            (mean(&after) - mean(&s), a.exposure)
        };
        let auto = |stops, process| auto_with("", stops, process);
        let [short, ordinary, long, longer] = [3.0, 5.0, 7.0, 8.5].map(|stops| auto(stops, Process::LATEST));
        assert!(short.0 >= 0.0 && ordinary.0 >= 0.0 && long.0 > 0.0, "{short:?} {ordinary:?} {long:?}");
        assert!(short.1 <= long.1 && long.1 < longer.1, "a longer range is lifted more: {long:?} {longer:?}");
        let profiled = auto_with("test:light", 5.0, Process::LATEST);
        assert!(profiled.0 >= 0.0, "with a profile that has light of its own: {profiled:?}");
        assert!(auto(5.0, Process::V48).0 < 0.0, "earlier processes keep the recipe for a scene");
    }

    /// Only a photo that converts a negative since V53 has the positive's Auto: with the section off, or converted by an
    /// earlier process, it is the one of the pixels it is given.
    #[test]
    fn auto_of_other_photos_is_that_of_their_pixels() {
        let info = SourceInfo::default();
        let (src, converted) = negative_of(6.0, lightcraft_develop::Process::V48);
        let positive = crate::negative::positive(&src, &info, &converted);
        let plain = DevelopSettings { negative: Default::default(), ..converted.clone() };
        assert_eq!(auto_tone(&positive, &info, &converted), auto_tone(&positive, &info, &plain));
        let (src, mut off) = negative_of(6.0, lightcraft_develop::Process::LATEST);
        assert_ne!(auto_tone(&src, &info, &off), auto_tone(&src, &info, &DevelopSettings::default()));
        off.set_section_enabled("negative", false);
        assert_eq!(auto_tone(&src, &info, &off), auto_tone(&src, &info, &DevelopSettings::default()));
    }

    #[test]
    fn auto_tone_measures_the_mixed_scene() {
        let info = raw();
        let src = Rgb32f::from_fn(32, 16, |_, _| [0.4, 0.01, 0.02]);
        let mixed = Rgb32f::from_fn(32, 16, |_, _| [0.4, 0.4, 0.02]);
        let plain = DevelopSettings::default();
        let mut s = plain.clone();
        s.channel_mixer.green = MixRow { red: 100.0, ..Default::default() };
        s.light.exposure = 2.0;
        let expected = auto_tone(&mixed, &info, &plain);
        assert!(expected.exposure < auto_tone(&src, &info, &plain).exposure);
        assert_eq!(auto_tone(&src, &info, &s), expected);
        assert_eq!(scene_log_mean(&src, &info, &s), scene_log_mean(&mixed, &info, &plain));
        s.set_section_enabled("channelMixer", false);
        assert_eq!(auto_tone(&src, &info, &s), auto_tone(&src, &info, &plain));
    }

    #[test]
    fn auto_bw_bins_the_swapped_hues() {
        let info = raw();
        let src = Rgb32f::from_fn(32, 16, |x, _| if x < 16 { [0.8, 0.02, 0.01] } else { [0.01, 0.01, 0.04] });
        let swapped = Rgb32f::from_fn(32, 16, |x, y| {
            let [r, g, b] = src.data[y * 32 + x];
            [b, g, r]
        });
        let plain = DevelopSettings::default();
        let mut s = plain.clone();
        std::mem::swap(&mut s.channel_mixer.red, &mut s.channel_mixer.blue);
        let expected = auto_bw_mix(&swapped, &info, &plain);
        assert_ne!(expected, auto_bw_mix(&src, &info, &plain));
        assert_eq!(auto_bw_mix(&src, &info, &s), expected);
    }

    #[test]
    fn auto_applies_primaries_after_white_balance_once() {
        let info = raw();
        let src = Rgb32f::from_fn(32, 16, |x, _| if x < 16 { [0.7, 0.1, 0.02] } else { [0.02, 0.05, 0.3] });
        let mut s = DevelopSettings::default();
        s.wb.mode = WbMode::Custom;
        s.wb.temp = 7300.0;
        s.calibration.red_hue = 80.0;
        let mut reference = src.clone();
        crate::local::white_balance(&mut reference, &info, &s);
        let m = crate::colorops::calibration_matrix(&s.calibration).unwrap();
        for p in &mut reference.data {
            *p = crate::colorops::calibrate(*p, Some(&m), 0.0);
        }
        let plain = DevelopSettings::default();
        assert_eq!(scene_log_mean(&src, &info, &s), scene_log_mean(&reference, &info, &plain));
        assert_eq!(auto_bw_mix(&src, &info, &s), auto_bw_mix(&reference, &info, &plain));
    }

    #[test]
    fn mixed_scene_excludes_invalid_pixels_before_downsampling() {
        let info = raw();
        let mut s = DevelopSettings::default();
        s.channel_mixer.green.red = -100.0;
        let clean = Rgb32f::from_fn(1024, 4, |_, _| [0.4, 0.1, 0.02]);
        let mut damaged = clean.clone();
        for p in damaged.data.iter_mut().step_by(2) {
            p[0] = f32::NAN;
        }
        assert_eq!(scene_log_mean(&damaged, &info, &s), scene_log_mean(&clean, &info, &s));
        damaged.data.fill([f32::NAN; 3]);
        assert_eq!(scene_log_mean(&damaged, &info, &s), None);
    }

    #[test]
    fn auto_uses_camera_white_balance_without_a_colour_mix() {
        let info = SourceInfo { camera_color: Some(crate::tests::camera_color(5200.0, 0.0)), ..raw() };
        let src = Rgb32f::from_fn(32, 16, |x, _| if x < 16 { [0.45, 0.12, 0.02] } else { [0.08, 0.13, 0.37] });
        let mut s = DevelopSettings::default();
        s.wb.mode = WbMode::Custom;
        s.wb.temp = 3200.0;
        let mut reference = src.clone();
        crate::local::white_balance(&mut reference, &info, &s);
        let plain = DevelopSettings::default();
        assert_eq!(scene_log_mean(&src, &info, &s), scene_log_mean(&reference, &info, &plain));
        assert_eq!(auto_tone(&src, &info, &s), auto_tone(&reference, &info, &plain));
        assert_eq!(auto_bw_mix(&src, &info, &s), auto_bw_mix(&reference, &info, &plain));
    }

    #[test]
    fn bw_applies_enabled_exposure_once_before_the_composed_matrix() {
        let info = raw();
        let src = Rgb32f::from_fn(32, 16, |x, _| if x < 16 { [0.15, 0.05, 0.02] } else { [0.02, 0.04, 0.14] });
        let mut s = DevelopSettings::default();
        s.wb.mode = WbMode::Custom;
        s.wb.temp = 7100.0;
        s.light.exposure = 1.5;
        s.calibration.red_hue = 60.0;
        std::mem::swap(&mut s.channel_mixer.red, &mut s.channel_mixer.blue);
        for enabled in [true, false] {
            s.set_section_enabled("light", enabled);
            s.set_section_enabled("color", enabled);
            let effective = s.effective();
            let mut reference = src.clone();
            crate::local::white_balance(&mut reference, &info, &effective);
            let gain = 2f32.powf(effective.light.exposure as f32);
            let m = crate::colorops::scene_colour_matrix(&effective);
            for p in &mut reference.data {
                *p = crate::colorops::calibrate(p.map(|v| v * gain), m.as_ref(), 0.0);
            }
            assert_eq!(auto_bw_mix(&src, &info, &s), auto_bw_mix(&reference, &info, &DevelopSettings::default()));
        }
    }

    #[test]
    fn auto_samples_before_clamping_mixed_channels() {
        let mut s = DevelopSettings::default();
        s.channel_mixer.green.red = -100.0;
        let src = Rgb32f::from_fn(1024, 4, |x, _| if x % 2 == 0 { [0.5, 0.1, 0.0] } else { [0.0, 0.4, 0.0] });
        let reference = Rgb32f::filled(512, 2, [0.25, 0.0, 0.0]);
        assert_eq!(scene_log_mean(&src, &raw(), &s), scene_log_mean(&reference, &raw(), &DevelopSettings::default()));
    }

    #[test]
    fn bw_excludes_invalid_samples_and_empty_cells() {
        let mut s = DevelopSettings::default();
        std::mem::swap(&mut s.channel_mixer.red, &mut s.channel_mixer.blue);
        let clean = Rgb32f::from_fn(400, 2, |x, _| if x < 200 { [0.15, 0.05, 0.02] } else { [0.02, 0.04, 0.14] });
        let damaged = Rgb32f::from_fn(1024, 4, |x, _| if x >= 800 || x % 2 == 1 { [f32::NAN, 0.4, f32::INFINITY] } else { clean.data[x / 2] });
        let expected = auto_bw_mix(&clean, &raw(), &s);
        assert_ne!(expected, [0.0; 8]);
        assert_eq!(auto_bw_mix(&damaged, &raw(), &s), expected);
        assert_eq!(auto_bw_mix(&Rgb32f::filled(5, 5, [f32::NAN; 3]), &raw(), &s), [0.0; 8]);
    }

    #[test]
    fn bw_applies_exposure_once_without_a_colour_mix() {
        let info = raw();
        let src = Rgb32f::from_fn(32, 16, |x, _| if x < 16 { [0.05, 0.015, 0.006] } else { [0.006, 0.012, 0.045] });
        let mut s = DevelopSettings::default();
        s.light.exposure = 1.5;
        let gain = 2f32.powf(1.5);
        let exposed = src.map(|p| p.map(|v| v * gain));
        assert_eq!(auto_bw_mix(&src, &info, &s), auto_bw_mix(&exposed, &info, &DevelopSettings::default()));
    }

    #[test]
    fn neutral_and_disabled_matrices_keep_the_shared_results_bit_for_bit() {
        let src = Rgb32f::from_fn(803, 31, |x, y| [x as f32 / 800.0, 0.01 * y as f32, 0.17]);
        let info = raw();
        let img = crate::bridge::to_craft_rgb32f(&src);
        let source = crate::bridge::to_craft_wb_source(&info);
        let mut s = DevelopSettings::default();
        s.light.exposure = 0.75;
        let settings = crate::bridge::to_craft_settings(&s);
        let expected_mean = craft_develop::auto::scene_log_mean(&img, &source, &settings);
        let expected_tone = craft_develop::auto::auto_tone(&img, &source, &settings);
        // B&W matches the shared estimator only at zero Exposure, which it would apply twice.
        let flat = crate::bridge::to_craft_settings(&DevelopSettings::default());
        let expected_bw = craft_develop::auto::auto_bw_mix(&img, &source, &flat);
        let check = |s: &DevelopSettings| {
            assert_eq!(scene_log_mean(&src, &info, s).map(f64::to_bits), expected_mean.map(f64::to_bits));
            assert_eq!(serde_json::to_vec(&auto_tone(&src, &info, s)).unwrap(), serde_json::to_vec(&expected_tone).unwrap());
            let mut unexposed = s.clone();
            unexposed.light.exposure = 0.0;
            assert_eq!(auto_bw_mix(&src, &info, &unexposed).map(f64::to_bits), expected_bw.map(f64::to_bits));
        };
        check(&s);
        s.channel_mixer.green.red = 50.0;
        s.calibration.green_hue = 40.0;
        s.set_section_enabled("channelMixer", false);
        s.set_section_enabled("calibration", false);
        check(&s);
    }

    fn with_look(id: &str, look: DevelopSettings, supports_amount: bool) -> SourceInfo {
        let mut info = raw();
        info.profiles.set(id, crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, supports_amount)), ..Default::default() });
        info
    }

    fn apply_tone(s: &mut DevelopSettings, a: AutoTone) {
        s.light.exposure = a.exposure;
        s.light.contrast = a.contrast;
        s.light.highlights = a.highlights;
        s.light.shadows = a.shadows;
        s.light.whites = a.whites;
        s.light.blacks = a.blacks;
        s.color.vibrance = a.vibrance;
        s.color.saturation = a.saturation;
    }

    #[test]
    fn auto_tone_subtracts_imported_profile_share() {
        let src = Rgb32f::filled(32, 16, [0.18; 3]);
        let plain = DevelopSettings::default();
        let target = auto_tone(&src, &raw(), &plain);

        let mut look = DevelopSettings::default();
        look.light.exposure = 1.0;
        look.light.contrast = 20.0;
        look.color.saturation = 15.0;

        for (supports_amount, amount, k) in [(true, 100.0, 1.0), (true, 50.0, 0.5), (true, 0.0, 0.0), (false, 0.0, 1.0)] {
            let info = with_look("test:bright", look.clone(), supports_amount);
            let mut s = plain.clone();
            s.profile.id = "test:bright".into();
            s.profile.amount = amount;
            // Start near the +5 EV clamp limit so subtracting (eff - s) would lose half the profile's share.
            s.light.exposure = 4.5;
            let a = auto_tone(&src, &info, &s);
            assert!((a.exposure - (target.exposure - k)).abs() < 1e-12, "supports={supports_amount} amount={amount}: {}", a.exposure);
            apply_tone(&mut s, a);
            let eff = crate::profiles::effective(&s, &info);
            assert!((eff.light.exposure - target.exposure).abs() < 1e-12);
            assert!((eff.light.contrast - target.contrast).abs() < 1e-12);
            assert!((eff.color.saturation - target.saturation).abs() < 1e-12);
        }

        // Unclamped profile delta above +5 EV at 200% still lands on the target when rendered.
        let dark = Rgb32f::filled(32, 16, [0.18 / 32.0; 3]);
        let dark_target = auto_tone(&dark, &raw(), &plain);
        assert!(dark_target.exposure > 1.0, "dark scene wants > +1 EV: {}", dark_target.exposure);
        let mut strong = DevelopSettings::default();
        strong.light.exposure = 3.0;
        let info = with_look("test:strong", strong, true);
        let mut s = plain.clone();
        s.profile.id = "test:strong".into();
        s.profile.amount = 200.0;
        let a = auto_tone(&dark, &info, &s);
        assert!((a.exposure - (dark_target.exposure - 6.0)).abs() < 1e-12);
        apply_tone(&mut s, a);
        let eff = crate::profiles::effective(&s, &info);
        assert!((eff.light.exposure - dark_target.exposure).abs() < 1e-12);
    }

    #[test]
    fn auto_measures_imported_profile_scene_and_bw_share() {
        let src = Rgb32f::from_fn(32, 16, |x, _| if x < 16 { [0.15, 0.05, 0.02] } else { [0.02, 0.04, 0.14] });
        let plain = DevelopSettings::default();
        let mut look = DevelopSettings::default();
        look.light.exposure = 1.5;
        std::mem::swap(&mut look.channel_mixer.red, &mut look.channel_mixer.blue);
        look.bw_mix.red = 20.0;
        look.bw_mix.blue = -15.0;
        let info = with_look("test:look", look.clone(), true);

        let mut s = plain.clone();
        s.profile.id = "test:look".into();
        s.profile.amount = 100.0;
        // Disabling Light zeroes user sliders before the profile applies, matching render order.
        s.light.exposure = -2.0;
        s.set_section_enabled("light", false);

        let m = crate::colorops::scene_colour_matrix(&look);
        let swapped = src.map(|p| crate::colorops::calibrate(p, m.as_ref(), 0.0));
        let gain = 2f32.powf(1.5);
        let exposed_swapped = swapped.map(|p| p.map(|v| v * gain));

        assert_eq!(scene_log_mean(&src, &info, &s), scene_log_mean(&swapped, &raw(), &plain));
        let expected_tone = auto_tone(&swapped, &raw(), &plain);
        let got_tone = auto_tone(&src, &info, &s);
        let mut after_tone = s.clone();
        apply_tone(&mut after_tone, got_tone);
        after_tone.set_section_enabled("light", true);
        let eff_tone = crate::profiles::effective(&after_tone, &info);
        assert!((eff_tone.light.exposure - expected_tone.exposure).abs() < 1e-12);

        let expected_bw = auto_bw_mix(&exposed_swapped, &raw(), &plain);
        let got_bw = auto_bw_mix(&src, &info, &s);
        assert_eq!(got_bw[0], (expected_bw[0] - 20.0).clamp(-100.0, 100.0));
        assert_eq!(got_bw[5], (expected_bw[5] + 15.0).clamp(-100.0, 100.0));
        let mut after_bw = s.clone();
        let b = &mut after_bw.bw_mix;
        [b.red, b.orange, b.yellow, b.green, b.aqua, b.blue, b.purple, b.magenta] = got_bw;
        let eff_bw = crate::profiles::effective(&after_bw, &info);
        assert_eq!(eff_bw.bw_mix.bands(), expected_bw);

        // Auto Fix stays idempotent with an imported profile that offsets Exposure.
        let once = auto_fix(&src, &info, &s);
        let twice = auto_fix(&src, &info, &once);
        assert_eq!(once, twice);
    }
}
