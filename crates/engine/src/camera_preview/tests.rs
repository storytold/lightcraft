use super::pairs::{EDGE_CONTRAST, MAX_MIDTONE_LOSS, Pair};
use super::proxy::{align_profile_geometry, resample_correspondence, sample_correspondence, sample_cr3_correspondence};
use super::tone::{ELASTICITY_BLACK, MAX_TONE_ELASTICITY, TONE_REPAIR_ELASTICITY, limit_elasticity};
use super::*;
use lightcraft_color::SRGB;
use lightcraft_raw::color::{as_shot_white_xy, camera_transform};
use lightcraft_raw::profile::{HsvTableApply, ProfileLookHueSat};

fn steep_toe_scene() -> (Rgb32f, Rgb32f) {
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        // A broad scene with a steep camera toe below the old JPEG floor of 0.015.
        // Permute brightness so the held-out pixels span the same range independently.
        let y = 0.002 + ((i * 7919) % 6144) as f32 / 6144.0 * 0.25;
        let rgb = [0.8 + (i % 11) as f32 * 0.04, 1.0, 0.8 + (i % 17) as f32 * 0.025];
        *src = rgb.map(|v| v * y / luminance_2020(rgb));
        let display = 3.0 * y * (y / (y + 0.02)).powi(2);
        *dst = src.map(|v| v * display / y);
    }
    (sensor, reference)
}

#[test]
fn camera_tone_follows_the_jpegs_deep_shadows() {
    let (sensor, reference) = steep_toe_scene();
    let look = fit_pairs_with(&sensor, &reference, Some((Mat3::IDENTITY, None))).unwrap();
    let dark: Vec<_> = sensor.data.iter().zip(&reference.data).filter(|(_, p)| luminance_2020(**p) < 0.015).collect();
    assert!(dark.len() > 256);
    let error = dark.iter().map(|(x, y)| (look.tone.apply(luminance_2020(**x)) - luminance_2020(**y)).abs()).sum::<f32>() / dark.len() as f32;
    assert!(error < 0.001, "deep-shadow luminance error {error}");
    assert_eq!(look.matrix, Mat3::IDENTITY);
}

/// Synthetic LED-wall scene from Amarows's reproduction of #4898:
/// https://github.com/storytold/lightcraft/issues/4898#issuecomment-7315993251
fn led_wall_scene() -> (Rgb32f, Rgb32f, impl Fn(f32) -> f32) {
    let camera = |y: f32| 0.9 * (y / (y + 0.12)).powf(0.8);
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let (y, raw, jpeg, shown) = if i % 5 < 2 {
            let y = 0.006 + ((i * 7919) % 2459) as f32 / 2459.0 * 0.006;
            (y, [1.0, 0.25, 0.2], [1.0, 0.03, 0.03], 1.6 * camera(y))
        } else {
            let y = 0.01 + ((i * 7919) % 3685) as f32 / 3685.0 * 0.24;
            (y, [1.0, 0.85, 0.7], [1.0, 0.85, 0.7], camera(y))
        };
        *src = raw.map(|v| v * y / luminance_2020(raw));
        *dst = jpeg.map(|v| v * shown / luminance_2020(jpeg));
    }
    assert!(reference.data.iter().flatten().all(|v| *v < 0.95));
    (sensor, reference, camera)
}

#[test]
fn a_saturated_led_wall_does_not_bend_the_subject_tone_curve() {
    let (sensor, reference, camera) = led_wall_scene();
    let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
    let tone = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
    let encoded = |y: f32| y.powf(1.0 / 2.2);
    let worst = (0..=48).map(|i| 0.01 + 0.005 * i as f32).map(|y| (encoded(tone.apply(y)) - encoded(camera(y))).abs()).fold(0.0, f32::max);
    assert!(worst < 0.02, "subject tones off the camera curve by {worst} (display gamma)");
}

#[test]
fn saturated_pixels_do_not_hide_the_subjects_measured_shadows() {
    let (mut sensor, mut reference, _) = led_wall_scene();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).take(1800).enumerate() {
        let y = 0.0007 + ((i * 37) % 600) as f32 / 600.0 * 0.004;
        // The extra dark pixels contain normal subject tones and a brighter saturated LED
        // population whose reference luminance falls as scene luminance rises.
        let (rgb, target) = if i < 600 { ([1.0; 3], 0.5 * y) } else { ([1.0, 0.03, 0.03], 0.012 - 2.0 * y) };
        *src = [y; 3];
        *dst = rgb.map(|v| v * target / luminance_2020(rgb));
        assert!(!colour_pair(*src, *dst));
    }

    let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
    let tone = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
    let shadow_error = (tone.apply(0.002) - 0.001).abs();
    assert!(shadow_error < 0.001, "subject shadow luminance error {shadow_error}");
}

#[test]
fn too_few_unsaturated_midtone_samples_keep_the_original_shadow_curve() {
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let dark = i < 600;
        let y = if dark { 0.0015 + (i % 200) as f32 * 0.00001 } else { 0.025 + ((i * 7919) % 6144) as f32 / 6144.0 * 0.05 };
        *src = [y; 3];
        let rgb = if !dark && i >= 696 { [1.0, 0.03, 0.03] } else { [1.0; 3] };
        let target = y * if dark { 0.3 } else { 3.0 };
        *dst = rgb.map(|v| v * target / luminance_2020(rgb));
        assert_eq!(colour_pair(*src, *dst), !dark);
    }

    let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
    let midtones = fit_tone(pairs.iter().enumerate().filter(|(i, _)| i % 3 != 0).map(|(_, (x, y))| (luma(*x), luma(*y))).collect()).unwrap();
    // Both groups start on a multiple of three. Including the dark samples reproduces the original accepted toe.
    let with_shadows = fit_tone(
        sensor
            .data
            .iter()
            .zip(&reference.data)
            .enumerate()
            .filter(|(i, _)| i % 3 != 0)
            .map(|(_, (x, y))| (luma(x.map(f64::from)), luma(y.map(f64::from))))
            .collect(),
    )
    .unwrap();
    assert!(with_shadows.apply(0.002) < 0.5 * midtones.apply(0.002), "the original fit must learn the toe");
    let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
    assert_eq!(selected, with_shadows);
}

#[test]
fn filtering_saturated_samples_must_help_held_out_subject_pixels() {
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let y = 0.04 + ((i * 7919) % 6144) as f32 / 6144.0 * 0.06;
        // Moderate training pixels are brighter than the held-out subject. The saturated pixels
        // mostly follow the held-out subject, so discarding them would worsen the subject's curve.
        let rgb = if i % 6 == 2 || i % 6 >= 4 { [1.0, 0.03, 0.03] } else { [1.0; 3] };
        let target = y * if i % 6 == 1 { 3.0 } else { 2.0 };
        *src = [y; 3];
        *dst = rgb.map(|v| v * target / luminance_2020(rgb));
        assert!(colour_pair(*src, *dst));
    }

    let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
    let train = |discard_saturated: bool| {
        fit_tone(
            pairs
                .iter()
                .enumerate()
                .filter(|(i, _)| i % 3 != 0 && (!discard_saturated || i % 6 == 1))
                .map(|(_, (x, y))| (luma(*x), luma(*y)))
                .collect(),
        )
        .unwrap()
    };
    let original = train(false);
    let filtered = train(true);
    let error = |tone: &CameraTone| {
        pairs.iter().step_by(3).map(|(x, y)| (f64::from(tone.apply(luma(*x) as f32)).powf(1.0 / 2.2) - luma(*y).powf(1.0 / 2.2)).abs()).sum::<f64>()
    };
    assert!(error(&filtered) > 2.0 * error(&original));
    let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
    assert_eq!(selected, extend_toe(&original));
    assert_ne!(selected, extend_toe(&filtered));
}

#[test]
fn sparse_neutral_shadows_check_the_curve_chosen_on_midtones() {
    for same_toe in [false, true] {
        let (mut sensor, mut reference, _) = led_wall_scene();
        // A largely saturated dark ramp, with 60 neutral pixels. The small neutral patch either
        // follows the wall's toe or the extrapolated midtone slope. Only the wall can train a toe.
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).take(1200).enumerate() {
            let t = ((i * 37) % 1201) as f32 / 1200.0;
            let y = 0.00024 + 0.00032 * t;
            let neutral = i % 20 == 0;
            let shown = if neutral && !same_toe { 10.0 * y } else { 0.0006 + 0.012 * t };
            let rgb = if neutral { [1.0; 3] } else { [1.0, 0.03, 0.03] };
            *src = [y; 3];
            *dst = rgb.map(|v| v * shown / luminance_2020(rgb));
        }
        // Keep the wall luminance while giving the profiled look enough colour agreement to pass.
        let wall = [1.0, 0.2, 0.2];
        for (i, pixel) in sensor.data.iter_mut().enumerate().skip(1200) {
            if i % 5 < 2 {
                let y = luminance_2020(*pixel);
                *pixel = wall.map(|c| c * y / luminance_2020(wall));
            }
        }
        let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
        let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
        let code = |v: f32| 255.0 * v.powf(1.0 / 2.2);
        // Every third neutral pixel is held out. Neither curve trained on these 20 luminances.
        let error = (0..1200).step_by(60).map(|i| (code(selected.apply(sensor.data[i][0])) - code(reference.data[i][0])).abs()).sum::<f32>() / 20.0;
        let look = fit_pairs_with(&sensor, &reference, Some((Mat3::IDENTITY, None))).unwrap();
        assert_eq!(look.tone.knots(), selected.knots());
        eprintln!("full look, shared toe {same_toe}, neutral shadow MAE {error:.3}");
        assert!(error < 1.0, "mean neutral shadow error {error} display codes (shared toe: {same_toe})");
    }
}

#[test]
fn dng_shadow_holdouts_used_for_midtone_training_cannot_discard_the_measured_toe() {
    let (mut sensor, mut reference, _) = led_wall_scene();
    // Only the 60 neutral dark pixels clear the lower DNG colour thresholds. With this offset,
    // every neutral dark holdout of the wider fit belongs to the filtered DNG midtone training set.
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).take(1200).enumerate() {
        let t = ((i * 37) % 1201) as f32 / 1200.0;
        let (y, shown, rgb) = if i % 20 == 1 {
            let y = 0.00105 + 0.0003 * t;
            (y, 10.0 * y, [1.0; 3])
        } else {
            (0.00024 + 0.00032 * t, 0.0006 + 0.012 * t, [1.0, 0.03, 0.03])
        };
        *src = [y; 3];
        *dst = rgb.map(|v| v * shown / luminance_2020(rgb));
    }
    let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, true).unwrap();
    let dng_dark: Vec<_> = pairs.iter().take_while(|(_, y)| luma(*y) < 0.015).collect();
    assert_eq!(dng_dark.len(), 60);
    for (j, &(x, _)) in dng_dark.iter().enumerate() {
        let i = 20 * j + 1;
        assert_eq!(*x, sensor.data[i].map(f64::from));
        if i % 3 == 0 {
            assert_ne!(j % 3, 0);
        }
    }
    let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, true, |x| x).unwrap();
    let code = |v: f32| 255.0 * v.powf(1.0 / 2.2);
    let wall_error = |tone: &CameraTone| {
        let held = (0..1200).step_by(3).filter(|i| i % 20 != 1);
        let count = held.clone().count();
        held.map(|i| (code(tone.apply(sensor.data[i][0])) - code(luminance_2020(reference.data[i]))).abs()).sum::<f32>() / count as f32
    };
    assert!(wall_error(&selected) < 1.0, "mean independently measured wall shadow error {}", wall_error(&selected));
}

/// Issue #1904: two populations the camera renders at different brightness for the same scene luminance (saturated
/// blue at 1.7x, red at 2.64x) made quantile matching join them with a near-vertical step.
#[test]
fn tone_fit_does_not_step_between_two_pixel_populations() {
    let mut pairs = Vec::new();
    for i in 0..620 {
        let x = 0.040 + 0.012 * f64::from(i) / 620.0;
        pairs.push((x, 1.7 * x));
    }
    for i in 0..380 {
        let x = 0.02 * (10.0f64).powf(f64::from(i) / 380.0);
        pairs.push((x, 2.64 * x));
    }
    let elasticity = |k: &[[f32; 2]; 32]| {
        k.windows(2)
            .map(|w| {
                ((f64::from(w[1][1]) + ELASTICITY_BLACK) / (f64::from(w[0][1]) + ELASTICITY_BLACK)).ln()
                    / (f64::from(w[1][0]) / f64::from(w[0][0])).ln()
            })
            .fold(0.0, f64::max)
    };
    let mut xs: Vec<f64> = pairs.iter().map(|p| p.0).collect();
    let mut ys: Vec<f64> = pairs.iter().map(|p| p.1).collect();
    xs.sort_by(f64::total_cmp);
    ys.sort_by(f64::total_cmp);
    let raw: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let mid = (i * xs.len() / 32 + (i + 1) * xs.len() / 32) / 2;
        [xs[mid] as f32, ys[mid] as f32]
    });
    assert!(elasticity(&raw) > 10.0, "the synthetic scene must reproduce the step: {}", elasticity(&raw));
    let tone = fit_tone(pairs).unwrap();
    let knots = tone.knots();
    assert!(elasticity(knots) <= MAX_TONE_ELASTICITY + 1e-3, "{}", elasticity(knots));
    assert!(knots.iter().zip(&raw).all(|(a, b)| a[0] == b[0]), "only the outputs move");
    for w in knots.windows(2) {
        assert!(w[1][1] >= w[0][1]);
    }
    // A curve within the bound is left alone.
    let smooth: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let x = 0.01 * 1.15f32.powi(i as i32);
        [x, 0.9 * (x / (x + 0.18))]
    });
    assert_eq!(limit_elasticity(smooth, &[]), Some(smooth));
}

/// A step at the top of the curve reaches its end: the pinned window and the free end are both under the bound, and
/// the pixel pairs choose between them.
#[test]
fn a_step_at_the_curves_end_is_repaired_from_the_side_the_pixels_support() {
    let x = |i: usize| 0.01 * 1.15f64.powi(i as i32);
    let stepped: [[f32; 2]; 32] = std::array::from_fn(|i| [x(i) as f32, (0.3 * x(i) * if i >= 30 { 3.0 } else { 1.0 }) as f32]);
    let pairs = |gain: f64| -> Vec<(f64, f64)> {
        (0..4000).map(|j| x(0) * (x(31) / x(0)).powf(f64::from(j) / 3999.0)).map(|x| (x, 0.3 * x * if x >= 0.62 { gain } else { 1.0 })).collect()
    };
    // The pixels follow the curve below the step: the end is left free and the top knots drop to the repair slope.
    let free = limit_elasticity(stepped, &pairs(1.0)).unwrap();
    assert_eq!(free[..30], stepped[..30], "the curve up to the step is kept");
    let (u29, v29) = (x(29).ln(), (f64::from(stepped[29][1]) + ELASTICITY_BLACK).ln());
    for k in 30..32 {
        let limit = (v29 + TONE_REPAIR_ELASTICITY * (x(k).ln() - u29)).exp() - ELASTICITY_BLACK;
        assert!(f64::from(free[k][1]) <= limit + 1e-6, "knot {k}: {} over {limit}", free[k][1]);
    }
    // The pixels do sit above the step: the window stays pinned to the top knot.
    let pinned = limit_elasticity(stepped, &pairs(3.0)).unwrap();
    assert_eq!(pinned[31], stepped[31], "the end the pixels support is kept");
    assert!(pinned[29][1] > stepped[29][1] && pinned[30][1] < stepped[30][1], "the step is spread over the window");
}

#[test]
fn colour_holdouts_stay_out_of_the_wider_tone_training() {
    let (sensor, reference) = steep_toe_scene();
    let fit = |reference: &Rgb32f| {
        let (pairs, _) = collect_pairs(&sensor, reference, 0.005, None, false).unwrap();
        fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, reference, None, false, |x| x).unwrap()
    };
    let expected = fit(&reference);
    let mut changed = reference.clone();
    let mut index = 0;
    for (x, y) in sensor.data.iter().zip(&mut changed.data) {
        if colour_pair(*x, *y) {
            if index % 3 == 0 {
                *y = y.map(|v| v * 1.1);
                assert!(colour_pair(*x, *y));
            }
            index += 1;
        }
    }
    assert_eq!(fit(&changed), expected);
}

#[test]
fn camera_toe_is_robust_to_shadow_noise() {
    let (sensor, clean) = steep_toe_scene();
    let mut noisy = clean.clone();
    for (i, p) in noisy.data.iter_mut().enumerate() {
        if luminance_2020(*p) < 0.015 {
            // Quantized JPEG levels with bounded noise and occasional compression outliers.
            let noise = ((i * 17 % 11) as f32 - 5.0) * 0.00004;
            *p = p.map(|v| ((v + noise).max(0.0) / 0.0003).round() * 0.0003);
            if i % 23 == 0 {
                *p = [0.014; 3];
            }
        }
    }
    let look = fit_pairs_with(&sensor, &noisy, Some((Mat3::IDENTITY, None))).unwrap();
    let dark: Vec<_> = sensor.data.iter().zip(&clean.data).filter(|(_, p)| luminance_2020(**p) < 0.015).collect();
    let error = dark.iter().map(|(x, y)| (look.tone.apply(luminance_2020(**x)) - luminance_2020(**y)).abs()).sum::<f32>() / dark.len() as f32;
    assert!(error < 0.001, "noisy shadow luminance error {error}");
    assert_eq!(look.tone.apply(0.0), 0.0);
    assert_eq!(look.matrix, Mat3::IDENTITY);
    for i in 1..1000 {
        assert!(look.tone.apply(i as f32 / 1000.0) >= look.tone.apply((i - 1) as f32 / 1000.0));
    }
}

#[test]
fn camera_toe_requires_lower_independent_dark_error() {
    for holdout_matches_original in [true, false] {
        let mut sensor = Rgb32f::new(96, 64);
        let mut reference = sensor.clone();
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let y = if i < 600 { 0.0015 + (i % 200) as f32 * 0.00001 } else { 0.02 + ((i * 7919) % 6144) as f32 / 6144.0 * 0.23 };
            *src = [y; 3];
            // Midtones teach the original slope of 3. Dark training teaches 0.3,
            // but the independent dark holdout can agree with either slope.
            let slope = if i < 600 && !(holdout_matches_original && i % 3 == 0) { 0.3 } else { 3.0 };
            *dst = [y * slope; 3];
            assert_eq!(colour_pair(*src, *dst), i >= 600);
        }
        let (pairs, _) = collect_pairs(&sensor, &reference, f32::NEG_INFINITY, None, false).unwrap();
        let original = fit_tone(pairs.iter().enumerate().filter(|(i, _)| i % 3 != 0).map(|(_, (x, y))| (luma(*x), luma(*y))).collect()).unwrap();
        // Both sample sets start at a multiple of three, so this split matches
        // the helper's separate colour and extra-sample indices.
        let candidate = fit_tone(
            sensor
                .data
                .iter()
                .zip(&reference.data)
                .enumerate()
                .filter(|(i, _)| i % 3 != 0)
                .map(|(_, (x, y))| (luma(x.map(f64::from)), luma(y.map(f64::from))))
                .collect(),
        )
        .unwrap();
        let held: Pairs = sensor.data.iter().zip(&reference.data).take(600).step_by(3).map(|(x, y)| (x.map(f64::from), y.map(f64::from))).collect();
        assert_eq!(held.len(), 200);
        assert!(held.iter().all(|(_, y)| (0.0003..0.015).contains(&luma(*y))));
        assert!(rank_correlation_ties(&held) > 0.99);
        let error = |tone: &CameraTone| {
            held.iter().map(|(x, y)| (f64::from(tone.apply(luma(*x) as f32)).powf(1.0 / 2.2) - luma(*y).powf(1.0 / 2.2)).powi(2)).sum::<f64>()
        };
        assert_ne!(candidate, original);
        let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
        if holdout_matches_original {
            assert!(error(&candidate) > error(&original) + 0.1);
            assert_eq!(selected, original, "a correlated but misleading training set must keep the original curve");
        } else {
            assert!(error(&candidate) < error(&original) * 0.99);
            assert_eq!(selected, candidate, "matching dark training and holdout must accept the candidate");
        }
        let mut previous = 0.0;
        assert_eq!(selected.apply(0.0), 0.0);
        for i in 0..10_000 {
            let y = selected.apply(10f32.powf(-8.0 + i as f32 / 1000.0));
            assert!(y.is_finite() && y >= previous && y <= 1.0);
            previous = y;
        }
        assert_eq!(selected.apply(f32::NAN), 0.0);
        assert_eq!(selected.apply(f32::INFINITY), 0.0);
    }
}

#[test]
fn unreliable_dark_pairs_keep_the_original_tone_and_colour() {
    let (sensor, reference) = steep_toe_scene();
    let dark: Vec<_> = reference.data.iter().enumerate().filter(|(_, p)| luminance_2020(**p) < 0.015).map(|(i, _)| i).collect();
    let mut excluded = sensor.clone();
    for &i in &dark {
        excluded.data[i] = [f32::NAN; 3];
    }
    let colour = Some((Mat3::IDENTITY, None));
    let original = fit_pairs_with(&excluded, &reference, colour.clone()).unwrap();
    let (midtone_pairs, _) = collect_pairs(&excluded, &reference, 0.005, None, false).unwrap();
    let unextended =
        fit_tone(midtone_pairs.iter().enumerate().filter(|(i, _)| i % 3 != 0).map(|(_, (x, y))| (luma(*x), luma(*y))).collect()).unwrap();
    for case in 0..6 {
        let (mut x, mut y) = (sensor.clone(), reference.clone());
        for (j, &i) in dark.iter().enumerate() {
            match case {
                0 => y.data[i] = [0.0; 3],                                            // JPEG black gives no measured shadow signal
                1 => x.data[i] = [0.00001; 3],                                        // below the sensor noise floor
                2 if j >= 95 => y.data[i] = [0.0; 3],                                 // too few dark pairs
                3 => x.data[i] = [0.003; 3],                                          // no scene luminance spread
                4 => y.data[i] = [0.003; 3],                                          // one quantized grey, not a toe
                5 => y.data[i] = [0.0004 + ((j * 7919) % 1000) as f32 * 0.000014; 3], // unrelated noise
                _ => {}
            }
        }
        let look = fit_pairs_with(&x, &y, colour.clone()).unwrap();
        if case < 3 {
            // Scarce or absent dark pairs behave identically to excluding dark pixels (convex toe extended).
            assert_eq!(look.tone, original.tone, "case {case}");
        } else {
            // Plentiful flat or uncorrelated dark pairs keep the unextended midtone curve rather
            // than either learning noise or extrapolating a darker toe unchecked.
            assert_eq!(look.tone.knots(), unextended.knots(), "case {case}");
        }
        assert_eq!(look.matrix, original.matrix, "case {case}");
        assert!(look.hue_sat.is_none());
    }
}

#[test]
fn camera_jpeg_matches_the_sensor_proxy_size_exactly() {
    // An ILCE-7RM4 ARW (9504×6336 crop) embeds a 1616×1080 preview; for the camera-profile proxy
    // it is decoded at 384×257 (`proxies`: twice the proxy edge) next to a 192×128 sensor proxy.
    let sensor = fit(&Rgb32f::new(9504, 6336), PROFILE_PROXY, PROFILE_PROXY, Filter::Box);
    assert_eq!((sensor.width, sensor.height), (192, 128));
    let jpeg = Rgb32f::new(384, 257);
    // what fitting gave before: a pixel short, so every pair was rejected
    assert_eq!(fit(&jpeg, sensor.width, sensor.height, Filter::Box).width, 191);
    let r = reference_at(&jpeg, &sensor);
    assert_eq!((r.width, r.height), (192, 128));
    // and at the single-photo proxy size, where fitting happened to land on the same size
    let sensor = fit(&Rgb32f::new(9504, 6336), PROXY, PROXY, Filter::Box);
    let r = reference_at(&Rgb32f::new(192, 129), &sensor);
    assert_eq!((r.width, r.height), (sensor.width, sensor.height));
}

#[test]
fn linear_arw_gets_a_sensor_proxy_without_demosaicing() {
    use lightcraft_raw::{BlackLevel, ColorData, OpcodeLists, Orientation, RawData, RawFormat, Rect};
    let mut raw = RawImage {
        format: RawFormat::Arw,
        width: 32,
        height: 32,
        cpp: 3,
        data: RawData::F32([0.2, 0.3, 0.4].repeat(32 * 32)),
        cfa: None,
        bits: 16,
        black: BlackLevel::uniform(0.0),
        white: vec![1.0],
        active_area: Rect::new(0, 0, 32, 32),
        crop: Rect::new(0, 0, 32, 32),
        orientation: Orientation::from_exif(1),
        color: ColorData::default(),
        wb_multipliers: Some([1.0; 3]),
        linearized: true,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: lightcraft_meta::Metadata::default(),
        lens_metadata: Default::default(),
    };
    let proxy = sensor_proxy(&raw, 2, 384).unwrap();
    assert_eq!((proxy.width, proxy.height), (32, 32));
    assert_eq!(proxy.data[0], [0.2, 0.3, 0.4]);
    raw.data = RawData::F32(Vec::new());
    assert!(sensor_proxy(&raw, 2, 384).is_none());
}
#[test]
fn separates_nonlinear_tone_from_colour_and_keeps_sensor_headroom() {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let mut sensor = Rgb32f::new(64, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let ev = 0.05 + (i % 31) as f32 * 0.017;
        *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
        let p = known.apply_f32(*src);
        let y = luminance_2020(p);
        *dst = p.map(|v| v * (1.0 - (-2.5 * y).exp()) / y);
    }
    let original = sensor.clone();
    let fit = fit_pairs(&sensor, &reference).unwrap();
    assert_eq!(sensor.data, original.data);
    let tone = ToneMap::camera(&fit.tone, 0.0, 0.0, 0.0);
    let error: f64 = sensor
        .data
        .iter()
        .zip(&reference.data)
        .map(|(x, y)| {
            let p = displayed(fit.matrix.apply(x.map(f64::from)), &tone);
            (0..3).map(|c| (p[c] - f64::from(y[c])).powi(2)).sum::<f64>() / 3.0
        })
        .sum::<f64>()
        / sensor.data.len() as f64;
    assert!(error.sqrt() < 0.025, "{error}");
    // The colour transform is homogeneous; tone mapping happens only after exposure.
    let p = fit.matrix.apply([2.0, 2.0, 2.0]);
    assert!(luma(p) > 1.0);
    assert!(tone.apply(0.2) < tone.apply(0.4));
}
#[test]
fn accepts_a_much_better_fit_despite_local_camera_processing() {
    // The camera JPEG departs from any global matrix + curve (local tone, vignetting): ±0.12
    // per-pixel deviations, ~0.07 RMS. The fit is still far closer than the fallback.
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let mut sensor = Rgb32f::new(64, 64);
    let mut reference = sensor.clone();
    let mut seed = 0x2545_f491_u32;
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let ev = 0.05 + (i % 31) as f32 * 0.017;
        *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
        let p = known.apply_f32(*src);
        let y = luminance_2020(p);
        *dst = p.map(|v| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = (seed % 2001) as f32 / 1000.0 - 1.0;
            (v * (1.0 - (-2.5 * y).exp()) / y + 0.12 * noise).clamp(0.005, 0.97)
        });
    }
    assert!(fit_pairs(&sensor, &reference).is_some());
}

/// A mostly neutral scene still measures a second colour direction in a small patch. Pulling
/// the matrix toward identity using the energy of the entire scene leaves that patch nearly grey.
#[test]
fn a_small_colour_patch_keeps_its_camera_chromaticity() {
    let camera = Mat3([[3.0, -2.0, 0.0], [-0.658, 1.772, -0.114], [-0.45, -0.85, 2.30]]);
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    let patch = |i: usize| (24..32).contains(&(i / 96)) && (48..52).contains(&(i % 96));
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let level = 0.13 + ((i * 37) % 77) as f32 / 230.0;
        let red = if patch(i) { -0.12 } else { (i as i32 % 7 - 3) as f32 * 0.0004 };
        let blue = if i % 5 == 1 { 0.23 } else { (i as i32 % 13 - 6) as f32 * 0.008 };
        *src = [level * (1.0 + red), level, level * (1.0 + blue)];
        let rgb = camera.apply_f32(*src);
        let y = luminance_2020(rgb);
        *dst = rgb.map(|v| v * (1.0 - (-2.0 * y).exp()) / y);
    }
    let look = fit_pairs(&sensor, &reference).expect("a full look");
    let table = look.hue_sat.as_ref().and_then(HueSat::new);
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let (mut error, mut target_chroma) = (0.0, 0.0);
    for i in (0..sensor.data.len()).step_by(3).filter(|&i| patch(i)) {
        let rgb = look.matrix.apply_f32(sensor.data[i]);
        let p = displayed(table.as_ref().map_or(rgb, |t| t.apply(rgb)).map(f64::from), &tone);
        let target = reference.data[i].map(f64::from);
        for c in 0..3 {
            error += (p[c] / luma(p) - target[c] / luma(target)).powi(2);
            target_chroma += (target[c] / luma(target) - 1.0).powi(2);
        }
    }
    assert!(error < 0.1 * target_chroma, "held-out patch error {error}, chroma {target_chroma}");
}

/// A camera that rotates saturated yellow-greens toward green (like Sony's "Standard" on a lime
/// shirt) can't be followed by a matrix alone: the fitted hue/saturation table must close most
/// of the gap, keep neutrals neutral and keep luminance.
#[test]
fn hue_table_follows_a_hue_dependent_camera_rendering() {
    let to = to_prophoto();
    let from = to.inverse().unwrap();
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    let mut lime = Vec::new();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let ev = 0.05 + (i % 29) as f32 * 0.02;
        // mostly greys and mild colours, plus a patch of saturated yellow-green
        *src = if i % 7 == 0 { [ev * 0.75, ev, ev * 0.2] } else { [ev * (0.85 + (i % 11) as f32 * 0.03), ev, ev * (0.85 + (i % 13) as f32 * 0.025)] };
        let (h, s) = hue_saturation(to.apply(src.map(f64::from))).unwrap();
        // the camera turns hues in 50°..110° (ProPhoto) by up to +15° and boosts their saturation
        let k = (1.0 - ((h - 80.0) / 30.0).powi(2)).max(0.0) * s.min(1.0);
        let mut p = to.apply(src.map(f64::from)).map(|v| v as f32);
        let table = HsvTable {
            hue_divisions: 1,
            sat_divisions: 2,
            val_divisions: 1,
            data: vec![[0.0, 1.0, 1.0], [15.0 * k as f32, 1.0 + 0.3 * k as f32, 1.0]],
            srgb_value: false,
        };
        p = table.apply(p);
        let p = from.apply(p.map(f64::from)).map(|v| v as f32);
        let scale = luminance_2020(*src) / luminance_2020(p);
        let p = p.map(|v| v * scale);
        let y = luminance_2020(p);
        *dst = p.map(|v| v * (1.0 - (-2.5 * y).exp()) / y);
        if i % 7 == 0 {
            lime.push(i);
        }
    }
    let fit = fit_pairs(&sensor, &reference).unwrap();
    let table = fit.hue_sat.as_ref().expect("a hue/saturation table is fitted");
    let hue_sat = HueSat::new(table).unwrap();
    let hue_error = |with_table: bool| {
        lime.iter()
            .map(|&i| {
                let p = fit.matrix.apply(sensor.data[i].map(f64::from)).map(|v| v as f32);
                let p = if with_table { hue_sat.apply(p) } else { p };
                let (h, _) = hue_saturation(to.apply(p.map(f64::from))).unwrap();
                let (t, _) = hue_saturation(to.apply(reference.data[i].map(f64::from))).unwrap();
                ((h - t + 180.0).rem_euclid(360.0) - 180.0).abs()
            })
            .sum::<f64>()
            / lime.len() as f64
    };
    let (before, after) = (hue_error(false), hue_error(true));
    assert!(after < before * 0.5, "lime hue error {before:.2}° -> {after:.2}°");
    // neutrals pass through and luminance is kept
    let grey = [0.3, 0.3, 0.3];
    assert!(hue_sat.apply(grey).iter().all(|v| (v - 0.3).abs() < 1e-4), "{:?}", hue_sat.apply(grey));
    let green = [0.2, 0.4, 0.05];
    assert!((luminance_2020(hue_sat.apply(green)) - luminance_2020(green)).abs() < 1e-5);
}

/// A camera that saturates shadows and bleaches highlights toward white (a per-channel curve),
/// which a luminance tone curve can't: the fitted chroma curve must follow it, so bright
/// warm-tinted rock renders white instead of cream.
#[test]
fn chroma_curve_follows_highlight_bleaching() {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let camera_chroma = |o: f32| 1.3 - 1.1 * o;
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let ev = 0.02 + (i % 37) as f32 * 0.03;
        *src = [ev * (0.75 + (i % 11) as f32 * 0.05), ev, ev * (0.7 + (i % 13) as f32 * 0.05)];
        let p = known.apply_f32(*src);
        let y = luminance_2020(p);
        let o = 1.0 - (-2.5 * y).exp();
        let k = camera_chroma(o);
        *dst = p.map(|v| (o + (v * o / y - o) * k).clamp(0.0, 0.999));
    }
    let fit = fit_pairs(&sensor, &reference).unwrap();
    // relative to the matrix, which already carries the average colourfulness
    let chroma = fit.tone.chroma();
    assert!(chroma[6] < 0.5 * chroma[1], "highlights bleach relative to shadows: {chroma:?}");
    // and the rendered highlights land on the camera's, far closer than without the curve
    let with = ToneMap::camera(&fit.tone, 0.0, 0.0, 0.0);
    let without = ToneMap::camera(&fit.tone.with_chroma([1.0; lightcraft_pipeline::tone::CHROMA_N]).unwrap(), 0.0, 0.0, 0.0);
    let highlight_error = |map: &ToneMap| -> f64 {
        sensor
            .data
            .iter()
            .zip(&reference.data)
            .filter(|(_, y)| luminance_2020(**y) > 0.7)
            .map(|(x, y)| {
                let p = displayed(fit.matrix.apply(x.map(f64::from)), map);
                (0..3).map(|c| (p[c] - f64::from(y[c])).powi(2)).sum::<f64>()
            })
            .sum()
    };
    let (a, b) = (highlight_error(&without), highlight_error(&with));
    assert!(b < 0.5 * a, "highlight error {a:.4} -> {b:.4}");
}

/// Pooled pairs of several "photos" recover the camera's matrix, and a photo given that
/// colour model (a camera profile) keeps it, fitting only its own tone.
#[test]
fn profile_colour_is_pooled_and_then_used_as_given() {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let photo = |seed: usize, strength: f32| {
        let mut sensor = Rgb32f::new(64, 48);
        let mut reference = sensor.clone();
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let i = i + seed * 7;
            let ev = 0.04 + (i % 23) as f32 * 0.02;
            *src = [ev * (0.7 + (i % 11) as f32 * 0.05), ev, ev * (0.7 + (i % 13) as f32 * 0.05)];
            let p = known.apply_f32(*src);
            let y = luminance_2020(p);
            // each photo has its own tone (DRO, picture style)
            *dst = p.map(|v| v * (1.0 - (-strength * y).exp()) / y);
        }
        (sensor, reference)
    };
    let mut pool = Vec::new();
    for seed in 0..4 {
        let (sensor, reference) = photo(seed, 2.0 + seed as f32 * 0.5);
        pool.extend(collect_pairs(&sensor, &reference, 0.05, None, false).unwrap().0);
    }
    let (matrix, _) = fit_profile(&pool).unwrap();
    // the camera's colours (luminance-normalised: the tone curve sets brightness)
    for x in [[0.8, 1.0, 0.75], [1.1, 1.0, 0.8], [0.75, 1.0, 1.2], [1.0; 3]] {
        let (a, b) = (matrix.apply(x), known.apply(x));
        let (la, lb) = (luma(a), luma(b));
        assert!((0..3).all(|c| (a[c] / la - b[c] / lb).abs() < 0.01), "{x:?}: {a:?} vs {b:?}");
    }
    let (sensor, reference) = photo(9, 3.5);
    let look = fit_look(&sensor, &reference, &[], Some((matrix, None))).unwrap();
    assert_eq!(look.matrix, matrix);
    assert!(look.hue_sat.is_none());
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let error = sensor
        .data
        .iter()
        .zip(&reference.data)
        .map(|(x, y)| {
            let p = displayed(look.matrix.apply(x.map(f64::from)), &tone);
            (0..3).map(|c| (p[c] - f64::from(y[c])).powi(2)).sum::<f64>() / 3.0
        })
        .sum::<f64>()
        / sensor.data.len() as f64;
    assert!(error.sqrt() < 0.02, "this photo's own tone is followed: RMS {}", error.sqrt());

    let infrared = FitContext { policy: FitPolicy::InfraredPhoto, pairs: highlights(&sensor, &reference), ..FitContext::default() };
    let own = fit_look_with(&sensor, &reference, &[], None, &infrared, None).expect("the photo has a usable fit");
    let with_profile = fit_look_with(&sensor, &reference, &[], Some((matrix, None)), &infrared, None).unwrap();
    assert_ne!(own.matrix, matrix);
    assert_eq!(with_profile.matrix, own.matrix);
    assert_eq!(with_profile.tone, own.tone);
}

#[test]
fn profile_fits_tone_without_learning_colour_from_a_dull_scene() {
    let matrix = Mat3([[2.0, -0.02, 0.0], [0.0, 2.0, 0.0], [0.0, -0.03, 2.0]]);
    let mut sensor = Rgb32f::new(64, 48);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        *src = [0.02 + (i % 997) as f32 * 0.00045; 3];
        let p = matrix.apply_f32(*src);
        let y = luminance_2020(p);
        *dst = p.map(|v| v * (1.0 - (-2.5 * y).exp()) / y);
    }
    assert!(fit_pairs(&sensor, &reference).is_none(), "not enough colour to learn a matrix");
    let look = fit_pairs_with(&sensor, &reference, Some((matrix, None))).unwrap();
    assert_eq!(look.matrix, matrix);
    reference.map_in_place(|p| [luminance_2020(p); 3]);
    assert!(fit_pairs_with(&sensor, &reference, Some((matrix, None))).is_none(), "monochrome JPEGs remain rejected");
}

#[test]
fn rejected_profile_preserves_a_usable_per_photo_fit() {
    let matrix = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let wrong = Mat3([[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]);
    let mut sensor = Rgb32f::new(64, 64);
    let mut reference = sensor.clone();
    let mut seed = 0x2545_f491_u32;
    for (src, dst) in sensor.data.iter_mut().zip(&mut reference.data) {
        *src = std::array::from_fn(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            0.05 + (seed % 1000) as f32 * 0.0003
        });
        let p = matrix.apply_f32(*src);
        let y = luminance_2020(p);
        *dst = p.map(|v| (v * (1.0 - (-2.5 * y).exp()) / y).clamp(0.0, 0.999));
    }
    let per_photo = fit_pairs(&sensor, &reference).unwrap();
    let look = fit_pairs_with(&sensor, &reference, Some((wrong, None))).unwrap();
    assert_eq!(look.matrix, per_photo.matrix, "a rejected camera profile must not suppress the per-photo fit");
    assert_eq!(look.tone, per_photo.tone);
}

/// The hue/saturation fit needs samples (`HueSat`'s own tests are in `lightcraft_pipeline::hue_sat`).
#[test]
fn hue_sat_fit_needs_samples() {
    assert!(fit_hue_sat(&[], &Mat3::IDENTITY).is_none(), "too few samples");
}

fn raw_of(format: RawFormat, make: &str, model: &str, color: lightcraft_raw::ColorData) -> RawImage {
    let area = lightcraft_raw::Rect::new(0, 0, 2, 2);
    RawImage {
        format,
        width: 2,
        height: 2,
        cpp: 1,
        data: lightcraft_raw::RawData::U16(vec![0; 4]),
        cfa: None,
        bits: 14,
        black: Default::default(),
        white: vec![16383.0],
        active_area: area,
        crop: area,
        orientation: Default::default(),
        color,
        wb_multipliers: Some([2.0, 1.0, 1.5]),
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: Default::default(),
        metadata: lightcraft_raw::Metadata { make: Some(make.to_owned()), model: Some(model.to_owned()), ..Default::default() },
        lens_metadata: Default::default(),
    }
}

/// The lens warp the colour fit follows is the first `WarpRectilinear`'s green plane; no warp, a DNG 1.6 chain
/// (phone DNGs, which carry colour matrices), a centre outside the area or a non-finite term give none.
#[test]
fn lens_geometry_reads_the_first_rectilinear_warp() {
    use lightcraft_raw::Opcode;
    let warp = |k0: f64, c: [f64; 2]| Opcode::WarpRectilinear {
        planes: vec![[9.0, 0.0, 0.0, 0.0, 0.0, 0.0], [k0, 0.1, -0.02, 0.003, 0.0, 0.0], [9.0, 0.0, 0.0, 0.0, 0.0, 0.0]],
        center: c,
    };
    assert_eq!(lens_geometry(&[warp(0.97, [0.5, 0.4])]), Some(LensGeometry { k: [0.97, 0.1, -0.02, 0.003], center: [0.5, 0.4] }));
    let single = Opcode::WarpRectilinear { planes: vec![[1.02, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5] };
    assert_eq!(lens_geometry(std::slice::from_ref(&single)).map(|g| g.k[0]), Some(1.02));
    assert!(lens_geometry(&[]).is_none());
    assert!(lens_geometry(&[warp(1.0, [1.5, 0.5])]).is_none());
    assert!(lens_geometry(&[warp(f64::NAN, [0.5, 0.5])]).is_none());
    let mut p = [0.0; lightcraft_raw::opcodes::WR2_LEN];
    p[0] = 1.0;
    p[18] = 1e6;
    let chain = Opcode::WarpRectilinear2 { planes: vec![p], center: [0.5, 0.5], reciprocal: false, optional: false };
    assert!(lens_geometry(&[chain, single]).is_none());
}

/// A binned sensor proxy moved into the camera JPEG's geometry: the identity warp leaves it as it is, a warp
/// whose source radius is 0.8 of the output's samples nearer the centre, output pixels whose source falls outside
/// the proxy are NaN (left out of the pairs), and a proxy of another size is left alone.
#[test]
fn the_sensor_proxy_follows_the_cameras_lens_warp() {
    let mut raw = raw_of(RawFormat::Nef, "NIKON CORPORATION", "NIKON Z 6_2", Default::default());
    raw.active_area = lightcraft_raw::Rect::new(0, 0, 64, 48);
    raw.crop = raw.active_area;
    // a 1/4 proxy whose pixels hold their own coordinates
    let mut img = Rgb32f::new(16, 12);
    for (i, p) in img.data.iter_mut().enumerate() {
        *p = [(i % 16) as f32, (i / 16) as f32, 1.0];
    }
    let geometry = |k0: f64| LensGeometry { k: [k0, 0.0, 0.0, 0.0], center: [0.5, 0.5] };
    let same = into_lens_geometry(&img, &raw, 4, &geometry(1.0)).unwrap();
    assert!(same.data.iter().zip(&img.data).all(|(a, b)| (0..3).all(|c| (a[c] - b[c]).abs() < 1e-4)));
    // the corner pixel's centre (1.5, 1.5) maps to (31.5 - 0.8 * 30, 23.5 - 0.8 * 22) = (7.5, 5.9) on the sensor
    let zoomed = into_lens_geometry(&img, &raw, 4, &geometry(0.8)).unwrap();
    assert!((zoomed.data[0][0] - 1.5).abs() < 1e-4 && (zoomed.data[0][1] - 1.1).abs() < 1e-4, "{:?}", zoomed.data[0]);
    let outside = into_lens_geometry(&img, &raw, 4, &geometry(1.3)).unwrap();
    assert!(outside.data[0][0].is_nan() && outside.data[6 * 16 + 8][0].is_finite());
    assert!(into_lens_geometry(&Rgb32f::new(15, 12), &raw, 4, &geometry(1.0)).is_none());
}

/// A raw with an in-file lens correction (Fujifilm, Panasonic, the A7R IVA, Nikon) may have a lens-corrected
/// camera JPEG: the proxies the fit pairs line up with it at least as well as the uncorrected sensor, on every
/// corpus file the colour fit uses that carries such a warp, and better on those whose JPEG is corrected.
#[test]
fn corpus_lens_corrected_jpegs_pair_with_the_warped_sensor() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        eprintln!("skip: no corpus at {}", dir.display());
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    let (mut checked, mut gain) = (0, 0.0);
    for path in paths {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Ok(mut raw) = lightcraft_raw::decode(&bytes) else { continue };
        let Some(lens) = lens_geometry(&raw.opcodes.list3) else { continue };
        if !file_local_look(raw.format) || lightcraft_raw::color::has_matrix(&raw.color) {
            continue;
        }
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        let t = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
        let (Some((plain, reference, _, _)), Some((chosen, chosen_reference, _, _))) =
            (proxies(&raw, &bytes, &t, PROXY, 0.0, None, None), proxies(&raw, &bytes, &t, PROXY, 0.0, Some(&lens), None))
        else {
            continue;
        };
        let (before, after) = (alignment(&plain, &reference), alignment(&chosen, &chosen_reference));
        eprintln!("{}: alignment {before:.3} -> {after:.3}", path.display());
        // (chosen on camera RGB, measured after the colour transform: a near tie may flip by a little)
        assert!(after >= before - 0.01, "{}: {before:.3} -> {after:.3}", path.display());
        gain += after - before;
        checked += 1;
    }
    eprintln!("{checked} corpus raws with an in-file lens warp, mean gain {:.3}", gain / checked.max(1) as f64);
    assert!(checked == 0 || gain > 0.0);
}

/// Step 1: a file's own colour matrices win over everything, including a spectral row for its model; no JPEG fit
/// is tried.
#[test]
fn a_files_own_matrices_come_first() {
    let own = Mat3([[0.6, -0.1, -0.05], [-0.4, 1.3, 0.1], [-0.1, 0.2, 0.7]]);
    let color = lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(own), None], ..Default::default() };
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 600D", color.clone());
    let (_, t, look) = starting_colour_with(
        &mut raw,
        |_, _| panic!("no JPEG fit for a raw with its own matrices"),
        |_, _| panic!("no black-and-white JPEG fit for a raw with its own matrices"),
        |_, _| panic!("no dark tone fit for a raw with its own matrices"),
    );
    assert_eq!(raw.color, color);
    assert!(!t.matrix_is_fallback && look.is_none());
}

/// Steps 2 and 3 before step 4: an accepted JPEG fit (with or without a camera profile) is kept for a model that
/// has spectral matrices, and the spectral matrices are not written. Photos that had a fitted look before the
/// spectral table render exactly as they did.
#[test]
fn an_accepted_jpeg_fit_comes_before_the_spectral_matrices() {
    for (make, model) in [("SONY", "ILCE-7M4"), ("Canon", "Canon EOS 600D")] {
        assert!(lightcraft_raw::spectral::find(Some(make), model).is_some(), "{model}");
        let mut raw = raw_of(RawFormat::Cr2, make, model, Default::default());
        let as_shot = as_shot_white_xy(&raw);
        let fallback = camera_transform(&raw, as_shot);
        let fitted = dro_test_look(&std::array::from_fn(|i| 0.006 * 1.13f32.powi(i as i32)), &|x| x.sqrt());
        let (xy, t, look) = starting_colour_with(
            &mut raw,
            |raw, t| {
                assert!(t.matrix_is_fallback && !lightcraft_raw::color::has_matrix(&raw.color), "the fit sees the raw without spectral matrices");
                (Some(fitted.clone()), false)
            },
            |_, _| panic!("no black-and-white JPEG fit after an accepted fit"),
            |_, _| panic!("no dark tone fit after an accepted fit"),
        );
        let look = look.expect("the accepted JPEG look");
        assert_eq!(t.matrix, fitted.matrix.mul(&fallback.matrix), "{model}");
        assert_eq!(look.matrix, Mat3::IDENTITY, "{model}");
        assert_eq!(look.hue_sat, fitted.hue_sat, "{model}");
        assert_eq!(raw.color, lightcraft_raw::ColorData::default(), "{model}: spectral matrices left out");
        assert!(t.matrix_is_fallback, "{model}");
        assert_eq!((xy, t.white_xy, t.wb), (as_shot, fallback.white_xy, fallback.wb), "{model}");

        let white = crate::files::DngWhite::At(as_shot);
        let tags = dng_colour(&raw.color, &white, &t, Some(&look)).unwrap();
        let separate = CameraLook { matrix: fitted.matrix, ..look };
        assert_eq!(tags, dng_colour(&raw.color, &white, &fallback, Some(&separate)).unwrap(), "{model}");
    }
}

/// A fitted chroma gain above 1 is a saturation boost the camera JPEG showed: the starting look
/// keeps it above unity on the accepted, monochrome and dark paths, gains at or below 1 are
/// unchanged, and no gain is raised past the fitted one.
#[test]
fn fitted_look_keeps_chroma_gains_above_unity() {
    let fitted = dro_test_look(&std::array::from_fn(|i| 0.006 * 1.13f32.powi(i as i32)), &|x| x.sqrt());
    let original = *fitted.tone.chroma();
    assert!(original.iter().any(|k| *k > 1.0), "fixture has a gain above unity: {original:?}");
    assert!(original.iter().any(|k| *k < 1.0), "fixture has a gain below unity: {original:?}");
    for case in 0..3 {
        let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 600D", Default::default());
        let look = match case {
            0 => {
                starting_colour_with(
                    &mut raw,
                    |_, _| (Some(fitted.clone()), false),
                    |_, _| panic!("no black-and-white JPEG fit after an accepted fit"),
                    |_, _| panic!("no dark tone fit after an accepted fit"),
                )
                .2
            }
            1 => {
                starting_colour_with(
                    &mut raw,
                    |_, _| (None, true),
                    |_, _| Some(fitted.clone()),
                    |_, _| panic!("no dark tone fit after a monochrome fit"),
                )
                .2
            }
            _ => {
                starting_colour_with(
                    &mut raw,
                    |_, _| (None, false),
                    |_, _| panic!("a colour JPEG never takes the black-and-white step"),
                    |_, _| Some(fitted.clone()),
                )
                .2
            }
        };
        let look = look.expect("the fitted look is kept");
        for (got, want) in look.tone.chroma().iter().zip(&original) {
            if *want > 1.0 {
                assert!(*got > 1.0 && *got <= *want, "case {case}: fitted gain {want} became {got}");
            } else {
                assert_eq!(got, want, "case {case}: gain at or below unity changed");
            }
        }
    }
}

/// The DNG branch of `starting_colour_for` keeps the fitted chroma as fitted: gains above 1 stay above
/// unity, gains at or below 1 are unchanged, and nothing is raised past the fitted value.
#[test]
fn dng_tone_fit_keeps_fitted_chroma() {
    let own = Mat3([[0.6, -0.1, -0.05], [-0.4, 1.3, 0.1], [-0.1, 0.2, 0.7]]);
    let color = lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(own), None], ..Default::default() };
    let mut raw = raw_of(RawFormat::Dng, "Make", "Model", color);
    let fitted = dro_test_look(&std::array::from_fn(|i| 0.006 * 1.13f32.powi(i as i32)), &|x| x.sqrt());
    let original = *fitted.tone.chroma();
    assert!(original.iter().any(|k| *k > 1.0), "fixture has a gain above unity: {original:?}");
    assert!(original.iter().any(|k| *k < 1.0), "fixture has a gain below unity: {original:?}");
    let fitted_for_dng = fitted.clone();
    let (_, t, look, _) =
        super::colour::starting_colour_for_with(&mut raw, &[], None, None, false, FitPolicy::StandardPhoto, move |_, _, _, _| Some(fitted_for_dng));
    assert!(!t.matrix_is_fallback, "a DNG with its own matrices is not a fallback");
    let look = look.expect("the DNG branch returns the fitted look");
    assert_eq!(look.matrix, fitted.matrix);
    for (got, want) in look.tone.chroma().iter().zip(&original) {
        assert!(*got <= *want, "never raised past the fitted gain: {got} > {want}");
        if *want > 1.0 {
            assert!(*got > 1.0, "fitted gain {want} kept above unity: {got}");
        } else {
            assert_eq!(got, want, "gain at or below unity changed: {got} != {want}");
        }
    }
}

/// Step 4: when the JPEG fit fails (here: no camera JPEG at all), a model with a spectral row takes its matrices,
/// whether or not it has a camera profile (the ILCE-7M4 has a bundled one).
#[test]
fn a_failed_jpeg_fit_falls_back_to_the_spectral_matrices() {
    assert!(crate::camera_profiles::get("ILCE-7M4").is_some());
    let camera = lightcraft_raw::spectral::find(Some("SONY"), "ILCE-7M4").unwrap();
    let mut raw = raw_of(RawFormat::Arw, "SONY", "ILCE-7M4", Default::default());
    let (_, t, look) = starting_colour(&mut raw, &[], None, None);
    assert!(look.is_none());
    assert_eq!(raw.color.color_matrix, camera.color_matrix.map(Some));
    assert!(!t.matrix_is_fallback);

    let camera = lightcraft_raw::spectral::find(Some("Canon"), "Canon EOS 600D").unwrap();
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 600D", Default::default());
    let (xy, t, look) =
        starting_colour_with(&mut raw, |_, _| (None, false), |_, _| panic!("a colour JPEG never takes the black-and-white step"), |_, _| None);
    assert!(look.is_none());
    assert_eq!(raw.color.illuminant, [17, 21]);
    assert_eq!(raw.color.forward_matrix, camera.forward_matrix.map(Some));
    assert!(!t.matrix_is_fallback);
    assert_eq!(xy, lightcraft_raw::color::as_shot_white_xy(&raw));
    // white-balanced white stays white
    let w = t.matrix.apply([1.0; 3]);
    assert!(w.iter().all(|v| (v - 1.0).abs() < 1e-4), "{w:?}");
}

/// After step 4 or 5: a photo whose JPEG gave no fit and is black and white gets its tone curve on top of the
/// colour it has by then, the spectral matrices for a model in the table, the neutral fallback's otherwise
/// (issue #577). The black-and-white fit sees that transform.
#[test]
fn a_black_and_white_jpeg_adds_its_tone_on_top_of_the_colour_it_gets_otherwise() {
    let toned = CameraLook {
        matrix: Mat3::IDENTITY,
        tone: dro_test_look(&std::array::from_fn(|i| 0.006 * 1.13f32.powi(i as i32)), &|x| x.sqrt()).tone,
        hue_sat: None,
        fitted_tone: None,
    };
    let camera = lightcraft_raw::spectral::find(Some("Canon"), "Canon EOS 600D").unwrap();
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 600D", Default::default());
    let (xy, t, look) = starting_colour_with(
        &mut raw,
        |_, _| (None, true),
        |raw, t| {
            assert!(!t.matrix_is_fallback && raw.color.forward_matrix == camera.forward_matrix.map(Some), "the spectral matrices are in");
            Some(toned.clone())
        },
        |_, _| panic!("an accepted monochrome look keeps its tone"),
    );
    assert!(look.as_ref().is_some_and(|l| l.matrix == Mat3::IDENTITY && l.hue_sat.is_none()), "the tone curve on top");
    assert!(!t.matrix_is_fallback);
    assert_eq!(xy, lightcraft_raw::color::as_shot_white_xy(&raw));

    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 7D", Default::default());
    let (_, t, look) = starting_colour_with(
        &mut raw,
        |_, _| (None, true),
        |_, t| {
            assert!(t.matrix_is_fallback, "outside the table: the neutral fallback's colour");
            Some(toned.clone())
        },
        |_, _| panic!("an accepted monochrome look keeps its tone"),
    );
    assert!(look.is_some() && t.matrix_is_fallback);
    assert_eq!(raw.color, lightcraft_raw::ColorData::default());
}

/// Step 5: a camera outside the table whose fit fails keeps the neutral fallback.
#[test]
fn a_camera_outside_the_table_keeps_the_fallback() {
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 7D", Default::default());
    let (_, t, look) = starting_colour(&mut raw, &[], None, None);
    assert!(look.is_none() && t.matrix_is_fallback);
    assert_eq!(raw.color, lightcraft_raw::ColorData::default());
    // without a model there is no table row
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "", Default::default());
    raw.metadata.model = None;
    assert!(starting_colour(&mut raw, &[], None, None).1.matrix_is_fallback);
}

/// The colour precedence on public raws (each skipped without its corpus file): a photo whose JPEG fit is
/// accepted keeps it and its colour data; one whose fit fails takes its spectral matrices when its model has
/// them; a DNG keeps its own matrices. White balance stays relative to the as-shot look for every raw without
/// matrices of its own.
#[test]
fn corpus_colour_precedence() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    for name in ["arw-sony-a7m4-14bit.arw", "cr2-canon-5d3.cr2", "nef-nikon-d5100-lossless.nef", "cr2-canon-7d.cr2", "dng-canon-5d3-16bit.dng"] {
        let Ok(bytes) = std::fs::read(dir.join(name)) else {
            lightcraft_testkit::skip!(Corpus, "{name} absent");
            continue;
        };
        let mut raw = lightcraft_raw::decode(&bytes).unwrap();
        let lens = lens_geometry(&raw.opcodes.list3);
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        let own = lightcraft_raw::color::has_matrix(&raw.color);
        let (make, model) = (raw.metadata.make.as_deref(), raw.metadata.model.as_deref().unwrap_or_default());
        let measured = lightcraft_raw::spectral::find(make, model).is_some();
        let covered = measured || lightcraft_raw::kelvin_presets::covers(make, model);
        let before = raw.color.clone();
        let (_, t, fitted) = starting_colour(&mut raw, &bytes, lens.as_ref(), None);
        let spectral = !own && fitted.is_none() && measured;
        eprintln!("{name}: own matrices {own}, JPEG fit {}, spectral {spectral}", fitted.is_some());
        assert_eq!(raw.color != before, spectral, "{name}");
        assert_eq!(t.matrix_is_fallback, !own && !spectral, "{name}");
        let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
        assert_eq!(info.camera_tone.is_some(), fitted.is_some(), "{name}");
        // white balance: relative only without matrices anywhere (or presets); a covered camera edits in Kelvin,
        // through the spectral matrices or its presets, whichever look it got (issue #730)
        assert_eq!(info.relative_wb, !own && !covered, "{name}");
        assert_eq!(info.legacy_relative_wb, !own && covered, "{name}");
        if covered && !own {
            assert!(
                (2000.0..=50000.0).contains(&info.as_shot_temp) && info.as_shot_temp != 6500.0 && info.as_shot_tint.abs() < 100.0,
                "{name}: {info:?}"
            );
        }
        // the same as the catalog decides from the probe (format and camera)
        let probe = crate::files::probe_bytes(name, &bytes).unwrap();
        let mut p = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: name.into() },
            name,
            &probe.format,
            1,
            1,
            "",
        );
        p.kind = probe.kind;
        p.meta = probe.meta.clone();
        assert_eq!(p.relative_wb(), info.relative_wb, "{name}");
        assert_eq!(probe.as_shot_wb, Some((info.as_shot_temp, info.as_shot_tint)), "{name}");
    }
}

#[test]
fn supported_raws_get_a_file_local_look() {
    // every decoded raw without a colour matrix of its own (issue #310: CR2 rendered flat with the fallback)
    let local = [
        RawFormat::Arw,
        RawFormat::Nef,
        RawFormat::Nrw,
        RawFormat::Rw2,
        RawFormat::Raf,
        RawFormat::Cr3,
        RawFormat::Cr2,
        RawFormat::Pef,
        RawFormat::Srw,
        RawFormat::Orf,
        RawFormat::Mrw,
        RawFormat::Erf,
    ];
    assert!(local.into_iter().all(file_local_look));
    // DNG carries its own colour model
    assert!(!file_local_look(RawFormat::Dng));
}

#[test]
fn cr3_camera_framing_is_measured_independently_of_tone_and_rejects_unrelated_edges() {
    let (w, h) = (192, 128);
    let mut sensor = Rgb32f::new(w, h);
    for (i, pixel) in sensor.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32, (i / w) as f32);
        let value = 0.35 + 0.13 * (x * 0.15 + y * 0.22).sin() + 0.1 * (x * 0.33 - y * 0.14).sin() + 0.07 * (x * 0.09 - y * 0.31).cos();
        *pixel = [value; 3];
    }
    let expected = Cr3Framing { scale: 0.96, offset: [0.01, -0.006] };
    let mut reference = Rgb32f::new(w, h);
    for (i, pixel) in reference.data.iter_mut().enumerate() {
        let (x, y) = expected.source((i % w) as f32 + 0.5, (i / w) as f32 + 0.5, w, h);
        *pixel = sensor.sample_bilinear(x, y).map(|v| v.powf(0.7));
    }
    let measured = estimate_cr3_framing(&sensor, &reference).expect("coherent held-out edges locate camera framing despite nonlinear tone");
    assert!((measured.scale - expected.scale).abs() < 0.006, "{measured:?}");
    assert!((measured.offset[0] - expected.offset[0]).abs() < 0.003, "{measured:?}");
    assert!((measured.offset[1] - expected.offset[1]).abs() < 0.003, "{measured:?}");
    assert!(estimate_cr3_framing(&sensor, &sensor).is_none(), "already aligned pixels stay unchanged");
    reference.data.fill([0.2; 3]);
    assert!(estimate_cr3_framing(&sensor, &reference).is_none(), "flat previews cannot establish framing");
    for (i, pixel) in reference.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32, (i / w) as f32);
        *pixel = [0.35 + 0.13 * (x * 0.41 - y * 0.07).sin() + 0.1 * (x * 0.04 + y * 0.39).cos(); 3];
    }
    assert!(estimate_cr3_framing(&sensor, &reference).is_none(), "unrelated edges cannot change the framing");
}

fn profile_geometry_scene(w: usize, h: usize) -> Rgb32f {
    let mut sensor = Rgb32f::new(w, h);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32 * 192.0 / w as f32, (i / w) as f32 * 128.0 / h as f32);
        let v = 0.35 + 0.13 * (x * 0.15 + y * 0.22).sin() + 0.1 * (x * 0.33 - y * 0.14).sin() + 0.07 * (x * 0.09 - y * 0.31).cos();
        *p = [v * (0.9 + 0.15 * (y * 0.023).sin()), v, v * (0.9 + 0.15 * (x * 0.019).cos())];
    }
    sensor
}

#[test]
fn external_profile_geometry_cannot_improve_by_dropping_disagreeing_borders() {
    // At the scoring resolution, about 14% of side-strip edges disagree. A candidate
    // that merely discards those strips has no improvement on their common support.
    let reference = profile_geometry_scene(96, 64);
    for border in [f32::NAN, 0.0] {
        let mut original = reference.clone();
        let mut candidate = reference.clone();
        for y in 0..reference.height {
            for x in 0..reference.width {
                if !(7..89).contains(&x) {
                    let i = y * reference.width + x;
                    original.data[i] = reference.data[i].map(|v| 0.8 - v);
                    candidate.data[i] = [border; 3];
                }
            }
        }
        assert!(
            super::proxy::estimate_profile_framing(&candidate, &reference, &original).is_none(),
            "discarding mismatched edges must not manufacture the required 0.04 improvement (border {border})"
        );
    }
}

#[test]
fn correspondence_samples_use_only_neighbours_with_nonzero_weight() {
    let valid = [0.25, 0.5, 1.0];
    let mut image = Rgb32f::new(2, 2);
    image.data.fill([f32::NAN; 3]);
    image.set(0, 0, valid);
    for interpolation in [sample_correspondence, sample_cr3_correspondence] {
        let sample = |image: &Rgb32f, x, y| resample_correspondence(image, |_, _| lightcraft_geom::Point::new(x, y), interpolation).get(0, 0);
        assert_eq!(sample(&image, 0.5, 0.5), valid);
        assert!(sample(&image, 1.0, 1.0).iter().all(|v| v.is_nan()));
        for (x, y) in [(1, 0), (0, 1)] {
            let mut axis = image.clone();
            axis.set(x, y, valid.map(|v| 3.0 * v));
            assert_eq!(sample(&axis, 0.5 + x as f64 * 0.5, 0.5 + y as f64 * 0.5), valid.map(|v| 2.0 * v));
        }
    }
    let sample = |image: &Rgb32f, x, y| resample_correspondence(image, |_, _| lightcraft_geom::Point::new(x, y), sample_cr3_correspondence).get(0, 0);
    // These coordinates still have a positive neighbour weight even though casting them to f32 rounds to the centre.
    let next = 0.5f64.next_up();
    for (x, y) in [(next, 0.5), (0.5, next)] {
        assert!(sample(&image, x, y).iter().all(|v| v.is_nan()));
    }
    let mut mask = Rgb32f::new(2, 2);
    mask.set(0, 0, [1.0; 3]);
    let almost_next_centre = 1.5f64.next_down();
    for (x, y) in [(almost_next_centre, 0.5), (0.5, almost_next_centre)] {
        assert!(sample(&mask, x, y)[0] > 0.0, "a clipped neighbour with positive weight must count");
    }
}

fn synthetic_profile_lens() -> lightcraft_develop::EmbeddedLens {
    lightcraft_develop::EmbeddedLens {
        warp: Some(lightcraft_develop::EmbeddedWarp {
            planes: [[1.04, -0.24, 0.08, 0.0, 0.0, 0.0]; 3],
            center: lightcraft_geom::Point::new(0.48, 0.53),
            radius: 0.61,
        }),
        source: lightcraft_develop::LensSource::Database,
        ..Default::default()
    }
}

fn profile_geometry_target(sensor: &Rgb32f, lens: &lightcraft_develop::EmbeddedLens, framing: Cr3Framing) -> Rgb32f {
    let mut warp = lightcraft_pipeline::optics::Warp::identity(sensor.width as f64, sensor.height as f64);
    warp.lens = Some(*lens);
    warp.lens_dist = 1.0;
    let warped = resample_correspondence(sensor, |x, y| warp.corrected_to_source(lightcraft_geom::Point::new(x, y), 1), sample_correspondence);
    resample_correspondence(
        &warped,
        |x, y| {
            let (x, y) = framing.source(x as f32, y as f32, sensor.width, sensor.height);
            lightcraft_geom::Point::new(f64::from(x), f64::from(y))
        },
        sample_correspondence,
    )
}

fn geometry_rms(a: &Rgb32f, b: &Rgb32f) -> f64 {
    let mut error = 0.0;
    let mut n = 0;
    for (a, b) in a.data.iter().zip(&b.data) {
        for (&a, &b) in a.iter().zip(b) {
            if a.is_finite() && b.is_finite() {
                error += f64::from(a - b).powi(2);
                n += 1;
            }
        }
    }
    let expected = b.data.iter().flatten().filter(|v| v.is_finite()).count();
    assert!(n > 256 && n as usize * 100 >= expected * 95, "finite overlap {n}/{expected}");
    (error / f64::from(n)).sqrt()
}

#[test]
fn external_profile_geometry_aligns_lens_and_framing_before_colour() {
    let sensor = profile_geometry_scene(384, 256);
    let lens = synthetic_profile_lens();
    let expected = profile_geometry_target(&sensor, &lens, Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    let mut jpeg = expected.clone();
    jpeg.map_in_place(|p| p.map(|v| v.powf(0.7)));
    let mask = Rgb32f::new(sensor.width, sensor.height);
    let (aligned, _) = align_profile_geometry(&sensor, &mask, &jpeg, &lens, lightcraft_geom::Orientation::Normal)
        .expect("lens and bounded framing pass independent geometry gates");
    assert!(geometry_rms(&aligned, &expected) < 0.008, "the training sensor is correctly registered despite a nonlinear camera tone");
    assert!(geometry_rms(&sensor, &expected) > 0.05, "synthetic mismatch is material");
}

#[test]
fn external_profile_geometry_accepts_lens_only_and_rejects_unrelated_or_already_aligned() {
    let sensor = profile_geometry_scene(384, 256);
    let lens = synthetic_profile_lens();
    let expected = profile_geometry_target(&sensor, &lens, Cr3Framing::IDENTITY);
    let mask = Rgb32f::new(sensor.width, sensor.height);
    let (aligned, _) = align_profile_geometry(&sensor, &mask, &expected, &lens, lightcraft_geom::Orientation::Normal)
        .expect("lens alone aligns; no improvement over its own framing is required");
    assert!(geometry_rms(&aligned, &expected) < 0.001);
    assert!(
        align_profile_geometry(&sensor, &mask, &sensor, &lens, lightcraft_geom::Orientation::Normal).is_none(),
        "already aligned original is preserved"
    );
    let mut unrelated = sensor.clone();
    for (i, p) in unrelated.data.iter_mut().enumerate() {
        let (x, y) = ((i % sensor.width) as f32, (i / sensor.width) as f32);
        *p = [0.35 + 0.13 * (x * 0.41 - y * 0.07).sin() + 0.1 * (x * 0.04 + y * 0.39).cos(); 3];
    }
    assert!(align_profile_geometry(&sensor, &mask, &unrelated, &lens, lightcraft_geom::Orientation::Normal).is_none());
    unrelated.data.fill([0.2; 3]);
    assert!(align_profile_geometry(&sensor, &mask, &unrelated, &lens, lightcraft_geom::Orientation::Normal).is_none());
    assert!(
        align_profile_geometry(&sensor, &mask, &expected, &Default::default(), lightcraft_geom::Orientation::Normal).is_none(),
        "no geometric profile leaves the established path alone"
    );
}

#[test]
fn external_profile_geometry_preserves_oriented_default_crop_and_resolution() {
    let lens = synthetic_profile_lens();
    for (w, h) in [(192, 128), (384, 256)] {
        // This is the developed default crop: no active-area offset is applied a second time.
        let sensor = profile_geometry_scene(w, h);
        let target = profile_geometry_target(&sensor, &lens, Cr3Framing::IDENTITY);
        let mask = Rgb32f::new(w, h);
        for exif in 1..=8 {
            let orientation = lightcraft_geom::Orientation::from_exif(exif);
            let oriented = lightcraft_pipeline::optics::reorient_lens(&lens, orientation, w as f64, h as f64);
            let (aligned, _) =
                align_profile_geometry(&sensor, &mask, &target, &oriented, orientation).expect("oriented resolved lens maps back to the sensor crop");
            assert!(geometry_rms(&aligned, &target) < 0.001, "orientation {exif}, {w}x{h}");
        }
    }
}

/// A demosaiced CR2 with a default crop inside its active area and no colour matrix.
fn profile_geometry_raw(scene: &Rgb32f, wb: [f32; 3]) -> RawImage {
    use lightcraft_raw::{BlackLevel, RawData, Rect};
    let (w, h) = (scene.width, scene.height);
    let mut raw = raw_of(RawFormat::Cr2, "Synthetic", "Uncalibrated", Default::default());
    raw.width = w;
    raw.height = h;
    raw.cpp = 3;
    raw.data = RawData::F32(scene.data.iter().flatten().copied().collect());
    raw.black = BlackLevel::uniform(0.0);
    raw.white = vec![1.0];
    raw.active_area = Rect::new(0, 0, w, h);
    raw.crop = Rect::new(16, 16, w - 32, h - 32);
    raw.linearized = true;
    raw.wb_multipliers = Some(wb);
    raw
}

fn profile_geometry_file(target: &Rgb32f, mut ifd: craft_tiff::IfdBuilder) -> Vec<u8> {
    use craft_tiff::{TiffWriter, Value};
    let to_srgb = lightcraft_color::SRGB.from_xyz().mul(&REC2020.to_xyz());
    let srgb = |v: f32| if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    let pixels: Vec<u8> = target.data.iter().flat_map(|p| to_srgb.apply_f32(*p).map(|v| (srgb(v).clamp(0.0, 1.0) * 255.0).round() as u8)).collect();
    let image = lightcraft_codecs::EncodeImage::new(target.width as u32, target.height as u32, 3, lightcraft_codecs::Samples::U8(&pixels));
    let jpeg = lightcraft_codecs::encode_jpeg(&image, 98, lightcraft_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
    ifd.set(0x0201, Value::Long(vec![0]));
    ifd.set(0x0202, Value::Long(vec![jpeg.len() as u32]));
    let offset = TiffWriter::default().write(&[ifd.clone()]).unwrap().len();
    ifd.set(0x0201, Value::Long(vec![offset as u32]));
    let mut file = TiffWriter::default().write(&[ifd]).unwrap();
    assert_eq!(file.len(), offset);
    file.extend(jpeg);
    file
}

/// A file opcode with a centre outside the active area is ineligible for the file warp. The
/// same opcode returned by the render's lens lookup must not become a database proposal.
#[test]
fn rejected_file_warp_cannot_reenter_as_external_geometry() {
    let mut raw = profile_geometry_raw(&profile_geometry_scene(416, 288), [1.0; 3]);
    raw.opcodes.list3.push(lightcraft_raw::Opcode::WarpRectilinear { planes: vec![[1.0, -0.32, 0.08, 0.0, 0.0, 0.0]], center: [0.48, 1.01] });
    let file_geometry = lens_geometry(&raw.opcodes.list3);
    assert!(file_geometry.is_none());
    // The file's correction is resolved before the colour fit strips lens opcodes from its sensor.
    let file_lens = correspondence_correction(&raw, &[]).unwrap();
    assert_eq!(file_lens.source, lightcraft_develop::LensSource::File);
    assert!(file_lens.warp.is_some());
    raw.opcodes.list3.clear();
    let transform = lightcraft_raw::color::camera_transform(&raw, D65);
    let mut sensor = sensor_proxy(&raw, 2, 384).unwrap();
    sensor.map_in_place(|p| transform.matrix.apply_f32(p));
    let target = profile_geometry_target(&sensor, &file_lens, Cr3Framing::IDENTITY);
    let file = profile_geometry_file(&target, craft_tiff::IfdBuilder::new());
    let samples = |correction: Option<&lightcraft_develop::EmbeddedLens>| {
        let samples = profile_samples(&raw, &file, file_geometry.as_ref(), correction).unwrap();
        (samples.colour, samples.tone)
    };
    let baseline = samples(None);
    let database = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Database, ..file_lens };
    assert!(samples(Some(&database)) != baseline, "this JPEG would accept the same radial proposal from a database");
    assert!(samples(Some(&file_lens)) == baseline, "a rejected file warp cannot move pooled samples");
}

#[test]
fn configured_lens_geometry_reaches_pool_add_after_raw_decode() {
    const DB: &str = r#"<lensdatabase>
      <camera><maker>Nikon</maker><model>Uncalibrated</model><mount>T</mount><cropfactor>1.5</cropfactor></camera>
      <lens><maker>Synthetic</maker><model>Synthetic 18mm</model><mount>T</mount><cropfactor>1.5</cropfactor>
        <calibration><distortion model="poly5" focal="18" k1="-0.24" k2="0.08" /></calibration>
      </lens></lensdatabase>"#;
    const CHILD: &str = "LIGHTCRAFT_TEST_POOL_DECODE_GEOMETRY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = std::env::temp_dir().join(format!("lightcraft-pool-decode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("synthetic.xml"), DB).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "camera_preview::tests::configured_lens_geometry_reaches_pool_add_after_raw_decode", "--nocapture"])
            .env(CHILD, "1")
            .env(crate::lens_profiles::ENV, &dir)
            .env("LIGHTCRAFT_CONFIG_DIR", &dir)
            .env("LIGHTCRAFT_CAMERA_PROFILES", &dir)
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }

    // A complete, bounded uncompressed NEF: production decode reads a real Bayer strip,
    // EXIF lens identity and an embedded JPEG. No corpus or injected RawImage is involved.
    use craft_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags};
    let (w, h) = (768, 512);
    let scene = profile_geometry_scene(w, h);
    let samples: Vec<u8> = scene
        .data
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            let channel = match (i / w % 2, i % w % 2) {
                (0, 0) => 0,
                (1, 1) => 2,
                _ => 1,
            };
            ((p[channel] * 16383.0).round() as u16).to_le_bytes()
        })
        .collect();
    let mut mosaic = IfdBuilder::new();
    mosaic.set(tags::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    mosaic.set(tags::IMAGE_WIDTH, Value::Long(vec![w as u32]));
    mosaic.set(tags::IMAGE_LENGTH, Value::Long(vec![h as u32]));
    mosaic.set(tags::BITS_PER_SAMPLE, Value::Short(vec![14]));
    mosaic.set(tags::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
    mosaic.set(tags::COMPRESSION, Value::Short(vec![1]));
    mosaic.set(tags::PHOTOMETRIC, Value::Short(vec![32803]));
    mosaic.set(tags::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
    mosaic.set(tags::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
    mosaic.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![samples] });
    let mut ifd = IfdBuilder::new();
    ifd.set(tags::MAKE, Value::Ascii("Nikon".into()));
    ifd.set(tags::MODEL, Value::Ascii("Uncalibrated".into()));
    ifd.add_sub_ifd(mosaic);
    let mut exif = IfdBuilder::new();
    exif.set(tags::FOCAL_LENGTH, Value::Rational(vec![(18, 1)]));
    exif.set(tags::LENS_MODEL, Value::Ascii("Synthetic 18mm".into()));
    ifd.set_child(tags::EXIF_IFD, exif);
    let shell = TiffWriter::default().write(&[ifd.clone()]).unwrap();
    let raw = lightcraft_raw::decode(&shell).expect("procedural NEF decodes through the production reader");
    assert_eq!(raw.format, RawFormat::Nef);
    assert!(raw.opcodes.list3.is_empty());
    assert_eq!(raw.info().developed_size(), (w, h));
    let lens = crate::lens_profiles::for_raw(&raw.info(), || lightcraft_meta::extract(&shell)).expect("configured database resolves EXIF identity");
    let transform = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    assert!(transform.matrix_is_fallback);
    let mut sensor = sensor_proxy(&raw, 2, 384).unwrap();
    sensor.map_in_place(|p| {
        transform.matrix.apply_f32(std::array::from_fn(|i| p[i] * transform.wb[i] * 2f32.powf(transform.baseline_exposure as f32)))
    });
    let mut target = profile_geometry_target(&sensor, &lens, Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    target.map_in_place(|p| p.map(|v| v.powf(0.7)));
    let file = profile_geometry_file(&target, ifd);
    let decoded = lightcraft_raw::decode(&file).unwrap();
    let corrected = profile_samples(&decoded, &file, None, Some(&lens)).expect("corrected decoded NEF contributes samples");
    let plain = profile_samples(&decoded, &file, None, None).unwrap();
    assert!(corrected.colour != plain.colour && corrected.tone != plain.tone, "the distortion changes both sets of correspondences");
    // Match the per-photo cap independently for colour and tone, then compare the actual public profile.
    fn capped<T>(samples: Vec<T>) -> Vec<T> {
        let step = samples.len().div_ceil(4000).max(1);
        samples.into_iter().step_by(step).collect()
    }
    let colour = capped(corrected.colour);
    let (matrix, hue_sat) = fit_profile(&colour).expect("synthetic scene spans enough colours for pooled calibration");
    let tone = fit_profile_tone(&capped(corrected.tone), &matrix).expect("the camera JPEG supplies a pooled curve");
    let expected = crate::camera_profiles::CameraProfile::new("Uncalibrated", 1, colour.len(), matrix, hue_sat).with_tone(Some(tone));
    let mut pool = crate::camera_profiles::Pool::default();
    assert_eq!(pool.add(&file).unwrap(), Some(crate::camera_profiles::Added { model: "Uncalibrated".into(), colour: true }));
    assert_eq!(pool.files(), vec![("Uncalibrated".into(), 1)]);
    assert_eq!(pool.fit(1), vec![Ok(expected)], "Pool::add must forward the database correction after decoding the actual bytes");
}

/// Exclude unsaved external shading while keeping the resolved DNG correspondence warp.
fn assert_external_dng_vignette_contract(raw: &RawImage, sensor: &Rgb32f, lens: &lightcraft_develop::EmbeddedLens, white: &crate::files::DngWhite) {
    // The JPEG shows the shading correction. Opening the RAW can use it, while exporting a DNG
    // keeps only the corrections represented by its opcodes.
    let mut vignetted = *lens;
    vignetted.vignette = Some(lightcraft_develop::EmbeddedVignette {
        k: [0.5, 0.0, 0.0, 0.0, 0.0].into(),
        center: lightcraft_geom::Point::new(0.45, 0.55),
        radius: 0.6,
    });
    let mut corrected = sensor.clone();
    correct_vignetting(&mut corrected, Some(&vignetted), raw.orientation);
    let mut jpeg = profile_geometry_target(&corrected, lens, Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    jpeg.map_in_place(|p| p.map(|v| v.powf(0.7)));
    let file = profile_geometry_file(&jpeg, craft_tiff::IfdBuilder::new());
    let tags = |correction| {
        let mut opened = raw.clone();
        let (_, transform, look) = starting_colour(&mut opened, &file, None, Some(correction));
        dng_colour(&opened.color, white, &transform, look.as_ref()).unwrap()
    };
    let expected_tags = tags(lens);
    assert_ne!(tags(&vignetted), expected_tags, "the JPEG makes external shading observable in the fitted colour");
    let actual = super::colour::starting_colour_tags_with_correction(&mut raw.clone(), &file, Some(&vignetted)).unwrap();
    assert_eq!(actual, expected_tags, "DNG colour fitting must exclude external vignette gains");
    let mut converted = raw.clone();
    converted.color = actual;
    let options = lightcraft_raw::DngWriteOptions::default();
    let saved = lightcraft_raw::write_dng(&converted, &options).unwrap();
    converted.color = expected_tags;
    assert_eq!(saved, lightcraft_raw::write_dng(&converted, &options).unwrap(), "saved DNG matches the warp-only colour contract");
    assert!(lightcraft_raw::decode(&saved).unwrap().opcodes.list3.is_empty());
}

/// A DNG's own vignette is serialized and must remain in its fit and retained opcodes.
fn assert_file_owned_dng_vignette_contract(
    raw: &mut RawImage,
    file: &[u8],
    lens: &lightcraft_develop::EmbeddedLens,
    white: &crate::files::DngWhite,
    expected_tags: &ColorData,
) {
    // A file's own (identity) warp must suppress the unrelated database proposal. This also
    // checks that colour fitting temporarily strips, then restores, the original opcodes.
    raw.opcodes.list3.push(lightcraft_raw::Opcode::WarpRectilinear { planes: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5] });
    raw.opcodes.list3.push(lightcraft_raw::Opcode::FixVignetteRadial { k: [0.3, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5] });
    let ops = raw.opcodes.list3.clone();
    let own = crate::files::embedded_lens(&raw.info()).unwrap();
    assert_eq!(own.source, lightcraft_develop::LensSource::File);
    assert!(own.vignette.is_some(), "file-owned shading must remain part of the DNG fit and opcodes");
    assert_ne!(own, *lens);
    let mut opened = raw.clone();
    let geometry = lens_geometry(&opened.opcodes.list3);
    opened.opcodes.list3.clear();
    let (_, t, look) = starting_colour(&mut opened, file, geometry.as_ref(), Some(&own));
    let expected = dng_colour(&raw.color, white, &t, look.as_ref()).unwrap();
    assert_ne!(expected, *expected_tags, "fixture distinguishes own warp from database geometry");
    assert_eq!(starting_colour_tags(&mut raw.clone(), file), Some(expected.clone()));
    with_starting_colour(raw, file);
    assert_eq!(raw.color, expected, "standalone DNG colour agrees with opening the RAW");
    assert_eq!(raw.opcodes.list3, ops, "DNG retains its file corrections");
}

#[test]
fn external_profile_geometry_reaches_file_and_pooled_pairs_in_the_default_crop() {
    const DB: &str = r#"<lensdatabase>
      <camera><maker>Synthetic</maker><model>Uncalibrated</model><mount>compact</mount><cropfactor>1.5</cropfactor></camera>
      <lens><maker>Synthetic</maker><model>Synthetic 18mm</model><model>18mm f/3.5</model><mount>compact</mount><cropfactor>1.5</cropfactor>
        <calibration><distortion model="poly5" focal="18" k1="-0.24" k2="0.08" /></calibration>
      </lens></lensdatabase>"#;
    const CHILD: &str = "LIGHTCRAFT_TEST_COLOUR_TAG_LOOKUP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // Set the database only for a fresh process: no mutation of the test runner's environment
        // or races with other tests initializing the process-wide lens database.
        let dir = std::env::temp_dir().join(format!("lightcraft-colour-tags-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("synthetic.xml"), DB).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "camera_preview::tests::external_profile_geometry_reaches_file_and_pooled_pairs_in_the_default_crop", "--nocapture"])
            .env(CHILD, "1")
            .env(crate::lens_profiles::ENV, &dir)
            .env("LIGHTCRAFT_CONFIG_DIR", &dir)
            .env("LIGHTCRAFT_CAMERA_PROFILES", &dir)
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            output.status.success(),
            "child regression: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let mut raw = profile_geometry_raw(&profile_geometry_scene(416, 288), [1.0; 3]);
    let transform = lightcraft_raw::color::camera_transform(&raw, D65);
    assert!(transform.matrix_is_fallback);
    let mut sensor = sensor_proxy(&raw, 2, 384).unwrap();
    assert_eq!((sensor.width, sensor.height), (384, 256));
    sensor.map_in_place(|p| transform.matrix.apply_f32(p));
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let metadata = lightcraft_meta::Metadata {
        make: Some("Synthetic".into()),
        model: Some("Uncalibrated".into()),
        lens_model: Some("Synthetic 18mm".into()),
        focal_length: Some(18.0),
        ..Default::default()
    };
    let lens = crate::lens_profiles::lookup(&db, &metadata, 384.0, 256.0, raw.orientation).unwrap();
    let mut target = profile_geometry_target(&sensor, &lens, Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    target.map_in_place(|p| p.map(|v| v.powf(0.7)));
    use craft_tiff::{IfdBuilder, Value, tags};
    let shot = |jpeg: &Rgb32f, identity: Option<(u16, Value)>| {
        let mut ifd = IfdBuilder::new();
        ifd.set(tags::MAKE, Value::Ascii("Synthetic".into()));
        ifd.set(tags::MODEL, Value::Ascii("Uncalibrated".into()));
        let mut exif = IfdBuilder::new();
        exif.set(tags::FOCAL_LENGTH, Value::Rational(vec![(18, 1)]));
        if let Some((tag, value)) = identity {
            exif.set(tag, value);
        }
        ifd.set_child(tags::EXIF_IFD, exif);
        profile_geometry_file(jpeg, ifd)
    };
    let file = shot(&target, Some((tags::LENS_MODEL, Value::Ascii("Synthetic 18mm".into()))));
    let mut cr3 = raw.clone();
    cr3.format = RawFormat::Cr3;
    let (plain, reference, _, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, None).unwrap();
    let (mut aligned, _, _, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, Some(&lens)).unwrap();
    let mut plain_render = plain;
    plain_render.map_in_place(|p| p.map(|v| v.powf(0.7)));
    aligned.map_in_place(|p| p.map(|v| v.powf(0.7)));
    assert!(
        geometry_rms(&aligned, &reference) < geometry_rms(&plain_render, &reference) * 0.3,
        "the file-local route uses the resolved crop-relative correction"
    );
    let error = |pairs: Vec<([f64; 3], [f64; 3])>| {
        let sum: f64 = pairs.iter().map(|(x, y)| transform.matrix.apply(*x).iter().zip(y).map(|(x, y)| (x.powf(0.7) - y).powi(2)).sum::<f64>()).sum();
        sum / pairs.len() as f64
    };
    let before = error(profile_samples(&raw, &file, None, None).unwrap().colour);
    let after = error(profile_samples(&raw, &file, None, Some(&lens)).unwrap().colour);
    assert!(after < before * 0.1, "pooled colour calibration uses the same geometry: {before} -> {after}");
    // Merge / DNG conversion must encode the same calibrated colour as opening the RAW.
    let mut opened = raw.clone();
    let (_, t, look) = starting_colour(&mut opened, &file, None, Some(&lens));
    assert!(look.is_some(), "the synthetic corrected preview supplies a camera look");
    let scale = crate::files::WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata);
    let white = scale.dng_white(&raw.color, lightcraft_raw::color::as_shot_white_xy(&raw));
    let expected_tags = dng_colour(&raw.color, &white, &t, look.as_ref()).unwrap();
    assert_eq!(lightcraft_meta::extract(&file).focal_length, Some(18.0));
    assert_eq!(crate::lens_profiles::for_raw(&raw.info(), || lightcraft_meta::extract(&file)), Some(lens));
    let tags = starting_colour_tags(&mut raw.clone(), &file).unwrap();
    assert_eq!(tags, expected_tags, "production DNG tags resolve the database geometry too");
    let mut converted = raw.clone();
    with_starting_colour(&mut converted, &file);
    assert_eq!(converted.color, expected_tags);

    assert_external_dng_vignette_contract(&raw, &sensor, &lens, &white);

    assert_file_owned_dng_vignette_contract(&mut raw, &file, &lens, &white, &expected_tags);

    // Resolve a real configured CR3 profile through the shared Pool/DNG lookup.
    let vignetted_db =
        DB.replace("</calibration>", r#"<vignetting model="pa" focal="18" aperture="3.5" distance="1000" k1="-0.4" k2="0" k3="0" /></calibration>"#);
    let path = std::path::PathBuf::from(std::env::var_os(crate::lens_profiles::ENV).unwrap()).join("synthetic.xml");
    std::fs::write(path, vignetted_db).unwrap();
    crate::lens_profiles::reload();
    let resolved = crate::lens_profiles::for_raw(&cr3.info(), || lightcraft_meta::extract(&file)).unwrap();
    assert!(resolved.warp.is_some() && resolved.vignette.is_some(), "fixture resolves both corrections");
    assert_eq!(correspondence_correction(&cr3, &file), Some(resolved));
    let warp_only = lightcraft_develop::EmbeddedLens { vignette: None, ..resolved };
    let expected = super::colour::starting_colour_tags_with_correction(&mut cr3.clone(), &file, Some(&warp_only));
    assert_ne!(expected, super::colour::starting_colour_tags_with_correction(&mut cr3.clone(), &file, None));
    assert_eq!(starting_colour_tags(&mut cr3.clone(), &file), expected, "public CR3 DNG lookup keeps the warp and excludes database shading");

    // Both the unique fixed mount and an explicit specification alias identify this same lens.
    let spec = |aperture| Some((tags::LENS_SPECIFICATION, Value::Rational(vec![(18, 1), (18, 1), (aperture, 10), (aperture, 10)])));
    for identity in [None, spec(35)] {
        let variant = shot(&target, identity);
        assert_eq!(correspondence_correction(&cr3, &variant), Some(resolved));
        assert_eq!(starting_colour_tags(&mut cr3.clone(), &variant), expected);
    }
    assert!(correspondence_correction(&cr3, &shot(&target, spec(28))).is_none(), "an unmatched specification prevents mount fallback");

    // The unnamed lens still resolves when the JPEG uses plain sensor geometry. Its warp and
    // database shading must then leave the pooled samples identical to the no-profile fallback.
    let plain_file = shot(&sensor, None);
    let correction = correspondence_correction(&cr3, &plain_file).unwrap();
    let fallback = profile_samples(&cr3, &plain_file, None, None).unwrap();
    let selected = profile_samples(&cr3, &plain_file, None, Some(&correction)).unwrap();
    assert!(!fallback.colour.is_empty() && !fallback.tone.is_empty());
    assert_eq!(selected.colour, fallback.colour);
    assert_eq!(selected.tone, fallback.tone);
}

#[test]
fn correspondence_mask_keeps_every_contributing_clipped_sample_and_invalid_border() {
    let mut mask = Rgb32f::new(8, 6);
    mask.data[2 * 8 + 3] = [1.0; 3];
    let result = resample_correspondence(&mask, |x, y| lightcraft_geom::Point::new(x + 0.75, y + 0.5), sample_correspondence);
    assert!(result.data[8 + 2][0] > 0.0 && result.data[8 + 3][0] > 0.0);
    assert!(result.data[2 * 8 + 2][0] > 0.0 && result.data[2 * 8 + 3][0] > 0.0);
    assert_eq!(result.data[0][0], 0.0);
    assert!(result.data[7][0].is_nan() && result.data[5 * 8][0].is_nan());
    // The final box reduction retains fractional positive masks as clipped too.
    let reduced = resize(&result, 4, 3, Filter::Box);
    assert!(reduced.data[1][0] > 0.0 && reduced.data[5][0] > 0.0);
}

#[test]
fn cr3_framing_only_does_not_report_profile_gate_scores() {
    let original = profile_geometry_scene(384, 256);
    let candidate = profile_geometry_target(&original, &synthetic_profile_lens(), Cr3Framing::IDENTITY);
    // Seed real proposal diagnostics, then ensure the framing-only call clears them.
    assert!(super::proxy::estimate_profile_framing(&candidate, &candidate, &original).is_some());
    assert!(super::proxy::geometry_gate_scores().is_some());
    let _ = estimate_cr3_framing(&original, &original);
    assert!(super::proxy::geometry_gate_scores().is_none());
    assert!(super::proxy::geometry_framed_scores().is_none());
}

/// Rejected registration must preserve both input allocations and pixel bits. A
/// missing/ineligible warp uses only the fallback search; an eligible warp adds
/// exactly one search on different (warped) pixels, never repeats either search.
#[test]
fn cr3_unchanged_geometry_preserves_allocations_and_bounds_search_work() {
    for (correction, searches) in [(None, 1), (Some(Default::default()), 1), (Some(synthetic_profile_lens()), 2)] {
        let sensor = profile_geometry_scene(384, 256);
        let reference = sensor.clone();
        let mut mask = Rgb32f::new(sensor.width, sensor.height);
        mask.data[17] = [1.0; 3];
        let sensor_ptr = sensor.data.as_ptr();
        let mask_ptr = mask.data.as_ptr();
        let mask_bits: Vec<_> = mask.data.iter().map(|p| p.map(f32::to_bits)).collect();
        super::proxy::take_framing_search_count();
        let (aligned, aligned_mask, frame) = super::proxy::align_cr3_geometry(sensor, mask, &reference, correction.as_ref(), None);
        assert!(frame.lens.is_none(), "rejected geometry must leave no lens mapping");
        assert_eq!(super::proxy::take_framing_search_count(), searches, "bounded search budget for missing or rejected geometry");
        assert_eq!(aligned.data.as_ptr(), sensor_ptr, "no accepted framing or warp: retain sensor allocation");
        assert_eq!(aligned_mask.data.as_ptr(), mask_ptr, "no accepted framing or warp: retain mask allocation");
        assert_eq!(aligned.data, reference.data);
        assert_eq!(aligned_mask.data.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>(), mask_bits);
    }
}

/// Exercise selection through the same orchestration as file-local and pooled
/// fitting, including the proposal's comparisons with the framed fallback.
#[test]
fn cr3_geometry_selects_matching_profile_with_one_search_per_geometry() {
    let sensor = profile_geometry_scene(384, 256);
    let lens = synthetic_profile_lens();
    let framing = Cr3Framing { scale: 0.95, offset: [0.006, -0.004] };
    let expected = profile_geometry_target(&sensor, &lens, framing);
    let mut reference = expected.clone();
    reference.map_in_place(|p| p.map(|v| v.powf(0.7)));
    let mask = Rgb32f::new(sensor.width, sensor.height);
    let expected_mask = profile_geometry_target(&mask, &lens, framing);
    super::proxy::take_framing_search_count();
    let (aligned, aligned_mask, frame) = super::proxy::align_cr3_geometry(sensor, mask, &reference, Some(&lens), None);
    assert_eq!(frame.lens, Some(&lens));
    assert!(frame.framing.is_some());
    assert_eq!(super::proxy::take_framing_search_count(), 2);
    assert!(super::proxy::geometry_gate_scores().is_some(), "proposal passed original geometry gates");
    assert!(super::proxy::geometry_framed_scores().is_some(), "proposal was compared with fallback on both splits");
    assert_profile_geometry_mask(&aligned, &aligned_mask, &expected_mask);
    assert!(geometry_rms(&aligned, &expected) < 0.008, "matching proposal selected despite nonlinear JPEG tone");
}

#[test]
fn cr3_pooled_warp_must_match_the_unshaded_framing() {
    let sensor = profile_geometry_scene(192, 128);
    let mask = Rgb32f::new(sensor.width, sensor.height);
    let mut lens = synthetic_profile_lens();
    lens.vignette = Some(lightcraft_develop::EmbeddedVignette {
        k: [3.0, 0.0, 0.0, 0.0, 0.0].into(),
        center: lightcraft_geom::Point::new(0.5, 0.5),
        radius: 0.6,
    });
    let mut shaded = sensor.clone();
    correct_vignetting(&mut shaded, Some(&lens), lightcraft_geom::Orientation::Normal);
    // The JPEG corrects only 53% of the profile distortion. The full proposal beats the
    // vignette-corrected framing on both edge sets, but loses to the actual unshaded fallback.
    let mut jpeg_lens = lens;
    jpeg_lens.warp.as_mut().unwrap().planes = [[1.0212, -0.1272, 0.0424, 0.0, 0.0, 0.0]; 3];
    let reference = profile_geometry_target(&sensor, &jpeg_lens, Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    let (fallback, _, _) = super::proxy::align_cr3_geometry(sensor.clone(), mask.clone(), &reference, None, None);
    let (selected, _, frame) = super::proxy::align_cr3_geometry(sensor, mask, &reference, Some(&lens), Some(&shaded));
    assert!(frame.lens.is_none(), "the full warp is worse than the unshaded fallback");
    let [train_before, train_after, held_before, held_after] = super::proxy::geometry_framed_scores().unwrap();
    assert!(train_after < train_before && held_after < held_before);
    assert_eq!(selected.data, fallback.data);
}

/// Check the full known valid crop, so the RMS cannot hide lost samples behind NaNs.
fn assert_profile_geometry_mask(aligned: &Rgb32f, aligned_mask: &Rgb32f, expected_mask: &Rgb32f) {
    assert_eq!((aligned.width, aligned.height), (expected_mask.width, expected_mask.height));
    assert_eq!((aligned_mask.width, aligned_mask.height), (expected_mask.width, expected_mask.height));
    assert_eq!(aligned.data.len(), expected_mask.data.len());
    assert_eq!(aligned_mask.data.len(), expected_mask.data.len());
    for (i, ((pixel, mask), expected)) in aligned.data.iter().zip(&aligned_mask.data).zip(&expected_mask.data).enumerate() {
        // The barrel warp and inward framing used below keep the entire crop valid.
        assert_eq!(*expected, [0.0; 3], "ground-truth crop must be valid and unclipped at {i}");
        assert!(pixel.iter().all(|v| v.is_finite()), "alignment lost a valid ground-truth sample at {i}");
        assert_eq!(*mask, *expected, "valid aligned pixels must retain the zero clip mask at {i}");
    }
}

/// Forward accepted CR3 geometry through file-local fits, pooled pairs and DNG colour tags,
/// using the same default-cropped sensor samples.
#[test]
fn cr3_profile_geometry_reaches_file_and_pooled_pairs_in_the_default_crop() {
    let mut raw = profile_geometry_raw(&profile_geometry_scene(416, 288), [1.0; 3]);
    raw.format = RawFormat::Cr3;
    let transform = lightcraft_raw::color::camera_transform(&raw, D65);
    assert!(transform.matrix_is_fallback);
    let mut sensor = sensor_proxy(&raw, 2, 384).unwrap();
    assert_eq!((sensor.width, sensor.height), (384, 256));
    sensor.map_in_place(|p| transform.matrix.apply_f32(p));
    let lens = synthetic_profile_lens();
    let mut target = profile_geometry_target(&sensor, &lens, Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    target.map_in_place(|p| p.map(|v| v.powf(0.7)));
    let file = profile_geometry_file(&target, craft_tiff::IfdBuilder::new());
    let (plain, reference, _, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, None).unwrap();
    let (mut aligned, _, _, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, Some(&lens)).unwrap();
    let mut plain_render = plain;
    plain_render.map_in_place(|p| p.map(|v| v.powf(0.7)));
    aligned.map_in_place(|p| p.map(|v| v.powf(0.7)));
    assert!(
        geometry_rms(&aligned, &reference) < geometry_rms(&plain_render, &reference) * 0.3,
        "the file-local route uses the resolved crop-relative correction"
    );
    let error = |pairs: Vec<([f64; 3], [f64; 3])>| {
        let sum: f64 = pairs.iter().map(|(x, y)| transform.matrix.apply(*x).iter().zip(y).map(|(x, y)| (x.powf(0.7) - y).powi(2)).sum::<f64>()).sum();
        sum / pairs.len() as f64
    };
    let plain_samples = profile_samples(&raw, &file, None, None).unwrap();
    let aligned_samples = profile_samples(&raw, &file, None, Some(&lens)).unwrap();
    let tone_error = |samples: &[([f64; 3], f64)]| {
        assert!(!samples.is_empty());
        samples
            .iter()
            .map(|(x, y)| {
                let rgb = transform.matrix.apply(*x).map(|v| v.powf(0.7));
                (luma(rgb) - y).powi(2)
            })
            .sum::<f64>()
            / samples.len() as f64
    };
    assert!(tone_error(&aligned_samples.tone) < tone_error(&plain_samples.tone) * 0.1, "pooled tone samples use the selected geometry");
    let before = error(plain_samples.colour);
    let after = error(aligned_samples.colour);
    assert!(after < before * 0.1, "pooled colour calibration uses the same geometry: {before} -> {after}");
    // Merge / DNG conversion must encode the same calibrated colour as opening the RAW.
    let mut opened = raw.clone();
    let (_, t, look) = starting_colour(&mut opened, &file, None, Some(&lens));
    assert!(look.is_some(), "the synthetic corrected preview supplies a camera look");
    let scale = crate::files::WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata);
    let white = scale.dng_white(&raw.color, lightcraft_raw::color::as_shot_white_xy(&raw));
    let expected_tags = dng_colour(&raw.color, &white, &t, look.as_ref()).unwrap();
    let tags = super::colour::starting_colour_tags_with_correction(&mut raw, &file, Some(&lens)).unwrap();
    assert_eq!(tags, expected_tags, "DNG tags use the resolved correspondence geometry too");

    assert_external_dng_vignette_contract(&raw, &sensor, &lens, &white);
}

/// Apply oriented CR3 geometry once, with white balance applied once, across all EXIF orientations.
#[test]
fn cr3_profile_geometry_shares_orientation_and_applies_white_balance_once() {
    check_cr3_profile_geometry_orientation(false);
}

/// Keep the upstream source-position vignetting correction before CR3 profile geometry.
#[test]
fn cr3_vignetting_precedes_profile_geometry_in_every_orientation() {
    check_cr3_profile_geometry_orientation(true);
}

fn check_cr3_profile_geometry_orientation(vignetted: bool) {
    let mut scene = profile_geometry_scene(416, 288);
    scene.map_in_place(|p| p.map(|v| v * 0.3));
    let mut raw = profile_geometry_raw(&scene, [1.25, 1.0, 0.8]);
    raw.format = RawFormat::Cr3;
    let transform = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    assert!(transform.wb.windows(2).any(|v| (v[0] - v[1]).abs() > 0.01), "the fixture must exercise nonuniform as-shot WB");
    assert!(transform.matrix_is_fallback);
    let mut sensor = sensor_proxy(&raw, 2, 384).unwrap();
    assert_eq!((sensor.width, sensor.height), (384, 256));
    let mut lens = synthetic_profile_lens();
    // A file-owned vignette is applied in full; a database vignette is measured separately below.
    lens.source = lightcraft_develop::LensSource::File;
    if vignetted {
        lens.vignette = Some(lightcraft_develop::EmbeddedVignette {
            k: [1.0, 0.0, 0.0, 0.0, 0.0].into(),
            center: lightcraft_geom::Point::new(0.45, 0.55),
            radius: 0.6,
        });
    }
    super::look_fit::correct_vignetting(&mut sensor, Some(&lens), lightcraft_geom::Orientation::Normal);
    sensor.map_in_place(|p| {
        transform.matrix.apply_f32(std::array::from_fn(|i| p[i] * transform.wb[i] * 2f32.powf(transform.baseline_exposure as f32)))
    });
    let mut target = profile_geometry_target(&sensor, &lens, Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    target.map_in_place(|p| p.map(|v| v.powf(0.7)));
    let to_srgb = lightcraft_color::SRGB.from_xyz().mul(&REC2020.to_xyz());
    let jpeg_range = target
        .data
        .iter()
        .filter(|p| p.iter().all(|v| v.is_finite()))
        .flat_map(|p| to_srgb.apply_f32(*p))
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
    assert!(jpeg_range.0 >= 0.0 && jpeg_range.1 <= 1.0, "the generated reference must not clip: {jpeg_range:?}");
    let file = profile_geometry_file(&target, craft_tiff::IfdBuilder::new());
    for exif in 1..=8 {
        let orientation = lightcraft_geom::Orientation::from_exif(exif);
        raw.orientation = orientation;
        let oriented_lens = lightcraft_pipeline::optics::reorient_lens(&lens, orientation, 384.0, 256.0);
        let (aligned, reference, clipped, _) = proxies(&raw, &file, &transform, PROFILE_PROXY, 0.0, None, Some(&oriented_lens)).unwrap();
        if vignetted && exif == 6 {
            let sensor = without_clipped(&aligned, &clipped).unwrap_or_else(|| aligned.clone());
            let to_camera = transform.matrix.inverse().unwrap();
            let expected = samples_from_proxies(&sensor, &reference, &to_camera).unwrap();
            let samples = profile_samples(&raw, &file, None, Some(&oriented_lens)).unwrap();
            assert!(!expected.colour.is_empty() && !expected.tone.is_empty());
            assert!(
                samples.colour == expected.colour && samples.tone == expected.tone,
                "both pooled inputs keep the source-position vignette of the accepted warp in a rotated crop"
            );

            // The JPEG was generated with half this database gain. Measure it through the normal per-file path.
            let mut database = oriented_lens;
            database.source = lightcraft_develop::LensSource::Database;
            let vignette = database.vignette.as_mut().unwrap();
            let lightcraft_develop::VignettePolynomial::Gain(k) = &mut vignette.k else { panic!("synthetic DNG gain") };
            k[0] *= 2.0;
            let vignette = *vignette;
            let warp_only = lightcraft_develop::EmbeddedLens { vignette: None, ..database };
            let (unshaded, jpeg, mask, frame, _) =
                super::proxy::framed_proxies(&raw, &file, &transform, PROXY, 0.0, None, super::proxy::ProxyLens::PerFile(Some(&warp_only))).unwrap();
            assert!(frame.lens.is_some(), "the lens warp wins before measuring its shading");
            let framing = frame.framing.unwrap();
            let amount = camera_vignetting_amount(&unshaded, &jpeg, &mask, &vignette, frame);
            assert!((0.3..=0.7).contains(&amount), "partially corrected JPEG, measured {amount}");
            let (measured, _, _, _) = super::look_fit::look_proxies(&raw, &file, &transform, None, Some(&database)).unwrap();
            let (w, h) = (unshaded.width, unshaded.height);
            let mut warp = lightcraft_pipeline::optics::Warp::identity(w as f64, h as f64);
            warp.lens = Some(database);
            warp.lens_dist = 1.0;
            for (i, (before, after)) in unshaded.data.iter().zip(&measured.data).enumerate() {
                let (x, y) = framing.source((i % w) as f32 + 0.5, (i / w) as f32 + 0.5, w, h);
                let source = warp.corrected_to_source(lightcraft_geom::Point::new(f64::from(x), f64::from(y)), 1);
                let gain = lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, source, w as f64, h as f64);
                let expected = before.map(|v| v * (1.0 + amount * (gain - 1.0)) as f32);
                assert_eq!(*after, expected, "database shading uses the selected sensor position at pixel {i}");
            }
        }
        let mut no_warp = oriented_lens;
        no_warp.warp = None;
        let (baseline, _, _, _) = proxies(&raw, &file, &transform, PROFILE_PROXY, 0.0, None, Some(&no_warp)).unwrap();
        assert!(
            aligned.data.iter().flatten().zip(baseline.data.iter().flatten()).any(|(a, b)| a.to_bits() != b.to_bits()),
            "orientation {exif}: profile geometry must be accepted with identical vignetting on both routes"
        );
        let mut displayed = aligned.clone();
        displayed.map_in_place(|p| p.map(|v| v.powf(0.7)));
        let rms = geometry_rms(&displayed, &reference);
        assert!(rms < 0.009, "orientation {exif}: WB exactly once and matching frames: {rms}");
        let oriented_target = target.clone().into_oriented(orientation);
        let expected = reference_at(&oriented_target, &aligned);
        assert!(geometry_rms(&displayed, &expected) < 0.009, "orientation {exif}: absolute oriented ground truth");
        // Missing geometry must take the same established CR3 framing path as a rejected profile.
        let (plain, plain_ref, plain_clip, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, None).unwrap();
        let (fallback, fallback_ref, fallback_clip, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, Some(&Default::default())).unwrap();
        assert_eq!(plain.data, fallback.data);
        assert_eq!(plain_ref.data, fallback_ref.data);
        assert_eq!(plain_clip, fallback_clip);
    }
}

/// Sensor, JPEG and clipping samples returned by the diagnostic proxy calls.
type DiagnosticProxy = (Rgb32f, Rgb32f, Vec<bool>, Option<lightcraft_codecs::NamedSpace>);

/// Keep diagnostic TSV fields single-line and reversible, including literal backslashes.
fn diagnostic_tsv_field(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\t', "\\t").replace('\r', "\\r").replace('\n', "\\n")
}

/// Keep the PNG component bounded even when the native input name is already at its filesystem limit.
fn diagnostic_artifact_id(name: &std::ffi::OsStr) -> String {
    lightcraft_denoise_core::hash::sha256_hex(name.as_encoded_bytes())
}

/// Atomically claim an empty directory so a failed or concurrent run cannot alter earlier output.
fn diagnostic_run_dir(root: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(root)?;
    let mut run = 1u64;
    loop {
        let path = root.join(format!("run-{run}"));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => run += 1,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(any(unix, windows))]
#[test]
fn cr3_diagnostics_preserve_distinct_native_filenames() {
    #[cfg(unix)]
    let names = {
        use std::os::unix::ffi::OsStrExt;
        [b"A\x80.CR3", b"A\x81.CR3"].map(|bytes| std::ffi::OsStr::from_bytes(bytes).to_owned())
    };
    #[cfg(windows)]
    let names = {
        use std::os::windows::ffi::OsStringExt;
        [0xd800, 0xd801].map(|unit| std::ffi::OsString::from_wide(&[65, unit, 46, 67, 82, 51]))
    };
    assert_eq!(names[0].to_string_lossy(), names[1].to_string_lossy());
    assert_ne!(diagnostic_artifact_id(&names[0]), diagnostic_artifact_id(&names[1]));
}

/// Preserve missing-proxy cases in the diagnostic TSV without inventing geometry or fit results.
/// `proxies` exposes no rejection reason, so the row records only which call returned `None`.
fn diagnostic_proxies_or_report(
    name: impl AsRef<std::ffi::OsStr>,
    raw: &RawImage,
    profile_warp: bool,
    plain: Option<DiagnosticProxy>,
    chosen: Option<DiagnosticProxy>,
    report: &mut impl std::io::Write,
) -> std::io::Result<Option<(DiagnosticProxy, DiagnosticProxy)>> {
    let name = name.as_ref();
    let status = match (plain, chosen) {
        (Some(plain), Some(chosen)) => return Ok(Some((plain, chosen))),
        (None, Some(_)) => "missing_plain_proxy",
        (Some(_), None) => "missing_chosen_proxy",
        (None, None) => "missing_both_proxies",
    };
    let mut fields = vec![String::new(); 18];
    fields[0] = diagnostic_tsv_field(&name.to_string_lossy());
    fields[1] = diagnostic_tsv_field(raw.metadata.model.as_deref().unwrap_or(""));
    fields[2] = format!("{:?}", raw.orientation);
    fields[3] = profile_warp.to_string();
    fields[15] = status.to_owned();
    fields[16] = "proxies returned None; underlying cause unavailable".to_owned();
    fields[17] = diagnostic_artifact_id(name);
    writeln!(report, "{}", fields.join("\t"))?;
    Ok(None)
}

/// Build a small RGB CR3-shaped raw and embedded JPEG without opening any real photo.
fn diagnostic_proxy_fixture() -> (RawImage, Vec<u8>) {
    let scene = profile_geometry_scene(96, 64);
    let mut raw = profile_geometry_raw(&scene, [1.0; 3]);
    raw.format = RawFormat::Cr3;
    raw.crop = raw.active_area;
    let file = profile_geometry_file(&scene, craft_tiff::IfdBuilder::new());
    (raw, file)
}

/// Exercise the corpus diagnostic's actual proxy-result handling across missing and available inputs.
#[test]
fn cr3_diagnostics_report_missing_proxies_and_continue() {
    let (mut raw, bytes) = diagnostic_proxy_fixture();
    let transform = lightcraft_raw::color::camera_transform(&raw, D65);
    let available = proxies(&raw, &bytes, &transform, PROXY, 0.0, None, None).unwrap();
    // A valid spectral transform does not guarantee a usable sensor proxy. This synthetic
    // single-channel raw lacks a CFA, so the established proxy path deliberately returns None.
    let camera = lightcraft_raw::spectral::find(Some("Canon"), "Canon EOS R8").unwrap();
    raw.color.color_matrix = camera.color_matrix.map(Some);
    raw.color.forward_matrix = camera.forward_matrix.map(Some);
    raw.color.illuminant = [17, 21];
    raw.cpp = 1;
    raw.data = lightcraft_raw::RawData::U16(vec![0; raw.width * raw.height]);
    let calibrated = lightcraft_raw::color::camera_transform(&raw, D65);
    assert!(!calibrated.matrix_is_fallback);
    let missing = proxies(&raw, &bytes, &calibrated, PROXY, 0.0, None, None);
    assert!(missing.is_none());
    let mut report = Vec::new();
    for (plain, chosen, status) in [
        (missing.clone(), missing.clone(), "missing_both_proxies"),
        (missing.clone(), Some(available.clone()), "missing_plain_proxy"),
        (Some(available.clone()), missing, "missing_chosen_proxy"),
    ] {
        assert!(diagnostic_proxies_or_report(status, &raw, true, plain, chosen, &mut report).unwrap().is_none());
    }
    let (plain, chosen) = diagnostic_proxies_or_report("available", &raw, false, Some(available.clone()), Some(available.clone()), &mut report)
        .unwrap()
        .expect("a later usable file must still reach measurement and image export");
    let bits = |image: &Rgb32f| image.data.iter().flatten().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&plain.0), bits(&available.0));
    assert_eq!(chosen.1.data, available.1.data);
    let report = String::from_utf8(report).unwrap();
    let rows: Vec<_> = report.lines().collect();
    assert_eq!(rows.len(), 3, "available proxies must not create an unavailable row");
    for row in rows {
        let fields: Vec<_> = row.split('\t').collect();
        assert_eq!(fields.len(), 18);
        assert_eq!(fields[17], diagnostic_artifact_id(fields[0].as_ref()));
        assert_eq!(fields[0], fields[15], "all three missing cases retain distinct statuses");
        assert!(fields[4..15].iter().all(|v| v.is_empty()), "unavailable metrics, gates and fits stay empty");
        assert_eq!(fields[16], "proxies returned None; underlying cause unavailable");
    }
}

/// Tabs, line endings and literal escape sequences remain distinguishable in the TSV.
#[test]
fn cr3_diagnostics_escape_text_fields_in_missing_rows() {
    let name = "A\tB\nC\rD\\t.CR3";
    let model = "Camera\tmodel\nline\rreturn\\n";
    assert_eq!(diagnostic_tsv_field(name), r"A\tB\nC\rD\\t.CR3");
    assert_eq!(diagnostic_tsv_field(model), r"Camera\tmodel\nline\rreturn\\n");
    let (mut raw, _) = diagnostic_proxy_fixture();
    raw.metadata.model = Some(model.into());
    let mut report = Vec::new();
    assert!(diagnostic_proxies_or_report(name, &raw, false, None, None, &mut report).unwrap().is_none());
    let report = String::from_utf8(report).unwrap();
    assert_eq!(report.lines().count(), 1);
    let fields: Vec<_> = report.trim_end_matches('\n').split('\t').collect();
    assert_eq!(fields.len(), 18);
    assert_eq!(fields[0], diagnostic_tsv_field(name));
    assert_eq!(fields[1], diagnostic_tsv_field(model));
    assert_eq!(fields[15], "missing_both_proxies");
    assert_eq!(fields[16], "proxies returned None; underlying cause unavailable");
}

/// Reusing an output root for missing or incomplete measurements preserves every earlier run.
#[test]
fn cr3_diagnostics_isolate_reruns_and_bound_png_names() {
    let root = crate::tests_xmp::temp_dir("cr3-diagnostic-rerun");
    let previous = diagnostic_run_dir(&root).unwrap();
    let name = format!("{}.CR3", "x".repeat(251));
    let id = diagnostic_artifact_id(name.as_ref());
    let png_name = format!("{id}-chosen.png");
    std::fs::write(previous.join(&png_name), b"previous image").unwrap();
    std::fs::write(previous.join("geometry.tsv"), b"previous report").unwrap();

    let current = diagnostic_run_dir(&root).unwrap();
    let (raw, _) = diagnostic_proxy_fixture();
    let report_path = current.join("geometry.tsv");
    let mut report = std::fs::File::create(&report_path).unwrap();
    assert!(diagnostic_proxies_or_report(&name, &raw, true, None, None, &mut report).unwrap().is_none());
    let row = std::fs::read_to_string(report_path).unwrap();
    assert_eq!(row.trim_end().split('\t').next_back(), Some(id.as_str()));
    assert!(!current.join(&png_name).exists());
    assert_eq!(std::fs::read(previous.join(&png_name)).unwrap(), b"previous image");
    assert_eq!(std::fs::read(previous.join("geometry.tsv")).unwrap(), b"previous report");
    std::fs::remove_dir_all(root).unwrap();
}

/// Opt-in diagnostic only: never opens the app or changes a catalogue. It exports the actual
/// selected correspondences, and reports rejection as rejection rather than decoder success.
#[test]
#[ignore = "explicit local corpus diagnostic; requires LIGHTCRAFT_CR3_DIAGNOSTICS and LIGHTCRAFT_CORPUS"]
fn corpus_cr3_profile_geometry_diagnostics() {
    use std::io::Write;

    let output = std::env::var_os("LIGHTCRAFT_CR3_DIAGNOSTICS").expect("explicit diagnostics require an output directory");
    let corpus = std::path::PathBuf::from(std::env::var_os("LIGHTCRAFT_CORPUS").expect("diagnostics require a corpus"));
    let output = diagnostic_run_dir(std::path::Path::new(&output)).unwrap();
    eprintln!("CR3 diagnostic output: {}", output.display());
    let mut report = std::fs::File::create(output.join("geometry.tsv")).unwrap();
    writeln!(report, "file\tmodel\torientation\tprofile_warp\tgeometry_accepted\tplain_alignment\tchosen_alignment\tplain_structure\tchosen_structure\tplain_pairs\tchosen_pairs\tplain_look\tchosen_look\tframed_gate_scores\toriginal_gate_scores\tstatus\treason\tartifact_id").unwrap();
    let raw_dir = corpus.join("raw");
    let mut paths: Vec<_> = std::fs::read_dir(&raw_dir)
        .unwrap_or_else(|e| panic!("{}: {e}", raw_dir.display()))
        .map(|entry| entry.unwrap_or_else(|e| panic!("{}: {e}", raw_dir.display())).path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("cr3")))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "diagnostic corpus must contain CR3 files");
    for path in paths {
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut raw = lightcraft_raw::decode(&bytes).unwrap();
        let correction = crate::lens_profiles::for_raw(&raw.info(), || lightcraft_meta::extract(&bytes));
        let lens = lens_geometry(&raw.opcodes.list3);
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        let transform = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
        // Compare geometry with identical source-position vignetting on both routes.
        let plain_correction = correction.map(|mut lens| {
            lens.warp = None;
            lens
        });
        let plain = super::look_fit::look_proxies(&raw, &bytes, &transform, lens.as_ref(), plain_correction.as_ref());
        let chosen = super::look_fit::look_proxies(&raw, &bytes, &transform, lens.as_ref(), correction.as_ref());
        let name = path.file_name().unwrap();
        let profile_warp = correction.as_ref().is_some_and(|l| l.warp.is_some());
        let Some((plain, chosen)) = diagnostic_proxies_or_report(name, &raw, profile_warp, plain, chosen, &mut report).unwrap() else {
            continue;
        };
        let framed_scores = super::proxy::geometry_framed_scores();
        let original_scores = if profile_warp { super::proxy::geometry_gate_scores() } else { None };
        let accepted = plain.0.data.iter().flatten().zip(chosen.0.data.iter().flatten()).any(|(a, b)| a.to_bits() != b.to_bits());
        let pairs = |v: &(Rgb32f, Rgb32f, Vec<bool>, Option<lightcraft_codecs::NamedSpace>)| {
            let sensor = without_clipped(&v.0, &v.2).unwrap_or_else(|| v.0.clone());
            collect_pairs(&sensor, &v.1, 0.05, None, false).map_or(0, |v| v.0.len())
        };
        let before = fit_preview(&raw, &bytes, &transform, lens.as_ref(), plain_correction.as_ref(), FitPolicy::StandardPhoto).0.is_some();
        let after = fit_preview(&raw, &bytes, &transform, lens.as_ref(), correction.as_ref(), FitPolicy::StandardPhoto).0.is_some();
        let id = diagnostic_artifact_id(name);
        for (label, image) in [("plain", &plain.0), ("chosen", &chosen.0), ("jpeg", &chosen.1)] {
            let to_srgb = lightcraft_color::SRGB.from_xyz().mul(&REC2020.to_xyz());
            let pixels: Vec<u8> = image
                .data
                .iter()
                .flat_map(|p| {
                    to_srgb.apply_f32(*p).map(|v| {
                        let v = if v.is_finite() { v.max(0.0) } else { 0.0 };
                        let v = if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                        (v.clamp(0.0, 1.0) * 255.0).round() as u8
                    })
                })
                .collect();
            let image = lightcraft_codecs::EncodeImage::new(image.width as u32, image.height as u32, 3, lightcraft_codecs::Samples::U8(&pixels));
            std::fs::write(output.join(format!("{id}-{label}.png")), lightcraft_codecs::encode_png(&image, &Default::default()).unwrap()).unwrap();
        }
        writeln!(
            report,
            "{}\t{}\t{:?}\t{}\t{accepted}\t{:.6}\t{:.6}\t{}\t{}\t{}\t{}\t{before}\t{after}\t{framed_scores:?}\t{original_scores:?}\tmeasured\t\t{id}",
            diagnostic_tsv_field(&name.to_string_lossy()),
            diagnostic_tsv_field(raw.metadata.model.as_deref().unwrap_or("")),
            raw.orientation,
            profile_warp,
            alignment(&plain.0, &plain.1),
            alignment(&chosen.0, &chosen.1),
            structure_agrees(&plain.0, &plain.1),
            structure_agrees(&chosen.0, &chosen.1),
            pairs(&plain),
            pairs(&chosen)
        )
        .unwrap();
    }
}

/// Keep the accepted CR3 framing fallback when a proposed profile warp fails its paired comparison.
#[test]
fn cr3_rejected_profile_preserves_accepted_framing_fallback() {
    let mut raw = profile_geometry_raw(&profile_geometry_scene(416, 288), [1.25, 1.0, 0.8]);
    raw.format = RawFormat::Cr3;
    let transform = lightcraft_raw::color::camera_transform(&raw, D65);
    assert!(transform.matrix_is_fallback);
    let mut sensor = sensor_proxy(&raw, 2, 384).unwrap();
    assert_eq!((sensor.width, sensor.height), (384, 256));
    sensor.map_in_place(|p| {
        transform.matrix.apply_f32(std::array::from_fn(|i| p[i] * transform.wb[i] * 2f32.powf(transform.baseline_exposure as f32)))
    });
    let lens = synthetic_profile_lens();
    let mut target = profile_geometry_target(&sensor, &Default::default(), Cr3Framing { scale: 0.95, offset: [0.006, -0.004] });
    target.map_in_place(|p| p.map(|v| v.powf(0.7)));
    let file = profile_geometry_file(&target, craft_tiff::IfdBuilder::new());
    let original_only = align_profile_geometry(&sensor, &Rgb32f::new(384, 256), &target, &lens, lightcraft_geom::Orientation::Normal);
    assert!(original_only.is_some(), "this moderate wrong-lens proposal clears original-only gates, so the framed guard is necessary");
    let (plain, reference, mask, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, None).unwrap();
    let (fallback, fallback_reference, fallback_mask, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, Some(&lens)).unwrap();
    let mut comparison = plain.clone();
    comparison.map_in_place(|p| p.map(|v| v.powf(0.7)));
    assert!(geometry_rms(&comparison, &reference) < 0.009, "existing framing fallback still aligns this JPEG");
    assert!(
        plain.data.iter().flatten().zip(fallback.data.iter().flatten()).all(|(a, b)| a.to_bits() == b.to_bits()),
        "wrong lens must be rejected before established framing"
    );
    assert_eq!(reference.data, fallback_reference.data);
    assert_eq!(mask, fallback_mask);

    let plain_samples = profile_samples(&raw, &file, None, None).unwrap();
    assert!(!plain_samples.colour.is_empty() && !plain_samples.tone.is_empty());
    let mut correction = lens;
    correction.vignette = Some(lightcraft_develop::EmbeddedVignette {
        k: [0.15, 0.0, 0.0, 0.0, 0.0].into(),
        center: lightcraft_geom::Point::new(0.5, 0.5),
        radius: 0.6,
    });
    correction.source = lightcraft_develop::LensSource::Database;
    let no_warp = lightcraft_develop::EmbeddedLens { warp: None, ..correction };
    let measured = super::look_fit::look_proxies(&raw, &file, &transform, None, Some(&no_warp)).unwrap();
    let rejected = super::look_fit::look_proxies(&raw, &file, &transform, None, Some(&correction)).unwrap();
    assert_eq!(measured.0.data, rejected.0.data, "rejection preserves the database-vignette measurement on the original framing");
    assert_eq!(measured.2, rejected.2);
    let rejected_warp = correction.warp;
    for (case, warp) in [("rejected warp", rejected_warp), ("absent warp", None)] {
        correction.warp = warp;
        let samples = profile_samples(&raw, &file, None, Some(&correction)).unwrap();
        assert!(
            samples.colour == plain_samples.colour && samples.tone == plain_samples.tone,
            "{case} must preserve both original pooled inputs with a nonzero vignette"
        );
    }
}

/// The guarded fit is assessed on real sensor data, never on the JPEG fallback. A corpus
/// download or an unfinished codec cannot make this test claim a successful RAW calibration.
#[test]
fn corpus_cr3_gets_a_framing_aligned_camera_look() {
    let path = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw/cr3-canon-r100-raw.cr3");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
            return;
        }
        Err(e) => panic!("{}: {e}", path.display()),
    };
    let raw = match lightcraft_raw::decode(&bytes) {
        Ok(raw) => raw,
        Err(lightcraft_raw::RawError::Unsupported(why)) => {
            lightcraft_testkit::skip!(Feature, "CR3 sensor decoder: {why}");
            return;
        }
        Err(error) => panic!("CR3 corpus failed to decode: {error}"),
    };
    assert_eq!(raw.format, RawFormat::Cr3);
    assert_eq!(raw.info().developed_size(), (6000, 4000));
    let transform = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    let look = fit_preview(&raw, &bytes, &transform, None, None, FitPolicy::StandardPhoto).0;
    eprintln!("R100 guarded colour fit accepted: {}", look.is_some());
    assert!(look.is_some(), "this R100 corpus photo has enough matching colour after camera-framing alignment");
    let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
    assert!(info.raw && info.relative_wb);
    assert_eq!((info.as_shot_temp, info.as_shot_tint), (6500.0, 0.0));
    assert_eq!(info.camera_tone.is_some(), look.is_some());
}

/// A public sample of `model` (skipped without the corpus) takes its colour from the bundled profile for `model`
/// and passes the acceptance gates with it: the fitted look keeps the profile's matrix and table, which the
/// photo's own fit (the fallback when a profile is rejected) would not.
fn corpus_uses_the_bundled_profile(file: &str, model: &str) {
    let path = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw")
        .join(file);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
            return;
        }
        Err(e) => panic!("{}: {e}", path.display()),
    };
    let (_, json) = crate::camera_profiles::BUNDLED.iter().find(|(m, _)| *m == model).expect("the model is built in");
    let bundled: crate::camera_profiles::CameraProfile = serde_json::from_str(json).unwrap();
    let used = crate::camera_profiles::get(model).expect("a profile for the model");
    assert_eq!(*used, bundled, "a local {model} profile overrides the built-in one; remove it to run this test");
    let mut raw = lightcraft_raw::decode(&bytes).unwrap();
    assert_eq!(raw.metadata.model.as_deref(), Some(model));
    // as the app does (`files.rs`): the camera's own lens warp pairs the sensor with its JPEG (Nikon's in-file
    // distortion for the Z 6II and Z 8), and the lens corrections leave the opcodes before the proxy is binned
    let lens = lens_geometry(&raw.opcodes.list3);
    raw.opcodes.list3.retain(|op| !op.is_lens_correction());
    let transform = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    let look = fit_preview(&raw, &bytes, &transform, lens.as_ref(), None, FitPolicy::StandardPhoto).0.expect("fit accepted");
    let expected = bundled.matrix().mul(&transform.matrix.inverse().unwrap());
    for (row, want) in look.matrix.0.iter().zip(expected.0) {
        for (got, want) in row.iter().zip(want) {
            assert!((got - want).abs() < 1e-12, "the look's matrix is not the profile's: {:?} vs {:?}", look.matrix.0, expected.0);
        }
    }
    assert_eq!(look.hue_sat, bundled.hue_sat, "the look's table is not the profile's");
}

#[test]
fn corpus_a7cr_uses_the_bundled_profile() {
    corpus_uses_the_bundled_profile("arw-sony-a7cr-lossless-l.arw", "ILCE-7CR");
}

#[test]
fn corpus_a99m2_uses_the_bundled_profile() {
    corpus_uses_the_bundled_profile("arw-sony-a99m2.arw", "ILCA-99M2");
}

/// The public Z 6II NEF wasn't one of the photos its bundled profile was fitted to.
#[test]
fn corpus_z6ii_uses_the_bundled_profile() {
    corpus_uses_the_bundled_profile("nef-nikon-z6ii-lossless.nef", "NIKON Z 6_2");
}

/// The public Z 8 NEF (Z 14-24 f/2.8 S) wasn't one of the photos its bundled profile was fitted to.
#[test]
fn corpus_z8_uses_the_bundled_profile() {
    corpus_uses_the_bundled_profile("nef-nikon-z8-lossless.nef", "NIKON Z 8");
}

#[test]
fn corpus_d780_uses_the_bundled_profile() {
    corpus_uses_the_bundled_profile("nef-nikon-d780.nef", "NIKON D780");
}

#[test]
fn corpus_d750_uses_the_bundled_profile() {
    corpus_uses_the_bundled_profile("nef-nikon-d750.nef", "NIKON D750");
}

#[test]
fn corpus_d90_uses_the_bundled_profile() {
    corpus_uses_the_bundled_profile("nef-nikon-d90.nef", "NIKON D90");
}

/// A public D7500 NEF (skipped without the corpus): its look is fitted to its own JPEG and white
/// balance is relative to the as-shot look.
#[test]
fn corpus_nef_gets_a_camera_look() {
    let path = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw/nef-nikon-d7500-lossless14.nef");
    let Ok(bytes) = std::fs::read(&path) else {
        lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
        return;
    };
    let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
    assert!(info.camera_tone.is_some(), "no camera look fitted");
    assert!(info.relative_wb && info.as_shot_temp == 6500.0 && info.as_shot_tint == 0.0);
}

/// The public ILCE-7CR samples (61 MP; skipped without the corpus): lossless compressed L and M and compressed
/// ARW2 all get a look fitted to their own JPEG, not the neutral fallback.
#[test]
fn corpus_a7cr_codings_get_a_camera_look() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    for name in ["arw-sony-a7cr-lossless-l.arw", "arw-sony-a7cr-lossless-m.arw", "arw-sony-a7cr-compressed.arw"] {
        let bytes = match std::fs::read(dir.join(name)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                lightcraft_testkit::skip!(Corpus, "{name} absent");
                continue;
            }
            Err(e) => panic!("{name}: {e}"),
        };
        let (img, info) = crate::files::load_bytes(&bytes, 400).unwrap();
        assert_eq!((img.width, img.height), (400, 267), "{name}: framed in the default crop");
        assert!(info.camera_tone.is_some(), "{name}: no camera look fitted");
        assert!(info.relative_wb && info.as_shot_temp == 6500.0 && info.as_shot_tint == 0.0, "{name}");
    }
}

/// A public DC-FZ1000 II RW2 shot at 4:3 on its 3:2 sensor (skipped without the corpus): the default crop is 4:3
/// while the embedded JPEG shows the whole sensor; the look is still fitted, against the matching part of it.
#[test]
fn corpus_rw2_with_an_in_camera_crop_gets_a_camera_look() {
    let path = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw/rw2-panasonic-fz1000m2-4x3.rw2");
    let Ok(bytes) = std::fs::read(&path) else {
        lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
        return;
    };
    let (img, info) = crate::files::load_bytes(&bytes, 400).unwrap();
    assert_eq!((img.width, img.height), (400, 300), "framed in the in-camera aspect ratio");
    assert!(info.camera_tone.is_some(), "no camera look fitted");
    assert!(info.relative_wb && info.as_shot_temp == 6500.0 && info.as_shot_tint == 0.0);
}

/// Issue #232 (skipped without the corpus): the public ILCE-7RM2 sample's camera JPEG is
/// distortion-corrected, and on its glass façade the fit on all pixels misses the gate
/// (held-out RMS 0.113): it used to open grey with the neutral fallback.
#[test]
fn corpus_arw_with_a_lens_corrected_preview_gets_a_camera_look() {
    let path = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw/arw-sony-a7rm2-12bit-uncompressed.arw");
    let Ok(bytes) = std::fs::read(&path) else {
        lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
        return;
    };
    let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
    assert!(info.camera_tone.is_some(), "no camera look fitted");
}

/// A merged DNG of a raw's camera RGB (issue #965) carries the colour the raw opens with: its tags give the same
/// white balance, colour and brightness as the fitted look at the as-shot white, the look's hue/saturation
/// table and its tone curve; without a look, those of the camera transform.
#[test]
fn dng_colour_renders_like_the_raws_starting_colour() {
    use lightcraft_raw::color::{as_shot_white_of, camera_transform_of};
    let t = camera_transform_of(&ColorData::default(), Xy::new(0.36, 0.37));
    assert!(t.wb.iter().any(|w| (w - 1.0).abs() > 0.1), "a white balance to keep: {:?}", t.wb);
    let look = dro_test_look(&std::array::from_fn(|i| 0.005 * 1.2f32.powi(i as i32)), &|x| 0.95 * x / (x + 0.1));
    let samples = [[0.2, 0.3, 0.1], [0.05, 0.02, 0.4], [0.6, 0.6, 0.6], [0.01, 0.5, 0.03]];
    let render = |m: &Mat3, wb: [f32; 3], ev: f64, c: [f64; 3]| m.apply(std::array::from_fn(|i| c[i] * wb[i] as f64)).map(|v| v * ev.exp2());
    for look in [Some(&look), None] {
        let dng = dng_colour(&ColorData::default(), &crate::files::DngWhite::At(t.white_xy), &t, look).unwrap();
        let back = camera_transform_of(&dng, as_shot_white_of(&dng, None));
        for i in 0..3 {
            assert!((back.wb[i] - t.wb[i]).abs() < 1e-4 * t.wb[i], "{:?} vs {:?}", back.wb, t.wb);
        }
        let m = look.map_or(t.matrix, |l| l.matrix.mul(&t.matrix));
        for c in samples {
            let (want, got) = (render(&m, t.wb, t.baseline_exposure, c), render(&back.matrix, back.wb, dng.baseline_exposure, c));
            assert!(want.iter().zip(got).all(|(a, b)| (a - b).abs() < 1e-5), "{c:?}: {want:?} vs {got:?}");
        }
        assert_eq!(dng.profile.hue_sat_for(1.0), look.and_then(|l| l.hue_sat.clone()));
        let tone = dng.profile.tone_curve.as_ref().and_then(crate::files::dng_tone_curve);
        match look {
            Some(look) => {
                let tone = tone.expect("the look's tone curve");
                let worst =
                    (0..=120).map(|i| 2f32.powf(-10.0 + i as f32 / 12.0)).map(|x| (tone.apply(x) - look.tone.apply(x)).abs()).fold(0.0, f32::max);
                // (the reader resamples a `ProfileToneCurve` at 32 knots: 0.0031 of white at worst here)
                assert!(worst < 4e-3, "{worst}");
            }
            None => assert!(tone.is_none()),
        }
    }
}

/// A fitted tone whose middle segment is far steeper than its neighbours must reach the render and the DNG tags
/// with that jump spread out: a narrow steep segment passes `starting_colour_at` and `dng_colour` unchanged today and
/// renders as a posterised step.
#[test]
fn fitted_tone_steep_segment_is_smoothed() {
    use lightcraft_raw::color::camera_transform_of;

    // A smooth base tone with one knot jumped upward: the segment into the jump is far steeper
    // (elasticity ~14) than the base (~1) and than the segment after it.
    let base = |x: f32| 0.3 * x / (x + 0.18);
    let xs: [f32; 32] = std::array::from_fn(|i| 0.005 * 1.13f32.powi(i as i32));
    let stepped: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let y = base(xs[i]) * if i >= 17 { 5.0 } else { 1.0 };
        [xs[i], y.min(0.95)]
    });
    let fitted_tone = CameraTone::new(stepped).unwrap();
    let fitted = CameraLook { matrix: Mat3::IDENTITY, tone: fitted_tone, hue_sat: None, fitted_tone: None };
    // The fit is accepted unchanged today: the steep segment's elasticity is ~14, far above the smooth base's ~1.
    let elasticity = |w: &[[f32; 2]]| {
        ((f64::from(w[1][1]) + ELASTICITY_BLACK) / (f64::from(w[0][1]) + ELASTICITY_BLACK)).ln() / (f64::from(w[1][0]) / f64::from(w[0][0])).ln()
    };
    let peak = fitted.tone.knots().windows(2).map(elasticity).fold(0.0f64, f64::max);
    assert!(peak > 8.0, "the synthetic curve must reproduce the steep segment: {peak}");
    let smooth_peak =
        stepped.windows(2).filter(|w| !(w[0] == [xs[16], stepped[16][1]] || w[0] == [xs[17], stepped[17][1]])).map(elasticity).fold(0.0f64, f64::max);
    assert!(smooth_peak < 4.0, "away from the jump the base curve is not steep: {smooth_peak}");

    // 1. The render: `starting_colour_at` must not hand the fitted tone through unchanged.
    let t = camera_transform_of(&ColorData::default(), Xy::new(0.36, 0.37));
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 600D", Default::default());
    let fitted_for_render = fitted.clone();
    let (xy, fitted_t, look) = starting_colour_at(
        false,
        &mut raw,
        |_, _| (Some(fitted_for_render), false),
        |_, _| panic!("no monochrome fit after an accepted fit"),
        |_, _| panic!("no dark tone fit after an accepted fit"),
    );
    let _ = (xy, fitted_t);
    // The way this fix is verified may be `starting_colour_at` (module-internal) smoothing the look, or
    // `dng_colour` smoothing it for the tags; the render path is pinned here, and the tags are pinned below.
    let rendered_look = look.expect("the fitted look reaches the render");
    let rendered = rendered_look.tone;
    let rendered_knots = rendered.knots();
    let worst_change = rendered_knots.windows(3).map(|w| (elasticity(&[w[1], w[2]]) - elasticity(&[w[0], w[1]])).abs()).fold(0.0f64, f64::max);
    assert!(
        worst_change < 6.0,
        "a narrow steep segment reaches the render unsmoothed: adjacent-segment elasticity changes by {worst_change} (segment elasticities {:?})",
        rendered_knots.windows(2).map(elasticity).collect::<Vec<_>>()
    );

    // 2. The DNG tags: the render's look, as `starting_colour_tags` hands it to `dng_colour`, carries no steep segment.
    let dng = dng_colour(&ColorData::default(), &crate::files::DngWhite::At(t.white_xy), &t, Some(&rendered_look)).unwrap();
    let tagged =
        crate::files::dng_tone_curve(dng.profile.tone_curve.as_ref().expect("the look's tone curve as tags")).expect("the tagged tone curve");
    let tagged_knots = tagged.knots();
    let tagged_change = tagged_knots.windows(3).map(|w| (elasticity(&[w[1], w[2]]) - elasticity(&[w[0], w[1]])).abs()).fold(0.0f64, f64::max);
    assert!(
        tagged_change < 6.0,
        "a narrow steep segment reaches the DNG tags unsmoothed: adjacent-segment elasticity changes by {tagged_change} (segment elasticities {:?})",
        tagged_knots.windows(2).map(elasticity).collect::<Vec<_>>()
    );
}

/// The look `starting_colour_at` hands the render for a fitted `tone`, and the tags' tone curve read back from it.
fn rendered_and_tagged(tone: CameraTone) -> (CameraTone, lightcraft_raw::profile::ToneCurve) {
    use lightcraft_raw::color::camera_transform_of;

    let t = camera_transform_of(&ColorData::default(), Xy::new(0.36, 0.37));
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 600D", Default::default());
    let fitted = CameraLook { matrix: Mat3::IDENTITY, tone, hue_sat: None, fitted_tone: None };
    let (_, _, look) = starting_colour_at(
        false,
        &mut raw,
        |_, _| (Some(fitted), false),
        |_, _| panic!("no monochrome fit after an accepted fit"),
        |_, _| panic!("no dark tone fit after an accepted fit"),
    );
    let look = look.expect("the fitted look reaches the render");
    let dng = dng_colour(&ColorData::default(), &crate::files::DngWhite::At(t.white_xy), &t, Some(&look)).unwrap();
    let tagged = dng.profile.tone_curve.expect("the look's tone curve as tags");
    (look.tone, tagged)
}

/// The shape of issue #5186: a narrow band (0.020 to 0.031) whose linear slope is about 5.8, flanked by flat
/// segments, every segment well under the elasticity bound of the fits. The band holds `inside` knots of its own
/// (a quantile fit bunches knots where the image has content).
fn spike_tone(inside: usize) -> CameraTone {
    let xs: [f32; 32] = std::array::from_fn(|i| match i {
        0..=15 => 0.020 * 0.8f32.powi(15 - i as i32),
        _ if i < 16 + inside => 0.020 * (0.031f32 / 0.020).powf((i - 15) as f32 / (inside + 1) as f32),
        _ => 0.031 * 1.25f32.powi((i - 16 - inside) as i32),
    });
    let knots: [[f32; 2]; 32] = std::array::from_fn(|i| [xs[i], 0.418 * xs[i].powf(0.6) + 0.0513 * ((xs[i] - 0.020) / 0.011).clamp(0.0, 1.0)]);
    CameraTone::new(knots).unwrap()
}

/// A narrow steep band between flat segments is under the fits' elasticity bound but still posterises: the render
/// and the tags must spread it, keeping the knots away from it where they are.
#[test]
fn fitted_tone_narrow_slope_spike_is_spread() {
    for inside in [0, 1, 3] {
        assert_spike_spread(inside);
    }
}

fn assert_spike_spread(inside: usize) {
    let linear_slope = |w: &[[f32; 2]]| (w[1][1] - w[0][1]) / (w[1][0] - w[0][0]);
    // the steepest linear slope around the band (the toe below it is steep in its own right)
    let max_slope =
        |tone: &CameraTone| tone.knots().windows(2).filter(|w| w[0][0] >= 0.012 && w[1][0] <= 0.06).map(linear_slope).fold(0.0f32, f32::max);
    let fitted = spike_tone(inside);
    assert!(max_slope(&fitted) > 5.0, "the synthetic curve ({inside} knots in the band) must carry the band's steep slope: {}", max_slope(&fitted));
    let (rendered, tagged) = rendered_and_tagged(fitted);
    assert!(
        max_slope(&rendered) < max_slope(&fitted),
        "the band's linear slope ({inside} knots in the band) reaches the render: {}",
        max_slope(&rendered)
    );
    assert!(rendered.knots().windows(2).all(|w| w[1][1] >= w[0][1]), "the smoothed curve stays monotone");
    for (a, b) in fitted.knots().iter().zip(rendered.knots()) {
        assert_eq!(a[0], b[0], "the scene knots do not move");
    }
    assert_eq!(fitted.knots()[0], rendered.knots()[0]);
    assert_eq!(fitted.knots()[31], rendered.knots()[31]);
    // read back as LightCraft does (32 knots over 12 stops), against the tags of the unsmoothed look
    let tagged = crate::files::dng_tone_curve(&tagged).expect("the tagged tone curve");
    let t = lightcraft_raw::color::camera_transform_of(&ColorData::default(), Xy::new(0.36, 0.37));
    let plain = CameraLook { matrix: Mat3::IDENTITY, tone: fitted, hue_sat: None, fitted_tone: None };
    let plain = dng_colour(&ColorData::default(), &crate::files::DngWhite::At(t.white_xy), &t, Some(&plain)).unwrap();
    let plain = crate::files::dng_tone_curve(plain.profile.tone_curve.as_ref().unwrap()).expect("the unsmoothed tone curve");
    assert!(
        max_slope(&tagged) < max_slope(&plain),
        "the band's linear slope ({inside} knots in the band) reaches the DNG tags: {} vs {}",
        max_slope(&tagged),
        max_slope(&plain)
    );
}

/// A smooth camera curve, with no band steeper than its neighbours, keeps its knots in the render, and the tags
/// carry the render's curve sampled densely.
#[test]
fn fitted_tone_smooth_curve_is_unchanged() {
    let knots: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let x = 0.005 * 1.13f32.powi(i as i32);
        [x, 0.8 * x / (x + 0.12)]
    });
    let fitted = CameraTone::new(knots).unwrap();
    let (rendered, tagged) = rendered_and_tagged(fitted);
    assert_eq!(rendered, fitted, "a curve under the bound with no spike passes unchanged");
    let tags = crate::files::dng_tone_curve(&tagged).expect("the tagged tone curve");
    for x in [0.01, 0.05, 0.2, 0.6] {
        assert!((tags.apply(x) - rendered.apply(x)).abs() < 0.003, "the tag follows the render at {x}");
    }
}

/// One wide segment (over two stops, as between sparse knots at a toe or shoulder) that is steeper than its
/// neighbours by more than a narrow spike would be is the curve's own shape, not the posterisation band: it keeps
/// its knots in the render.
#[test]
fn fitted_tone_wide_steeper_segment_is_unchanged() {
    // elasticity 0.4 everywhere but 1.6 over the wide segment 15 (1.6 in natural-log input)
    let mut u = [0.0f64; 32];
    let mut v = [0.005f64.ln(); 32];
    u[0] = 0.004f64.ln();
    for i in 1..32 {
        let (du, elasticity) = if i == 16 { (1.6, 1.6) } else { (0.2, 0.4) };
        u[i] = u[i - 1] + du;
        v[i] = v[i - 1] + elasticity * du;
    }
    let knots: [[f32; 2]; 32] = std::array::from_fn(|i| [u[i].exp() as f32, (v[i].exp() - ELASTICITY_BLACK) as f32]);
    let fitted = CameraTone::new(knots).unwrap();
    let (rendered, _) = rendered_and_tagged(fitted);
    assert_eq!(rendered, fitted, "a wide segment under the bound passes unchanged");
}

/// An ordinary quantile-fitted curve (31 segments of equal width in log input, the toe held at the fits' bound, a
/// steepest mid segment well above its neighbours, a long flat shoulder) is not a #5186 band: the render keeps
/// every knot. Elasticities of the segments, steepest first at the toe, then a mid segment of 3.0 between 1.8s.
#[test]
fn fitted_tone_ordinary_quantile_curve_is_unchanged() {
    let profile = [3.9, 2.5, 1.8, 3.0, 1.8, 1.2, 0.9];
    let mut u = [0.002f64.ln(); 32];
    let mut v = [(0.002f64 + ELASTICITY_BLACK).ln(); 32];
    for i in 1..32 {
        let elasticity = profile.get(i - 1).copied().unwrap_or(0.25);
        u[i] = u[i - 1] + 0.25;
        v[i] = v[i - 1] + elasticity * 0.25;
    }
    let knots: [[f32; 2]; 32] = std::array::from_fn(|i| [u[i].exp() as f32, (v[i].exp() - ELASTICITY_BLACK) as f32]);
    let fitted = CameraTone::new(knots).unwrap();
    let (rendered, _) = rendered_and_tagged(fitted);
    assert_eq!(rendered, fitted, "a curve with ordinary steeper and flatter stretches passes unchanged");
}

/// The merged DNG declares the white balance its source shows, also when the look's matrix doesn't keep white
/// neutral, as fitted looks often don't, and renders at As Shot as the source does. Real ARW merges declared their
/// colour matrix from the look: As Shot about 7000 K / +115 where the ARWs show 4800 K / +8.
#[test]
fn dng_colour_declares_the_white_balance_the_source_shows() {
    use crate::files::DngWhite;
    use lightcraft_raw::color::{as_shot_white_of, camera_transform_of, wb_multipliers};
    let tags = ColorData::default();
    let as_shot = [2.5039f32, 1.0, 1.5078];
    let t = camera_transform_of(&tags, as_shot_white_of(&tags, Some(as_shot)));
    let mut look = dro_test_look(&std::array::from_fn(|i| 0.005 * 1.2f32.powi(i as i32)), &|x| 0.95 * x / (x + 0.1));
    look.matrix = Mat3([[1.75, -0.4, -0.2], [-0.2, 1.35, -0.2], [0.05, -0.3, 1.3]]);
    let tint = look.matrix.apply([1.0; 3]);
    assert!((tint[0] - tint[1]).abs() > 0.1, "a look that tints white: {tint:?}");
    let renders_as_shot = |dng: &ColorData| {
        let r = camera_transform_of(dng, as_shot_white_of(dng, None));
        assert!(r.wb.iter().zip(t.wb).all(|(a, b)| (a - b).abs() < 1e-4 * b), "{:?} vs {:?}", r.wb, t.wb);
        let m = look.matrix.mul(&t.matrix);
        for c in [[0.2, 0.3, 0.1], [0.05, 0.02, 0.4], [0.6, 0.6, 0.6]] {
            let want = m.apply(std::array::from_fn(|i| c[i] * t.wb[i] as f64)).map(|v| v * t.baseline_exposure.exp2());
            let got = r.matrix.apply(std::array::from_fn(|i| c[i] * r.wb[i] as f64)).map(|v| v * dng.baseline_exposure.exp2());
            assert!(want.iter().zip(got).all(|(a, b)| (a - b).abs() < 1e-4), "{c:?}: {want:?} vs {got:?}");
        }
    };
    // a white the source's scale shows (Sony's presets, the relative scale's 6500 K / 0)
    for xy in [lightcraft_color::cct::temp_tint_to_xy(5600.0, 3.0), lightcraft_color::cct::temp_tint_to_xy(6500.0, 0.0)] {
        let dng = dng_colour(&tags, &DngWhite::At(xy), &t, Some(&look)).unwrap();
        let back = as_shot_white_of(&dng, None);
        assert!((back.x - xy.x).abs() < 1e-6 && (back.y - xy.y).abs() < 1e-6, "as shot {back:?}, shown {xy:?}");
        renders_as_shot(&dng);
    }
    // a camera with measured matrices (the ILCE-7M3): every white read through them, as for the source
    let camera = lightcraft_raw::spectral::find(Some("SONY"), "ILCE-7M3").expect("a covered camera");
    let mut model = tags.clone();
    assert!(camera.fill(&mut model));
    let shown = lightcraft_raw::spectral::as_shot_white_through(camera, &tags, Some(as_shot)).unwrap();
    let dng = dng_colour(&tags, &DngWhite::Matrices(Box::new(model.clone())), &t, Some(&look)).unwrap();
    let back = as_shot_white_of(&dng, None);
    assert!((back.x - shown.x).abs() < 1e-5 && (back.y - shown.y).abs() < 1e-5, "as shot {back:?}, shown {shown:?}");
    for w in [Xy::new(0.3127, 0.329), Xy::new(0.4476, 0.4074), Xy::new(0.3457, 0.3585)] {
        let (a, b) = (wb_multipliers(&model, w), wb_multipliers(&dng, w));
        assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6 * a), "{w:?}: {a:?} vs {b:?}");
    }
    renders_as_shot(&dng);
}

/// Photo Merge gives a panorama the white balance of its frames' vendor multipliers (issue #1144). A raw without
/// colour matrices (CR2, NEF…) is merged with the tags above, whose neutral is that white balance already: taking
/// it from the multipliers again leaves the merged DNG rendering as the tags do.
#[test]
fn a_merges_white_balance_from_the_multipliers_is_the_one_the_starting_colour_tags_have() {
    use lightcraft_raw::color::{as_shot_white_of, camera_transform_of};
    for (model, multipliers) in [("Canon EOS 6D Mark II", [2.0, 1.0, 1.5]), ("Canon EOS 600D", [1.9, 1.0, 1.7])] {
        let mut raw = raw_of(RawFormat::Cr2, "Canon", model, Default::default());
        raw.wb_multipliers = Some(multipliers);
        let tags = starting_colour_tags(&mut raw, &[]).expect("tags for a raw without colour matrices");
        let neutral = tags.as_shot_neutral.expect("the tags carry the as-shot white balance");
        // the reciprocal of the multipliers, up to the scale a neutral is given in
        let scale = neutral[1] * multipliers[1] as f64;
        for i in 0..3 {
            assert!((neutral[i] * multipliers[i] as f64 - scale).abs() < 1e-3, "{model}: {neutral:?} vs 1 / {multipliers:?}");
        }
        let mut merged = lightcraft_merge::FrameColor::Camera(Box::new(tags.clone()));
        merged.set_as_shot_multipliers(multipliers);
        let lightcraft_merge::FrameColor::Camera(merged) = merged else { panic!("camera colour") };
        let (a, b) = (camera_transform_of(&tags, as_shot_white_of(&tags, None)), camera_transform_of(&merged, as_shot_white_of(&merged, None)));
        for i in 0..3 {
            assert!((a.wb[i] - b.wb[i]).abs() < 1e-4 * a.wb[i], "{model}: {:?} vs {:?}", a.wb, b.wb);
        }
        for (ra, rb) in a.matrix.0.iter().zip(b.matrix.0) {
            assert!(ra.iter().zip(rb).all(|(x, y)| (x - y).abs() < 1e-4), "{model}: {:?} vs {:?}", a.matrix, b.matrix);
        }
        assert_eq!(a.baseline_exposure, b.baseline_exposure);
    }
}

/// A look with tone curve `f` at knots `xs` and a colour model and chroma curve to keep.
fn dro_test_look(xs: &[f32; 32], f: &dyn Fn(f32) -> f32) -> CameraLook {
    CameraLook {
        matrix: Mat3([[1.6, -0.4, -0.2], [-0.2, 1.4, -0.2], [0.0, -0.3, 1.3]]),
        tone: CameraTone::new(xs.map(|x| [x, f(x)])).unwrap().with_chroma([1.3, 1.2, 1.1, 1.0, 1.0, 0.9, 0.6, 0.3]).unwrap(),
        hue_sat: Some(HsvTable { hue_divisions: 4, sat_divisions: 2, val_divisions: 1, data: vec![[5.0, 1.1, 1.0]; 8], srgb_value: false }),
        fitted_tone: None,
    }
}

/// `fixed` (from `fitted`) is `min(fitted, Sony's DRO-off curve)` at every knot except the
/// second-last, which may stay higher (at most the fitted curve) to keep the shoulder past the
/// last knot below the fitted one; when `dro_off` prepends darker toe knots below `fitted[0][0]`,
/// interior knots of `fitted` may be thinned within [`THIN_TOLERANCE`] while keeping knots `30`
/// and `31` pinned. Nowhere brighter than `fitted`, colour unchanged.
fn assert_lowered(fitted: &CameraLook, fixed: &CameraLook, what: &str) {
    let dro_off = sony_dro_off_tone().unwrap();
    let encoded = |v: f32| v.max(0.0).powf(1.0 / 2.2);
    assert_eq!((fixed.matrix, &fixed.hue_sat, fixed.tone.chroma()), (fitted.matrix, &fitted.hue_sat, fitted.tone.chroma()), "{what}");
    let (fk, ok) = (fixed.tone.knots(), fitted.tone.knots());
    assert_eq!(fk[30][0], ok[30][0], "{what}: knot 30 x pinned");
    assert_eq!(fk[31][0], ok[31][0], "{what}: knot 31 x pinned");
    for (i, k) in fk.iter().enumerate() {
        let fitted_y = fitted.tone.apply(k[0]);
        let lowered = fitted_y.min(dro_off.apply(k[0]));
        if i == 30 {
            assert!(k[1] >= lowered - 1e-6 && k[1] <= fitted_y + 1e-6, "{what}: knot {i} {} not in {lowered}..={fitted_y}", k[1]);
        } else {
            assert!((k[1] - lowered).abs() < 1e-5, "{what}: knot {i} at {} is {} vs {lowered}", k[0], k[1]);
        }
    }
    for (i, own) in ok.iter().enumerate().take(30) {
        let target = own[1].min(dro_off.apply(own[0]));
        let change = (encoded(fixed.tone.apply(own[0])) - encoded(target)).abs();
        assert!(change <= THIN_TOLERANCE + 1e-4, "{what}: original knot {i} at {} drifted by {change}", own[0]);
    }
    assert!(at_most(&fixed.tone, &fitted.tone), "{what}: brighter than the fitted curve somewhere");
    // the same check spelled out, from deep shadows to far past the last knot (the shoulder)
    for i in 0..=2400 {
        let x = 0.001 * 1.005f32.powi(i);
        assert!(fixed.tone.apply(x) <= fitted.tone.apply(x) + 1e-5, "{what} at {x}: {} > {}", fixed.tone.apply(x), fitted.tone.apply(x));
    }
    // V5's shoulder stays below the fitted curve unconditionally as well (`dro_off` constrains
    // knot 30 to both the V1-V4 and V5 shoulder bounds; issue #1632).
    assert!(v5_below(&fixed.tone, &fitted.tone), "{what}: brighter than the fitted curve under V5");
}

/// Whether `a`'s V5 curve is nowhere brighter than `b`'s, from deep shadows to far past the last knot.
fn v5_below(a: &CameraTone, b: &CameraTone) -> bool {
    (0..=2400).all(|i| {
        let x = 0.001 * 1.005f32.powi(i);
        a.apply_rolloff(x) <= b.apply_rolloff(x) + 1e-5
    })
}

/// Issue #244: Sony's Dynamic Range Optimizer lifts the camera JPEG's shadows, not the raw's. A
/// look fitted to such a JPEG keeps its colour (matrix, hue/saturation table, chroma curve) and
/// its curve is lowered to Sony's without DRO wherever that is darker, never raised.
#[test]
fn a_dro_look_keeps_its_colour_and_is_lowered_to_the_dro_off_tone() {
    let dro_off = sony_dro_off_tone().expect("the built-in curve is valid");
    // the curve itself: black stays black, increasing, mid-grey where cameras put it (L* 50–75)
    assert_eq!(dro_off.apply(0.0), 0.0);
    let mut previous = 0.0;
    for i in 1..200 {
        let y = dro_off.apply(i as f32 * 0.005);
        assert!(y > previous && y < 1.0, "{i}: {y}");
        previous = y;
    }
    assert!((0.18..0.48).contains(&dro_off.apply(0.18)), "{}", dro_off.apply(0.18));
    let xs: [f32; 32] = std::array::from_fn(|i| 0.006 * 1.13f32.powi(i as i32));
    // a JPEG with lifted shadows: the curve comes down to Sony's, colour and chroma curve stay
    let lifted = dro_test_look(&xs, &|x| dro_off.apply(x).powf(0.8));
    let fixed = with_dro_off_tone(lifted.clone());
    assert_lowered(&lifted, &fixed, "lifted");
    assert!(fixed.tone.apply(0.02) < 0.85 * lifted.tone.apply(0.02));
    // a camera that maps raw values darker than Sony's curve keeps its own curve exactly
    let darker = dro_test_look(&xs, &|x| 0.7 * dro_off.apply(x));
    assert_eq!(with_dro_off_tone(darker.clone()).tone, darker.tone);
    // crossing curves: the lower of the two at the knots, still a valid increasing curve
    let crossing = dro_test_look(&xs, &|x| (dro_off.apply(x) * (0.6 + x)).min(0.95));
    assert_lowered(&crossing, &with_dro_off_tone(crossing.clone()), "crossing");
}

/// Past its last knot a camera curve continues as a shoulder whose rate comes from its last two
/// knots. Lowering the second-last knot more than the last steepened that shoulder: the curve
/// fitted to the CC0 NEX-5T sample (raw.pixls.us, DRO Auto) went from 0.740 to 0.843 at scene
/// luminance 0.63, brighter than before. The lowered curve must stay at or below the fitted one
/// through the shoulder, on that curve and on many others.
#[test]
fn the_lowered_curve_stays_below_the_fitted_one_past_its_last_knot() {
    let nex5t: [[f32; 2]; 32] = [
        [0.014948029, 0.017424058],
        [0.018395446, 0.023981506],
        [0.021539066, 0.030581286],
        [0.024555191, 0.0374646],
        [0.027602654, 0.044408206],
        [0.030193308, 0.049894042],
        [0.03261828, 0.055907387],
        [0.034544908, 0.06156683],
        [0.03669959, 0.06814718],
        [0.039161213, 0.075263545],
        [0.04173663, 0.0830011],
        [0.044166446, 0.088166036],
        [0.04682434, 0.095398724],
        [0.049544845, 0.1027153],
        [0.05235826, 0.11173598],
        [0.05497513, 0.119017586],
        [0.057503678, 0.12616614],
        [0.059836045, 0.13521175],
        [0.062677935, 0.14601946],
        [0.06599234, 0.15573128],
        [0.069809504, 0.16883339],
        [0.0755404, 0.1854325],
        [0.08250754, 0.20684941],
        [0.089204684, 0.23466235],
        [0.09650368, 0.25805998],
        [0.102161564, 0.27849936],
        [0.107812546, 0.29706743],
        [0.11410169, 0.31379074],
        [0.12000221, 0.33262977],
        [0.12776275, 0.35407156],
        [0.1387929, 0.38362882],
        [0.19492775, 0.43935108],
    ];
    let fitted = CameraLook { tone: CameraTone::new(nex5t).unwrap(), ..dro_test_look(&std::array::from_fn(|i| 0.01 + i as f32 * 0.01), &|x| x) };
    let fixed = with_dro_off_tone(fitted.clone());
    assert_lowered(&fitted, &fixed, "NEX-5T");
    assert!((fitted.tone.apply(0.63) - 0.7405).abs() < 1e-3 && fixed.tone.apply(0.63) <= fitted.tone.apply(0.63));
    assert_ne!(fixed.tone, fitted.tone, "the lifted mid-tones still come down");
    // A flat last segment whose penultimate knot sits slightly above Sony's DRO-off curve while its
    // last knot sits below must keep its flat slope so V5 `apply_rolloff` never brightens highlights.
    let mut flat_tail: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let x = 0.01 * (0.38 / 0.01f32).powf(i as f32 / 29.0);
        [x, (0.73 * (x / 0.38)).min(0.73)]
    });
    flat_tail[30] = [0.3861, 0.74];
    flat_tail[31] = [0.39, 0.74];
    let flat_fitted =
        CameraLook { tone: CameraTone::new(flat_tail).unwrap(), ..dro_test_look(&std::array::from_fn(|i| 0.01 + i as f32 * 0.01), &|x| x) };
    let flat_fixed = with_dro_off_tone(flat_fitted.clone());
    assert_lowered(&flat_fitted, &flat_fixed, "flat-tail");
    assert!(
        flat_fixed.tone.apply_rolloff(1.56) <= flat_fitted.tone.apply_rolloff(1.56) + 1e-5,
        "V5 shoulder brightened on flat tail: {} > {}",
        flat_fixed.tone.apply_rolloff(1.56),
        flat_fitted.tone.apply_rolloff(1.56)
    );
    // curves that end at all kinds of scene luminances, slopes and heights relative to Sony's
    let dro_off = sony_dro_off_tone().unwrap();
    let mut seed = 0x9e37_79b9_u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from((seed >> 16) as u16) / 65536.0
    };
    for case in 0..300 {
        let (start, span) = (0.002 + 0.03 * next(), 1.05 + 0.15 * next());
        let xs: [f32; 32] = std::array::from_fn(|i| start * span.powi(i as i32));
        let (lift, gain, top) = (0.5 + 0.6 * next(), 0.6 + 0.8 * next(), next());
        // brighter or darker than Sony's, with a last knot sometimes lowered less than the one before
        let f = |x: f32| (gain * dro_off.apply(x).powf(lift) + top * 0.2 * (x / xs[31]).powi(8)).min(0.995);
        let mut ys = xs.map(f);
        for i in 1..32 {
            ys[i] = ys[i].max(ys[i - 1]);
        }
        let Some(tone) = CameraTone::new(std::array::from_fn(|i| [xs[i], ys[i]])) else { continue };
        let fitted = CameraLook { tone, ..dro_test_look(&std::array::from_fn(|i| 0.01 + i as f32 * 0.01), &|x| x) };
        assert_lowered(&fitted, &with_dro_off_tone(fitted.clone()), &format!("case {case}"));
    }
}

/// Issue #244 (skipped without the corpus): the public ILCE-7RM2 sample (Standard creative
/// style) was shot with DRO Auto, so its curve comes down to Sony's without DRO in the shadows the
/// camera lifted; the ILCE-7M4 sample (DRO Auto, Vivid) has deeper shadows than that curve and
/// keeps them, only its brighter highlights come down. Both keep the colour fitted to their
/// JPEGs. The ILCE-7M3 sample (DRO off) keeps its own fit.
#[test]
fn corpus_arw_with_dro_is_lowered_to_the_dro_off_tone() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    let samples = [
        ("arw-sony-a7rm2-12bit-uncompressed.arw", true, [0.01, 0.05, 0.1]),
        ("arw-sony-a7m4-14bit.arw", true, [0.3, 0.4, 0.5]),
        ("arw-sony-a7m3-compressed.arw", false, [0.0; 3]),
    ];
    for (name, dro, lowered) in samples {
        let path = dir.join(name);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
                continue;
            }
            Err(e) => panic!("{}: {e}", path.display()),
        };
        assert_eq!(lightcraft_raw::embedded_preview_dynamic_range_optimized(&bytes), Some(dro), "{name}");
        let mut raw = lightcraft_raw::decode(&bytes).unwrap();
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        let transform = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
        let look = fit_preview(&raw, &bytes, &transform, None, None, FitPolicy::StandardPhoto).0.expect("a camera look");
        // the look fitted to the JPEG, as before this change
        let (sensor, reference, clipped, _) = proxies(&raw, &bytes, &transform, PROXY, 0.0, None, None).unwrap();
        let profile = raw.metadata.model.as_deref().and_then(crate::camera_profiles::get);
        let colour = profile.as_ref().and_then(|p| Some((p.matrix().mul(&transform.matrix.inverse()?), p.hue_sat.clone())));
        let fitted = fit_look(&sensor, &reference, &clipped, colour).unwrap();
        if dro {
            assert_lowered(&fitted, &look, name);
            // the Sony DRO samples' lowered curves stay below their fitted ones under V5 as well
            assert!(v5_below(&look.tone, &fitted.tone), "{name}: brighter than the fitted curve under V5");
            for x in lowered {
                assert!(look.tone.apply(x) < 0.95 * fitted.tone.apply(x), "{name} at {x}: {} vs {}", look.tone.apply(x), fitted.tone.apply(x));
            }
        } else {
            assert_eq!((look.matrix, &look.hue_sat, look.tone), (fitted.matrix, &fitted.hue_sat, fitted.tone), "{name}");
        }
        let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
        assert_eq!(info.camera_tone, Some(look.tone), "{name}");
    }
}

/// Issue #232: an ILCE-7RM2 camera JPEG is lens-corrected ("Distortion Comp.: Auto"), so on a
/// façade of window frames the raw and its JPEG are a pixel or two apart. The colours agree
/// everywhere away from the edges, and the look must still be found there.
#[test]
fn fits_a_slightly_misaligned_camera_jpeg_away_from_edges() {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let (w, h, block, shift) = (96, 64, 8, 2);
    // Patches of 8×8 pixels, alternately dark and bright (frames and panes), varied in colour.
    let scene = |x: usize, y: usize| -> [f32; 3] {
        let (bx, by) = (x / block, y / block);
        let ev = if (bx + by) % 2 == 0 { 0.04 + (bx % 3) as f32 * 0.01 } else { 0.3 + (by % 4) as f32 * 0.08 };
        [ev * (0.7 + ((bx * 7 + by * 3) % 11) as f32 * 0.05), ev, ev * (0.7 + ((bx * 5 + by) % 13) as f32 * 0.04)]
    };
    let camera = |p: [f32; 3]| {
        let q = known.apply_f32(p);
        let y = luminance_2020(q);
        q.map(|v| v * (1.0 - (-2.5 * y).exp()) / y)
    };
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = sensor.clone();
    for y in 0..h {
        for x in 0..w {
            sensor.data[y * w + x] = scene(x, y);
            // The JPEG shows the scene `shift` pixels to the right of where the raw has it.
            reference.data[y * w + x] = camera(scene(x.saturating_sub(shift), y));
        }
    }
    let fit = fit_pairs(&sensor, &reference).expect("look fitted away from the misaligned edges");
    // The look itself is right: on the aligned scene it reproduces the camera.
    let tone = ToneMap::camera(&fit.tone, 0.0, 0.0, 0.0);
    let (mut error, mut n) = (0.0, 0);
    for y in 0..h {
        for x in 0..w {
            let p = displayed(fit.matrix.apply(scene(x, y).map(f64::from)), &tone);
            let t = camera(scene(x, y));
            error += (0..3).map(|c| (p[c] - f64::from(t[c])).powi(2)).sum::<f64>();
            n += 3;
        }
    }
    assert!((error / n as f64).sqrt() < 0.03, "{}", (error / n as f64).sqrt());
    // Unrelated colours stay rejected away from edges too (covered below); a flat JPEG as well.
    reference.data.fill([0.2; 3]);
    assert!(fit_pairs(&sensor, &reference).is_none());
}

/// X-Trans and 16-bit Bayer RAFs use the same fixed fit at thumbnail and export sizes.
/// The X-T20 fails the gates on all pixels (held-out RMS 0.114 against 0.10) and passes away
/// from edges (0.056, issue #232), so it is fitted too. Skips cleanly without these CC0
/// corpus files.
#[test]
fn corpus_raf_colour_and_white_balance() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    // (the GFX100S shares the GFX 100's measured sensor, so its white balance is in Kelvin through those
    // matrices; the X-T2 and X-T20 have none but read Kelvin from the RAF's own Illuminant A / D65 neutral pair, #730)
    for (name, accepted, kelvin) in
        [("raf-fuji-xt2-865.raf", true, true), ("raf-fuji-gfx100s-4503.raf", true, true), ("raf-fuji-xt20-compressed.raf", true, true)]
    {
        let Ok(bytes) = std::fs::read(dir.join(name)) else { continue };
        let header = crate::files::probe_bytes(name, &bytes).unwrap();
        let (_, small) = crate::files::load_bytes(&bytes, 400).unwrap();
        let (_, large) = crate::files::load_bytes(&bytes, 1200).unwrap();
        assert_eq!(small.camera_tone.is_some(), accepted, "{name}");
        assert_eq!(small.camera_tone, large.camera_tone, "{name}: resolution changed the fit");
        assert_eq!(header.as_shot_wb, Some((small.as_shot_temp, small.as_shot_tint)), "{name}");
        assert!(small.raw && small.relative_wb != kelvin && small.legacy_relative_wb == kelvin, "{name}: {small:?}");
        if kelvin {
            assert!(small.as_shot_temp != 6500.0 && (2000.0..50000.0).contains(&small.as_shot_temp), "{name}: {}", small.as_shot_temp);
        } else {
            assert!(small.as_shot_temp == 6500.0 && small.as_shot_tint == 0.0, "{name}");
        }
    }
}

/// Sony ARWs without measured matrices read Kelvin from their white-balance presets
/// (`lightcraft_raw::kelvin_presets`): the ILCE-3500 sample was shot at 5600 K on the camera's Kelvin setting and
/// the ILCE-7S sample on its Shade preset (7500 K on Sony's scale); the SLT-A33's Auto white is within 20 K of its
/// Daylight preset. Header and decode agree. Skips cleanly without these CC0 corpus files.
#[test]
fn corpus_arw_white_balance_in_kelvin_through_the_presets() {
    let dir = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw");
    for (name, kelvin) in [("arw-sony-a3500-5600k.arw", 5600.0), ("arw-sony-a7s-shade.arw", 7500.0), ("arw-sony-a33.arw", 5311.0)] {
        let Ok(bytes) = std::fs::read(dir.join(name)) else {
            eprintln!("skip: {name} absent");
            continue;
        };
        let header = crate::files::probe_bytes(name, &bytes).unwrap();
        let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
        assert_eq!(header.as_shot_wb, Some((info.as_shot_temp, info.as_shot_tint)), "{name}");
        assert!(info.raw && !info.relative_wb && info.legacy_relative_wb, "{name}: {info:?}");
        assert!((info.as_shot_temp - kelvin).abs() <= 20.0 && info.as_shot_tint.abs() <= 2.0, "{name}: {} {}", info.as_shot_temp, info.as_shot_tint);
        let camera = format!("SONY {}", lightcraft_meta::extract(&bytes).model.unwrap_or_default());
        assert!(!lightcraft_catalog::relative_wb_camera("ARW", &camera), "{camera}");
    }
}

#[test]
fn rejects_monochrome_invalid_and_unrelated_previews() {
    let mut sensor = Rgb32f::new(32, 32);
    let mut reference = sensor.clone();
    for (i, p) in sensor.data.iter_mut().enumerate() {
        *p = [0.1 + (i % 13) as f32 * 0.02, 0.15, 0.1];
    }
    reference.data.fill([0.2; 3]);
    assert!(fit_pairs(&sensor, &reference).is_none());
    reference.data.fill([f32::NAN; 3]);
    assert!(fit_pairs(&sensor, &reference).is_none());
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        *src = [0.04 + (i % 11) as f32 * 0.02, 0.05 + (i % 17) as f32 * 0.01, 0.03 + (i % 23) as f32 * 0.01];
        *dst = [0.05 + (i % 7) as f32 * 0.07, 0.05 + (i % 19) as f32 * 0.02, 0.05 + (i % 29) as f32 * 0.01];
    }
    assert!(fit_pairs(&sensor, &reference).is_none());
    sensor.data.fill([0.1, 0.15, 0.12]);
    assert!(fit_pairs(&sensor, &reference).is_none());
    reference.data.truncate(8);
    assert!(fit_pairs(&sensor, &reference).is_none());
}

/// A busy scene whose JPEG is the camera curve of the scene two proxy pixels to the right (a
/// lens-corrected preview): the fitted curve follows the camera's and has no flat steps.
#[test]
fn tone_fit_has_no_steps_on_a_misregistered_jpeg() {
    let camera = |x: f64| 0.6 * x.powf(0.55) / (1.0 + 0.2 * x);
    let (w, h) = (96usize, 64usize);
    let mut seed = 0x2545_f491_u32;
    let mut scene = Vec::with_capacity(w * h);
    for _ in 0..w * h {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        scene.push(0.01 * (5.0 * f64::from(seed >> 8) / f64::from(1u32 << 24)).exp());
    }
    let pairs: Vec<(f64, f64)> =
        (0..h).flat_map(|y| (0..w - 2).map(move |x| (y * w + x, y * w + x + 2))).map(|(i, j)| (scene[i], camera(scene[j]))).collect();
    let curve = fit_tone(pairs).unwrap();
    let mut sorted = scene.clone();
    sorted.sort_by(f64::total_cmp);
    let (lo, hi) = (sorted[sorted.len() / 50], sorted[sorted.len() * 49 / 50]);
    let mut x = lo;
    while x < hi {
        let (a, b) = (curve.apply(x as f32), curve.apply((x * 1.02) as f32));
        assert!(b > a, "flat step at {x}: {a} -> {b}");
        assert!((f64::from(a) / camera(x) - 1.0).abs() < 0.05, "at {x}: {a} vs {}", camera(x));
        x *= 1.02;
    }
}

/// A synthetic photo whose JPEG is the camera look of the scene scaled per pixel by noise of
/// `spread` (a pseudo-random, registration-free stand-in for local tone mapping): the per-bin
/// median recovers the curve, while the JPEG's broadened distribution stretches the quantile fit.
fn noisy_look(spread: f32) -> (Rgb32f, Rgb32f) {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let (w, h) = (96usize, 64usize);
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = sensor.clone();
    let mut seed = 0x9e37_79b9_u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from((seed >> 16) as u16) / 32768.0 - 1.0
    };
    for (src, dst) in sensor.data.iter_mut().zip(&mut reference.data) {
        let ev = 0.05 + (next() + 1.0) * 0.2;
        *src = [ev * (0.8 + (next() + 1.0) * 0.1), ev, ev * (0.8 + (next() + 1.0) * 0.1)];
        let p = known.apply_f32(*src);
        let y = luminance_2020(p);
        let scale = (1.0 - (-2.5 * y).exp()) / y * (1.0 + spread * next());
        *dst = p.map(|v| v * scale);
    }
    (sensor, reference)
}

/// A camera rendering with constant colourfulness (no highlight bleaching) of a colourful scene
/// under a bright neutral sky, whose sensor pixels are clipped: one channel held at the clip
/// level turns the white sky magenta in the raw while the camera JPEG keeps it white. Returns
/// the sensor proxy, the JPEG proxy and the clip mask.
fn clipped_sky_scene() -> (Rgb32f, Rgb32f, Vec<bool>) {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let (w, h) = (96usize, 64usize);
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = sensor.clone();
    let mut clipped = vec![false; w * h];
    let mut seed = 0x2545_f491_u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from((seed >> 16) as u16) / 65536.0
    };
    let camera = |p: [f32; 3]| {
        let y = luminance_2020(p);
        let o = 1.0 - (-2.5 * y).exp();
        p.map(|v| (v * o / y).clamp(0.0, 0.97))
    };
    // the sky: a quarter of the frame, white in the scene and in the JPEG
    let neutral = known.inverse().unwrap().apply_f32([0.32; 3]);
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let scene = if i < w * h / 4 {
            clipped[i] = true;
            let sky = neutral.map(|v| v * (0.8 + 0.4 * next()));
            *dst = camera(known.apply_f32(sky));
            // the green sample clips, red and blue (after white balance) go on rising
            *src = [sky[0] * 1.35, sky[1] * 0.85, sky[2] * 1.4];
            continue;
        } else {
            // colourful foliage, leaves, bark and bright flowers from dark to light
            let ev = 0.02 + next() * 0.4;
            [ev * (0.6 + next() * 0.8), ev, ev * (0.5 + next() * 0.8)]
        };
        *src = scene;
        *dst = camera(known.apply_f32(scene));
    }
    (sensor, reference, clipped)
}

/// Mean colourfulness (distance from neutral of luminance-normalised RGB) of the unclipped
/// pixels rendered with `look`, over that of the camera JPEG, per display-luminance band.
fn colourfulness_ratio(look: &CameraLook, sensor: &Rgb32f, reference: &Rgb32f, clipped: &[bool], band: std::ops::Range<f64>) -> f64 {
    let chroma = |p: [f64; 3]| {
        let y = luma(p);
        p.iter().map(|v| (v / y - 1.0).powi(2)).sum::<f64>().sqrt()
    };
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let (mut rendered, mut camera) = (0.0, 0.0);
    for ((x, y), c) in sensor.data.iter().zip(&reference.data).zip(clipped) {
        let y = y.map(f64::from);
        if *c || !band.contains(&luma(y)) {
            continue;
        }
        rendered += chroma(displayed(look.matrix.apply(x.map(f64::from)), &tone));
        camera += chroma(y);
    }
    rendered / camera
}

/// Clipped sensor pixels are left out of the look's training pairs: a clipped white sky no longer
/// dulls the colour matrix or makes the chroma curve remove colour at the sky's brightness.
#[test]
fn clipped_sky_does_not_dull_the_look() {
    let (sensor, reference, clipped) = clipped_sky_scene();
    let old = fit_pairs(&sensor, &reference).expect("the earlier fit accepts the look");
    let new = fit_look(&sensor, &reference, &clipped, None).expect("look without the clipped pixels");
    let (mid, bright) = (0.1..0.35, 0.35..0.75);
    let old_ratio = (
        colourfulness_ratio(&old, &sensor, &reference, &clipped, mid.clone()),
        colourfulness_ratio(&old, &sensor, &reference, &clipped, bright.clone()),
    );
    let new_ratio = (colourfulness_ratio(&new, &sensor, &reference, &clipped, mid), colourfulness_ratio(&new, &sensor, &reference, &clipped, bright));
    // with the clipped sky in the pairs, the bright colours lose much of their colour
    assert!(old_ratio.1 < 0.8, "earlier fit: colourfulness vs camera {old_ratio:?}, chroma {:?}", old.tone.chroma());
    // without it, the render keeps the camera's colourfulness at every brightness
    for r in [new_ratio.0, new_ratio.1] {
        assert!((0.9..1.1).contains(&r), "colourfulness vs camera {new_ratio:?}, chroma {:?}", new.tone.chroma());
    }
    assert!(new.tone.chroma().iter().all(|k| *k > 0.85), "no colour cut: {:?}", new.tone.chroma());
}

/// When the accepted attempt misses the gates without the clipped pixels (here: too few pixels
/// left), the look fitted on all pixels is kept unchanged.
#[test]
fn clipped_fit_falls_back_to_all_pixels() {
    let (sensor, reference, _) = clipped_sky_scene();
    let all = fit_pairs(&sensor, &reference).unwrap();
    // nearly everything clipped: too few pairs remain, the earlier look is used unchanged
    let mut clipped = vec![true; sensor.data.len()];
    clipped[..100].iter_mut().for_each(|c| *c = false);
    let fallback = fit_look(&sensor, &reference, &clipped, None).expect("the fallback keeps the look");
    assert_eq!((fallback.matrix.0, fallback.tone), (all.matrix.0, all.tone));
    // nothing clipped: the same look as before, exactly
    let none = fit_look(&sensor, &reference, &vec![false; sensor.data.len()], None).unwrap();
    assert_eq!((none.matrix.0, none.tone), (all.matrix.0, all.tone));
    // without clipped pixels the refit keeps the accepted attempt (here: all pixels, own colour, quantile tone)
    let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
    let (_, attempt) = search_ordered(&sensor, &reference, None, TONE_FITS, &check).unwrap();
    assert_eq!(attempt, Attempt { tone: ToneFit::Quantile, profile: false, away_from_edges: false, dark: false });
    assert!(without_clipped(&sensor, &[true; 3]).is_none(), "a mask of another size is ignored");
}

/// A frame whose upper quarter is a pale, unclipped sky: white in the camera's JPEG, with the sensor's channels
/// near their ceiling and a tint the colour matrix leaves in, under colourful foliage.
fn pale_sky_scene() -> (Rgb32f, Rgb32f, Vec<bool>) {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let (w, h) = (96usize, 64usize);
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = sensor.clone();
    let mut seed = 0x2545_f491_u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from((seed >> 16) as u16) / 65536.0
    };
    let camera = |p: [f32; 3]| {
        let y = luminance_2020(p);
        let o = 1.0 - (-2.5 * y).exp();
        p.map(|v| (v * o / y).clamp(0.0, 0.97))
    };
    let white = known.inverse().unwrap().apply_f32([1.5; 3]);
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i < w * h / 4 {
            let level = 0.9 + 0.2 * next();
            *src = [white[0] * level * 1.08, white[1] * level * 0.92, white[2] * level * 1.12];
            *dst = camera([1.5 * level; 3]);
        } else {
            let ev = 0.02 + next() * 0.4;
            *src = [ev * (0.6 + next() * 0.8), ev, ev * (0.5 + next() * 0.8)];
            *dst = camera(known.apply_f32(*src));
        }
    }
    (sensor, reference, vec![false; w * h])
}

/// A file's baseline exposure doesn't change what its fitted look makes of a pale sky. The fit's pairs come from a
/// fixed sensor range, so a baseline gain on the proxy pushed the brightest unclipped pixels out of it: the chroma
/// curve never saw the sky go white in the camera's JPEG and left it tinted (an X-T50 frame, +0.72 EV, rendered
/// its sky 8 b* too blue). The look is fitted and rendered at unit gain; a photo with no look keeps the baseline.
#[test]
fn a_fitted_looks_sky_does_not_depend_on_the_files_baseline_exposure() {
    let (sensor, reference, clipped) = pale_sky_scene();
    let sky = |baseline: f64| {
        let color = lightcraft_raw::ColorData { baseline_exposure: baseline, ..Default::default() };
        let mut raw = raw_of(RawFormat::Raf, "FUJIFILM", "X-T50", color);
        let to_camera = camera_transform(&raw, as_shot_white_xy(&raw)).matrix.inverse().unwrap();
        let (_, t, look) = starting_colour_with(
            &mut raw,
            |_, t| {
                // what `proxies` hands the fit: the sensor with the baseline exposure on it
                let gain = 2f32.powf(t.baseline_exposure as f32);
                let mut scaled = sensor.clone();
                scaled.map_in_place(|p| p.map(|v| v * gain));
                (fit_look(&scaled, &reference, &clipped, None), false)
            },
            |_, _| panic!("a colour JPEG never takes the black-and-white step"),
            |_, _| panic!("an accepted fit takes no dark tone fit"),
        );
        let look = look.expect("the fit accepts the look");
        // The synthetic samples are already in the input space of the fit.
        let matrix = t.matrix.mul(&to_camera);
        let gain = 2f64.powf(t.baseline_exposure);
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        let sky = &sensor.data[..sensor.data.len() / 4];
        let chroma = sky
            .iter()
            .map(|x| {
                let p = displayed(matrix.apply(x.map(|v| f64::from(v) * gain)), &tone);
                let y = luma(p);
                p.iter().map(|v| (v / y - 1.0).powi(2)).sum::<f64>().sqrt()
            })
            .sum::<f64>()
            / sky.len() as f64;
        (chroma, t.baseline_exposure)
    };
    let (plain, _) = sky(0.0);
    let (with_baseline, gain_used) = sky(0.72);
    assert_eq!(gain_used, 0.0, "a fitted look is rendered at unit gain");
    assert!((with_baseline - plain).abs() < 0.01, "sky chroma {with_baseline} with the baseline, {plain} without");

    // no fitted look: the baseline stays
    let color = lightcraft_raw::ColorData { baseline_exposure: 0.72, ..Default::default() };
    let mut raw = raw_of(RawFormat::Raf, "FUJIFILM", "X-T50", color);
    let (_, t, look) = starting_colour_with(&mut raw, |_, _| (None, false), |_, _| None, |_, _| None);
    assert!(look.is_none());
    assert_eq!(t.baseline_exposure, 0.72);
}

/// An imported camera profile without a tone curve keeps the tone of the look fitted to the camera's JPEG
/// (`files::load`), and its render keeps the file's baseline exposure on the sensor. That tone is fitted with the
/// baseline on too ([`starting_colour_at_file_gain`]): fitted at unit gain, it met input 0.72 EV brighter than it
/// was fitted on (an X-T50 frame with a chart-made profile) and the render came out about that much too bright.
#[test]
fn a_kept_tone_is_fitted_with_the_baseline_its_profiles_render_keeps() {
    let (sensor, reference, clipped) = pale_sky_scene();
    let baseline = 0.72;
    let error = |keep_baseline: bool| {
        let color = lightcraft_raw::ColorData { baseline_exposure: baseline, ..Default::default() };
        let mut raw = raw_of(RawFormat::Raf, "FUJIFILM", "X-T50", color);
        let to_camera = camera_transform(&raw, as_shot_white_xy(&raw)).matrix.inverse().unwrap();
        let (_, t, look) = starting_colour_at(
            keep_baseline,
            &mut raw,
            |_, t| {
                // what `proxies` hands the fit: the sensor with the transform's baseline exposure on it
                let gain = 2f32.powf(t.baseline_exposure as f32);
                let mut scaled = sensor.clone();
                scaled.map_in_place(|p| p.map(|v| v * gain));
                (fit_look(&scaled, &reference, &clipped, None), false)
            },
            |_, _| panic!("a colour JPEG never takes the black-and-white step"),
            |_, _| panic!("an accepted fit takes no dark tone fit"),
        );
        let look = look.expect("the fit accepts the look");
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        // the profile's render of the foliage: the file's gain on the sensor, a matrix (here the one the look was
        // fitted with), then the kept tone; against the camera's JPEG
        let gain = 2f64.powf(baseline);
        let matrix = t.matrix.mul(&to_camera);
        let foliage = sensor.data.len() / 4..sensor.data.len();
        let off: f64 = foliage
            .clone()
            .map(|i| {
                let p = displayed(matrix.apply(sensor.data[i].map(|v| f64::from(v) * gain)), &tone);
                (luma(p) / luma(reference.data[i].map(f64::from))).log2().abs()
            })
            .sum();
        off / foliage.len() as f64
    };
    let (kept, unit) = (error(true), error(false));
    assert!(kept < 0.05, "a tone fitted with the baseline renders {kept:.3} stops from the camera's JPEG");
    assert!(unit > 10.0 * kept, "fitted without it: {unit:.3} stops, against {kept:.3}");
}

/// Quantile matching is tried first; the conditional-median fit is the fallback and is used
/// only where the quantile look misses the acceptance gates, so no photo loses its look.
#[test]
fn tone_fit_order_quantile_first_conditional_median_as_fallback() {
    // Clean data: both fits pass, the default order uses the quantile curve (increasing).
    let (sensor, reference) = noisy_look(0.0);
    let default = fit_pairs(&sensor, &reference).expect("clean look");
    let quantile = fit_pairs_ordered(&sensor, &reference, None, &[ToneFit::Quantile]).expect("quantile passes");
    assert_eq!(default.tone, quantile.tone);
    // Noisy data: the quantile fit misses the gates, the conditional median still passes.
    let (sensor, reference) = noisy_look(0.33);
    assert!(fit_pairs_ordered(&sensor, &reference, None, &[ToneFit::Quantile]).is_none(), "quantile alone misses the gates");
    let conditional = fit_pairs_ordered(&sensor, &reference, None, &[ToneFit::ConditionalMedian]).expect("conditional median passes");
    let default = fit_pairs(&sensor, &reference).expect("the fallback keeps the look");
    assert_eq!(default.tone, conditional.tone);
    // The order matters only through the first pass; with the fits swapped the conditional one wins even on clean data.
    let (sensor, reference) = noisy_look(0.0);
    let swapped = fit_pairs_ordered(&sensor, &reference, None, &[ToneFit::ConditionalMedian, ToneFit::Quantile]).unwrap();
    let conditional = fit_pairs_ordered(&sensor, &reference, None, &[ToneFit::ConditionalMedian]).unwrap();
    assert_eq!(swapped.tone, conditional.tone);
}

/// A white sheet filling the frame around a darker subject, as in an ILCE-7M3 burst that posterised: in the sensor
/// proxy the sheet brightens toward the frame's edges (0.18 in the middle, 0.41 at the corners), while the camera JPEG
/// renders the edges darker than its global curve does (its own vignetting or local tone: 2.3 EV at the corners). The
/// brightest scene pixels are then the ones the JPEG renders darker than the sheet's middle. Returns the sensor proxy
/// and the camera JPEG proxy.
fn edge_brightened_sheet() -> (Rgb32f, Rgb32f) {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let (w, h) = (96usize, 64usize);
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = sensor.clone();
    let mut seed = 0x51ed_270b_u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f32::from((seed >> 16) as u16) / 65536.0
    };
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let (dx, dy) = ((i % w) as f32 / (w - 1) as f32 * 2.0 - 1.0, (i / w) as f32 / (h - 1) as f32 * 2.0 - 1.0);
        let r2 = (dx * dx + dy * dy) / 2.0;
        let subject = ((dx + 0.15) / 0.45).powi(2) + (dy / 0.6).powi(2) < 1.0;
        let (y, tint) = if subject {
            // a darker, warm subject (skin, a blanket)
            (0.04 + 0.08 * next(), [1.0 + 0.5 * next(), 0.8, 0.55 + 0.3 * next()])
        } else {
            // the sheet, brighter toward the edges in the raw, with a little colour from the room
            (0.18 * 2f32.powf(1.2 * r2) * (0.95 + 0.1 * next()), [0.85 + 0.3 * next(), 1.0, 0.85 + 0.3 * next()])
        };
        *src = tint.map(|v| v * y / luminance_2020(tint));
        let p = known.apply_f32(*src);
        let l = luminance_2020(p);
        let edges = 2f32.powf(-2.3 * r2);
        *dst = p.map(|v| v * (1.0 - (-2.5 * l).exp()) / l * edges);
    }
    (sensor, reference)
}

/// The conditional-median fallback is refused when its pooling holds a wide scene range at one level: on a frame whose
/// camera JPEG is darker toward the edges, where the raw is brightest, the JPEG's medians fall as the scene brightens,
/// and the pooled curve held everything above the sheet's middle at one grey (a flat top over 1.2 stops on the
/// ILCE-7M3 frames). The quantile look misses the gates there, as on those frames (by 0.04), so the photo gets no
/// full look.
#[test]
fn conditional_median_refuses_a_curve_pooled_over_a_wide_scene_range() {
    let (sensor, reference) = edge_brightened_sheet();
    assert!(fit_pairs_ordered(&sensor, &reference, None, &[ToneFit::Quantile]).is_none(), "the quantile look misses the gates");
    let look = fit_pairs(&sensor, &reference);
    assert!(look.is_none(), "no look from a pooled curve: {:?}", look.map(|l| *l.tone.knots()));

    // The same on luminance pairs alone: the JPEG's median falls by a third over the scene's brighter stop.
    let ramp = |n: usize, f: &dyn Fn(f64) -> f64| -> Vec<(f64, f64)> {
        (0..n).map(|i| 0.02 * 25f64.powf(i as f64 / (n - 1) as f64)).map(|x| (x, f(x))).collect()
    };
    let curve = |x: f64| 1.0 - (-2.5 * x).exp();
    let falling = ramp(4000, &|x| if x < 0.25 { curve(x) } else { curve(0.25) * (0.25 / x).powf(0.6) });
    assert!(fit_tone_conditional(falling).is_none(), "a pooled block over the top 1.0 stop");
    // A short dip (about two bins) still pools into a flat step and the curve is kept, as before.
    let dip = ramp(4000, &|x| if (0.095..0.115).contains(&x) { curve(0.095) * 0.92 } else { curve(x) });
    let tone = fit_tone_conditional(dip).expect("a short pooled step is kept");
    let knots = tone.knots();
    let flat = knots.windows(2).filter(|w| w[1][1] == w[0][1]).count();
    assert!((1..=3).contains(&flat), "the dip pools into one short step: {knots:?}");
}

/// The pooling limit is half a stop between a block's first and last knot: the same five pooled bins are kept when
/// their knots span just under it and refused just over it, so a knot off by one or another limit fails here. It
/// can't tell `>` from `>=`, which only differ at exactly half a stop.
#[test]
fn conditional_median_pooling_limit_is_half_a_stop() {
    let curve = |x: f64| 1.0 - (-2.5 * x).exp();
    // 32 bins of 100 samples, log-spaced over `range` stops. The JPEG falls a little over bins 12-16 (samples
    // 1200-1699), so they pool into one block; the bins on either side stay below and above it, so it takes no more.
    let falling_bins = |range: f64| -> (Vec<(f64, f64)>, f32) {
        let n = 3200;
        let x = |i: usize| 0.05 * 2f64.powf(range * i as f64 / (n - 1) as f64);
        let top = curve(x(1200));
        let pairs =
            (0..n).map(|i| (x(i), if (1200..1700).contains(&i) { top * (1.0 - 1e-4 * (i - 1200) as f64 / 500.0) } else { curve(x(i)) })).collect();
        // a bin's knot is its upper middle sample (`median`), so the block spans the knots of bins 12 and 16
        (pairs, (x(1650) / x(1250)).log2() as f32)
    };
    let (below, span) = falling_bins(0.48 * 3199.0 / 400.0);
    assert!((0.47..0.5).contains(&span), "just under half a stop: {span}");
    let tone = fit_tone_conditional(below).expect("a block over just under half a stop is kept");
    // pooled into one level (the elasticity limit then eases the step's last knot into the rise after it)
    let knots = tone.knots();
    assert!(knots[12..16].iter().all(|k| k[1] == knots[12][1]), "the bins pool into one step: {knots:?}");
    let (above, span) = falling_bins(0.52 * 3199.0 / 400.0);
    assert!((0.5..0.53).contains(&span), "just over half a stop: {span}");
    assert!(fit_tone_conditional(above).is_none(), "a block over just over half a stop is refused");
}

/// The camera look of `scene` (the known matrix of these tests, then a bright camera curve).
fn bright_camera(p: [f32; 3]) -> [f32; 3] {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let q = known.apply_f32(p);
    let y = luminance_2020(q);
    if y <= 0.0 { [0.0; 3] } else { q.map(|v| v * (1.0 - (-4.0 * y).exp()) / y) }
}

/// Mean squared error (all channels, display-linear) of `render` against `target` over `scene`.
fn mean_error(scene: &Rgb32f, target: impl Fn([f32; 3]) -> [f32; 3], render: impl Fn([f64; 3]) -> [f64; 3]) -> f64 {
    let error: f64 = scene
        .data
        .iter()
        .map(|x| {
            let (p, t) = (render(x.map(f64::from)), target(*x));
            (0..3).map(|c| (p[c] - f64::from(t[c])).powi(2)).sum::<f64>()
        })
        .sum();
    error / (3 * scene.data.len()) as f64
}

/// A colourful scene with fine detail everywhere (foliage) whose camera JPEG is lens-corrected:
/// barrel distortion moves the picture by up to about 4 proxy pixels toward the corners, so the
/// detail no longer pairs with itself and no global look passes the gates, on all pixels or
/// away from edges. The partial look still follows the camera's brightness, colourfulness and
/// hues: on the registered scene it is far closer to the camera than the neutral fallback,
/// which renders the scene dark and grey.
#[test]
fn partial_look_when_a_lens_corrected_jpeg_misses_the_gates() {
    let (w, h) = (96usize, 64usize);
    let (sensor, reference) = lens_corrected_foliage();
    assert!(fit_pairs(&sensor, &reference).is_none(), "the full look misses the gates");
    let look = fit_look(&sensor, &reference, &vec![false; w * h], None).expect("a partial look instead of the neutral fallback");
    assert!(look.hue_sat.is_none());
    assert_ne!(look.matrix, Mat3::IDENTITY, "a colourful scene gets the damped matrix");
    // on the registered scene, against what the camera renders
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    let partial = mean_error(&sensor, bright_camera, |x| displayed(look.matrix.apply(x), &tone));
    let fallback = mean_error(&sensor, bright_camera, |x| displayed(x, &neutral));
    assert!(partial < fallback * 0.25, "partial {partial:.5}, neutral fallback {fallback:.5}");
    assert!(tone.apply(0.05) < tone.apply(0.2) && tone.apply(0.2) < tone.apply(0.8));
}

/// The same scene from a camera model with measured spectral matrices: its partial look takes their colour (here the
/// camera's own, [`bright_camera`]'s matrix) instead of the generic colour damped toward the photo's own matrix, with
/// a tone and chroma curve fitted on top, and lands closer to what the camera renders.
#[test]
fn partial_look_takes_the_measured_colour() {
    let (w, h) = (96usize, 64usize);
    let (sensor, reference) = lens_corrected_foliage();
    let measured = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let none = vec![false; w * h];
    let generic = fit_look(&sensor, &reference, &none, None).expect("a partial look");
    let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
    let look = fit_look_with(&sensor, &reference, &none, None, &check, Some(measured)).expect("a partial look in the measured colour");
    assert_eq!(look.matrix, measured);
    assert!(look.hue_sat.is_none());
    let error = |look: &CameraLook| {
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        mean_error(&sensor, bright_camera, |x| displayed(look.matrix.apply(x), &tone))
    };
    let (with, without) = (error(&look), error(&generic));
    assert!(with < without * 0.5, "measured colour {with:.5}, generic {without:.5}");
}

/// A measured colour that misses the partial look's gates costs the photo nothing: [`fit_partial`] gives the generic
/// partial look it would have had without one, not the spectral branch's default tone curve.
#[test]
fn partial_look_keeps_the_generic_colour_when_the_measured_one_misses_the_gates() {
    let (sensor, reference) = lens_corrected_foliage();
    let none = vec![false; sensor.data.len()];
    let generic = fit_look(&sensor, &reference, &none, None).expect("a partial look");
    // a grey that is red minus blue: its brightness doesn't follow the scene's, so no tone curve can fix it
    let wrong = Mat3([[1.0, 0.0, -1.0], [1.0, 0.0, -1.0], [1.0, 0.0, -1.0]]);
    let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
    let partial = fit_partial(&sensor, &reference, &check, Some(wrong)).expect("the generic partial look");
    assert!(partial.matrix != wrong, "the measured colour misses the gates");
    assert_eq!((partial.matrix.0, partial.tone), (generic.matrix.0, generic.tone));
    let look = fit_look_with(&sensor, &reference, &none, None, &check, Some(wrong)).expect("the generic partial look");
    assert_eq!((look.matrix.0, look.tone), (generic.matrix.0, generic.tone));
}

/// [`fit_preview`] (here [`fit_preview_with`] and no camera profile) derives the model's measured colour from the raw
/// and hands it to the partial look: a covered model without a camera profile (the EOS 5D Mark III) whose full look
/// misses the gates opens in exactly that colour. The same file from a model without measured matrices keeps the generic partial
/// look.
#[test]
fn fit_preview_gives_a_covered_models_partial_look_its_measured_colour() {
    // each proxy pixel from 2×2 file pixels: the file's preview is large enough, and the proxy is the scene again
    let (w, h) = (192usize, 128usize);
    let (sensor, reference) = lens_corrected_foliage();
    let at = |image: &Rgb32f, x: usize, y: usize| image.data[(y / 2) * image.width + x / 2];
    let (mut raw, _) = grey_raw_with_jpeg((w, h), |_, _| 0.0, |_, _| 0.0, [1.0; 3]);
    // not a CR3: its search for the camera JPEG's framing can realign the synthetic distortion and pass the full look
    raw.format = RawFormat::Cr2;
    raw.data = lightcraft_raw::RawData::F32((0..w * h).flat_map(|i| at(&sensor, i % w, i / w)).collect());
    raw.metadata.make = Some("Canon".into());
    raw.metadata.model = Some("Canon EOS 5D Mark III".into());
    let srgb = |v: f32| if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    let pixels: Vec<u8> = (0..w * h).flat_map(|i| at(&reference, i % w, i / w).map(|v| (srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8)).collect();
    let bytes = tiff_with_jpeg((w, h), &pixels);
    // no camera profile, whatever this machine's profiles folder holds (a local profile of the model takes the place of this path)
    let transform = camera_transform(&raw, as_shot_white_xy(&raw));
    let measured = measured_colour(&raw, &transform).expect("the EOS 5D Mark III has measured matrices");
    let look = fit_preview_with(&raw, &bytes, &transform, None, None, None, FitPolicy::StandardPhoto).0.expect("a partial look");
    assert_eq!(look.matrix, measured, "the partial look takes the model's measured colour");
    assert!(look.hue_sat.is_none(), "a partial look, not a full one");

    raw.metadata.model = Some("Canon EOS Unknown".into());
    let generic = fit_preview_with(&raw, &bytes, &transform, None, None, None, FitPolicy::StandardPhoto).0.expect("the generic partial look");
    assert_ne!(generic.matrix, measured);
    assert!(generic.hue_sat.is_none());
}

/// A colourful scene with fine detail (foliage) and its camera JPEG ([`bright_camera`]) with barrel distortion.
fn lens_corrected_foliage() -> (Rgb32f, Rgb32f) {
    let (w, h) = (96usize, 64usize);
    let scene = |u: f32, v: f32| -> [f32; 3] {
        let base = 0.1 * (1.0 + 0.6 * (0.05 * u + 0.04 * v).sin());
        let detail = 1.0 + 0.8 * (1.7 * u).sin() * (1.3 * v).sin();
        let y = base * detail;
        [y * (0.6 + 0.5 * (0.07 * u).sin().abs()), y, y * (0.5 + 0.6 * (0.09 * v + 0.03 * u).cos().abs())]
    };
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = sensor.clone();
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            let k = 1.0 + 0.08 * (dx * dx + dy * dy) / (cx * cx);
            sensor.data[y * w + x] = scene(x as f32, y as f32);
            reference.data[y * w + x] = bright_camera(scene(cx + dx * k, cy + dy * k));
        }
    }
    (sensor, reference)
}

fn near_black_scene() -> (Rgb32f, Rgb32f) {
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (input, output)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let y = if i % 60 == 0 { 0.3 + (i % 7) as f32 * 0.01 } else { 0.006 + ((i * 7919) % 6144) as f32 / 6144.0 * 0.075 };
        let rgb = [1.15, 1.0, 0.75];
        *input = rgb.map(|v| v * y / luminance_2020(rgb));
        *output = input.map(|v| v * 0.08);
    }
    (sensor, reference)
}

#[test]
fn a_near_black_scene_gets_tone_without_learning_colour() {
    let (sensor, reference) = near_black_scene();
    assert!(collect_pairs(&sensor, &reference, 0.005, None, false).is_none(), "too few midtones even for the partial look");
    let mut raw = raw_of(RawFormat::Nef, "NIKON CORPORATION", "NIKON D610", Default::default());
    let (_, _, look) = starting_colour_with(
        &mut raw,
        |_, _| (fit_look(&sensor, &reference, &vec![false; sensor.data.len()], None), false),
        |_, _| None,
        |_, _| fit_dark_tone(&sensor, &reference, &vec![false; sensor.data.len()]),
    );
    let look = look.expect("tone from the dark pixels");
    assert_eq!(look.matrix, Mat3::IDENTITY);
    assert!(look.hue_sat.is_none());
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let error = |tone: &ToneMap| {
        sensor.data.iter().zip(&reference.data).map(|(x, y)| (luma(displayed(x.map(f64::from), tone)) - luma(y.map(f64::from))).powi(2)).sum::<f64>()
    };
    assert!(error(&tone) < error(&ToneMap::new(0.0, 0.0, 0.0)) * 0.001);
    assert_eq!(look.tone.apply(0.0), 0.0);
    let mut previous = 0.0;
    for i in 0..10_000 {
        let y = look.tone.apply(i as f32 / 10_000.0);
        assert!(y.is_finite() && y >= previous && y <= 1.0);
        previous = y;
    }
    // Models with spectral matrices keep them before the dark tone is fitted.
    let mut raw = raw_of(RawFormat::Cr2, "Canon", "Canon EOS 600D", Default::default());
    let (_, t, look) = starting_colour_with(
        &mut raw,
        |_, _| (None, false),
        |_, _| None,
        |raw, t| {
            assert!(!t.matrix_is_fallback && lightcraft_raw::color::has_matrix(&raw.color));
            fit_dark_tone(&sensor, &reference, &vec![false; sensor.data.len()])
        },
    );
    assert!(!t.matrix_is_fallback);
    assert_eq!(look.expect("tone on top of spectral colour").matrix, Mat3::IDENTITY);
}

#[test]
fn dark_tone_holdout_never_enters_training() {
    let (sensor, mut reference) = near_black_scene();
    let none = vec![false; sensor.data.len()];
    let original = fit_dark_tone(&sensor, &reference, &none).expect("dark tone");
    // Every pixel clears the wider signal floors. Changing only its held-out third must
    // change the measured error, but cannot change the fitted curve.
    for p in reference.data.iter_mut().step_by(3) {
        *p = p.map(|v| v * 1.03);
    }
    let changed = fit_dark_tone(&sensor, &reference, &none).expect("still clearly better than the fallback");
    assert_eq!(changed.tone, original.tone);
}

#[test]
fn dark_tone_requires_signal_correlation_and_unclipped_highlights() {
    let (sensor, reference) = near_black_scene();
    let none = vec![false; sensor.data.len()];
    let mut unrelated = reference.clone();
    for (i, p) in unrelated.data.iter_mut().enumerate() {
        *p = reference.data[(i * 3571) % reference.data.len()];
    }
    assert!(fit_dark_tone(&sensor, &unrelated, &none).is_none(), "unrelated dark JPEG");
    let mut flat = reference.clone();
    flat.data.fill([0.002; 3]);
    assert!(fit_dark_tone(&sensor, &flat, &none).is_none(), "a quantized flat JPEG cannot teach tone");
    let mut sparse = reference.clone();
    sparse.data.iter_mut().skip(80).for_each(|p| *p = [0.0; 3]);
    assert!(fit_dark_tone(&sensor, &sparse, &none).is_none(), "fewer than 256 usable pairs");
    let mut bright = reference.clone();
    bright.data[0] = [0.95; 3];
    assert!(fit_dark_tone(&sensor, &bright, &none).is_none(), "dark pairs cannot constrain a bright highlight");
    let mut clipped = none;
    clipped[0] = true;
    let original = fit_dark_tone(&sensor, &reference, &clipped).expect("tone without the clipped pixel");
    let mut changed = sensor.clone();
    changed.data[0] = [0.18; 3];
    let look = fit_dark_tone(&changed, &reference, &clipped).expect("the clipped pixel is still closer to its JPEG");
    assert_eq!(look.tone, original.tone, "clipped samples cannot change the fitted curve");
    let mut highlight = reference.clone();
    highlight.data[0] = [0.8; 3];
    assert!(fit_dark_tone(&changed, &highlight, &clipped).is_none(), "the curve cannot darken a clipped highlight away from the JPEG");
    assert!(fit_dark_tone(&sensor, &Rgb32f::new(64, 96), &clipped).is_none(), "mismatched dimensions");
    assert!(fit_dark_tone(&sensor, &reference, &[]).is_none(), "mismatched clip mask");
}

/// An overcast, nearly colourless scene (under 5% of the pixels coloured, so no colour matrix is
/// learnt and the full look is never tried) whose camera renders it two stops brighter than the
/// neutral fallback: the partial look is the tone curve (and chroma curve) alone.
#[test]
fn partial_look_brightens_a_dull_scene_without_learning_colour() {
    let (w, h) = (96usize, 64usize);
    let mut sensor = Rgb32f::new(w, h);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        let ev = 0.01 + (i % 37) as f32 * 0.004;
        let tint = if i % 50 == 0 { 1.3 } else { 1.0 + (i % 5) as f32 * 0.004 };
        *p = [ev * tint, ev, ev * (2.0 - tint)];
    }
    let camera = |p: [f32; 3]| {
        let y = luminance_2020(p);
        p.map(|v| v * (1.0 - (-12.0 * y).exp()) / y)
    };
    let mut reference = sensor.clone();
    reference.map_in_place(camera);
    assert!(fit_pairs(&sensor, &reference).is_none(), "too little colour for the full look");
    let look = fit_look(&sensor, &reference, &vec![false; w * h], None).expect("a partial look");
    assert_eq!(look.matrix, Mat3::IDENTITY, "no colour matrix from a colourless scene");
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    let lightness = |tone: &ToneMap| sensor.data.iter().map(|p| f64::from(tone.apply(luminance_2020(*p)))).sum::<f64>() / sensor.data.len() as f64;
    let target = reference.data.iter().map(|p| f64::from(luminance_2020(*p))).sum::<f64>() / reference.data.len() as f64;
    assert!((lightness(&tone) / target - 1.0).abs() < 0.05, "{} vs {target}", lightness(&tone));
    assert!(lightness(&neutral) < target * 0.6, "the neutral fallback is far darker");
}

/// Paired sensor and camera JPEG proxies for a bright overcast sky with dark branches.
fn bright_sky_scene() -> (Rgb32f, Rgb32f) {
    let (w, h) = (96usize, 64usize);
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    let (mut sensor, mut reference) = (Rgb32f::new(w, h), Rgb32f::new(w, h));
    for (i, (s, r)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i % 10 != 0 {
            // the sky: unclipped, varied, near white in the camera JPEG
            let k = (i * 7919 % 5521) as f32 / 5521.0;
            *s = [0.40 + 0.10 * k; 3];
            *r = [0.91 + 0.04 * k; 3];
        } else {
            // the branches: dark, a few tinted, as the fallback renders them
            let ev = 0.02 + (i % 37) as f32 * 0.0011;
            let tint = if i % 30 == 0 { 1.3 } else { 1.0 };
            *s = [ev * tint, ev, ev * (2.0 - tint)];
            *r = displayed(s.map(f64::from), &neutral).map(|v| v as f32);
        }
    }
    (sensor, reference)
}

/// Per-channel root mean square error of the rendered held-out pairs against the JPEG.
fn held_out_render_error(pairs: &[Pair], map: &ToneMap, matrix: Mat3, encode: impl Fn(f64) -> f64) -> f64 {
    let error = pairs
        .iter()
        .step_by(3)
        .map(|(x, y)| {
            let render = displayed(matrix.apply(*x), map);
            render.into_iter().zip(y).map(|(a, b)| (encode(a) - encode(*b)).powi(2)).sum::<f64>()
        })
        .sum::<f64>();
    (error / (3 * pairs.len().div_ceil(3)) as f64).sqrt()
}

/// For the bright-overcast case from #631, the midtones already match the neutral fallback.
/// The bright retry should bring the sky closer to the JPEG while keeping those midtones.
#[test]
fn a_mostly_bright_frame_gets_its_sky_from_the_bright_pairs() {
    let (sensor, reference) = bright_sky_scene();
    let none = vec![false; sensor.data.len()];
    let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
    let midtones_only = [None, Some(EDGE_CONTRAST)].into_iter().find_map(|e| fit_partial_on(&sensor, &reference, e, &check, true, false, None));
    assert!(midtones_only.is_none(), "on the midtones alone the look is no clear gain");
    let look = fit_look(&sensor, &reference, &none, None).expect("a partial look from the bright pairs");
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    let (midtones, bright) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
    let (sky, _) = super::pairs::bright_tone_pairs(&bright, None);
    let before = held_out_render_error(&sky, &neutral, Mat3::IDENTITY, |v| v);
    let after = held_out_render_error(&sky, &tone, look.matrix, |v| v);
    assert!(after.powi(2) < before.powi(2) * super::pairs::MIN_IMPROVEMENT, "sky RMS {before} to {after}");
    let encode = |v: f64| v.max(0.0).powf(1.0 / 2.2);
    let before = held_out_render_error(&midtones, &neutral, Mat3::IDENTITY, encode);
    let after = held_out_render_error(&midtones, &tone, look.matrix, encode);
    assert!(after <= before + MAX_MIDTONE_LOSS, "midtone RMS {before} to {after}");
}

#[test]
fn a_uniform_bright_sky_keeps_the_neutral_fallback() {
    let (mut sensor, mut reference) = bright_sky_scene();
    let (sensor_sky, reference_sky) = (sensor.data[1], reference.data[1]);
    sensor.data.fill(sensor_sky);
    reference.data.fill(reference_sky);
    let none = vec![false; sensor.data.len()];
    assert!(fit_look(&sensor, &reference, &none, None).is_none(), "a uniform sky cannot constrain a look");
}

#[test]
fn a_sky_with_all_bright_sensor_samples_clipped_keeps_the_neutral_fallback() {
    let (sensor, reference) = bright_sky_scene();
    // A proxy sample is marked clipped when any of the sensor sites it averages clipped.
    let clipped: Vec<_> = reference.data.iter().map(|p| luminance_2020(*p) >= 0.85).collect();
    assert!(fit_look(&sensor, &reference, &clipped, None).is_none(), "a clipped sky cannot train the retry");
}

/// Codex review of #631's bird: the second attempt (with bright pairs) must not buy its sky with
/// the midtones (here darker branches the fallback already renders right, and a dimmer sky), must
/// not darken a clipped sky its bright pairs leave out, and must not take a JPEG pixel clipped in
/// its own encoding for tone evidence.
#[test]
fn the_bright_pairs_attempt_keeps_midtones_clipped_sky_and_clipping() {
    let (w, h) = (96usize, 64usize);
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    // (sky sensor range, share of the sky that is clipped)
    for (case, sky_lo, sky_hi, clipped_share) in [
        ("dim sky", 0.10, 0.20, 0usize),
        ("half the sky clipped", 0.40, 0.50, 2),
        ("clipped sky below brighter unclipped sky", 1.20, 1.40, 2),
        ("a small clipped region", 1.20, 1.40, 9),
    ] {
        let (mut sensor, mut reference) = (Rgb32f::new(w, h), Rgb32f::new(w, h));
        let mut clipped = vec![false; w * h];
        for (i, (s, r)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            if i % 10 != 0 {
                let k = (i * 7919 % 5521) as f32 / 5521.0;
                if clipped_share > 0 && i % clipped_share == 0 {
                    *s = [1.0; 3];
                    clipped[i] = true;
                    *r = [0.93; 3];
                } else {
                    *s = [sky_lo + (sky_hi - sky_lo) * k; 3];
                    *r = [0.91 + 0.04 * k; 3];
                }
            } else {
                let ev = 0.02 + (i % 37) as f32 * 0.0017;
                let tint = if i % 30 == 0 { 1.3 } else { 1.0 };
                *s = [ev * tint, ev, ev * (2.0 - tint)];
                *r = displayed(s.map(f64::from), &neutral).map(|v| v as f32);
            }
        }
        assert!(fit_look(&sensor, &reference, &clipped, None).is_none(), "{case}: the guards must reject the fit and keep the fallback");
    }
    // clipped in the JPEG's sRGB, though no Rec.2020 channel reaches 0.98
    let to_2020 = REC2020.from_xyz().mul(&SRGB.to_xyz());
    let red_clipped = to_2020.apply([1.0, 0.9, 0.8]);
    assert!(red_clipped.iter().all(|v| *v < 0.98) && jpeg_clipped(red_clipped, None), "{red_clipped:?}");
    assert!(!jpeg_clipped(to_2020.apply([0.94, 0.93, 0.92]), None), "a bright, unclipped JPEG pixel");
}

/// The camera toe (#1307) in the bright pairs' attempt: a frame that is mostly bright sky, with
/// branches from deep shadow to the midtones that the camera renders through a steep toe. The
/// bright pairs give the curve its sky and the dark pairs its toe, in the same curve; without
/// the dark pairs it runs in a straight line to black and lifts them.
#[test]
fn the_bright_pairs_attempt_follows_the_camera_toe() {
    let (w, h) = (96usize, 64usize);
    let (mut sensor, mut reference) = (Rgb32f::new(w, h), Rgb32f::new(w, h));
    let mut dark = Vec::new();
    for (i, (s, r)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i % 10 != 0 {
            let k = (i * 7919 % 5521) as f32 / 5521.0;
            *s = [0.40 + 0.10 * k; 3];
            *r = [0.91 + 0.04 * k; 3];
        } else {
            // scene luminance 0.004 to 0.1, half of it below the colour pairs' JPEG floor of 0.015
            let y = 0.004 * 25f32.powf((i * 7919 % 4093) as f32 / 4093.0);
            let rgb = [0.8 + (i % 11) as f32 * 0.04, 1.0, 0.8 + (i % 17) as f32 * 0.025];
            *s = rgb.map(|v| v * y / luminance_2020(rgb));
            let display = 3.0 * y * (y / (y + 0.02)).powi(2);
            *r = s.map(|v| v * display / y);
            if display < 0.015 {
                dark.push(i);
            }
        }
    }
    assert!(dark.len() > 200);
    let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
    let mut without_dark = sensor.clone();
    for &i in &dark {
        without_dark.data[i] = [f32::NAN; 3];
    }
    let with_toe = fit_partial_on(&sensor, &reference, None, &check, true, true, None).expect("a partial look from the bright pairs");
    let straight = fit_partial_on(&without_dark, &reference, None, &check, true, true, None).expect("the same look without the dark pairs");
    let scene = |look: &CameraLook, x: [f32; 3]| look.tone.apply(luma(look.matrix.apply(x.map(f64::from))) as f32);
    let before = held_out_render_error(&check.pairs, &ToneMap::new(0.0, 0.0, 0.0), Mat3::IDENTITY, |v| v);
    for look in [&with_toe, &straight] {
        let after = held_out_render_error(&check.pairs, &ToneMap::camera(&look.tone, 0.0, 0.0, 0.0), look.matrix, |v| v);
        assert!(after < before, "sky RMS {before} to {after}");
    }
    let error = |look: &CameraLook| {
        dark.iter().map(|&i| (scene(look, sensor.data[i]) - luminance_2020(reference.data[i])).abs()).sum::<f32>() / dark.len() as f32
    };
    let (toe, line) = (error(&with_toe), error(&straight));
    assert!(toe < 0.001 && toe < line * 0.5, "deep-shadow luminance error {toe} with the dark pairs, {line} without");
}

/// The bright pairs' held-out third stays out of both curves' training in the camera toe's fit,
/// as the colour pairs' does: it is the bright pairs' attempt's held-out check.
#[test]
fn bright_holdouts_stay_out_of_the_wider_tone_training() {
    let (sensor, reference) = steep_toe_scene();
    let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
    let sky: Vec<Pair> = (0..600)
        .map(|i| {
            let k = (i * 7919 % 601) as f64 / 601.0;
            ([0.30 + 0.10 * k; 3], [0.91 + 0.04 * k; 3])
        })
        .collect();
    let fit = |sky: &[Pair]| {
        let extras = ToneExtras { tone_only: sky, ..ToneExtras::default() };
        fit_tone_choices(ToneFit::Quantile, &pairs, extras, &sensor, &reference, None, |x| x).unwrap().0
    };
    let expected = fit(&sky);
    assert_ne!(expected, fit(&[]), "the bright pairs train the curve");
    let mut changed = sky.clone();
    changed.iter_mut().step_by(3).for_each(|(_, y)| *y = y.map(|v| v * 0.95));
    assert_eq!(fit(&changed), expected, "a held-out bright pair trained the curve");
    changed.iter_mut().skip(1).step_by(3).for_each(|(_, y)| *y = y.map(|v| v * 0.95));
    assert_ne!(fit(&changed), expected, "the training bright pairs train the curve");
}

/// When the neutral fallback already matches the camera JPEG, or the JPEG is unrelated or
/// monochrome, the partial look isn't clearly better and the photo keeps the neutral fallback.
#[test]
fn partial_look_only_when_clearly_better_than_the_neutral_fallback() {
    let (w, h) = (96usize, 64usize);
    let mut sensor = Rgb32f::new(w, h);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        let ev = 0.02 + (i % 41) as f32 * 0.012;
        *p = [ev * (0.7 + (i % 11) as f32 * 0.05), ev, ev * (0.7 + (i % 13) as f32 * 0.045)];
    }
    let none = vec![false; w * h];
    // the camera renders exactly as the neutral fallback: nothing to gain
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    let mut reference = sensor.clone();
    reference.map_in_place(|p| displayed(p.map(f64::from), &neutral).map(|v| v as f32));
    let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
    assert!(fit_partial(&sensor, &reference, &check, None).is_none(), "no clear gain over the fallback");
    // an unrelated picture
    for (i, p) in reference.data.iter_mut().enumerate() {
        *p = [0.05 + (i % 7) as f32 * 0.07, 0.05 + (i % 19) as f32 * 0.02, 0.05 + (i % 29) as f32 * 0.01];
    }
    assert!(fit_look(&sensor, &reference, &none, None).is_none(), "unrelated JPEG");
    // a black-and-white JPEG of the scene
    reference.data.iter_mut().zip(&sensor.data).for_each(|(r, s)| *r = [0.8 * luminance_2020(*s).sqrt(); 3]);
    assert!(fit_look(&sensor, &reference, &none, None).is_none(), "monochrome JPEG");
}

/// A coloured scene whose camera JPEG is black and white: the camera's tone curve applied to the scene's
/// luminance, grey in every pixel.
fn black_and_white_scene() -> (Rgb32f, Rgb32f) {
    let (w, h) = (96usize, 64usize);
    let mut sensor = Rgb32f::new(w, h);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        let ev = 0.01 + (i % 53) as f32 * 0.009;
        *p = [ev * (0.6 + (i % 11) as f32 * 0.08), ev, ev * (0.6 + (i % 13) as f32 * 0.07)];
    }
    let mut reference = sensor.clone();
    reference.map_in_place(|p| [1.0 - (-3.0 * luminance_2020(p)).exp(); 3]);
    (sensor, reference)
}

#[test]
fn black_and_white_jpegs_are_recognised() {
    let (sensor, mut reference) = black_and_white_scene();
    assert!(monochrome(&reference));
    assert!(!monochrome(&sensor), "a colour JPEG");
    // a few coloured pixels (JPEG noise) are allowed, one in a hundred is colour
    let n = reference.data.len();
    reference.data.iter_mut().take(n / 1000).for_each(|p| p[0] += 0.05);
    assert!(monochrome(&reference));
    reference.data.iter_mut().take(n / 100).for_each(|p| p[0] += 0.05);
    assert!(!monochrome(&reference));
    // a sepia-toned monochrome
    let (_, mut toned) = black_and_white_scene();
    toned.map_in_place(|p| [p[0] * 1.08, p[1], p[2] * 0.85]);
    assert!(!monochrome(&toned));
    assert!(!monochrome(&Rgb32f::new(8, 8)), "too small to tell");
    // the check reads pixels, not the picture style: a colour JPEG whose pixels are all grey within 0.002 counts
    let (_, mut faint) = black_and_white_scene();
    faint.map_in_place(|p| [p[0] + 0.001, p[1], p[2] - 0.0005]);
    assert!(monochrome(&faint));
    faint.map_in_place(|p| [p[0] + 0.003, p[1], p[2]]);
    assert!(!monochrome(&faint));
    // pixels that aren't numbers can't vouch for grey
    let (_, mut broken) = black_and_white_scene();
    broken.data.iter_mut().take(n / 100).for_each(|p| *p = [f32::NAN; 3]);
    assert!(!monochrome(&broken));
}

/// Issue #577: a black-and-white JPEG gives no look (no colour to fit), but its tone curve renders the scene's
/// brightness like the camera, with the colour left as it was and the chroma curve neutral.
#[test]
fn a_black_and_white_jpeg_gives_its_tone_curve() {
    let (sensor, reference) = black_and_white_scene();
    let none = vec![false; sensor.data.len()];
    assert!(fit_look(&sensor, &reference, &none, None).is_none(), "no colour to fit");
    let look = fit_tone_only(&sensor, &reference, None).expect("a tone curve");
    assert!(look.matrix == Mat3::IDENTITY && look.hue_sat.is_none(), "the colour is left as it was");
    assert!(look.tone.chroma().iter().all(|k| *k == 1.0), "the chroma curve stays neutral: {:?}", look.tone.chroma());
    let n = sensor.data.len() as f64;
    let mean = |tone: &ToneMap| sensor.data.iter().map(|p| luma(displayed(p.map(f64::from), tone))).sum::<f64>() / n;
    let target = reference.data.iter().map(|p| f64::from(luminance_2020(*p))).sum::<f64>() / n;
    let toned = mean(&ToneMap::camera(&look.tone, 0.0, 0.0, 0.0));
    assert!((toned / target - 1.0).abs() < 0.05, "{toned} vs {target}");
    assert!(mean(&ToneMap::new(0.0, 0.0, 0.0)) < target * 0.8, "the default curve is darker");
    // with a camera profile's colour, the look carries it
    let matrix = Mat3([[1.2, -0.15, -0.05], [-0.1, 1.15, -0.05], [-0.02, -0.1, 1.12]]);
    let look = fit_tone_only(&sensor, &reference, Some((matrix, None))).expect("a tone curve with the profile's colour");
    assert_eq!(look.matrix, matrix);
}

/// A camera profile's colour can fail the checks where the photo's own colour passes, so [`monochrome_look`] tries
/// again on the transform the photo has, as [`fit_look`] tries the photo's own colour after a profile's.
#[test]
fn a_rejected_profile_leaves_the_tone_curve_on_the_photos_own_colour() {
    // saturated colours, and a profile whose colour gets their luminance wrong (red and blue swapped)
    let hues = [[1.0, 0.15, 0.1], [0.1, 1.0, 0.15], [0.15, 0.1, 1.0], [1.0, 0.9, 0.1], [0.1, 0.9, 1.0], [1.0, 0.1, 0.9]];
    let mut sensor = Rgb32f::new(96, 64);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        let ev = 0.02 + (i % 47) as f32 * 0.008;
        *p = hues[i % 6].map(|c| c * ev);
    }
    // a JPEG a little brighter than the default curve, so a curve has to fit closely to be clearly better
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    let mut reference = sensor.clone();
    reference.map_in_place(|p| [(1.15 * luma(displayed(p.map(f64::from), &neutral))) as f32; 3]);
    let swapped = Mat3([[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]);
    assert!(fit_tone_only(&sensor, &reference, Some((swapped, None))).is_none(), "the profile's colour fails the checks");
    let own = fit_tone_only(&sensor, &reference, None);
    assert!(own.is_some(), "the photo's own colour passes");
    // and the step runs for a model with a bundled profile (the ILCE-7M4 also has spectral matrices)
    assert!(crate::camera_profiles::get("ILCE-7M4").is_some());
    let mut raw = raw_of(RawFormat::Arw, "SONY", "ILCE-7M4", Default::default());
    let (_, t, look) = starting_colour_with(
        &mut raw,
        |_, _| (None, true),
        |_, t| {
            assert!(!t.matrix_is_fallback, "on the spectral matrices");
            own.clone()
        },
        |_, _| None,
    );
    assert!(look.is_some() && !t.matrix_is_fallback);
}

/// A synthetic ILCE-7M4 raw (it has a bundled camera profile; demosaiced grey `sensor` levels) and its file bytes:
/// a minimal TIFF holding the camera JPEG, a bright camera curve on the `scene` luminance as an 8-bit sRGB JPEG in
/// `tint` (grey for `[1.0; 3]`).
fn grey_raw_with_jpeg(
    (w, h): (usize, usize),
    sensor: impl Fn(usize, usize) -> f32,
    scene: impl Fn(usize, usize) -> f32,
    tint: [f32; 3],
) -> (RawImage, Vec<u8>) {
    use lightcraft_raw::{BlackLevel, ColorData, OpcodeLists, Orientation, RawData, Rect};
    let raw = RawImage {
        format: RawFormat::Arw,
        width: w,
        height: h,
        cpp: 3,
        data: RawData::F32((0..w * h).flat_map(|i| [sensor(i % w, i / w); 3]).collect()),
        cfa: None,
        bits: 16,
        black: BlackLevel::uniform(0.0),
        white: vec![1.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::from_exif(1),
        color: ColorData::default(),
        wb_multipliers: Some([1.0; 3]),
        linearized: true,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCE-7M4".into()), ..Default::default() },
        lens_metadata: Default::default(),
    };
    let srgb = |v: f32| if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    let pixels: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let v = 1.0 - (-3.0 * scene(i % w, i / w)).exp();
            tint.map(|t| (srgb(v * t).clamp(0.0, 1.0) * 255.0).round() as u8)
        })
        .collect();
    (raw, tiff_with_jpeg((w, h), &pixels))
}

/// The bytes of a minimal TIFF holding one camera JPEG of 8-bit sRGB `pixels`.
fn tiff_with_jpeg((w, h): (usize, usize), pixels: &[u8]) -> Vec<u8> {
    let image = lightcraft_codecs::EncodeImage::new(w as u32, h as u32, 3, lightcraft_codecs::Samples::U8(pixels));
    let jpeg = lightcraft_codecs::encode_jpeg(&image, 95, lightcraft_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
    // II*, IFD0 at 8 with JPEGInterchangeFormat (0x201) and its length (0x202), the JPEG after it
    let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
    for (tag, value) in [(0x0201u16, 38u32), (0x0202, jpeg.len() as u32)] {
        tiff.extend(tag.to_le_bytes());
        tiff.extend(4u16.to_le_bytes());
        tiff.extend(1u32.to_le_bytes());
        tiff.extend(value.to_le_bytes());
    }
    tiff.extend(0u32.to_le_bytes());
    assert_eq!(tiff.len(), 38);
    tiff.extend(jpeg);
    tiff
}

/// [`monochrome_look`] on a synthetic raw file: an ILCE-7M4 whose camera JPEG is black and white gets the tone curve,
/// on the colour of the transform it is given; the same file with a tinted JPEG gets nothing from this step.
#[test]
fn monochrome_look_reads_the_files_black_and_white_jpeg() {
    let (w, h) = (192usize, 128usize);
    let level = |x: usize, y: usize| 0.01 + 0.5 * (x as f32 / w as f32) * (0.3 + 0.7 * y as f32 / h as f32);
    let (raw, grey) = grey_raw_with_jpeg((w, h), level, level, [1.0; 3]);
    assert!(crate::camera_profiles::get("ILCE-7M4").is_some());
    let t = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    let look = monochrome_look(&raw, &grey, &t, None, None).expect("a tone curve from the black-and-white JPEG");
    assert!(look.matrix == Mat3::IDENTITY && look.hue_sat.is_none(), "on the transform's colour");
    let curve = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let mid = curve.apply(0.25);
    assert!((mid - (1.0 - (-0.75f32).exp())).abs() < 0.05, "the camera's curve at 0.25: {mid}");
    let (_, tinted) = grey_raw_with_jpeg((w, h), level, level, [1.0, 0.9, 0.8]);
    assert!(monochrome_look(&raw, &tinted, &t, None, None).is_none(), "a tinted JPEG is not black and white");
}

/// The look is fitted on the sensor as the render shows it, with the file's embedded vignetting correction: the
/// camera corrected its JPEG, so a curve fitted to the uncorrected sensor learns that brightening, and the render
/// then applies it twice (X-S10 RAFs up to 0.3 EV brighter than their camera JPEGs).
#[test]
fn the_look_is_fitted_on_the_vignetting_corrected_sensor() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette};
    let (w, h) = (192usize, 128usize);
    let vignette = EmbeddedVignette { k: [1.0, 0.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let gain = |x: usize, y: usize| {
        let point = lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5);
        lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, point, w as f64, h as f64) as f32
    };
    let scene = |x: usize, y: usize| 0.01 + 0.5 * (x as f32 / w as f32) * (0.3 + 0.7 * y as f32 / h as f32);
    let (raw, bytes) = grey_raw_with_jpeg((w, h), |x, y| scene(x, y) / gain(x, y), scene, [1.0; 3]);
    let t = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    let lens = EmbeddedLens { vignette: Some(vignette), ..Default::default() };
    let camera = 1.0 - (-0.75f32).exp();
    let at_quarter = |embedded: Option<&EmbeddedLens>| {
        let look = monochrome_look(&raw, &bytes, &t, None, embedded).expect("a tone curve");
        ToneMap::camera(&look.tone, 0.0, 0.0, 0.0).apply(0.25)
    };
    let (corrected, uncorrected) = (at_quarter(Some(&lens)), at_quarter(None));
    assert!((corrected - camera).abs() < 0.03, "the camera's curve at 0.25: {corrected} vs {camera}");
    assert!(uncorrected > camera + 0.03, "without the correction the curve brightens: {uncorrected} vs {camera}");
}

/// The colour fit gets the embedded vignetting correction too ([`starting_colour`] forwards it to every fit): the
/// tinted camera JPEG of the vignetted sensor takes the colour path, not the black-and-white one.
#[test]
fn the_colour_look_is_fitted_on_the_vignetting_corrected_sensor() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette};
    let (w, h) = (192usize, 128usize);
    let vignette = EmbeddedVignette { k: [1.0, 0.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let gain = |x: usize, y: usize| {
        let point = lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5);
        lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, point, w as f64, h as f64) as f32
    };
    let scene = |x: usize, y: usize| 0.01 + 0.5 * (x as f32 / w as f32) * (0.3 + 0.7 * y as f32 / h as f32);
    let (raw, bytes) = grey_raw_with_jpeg((w, h), |x, y| scene(x, y) / gain(x, y), scene, [1.0, 0.9, 0.8]);
    let lens = EmbeddedLens { vignette: Some(vignette), ..Default::default() };
    let at_quarter = |embedded: Option<&EmbeddedLens>| {
        let mut raw = raw.clone();
        let (xy, t, look) = starting_colour(&mut raw, &bytes, None, embedded);
        let look = look.expect("a colour look");
        assert!(t.matrix != camera_transform(&raw, xy).matrix || look.hue_sat.is_some(), "the colour fit, not the black-and-white one");
        ToneMap::camera(&look.tone, 0.0, 0.0, 0.0).apply(0.25)
    };
    let (corrected, uncorrected) = (at_quarter(Some(&lens)), at_quarter(None));
    assert!(uncorrected > corrected + 0.03, "without the correction the curve brightens: {uncorrected} vs {corrected}");
}

/// A lens database profile reaches the fit only as far as the camera JPEG shows it. A camera that left its JPEG
/// uncorrected relative to its raw keeps the curve fitted without any correction: with the whole
/// profile on the sensor the curve darkened and the colour fit bent (an ILCE-7M3 with an FE 28mm F2 at f/2 rendered
/// darker and orange). A camera that corrected its JPEG fully gets the whole correction, as with the file's own data.
#[test]
fn a_lens_database_vignetting_reaches_the_fit_as_far_as_the_camera_jpeg_shows_it() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, LensSource};
    let (w, h) = (192usize, 128usize);
    let vignette = EmbeddedVignette { k: [1.0, 0.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let gain = |x: usize, y: usize| {
        let point = lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5);
        lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, point, w as f64, h as f64) as f32
    };
    let scene = |x: usize, y: usize| 0.01 + 0.5 * (x as f32 / w as f32) * (0.3 + 0.7 * y as f32 / h as f32);
    let database = EmbeddedLens { vignette: Some(vignette), source: LensSource::Database, ..Default::default() };
    let camera = 1.0 - (-0.75f32).exp();
    let at_quarter = |raw: &RawImage, bytes: &[u8], embedded: Option<&EmbeddedLens>| {
        let t = lightcraft_raw::color::camera_transform(raw, lightcraft_raw::color::as_shot_white_xy(raw));
        let look = monochrome_look(raw, bytes, &t, None, embedded).expect("a tone curve");
        ToneMap::camera(&look.tone, 0.0, 0.0, 0.0).apply(0.25)
    };

    // the camera JPEG of the vignetted sensor, uncorrected
    let vignetted = |x: usize, y: usize| scene(x, y) / gain(x, y);
    let (raw, bytes) = grey_raw_with_jpeg((w, h), vignetted, vignetted, [1.0; 3]);
    let (with_profile, without) = (at_quarter(&raw, &bytes, Some(&database)), at_quarter(&raw, &bytes, None));
    assert!((with_profile - camera).abs() < 0.03, "the camera's curve at 0.25: {with_profile} vs {camera}");
    assert!((with_profile - without).abs() < 0.01, "as without the profile: {with_profile} vs {without}");

    // the same in colour: the tinted JPEG takes the colour fit, whose curve the whole profile darkened
    let tint = [1.0, 0.9, 0.8];
    let (raw, bytes) = grey_raw_with_jpeg((w, h), vignetted, vignetted, tint);
    let colour_at_quarter = |raw: &RawImage, bytes: &[u8], embedded: Option<&EmbeddedLens>| {
        let mut raw = raw.clone();
        let (xy, t, look) = starting_colour(&mut raw, bytes, None, embedded);
        let look = look.expect("a colour look");
        assert!(t.matrix != camera_transform(&raw, xy).matrix || look.hue_sat.is_some(), "the colour fit, not the black-and-white one");
        ToneMap::camera(&look.tone, 0.0, 0.0, 0.0).apply(0.25)
    };
    let (with_profile, without) = (colour_at_quarter(&raw, &bytes, Some(&database)), colour_at_quarter(&raw, &bytes, None));
    assert!((with_profile - without).abs() < 0.01, "the colour fit's curve as without the profile: {with_profile} vs {without}");

    // a camera JPEG with the whole correction applied: the whole correction reaches the fit
    let (raw, bytes) = grey_raw_with_jpeg((w, h), vignetted, scene, [1.0; 3]);
    let corrected = at_quarter(&raw, &bytes, Some(&database));
    assert!((corrected - camera).abs() < 0.03, "the camera's curve at 0.25: {corrected} vs {camera}");

    // and in colour: the colour fit keeps the database profile, whose correction it would otherwise learn into the curve
    let (raw, bytes) = grey_raw_with_jpeg((w, h), vignetted, scene, tint);
    let (with_profile, without) = (colour_at_quarter(&raw, &bytes, Some(&database)), colour_at_quarter(&raw, &bytes, None));
    assert!(without > with_profile + 0.03, "without the profile the colour fit's curve brightens: {without} vs {with_profile}");

    // a profile chosen by hand (issue #1049) describes the lens as a looked-up one does: the same share reaches the fit
    let chosen = EmbeddedLens { source: LensSource::Chosen, ..database };
    let (raw, bytes) = grey_raw_with_jpeg((w, h), vignetted, vignetted, [1.0; 3]);
    let (by_hand, looked_up) = (at_quarter(&raw, &bytes, Some(&chosen)), at_quarter(&raw, &bytes, Some(&database)));
    assert!((by_hand - looked_up).abs() < 0.01, "an uncorrected JPEG, chosen as looked up: {by_hand} vs {looked_up}");
}

/// A lens-warped sensor proxy gets the vignetting gain of the position it samples, as the render applies it: the
/// vignetted sensor, corrected, gives the proxy of the same sensor without vignetting.
#[test]
fn the_vignetting_correction_is_applied_before_the_lens_warp() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette};
    // twice the 384 px proxy edge: the demosaiced proxy of this linear raw is then the size a warp needs (bins of 2)
    let (w, h) = (768usize, 512usize);
    let vignette = EmbeddedVignette { k: [1.0, 0.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let gain = |x: usize, y: usize| {
        let point = lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5);
        lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, point, w as f64, h as f64) as f32
    };
    // a texture for the warped candidate to line up with: the JPEG shows the sensor's centre zoomed by 1 / 0.8
    let texture = |x: f64, y: f64| 0.2 * (1.0 + 0.3 * ((x / 48.0).floor() + (y / 48.0).floor()).rem_euclid(2.0)) as f32;
    let warp = LensGeometry { k: [0.8, 0.0, 0.0, 0.0], center: [0.5, 0.5] };
    let (cx, cy) = ((w - 1) as f64 / 2.0, (h - 1) as f64 / 2.0);
    let jpeg = |x: usize, y: usize| texture(cx + (x as f64 - cx) * 0.8, cy + (y as f64 - cy) * 0.8);
    let sensor_proxy = |vignetted: bool, embedded: Option<&EmbeddedLens>| {
        let sensor = |x: usize, y: usize| texture(x as f64, y as f64) / if vignetted { gain(x, y) } else { 1.0 };
        let (raw, bytes) = grey_raw_with_jpeg((w, h), sensor, jpeg, [1.0; 3]);
        let t = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
        let (plain, _, _, _) = proxies(&raw, &bytes, &t, PROXY, 0.0, None, embedded).unwrap();
        let (sensor, _, _, _) = proxies(&raw, &bytes, &t, PROXY, 0.0, Some(&warp), embedded).unwrap();
        assert!(sensor.data.iter().zip(&plain.data).any(|(a, b)| a != b), "the warped candidate is chosen");
        sensor
    };
    let lens = EmbeddedLens { vignette: Some(vignette), ..Default::default() };
    let (corrected, expected) = (sensor_proxy(true, Some(&lens)), sensor_proxy(false, None));
    let worst = corrected.data.iter().zip(&expected.data).map(|(a, b)| (a[1] / b[1] - 1.0).abs()).filter(|d| d.is_finite()).fold(0.0, f32::max);
    assert!(worst < 0.02, "largest deviation {worst}");
}

/// [`alignment`] leaves out the pixels a proxy lacks (NaN outside a lens-warped one): read as black, they made a
/// false edge around the border, and the warped candidate lost against a worse unwarped one.
#[test]
fn alignment_leaves_out_missing_pixels() {
    let (w, h) = (48usize, 32usize);
    let mut a = Rgb32f::new(w, h);
    for (i, p) in a.data.iter_mut().enumerate() {
        *p = [0.1 + 0.05 * ((i * 7919) % 13) as f32; 3];
    }
    let mut b = a.clone();
    for (i, p) in b.data.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        if x < 4 || y < 4 || x >= w - 4 || y >= h - 4 {
            *p = [f32::NAN; 3];
        }
    }
    assert!(alignment(&a, &b) > 0.999, "{}", alignment(&a, &b));
}

/// The black-and-white fit has the partial look's checks: a JPEG of another picture, or one the default curve
/// already renders, gives no look.
#[test]
fn a_black_and_white_jpeg_gives_a_tone_curve_only_when_clearly_better() {
    let (sensor, mut reference) = black_and_white_scene();
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    reference.data.iter_mut().zip(&sensor.data).for_each(|(r, s)| *r = [luma(displayed(s.map(f64::from), &neutral)) as f32; 3]);
    assert!(monochrome(&reference));
    assert!(fit_tone_only(&sensor, &reference, None).is_none(), "no clear gain over the default curve");
    for (i, p) in reference.data.iter_mut().enumerate() {
        *p = [0.05 + (i % 29) as f32 * 0.02; 3];
    }
    assert!(fit_tone_only(&sensor, &reference, None).is_none(), "another picture");
    // a flat grey JPEG ranks nothing, even when the scene's pixels are stored in brightness order (with ties
    // ranked in pixel order it looked perfectly related, and the curve flattened the photo to one grey)
    let mut sorted = sensor.clone();
    sorted.data.sort_by(|a, b| luminance_2020(*a).total_cmp(&luminance_2020(*b)));
    reference.data.iter_mut().for_each(|p| *p = [0.4; 3]);
    assert!(fit_tone_only(&sorted, &reference, None).is_none(), "a flat JPEG");
}

/// ILCE-7RM6 full-frame: the 66.5 MP camera JPEG exceeded the old 64 MP cap, so no look was fitted.
#[test]
fn corpus_arw6_full_frame_gets_a_camera_look() {
    const { assert!(FIT_PREVIEW_MAX_PIXELS >= 100_000_000) };
    let path = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw/arw6-sony-ilce7rm6-ff-land-c.arw");
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!("skip: {} absent", path.display());
        return;
    };
    let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
    assert!(info.camera_tone.is_some(), "no camera look fitted");
}

/// A smooth synthetic scene (sensor proxy) and its camera rendering, `dx` pixels to the right.
fn scene_pair(w: usize, h: usize, dx: usize) -> (Rgb32f, Rgb32f) {
    let scene = |x: f32, y: f32| -> [f32; 3] {
        let l = 0.03 + 0.4 * (0.5 + 0.5 * (x * 0.21).sin() * (y * 0.17).cos()) + 0.2 * ((x - 30.0).hypot(y - 20.0) < 12.0) as u8 as f32;
        [l * (0.8 + 0.3 * (y / h as f32)), l, l * (1.1 - 0.4 * (x / w as f32))]
    };
    let camera = |p: [f32; 3]| {
        let y = luminance_2020(p);
        p.map(|v| v * (1.0 - (-2.5 * y).exp()) / y)
    };
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = sensor.clone();
    for y in 0..h {
        for x in 0..w {
            sensor.data[y * w + x] = scene(x as f32, y as f32);
            reference.data[y * w + x] = camera(scene(x as f32 - dx as f32, y as f32));
        }
    }
    (sensor, reference)
}

/// The structural gate accepts the same picture whatever its tone, and refuses a shifted, a broken (stripes), a
/// flat and a differently sized preview.
#[test]
fn dng_structure_gate_refuses_shifted_broken_and_unrelated_previews() {
    let (sensor, reference) = scene_pair(96, 64, 0);
    assert!(structure_agrees(&sensor, &reference));
    assert!(structure_agrees(&sensor, &scene_pair(96, 64, 1).1), "one proxy pixel (lens correction) is tolerated");
    assert!(!structure_agrees(&sensor, &scene_pair(96, 64, 3).1), "differently framed");
    let mut stripes = reference.clone();
    for (i, p) in stripes.data.iter_mut().enumerate() {
        *p = if (i / 96) % 4 < 2 { [0.6, 0.1, 0.5] } else { [0.05, 0.4, 0.1] };
    }
    assert!(!structure_agrees(&sensor, &stripes), "a broken preview");
    let mut flat = reference.clone();
    flat.data.fill([0.2; 3]);
    assert!(!structure_agrees(&sensor, &flat));
    assert!(!structure_agrees(&sensor, &scene_pair(95, 64, 0).1));
}

/// With the file's colour given as the identity, only the tone is fitted: the colour stays and a camera that
/// renders mid-grey brighter than the default tone map is followed.
#[test]
fn dng_tone_fit_keeps_the_files_colour_and_follows_the_camera_tone() {
    let (mut sensor, mut reference) = scene_pair(96, 64, 0);
    for image in [&mut sensor, &mut reference] {
        for p in image.data.iter_mut().step_by(5) {
            *p = [p[0] * 1.6, p[1], p[2] * 0.5];
        }
    }
    let colour = Some((Mat3::IDENTITY, None));
    let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
    let look =
        fit_attempt(&sensor, &reference, &colour, Attempt { tone: ToneFit::Quantile, profile: true, away_from_edges: false, dark: true }, &check)
            .expect("tone fitted");
    assert_eq!(look.matrix, Mat3::IDENTITY);
    assert!(look.hue_sat.is_none());
    let (fitted, default) = (ToneMap::camera(&look.tone, 0.0, 0.0, 0.0), ToneMap::new(0.0, 0.0, 0.0));
    let target = 1.0 - (-2.5f32 * 0.18).exp();
    assert!((fitted.apply(0.18) - target).abs() < 0.03, "{} vs {target}", fitted.apply(0.18));
    assert!(fitted.apply(0.18) > default.apply(0.18) + 0.05, "{} vs default {}", fitted.apply(0.18), default.apply(0.18));
    assert!(!clips_more(&sensor, &reference, &fitted, &fitted), "a tone never clips more than itself");
}

/// The highlight gate compares the share of near-white pixels of the fitted tone with the plain render's and the
/// camera preview's, in one direction only: clipping what the camera clips is not refused.
#[test]
fn dng_highlight_gate_compares_near_white_shares() {
    let mut sensor = Rgb32f::new(32, 32);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        *p = [0.02 + 1.5 * i as f32 / 1024.0; 3];
    }
    let (bright, dark) = (ToneMap::new(0.0, 1.0, 0.0), ToneMap::new(0.0, -1.0, 0.0));
    let mut white = Rgb32f::new(32, 32);
    white.data.iter_mut().for_each(|p| *p = [1.0; 3]);
    let mut black = Rgb32f::new(32, 32);
    black.data.iter_mut().for_each(|p| *p = [0.1; 3]);
    assert!(clips_more(&sensor, &black, &bright, &dark), "clips more than the plain render and a preview without white");
    assert!(!clips_more(&sensor, &black, &dark, &bright));
    assert!(!clips_more(&sensor, &black, &bright, &bright));
    assert!(!clips_more(&sensor, &white, &bright, &dark), "the camera preview clips as much");
}

/// A dark scene's shadows below the usual training floor still reach the tone-only fit.
#[test]
fn dng_tone_fit_trains_on_dark_pixels() {
    let mut sensor = Rgb32f::new(64, 64);
    let mut reference = Rgb32f::new(64, 64);
    for (i, (s, r)) in sensor.data.iter_mut().zip(reference.data.iter_mut()).enumerate() {
        let v = 0.0005 + 0.004 * (i % 64) as f32 / 64.0 + if i % 7 == 0 { 0.2 } else { 0.0 };
        *s = [v, v * 1.1, v * 0.9];
        *r = [(v * 3.0).min(0.9), (v * 3.3).min(0.9), (v * 2.7).min(0.9)];
    }
    let usual = collect_pairs(&sensor, &reference, 0.0, None, false).map_or(0, |p| p.0.len());
    let dark = collect_pairs(&sensor, &reference, 0.0, None, true).map_or(0, |p| p.0.len());
    assert!(dark > usual, "{dark} vs {usual}");
}

/// The embedded vignetting correction reaches the sensor proxy as the pipeline applies it to the render.
#[test]
fn dng_sensor_proxy_gets_the_embedded_vignetting_correction() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette};
    let lens = EmbeddedLens {
        vignette: Some(EmbeddedVignette { k: [1.0, 0.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 }),
        ..Default::default()
    };
    let mut proxy = Rgb32f::new(96, 64);
    proxy.data.fill([0.2; 3]);
    correct_vignetting(&mut proxy, Some(&lens), lightcraft_geom::Orientation::Normal);
    let (centre, corner) = (proxy.data[32 * 96 + 48][1] / 0.2, proxy.data[0][1] / 0.2);
    assert!((centre - 1.0).abs() < 0.01 && (1.9..2.0).contains(&corner), "centre {centre}, corner {corner}");
    let mut plain = Rgb32f::new(96, 64);
    plain.data.fill([0.2; 3]);
    correct_vignetting(&mut plain, None, lightcraft_geom::Orientation::Normal);
    assert!(plain.data.iter().all(|p| *p == [0.2; 3]));
}

/// Lens opcodes prevent mosaic binning. The DNG fit still gets a proxy, with the file's
/// full-resolution corrections applied once rather than silently losing the tone fit.
#[test]
fn dng_sensor_proxy_applies_lens_opcodes_before_downsampling() {
    use lightcraft_raw::Opcode;
    let bytes = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&bytes).unwrap();
    raw.data = lightcraft_raw::RawData::U16(vec![4000; raw.width * raw.height]);
    raw.opcodes.list3 = vec![Opcode::FixVignetteRadial { k: [1.0, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5] }];
    assert!(raw.develop_binned(2, SENSOR_CLIP).unwrap().is_none());
    let proxy = sensor_proxy(&raw, 2, 32).expect("a corrected CFA proxy even when binning is unavailable");
    assert_eq!((proxy.width, proxy.height), (32, 24));
    let center = proxy.data[12 * 32 + 16][1];
    let corner = proxy.data[0][1];
    assert!((1.8..2.1).contains(&(corner / center)), "one vignetting gain, not zero or two: {corner} / {center}");
    let full = raw.develop(lightcraft_raw::Method::Bilinear).unwrap();
    assert_eq!(proxy.data, full.data, "the same opcode interpretation as raw development");
    let small = sensor_proxy(&raw, 2, 16).unwrap();
    assert_eq!(small.data, fit(&full, 16, 16, Filter::Box).data, "correct first, then reduce");
}

/// Which DNGs get a tone fitted to their camera JPEG: a colour matrix, a tone curve that is absent or the
/// identity, with or without a look table; and no other raw format.
#[test]
fn dng_tone_gates_follow_the_files_own_tags() {
    use lightcraft_raw::profile::{HsvTable, ToneCurve};
    let own = Mat3([[0.6, -0.1, -0.05], [-0.4, 1.3, 0.1], [-0.1, 0.2, 0.7]]);
    let color = lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(own), None], ..Default::default() };
    let eligible = |format: RawFormat, color: lightcraft_raw::ColorData| {
        let raw = raw_of(format, "Make", "Model", color);
        let t = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
        dng_tone_eligible(&raw, &t)
    };
    assert!(eligible(RawFormat::Dng, color.clone()));
    assert!(!eligible(RawFormat::Cr2, color.clone()), "other formats keep their own path");
    assert!(!eligible(RawFormat::Dng, Default::default()), "no matrix, no colour to keep");
    let mut identity = color.clone();
    identity.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 0.5, 0.5, 1.0, 1.0]);
    assert!(identity.profile.tone_curve.is_some() && eligible(RawFormat::Dng, identity), "an identity ProfileToneCurve is no tone");
    let mut curved = color.clone();
    curved.profile.tone_curve = ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.4, 1.0, 1.0]);
    assert!(curved.profile.tone_curve.is_some() && !eligible(RawFormat::Dng, curved), "the file's own tone curve is kept");
    let mut looked = color;
    looked.profile.look_table = HsvTable::from_tags(&[1, 2, 1], &[0.0, 1.0, 1.0, 0.0, 1.0, 1.0], 0);
    assert!(looked.profile.look_table.is_some() && eligible(RawFormat::Dng, looked), "a look table defines colour, not tone");
}

/// A DNG's tone fit takes a lens database's vignetting correction in the share its camera JPEG shows, as the other
/// raws' fits do: none for a JPEG left uncorrected (the curve as without the profile), all of it for a corrected one.
/// The file's own vignetting data still reaches it whole.
#[test]
fn dng_tone_fit_takes_a_lens_database_vignetting_as_far_as_the_camera_jpeg_shows_it() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, LensSource};
    let (w, h) = (384usize, 256usize);
    let vignette = EmbeddedVignette { k: [1.0, 0.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let gain = |x: usize, y: usize| {
        let point = lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5);
        lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, point, w as f64, h as f64) as f32
    };
    // a gradient with blocks of texture, so the preview shows the same picture (`structure_agrees`)
    let texture = |x: usize, y: usize| ((x / 6).wrapping_mul(2_654_435_761) ^ (y / 6).wrapping_mul(40_503)) % 7;
    let scene = |x: usize, y: usize| (0.01 + 0.5 * (x as f32 / w as f32) * (0.3 + 0.7 * y as f32 / h as f32)) * (0.55 + 0.075 * texture(x, y) as f32);
    let vignetted = |x: usize, y: usize| scene(x, y) / gain(x, y);
    let database = EmbeddedLens { vignette: Some(vignette), source: LensSource::Database, ..Default::default() };
    let at_quarter = |jpeg_scene: &dyn Fn(usize, usize) -> f32, embedded: Option<&EmbeddedLens>| {
        // tinted: a fit's pairs need some colour (`collect_pairs`)
        let (mut raw, bytes) = grey_raw_with_jpeg((w, h), vignetted, jpeg_scene, [1.0, 0.95, 0.9]);
        raw.format = RawFormat::Dng;
        // a camera whose RGB is linear sRGB (XYZ to sRGB under D65): the grey sensor stays grey
        let xyz_to_camera = Mat3([[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]]);
        raw.color = lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(xyz_to_camera), None], ..Default::default() };
        let t = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
        assert!(dng_tone_eligible(&raw, &t), "a DNG whose tone the fit defines");
        let look = fit_dng_tone(&raw, &bytes, &t, embedded).expect("a DNG tone fit");
        ToneMap::camera(&look.tone, 0.0, 0.0, 0.0).apply(0.25)
    };
    let (with_profile, without) = (at_quarter(&vignetted, Some(&database)), at_quarter(&vignetted, None));
    assert!((with_profile - without).abs() < 0.01, "an uncorrected JPEG, as without the profile: {with_profile} vs {without}");
    let (with_profile, without) = (at_quarter(&scene, Some(&database)), at_quarter(&scene, None));
    assert!(without > with_profile + 0.03, "a corrected JPEG: without the profile the curve brightens: {without} vs {with_profile}");

    // a profile chosen by hand (issue #1049) describes the lens as a looked-up one does: the same share reaches the fit
    let chosen = EmbeddedLens { source: LensSource::Chosen, ..database };
    let (by_hand, looked_up) = (at_quarter(&vignetted, Some(&chosen)), at_quarter(&vignetted, Some(&database)));
    assert!((by_hand - looked_up).abs() < 0.01, "an uncorrected JPEG, chosen as looked up: {by_hand} vs {looked_up}");

    // the file's own vignetting data is what its camera applied: it reaches the fit whole, whatever the JPEG shows
    let file = EmbeddedLens { source: LensSource::File, ..database };
    let with_file = at_quarter(&scene, Some(&file));
    assert!((with_file - with_profile).abs() < 0.01, "a corrected JPEG, as with the measured share: {with_file} vs {with_profile}");
    let (with_file, without) = (at_quarter(&vignetted, Some(&file)), at_quarter(&vignetted, None));
    assert!(without > with_file + 0.03, "an uncorrected JPEG still gets the file's whole correction: {without} vs {with_file}");
}

/// The 1024 px preview Lightroom Classic writes into a 7008 px DNG is fitted; a 256 px thumbnail is not.
#[test]
fn dng_tone_fit_takes_lightroom_sized_previews() {
    let floor = |raw_long: f64| (MIN_PREVIEW_FRACTION * raw_long).max(384.0);
    assert!(1024.0 >= floor(7008.0));
    assert!(256.0 < floor(7008.0));
    assert!(1024.0 >= floor(9504.0), "a 61 MP raw too");
}

#[test]
fn a_photo_no_look_fits_keeps_its_camera_profiles_colour() {
    let colour = (
        Mat3([[1.8, -0.6, -0.2], [-0.3, 1.5, -0.2], [0.0, -0.4, 1.4]]),
        dro_test_look(&std::array::from_fn(|i| 0.01 + i as f32 * 0.01), &|x| x).hue_sat,
    );
    // too dark for any look, no tone either: the profile's colour, the default raw tone curve
    let look = with_profile_colour(None, Some(colour.clone()), None, |_| None).expect("the profile's colour");
    assert_eq!((look.matrix, look.hue_sat.is_some()), (colour.0, true));
    assert_eq!(look.tone, lightcraft_pipeline::tone::default_raw_camera_tone().unwrap());
    // the JPEG's tone curve when it has one
    let toned = dro_test_look(&std::array::from_fn(|i| 0.01 + i as f32 * 0.01), &|x| 0.9 * x);
    let look = with_profile_colour(None, Some(colour.clone()), None, |c| Some(CameraLook { matrix: c.0, ..toned.clone() })).unwrap();
    assert_eq!((look.matrix, look.tone), (colour.0, toned.tone));
    // a photo's own look wins; without a profile there is nothing to keep (the neutral fallback follows)
    let own = with_profile_colour(Some(toned.clone()), Some(colour), None, |_| panic!("the photo's own look is used")).unwrap();
    assert_eq!(own.matrix, toned.matrix);
    assert!(with_profile_colour(None, None, None, |_| panic!("no colour to fit")).is_none());
}

/// A camera curve: a toe, then a shoulder toward 0.95, the shape camera JPEG curves have.
fn camera_curve(x: f32) -> f32 {
    0.95 * (x / (x + 0.12)).powf(1.3) * 1.1
}

fn sampled(curve: impl Fn(f32) -> f32, from: f32, to: f32) -> CameraTone {
    CameraTone::new(std::array::from_fn(|i| {
        let x = from * (to / from).powf(i as f32 / 31.0);
        [x, curve(x)]
    }))
    .unwrap()
}

#[test]
fn a_dark_photos_curve_goes_on_along_the_cameras_pooled_one() {
    let pooled = sampled(camera_curve, 0.0005, 0.9);
    // a dark photo's JPEG showed the curve up to 0.02, 10% darker than the camera's (a picture style)
    let photo = sampled(|x| 0.9 * camera_curve(x), 0.0005, 0.02).with_chroma([1.4, 1.2, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]).unwrap();
    let tone = extend_tone(&photo, &pooled);
    assert_eq!(tone.chroma(), photo.chroma());
    // its own curve where its JPEG taught it, the pooled one from 1 EV past that, a monotone fade in between
    for x in [0.001f32, 0.005, 0.01, 0.019] {
        assert!((tone.apply(x) - photo.apply(x)).abs() < 0.02 * photo.apply(x), "{x}: {} vs {}", tone.apply(x), photo.apply(x));
    }
    for x in [0.05f32, 0.1, 0.3, 0.8] {
        assert!((tone.apply(x) - pooled.apply(x)).abs() < 0.01, "{x}: {} vs {}", tone.apply(x), pooled.apply(x));
    }
    assert!(tone.knots().windows(2).all(|k| k[1][0] > k[0][0] && k[1][1] >= k[0][1]));
    // a photo that already reaches as far keeps its curve
    let bright = sampled(|x| 0.9 * camera_curve(x), 0.0005, 0.85);
    assert_eq!(extend_tone(&bright, &pooled), bright);
}

#[test]
fn extending_a_photos_curve_keeps_it_where_its_jpeg_taught_it() {
    let pooled = sampled(camera_curve, 0.0005, 0.9);
    let encoded = |v: f32| v.max(0.0).powf(1.0 / 2.2);
    // a smooth dark curve, and one with a sharp toe (flat, then a steep rise over two knots)
    let smooth = sampled(|x| 0.9 * camera_curve(x), 0.0005, 0.02);
    let toe = CameraTone::new(std::array::from_fn(|i| {
        let x = 0.0005 * 40f32.powf(i as f32 / 31.0);
        [
            x,
            if i < 9 {
                0.001 + 0.0001 * i as f32
            } else if i < 11 {
                0.004 + 0.012 * (i - 8) as f32
            } else {
                0.03 + 0.004 * (i - 10) as f32
            },
        ]
    }))
    .unwrap();
    for photo in [smooth, toe] {
        let tone = extend_tone(&photo, &pooled);
        for [x, _] in photo.knots() {
            let change = (encoded(tone.apply(*x)) - encoded(photo.apply(*x))).abs();
            assert!(change <= THIN_TOLERANCE + 1e-5, "{x}: {} vs {} ({change})", tone.apply(*x), photo.apply(*x));
        }
    }
    // the smooth one still goes on along the pooled curve
    assert!((extend_tone(&smooth, &pooled).apply(0.3) - pooled.apply(0.3)).abs() < 0.01);
}

#[test]
fn a_pooled_tone_curve_spans_dark_and_bright_photos() {
    // camera RGB grey (white balanced): a dark photo's pixels and a bright one's, through one camera curve
    let matrix = Mat3::IDENTITY;
    let samples: Vec<([f64; 3], f64)> = (0..4000)
        .map(|i| {
            let x = if i % 2 == 0 { 0.0005 * 40f64.powf((i / 2) as f64 / 2000.0) } else { 0.02 * 40f64.powf((i / 2) as f64 / 2000.0) };
            ([x; 3], f64::from(camera_curve(x as f32)))
        })
        .collect();
    let tone = fit_profile_tone(&samples, &matrix).unwrap();
    for x in [0.001f32, 0.01, 0.05, 0.2, 0.6] {
        assert!((tone.apply(x) - camera_curve(x)).abs() < 0.01 + 0.03 * camera_curve(x), "{x}: {} vs {}", tone.apply(x), camera_curve(x));
    }
    assert!(fit_profile_tone(&samples[..64], &matrix).is_none(), "too few samples");
}

#[test]
fn a_photo_too_dark_for_colour_pairs_still_gives_the_pooled_curve_its_shadows() {
    // a scene of saturated colours, its camera JPEG a linear map of the sensor; `level` sets the exposure
    let colours = [[0.9, 0.2, 0.1], [0.1, 0.8, 0.2], [0.2, 0.3, 0.9], [0.8, 0.7, 0.1], [0.6, 0.2, 0.7], [0.5, 0.5, 0.5]];
    let scene = |level: f32| {
        let sensor = Rgb32f::from_fn(64, 64, |x, y| colours[(x / 8 + y / 8) % colours.len()].map(|v| v * level * (1.0 + (x % 8) as f32 / 16.0)));
        let reference = Rgb32f::from_fn(64, 64, |x, y| sensor.data[y * 64 + x].map(|v| v * 0.8));
        (sensor, reference)
    };
    let (sensor, reference) = scene(0.3);
    let bright = samples_from_proxies(&sensor, &reference, &Mat3::IDENTITY).unwrap();
    assert!(!bright.colour.is_empty() && !bright.tone.is_empty());
    // every JPEG channel under the colour-pair floor, its luminance still above the tone floor
    let (sensor, reference) = scene(0.003);
    assert!(reference.data.iter().all(|p| p.iter().all(|v| *v < 0.004)));
    let dark = samples_from_proxies(&sensor, &reference, &Mat3::IDENTITY).expect("tone samples from a dark photo");
    assert!(dark.colour.is_empty() && dark.tone.len() > 1000, "{} colour pairs, {} tone samples", dark.colour.len(), dark.tone.len());
    // a black-and-white camera JPEG gives nothing
    let grey = Rgb32f::from_fn(64, 64, |x, y| [luminance_2020(reference.data[y * 64 + x]) * 100.0; 3]);
    assert!(samples_from_proxies(&scene(0.3).0, &grey, &Mat3::IDENTITY).is_none());
}

#[test]
fn a_pooled_tone_curve_takes_luminance_with_negative_channels_as_the_render_does() {
    // a saturating matrix sends this magenta's green channel negative; the render keeps it, so the curve's input
    // is the unclamped luminance (clamped, the magenta samples read 30% brighter and pull the pooled quantiles)
    let matrix = Mat3([[1.3, -0.2, -0.1], [-0.1, 1.2, -0.1], [-0.1, -0.5, 1.6]]);
    let magenta = [0.9, 0.05, 0.9];
    assert!(matrix.apply(magenta)[1] < 0.0);
    let samples: Vec<([f64; 3], f64)> = (0..4000)
        .map(|i| {
            let colour = if i % 2 == 0 { magenta } else { [1.0; 3] };
            let x = colour.map(|v| v * 0.001 * 500f64.powf(f64::from(i / 2) / 2000.0));
            (x, f64::from(camera_curve(luma(matrix.apply(x)) as f32)))
        })
        .collect();
    let tone = fit_profile_tone(&samples, &matrix).unwrap();
    for x in [0.002f32, 0.02, 0.1, 0.3] {
        assert!((tone.apply(x) - camera_curve(x)).abs() < 0.01 + 0.03 * camera_curve(x), "{x}: {} vs {}", tone.apply(x), camera_curve(x));
    }
}

#[test]
fn only_a_look_with_the_profiles_colour_continues_along_its_pooled_curve() {
    let profile = Mat3([[1.2, -0.1, -0.1], [-0.1, 1.1, 0.0], [0.0, -0.2, 1.2]]);
    let pooled = sampled(camera_curve, 0.0005, 0.9);
    let dark = sampled(|x| 0.9 * camera_curve(x), 0.0005, 0.02);
    let with = |matrix| CameraLook { matrix, tone: dark, hue_sat: None, fitted_tone: None };
    // the profile's colour: the curve goes on along the pooled one
    assert_eq!(with_pooled_tone(with(profile), Some(profile), Some(pooled)).tone, extend_tone(&dark, &pooled));
    // the photo's own matrix (the profile's colour rejected): its curve as fitted
    assert_eq!(with_pooled_tone(with(Mat3::IDENTITY), Some(profile), Some(pooled)).tone, dark);
    assert_eq!(with_pooled_tone(with(profile), None, Some(pooled)).tone, dark);
    assert_eq!(with_pooled_tone(with(profile), Some(profile), None).tone, dark);
}

#[test]
fn a_photo_no_look_fits_takes_the_profiles_pooled_tone_curve() {
    let colour = (Mat3::IDENTITY, None);
    let pooled = sampled(camera_curve, 0.0005, 0.9);
    let look = with_profile_colour(None, Some(colour), Some(pooled), |_| None).unwrap();
    assert_eq!(look.tone, pooled);
}

/// Pairs whose scene luminance spans `ratio` from the darkest to the brightest pixel, mapped
/// to the JPEG through a steep camera curve (a hazy scene the camera stretches).
fn low_contrast_pairs(ratio: f64) -> Vec<(f64, f64)> {
    (0..4096).map(|i| 0.08 * ratio.powf(i as f64 / 4095.0)).map(|x| (x, (0.2 + (x - 0.08) * 3.0).min(0.95))).collect()
}

/// The ratio the tone fits test: scene luminance at the middle of the brightest 1/32 over that
/// of the darkest 1/32 (their last and first knots).
fn knot_range(mut scene: Vec<f64>) -> f64 {
    scene.sort_by(f64::total_cmp);
    let n = scene.len();
    scene[31 * n / 32 + n / 64] / scene[n / 64]
}

/// Issue #631: a low-contrast scene (its darker and brighter parts under 1.5× apart) still gets
/// a tone curve; only a nearly uniform one doesn't. Both tone fits use the same limit.
#[test]
fn tone_fits_accept_low_contrast_scenes() {
    for fit in [fit_tone, fit_tone_conditional] {
        let pairs = low_contrast_pairs(1.47);
        let range = knot_range(pairs.iter().map(|p| p.0).collect());
        assert!((1.4..1.5).contains(&range), "the scene sits just below the old limit of 1.5: {range}");
        let curve = fit(pairs).expect("a low-contrast scene, as in the burst of issue #631");
        assert!((curve.apply(0.1) - 0.26).abs() < 0.01, "follows the camera curve: {}", curve.apply(0.1));
        assert!(fit(low_contrast_pairs(1.1)).is_none(), "a nearly uniform frame");
    }
}

/// The same scene end to end: colour varies, luminance spans under 1.5×, and the camera
/// stretches it; the look is accepted and lands on the JPEG instead of the neutral fallback.
#[test]
fn a_low_contrast_scene_gets_a_camera_look() {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let ev = 0.06 + (i % 31) as f32 * 0.0008;
        *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
        let p = known.apply_f32(*src);
        let y = luminance_2020(p);
        *dst = p.map(|v| v * (0.2 + (y - 0.07) * 3.0) / y);
    }
    let look = fit_pairs(&sensor, &reference).expect("a camera look, not the neutral fallback");
    let range = knot_range(sensor.data.iter().map(|x| luma(look.matrix.apply(x.map(f64::from)))).collect());
    assert!(range < 1.5, "the scene sits below the old limit of 1.5: {range}");
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let error: f64 = sensor
        .data
        .iter()
        .zip(&reference.data)
        .map(|(x, y)| {
            let p = displayed(look.matrix.apply(x.map(f64::from)), &tone);
            (0..3).map(|c| (p[c] - f64::from(y[c])).powi(2)).sum::<f64>() / 3.0
        })
        .sum::<f64>()
        / sensor.data.len() as f64;
    assert!(error.sqrt() < 0.02, "{}", error.sqrt());
}

/// Codex review of #631: a low-contrast scene's curve is fitted to its midtones only, and the
/// camera JPEG's bright areas (luminance 0.85 and up) are in neither the fit nor the held-out
/// gates. With 1.2 alone, this frame's curve passed the gates and rendered its bright sky
/// (camera JPEG 0.93) at about 0.28. The second review found the same through the retries'
/// filters: a clipped sky (left out by the refit without clipped pixels), scattered bright
/// pixels (left out away from edges) and sensor values over 1.5 (out of the pairs' range).
#[test]
fn a_narrow_curve_that_darkens_the_bright_areas_is_refused() {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    for (case, sky_value, is_sky) in [
        ("bright sky", 0.9, &(|i: usize| i < 5600) as &dyn Fn(usize) -> bool),
        ("clipped sky", 1.0, &|i: usize| i < 5600),
        ("scattered bright pixels", 0.9, &|i: usize| i.is_multiple_of(8)),
        ("sky over the pairs' range", 1.6, &|i: usize| i < 5600),
    ] {
        let mut sensor = Rgb32f::new(96, 64);
        let mut reference = sensor.clone();
        let mut clipped = vec![false; sensor.data.len()];
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            if is_sky(i) {
                // bright, nearly white in the camera JPEG
                *src = [sky_value; 3];
                *dst = [0.93; 3];
                clipped[i] = case == "clipped sky";
                continue;
            }
            let ev = 0.06 + (i % 31) as f32 * 0.0008;
            *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
            let p = known.apply_f32(*src);
            let y = luminance_2020(p);
            // nearly flat midtones: the fitted curve's extrapolation can't reach the sky
            *dst = p.map(|v| v * (0.2 + (y - 0.07) * 0.05) / y);
        }
        let Some(look) = fit_look(&sensor, &reference, &clipped, None) else { continue };
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        let correction = look.hue_sat.as_ref().and_then(HueSat::new);
        let p = look.matrix.apply([f64::from(sky_value); 3]);
        let p = correction.as_ref().map_or(p, |c| c.apply(p.map(|v| v as f32)).map(f64::from));
        let sky = luma(displayed(p, &tone));
        assert!(sky > 0.8, "{case}: an accepted look must not darken what the camera renders at 0.93: {sky}");
    }
}

/// Third Codex review of #631: for a Sony photo shot with DRO, the fitted curve is lowered to
/// Sony's without DRO after the fit, so it must be checked as lowered. On this frame the
/// fitted curve keeps the sky (0.81 against the fallback's 0.79), and lowered it rendered the
/// sky at 0.61 where the camera JPEG has 0.93.
#[test]
fn a_narrow_curve_is_checked_as_lowered_for_dro() {
    let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i < 5600 {
            *src = [0.9; 3];
            *dst = [0.93; 3];
            continue;
        }
        let ev = 0.06 + (i % 31) as f32 * 0.0008;
        *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
        let p = known.apply_f32(*src);
        let y = luminance_2020(p);
        *dst = p.map(|v| v * (0.6 + (y - 0.07) * 0.25) / y);
    }
    let neutral = luma(displayed([0.9; 3], &ToneMap::new(0.0, 0.0, 0.0)));
    let check = FitContext { pairs: highlights(&sensor, &reference), dro: true, ..FitContext::default() };
    if let Some(look) = fit_look_with(&sensor, &reference, &[], None, &check, None) {
        let look = with_dro_off_tone(look);
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        let correction = look.hue_sat.as_ref().and_then(HueSat::new);
        let p = look.matrix.apply([0.9; 3]);
        let p = correction.as_ref().map_or(p, |c| c.apply(p.map(|v| v as f32)).map(f64::from));
        let sky = luma(displayed(p, &tone));
        assert!(sky > neutral - 0.02, "the DRO-lowered curve must not darken the sky past the fallback ({neutral}): {sky}");
    }
}

/// A black-and-white JPEG of a low-contrast scene (issues #577 and #631): grey pixels, scene luminance spanning
/// under 1.5×, which the old range limit refused before any gate. Its tone curve is fitted.
#[test]
fn a_low_contrast_black_and_white_jpeg_gives_its_tone_curve() {
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        let ev = 0.06 + (i % 31) as f32 * 0.0008;
        *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
        *dst = [0.2 + (luminance_2020(*src) - 0.06) * 3.0; 3];
    }
    let range = knot_range(sensor.data.iter().map(|x| luma(x.map(f64::from))).collect());
    assert!(range < 1.5, "the scene sits below the old limit of 1.5: {range}");
    let look = fit_tone_only(&sensor, &reference, None).expect("the JPEG's tone curve");
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let error = sensor.data.iter().zip(&reference.data).map(|(x, y)| (luma(displayed(x.map(f64::from), &tone)) - f64::from(y[0])).powi(2));
    let rms = (error.sum::<f64>() / sensor.data.len() as f64).sqrt();
    assert!(rms < 0.02, "{rms}");
}

/// [`a_narrow_curve_that_darkens_the_bright_areas_is_refused`] for a black-and-white JPEG: its tone curve is
/// fitted to nearly flat midtones under 1.5×, and the bright sky (camera JPEG 0.93) is left out of the fit.
#[test]
fn a_narrow_black_and_white_curve_that_darkens_the_bright_areas_is_refused() {
    let mut sensor = Rgb32f::new(96, 64);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i < 5600 {
            *src = [0.9; 3];
            *dst = [0.93; 3];
            continue;
        }
        let ev = 0.06 + (i % 31) as f32 * 0.0008;
        *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
        *dst = [0.2 + (luminance_2020(*src) - 0.06) * 0.05; 3];
    }
    if let Some(look) = fit_tone_only(&sensor, &reference, None) {
        let sky = luma(displayed(look.matrix.apply([0.9; 3]), &ToneMap::camera(&look.tone, 0.0, 0.0, 0.0)));
        assert!(sky > 0.8, "an accepted curve must not darken what the camera renders at 0.93: {sky}");
    }
}

#[test]
fn bright_pairs_use_the_effective_jpeg_colour_space() {
    use super::pairs::bright_tone_pairs;
    use lightcraft_codecs::NamedSpace;
    let to_working = REC2020.from_xyz().mul(&lightcraft_color::ADOBE_RGB.to_xyz());
    let valid_adobe = to_working.apply([0.93, 0.80, 0.96]);
    assert!(luma(valid_adobe) >= 0.85);
    let bright = [([0.4; 3], valid_adobe)];
    assert_eq!(bright_tone_pairs(&bright, Some(NamedSpace::AdobeRgb)).0, bright, "valid Adobe RGB tone evidence must survive");
    assert!(bright_tone_pairs(&bright, Some(NamedSpace::Srgb)).0.is_empty(), "the same working pixel clips in sRGB");
    assert!(bright_tone_pairs(&bright, None).0.is_empty(), "unknown primaries keep the conservative check");
    let clipped_adobe = to_working.apply([1.0, 0.90, 0.80]);
    assert!(jpeg_clipped(clipped_adobe, Some(NamedSpace::AdobeRgb)), "a clipped Adobe RGB channel stays out");
}

#[test]
fn look_proxies_keep_the_decoders_effective_jpeg_primaries() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, NamedSpace, Samples};
    let (w, h) = (192usize, 128usize);
    let (raw, tiff) = grey_raw_with_jpeg((w, h), |_, _| 0.2, |_, _| 0.2, [1.0; 3]);
    let t = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    assert_eq!(proxies(&raw, &tiff, &t, PROXY, 0.0, None, None).unwrap().3, None);
    let pixels = vec![230u8; w * h * 3];
    let image = EncodeImage::new(w as u32, h as u32, 3, Samples::U8(&pixels));
    for space in NamedSpace::ALL {
        let icc = lightcraft_codecs::icc::write_named(space);
        let jpeg =
            lightcraft_codecs::encode_jpeg(&image, 95, ChromaSubsampling::S444, &EncodeMeta { icc: Some(&icc), ..Default::default() }).unwrap();
        let mut tagged = tiff[..38].to_vec();
        tagged[30..34].copy_from_slice(&(jpeg.len() as u32).to_le_bytes());
        tagged.extend(jpeg);
        let decoded = crate::files::decode_raw_preview(&tagged, Default::default(), None).unwrap();
        assert_eq!(decoded.space.named, Some(space));
        assert_eq!(decoded.space.origin, lightcraft_codecs::SpaceOrigin::IccMatrixTrc);
        let (_, _, _, effective) = proxies(&raw, &tagged, &t, PROXY, 0.0, None, None).unwrap();
        assert_eq!(effective, Some(space), "the fit must use the decoded ICC primaries");
    }
}

/// Filtering the first bright pair shifts every retry holdout into the old chroma training set.
/// Changing only those holdouts must leave the trained curve unchanged.
#[test]
fn filtered_bright_holdouts_cannot_train_the_chroma_curve() {
    let knots = std::array::from_fn(|i| {
        let x = 0.001 + 0.979 * i as f32 / 31.0;
        [x, x]
    });
    let look = CameraLook { matrix: Mat3::IDENTITY, tone: CameraTone::new(knots).unwrap(), hue_sat: None, fitted_tone: None };
    let map = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let tint = [0.88, 1.0, 1.12];
    let bright: Vec<Pair> = (0..600)
        .map(|i| {
            let y = 0.86 + 0.02 * ((i * 7919 % 601) as f64 / 601.0);
            let x = tint.map(|v| v * y / luma(tint));
            let p = displayed(x, &map);
            let py = luma(p);
            let target = if i == 0 { [0.8; 3] } else { p.map(|v| py + (v - py) * 0.25) };
            (x, target)
        })
        .collect();
    let (extra, held) = super::pairs::bright_tone_pairs(&bright, None);
    assert_eq!(held.len(), bright.len());
    assert_eq!(extra.len(), bright.len() - 1, "only the first pair is filtered out");
    assert!(held[1] && !held[3], "the filtered and original holdout indices must differ");
    let fit = |pairs: &[Pair]| super::hue_sat::fit_chroma_excluding(pairs, &look, &held).expect("enough measured chroma to fit");
    let expected = fit(&bright);
    let changed = |select: &dyn Fn(usize) -> bool| {
        bright
            .iter()
            .enumerate()
            .map(|(i, (x, target))| {
                let y = luma(*target);
                (*x, if select(i) { target.map(|v| y + (v - y) * 2.0) } else { *target })
            })
            .collect::<Vec<Pair>>()
    };
    let holdouts_changed = changed(&|i| held[i]);
    assert_eq!(super::pairs::bright_tone_pairs(&holdouts_changed, None).1, held, "holdout edits must retain eligibility and the split");
    assert_eq!(fit(&holdouts_changed), expected, "a retry holdout changed the trained chroma curve");
    let training_changed = changed(&|i| i % 3 != 0 && !held[i]);
    assert_ne!(fit(&training_changed), expected, "the remaining training samples must still train chroma");
}

#[test]
fn known_jpeg_spaces_use_their_own_clipping_bounds() {
    use lightcraft_codecs::NamedSpace;
    for space in NamedSpace::ALL {
        let rgb = space.rgb_space();
        let to_working = REC2020.from_xyz().mul(&lightcraft_color::bradford(rgb.white, REC2020.white)).mul(&rgb.to_xyz());
        let valid = to_working.apply([0.97, 0.88, 0.88]);
        assert!(luma(valid) >= 0.85, "bright fixture in {space:?}");
        assert!(!jpeg_clipped(valid, Some(space)), "valid {space:?} bright pixel was discarded: {valid:?}");
        assert!(jpeg_clipped(to_working.apply([1.0, 0.9, 0.8]), Some(space)), "a clipped {space:?} channel must stay out");
    }
}

#[test]
fn dro_bright_retries_keep_their_rendered_midtones() {
    let (w, h) = (96usize, 64usize);
    let neutral = ToneMap::new(0.0, 0.0, 0.0);
    let encoded = |v: f64| v.max(0.0).powf(1.0 / 2.2);
    let mut accepted = 0;
    for sky_lo in [0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.2] {
        for target_lo in [0.86, 0.88, 0.90, 0.92] {
            for branch_lo in [0.005, 0.01, 0.02, 0.04] {
                for branch_step in [0.0005, 0.0011, 0.0017] {
                    let (mut sensor, mut reference) = (Rgb32f::new(w, h), Rgb32f::new(w, h));
                    for (i, (s, r)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
                        if i % 10 != 0 {
                            let k = (i * 7919 % 5521) as f32 / 5521.0;
                            *s = [sky_lo + 0.1 * k; 3];
                            *r = [target_lo + 0.04 * k; 3];
                        } else {
                            let ev = branch_lo + (i % 37) as f32 * branch_step;
                            let tint = if i % 30 == 0 { 1.3 } else { 1.0 };
                            *s = [ev * tint, ev, ev * (2.0 - tint)];
                            *r = displayed(s.map(f64::from), &neutral).map(|v| v as f32);
                        }
                    }
                    let check = FitContext { pairs: highlights(&sensor, &reference), dro: true, ..FitContext::default() };
                    if [None, Some(EDGE_CONTRAST)]
                        .into_iter()
                        .any(|edge| fit_partial_on(&sensor, &reference, edge, &check, true, false, None).is_some())
                    {
                        continue;
                    }
                    if fit_pairs(&sensor, &reference).is_some() {
                        continue;
                    }
                    let Some(look) = fit_look_with(&sensor, &reference, &[], None, &check, None) else { continue };
                    accepted += 1;
                    let used = super::look_fit::dro_off(&look.tone);
                    let map = ToneMap::camera(&used, 0.0, 0.0, 0.0);
                    let (pairs, _) = collect_pairs(&sensor, &reference, 0.005, None, false).unwrap();
                    let (mut before, mut after, mut n) = (0.0, 0.0, 0.0);
                    for (x, target) in pairs.iter().step_by(3) {
                        let fallback = displayed(*x, &neutral);
                        let rendered = displayed(look.matrix.apply(*x), &map);
                        for c in 0..3 {
                            before += (encoded(fallback[c]) - encoded(target[c])).powi(2);
                            after += (encoded(rendered[c]) - encoded(target[c])).powi(2);
                            n += 1.0;
                        }
                    }
                    let (before, after) = ((before / n).sqrt(), (after / n).sqrt());
                    assert!(
                        after <= before + MAX_MIDTONE_LOSS + 1e-5,
                        "DRO retry exceeded rendered midtone loss: sky={sky_lo}, target={target_lo}, branches={branch_lo}+i*{branch_step}, rms {before}->{after}"
                    );
                }
            }
        }
    }
    assert!(accepted > 0, "the fixtures must exercise accepted DRO bright retries");
}

/// #3973 / #3452: a fitted matrix whose row is led by another channel's input is refused, so a
/// fit like the Canon EOS 400D's (blue = 2.97·R − 4.50·G + 2.57·B, oranges turned magenta) never
/// becomes a photo's colour; an ordinary fit (a Nikon Z 7II's, from #3865) is kept.
#[test]
fn a_fitted_matrix_led_by_another_channel_is_refused() {
    use super::pairs::plausible_matrix;
    let eos_400d = Mat3([[1.105, 0.017, -0.158], [-0.301, 1.387, -0.076], [2.970, -4.496, 2.569]]);
    // #3452 reports only the third row of its X-S10 fit; the first two here are ordinary
    let x_s10_row = Mat3([[1.2, -0.1, -0.1], [-0.2, 1.3, -0.1], [-1.9, 1.58, 1.39]]);
    let z7_ii = Mat3([[1.791, -0.633, -0.149], [-0.305, 1.390, -0.089], [-0.020, -1.653, 2.675]]);
    assert!(!plausible_matrix(&eos_400d), "blue row led by red");
    assert!(!plausible_matrix(&x_s10_row), "blue row led by green");
    // the 400D's fit on all its pixels: led by blue, but red still weighs 2.07 in the blue row
    let eos_400d_all = Mat3([[1.063, 0.073, -0.169], [-0.205, 1.267, -0.055], [2.066, -3.371, 2.376]]);
    assert!(!plausible_matrix(&eos_400d_all), "red at 2.07 under a blue of only 2.38");
    assert!(plausible_matrix(&z7_ii));
    // an EOS 6D fit that renders a turquoise scene like its camera JPEG keeps red at 1.86 in its blue
    // row, but blue weighs twice that (review of #3992; only the blue row was reported, the first two
    // are the Z 7II's)
    let eos_6d_row = Mat3([z7_ii.0[0], z7_ii.0[1], [1.862, -4.651, 3.871]]);
    assert!(plausible_matrix(&eos_6d_row), "a cross weight of 1.86 under a blue of 3.87 is kept");
    assert!(plausible_matrix(&Mat3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])));
}

/// #5230: a Sony ILCE-7RM3 frame that was almost all olive and yellow bokeh fitted a matrix that passed every
/// holdout gate but tinted grey by 1.45 (cream whites, grey blues). Training pairs spanning only those hues,
/// made by that matrix, are fitted with grey pulled back to neutral; the same kind of fit from a diverse
/// scene (a Nikon Z 7II's) is kept as the least-squares solution.
#[test]
fn a_fit_from_one_hue_keeps_grey_neutral_and_a_diverse_fit_is_unchanged() {
    use super::pairs::{MAX_NEUTRAL_TINT, fit_matrix, neutral_tint};
    let pairs_of = |m: &Mat3, inputs: &[[f64; 3]]| -> Vec<([f64; 3], [f64; 3])> { inputs.iter().map(|x| (*x, m.apply(*x))).collect() };
    let a7r3 = Mat3([[2.1826, -1.3582, 0.2936], [-0.5026, 1.6480, -0.1712], [0.5071, -1.3923, 1.6567]]);
    assert!(neutral_tint(&a7r3) > 1.4, "the reported fit tints grey");
    // olive and yellow hues only, at three brightness levels
    let mut olive = Vec::new();
    for level in [0.15, 0.4, 0.8] {
        for r in 0..5 {
            for g in 0..5 {
                for b in 0..5 {
                    let (r, g, b) = (0.8 + 0.1 * f64::from(r), 0.9 + 0.05 * f64::from(g), 0.2 + 0.075 * f64::from(b));
                    olive.push([level * r, level * g, level * b]);
                }
            }
        }
    }
    let fitted = fit_matrix(&pairs_of(&a7r3, &olive), FitPolicy::StandardPhoto).expect("an anchored fit is kept");
    assert!(neutral_tint(&fitted) <= MAX_NEUTRAL_TINT, "grey is back near neutral: {:?}", fitted.0);
    assert!(neutral_tint(&fitted) < neutral_tint(&a7r3));

    let z7_ii = Mat3([[1.791, -0.633, -0.149], [-0.305, 1.390, -0.089], [-0.020, -1.653, 2.675]]);
    assert!(neutral_tint(&z7_ii) <= MAX_NEUTRAL_TINT);
    let levels = [0.1, 0.35, 0.7, 1.0];
    let mut diverse = Vec::new();
    for r in levels {
        for g in levels {
            for b in levels {
                diverse.push([r, g, b]);
                diverse.push([0.5 * r + 0.05, 0.5 * g + 0.05, 0.5 * b + 0.05]);
            }
        }
    }
    let kept = fit_matrix(&pairs_of(&z7_ii, &diverse), FitPolicy::StandardPhoto).expect("a neutral fit is kept");
    for (row, want) in kept.0.iter().zip(&z7_ii.0) {
        for (got, want) in row.iter().zip(want) {
            assert!((got - want).abs() < 0.03, "{:?} vs {:?}", kept.0, z7_ii.0);
        }
    }
}

/// #6584: a NIKON D800E photo of skin under flash fitted a matrix that tinted grey, and with grey anchored its blue row
/// was still green's weight against blue's: right on skin, but green leaves turned neon and blown skin pink. Pairs of
/// skin hues made by that matrix give no fit; an infrared photo keeps its channel weights.
#[test]
fn a_fit_from_one_hue_with_strongly_cancelling_channels_is_refused() {
    use super::pairs::{MAX_NEUTRAL_TINT, fit_matrix, neutral_tint, plausible_matrix};
    let d800e = Mat3([[1.4609, 0.6691, -0.8806], [-0.2140, 1.0263, 0.0797], [0.4049, -3.2648, 3.9896]]);
    assert!(neutral_tint(&d800e) > MAX_NEUTRAL_TINT && plausible_matrix(&d800e));
    let mut skin = Vec::new();
    for level in [0.15, 0.4, 0.8] {
        for r in 0..5 {
            for g in 0..5 {
                for b in 0..5 {
                    let x = [1.0 + 0.15 * f64::from(r), 0.75 + 0.0625 * f64::from(g), 0.62 + 0.0575 * f64::from(b)].map(|v| level * v);
                    skin.push((x, d800e.apply(x)));
                }
            }
        }
    }
    assert_eq!(fit_matrix(&skin, FitPolicy::StandardPhoto), None);
    assert!(fit_matrix(&skin, FitPolicy::InfraredPhoto).is_some());
}

#[test]
fn infrared_fits_allow_cross_channel_colour_and_tinted_grey() {
    use super::pairs::{MAX_NEUTRAL_TINT, fit_matrix, improves_chromaticity, neutral_tint, plausible_matrix};

    // Both transforms preserve luminance, so normalization leaves the generating matrix
    // as the exact least-squares solution.
    let pairs_for = |matrix: Mat3| {
        let mut pairs = Vec::new();
        let levels = [0.1, 0.3, 0.5, 0.7];
        for r in levels {
            for g in levels {
                for b in levels {
                    let x = [r, g, b];
                    pairs.push((x, matrix.apply(x)));
                }
            }
        }
        pairs
    };
    let red_to_green = luma([1.0, 0.0, 0.0]) / luma([0.0, 1.0, 0.0]);
    let mixed = Mat3([[0.0, 1.0, 0.0], [red_to_green, 1.0 - red_to_green, 0.0], [0.0, 0.0, 1.0]]);
    let pairs = pairs_for(mixed);
    assert!(fit_matrix(&pairs, FitPolicy::StandardPhoto).is_none());
    assert!(fit_profile(&pairs).is_none());
    let infrared = fit_matrix(&pairs, FitPolicy::InfraredPhoto).expect("infrared allows the channel mix");
    assert!(!plausible_matrix(&infrared));
    assert!(neutral_tint(&infrared) <= MAX_NEUTRAL_TINT);
    assert!(improves_chromaticity(&pairs, &infrared, &mixed, FitPolicy::InfraredPhoto));
    assert!(!improves_chromaticity(&pairs, &infrared, &mixed, FitPolicy::StandardPhoto));

    let tinted = Mat3([[0.75, 0.0, 0.0], [0.25 * red_to_green, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    let pairs = pairs_for(tinted);
    let standard = fit_matrix(&pairs, FitPolicy::StandardPhoto).expect("standard fits anchor grey");
    let infrared = fit_matrix(&pairs, FitPolicy::InfraredPhoto).expect("infrared fits retain the tint");
    let (pooled, _) = fit_profile(&pairs).expect("pooled fits retain a plausible tint");
    assert!(neutral_tint(&standard) <= MAX_NEUTRAL_TINT);
    assert!(neutral_tint(&infrared) > MAX_NEUTRAL_TINT);
    assert_eq!(infrared, pooled);
    assert!(improves_chromaticity(&pairs, &infrared, &tinted, FitPolicy::InfraredPhoto));
    assert!(!improves_chromaticity(&pairs, &infrared, &tinted, FitPolicy::StandardPhoto));
}

/// Build camera JPEGs that apply none, some, or all of an off-centre database vignette before distortion and
/// framing. Both the file look and the pooled colour and tone samples must follow the JPEG in the default crop.
#[test]
fn external_profile_vignetting_precedes_geometry_in_every_orientation() {
    let mut scene = profile_geometry_scene(416, 288);
    // Leave headroom for nonuniform WB and source-position vignetting in the generated JPEG.
    scene.map_in_place(|p| p.map(|v| v * 0.3));
    let mut raw = profile_geometry_raw(&scene, [1.25, 1.0, 0.8]);
    let transform = lightcraft_raw::color::camera_transform(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
    assert!(transform.wb.windows(2).any(|v| (v[0] - v[1]).abs() > 0.01), "the fixture must exercise nonuniform as-shot WB");
    assert!(transform.matrix_is_fallback);
    let mut sensor = sensor_proxy(&raw, 2, 384).unwrap();
    assert_eq!((sensor.width, sensor.height), (384, 256));
    let mut lens = synthetic_profile_lens();
    let vignette =
        lightcraft_develop::EmbeddedVignette { k: [1.15, 0.3, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.34, 0.62), radius: 0.6 };
    lens.vignette = Some(vignette);
    sensor.map_in_place(|p| {
        transform.matrix.apply_f32(std::array::from_fn(|i| p[i] * transform.wb[i] * 2f32.powf(transform.baseline_exposure as f32)))
    });
    let framing = Cr3Framing { scale: 0.95, offset: [0.006, -0.004] };
    let shade = |image: &mut Rgb32f, share: f64| {
        let (w, h) = (image.width, image.height);
        for (i, p) in image.data.iter_mut().enumerate() {
            let source = lightcraft_geom::Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
            let full = lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, source, w as f64, h as f64);
            *p = p.map(|v| v * (1.0 + share * (full - 1.0)) as f32);
        }
    };
    for (share, orientations) in [(0.0, &[1, 6][..]), (0.45, &[2, 5, 7]), (1.0, &[3, 4, 8])] {
        let mut shaded = sensor.clone();
        shade(&mut shaded, share);
        let expected = profile_geometry_target(&shaded, &lens, framing);
        let mut target = expected.clone();
        target.map_in_place(|p| p.map(|v| v.powf(0.7)));
        let to_srgb = lightcraft_color::SRGB.from_xyz().mul(&REC2020.to_xyz());
        assert!(
            target.data.iter().filter(|p| p.iter().all(|v| v.is_finite())).flat_map(|p| to_srgb.apply_f32(*p)).all(|v| (0.0..=1.0).contains(&v)),
            "the synthetic JPEG must have headroom"
        );
        let file = profile_geometry_file(&target, craft_tiff::IfdBuilder::new());
        let mut wrong_order = profile_geometry_target(&sensor, &lens, framing);
        shade(&mut wrong_order, share);
        for &exif in orientations {
            let orientation = lightcraft_geom::Orientation::from_exif(exif);
            raw.orientation = orientation;
            let oriented_lens = lightcraft_pipeline::optics::reorient_lens(&lens, orientation, 384.0, 256.0);
            let (aligned, reference, _, _) = super::look_fit::look_proxies(&raw, &file, &transform, None, Some(&oriented_lens)).unwrap();
            let mut no_warp = oriented_lens;
            no_warp.warp = None;
            let (baseline, _, _, _) = super::look_fit::look_proxies(&raw, &file, &transform, None, Some(&no_warp)).unwrap();
            assert!(
                aligned.data.iter().flatten().zip(baseline.data.iter().flatten()).any(|(a, b)| a.to_bits() != b.to_bits()),
                "orientation {exif}: profile geometry must be accepted with identical vignetting on both routes"
            );
            let mut displayed = aligned.clone();
            displayed.map_in_place(|p| p.map(|v| v.powf(0.7)));
            let rms = geometry_rms(&displayed, &reference);
            assert!(rms < 0.009, "orientation {exif}: WB exactly once and matching frames: {rms}");
            let truth = reference_at(&expected, &aligned);
            let correct_error = geometry_rms(&aligned, &truth);
            if share > 0.0 {
                let wrong_error = geometry_rms(&aligned, &reference_at(&wrong_order, &aligned));
                assert!(
                    correct_error < wrong_error,
                    "orientation {exif}, share {share}: source {correct_error} vs output-position gain {wrong_error}"
                );
            }
            let samples = profile_samples(&raw, &file, None, Some(&oriented_lens)).expect("pooled samples with source-position vignetting");
            assert!(samples.colour.len() >= 256 && samples.tone.len() >= 256);
            let display = |camera| transform.matrix.apply(camera).map(|v| v.powf(0.7));
            let colour_error = samples
                .colour
                .iter()
                .map(|(camera, reference)| display(*camera).iter().zip(reference).map(|(v, r)| (v - r).powi(2)).sum::<f64>())
                .sum::<f64>()
                / (3 * samples.colour.len()) as f64;
            let tone_error =
                samples.tone.iter().map(|(camera, reference)| (luma(display(*camera)) - reference).powi(2)).sum::<f64>() / samples.tone.len() as f64;
            assert!(colour_error.sqrt() < 0.009, "orientation {exif}, share {share}: pooled colour RMS {}", colour_error.sqrt());
            assert!(tone_error.sqrt() < 0.009, "orientation {exif}, share {share}: pooled tone RMS {}", tone_error.sqrt());
            // Missing geometry must retain the existing unaligned correspondence path.
            let (plain, plain_ref, plain_clip, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, None).unwrap();
            let (fallback, fallback_ref, fallback_clip, _) = proxies(&raw, &file, &transform, PROXY, 0.0, None, Some(&Default::default())).unwrap();
            assert_eq!(plain.data, fallback.data);
            assert_eq!(plain_ref.data, fallback_ref.data);
            assert_eq!(plain_clip, fallback_clip);
        }
    }
}

/// A lens database's vignetting correction reaches the fit in the share the camera JPEG shows: a JPEG with none, part
/// or all of it is measured as such, and a JPEG without enough usable pixels keeps the whole correction.
#[test]
fn camera_vignetting_amount_measures_the_share_the_jpeg_shows() {
    use lightcraft_develop::EmbeddedVignette;
    let vignette = EmbeddedVignette { k: [2.0, 1.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let (w, h) = (96, 64);
    let gain = |i: usize| {
        lightcraft_pipeline::optics::embedded_vignette_gain(
            &vignette,
            lightcraft_geom::Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5),
            w as f64,
            h as f64,
        ) as f32
    };
    // a scene of unrelated brightnesses (no gradient for the vignetting to hide in), darkened by the lens
    let mut seed = 12345u32;
    let mut sensor = Rgb32f::new(w, h);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let v = 0.02 + 0.4 * (seed >> 8) as f32 / (1u32 << 24) as f32;
        *p = [v, v * 0.9, v * 0.7].map(|c| c / gain(i));
    }
    let clipped = vec![false; w * h];
    for shown in [0.0, 0.4, 1.0] {
        let mut reference = sensor.clone();
        for (i, p) in reference.data.iter_mut().enumerate() {
            let g = 1.0 + (gain(i) - 1.0) * shown;
            *p = p.map(|c| (c * g).powf(1.0 / 2.2).min(1.0));
        }
        let amount = camera_vignetting_amount(&sensor, &reference, &clipped, &vignette, ProxyFrame::new(lightcraft_geom::Orientation::Normal));
        assert!((amount - f64::from(shown)).abs() < 0.051, "the JPEG shows {shown}, measured {amount}");
    }
    // too few pixels to measure on: the whole correction, although this JPEG shows none of it
    let (tw, th) = (8, 8);
    let mut tiny = Rgb32f::new(tw, th);
    for (i, p) in tiny.data.iter_mut().enumerate() {
        let g = lightcraft_pipeline::optics::embedded_vignette_gain(
            &vignette,
            lightcraft_geom::Point::new((i % tw) as f64 + 0.5, (i / tw) as f64 + 0.5),
            tw as f64,
            th as f64,
        ) as f32;
        let v = 0.05 + 0.05 * ((i * 7) % 8) as f32;
        *p = [v, v * 0.9, v * 0.7].map(|c| c / g);
    }
    let mut tiny_reference = tiny.clone();
    tiny_reference.map_in_place(|p| p.map(|c| c.powf(1.0 / 2.2)));
    let frame = ProxyFrame::new(lightcraft_geom::Orientation::Normal);
    assert_eq!(camera_vignetting_amount(&tiny, &tiny_reference, &[false; 64], &vignette, frame), 1.0);
}

/// A camera that renders some hues brighter than others doesn't read as vignetting where those hues gather toward
/// the corners: the JPEG without any correction, whose blue pixels (more of them toward the corners) the camera
/// renders brighter, is measured as showing none of it.
#[test]
fn camera_vignetting_amount_is_not_misled_by_hues_gathered_in_the_corners() {
    use lightcraft_develop::EmbeddedVignette;
    let vignette = EmbeddedVignette { k: [2.0, 1.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let (w, h) = (96, 64);
    let mut seed = 54321u32;
    let mut random = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / (1u32 << 24) as f32
    };
    let mut sensor = Rgb32f::new(w, h);
    let mut reference = Rgb32f::new(w, h);
    for (i, (s, r)) in sensor.data.iter_mut().zip(reference.data.iter_mut()).enumerate() {
        let point = lightcraft_geom::Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
        let gain = lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, point, w as f64, h as f64) as f32;
        let radius = ((point.x / w as f64 - 0.5).hypot(point.y / h as f64 - 0.5) / 0.5f64.hypot(0.5)) as f32;
        let v = (0.02 + 0.4 * random()) / gain;
        let blue = random() < radius;
        *s = if blue { [0.4 * v, 0.6 * v, v] } else { [v, 0.6 * v, 0.4 * v] };
        let brightness = if blue { 1.6 } else { 1.0 };
        *r = s.map(|c| (c * brightness).powf(1.0 / 2.2).min(1.0));
    }
    let clipped = vec![false; w * h];
    let amount = camera_vignetting_amount(&sensor, &reference, &clipped, &vignette, ProxyFrame::new(lightcraft_geom::Orientation::Normal));
    assert!(amount < 0.051, "the JPEG shows no correction, measured {amount}");
}

/// A CR3 sensor proxy moved to its camera JPEG's framing gets the vignetting gain of the position each pixel shows,
/// not of where it lands.
#[test]
fn the_vignetting_gain_of_a_framed_proxy_is_taken_where_its_pixels_come_from() {
    use lightcraft_develop::EmbeddedVignette;
    let vignette = EmbeddedVignette { k: [2.0, 1.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let (w, h) = (96, 64);
    let framing = Cr3Framing { scale: 0.92, offset: [0.02, -0.015] };
    let frame = ProxyFrame { orientation: lightcraft_geom::Orientation::Normal, framing: Some(framing), lens: None };
    let gains = vignetting_gains(&Rgb32f::new(w, h), &vignette, frame);
    for i in [0, w - 1, w * h / 2 + w / 3, w * h - 1] {
        let (x, y) = framing.source((i % w) as f32 + 0.5, (i / w) as f32 + 0.5, w, h);
        let expected = lightcraft_pipeline::optics::embedded_vignette_gain(
            &vignette,
            lightcraft_geom::Point::new(f64::from(x), f64::from(y)),
            w as f64,
            h as f64,
        );
        assert!((gains[i] - expected).abs() < 1e-9, "pixel {i}: {} vs {expected}", gains[i]);
    }
}

/// What `camera_vignetting_amount` can't measure on keeps the whole correction: proxies of different sizes, and a flat
/// scene, where every share ranks alike (a tie keeps the larger share, the correction a camera JPEG usually has).
/// Clipped and black pixels are left out: here they sit where the correction would brighten or darken them most and
/// would pull the share of a JPEG without any correction up. A JPEG clips highlights the sensor doesn't, so pixels
/// clipped in the JPEG are left out without the sensor's clip mask too. Non-finite pixels don't spoil the measurement.
#[test]
fn camera_vignetting_amount_falls_back_and_leaves_out_what_it_cannot_measure() {
    use lightcraft_develop::EmbeddedVignette;
    let vignette = EmbeddedVignette { k: [2.0, 1.0, 0.0, 0.0, 0.0].into(), center: lightcraft_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let (w, h) = (96, 64);
    let gains: Vec<f32> = (0..w * h)
        .map(|i| {
            let point = lightcraft_geom::Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
            lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, point, w as f64, h as f64) as f32
        })
        .collect();
    let measure = |sensor: &Rgb32f, reference: &Rgb32f, clipped: &[bool]| {
        camera_vignetting_amount(sensor, reference, clipped, &vignette, ProxyFrame::new(lightcraft_geom::Orientation::Normal))
    };
    let unclipped = vec![false; w * h];

    let mut flat = Rgb32f::new(w, h);
    flat.data.fill([0.2, 0.18, 0.14]);
    assert_eq!(measure(&flat, &flat, &unclipped), 1.0, "a tie keeps the whole correction");
    assert_eq!(measure(&flat, &Rgb32f::new(w, h / 2), &unclipped), 1.0, "proxies of different sizes");

    // a scene of unrelated brightnesses, darkened by the lens, and its JPEG without any correction
    let mut seed = 777u32;
    let mut sensor = Rgb32f::new(w, h);
    for (p, g) in sensor.data.iter_mut().zip(&gains) {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let v = 0.02 + 0.4 * (seed >> 8) as f32 / (1u32 << 24) as f32;
        *p = [v, v * 0.9, v * 0.7].map(|c| c / g);
    }
    let mut reference = sensor.clone();
    reference.data.iter_mut().for_each(|p| *p = p.map(|c| c.powf(1.0 / 2.2)));
    assert!(measure(&sensor, &reference, &unclipped) < 0.051);
    let mut sorted = gains.clone();
    sorted.sort_by(f32::total_cmp);
    let (low, high) = (sorted[w * h / 4], sorted[w * h * 3 / 4]);

    // the quarter the correction brightens most, clipped white in the JPEG
    let corners: Vec<bool> = gains.iter().map(|g| *g >= high).collect();
    let mut clipped_reference = reference.clone();
    clipped_reference.data.iter_mut().zip(&corners).filter(|(_, c)| **c).for_each(|(p, _)| *p = [1.0; 3]);
    let amount = measure(&sensor, &clipped_reference, &corners);
    assert!(amount < 0.051, "clipped pixels are left out: measured {amount}");
    let amount = measure(&sensor, &clipped_reference, &unclipped);
    assert!(amount < 0.051, "pixels clipped in the JPEG alone are left out: measured {amount}");
    let mut bright_reference = reference.clone();
    bright_reference.data.iter_mut().zip(&corners).filter(|(_, c)| **c).for_each(|(p, _)| *p = [0.97; 3]);
    let amount = measure(&sensor, &bright_reference, &unclipped);
    assert!(amount > 0.1, "the same pixels, just below the clip, would have pulled the share up: {amount}");

    // the quarter it brightens least, black in the JPEG
    let mut dark_reference = reference.clone();
    let darkened = |level: f32| {
        let mut r = dark_reference.clone();
        r.data.iter_mut().zip(&gains).filter(|(_, g)| **g <= low).for_each(|(p, _)| *p = [level; 3]);
        r
    };
    let amount = measure(&sensor, &darkened(0.0), &unclipped);
    assert!(amount < 0.051, "black pixels are left out: measured {amount}");
    let amount = measure(&sensor, &darkened(1e-3), &unclipped);
    assert!(amount > 0.1, "the same pixels, measurable, would have pulled the share up: {amount}");

    // non-finite pixels in either proxy
    for i in (0..w * h).step_by(37) {
        sensor.data[i] = [f32::NAN, 0.1, 0.1];
        dark_reference.data[i + 1] = [f32::INFINITY; 3];
    }
    let amount = measure(&sensor, &dark_reference, &unclipped);
    assert!(amount < 0.051, "non-finite pixels are left out: measured {amount}");
}

/// A sensor proxy of a photo turned upright gets the gain of where each pixel lands in the upright frame the lens
/// profile describes: with the optical centre off the middle, pixel (x, y) of a 96 × 64 sensor turned a quarter
/// clockwise takes the gain at (64 - y, x) of the 64 × 96 upright frame, and turned anticlockwise at (y, 96 - x).
#[test]
fn the_vignetting_gain_of_a_turned_proxy_is_taken_in_the_upright_frame() {
    use lightcraft_develop::EmbeddedVignette;
    use lightcraft_geom::{Orientation, Point};
    let vignette = EmbeddedVignette { k: [2.0, 1.0, 0.0, 0.0, 0.0].into(), center: Point::new(0.3, 0.6), radius: 0.6 };
    let (w, h) = (96usize, 64usize);
    let (wf, hf) = (w as f64, h as f64);
    let normal = vignetting_gains(&Rgb32f::new(w, h), &vignette, ProxyFrame::new(Orientation::Normal));
    for (orientation, upright) in [
        (Orientation::Rotate90, (|x: f64, y: f64, _: f64, h: f64| (h - y, x)) as fn(f64, f64, f64, f64) -> (f64, f64)),
        (Orientation::Rotate270, |x, y, w, _| (y, w - x)),
    ] {
        let gains = vignetting_gains(&Rgb32f::new(w, h), &vignette, ProxyFrame::new(orientation));
        let mut differ = 0;
        for i in 0..w * h {
            let (x, y) = upright((i % w) as f64 + 0.5, (i / w) as f64 + 0.5, wf, hf);
            let expected = lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, Point::new(x, y), hf, wf);
            assert!((gains[i] - expected).abs() < 1e-9, "{orientation:?}, pixel {i}: {} vs {expected}", gains[i]);
            differ += usize::from((gains[i] - normal[i]).abs() > 1e-3);
        }
        assert!(differ > w * h / 2, "{orientation:?}: the turn matters for this lens ({differ} pixels differ)");
    }
}

/// A CR3 sensor proxy moved to its camera JPEG's framing is measured with the gain of where its pixels come from: the
/// share a JPEG with the whole correction shows is found with the framing, and missed without it.
#[test]
fn camera_vignetting_amount_follows_a_cr3_proxys_framing() {
    use lightcraft_develop::EmbeddedVignette;
    use lightcraft_geom::{Orientation, Point};
    let vignette = EmbeddedVignette { k: [2.0, 1.0, 0.0, 0.0, 0.0].into(), center: Point::new(0.5, 0.5), radius: 0.6 };
    let (w, h) = (96usize, 64usize);
    let framing = Cr3Framing { scale: 0.8, offset: [0.08, -0.06] };
    // a scene of unrelated brightnesses, one per sensor pixel
    let scene = |x: f32, y: f32| {
        let seed = (x.floor() as u32).wrapping_mul(73_856_093) ^ (y.floor() as u32).wrapping_mul(19_349_663);
        0.02 + 0.4 * (seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) >> 8) as f32 / (1u32 << 24) as f32
    };
    // the framed proxy: pixel q shows the vignetted sensor at `framing.source(q)`
    let mut sensor = Rgb32f::new(w, h);
    let mut source_gains = Vec::with_capacity(w * h);
    for (i, p) in sensor.data.iter_mut().enumerate() {
        let (x, y) = framing.source((i % w) as f32 + 0.5, (i / w) as f32 + 0.5, w, h);
        let g = lightcraft_pipeline::optics::embedded_vignette_gain(&vignette, Point::new(f64::from(x), f64::from(y)), w as f64, h as f64) as f32;
        let v = scene(x, y) / g;
        *p = [v, v * 0.9, v * 0.7];
        source_gains.push(g);
    }
    let clipped = vec![false; w * h];
    let measure = |reference: &Rgb32f, framing: Option<Cr3Framing>| {
        camera_vignetting_amount(&sensor, reference, &clipped, &vignette, ProxyFrame { orientation: Orientation::Normal, framing, lens: None })
    };
    for shown in [0.0f32, 0.75, 1.0] {
        let mut reference = sensor.clone();
        for (p, g) in reference.data.iter_mut().zip(&source_gains) {
            *p = p.map(|c| (c * (1.0 + (g - 1.0) * shown)).powf(1.0 / 2.2));
        }
        let framed = measure(&reference, Some(framing));
        assert!((framed - f64::from(shown)).abs() < 0.051, "the JPEG shows {shown}, measured {framed} with the framing");
        if shown == 1.0 {
            let unframed = measure(&reference, None);
            assert!(unframed < 0.9, "without the framing the gains are taken at the wrong places: {unframed}");
        }
    }
}

/// The measured colour a partial look takes ([`measured_colour`]) develops the sensor proxy as the model's spectral
/// matrices develop the raw, keeps white white, and is absent for a model without them or a file with its own.
#[test]
fn measured_colour_is_the_spectral_matrices_in_the_proxy_space() {
    let raw = raw_of(RawFormat::Cr3, "Canon", "Canon EOS R50", Default::default());
    let generic = camera_transform(&raw, as_shot_white_xy(&raw));
    assert!(generic.matrix_is_fallback);
    let colour = measured_colour(&raw, &generic).expect("the EOS R50 shares the EOS R10's matrices");
    let mut filled = raw.clone();
    assert!(lightcraft_raw::spectral::find(Some("Canon"), "Canon EOS R10").unwrap().fill(&mut filled.color));
    let spectral = camera_transform(&filled, as_shot_white_xy(&filled));
    for balanced in [[1.0, 1.0, 1.0], [0.8, 0.3, 0.1], [0.05, 0.2, 0.9]] {
        let (via_proxy, direct) = (colour.apply(generic.matrix.apply(balanced)), spectral.matrix.apply(balanced));
        assert!((0..3).all(|c| (via_proxy[c] - direct[c]).abs() < 1e-9), "{via_proxy:?} vs {direct:?}");
    }
    let white = colour.apply([1.0; 3]);
    assert!(white.iter().all(|v| (v - 1.0).abs() < 1e-4), "{white:?}");
    assert!(colour != Mat3::IDENTITY);

    let unknown = raw_of(RawFormat::Cr3, "Canon", "Canon EOS Unknown", Default::default());
    assert!(measured_colour(&unknown, &camera_transform(&unknown, as_shot_white_xy(&unknown))).is_none());
    assert!(measured_colour(&filled, &spectral).is_none(), "a file with matrices of its own");

    // without multipliers the generic and the spectral transform balance the raw differently: no measured colour
    let mut unbalanced = raw.clone();
    unbalanced.wb_multipliers = None;
    let generic = camera_transform(&unbalanced, as_shot_white_xy(&unbalanced));
    let mut spectral_color = unbalanced.color.clone();
    assert!(lightcraft_raw::spectral::find(Some("Canon"), "Canon EOS R50").unwrap().fill(&mut spectral_color));
    let spectral = lightcraft_raw::color::camera_transform_of(&spectral_color, as_shot_white_xy(&unbalanced));
    assert!(generic.wb != spectral.wb, "{:?} vs {:?}", generic.wb, spectral.wb);
    assert!(measured_colour(&unbalanced, &generic).is_none(), "the transforms balance the raw differently");
}

#[test]
fn unprofiled_partial_look_checks_the_subject_colour_after_fitting_chroma() {
    // The camera renders the wall brighter than the subject. Changing only the subject's
    // colour keeps both tone candidates, but can change which completed look is closer.
    for (subject, colour_matches) in [([1.0, 0.7, 0.55], true), ([1.0, 0.2, 0.3], false)] {
        let wall = |i: usize| i * 17 % 10 < 7;
        let mut sensor = Rgb32f::new(96, 64);
        let mut reference = sensor.clone();
        for (i, (x, t)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let y = 0.012 + 0.12 * ((i * 7919) % 6143) as f32 / 6143.0;
            let source = if wall(i) { [1.0, 0.12, 0.55] } else { [1.0, 0.7, 0.55] };
            let target = if wall(i) { [1.0, 0.04, 0.45] } else { subject };
            *x = source.map(|c| c * y / luminance_2020(source));
            let out = (0.017 + y * 1.6) * if wall(i) { 1.2 } else { 1.0 };
            *t = target.map(|c| c * out / luminance_2020(target));
        }
        let check = FitContext { pairs: highlights(&sensor, &reference), ..FitContext::default() };
        let filtered = fit_partial_with(&sensor, &reference, &check, false, None).unwrap();
        let selected = fit_partial(&sensor, &reference, &check, None).unwrap();
        if colour_matches {
            assert_eq!(selected.tone, filtered.tone, "keep the useful filtered subject tone");
        } else {
            // Every pixel is eligible for both training lists, so every third is held out of both.
            let error = |look: &CameraLook| {
                let map = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
                sensor
                    .data
                    .iter()
                    .zip(&reference.data)
                    .enumerate()
                    .step_by(3)
                    .filter(|(i, _)| !wall(*i))
                    .map(|(_, (x, t))| {
                        let p = displayed(look.matrix.apply(x.map(f64::from)), &map);
                        p.into_iter().zip(t).map(|(v, t)| (v.max(0.0).powf(1.0 / 2.2) - f64::from(*t).powf(1.0 / 2.2)).powi(2)).sum::<f64>()
                    })
                    .sum::<f64>()
            };
            assert!(error(&selected) < error(&filtered), "the filtered curve worsens subject colour after fitting chroma");
        }
    }
}

#[test]
fn convex_shadow_toe_extends_smoothly_below_first_knot() {
    let encoded = |v: f32| v.max(0.0).powf(1.0 / 2.2);
    // A convex camera toe whose training distribution starts at x0 = 0.03 (e.g. a scene whose
    // 96 px proxy had too few dark pixels for `fit_tone_with_shadows`).
    let true_curve = |x: f32| 0.92 * (x / (x + 0.14)).powf(1.7);
    let fitted = sampled(true_curve, 0.03, 0.55).with_chroma([1.2, 1.1, 1.0, 1.0, 0.95, 0.9, 0.7, 0.4]).unwrap();
    let extended = extend_toe(&fitted);

    assert_eq!(extended.chroma(), fitted.chroma());
    assert_eq!(extended.apply(0.0), 0.0);
    assert!(extended.knots()[0][0] < fitted.knots()[0][0], "toe knots added below x0");
    // Highlight shoulder knots stay bit-for-bit identical.
    assert_eq!(extended.knots()[30], fitted.knots()[30]);
    assert_eq!(extended.knots()[31], fitted.knots()[31]);
    assert_eq!(extended.apply(1.5), fitted.apply(1.5));
    assert_eq!(extended.apply_rolloff(1.5), fitted.apply_rolloff(1.5));
    // Below x0, the extended curve moves strictly closer to the true convex toe than the straight chord.
    for x in [0.004f32, 0.008, 0.015] {
        let target = true_curve(x);
        assert!(
            (extended.apply(x) - target).abs() < (fitted.apply(x) - target).abs() * 0.5,
            "at {x}: extended {} vs fitted {} (target {target})",
            extended.apply(x),
            fitted.apply(x)
        );
    }
    // Over the fitted range, thinning stays within one 8-bit encoded step.
    for [x, _] in fitted.knots() {
        let change = (encoded(extended.apply(*x)) - encoded(fitted.apply(*x))).abs();
        assert!(change <= THIN_TOLERANCE + 1e-5, "at {x}: drifted by {change}");
    }
    // Strictly increasing over all luminances.
    assert!(extended.knots().windows(2).all(|w| w[1][0] > w[0][0] && w[1][1] >= w[0][1]));

    // Linear, lifted-black (concave), already-dark and narrow curves stay completely untouched.
    let linear = sampled(|x| (2.0 * x).min(0.95), 0.02, 0.40);
    assert_eq!(extend_toe(&linear), linear, "linear curve stays untouched");
    let lifted_black = sampled(|x| (0.03 + 1.5 * x).min(0.95), 0.02, 0.40);
    assert_eq!(extend_toe(&lifted_black), lifted_black, "lifted-black curve stays untouched");
    let already_dark = sampled(true_curve, 0.003, 0.55);
    assert!(already_dark.knots()[0][1] <= 0.002);
    assert_eq!(extend_toe(&already_dark), already_dark, "already-dark curve stays untouched");
    let narrow = sampled(true_curve, 0.08, 0.115);
    assert!(narrow.knots()[31][0] < narrow.knots()[0][0] * 1.5);
    assert_eq!(extend_toe(&narrow), narrow, "narrow curve stays untouched so highlights_hold is not bypassed");
}

#[test]
fn dro_off_lowers_shadows_below_the_fitted_curves_first_knot() {
    let dro_off = sony_dro_off_tone().expect("built-in Sony DRO-off curve is valid");
    // The built-in DRO-off curve itself includes a real convex dark toe below 0.015.
    assert!(dro_off.knots()[0][0] < 0.01, "DRO-off first knot must reach shadows: {:?}", dro_off.knots()[0]);
    assert!(
        dro_off.apply(0.008) < dro_off.apply(0.016) * 0.5,
        "DRO-off toe must be convex below 0.016: {} vs half of {}",
        dro_off.apply(0.008),
        dro_off.apply(0.016)
    );

    // A DRO-lifted photo whose first knot begins high (0.025) with a lifted/linear shadow toe:
    // clamping only at existing knots would leave a straight chord from (0, 0) to (0.025, dro_off(0.025))
    // far brighter than `dro_off` at 0.004..0.015.
    let xs: [f32; 32] = std::array::from_fn(|i| 0.025 * 1.105f32.powi(i as i32));
    let lifted = dro_test_look(&xs, &|x| (0.025 + 1.8 * x).min(0.95));
    let fixed = with_dro_off_tone(lifted.clone());
    assert_lowered(&lifted, &fixed, "high-x0 DRO-lifted");
    assert!(fixed.tone.knots()[0][0] < xs[0], "lower DRO-off toe knots must be prepended");
    let chord_at_008 = dro_off.apply(xs[0]) * (0.008 / xs[0]);
    assert!(
        fixed.tone.apply(0.008) <= dro_off.apply(0.008) + 1e-4 && fixed.tone.apply(0.008) < chord_at_008 * 0.65,
        "at 0.008: fixed {} vs dro_off {} vs straight chord {chord_at_008}",
        fixed.tone.apply(0.008),
        dro_off.apply(0.008)
    );
}

#[test]
fn toe_extrapolation_keeps_the_unextended_fit_when_held_out_shadows_disagree() {
    // 120 linear shadow samples (< 1/32 of 9216, so bin 0's median still sits in the convex
    // midtones above them) paired with 9096 convex midtone samples: the independent dark holdout
    // measures y = x and must reject convex toe extrapolation below knot[0].
    let mut sensor = Rgb32f::new(96, 96);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i < 120 {
            let x = 0.002 + (i as f32 / 119.0) * 0.012;
            *src = [x; 3];
            *dst = [x; 3];
        } else {
            let t = ((i - 120) * 7919 % 9096) as f32 / 9095.0;
            let x = 0.015 + t * 0.40;
            let y = (0.015 * (x / 0.015).powf(1.8)).min(0.84);
            *src = [x; 3];
            *dst = [y; 3];
        }
    }
    let (pairs, _) = collect_pairs(&sensor, &reference, f32::NEG_INFINITY, None, false).unwrap();
    let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
    let extended = extend_toe(&selected);
    assert_ne!(extended, selected, "unconstrained extend_toe would bend the curve below knot[0]");
    assert!(
        (selected.apply(0.006) - 0.006).abs() < (extended.apply(0.006) - 0.006).abs() * 0.5,
        "held-out linear shadows must keep the unextended fit at 0.006: selected {} vs extended {}",
        selected.apply(0.006),
        extended.apply(0.006)
    );
}

#[test]
fn flat_dark_shadows_do_not_extend_toe_unchecked() {
    // Lifted-black style: 120 dark samples below x = 0.01 all held flat at JPEG 0.012 (giving
    // rank correlation 0) under a steep convex midtone curve starting near (0.011, 0.016).
    // Plentiful flat dark samples must keep the unextended curve instead of extrapolating a
    // darker toe unchecked.
    let mut sensor = Rgb32f::new(96, 96);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i < 120 {
            let x = 0.002 + (i as f32 / 119.0) * 0.008;
            *src = [x; 3];
            *dst = [0.012; 3];
        } else {
            let t = ((i - 120) * 7919 % 9096) as f32 / 9095.0;
            let x = 0.011 + t * 0.30;
            let y = (0.016 * (x / 0.011).powf(2.0)).min(0.84);
            *src = [x; 3];
            *dst = [y; 3];
        }
    }
    let (pairs, _) = collect_pairs(&sensor, &reference, f32::NEG_INFINITY, None, false).unwrap();
    let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, false, |x| x).unwrap();
    let extended = extend_toe(&selected);
    assert_ne!(extended, selected, "unconstrained extend_toe would darken below knot[0]");
    assert!(
        (selected.apply(0.0055) - 0.012).abs() < (extended.apply(0.0055) - 0.012).abs() * 0.7,
        "flat lifted-black shadows must keep the unextended curve at 0.0055: selected {} vs extended {}",
        selected.apply(0.0055),
        extended.apply(0.0055)
    );

    // Same lifted-black distribution in `fit_profile_tone` must also keep `full` unextended.
    let samples: Vec<([f64; 3], f64)> =
        sensor.data.iter().zip(&reference.data).map(|(s, r)| (s.map(f64::from), f64::from(luminance_2020(*r)))).collect();
    let full = fit_tone(samples.iter().map(|(x, y)| (luma(*x), *y)).collect()).unwrap();
    let pooled = fit_profile_tone(&samples, &Mat3::IDENTITY).expect("pooled curve with flat dark shadows");
    assert_eq!(pooled, full, "fit_profile_tone must return full unextended curve on plentiful flat dark samples");
}

#[test]
fn toe_and_pooled_extensions_stay_within_thin_tolerance_and_keep_pooled_tail() {
    let encoded = |v: f32| v.max(0.0).powf(1.0 / 2.2);
    let pooled = sampled(camera_curve, 0.0005, 0.9);
    let profile = Mat3([[1.2, -0.1, -0.1], [-0.1, 1.1, 0.0], [0.0, -0.2, 1.2]]);
    let chroma = [1.3, 1.2, 1.1, 1.0, 1.0, 0.9, 0.7, 0.4];

    // 1. Dark photo curve with convex toe starting at x0 = 0.012 and ending at 0.06, well below
    // `pooled`'s 0.9: single-pass thinning keeps both the shadow toe and the pooled continuation
    // while staying within `THIN_TOLERANCE` of `orig` across every taught knot.
    let smooth_dark = sampled(|x| 0.9 * (x / (x + 0.14)).powf(1.7), 0.012, 0.06).with_chroma(chroma).unwrap();
    let with_toe = extend_toe(&smooth_dark);
    assert_ne!(with_toe, smooth_dark, "convex dark photo curve gets a toe");
    let look = CameraLook { matrix: profile, tone: with_toe, hue_sat: None, fitted_tone: Some(smooth_dark) };
    let combined = with_pooled_tone(look, Some(profile), Some(pooled));
    assert_eq!(combined.tone.chroma(), &chroma);
    assert!(combined.tone.knots()[0][0] < smooth_dark.knots()[0][0], "shadow toe survives when room allows");
    assert!(combined.tone.knots()[31][0] > 0.5, "pooled continuation survives: {:?}", combined.tone.knots()[31]);
    for [x, _] in smooth_dark.knots() {
        let change = (encoded(combined.tone.apply(*x)) - encoded(smooth_dark.apply(*x))).abs();
        assert!(change <= THIN_TOLERANCE + 1e-5, "at {x}: drifted {change} (> THIN_TOLERANCE) from original fit");
    }
    for x in [0.2f32, 0.5, 0.8] {
        assert!(
            (combined.tone.apply(x) - pooled.apply(x)).abs() < 0.015,
            "pooled continuation lost at {x}: {} vs {}",
            combined.tone.apply(x),
            pooled.apply(x)
        );
    }

    // 2. Tight dark photo curve with only 3 spare interior knots within `THIN_TOLERANCE`:
    // alternating slopes make 27 of 30 interior knots un-droppable, while knots 1, 2, 3 sit on a
    // straight ramp so exactly 3 knots can be removed. Two-pass `extend_toe` then `extend_tone`
    // consumes all 3 knots in the toe and starves `extend_tone`; single-pass `with_pooled_tone`
    // prioritizes the pooled continuation and keeps total drift within `THIN_TOLERANCE`.
    let xs: [f32; 32] = std::array::from_fn(|i| 0.012 * (0.06f32 / 0.012).powf(i as f32 / 31.0));
    let mut ys = [0.0f32; 32];
    ys[0] = 0.010;
    // Knots 0..=4 form a convex-ish ramp (y0=0.010 to y4=0.022) where knots 1, 2, 3 are collinear
    // (3 spare knots); knots 5..=31 alternate flat and steep steps so no interior knot can drop
    // within `THIN_TOLERANCE` (1/255 encoded).
    for i in 1..=4 {
        let t = (xs[i] - xs[0]) / (xs[4] - xs[0]);
        ys[i] = ys[0] + t * (0.022 - ys[0]);
    }
    for i in 5..32 {
        ys[i] = ys[i - 1] + if i % 2 == 1 { 0.0005 } else { 0.018 };
    }
    let tight = CameraTone::new(std::array::from_fn(|i| [xs[i], ys[i]])).unwrap().with_chroma(chroma).unwrap();
    let tight_toe = extend_toe(&tight);
    assert!(tight_toe.knots()[0][0] < tight.knots()[0][0], "tight curve has a convex toe that consumes spare knots");
    assert_eq!(extend_tone(&tight_toe, &pooled), tight_toe, "naive two-pass extend_toe -> extend_tone starves extend_tone on the tight curve");
    let tight_combined =
        with_pooled_tone(CameraLook { matrix: profile, tone: tight_toe, hue_sat: None, fitted_tone: Some(tight) }, Some(profile), Some(pooled));
    let direct_pooled = extend_tone(&tight, &pooled);
    assert_eq!(
        tight_combined.tone, direct_pooled,
        "single-pass with_pooled_tone must preserve the full direct extend_tone continuation when only 3 knots are spare"
    );
    assert!(
        tight_combined.tone.knots()[31][0] > 0.5,
        "single-pass with_pooled_tone must preserve pooled continuation on the tight curve: {:?}",
        tight_combined.tone.knots()[31]
    );
    for [x, _] in tight.knots() {
        let change = (encoded(tight_combined.tone.apply(*x)) - encoded(tight.apply(*x))).abs();
        assert!(change <= THIN_TOLERANCE + 1e-5, "tight curve at {x}: drifted {change} (> THIN_TOLERANCE)");
    }
    assert!(
        (tight_combined.tone.apply(0.8) - pooled.apply(0.8)).abs() < 0.02,
        "tight pooled continuation at 0.8: {} vs {}",
        tight_combined.tone.apply(0.8),
        pooled.apply(0.8)
    );

    // 3. Running `with_dro_off_tone` after `with_pooled_tone` on a high-x0 DRO-lifted dark curve
    // must also stay within `THIN_TOLERANCE` of `min(orig, dro_off)` over `orig`'s knots.
    let dro_ref = sony_dro_off_tone().expect("built-in Sony DRO-off curve");
    let dro_dark = sampled(|x| (0.025 + 1.8 * x).min(0.95), 0.025, 0.12).with_chroma(chroma).unwrap();
    let dro_pooled = with_pooled_tone(CameraLook { matrix: profile, tone: dro_dark, hue_sat: None, fitted_tone: None }, Some(profile), Some(pooled));
    assert_eq!(dro_pooled.fitted_tone, Some(dro_dark));
    let dro_fixed = with_dro_off_tone(dro_pooled.clone());
    assert!(at_most(&dro_fixed.tone, &dro_pooled.tone));
    assert!(dro_fixed.tone.knots()[0][0] < dro_dark.knots()[0][0], "DRO-off prepends darker toe knots");
    for &[x, y] in dro_dark.knots() {
        if x < dro_dark.knots()[30][0] {
            let target = y.min(dro_ref.apply(x));
            let change = (encoded(dro_fixed.tone.apply(x)) - encoded(target)).abs();
            assert!(change <= THIN_TOLERANCE + 1e-5, "DRO after pooled at {x}: drifted {change} from min(orig, dro_off)");
        }
    }
    assert_eq!(extend_tone_with_toe(&smooth_dark, &with_toe, &pooled), combined.tone);
}

#[test]
fn dark_tone_fallback_keeps_unextended_fit_when_held_out_shadows_disagree() {
    // Near-black frame (100% below 0.015): 120 linear shadow pixels below knot[0] paired with
    // 9096 convex upper-shadow pixels. `fit_dark_tone` must reject convex toe extrapolation when
    // the held-out third disagrees with the bent toe.
    let mut sensor = Rgb32f::new(96, 96);
    let mut reference = sensor.clone();
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i < 120 {
            let x = 0.0004 + (i as f32 / 119.0) * 0.0012;
            *src = [x; 3];
            *dst = [2.5 * x; 3];
        } else {
            let t = ((i - 120) * 7919 % 9096) as f32 / 9095.0;
            let x = 0.0016 + t * 0.0016;
            let y = 0.004 * (x / 0.0016).powf(1.8);
            *src = [x; 3];
            *dst = [y; 3];
        }
    }
    let clipped = vec![false; sensor.data.len()];
    let look = fit_dark_tone(&sensor, &reference, &clipped).expect("near-black tone fallback");
    let extended = extend_toe(&look.tone);
    assert_ne!(extended, look.tone, "unconstrained extend_toe would bend the curve below knot[0]");
    let target = 2.5 * 0.0008;
    assert!(
        (look.tone.apply(0.0008) - target).abs() < (extended.apply(0.0008) - target).abs() * 0.5,
        "near-black holdout must keep unextended fit at 0.0008: selected {} vs extended {} (target {target})",
        look.tone.apply(0.0008),
        extended.apply(0.0008)
    );
}

#[test]
fn profile_tone_toe_extension_follows_independent_dark_samples() {
    // 1. Pooled linear dark samples below knot[0] paired with convex midtones: the independent
    // dark holdout must reject toe extrapolation and return `full` fitted on all samples.
    let linear_shadow_samples: Vec<([f64; 3], f64)> = (0..9216)
        .map(|i| {
            if i < 120 {
                let x = 0.002 + (i as f64 / 119.0) * 0.012;
                ([x; 3], x)
            } else {
                let t = ((i - 120) * 7919 % 9096) as f64 / 9095.0;
                let x = 0.015 + t * 0.40;
                let y = (0.015 * (x / 0.015).powf(1.8)).min(0.84);
                ([x; 3], y)
            }
        })
        .collect();
    let linear_full = fit_tone(linear_shadow_samples.iter().map(|(x, y)| (luma(*x), *y)).collect()).unwrap();
    let kept = fit_profile_tone(&linear_shadow_samples, &Mat3::IDENTITY).expect("pooled curve with linear shadows");
    assert_eq!(kept, linear_full, "rejected toe extension must return the full-data fit");
    let bent = extend_toe(&kept);
    assert_ne!(bent, kept, "unconstrained extend_toe would bend the pooled curve below knot[0]");
    assert!(
        (kept.apply(0.006) - 0.006).abs() < (bent.apply(0.006) - 0.006).abs() * 0.5,
        "pooled dark holdout must keep the unextended fit at 0.006: kept {} vs bent {}",
        kept.apply(0.006),
        bent.apply(0.006)
    );

    // 2. Pooled convex dark samples below knot[0] agree with midtone convexity: keep `extend_toe(&full)`.
    let convex_curve = |x: f64| 0.92 * (x / (x + 0.14)).powf(1.7);
    let convex_samples: Vec<([f64; 3], f64)> = (0..9216)
        .map(|i| {
            let x = if i < 120 {
                0.008 + (i as f64 / 119.0) * 0.022
            } else {
                let t = ((i - 120) * 7919 % 9096) as f64 / 9095.0;
                0.032 + t * 0.50
            };
            ([x; 3], convex_curve(x))
        })
        .collect();
    let convex_full = fit_tone(convex_samples.iter().map(|(x, y)| (luma(*x), *y)).collect()).unwrap();
    let extended = fit_profile_tone(&convex_samples, &Mat3::IDENTITY).expect("pooled curve with convex shadows");
    assert_eq!(extended, extend_toe(&convex_full), "accepted toe extension must return extend_toe(&full)");
    let raw_chord_at_008 = (convex_curve(0.035) * (0.008 / 0.035)) as f32;
    let target_008 = convex_curve(0.008) as f32;
    assert!(
        (extended.apply(0.008) - target_008).abs() < (raw_chord_at_008 - target_008).abs() * 0.5,
        "correlated convex dark holdout must keep the extended toe at 0.008: got {} vs target {target_008} (chord {raw_chord_at_008})",
        extended.apply(0.008)
    );

    // 3. Too few dark samples to qualify for a holdout: preserve the existing toe-extension fallback.
    let sparse_bright: Vec<([f64; 3], f64)> = (0..512)
        .map(|i| {
            let x = 0.03 + (i as f64 / 511.0) * 0.52;
            ([x; 3], convex_curve(x))
        })
        .collect();
    let fallback = fit_profile_tone(&sparse_bright, &Mat3::IDENTITY).expect("sparse bright pooled curve");
    assert!(fallback.knots()[0][0] < 0.02, "fallback must still extend convex toes when too few dark samples qualify: {:?}", fallback.knots()[0]);
    assert!(
        (fallback.apply(0.008) - target_008).abs() < (raw_chord_at_008 - target_008).abs() * 0.5,
        "fallback extension must move closer to the convex toe at 0.008: got {} vs target {target_008}",
        fallback.apply(0.008)
    );
}

#[test]
fn dng_dark_pairs_keep_their_independent_holdout_split_for_toe_extension() {
    // Repeat [C, D0, C, D1, C, D2] blocks where C passes `colour_pair` (>= 0.015) and D passes
    // only `DARK_FLOOR` (0.004..0.015). With `dark_midtones = true`, D0 (index 6k+1) and D2 (6k+5)
    // train `original`, while D1 (6k+3) is held out. D0/D2 are convex while the true held-out D1
    // pixels are linear: the holdout check must use D1 (keeping the unextended fit), not D0.
    let mut sensor = Rgb32f::new(96, 96);
    let mut reference = sensor.clone();
    let mut c_index = 0usize;
    for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
        if i < 288 && i % 2 == 1 {
            let block = i / 6;
            let pos = i % 6;
            let x = 0.008 + (block as f32 / 47.0) * 0.006;
            let y = if pos == 3 { x } else { 0.016 * (x / 0.016).powf(1.8) };
            *src = [x; 3];
            *dst = [y; 3];
            assert!(!colour_pair(*src, *dst));
        } else {
            let t = ((c_index * 7919) % 9072) as f32 / 9071.0;
            c_index += 1;
            let x = 0.016 + t * 0.40;
            let y = (0.016 * (x / 0.016).powf(1.8)).min(0.84);
            *src = [x; 3];
            *dst = [y; 3];
            assert!(colour_pair(*src, *dst));
        }
    }
    let (pairs, _) = collect_pairs(&sensor, &reference, f32::NEG_INFINITY, None, true).unwrap();
    assert_eq!(pairs.len(), sensor.data.len());
    let selected = fit_tone_with_shadows(ToneFit::Quantile, &pairs, &sensor, &reference, None, true, |x| x).unwrap();
    let extended = extend_toe(&selected);
    assert_ne!(extended, selected, "unconstrained extend_toe would bend the curve below knot[0]");
    assert!(
        (selected.apply(0.010) - 0.010).abs() < (extended.apply(0.010) - 0.010).abs() * 0.5,
        "true held-out D1 pixels (y = x) must reject convex toe extension at 0.010: selected {} vs extended {}",
        selected.apply(0.010),
        extended.apply(0.010)
    );
}
