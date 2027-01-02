use super::*;
use crate::tone::CameraTone;
use crate::{RenderRequest, SourceInfo, render};
use lightcraft_develop::Treatment;
use lightcraft_raster::Rgb32f;

fn on(p: Process, vibrance: f64) -> DevelopSettings {
    let mut s = DevelopSettings { process: p.version(), ..Default::default() };
    s.color.vibrance = vibrance;
    s
}

fn raw() -> SourceInfo {
    SourceInfo { raw: true, ..Default::default() }
}

fn default_curve(ev: f32) -> SourceInfo {
    SourceInfo { default_tone: Some(ev), ..raw() }
}

/// The new colour of linear ProPhoto `p` at slider value `v`.
fn at(v: f64, p: [f32; 3]) -> [f32; 3] {
    let p = p.map(|c| c.max(0.0));
    VibranceStage::at(v, 0.0).and_then(|k| k.rule(p)).unwrap_or(p)
}

/// The worked examples published with the rule (issue #521): a wrong constant, hue boundary or channel order misses them.
#[test]
fn the_rule_gives_its_worked_examples() {
    // input, −100, −50, +50, +100 (linear ProPhoto)
    #[rustfmt::skip]
    let examples: [[[f32; 3]; 5]; 8] = [
        [[0.18, 0.27, 0.42], [0.2476, 0.2675, 0.3006], [0.2329, 0.2804, 0.3595], [0.1439, 0.2543, 0.4384], [0.0846, 0.2242, 0.4568]],
        [[0.12, 0.20, 0.08], [0.1113, 0.1282, 0.1029], [0.1218, 0.1626, 0.1014], [0.1115, 0.2120, 0.0612], [0.0936, 0.2239, 0.0284]],
        [[0.36, 0.24, 0.17], [0.2498, 0.2266, 0.2131], [0.3038, 0.2430, 0.2076], [0.3681, 0.2351, 0.1575], [0.3827, 0.2196, 0.1245]],
        [[0.40, 0.30, 0.14], [0.2860, 0.2599, 0.2181], [0.3422, 0.2868, 0.1981], [0.4134, 0.2988, 0.1153], [0.4297, 0.2924, 0.0727]],
        [[0.34, 0.14, 0.26], [0.2336, 0.1896, 0.2160], [0.2855, 0.1809, 0.2437], [0.3526, 0.1189, 0.2591], [0.3681, 0.0787, 0.2524]],
        [[0.020, 0.026, 0.040], [0.0227, 0.0238, 0.0261], [0.0232, 0.0261, 0.0328], [0.0171, 0.0247, 0.0424], [0.0116, 0.0215, 0.0447]],
        [[0.62, 0.80, 0.84], [0.7504, 0.7701, 0.7745], [0.7006, 0.7892, 0.8089], [0.5953, 0.8015, 0.8473], [0.5607, 0.8011, 0.8546]],
        [[0.30, -0.02, 0.10], [0.2600, 0.0884, 0.1456], [0.2807, 0.0530, 0.1289], [0.3000, 0.0000, 0.1000], [0.3000, 0.0000, 0.1000]],
    ];
    for [input, outputs @ ..] in examples {
        for (v, want) in [-100.0, -50.0, 50.0, 100.0].into_iter().zip(outputs) {
            let got = at(v, input);
            assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-4), "{input:?} at {v}: {got:?}, not {want:?}");
        }
    }
}

/// Dragging the slider through 0 has no jump, each step to the right saturates more, and greys, black and values that
/// aren't numbers come back as they went in.
#[test]
fn the_slider_moves_saturation_steadily_and_leaves_greys_alone() {
    let sat = |p: [f32; 3]| 1.0 - p[0].min(p[1]).min(p[2]) / p[0].max(p[1]).max(p[2]);
    for p in [[0.18, 0.27, 0.42], [0.36, 0.24, 0.17], [0.02, 0.01, 0.012], [1.8, 0.7, 1.2], [1e-12, 5e-13, 2e-13]] {
        let steps: Vec<f32> = (-100..=100).map(|v| sat(at(f64::from(v), p))).collect();
        assert!(steps.windows(2).all(|w| w[0] <= w[1] + 1e-6 && w[1] - w[0] < 0.02), "{p:?}: {steps:?}");
        assert!(steps[0] < steps[100], "{p:?}");
    }
    for v in [-100.0, 100.0] {
        let k = VibranceStage::at(v, 0.0).unwrap();
        for c in [[0.0; 3], [f32::INFINITY, 0.1, 0.1]] {
            assert_eq!(k.apply(c), c);
        }
        let grey = k.apply([0.18; 3]);
        assert!(grey.iter().all(|c| (c - 0.18).abs() < 1e-5), "{grey:?}");
        assert!(k.apply([f32::MAX / 8.0, 1.0, 0.0]).iter().all(|c| c.is_finite()));
    }
    assert_eq!(VibranceStage::at(f64::NAN, 0.0), None);
}

