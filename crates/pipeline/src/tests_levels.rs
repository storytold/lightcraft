//! Whites and Blacks above 0 on raws (process V51, [`crate::levels`]) in whole renders.

use lightcraft_develop::{DevelopSettings, Process};
use lightcraft_raster::{Rgb32f, Rgba8};

use crate::{PixelWindow, RenderRequest, SourceInfo, render};

const W: usize = 1000;
const H: usize = 64;

/// Ten grey steps of 100 px with these tones (stops from middle grey).
fn steps(tones: [f32; 10]) -> Rgb32f {
    Rgb32f::from_fn(W, H, |x, _| [0.18 * tones[x / 100].exp2(); 3])
}

/// Steps from deep shadow up to white, or the same three stops darker.
fn photo(darker: f32) -> Rgb32f {
    steps([-8.0, -7.0, -6.0, -5.0, -4.0, -3.0, -2.0, -1.0, 0.5, 2.3].map(|t| t - darker))
}

/// A raw on the default base curve, on its camera's curve or on the generic one.
fn raws() -> [(&'static str, SourceInfo); 3] {
    let raw = SourceInfo { raw: true, ..Default::default() };
    let camera_tone = crate::default_tone::curve(0.0);
    [("default", SourceInfo { default_tone: Some(0.0), ..raw.clone() }), ("camera", SourceInfo { camera_tone, ..raw.clone() }), ("generic", raw)]
}

fn on(process: Process, whites: f64, blacks: f64) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..Default::default() };
    (s.light.whites, s.light.blacks) = (whites, blacks);
    s
}

