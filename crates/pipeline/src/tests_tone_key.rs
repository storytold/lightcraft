//! Process V20 (#1371) keys Highlights to the frame, evens out raw Blacks and keeps V18's fitted Whites.

use lightcraft_develop::{DevelopSettings, Process, ProcessVersion, controls};
use lightcraft_raster::Rgb32f;

use crate::finish::{bright_shift, highlight_ramp, needs_bright_key};
use crate::{DeepSamples, OutputDepth, RenderRequest, SourceInfo, render};

/// 480 × 320: luminance rising over 12 stops left to right (up to about 2.2 stops over grey at
/// `gain` 1), four colour bands, thin bright and dark lines, a few clipped highlights; `gain`
/// scales it (1/64: a low-key frame whose brightest tones sit about 4 stops under grey).
fn scene(gain: f32) -> Rgb32f {
    Rgb32f::from_fn(480, 320, |x, y| {
        let v = 0.0002 * 1.0175f32.powi(x as i32);
        let c = match y / 80 {
            0 => [v, v, v],
            1 => [v * 1.3, v * 0.8, v * 0.4],
            2 => [v * 0.35, v * 0.9, v * 1.4],
            _ => [v * 0.9, v * 0.3, v * 1.1],
        };
        let c = if x % 16 == 7 {
            c.map(|k| k * 2.5)
        } else if y % 16 == 11 {
            c.map(|k| k * 0.35)
        } else if x > 440 && y % 40 < 3 {
            [4.0, 4.0, 4.0]
        } else {
            c
        };
        c.map(|k| k * gain)
    })
}

fn raw() -> SourceInfo {
    SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 4.0, ..Default::default() }
}

fn camera_look() -> SourceInfo {
    let knots = std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    });
    let curve = crate::tone::CameraTone::new(knots).unwrap().with_chroma([1.3, 1.2, 1.1, 1.0, 0.9, 0.7, 0.5, 0.4]).unwrap();
    SourceInfo { camera_tone: Some(curve), ..raw() }
}

fn settings(process: Process, edits: &[(&str, f64)]) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::for_raw(5200.0, 4.0) };
    for (id, v) in edits {
        controls::set(&mut s, id, *v);
    }
    s
}