/// The default curve applies the camera's exposure offset inside itself, so the rule reads the light with it: a photo
/// on a curve shifted by −1 stop, with twice the light, renders as one on the plain curve.
#[test]
fn the_rule_reads_the_light_with_the_cameras_offset() {
    let src = |k: f32| Rgb32f::from_fn(32, 8, |x, y| [0.02 + 0.01 * x as f32, 0.05 + 0.03 * y as f32, 0.12].map(|v| v * k));
    let req = RenderRequest::fit(32, 8);
    for v in [-100.0, 100.0] {
        let s = on(Process::V41, v);
        let plain = render(&src(1.0), &default_curve(0.0), &s, &req).image;
        let shifted = render(&src(2.0), &default_curve(-1.0), &s, &req).image;
        assert!(plain.data.iter().flatten().zip(shifted.data.iter().flatten()).all(|(a, b)| a.abs_diff(*b) <= 1), "{v}");
    }
}

/// V41 changes Vibrance on raws only: at 0, and on a JPEG, on Apple ProRAW and in black & white at any value, a photo
/// renders as on V37.
#[test]
fn v41_changes_only_vibrance_on_raws() {
    let src = Rgb32f::from_fn(48, 32, |x, y| [0.01 + 0.012 * x as f32, 0.15, 0.02 + 0.015 * y as f32]);
    let req = RenderRequest::fit(48, 32);
    let same = |s: &DevelopSettings, info: &SourceInfo| {
        let at = |p: Process| render(&src, info, &DevelopSettings { process: p.version(), ..s.clone() }, &req).image.data;
        at(Process::V37) == at(Process::V41)
    };
    let camera =
        SourceInfo { camera_tone: CameraTone::new(std::array::from_fn(|i| [0.004 * 1.2f32.powi(i as i32), (i + 1) as f32 / 34.0])), ..raw() };
    assert!(camera.camera_tone.is_some());
    let raws = [("default curve", default_curve(0.0)), ("camera curve", camera), ("generic curve", raw())];
    for v in [-60.0, 60.0] {
        let mut s = on(Process::V41, v);
        s.color.saturation = 15.0;
        for (name, info) in &raws {
            assert!(!same(&s, info), "{name} at {v}");
        }
        assert!(same(&s, &SourceInfo::default()), "JPEG at {v}");
        assert!(same(&s, &crate::tests_proraw::proraw_info()), "ProRAW at {v}");
        s.treatment = Treatment::Bw;
        assert!(same(&s, &raws[0].1), "black & white at {v}");
    }
    let mut s = on(Process::V41, 0.0);
    s.color.saturation = 15.0;
    for (name, info) in &raws {
        assert!(same(&s, info), "{name} without Vibrance");
    }
    // a measured camera look has no tone curve for the stage to come before
    assert!(VibranceStage::new(&on(Process::V41, 60.0), &raw(), true).is_none());
}

/// An offset that applies from V49 only (the Sony α7CR's) reaches the rule there and not on V41.
#[test]
fn the_rule_reads_a_v49_offset_from_v49() {
    let later = SourceInfo { default_tone_later: 0.35, ..default_curve(0.0) };
    let stage = |p: Process, info: &SourceInfo| VibranceStage::new(&on(p, 60.0), info, false).unwrap();
    assert_eq!(stage(Process::V41, &later), stage(Process::V41, &default_curve(0.0)));
    assert_eq!(stage(Process::V49, &later), stage(Process::V49, &default_curve(0.35)));
    assert_ne!(stage(Process::V49, &later), stage(Process::V49, &default_curve(0.0)));
}

/// A raw saved on V37, the latest process before V41, or on a number between them, keeps its Vibrance until Update to
/// Current Process: it renders as on V31, whose Vibrance V37 kept, and changes only once its process does.
#[test]
fn a_raw_saved_before_v41_keeps_its_vibrance_until_it_is_updated() {
    let src = Rgb32f::from_fn(48, 32, |x, y| [0.01 + 0.012 * x as f32, 0.15, 0.02 + 0.015 * y as f32]);
    let img = |s: &DevelopSettings| render(&src, &default_curve(0.0), s, &RenderRequest::fit(48, 32)).image.data;
    for v in [-60.0, 60.0] {
        let before = img(&on(Process::V31, v));
        for saved in 37..=40 {
            let mut s = DevelopSettings { process: lightcraft_develop::ProcessVersion(saved), ..on(Process::V37, v) };
            assert!(img(&s) == before, "{v} saved on {saved}");
            assert!(s.process.is_outdated(), "{saved} can be updated");
            s.process = Process::V41.version();
            assert!(img(&s) != before, "{v} updated from {saved}");
        }
    }
}