fn shot(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Rgba8 {
    render(src, info, s, &RenderRequest::fit(W, H)).image
}

/// The mean level of step `i`.
fn level(img: &Rgba8, i: usize) -> f32 {
    let x0 = i * 100 + 20;
    (0..H * 60).map(|k| f32::from(img.data[k / 60 * img.width + x0 + k % 60][1])).sum::<f32>() / (H * 60) as f32
}

#[test]
fn only_raws_above_zero_change_from_v50() {
    let src = photo(1.0);
    for (name, info) in raws() {
        for (whites, blacks) in [(60.0, 0.0), (0.0, 60.0)] {
            assert_ne!(
                shot(&src, &info, &on(Process::V50, whites, blacks)).data,
                shot(&src, &info, &on(Process::V51, whites, blacks)).data,
                "{name}"
            );
        }
        for (whites, blacks) in [(0.0, 0.0), (-60.0, -60.0)] {
            assert_eq!(
                shot(&src, &info, &on(Process::V50, whites, blacks)).data,
                shot(&src, &info, &on(Process::V51, whites, blacks)).data,
                "{name}"
            );
        }
    }
    let rendered = SourceInfo::default();
    assert_eq!(shot(&src, &rendered, &on(Process::V50, 60.0, 60.0)).data, shot(&src, &rendered, &on(Process::V51, 60.0, 60.0)).data);
}

#[test]
fn whites_moves_the_same_tone_further_in_a_dark_photo() {
    for (name, info) in raws() {
        // step 8 of the bright photo has nearly the tone of step 9 of the one two stops darker
        let gain = |src: &Rgb32f, i: usize| {
            level(&shot(src, &info, &on(Process::V51, 60.0, 0.0)), i) - level(&shot(src, &info, &on(Process::V51, 0.0, 0.0)), i)
        };
        let (bright, dark) = (gain(&photo(0.0), 8), gain(&photo(2.0), 9));
        assert!(bright > 1.0 && dark > 1.3 * bright, "{name}: {bright} {dark}");
    }
}

#[test]
fn blacks_lifts_the_dark_tones_on_every_raw_and_keeps_their_order() {
    for (name, info) in raws() {
        let (before, half, full) = (
            shot(&photo(0.0), &info, &on(Process::V51, 0.0, 0.0)),
            shot(&photo(0.0), &info, &on(Process::V51, 0.0, 50.0)),
            shot(&photo(0.0), &info, &on(Process::V51, 0.0, 100.0)),
        );
        let lift = |img: &Rgba8, i: usize| level(img, i) - level(&before, i);
        assert!(lift(&half, 4) > 1.0 && lift(&full, 4) > 1.5 * lift(&half, 4) && lift(&full, 9).abs() < 1.0, "{name}");
        assert!((1..10).all(|i| level(&full, i) > level(&full, i - 1)), "{name}");
    }
}

/// Whites acts on each channel alone: in linear ProPhoto a channel ends up where a grey of its value does.
#[test]
fn whites_treats_each_channel_like_a_grey() {
    let mut s = on(Process::V51, 75.0, 0.0);
    s.curve.refine_saturation = 40.0;
    let stage = crate::curve_stage::CurveStage::for_photo(&s, Some(2.5)).unwrap();
    let (to, from) = crate::light_v3::prophoto_matrices();
    let mul = |m: &[[f32; 3]; 3], d: [f32; 3]| -> [f32; 3] { std::array::from_fn(|r| m[r][0] * d[0] + m[r][1] * d[1] + m[r][2] * d[2]) };
    let through = |pro: [f32; 3]| mul(&to, stage.apply(mul(&from, pro)));
    let sky = [0.12, 0.2, 0.45];
    let out = through(sky);
    for k in 0..3 {
        assert!((out[k] - through([sky[k]; 3])[k]).abs() < 1e-4, "channel {k}: {out:?}");
    }
    assert!(through([0.0; 3]).iter().all(|v| v.abs() < 1e-5) && through([1.0; 3]).iter().all(|v| (v - 1.0).abs() < 1e-4));
}

/// The camera's exposure offset sits inside the default base curve. A photo that much darker, on a camera with the offset, is
/// the same photo to the curve, so Whites and Blacks have to treat it the same.
#[test]
fn the_cameras_exposure_offset_counts_as_light() {
    let raw = |ev: f32| SourceInfo { raw: true, default_tone: Some(ev), ..Default::default() };
    for (whites, blacks) in [(100.0, 0.0), (0.0, 100.0), (50.0, 50.0)] {
        for ev in [0.35, -0.1] {
            let s = on(Process::V51, whites, blacks);
            let (plain, offset) = (shot(&photo(1.0), &raw(0.0), &s), shot(&photo(1.0 + ev), &raw(ev), &s));
            for i in 0..10 {
                assert!((level(&plain, i) - level(&offset, i)).abs() < 0.6, "{whites} {blacks} {ev}, step {i}");
            }
        }
    }
}

#[test]
fn a_crop_and_a_window_leave_whites_as_it_is() {
    // (the steps compared lie below Highlights' reach, so it changes them through Whites only)
    // Shadows takes the light of the same whole photo along
    for (highlights, shadows) in [(0.0, 0.0), (-100.0, 0.0), (0.0, 60.0)] {
        crop_and_window_keep_whites(highlights, shadows);
    }
}

fn crop_and_window_keep_whites(highlights: f64, shadows: f64) {
    let (src, (_, info)) = (photo(1.0), raws()[0].clone());
    let mut s = on(Process::V51, 80.0, 0.0);
    (s.light.highlights, s.light.shadows) = (highlights, shadows);
    let whole = shot(&src, &info, &s);
    let window = PixelWindow { x: 300, y: 0, w: 300, h: H };
    let part = render(&src, &info, &s, &RenderRequest { window: Some(window), ..RenderRequest::fit(W, H) }).image;
    s.crop.geometry.rect = lightcraft_geom::Rect::new(0.3, 0.0, 0.6, 1.0);
    let cropped = render(&src, &info, &s, &RenderRequest::fit(300, H)).image;
    for i in 0..3 {
        let want = level(&whole, i + 3);
        assert!(
            (level(&part, i) - want).abs() < 0.5 && (level(&cropped, i) - want).abs() < 0.5,
            "Highlights {highlights}, Shadows {shadows}, step {i}: {want} {} {}",
            level(&part, i),
            level(&cropped, i)
        );
    }
}

/// The gain map a camera stored lies on the whole photo, also where a cropped render reads its tones from the picture that every
/// source of a raw shares (review on #6879).
#[test]
fn a_gain_map_leaves_whites_as_it_is_in_a_crop() {
    let small = Rgb32f::from_fn(384, 24, |x, _| [0.18 * [-5.0f32, -4.0, -3.0, -2.0][x / 96].exp2(); 3]);
    let metering = || Some(crate::Metering { image: std::sync::Arc::new(small.clone()), alpha: None });
    let src = Rgb32f::from_fn(W, H, |x, _| [0.18 * [-5.0f32, -4.0, -3.0, -2.0][x / 250].exp2(); 3]);
    // eight times brighter at the right end than at the left one
    let map = lightcraft_raw::gaintable::GainTableMap {
        points_v: 1,
        points_h: 2,
        spacing_v: 1.0,
        spacing_h: 1.0,
        origin_v: 0.0,
        origin_h: 0.0,
        points_n: 1,
        weights: [0.0; 5],
        gamma: 1.0,
        gains: vec![1.0, 8.0],
    };
    let placement = lightcraft_raw::gaintable::SourcePlacement { rect: [0.0, 0.0, 1.0, 1.0], orientation: lightcraft_geom::Orientation::Normal };
    let local_tone = Some(std::sync::Arc::new(crate::local_tone::LocalTone { map, placement }));
    let info = SourceInfo { metering: metering(), local_tone, ..raws()[0].1.clone() };
    let mut s = on(Process::V51, 100.0, 0.0);
    let plain = shot(&src, &info, &s);
    s.profile.camera_local_tone = true;
    // (the crops first, each on its own copy of the shared picture, so that no render finds the measure of another one)
    let crops = [0, 6].map(|first| {
        let x = f64::from(first) / 10.0;
        s.crop.geometry.rect = lightcraft_geom::Rect::new(x, 0.0, x + 0.4, 1.0);
        let info = SourceInfo { metering: metering(), ..info.clone() };
        (first as usize, render(&src, &info, &s, &RenderRequest::fit(400, H)).image)
    });
    s.crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 0.0, 1.0, 1.0);
    let whole = shot(&src, &info, &s);
    // (at the left end the map changes nothing but the strength of Whites)
    assert!(level(&whole, 0) < level(&plain, 0) - 5.0, "{} {}", level(&whole, 0), level(&plain, 0));
    for (first, cropped) in crops {
        for i in 0..4 {
            let (got, want) = (level(&cropped, i), level(&whole, first + i));
            assert!((got - want).abs() < 0.5, "crop from step {first}, step {i}: {got}, not {want}");
        }
    }
}