/// 8-bit Rec. 709 luma of every pixel of a render of `src`.
fn luma(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Vec<f32> {
    let img = render(src, info, s, &RenderRequest::fit(480, 480)).image;
    img.data.iter().map(|p| 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32).collect()
}

fn percentile(v: &[f32], q: f32) -> f32 {
    let mut v = v.to_vec();
    v.sort_by(f32::total_cmp);
    v[((v.len() - 1) as f32 * q).round() as usize]
}

/// The mean luma of `edited` over the pixels where `unedited` is at or above its 90th percentile.
fn bright_mean(unedited: &[f32], edited: &[f32]) -> f32 {
    let p90 = percentile(unedited, 0.9);
    let (sum, n) = unedited.iter().zip(edited).filter(|(u, _)| **u >= p90).fold((0.0, 0.0), |(s, n), (_, e)| (s + e, n + 1.0));
    sum / n
}

#[test]
fn tone_key_before_v19_is_the_fixed_ramp_whatever_the_frame() {
    for process in Process::ALL.into_iter().filter(|p| *p < Process::V20) {
        let s = settings(process, &[("light.highlights", -80.0), ("light.whites", 60.0)]);
        for info in [raw(), camera_look()] {
            assert!(!needs_bright_key(&s, &info), "{process:?}");
            let unmeasured = highlight_ramp(&s, None, -2.0);
            for key in [Some(-6.0), Some(0.0), Some(5.0)] {
                assert_eq!(highlight_ramp(&s, key, -2.0), unmeasured, "{process:?}: the frame's key moved the ramp");
            }
        }
    }
}

#[test]
fn tone_key_shift_is_bounded_and_zero_on_bright_frames() {
    let shifts: Vec<f32> = (-400..=100).map(|tenth| bright_shift(tenth as f32 / 10.0)).collect();
    assert!(shifts.windows(2).all(|w| w[0] >= w[1]), "a brighter frame never shifts further");
    assert!(shifts.iter().all(|d| d.is_finite() && *d >= 0.0));
    assert_eq!(bright_shift(10.0), 0.0, "a bright frame keeps its ramp");
    assert!(bright_shift(-1.0) > 0.0, "a dark frame moves it");
    assert!(bright_shift(-40.0) < 40.0, "the shift is bounded");
    assert_eq!(bright_shift(-40.0), bright_shift(-80.0), "past the bound a darker frame shifts no further");
    for key in [f32::NAN, f32::NEG_INFINITY] {
        assert_eq!(bright_shift(key), 0.0, "an unusable key shifts nothing");
    }
}

#[test]
fn bright_percentile_ignores_non_finite_values() {
    use crate::local::bright_percentile;
    assert_eq!(bright_percentile(&[], 0.02), None);
    assert_eq!(bright_percentile(&[f32::NAN, f32::INFINITY], 0.02), None);
    let finite: Vec<f32> = (0..100).map(|i| i as f32).collect();
    let mixed: Vec<f32> = finite.iter().copied().chain([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]).collect();
    let key = bright_percentile(&mixed, 0.02).unwrap();
    assert_eq!(Some(key), bright_percentile(&finite, 0.02), "non-finite values change nothing");
    let brightest = bright_percentile(&mixed, 0.0).unwrap();
    assert!(key < brightest && key > bright_percentile(&mixed, 0.5).unwrap(), "inside the bright half, below the brightest");
    assert_eq!(bright_percentile(&mixed, f32::NAN), Some(brightest), "an unusable tail is an empty one");
}

/// Follow the same shadow pixels throughout the sweep. Including already black
/// pixels would hide a stalled response, and reselecting would change the sample.
#[test]
fn v19_blacks_move_raw_shadows_evenly() {
    let src = scene(1.0);
    for info in [raw(), camera_look()] {
        let at = |process, b| luma(&src, &info, &settings(process, &[("light.blacks", b)]));
        let base = at(Process::V18, 0.0);
        assert_eq!(base, at(Process::V20, 0.0));
        let band: Vec<_> = (0..base.len()).filter(|&i| (24.0..56.0).contains(&base[i])).collect();
        let sweep = |process| {
            let mut clipped = 0;
            [-100., -75., -50., -25., 0., 25., 50., 75., 100.].map(|b| {
                let edited = at(process, b);
                if process == Process::V20 && b <= 0.0 {
                    let zeros = edited.iter().filter(|&&y| y == 0.0).count();
                    if b > -100.0 {
                        assert!(zeros < clipped, "clipping stalled at {b}: {zeros} vs {clipped}");
                    }
                    clipped = zeros;
                }
                band.iter().map(|&i| edited[i]).sum::<f32>() / band.len() as f32
            })
        };
        let old = sweep(Process::V18);
        let new = sweep(Process::V20);
        eprintln!("camera={}: V18 {old:.2?}, V20 {new:.2?}", info.camera_tone.is_some());
        for b in [-25., 50.] {
            assert_eq!(at(Process::V18, b), at(Process::V17, b));
        }
        let steps: Vec<_> = new.windows(2).map(|w| w[1] - w[0]).collect();
        let mean = (new[8] - new[0]) / 8.0;
        assert!(mean > 5.0 && steps.iter().all(|&d| (0.5 * mean..1.5 * mean).contains(&d)), "{steps:?}");
    }
}

/// With Blacks neutral, V20 is V18 at zero Highlights or on a bright frame.
#[test]
fn v19_renders_as_v18_at_zero_and_on_bright_frames() {
    let (bright, dark) = (scene(2.0), scene(1.0 / 64.0));
    for info in [SourceInfo::default(), raw(), camera_look()] {
        let edits = [("light.exposure", 0.3), ("light.shadows", 40.0), ("light.contrast", 20.0)];
        for src in [&bright, &dark] {
            assert_eq!(luma(src, &info, &settings(Process::V18, &edits)), luma(src, &info, &settings(Process::V20, &edits)));
        }
        for edits in [vec![("light.highlights", -70.0)], vec![("light.highlights", -100.0), ("light.shadows", 100.0)]] {
            assert_eq!(luma(&bright, &info, &settings(Process::V18, &edits)), luma(&bright, &info, &settings(Process::V20, &edits)));
        }
    }
}

/// Apple ProRAW keeps V18's rendering where masks set Highlights and Shadows: those still run
/// outside its tone chain, on the unmoved ramp.
#[test]
fn v20_renders_proraw_masked_highlights_and_shadows_as_v18() {
    let src = scene(1.0 / 16.0);
    let info = crate::tests_proraw::proraw_info();
    let req = RenderRequest { depth: OutputDepth::U16, ..RenderRequest::fit(480, 480) };
    let samples = |process| {
        let mut s = settings(process, &[]);
        let shape =
            lightcraft_develop::MaskShape::Linear { start: lightcraft_geom::Point::new(1.5, 0.5), end: lightcraft_geom::Point::new(1.6, 0.5) };
        let component = lightcraft_develop::MaskComponent { name: None, op: lightcraft_develop::MaskOp::Add, invert: false, shape };
        let adjust = lightcraft_develop::LocalAdjustments { highlights: -100.0, shadows: 100.0, ..Default::default() };
        s.masks.push(lightcraft_develop::Mask { id: 1, components: vec![component], adjust, ..Default::default() });
        match render(&src, &info, &s, &req).deep.unwrap().samples {
            DeepSamples::U16(v) => v,
            _ => panic!("16-bit samples"),
        }
    };
    assert!(samples(Process::V20) == samples(Process::V18));
}

/// 19 is another process's number (#2598): a photo saved with it must not pick up V20's keyed
/// Highlights or raw Blacks. Colour noise reduction, which that process changes, is off.
#[test]
fn a_saved_19_does_not_get_v20s_tone_changes() {
    let src = scene(1.0 / 16.0);
    for info in [raw(), camera_look()] {
        for edit in [("light.highlights", -100.0), ("light.blacks", -50.0)] {
            let at = |version| {
                let mut s = settings(Process::V18, &[edit]);
                s.process = version;
                s.detail.nr_color = 0.0;
                luma(&src, &info, &s)
            };
            let saved = at(ProcessVersion(19));
            assert_eq!(saved, at(Process::V18.version()), "{edit:?}");
            assert_ne!(saved, at(Process::V20.version()), "{edit:?}");
        }
    }
}

/// On a low-key frame V18's Highlights, keyed to the scene's absolute level, leaves the frame's
/// own brightest tones alone; V20's moves them, both ways, in order, and at Exposure −2 too.
#[test]
fn v19_highlights_move_a_dark_frames_own_highlights() {
    // brightest tones about 2 stops under grey, 4 at Exposure −2
    let dark = scene(1.0 / 16.0);
    for info in [raw(), camera_look()] {
        for ev in [0.0, -2.0] {
            let at = |p: Process, hl: f64| luma(&dark, &info, &settings(p, &[("light.exposure", ev), ("light.highlights", hl)]));
            let base = at(Process::V18, 0.0);
            let moved = |p: Process, hl: f64| bright_mean(&base, &at(p, hl)) - bright_mean(&base, &base);
            let (v18_down, v18_up) = (moved(Process::V18, -100.0), moved(Process::V18, 100.0));
            let (down, half_down, up) = (moved(Process::V20, -100.0), moved(Process::V20, -50.0), moved(Process::V20, 100.0));
            eprintln!(
                "camera={} ev {ev}: bright-tone luma moved by V18 {v18_down:.2} / {v18_up:.2}, V20 {down:.2} / {half_down:.2} / {up:.2} (Highlights -100 / -50 / +100)",
                info.camera_tone.is_some()
            );
            assert!(v18_down.abs() < 1.0 && v18_up.abs() < 1.0, "V18 barely moves them: {v18_down} {v18_up}");
            assert!(down < -3.0 && up > 3.0, "V20 moves them: {down} {up} (ev {ev})");
            assert!(down < half_down && half_down < 0.0, "in order: {down} {half_down}");
        }
    }
}

/// V20 keeps the fitted Whites response introduced in V18, including on camera curves.
#[test]
fn v19_whites_move_the_camera_curves_bright_region() {
    let src = scene(1.0);
    let info = camera_look();
    let at = |p: Process, w: f64| luma(&src, &info, &settings(p, &[("light.whites", w)]));
    let base = at(Process::V17, 0.0);
    assert_eq!(base, at(Process::V20, 0.0));
    for w in [-100.0, -50.0, 0.0, 50.0, 100.0] {
        let image = |p| render(&src, &info, &settings(p, &[("light.whites", w)]), &RenderRequest::fit(480, 480)).image;
        assert_eq!(image(Process::V20), image(Process::V18), "Whites {w}");
        assert!(!needs_bright_key(&settings(Process::V20, &[("light.whites", w)]), &info));
    }
    let moved = |p: Process, w: f64| bright_mean(&base, &at(p, w)) - bright_mean(&base, &base);
    let (v17_down, v17_up) = (moved(Process::V17, -100.0), moved(Process::V17, 100.0));
    let (down, half_down, half_up, up) =
        (moved(Process::V20, -100.0), moved(Process::V20, -50.0), moved(Process::V20, 50.0), moved(Process::V20, 100.0));
    assert!(down < half_down && half_down < 0.0 && 0.0 < half_up && half_up < up, "in order: {down} {half_down} {half_up} {up}");
    // The fitted response is asymmetric. Check each direction and the full slider range.
    assert!(up - down > 1.5 * (v17_up - v17_down));
    assert!(down < v17_down && down < -8.0, "Whites −100 lowers the bright region more than V17: {down} vs {v17_down}");
    assert!(up > v17_up, "Whites +100 lifts the bright region more than V17: {up} vs {v17_up}");
}

/// Highlights and camera-curve Whites both at −100 (or mixed) keep a smooth ramp in order: the
/// fitted Whites stage follows Highlights and the tone map.
/// Checked on 16-bit output over 6-pixel spans (about 0.15 EV of input), well above rounding.
#[test]
fn v19_highlights_and_whites_together_keep_tones_in_order() {
    let ramp = Rgb32f::from_fn(480, 320, |x, _| {
        let v = 0.0002 * 1.0175f32.powi(x as i32);
        [v, v, v]
    });
    let req = RenderRequest { depth: OutputDepth::U16, ..RenderRequest::fit(480, 480) };
    for (hl, wh) in [(-100.0, -100.0), (-100.0, 100.0), (100.0, -100.0), (100.0, 100.0)] {
        for info in [raw(), camera_look()] {
            let s = settings(Process::V20, &[("light.highlights", hl), ("light.whites", wh)]);
            let deep = render(&ramp, &info, &s, &req).deep.unwrap();
            let DeepSamples::U16(v) = deep.samples else { panic!("16-bit samples") };
            let g: Vec<i32> = (0..deep.width).map(|x| i32::from(v[(160 * deep.width + x) * 3 + 1])).collect();
            let worst = g.windows(7).map(|w| w[6] - w[0]).min().unwrap();
            assert!(worst > -64, "a brighter input renders darker at Highlights {hl}, Whites {wh}: 6 px step {worst} of 65535");
        }
    }
}

/// Highlights −100 with global Shadows +100 and a mask's Shadows +100 on low-key frames (#5439
/// review): the frame-keyed ramp moves Highlights down onto Shadows' ramp. Added at the same level,
/// the output's log luminance against the input's reaches a slope of −0.50 (an inversion); V20 weighs Highlights at the level
/// Shadows lifted the base to, and the ramp renders in order whatever the shift.
#[test]
fn v19_highlights_over_global_and_masked_shadows_keep_tones_in_order() {
    let req = RenderRequest { depth: OutputDepth::U16, ..RenderRequest::fit(480, 480) };
    for info in [raw(), camera_look()] {
        // (brightest tones about 1, 2, 3, 4 and 5 stops under grey: shifts of about 2 to 6 EV)
        for under in [3.2f32, 4.2, 5.2, 6.2, 7.2] {
            let ramp = Rgb32f::from_fn(480, 320, |x, _| [0.0002 * 1.0175f32.powi(x as i32) * (-under).exp2(); 3]);
            let mut s = settings(Process::V20, &[("light.highlights", -100.0), ("light.shadows", 100.0)]);
            let shape =
                lightcraft_develop::MaskShape::Linear { start: lightcraft_geom::Point::new(1.5, 0.5), end: lightcraft_geom::Point::new(1.6, 0.5) };
            let component = lightcraft_develop::MaskComponent { name: None, op: lightcraft_develop::MaskOp::Add, invert: false, shape };
            let adjust = lightcraft_develop::LocalAdjustments { shadows: 100.0, ..Default::default() };
            s.masks.push(lightcraft_develop::Mask { id: 1, components: vec![component], adjust, ..Default::default() });
            let deep = render(&ramp, &info, &s, &req).deep.unwrap();
            let DeepSamples::U16(v) = deep.samples else { panic!("16-bit samples") };
            let g: Vec<i32> = (0..deep.width).map(|x| i32::from(v[(160 * deep.width + x) * 3 + 1])).collect();
            let worst = g.windows(7).map(|w| w[6] - w[0]).min().unwrap();
            assert!(
                worst > -64,
                "camera={} ramp {under} stops down: a brighter input renders darker, 6 px step {worst} of 65535",
                info.camera_tone.is_some()
            );
        }
    }
}

/// The same settings swept through the tone delta of a flat region (base plane = pixel): the slope of
/// the output's log luminance against the input's stays above zero in V20 for every frame key.
#[test]
fn v19_highlights_and_shadows_compose_monotonically() {
    let (out, v18) = crate::finish::hs_sweep_min_slope();
    eprintln!("lowest slope of base + delta: V20 {out:.3}, V18 order with the V20 ramp {v18:.3}");
    assert!(out > 0.0, "V20 inverts tones: slope {out}");
}

/// The bright key is measured on the same proxy whatever the output size and downscale filter, so
/// a thumbnail keys as an export does.
#[test]
fn bright_key_is_the_same_for_a_thumbnail_and_an_export() {
    let src = scene(1.0 / 16.0);
    let info = camera_look();
    let s = settings(Process::V20, &[("light.highlights", -60.0)]);
    let key = |req: &RenderRequest| crate::plan(&src, &info, &s, req).bright_key;
    let thumb = key(&RenderRequest::fit(128, 128));
    let export = key(&RenderRequest { downscale: crate::Downscale::Sharp, ..RenderRequest::fit(6000, 6000) });
    assert!(thumb.is_some());
    assert_eq!(thumb, export);
}

/// 16-bit samples of V4, V10, V17 and V18 renders with Highlights and Whites set, on a bright and a
/// low-key frame, three sources: captured on main at c58dda5d4. Exact values rather than a relation,
/// on purpose: a change that moves every older process alike leaves any relation between renders of
/// this build intact, so only samples from a build before the change catch it.
fn locked_samples() -> Vec<[u16; 3]> {
    const AT: [(usize, usize); 8] = [(20, 20), (232, 40), (400, 60), (470, 1), (200, 125), (350, 140), (263, 210), (420, 290)];
    let req = RenderRequest { depth: OutputDepth::U16, ..RenderRequest::fit(480, 480) };
    let mut out = Vec::new();
    for src in [scene(1.0), scene(1.0 / 64.0)] {
        for info in [SourceInfo::default(), raw(), camera_look()] {
            for process in [Process::V4, Process::V10, Process::V17, Process::V18] {
                let s = settings(process, &[("light.exposure", -0.5), ("light.highlights", -80.0), ("light.whites", 60.0), ("light.shadows", 20.0)]);
                let deep = render(&src, &info, &s, &req).deep.unwrap();
                let DeepSamples::U16(v) = deep.samples else { panic!("16-bit samples") };
                for (x, y) in AT {
                    let i = (y * deep.width + x) * 3;
                    out.push([v[i], v[i + 1], v[i + 2]]);
                }
            }
        }
    }
    out
}

#[test]
fn processes_before_v19_render_as_before_it() {
    let got = locked_samples();
    assert_eq!(got.len(), LOCKED.len());
    let worst = got.iter().zip(&LOCKED).flat_map(|(g, w)| (0..3).map(move |k| g[k].abs_diff(w[k]))).max().unwrap_or(0);
    // exact on Linux x86_64, where the samples were captured. The 2 elsewhere is an allowance for the
    // platform's `powf` / `exp2` / `log2`, not a measured bound: if only another platform fails, compare
    // its samples with main's on that platform before suspecting the render
    let tolerance = if cfg!(all(target_os = "linux", target_arch = "x86_64")) { 0 } else { 2 };
    assert!(worst <= tolerance, "worst difference {worst} 16-bit steps\n{got:?}");
}

#[rustfmt::skip]
const LOCKED: [[u16; 3]; 192] = [
    [213, 213, 213], [6195, 6195, 6195], [27444, 27444, 27444], [65535, 65535, 65535],
    [6027, 3279, 1546], [24577, 16537, 11015], [0, 15224, 18677], [35468, 15366, 34750],
    [213, 213, 213], [6195, 6195, 6195], [27436, 27436, 27436], [65535, 65535, 65535],
    [6039, 3275, 1529], [24576, 16536, 11013], [0, 15221, 18674], [35465, 15365, 34747],
    [203, 203, 203], [5998, 5998, 5998], [27432, 27432, 27432], [65535, 65535, 65535],
    [5842, 3134, 1455], [24461, 16454, 10953], [0, 14868, 18256], [35433, 15349, 34715],
    [203, 203, 203], [6163, 6163, 6163], [30753, 30753, 30753], [65535, 65535, 65535],
    [5964, 3195, 1457], [26781, 17784, 11404], [0, 15848, 19416], [40455, 15769, 39607],
    [269, 269, 269], [7245, 7245, 7245], [32911, 32911, 32911], [65535, 65535, 65535],
    [7031, 3997, 1961], [28458, 19311, 13028], [0, 17540, 21418], [41621, 18353, 40789],
    [269, 269, 269], [7244, 7244, 7244], [32902, 32902, 32902], [63863, 63863, 63863],
    [7045, 3992, 1940], [28457, 19309, 13026], [0, 17537, 21415], [41616, 18351, 40785],
    [256, 256, 256], [7023, 7023, 7023], [32895, 32895, 32895], [63863, 63863, 63863],
    [6826, 3836, 1846], [28318, 19210, 12954], [0, 17124, 20925], [41575, 18331, 40745],
    [230, 230, 230], [6689, 6689, 6689], [31729, 31729, 31729], [65535, 65535, 65535],
    [6486, 3562, 1648], [28147, 18731, 12046], [0, 16817, 20563], [41981, 16492, 41105],
    [424, 424, 424], [9427, 9427, 9427], [35666, 35666, 35666], [65152, 65152, 65152],
    [9910, 5308, 1594], [34494, 22044, 12221], [0, 21151, 25692], [48412, 18265, 47395],
    [424, 424, 424], [9427, 9427, 9427], [35658, 35658, 35658], [64305, 64305, 64305],
    [9929, 5301, 1551], [34493, 22043, 12217], [0, 21148, 25688], [48408, 18263, 47391],
    [404, 404, 404], [9167, 9167, 9167], [35652, 35652, 35652], [64305, 64305, 64305],
    [9655, 5119, 1475], [34352, 21943, 12144], [0, 20702, 25160], [48371, 18242, 47355],
    [404, 404, 404], [9550, 9550, 9550], [40433, 40433, 40433], [65535, 65535, 65535],
    [9988, 5288, 1443], [38830, 24432, 12446], [0, 22702, 27527], [55033, 19450, 53862],
    [3, 3, 3], [122, 122, 122], [2661, 2661, 2661], [16772, 16772, 16772],
    [117, 52, 24], [1855, 828, 384], [0, 594, 890], [4012, 751, 3872],
    [3, 3, 3], [122, 122, 122], [2661, 2661, 2661], [16772, 16772, 16772],
    [117, 52, 24], [1855, 828, 384], [0, 594, 890], [4012, 751, 3872],
    [3, 3, 3], [116, 116, 116], [2532, 2532, 2532], [16593, 16593, 16593],
    [111, 50, 23], [1765, 788, 365], [0, 566, 847], [3856, 714, 3719],
    [3, 3, 3], [116, 116, 116], [2561, 2561, 2561], [17812, 17812, 17812],
    [111, 50, 23], [1776, 792, 365], [0, 567, 849], [3915, 710, 3776],
    [4, 4, 4], [154, 154, 154], [3308, 3308, 3308], [19469, 19469, 19469],
    [147, 66, 30], [2342, 1046, 485], [0, 750, 1123], [4793, 949, 4639],
    [4, 4, 4], [154, 154, 154], [3308, 3308, 3308], [19469, 19469, 19469],
    [148, 66, 30], [2342, 1046, 485], [0, 750, 1123], [4793, 949, 4639],
    [4, 4, 4], [146, 146, 146], [3166, 3166, 3166], [19254, 19254, 19254],
    [140, 62, 29], [2229, 995, 461], [0, 714, 1069], [4621, 903, 4470],
    [4, 4, 4], [132, 132, 132], [2895, 2895, 2895], [18802, 18802, 18802],
    [126, 56, 26], [2014, 898, 414], [0, 643, 963], [4327, 803, 4180],
    [7, 7, 7], [243, 243, 243], [4745, 4745, 4745], [22999, 22999, 22999],
    [264, 97, 24], [3968, 1539, 390], [0, 1184, 1774], [7254, 913, 7033],
    [7, 7, 7], [243, 243, 243], [4745, 4744, 4745], [23000, 23000, 23000],
    [265, 97, 24], [3968, 1539, 390], [0, 1184, 1774], [7254, 913, 7033],
    [6, 6, 6], [231, 231, 231], [4574, 4574, 4574], [22777, 22777, 22777],
    [252, 92, 23], [3814, 1465, 371], [0, 1127, 1688], [7032, 869, 6816],
    [6, 6, 6], [232, 232, 232], [4669, 4669, 4669], [25055, 25055, 25055],
    [252, 92, 23], [3854, 1479, 369], [0, 1134, 1698], [7237, 824, 7014],
];

/// Two sources of one size whose sampled fingerprint pixels match but whose other pixels differ
/// measure different bright keys (uncached; the per-view store is covered by
/// `frame_proxies_know_sources_by_identity`).
#[test]
fn bright_key_tells_apart_sources_that_differ_off_the_fingerprint() {
    let base = |x: usize| 0.0004 * 1.02f32.powi(x as i32 % 200);
    let a = Rgb32f::from_fn(256, 256, |x, _| [base(x); 3]);
    let b = Rgb32f::from_fn(256, 256, |x, _| if x % 16 != 0 { [base(x) * 16.0; 3] } else { [base(x); 3] });
    let info = camera_look();
    let s = settings(Process::V20, &[("light.highlights", -60.0)]);
    let req = RenderRequest::fit(256, 256);
    let ka = crate::plan(&a, &info, &s, &req).bright_key.unwrap();
    let kb = crate::plan(&b, &info, &s, &req).bright_key.unwrap();
    assert!(kb > ka + 1.0, "the brighter source keys brighter: {ka} vs {kb}");
}

/// A 640 × 400 frame with smooth gradients and some texture, for the frame-proxy store.
fn textured() -> Rgb32f {
    Rgb32f::from_fn(640, 400, |x, y| {
        let g = 0.002 * 1.012f32.powi(x as i32) * (1.0 + 0.3 * (y as f32 / 400.0));
        let n = if (x * 7 + y * 13) % 5 == 0 { 1.4 } else { 1.0 };
        [g * n, g * 0.9 * n, g * 0.7]
    })
}

/// Two renders of one source through one view's cache that differ only in Exposure sample the
/// bright key's small render once, and key alike.
#[test]
fn bright_key_proxy_is_sampled_once_per_source_and_view() {
    use std::sync::atomic::Ordering;
    let src = std::sync::Arc::new(textured());
    let info = camera_look();
    let cache = crate::StageCache::default();
    let req = RenderRequest::fit(320, 320);
    let mut keys = Vec::new();
    for ev in [0.01, -0.01, 0.01] {
        let s = settings(Process::V20, &[("light.highlights", -60.0), ("light.exposure", ev)]);
        crate::render_cached(&src, &info, &s, &req, &cache);
        keys.push(crate::plan_cached(&src, &info, &s, &req, &cache).bright_key.unwrap());
    }
    assert_eq!(cache.proxies.samples.load(Ordering::Relaxed), 1, "one small render for every Exposure");
    assert!(keys.iter().all(|k| k.to_bits() == keys[0].to_bits()), "{keys:?}");
    assert!(cache.bytes() >= 256 * 160 * 12, "the small render counts in the cache's bytes");
    // a different white balance measures again, on the same small render
    let s = settings(Process::V20, &[("light.highlights", -60.0), ("wb.temp", 3800.0)]);
    let warm = crate::plan_cached(&src, &info, &s, &req, &cache).bright_key.unwrap();
    assert_eq!(warm.to_bits(), crate::plan(&src, &info, &s, &req).bright_key.unwrap().to_bits());
    assert_eq!(cache.proxies.samples.load(Ordering::Relaxed), 1);
}

/// Two sources with the same pixels are told apart by identity: each gets its own small render,
/// and both key alike; a source that differs off the fingerprint keys differently through one cache.
#[test]
fn frame_proxies_know_sources_by_identity() {
    use std::sync::atomic::Ordering;
    let info = camera_look();
    let s = settings(Process::V20, &[("light.highlights", -60.0)]);
    let req = RenderRequest::fit(256, 256);
    let cache = crate::StageCache::default();
    let a = std::sync::Arc::new(textured());
    let b = std::sync::Arc::new(textured());
    let ka = crate::plan_cached(&a, &info, &s, &req, &cache).bright_key.unwrap();
    let kb = crate::plan_cached(&b, &info, &s, &req, &cache).bright_key.unwrap();
    assert_eq!(cache.proxies.samples.load(Ordering::Relaxed), 2, "one small render per source");
    assert_eq!(ka.to_bits(), kb.to_bits());
    let base = |x: usize| 0.0004 * 1.02f32.powi(x as i32 % 200);
    let dim = std::sync::Arc::new(Rgb32f::from_fn(256, 256, |x, _| [base(x); 3]));
    let bright = std::sync::Arc::new(Rgb32f::from_fn(256, 256, |x, _| if x % 16 != 0 { [base(x) * 16.0; 3] } else { [base(x); 3] }));
    let kd = crate::plan_cached(&dim, &info, &s, &req, &cache).bright_key.unwrap();
    let kbr = crate::plan_cached(&bright, &info, &s, &req, &cache).bright_key.unwrap();
    assert!(kbr > kd + 1.0, "the brighter source keys brighter: {kd} vs {kbr}");
}

/// A plan through a view's cache measures the bright key, a window's airlight and its ProRAW
/// neighbourhood bit for bit as a plan sampling the source directly, the first time and from the store.
#[test]
fn cached_plan_measures_the_frame_as_the_uncached_plan() {
    let src = std::sync::Arc::new(textured());
    let s = settings(Process::V20, &[("light.highlights", -60.0), ("light.shadows", 30.0), ("effects.dehaze", 25.0)]);
    let win = crate::PixelWindow { x: 300, y: 200, w: 400, h: 300 };
    let req = RenderRequest { window: Some(win), ..RenderRequest::fit(1280, 1280) };
    let cache = crate::StageCache::default();
    // (a camera curve keys the frame; Apple ProRAW reads the neighbourhood instead)
    let (mut keyed, mut context) = (false, false);
    for info in [camera_look(), crate::tests_proraw::proraw_info()] {
        let direct = crate::plan(&src, &info, &s, &req);
        keyed |= direct.bright_key.is_some();
        context |= direct.frame_context.is_some();
        assert!(direct.fixed_air.is_some());
        for _ in 0..2 {
            let cached = crate::plan_cached(&src, &info, &s, &req, &cache);
            assert_eq!(cached.bright_key.map(f32::to_bits), direct.bright_key.map(f32::to_bits));
            assert_eq!(cached.fixed_air.map(f32::to_bits), direct.fixed_air.map(f32::to_bits));
            let bits = |p: &Option<lightcraft_raster::Plane>| {
                p.as_ref().map(|p| (p.width, p.height, p.data.iter().map(|x| x.to_bits()).collect::<Vec<_>>()))
            };
            assert!(bits(&cached.frame_context) == bits(&direct.frame_context));
        }
    }
    assert!(keyed && context);
    // bright key, airlight and context: three small renders
    assert_eq!(cache.proxies.samples.load(std::sync::atomic::Ordering::Relaxed), 3);
}

#[test]
fn blank_canvas_does_not_set_the_bright_key() {
    let src = Rgb32f::filled(256, 256, [0.01; 3]);
    let info = raw();
    let req = RenderRequest::fit(256, 256);
    let mut s = settings(Process::V20, &[("light.highlights", 100.0)]);
    let key = |s: &DevelopSettings| crate::plan(&src, &info, s, &req).bright_key.unwrap();
    let before = key(&s);
    s.geometry.scale = 70.0;
    s.geometry.constrain_crop = false;
    let after = key(&s);
    assert!((before - after).abs() < 0.001, "blank border changed the key of a uniform photo from {before} to {after}");
}

#[test]
fn frame_proxies_release_dead_sources_and_clear_live_ones() {
    use std::sync::Arc;
    let cache = crate::StageCache::default();
    let info = raw();
    let s = settings(Process::V20, &[("light.highlights", -60.0)]);
    let req = RenderRequest::fit(128, 128);
    let measure = |src: &Arc<Rgb32f>| crate::plan_cached(src, &info, &s, &req, &cache).bright_key.unwrap();
    let a = Arc::new(textured());
    let b = Arc::new(textured());
    measure(&a);
    let one = cache.bytes();
    assert!(one > 0);
    measure(&b);
    assert_eq!(cache.bytes(), 2 * one);
    drop(a);
    assert_eq!(cache.bytes(), one);
    cache.clear();
    assert_eq!(cache.bytes(), 0);
    measure(&b);
    assert_eq!(cache.bytes(), one);
}