/// A raw's render with Vibrance is the plain render of the light the rule gives: the earlier Vibrance, after the tone map,
/// doesn't act on top of it.
#[test]
fn vibrance_acts_once_and_before_the_tone_curve() {
    let light = |x: usize, y: usize| [0.05 + 0.01 * x as f32, 0.12, 0.08 + 0.02 * y as f32];
    let img = |src: &Rgb32f, v: f64| render(src, &default_curve(0.0), &on(Process::V41, v), &RenderRequest::fit(16, 8)).image.data;
    for v in [-70.0, 70.0] {
        let k = VibranceStage::at(v, 0.0).unwrap();
        let slider = img(&Rgb32f::from_fn(16, 8, light), v);
        let by_hand = img(&Rgb32f::from_fn(16, 8, |x, y| k.apply(light(x, y))), 0.0);
        assert!(slider.iter().flatten().zip(by_hand.iter().flatten()).all(|(a, b)| a.abs_diff(*b) <= 1), "{v}");
    }
}

fn on_look(v: f64) -> LookVibrance {
    LookVibrance::new(VibranceStage::at(v, 0.0).unwrap()).unwrap()
}

/// On a look that renders exactly as the default curve does, V56's Vibrance gives what V41's gives without a look.
#[test]
fn a_look_takes_the_rule_as_the_default_curve_does() {
    let curve = crate::default_tone::curve(0.0).unwrap();
    let rendered = |light: [f32; 3]| crate::default_tone::rgb_tone(light, |v| curve.apply_rolloff(v));
    for v in [-100.0, -40.0, 30.0, 100.0] {
        let (stage, look) = (VibranceStage::at(v, 0.0).unwrap(), on_look(v));
        for light in [[0.18, 0.27, 0.42], [0.36, 0.24, 0.17], [0.02, 0.05, 0.03], [0.7, 0.62, 0.5], [0.01, 0.012, 0.02], [0.3, 0.3, 0.1]] {
            let (want, got) = (rendered(stage.apply(light)), look.apply(rendered(light)));
            assert!(want.iter().zip(got).all(|(w, g)| (w - g).abs() < 2e-3), "{light:?} at {v}: {got:?}, not {want:?}");
        }
    }
}

/// On a look, leaving 0 has no jump and no step along the slider does, whatever the look hands over: a clipped channel,
/// one below 0, black and white. Greys stay as they are.
#[test]
fn a_looks_vibrance_leaves_zero_without_a_jump() {
    let far = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    for d in [[0.2, 0.3, 0.5], [1.0, 0.4, 0.1], [0.5, 0.02, -0.03], [1.0, 1.0, 0.0], [0.004, 0.001, 0.002], [0.9999, 0.98, 0.97]] {
        assert!(far(on_look(0.1).apply(d), d) < 3e-3 && far(on_look(-0.1).apply(d), d) < 3e-3, "{d:?}");
        let steps: Vec<_> = (-100..=100).filter(|v| *v != 0).map(|v| on_look(f64::from(v)).apply(d)).collect();
        assert!(steps.windows(2).all(|w| far(w[0], w[1]) < 0.03), "{d:?}: {steps:?}");
        assert!(steps.iter().flatten().all(|v| v.is_finite()));
    }
    for grey in [0.0, 0.18, 1.0] {
        for v in [-100.0, 100.0] {
            assert!(far(on_look(v).apply([grey; 3]), [grey; 3]) < 1e-4, "{grey} at {v}");
        }
    }
}

/// The curve only approaches display white above its last knot, so what a look renders up there could be any amount of
/// light. Two colours that differ by less than can be seen there still come out alike.
#[test]
fn a_look_near_white_gives_no_sudden_change_of_colour() {
    for (mid, low) in [(0.98, 0.97), (0.8, 0.6), (0.4, 0.1)] {
        for v in [-100.0, -50.0, 50.0, 100.0] {
            let [a, b] = [0.9996, 0.99999].map(|hi| on_look(v).apply([hi, mid, low]));
            assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 2e-3), "{mid}, {low} at {v}: {a:?} and {b:?}");
        }
    }
}

/// V56 builds on V53. Blacks is below 0, which V50 changed on a JPEG, so a photo that fell back to V49 would show.
#[test]
fn v56_renders_a_jpeg_as_v53_does() {
    let src = Rgb32f::from_fn(48, 32, |x, y| [0.01 + 0.012 * x as f32, 0.15, 0.02 + 0.015 * y as f32]);
    let img = |p: Process, v: f64| {
        let mut s = on(p, v);
        s.light.blacks = -60.0;
        render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(48, 32)).image.data
    };
    assert!(img(Process::V49, 0.0) != img(Process::V53, 0.0));
    for v in [0.0, 70.0] {
        assert!(img(Process::V53, v) == img(Process::V56, v), "{v}");
    }
}