/// More Exposure darkens a grey by no more than a level, however dark and flat the photo is (review on #6879), and by little
/// where Highlights holds back or pushes the bright tones too.
#[test]
fn a_grey_does_not_darken_as_exposure_rises() {
    for (dark, bright) in [(0.012, 0.09), (0.03, 0.18), (0.004, 0.05), (0.012, 0.9), (0.0014, 0.72)] {
        for ramp in [false, true] {
            let src = Rgb32f::from_fn(200, 100, |x, _| {
                let at = if x < 20 {
                    0.0
                } else if ramp {
                    (x - 20) as f32 / 180.0
                } else {
                    1.0
                };
                [dark * (bright / dark as f32).powf(at); 3]
            });
            for (name, info) in raws() {
                // (process, Whites, Highlights and by how many levels a grey may be darker than at any lower Exposure)
                for (process, whites, highlights, allowed) in [
                    (Process::V51, 100.0, 0.0, 1),
                    (Process::V51, 50.0, 0.0, 1),
                    (Process::V51, 0.0, 0.0, 1),
                    (Process::V50, 100.0, 0.0, 1),
                    (Process::V51, 100.0, -100.0, 6),
                    (Process::V51, 100.0, 100.0, 6),
                ] {
                    let mut s = on(process, whites, 0.0);
                    s.light.highlights = highlights;
                    s.detail.sharpen_amount = 0.0;
                    let levels: Vec<[u8; 4]> = (-6..=6)
                        .map(|half_stops| {
                            s.light.exposure = f64::from(half_stops) / 2.0;
                            let img = render(&src, &info, &s, &RenderRequest::fit(200, 100)).image;
                            [8, 60, 120, 190].map(|x| img.get(x, 50)[1])
                        })
                        .collect();
                    let darker = (1..levels.len()).find_map(|to| {
                        let drops = |from: &&[u8; 4]| from.iter().zip(&levels[to]).any(|(&before, &after)| before > after.saturating_add(allowed));
                        levels[..to].iter().find(drops).map(|from| (from, levels[to]))
                    });
                    assert!(
                        darker.is_none(),
                        "{name}, {process:?}, Whites {whites}, Highlights {highlights}, {dark} to {bright}, ramp {ramp}: {darker:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn highlights_down_makes_whites_work_harder() {
    let (src, (_, info)) = (photo(0.0), raws()[0].clone());
    // step 5 lies below Highlights' reach
    let gain = |highlights: f64| {
        let at = |whites: f64| {
            let mut s = on(Process::V51, whites, 0.0);
            s.light.highlights = highlights;
            level(&shot(&src, &info, &s), 5)
        };
        at(100.0) - at(0.0)
    };
    assert!(gain(-100.0) > gain(0.0) + 1.0, "{} {}", gain(-100.0), gain(0.0));
}

/// A preview (Mitchell) and an export (Lanczos-3) of one photo measure the same tones, also around small lights far above
/// white, where the two filters ring differently.
#[test]
fn a_preview_and_an_export_get_the_same_whites() {
    // (at its own size the picture itself is not shrunk, only the render its tones are measured on)
    let (_, info) = raws()[0].clone();
    let src = Rgb32f::from_fn(960, 640, |x, y| {
        let light = x % 40 / 8 == 2 && y % 72 / 8 == 4;
        [if light { 4.0 } else { 0.18 * (-6.0 + x as f32 / 160.0).exp2() }; 3]
    });
    for (whites, highlights) in [(50.0, 0.0), (100.0, 0.0), (100.0, -100.0)] {
        let mut s = on(Process::V51, whites, 0.0);
        s.light.highlights = highlights;
        let [preview, export] = [crate::Downscale::Smooth, crate::Downscale::Sharp]
            .map(|downscale| render(&src, &info, &s, &RenderRequest { downscale, ..RenderRequest::fit(960, 640) }).image);
        assert!(preview == export, "Whites {whites}, Highlights {highlights}");
    }
}

#[test]
fn no_slider_jumps_when_whites_or_blacks_leaves_zero() {
    // a photo full of small lights, where the measure would show a change of filter or of what is measured
    let (_, info) = raws()[0].clone();
    let src = Rgb32f::from_fn(960, 640, |x, y| if (x * 7 + y * 13) % 97 == 0 { [2.0; 3] } else { [0.002 + 0.0002 * x as f32; 3] });
    let shot = |[highlights, shadows, dehaze]: [f64; 3], whites: f64, blacks: f64| {
        let mut s = on(Process::V51, whites, blacks);
        (s.light.highlights, s.light.shadows, s.effects.dehaze) = (highlights, shadows, dehaze);
        render(&src, &info, &s, &RenderRequest::fit(960, 640)).image
    };
    let far = |a: &Rgba8, b: &Rgba8| a.data.iter().zip(&b.data).flat_map(|(a, b)| (0..3).map(|c| a[c].abs_diff(b[c]))).max();
    for others in [[-100.0, 0.0, 0.0], [0.0, 100.0, 0.0], [-100.0, 100.0, 60.0]] {
        let at_zero = shot(others, 0.0, 0.0);
        for (whites, blacks) in [(0.01, 0.0), (0.0, 0.01)] {
            let most = far(&at_zero, &shot(others, whites, blacks));
            assert!(most <= Some(1), "{others:?}, Whites {whites}, Blacks {blacks}: {most:?}");
        }
    }
    // (nor Whites when one of the others does)
    let whites = shot([0.0; 3], 100.0, 0.0);
    for others in [[-0.01, 0.0, 0.0], [0.0, 0.01, 0.0], [0.0, 0.0, 0.01]] {
        let most = far(&whites, &shot(others, 100.0, 0.0));
        assert!(most <= Some(1), "{others:?}: {most:?}");
    }
}

/// A photo saved with V37 and Whites or Blacks above 0 renders as before V50 and V51 (review on #6879). The 16-bit samples, from
/// dark to bright, were captured on main at 029c53c9c.
#[test]
fn a_photo_on_v37_keeps_its_whites_and_blacks() {
    use crate::tests_blacks::{camera_look, deep, default_curve, scene, settings};
    const AT: [(usize, usize); 6] = [(100, 20), (140, 20), (180, 100), (220, 180), (264, 260), (400, 60)];
    let src = scene(1.0);
    let mut got: Vec<[u16; 3]> = Vec::new();
    for info in [&default_curve(), &camera_look()] {
        for (whites, blacks) in [(60.0, 0.0), (0.0, 60.0), (60.0, 60.0)] {
            let v = deep(&src, info, &settings(Process::V37, &[("light.whites", whites), ("light.blacks", blacks)]));
            got.extend(AT.map(|(x, y)| [0, 1, 2].map(|k| v[(y * 480 + x) * 3 + k])));
        }
    }
    let worst = got.iter().flatten().zip(V37.iter().flatten()).map(|(a, b)| a.abs_diff(*b)).max();
    // exact where they were captured; the maths of another platform may round differently
    let tolerance = if cfg!(all(target_os = "linux", target_arch = "x86_64")) { 0 } else { 16 };
    assert!(worst <= Some(tolerance), "worst difference {worst:?} 16-bit steps\n{got:?}");
}

#[rustfmt::skip]
const V37: [[u16; 3]; 36] = [
    [0, 0, 0], [112, 112, 112], [3224, 988, 0], [0, 4013, 5410], [10195, 752, 9899], [53129, 53129, 53129],
    [43, 43, 43], [280, 280, 280], [5504, 1899, 0], [0, 6946, 8741], [15140, 1859, 14743], [48353, 48353, 48353],
    [43, 43, 43], [280, 280, 280], [5591, 1943, 0], [0, 7216, 9057], [16090, 1446, 15666], [54820, 54820, 54820],
    [1914, 1914, 1914], [3747, 3747, 3747], [9308, 4867, 1329], [0, 9532, 11941], [17643, 3593, 17203], [47464, 47464, 47464],
    [3630, 3630, 3630], [6655, 6655, 6655], [14028, 8029, 2662], [0, 14222, 16883], [22915, 7668, 22008], [43791, 43791, 43791],
    [3689, 3689, 3689], [6858, 6858, 6858], [14751, 8412, 2582], [0, 15155, 17954], [25061, 7511, 24052], [49834, 49834, 49834],
];
