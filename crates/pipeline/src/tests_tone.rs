//! Highlights / Shadows keep the local contrast of the tones they move (issue #632), from process
//! V2; V1 keeps the base it always had (`docs/process-versions.md`).

use std::sync::Arc;

use lightcraft_develop::{DevelopSettings, Process, ProcessVersion, controls};
use lightcraft_raster::{Plane, Rgb32f, Rgba8};

use crate::{Downscale, Quality, RenderRequest, SourceInfo, StageCache, local, render, render_cached};

const W: usize = 1200;
const H: usize = 600;

/// Left half: a bright sky crossed by 1 px twigs (≈ 2.5 EV darker) and a little texture; right
/// half: a dark ground with 1 px light stalks. The two halves meet at x = W/2 (a strong edge).
fn scene() -> Rgb32f {
    Rgb32f::from_fn(W, H, |x, y| {
        let t = 1.0 + 0.06 * (((x * 7 + y * 13) % 5) as f32 - 2.0) / 2.0;
        let line = on_line(x, y);
        let v = if x < W / 2 {
            if line { 0.14 } else { 0.85 }
        } else if line {
            0.06
        } else {
            0.011
        };
        [v * t; 3]
    })
}

/// Thin lines in a chequer of 48 px cells: twigs where a branch crosses the sky, open sky between.
fn on_line(x: usize, y: usize) -> bool {
    (x / 48 + y / 48).is_multiple_of(2) && (x % 4 == 1 || y % 5 == 2)
}

/// log2 of (mean luma off the lines / mean luma on them) over columns `x0..x1`: the twigs' (or
/// stalks') contrast against their surroundings.
fn line_contrast(img: &Rgba8, x0: usize, x1: usize) -> f32 {
    let (mut on, mut off) = ((0.0f64, 0.0f64), (0.0f64, 0.0f64));
    for y in 40..H - 40 {
        for x in x0..x1 {
            let v = luma(img.data[y * W + x]) as f64;
            let acc = if on_line(x, y) { &mut on } else { &mut off };
            acc.0 += v;
            acc.1 += 1.0;
        }
    }
    ((off.0 / off.1) / (on.0 / on.1)).log2().abs() as f32
}

fn shot(s: &DevelopSettings) -> Rgba8 {
    render(&scene(), &SourceInfo::default(), s, &RenderRequest::fit(W, H)).image
}

/// Settings on `process`.
fn on(process: Process) -> DevelopSettings {
    DevelopSettings { process: process.version(), ..DevelopSettings::default() }
}

/// V2 settings with control `id` at `v`.
fn with(id: &str, v: f64) -> DevelopSettings {
    with_on(Process::V2, id, v)
}

fn with_on(process: Process, id: &str, v: f64) -> DevelopSettings {
    let mut s = on(process);
    controls::set(&mut s, id, v);
    s
}

fn luma(p: [u8; 4]) -> f32 {
    0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32
}

/// (mean, rel. local contrast: std of luma minus its 9×9 mean, over the mean) of the block
/// `x0..x1 × 40..H-40`.
fn stats(img: &Rgba8, x0: usize, x1: usize) -> (f32, f32) {
    let l = |x: usize, y: usize| luma(img.data[y * W + x]);
    let (mut sum, mut hp, mut n) = (0.0f64, Vec::new(), 0.0f64);
    for y in 40..H - 40 {
        for x in x0..x1 {
            let mut m = 0.0;
            for dy in 0..9 {
                for dx in 0..9 {
                    m += l(x + dx - 4, y + dy - 4);
                }
            }
            sum += l(x, y) as f64;
            hp.push(l(x, y) - m / 81.0);
            n += 1.0;
        }
    }
    let mean = (sum / n) as f32;
    let var = hp.iter().map(|v| v * v).sum::<f32>() / hp.len() as f32;
    (mean, var.sqrt() / mean)
}

#[test]
fn highlights_keep_the_local_contrast_of_bright_areas() {
    let (plain, hl, exp) = (shot(&on(Process::V2)), shot(&with("light.highlights", -100.0)), shot(&with("light.exposure", -1.0)));
    let (bright, flat_dark) = ((40, 540), (700, 1160));
    let ((m0, c0), (mh, ch), (_, ce)) = (stats(&plain, bright.0, bright.1), stats(&hl, bright.0, bright.1), stats(&exp, bright.0, bright.1));
    let (k0, kh, ke) = (line_contrast(&plain, bright.0, bright.1), line_contrast(&hl, bright.0, bright.1), line_contrast(&exp, bright.0, bright.1));
    // the sky comes down as much as with −1 EV or more…
    assert!(mh < m0 - 25.0, "highlights −100 mean {mh} vs {m0}");
    // …and keeps its twigs as −1 EV does (the edge-aware base alone followed them: 0.73 of
    // Exposure's twig contrast and 0.79 of its local contrast were left)
    assert!(kh > 0.9 * ke && kh > 0.9 * k0, "highlights −100 twig contrast {kh} EV vs exposure −1 {ke}, plain {k0}");
    assert!(ch > 0.9 * ce, "highlights −100 local contrast {ch} vs exposure −1 {ce}, plain {c0}");
    // the dark half is not touched
    let (d0, dh) = (stats(&plain, flat_dark.0, flat_dark.1).0, stats(&hl, flat_dark.0, flat_dark.1).0);
    assert!((dh - d0).abs() < 1.5, "dark half {dh} vs {d0}");
}

#[test]
fn shadows_keep_the_local_contrast_of_dark_areas() {
    let (plain, sh, exp) = (shot(&on(Process::V2)), shot(&with("light.shadows", 100.0)), shot(&with("light.exposure", 1.0)));
    let dark = (640, 1160);
    let ((m0, _), (ms, cs), (_, ce)) = (stats(&plain, dark.0, dark.1), stats(&sh, dark.0, dark.1), stats(&exp, dark.0, dark.1));
    let (k0, ks, ke) = (line_contrast(&plain, dark.0, dark.1), line_contrast(&sh, dark.0, dark.1), line_contrast(&exp, dark.0, dark.1));
    assert!(ms > m0 + 10.0, "shadows +100 mean {ms} vs {m0}");
    // (the edge-aware base alone: 0.75 of Exposure's stalk contrast, 0.72 of its local contrast)
    assert!(ks > 0.9 * ke, "shadows +100 stalk contrast {ks} EV vs exposure +1 {ke}, plain {k0}");
    assert!(cs > 0.9 * ce, "shadows +100 local contrast {cs} vs exposure +1 {ce}");
    // the bright half is not lifted
    let (b0, bs) = (stats(&plain, 40, 540).0, stats(&sh, 40, 540).0);
    assert!((bs - b0).abs() < 1.5, "bright half {bs} vs {b0}");
}

/// On a backlit raw, darken the sky and lift the ground together. Use the same
/// contrast floor and ±1 EV references as the single-slider tests above.
#[test]
fn highlights_and_shadows_together_keep_fine_detail_on_raw() {
    let src = scene();
    let info = SourceInfo { raw: true, ..SourceInfo::default() };
    let develop = |s: &DevelopSettings| render(&src, &info, s, &RenderRequest::fit(W, H)).image;
    let plain = develop(&on(Process::LATEST));
    let mut both = with_on(Process::LATEST, "light.highlights", -100.0);
    controls::set(&mut both, "light.shadows", 100.0);
    let recovered = develop(&both);
    for (region, x0, x1, ev) in [("sky", 40, 540, -1.0), ("ground", 640, 1160, 1.0)] {
        let reference = develop(&with_on(Process::LATEST, "light.exposure", ev));
        let (before, _) = stats(&plain, x0, x1);
        let (after, contrast) = stats(&recovered, x0, x1);
        let (_, expected) = stats(&reference, x0, x1);
        let lines = line_contrast(&recovered, x0, x1);
        let target = line_contrast(&reference, x0, x1);
        assert!(f64::from(after - before) * ev > 0.0, "{region}: mean {before} → {after}");
        assert!(lines > 0.9 * target, "{region}: line contrast {lines} vs exposure {ev:+} EV {target}");
        assert!(contrast > 0.9 * expected, "{region}: local contrast {contrast} vs exposure {ev:+} EV {expected}");
    }
}

#[test]
fn highlights_add_no_halo_at_a_strong_edge() {
    // a flat bright field against a flat dark one: the bright pixels next to the edge come down
    // (nearly) as much as those far from it, the dark ones stay where they are (the guided
    // filter's own softness leaves up to 4 levels within a few px of the edge, as before)
    let src = Rgb32f::from_fn(W, H, |x, _| if x < W / 2 { [0.85; 3] } else { [0.011; 3] });
    let shot = |s: &DevelopSettings| render(&src, &SourceInfo::default(), s, &RenderRequest::fit(W, H)).image;
    let (plain, hl) = (shot(&on(Process::V2)), shot(&with("light.highlights", -100.0)));
    let at = |img: &Rgba8, x: usize| luma(img.data[(H / 2) * W + x]);
    let far = at(&hl, 100) - at(&plain, 100);
    for x in (W / 2 - 40..W / 2).chain(W / 2..W / 2 + 40) {
        let d = at(&hl, x) - at(&plain, x);
        let want = if x < W / 2 { far } else { 0.0 };
        assert!((d - want).abs() <= 5.0, "x {x}: change {d}, far from the edge {want}");
    }
}

/// What V58 changes, a photo saved with V53 keeps: global Shadows, and the darkest tones of a raw on the default base curve
/// without an edit (review on #6877). The 16-bit samples, from dark to bright, were captured on main at 029c53c9c, before
/// V58, on V37. What V41 to V53 change is not in them: Vibrance, mask colours, a Sony α7CR's offset, Blacks, colours brighter
/// than white and a converted negative.
#[test]
fn a_photo_on_v53_keeps_its_shadows_and_darkest_tones() {
    use crate::tests_blacks::{deep, default_curve, scene, settings};
    const AT: [(usize, usize); 6] = [(100, 20), (140, 20), (180, 100), (220, 180), (264, 260), (400, 60)];
    let (src, raw, jpeg) = (scene(1.0), default_curve(), SourceInfo::default());
    let mut got: Vec<[u16; 3]> = Vec::new();
    for (info, shadows) in [(&raw, 0.0), (&raw, 60.0), (&raw, -60.0), (&jpeg, 60.0), (&jpeg, -60.0)] {
        let v = deep(&src, info, &settings(Process::V53, &[("light.shadows", shadows)]));
        got.extend(AT.map(|(x, y)| [0, 1, 2].map(|k| v[(y * 480 + x) * 3 + k])));
    }
    let worst = got.iter().flatten().zip(BEFORE.iter().flatten()).map(|(a, b)| a.abs_diff(*b)).max();
    // exact where they were captured; the maths of another platform may round differently
    let tolerance = if cfg!(all(target_os = "linux", target_arch = "x86_64")) { 0 } else { 16 };
    assert!(worst <= Some(tolerance), "worst difference {worst:?} 16-bit steps\n{got:?}");
}

#[rustfmt::skip]
const BEFORE: [[u16; 3]; 30] = [
    [0, 0, 0], [112, 112, 112], [3197, 979, 0], [0, 3917, 5296], [9796, 881, 9512], [46791, 46791, 46791],
    [118, 118, 118], [1562, 1562, 1562], [6791, 2998, 440], [0, 8261, 10437], [17066, 1233, 16616], [46792, 46792, 46792],
    [0, 0, 0], [0, 0, 0], [369, 112, 0], [0, 1201, 1799], [4834, 0, 4645], [46791, 46791, 46791],
    [1933, 1933, 1933], [3740, 3740, 3740], [8468, 5026, 2663], [0, 9219, 11571], [15073, 5445, 14729], [33513, 33513, 33513],
    [470, 470, 470], [947, 947, 947], [3093, 1396, 648], [0, 3526, 4834], [7139, 1706, 6942], [33512, 33512, 33512],
];

#[test]
fn highlights_down_and_shadows_up_never_swap_tones() {
    // a bright photo with a wide range: darkness, two middle tones a stop apart, a bright sky and a little of the sun
    let tone = |x: usize| [-7.0, -1.2, -0.2, 1.9, 2.4f32][[150, 300, 450, 950].iter().filter(|&&e| x >= e).count()];
    let src = Rgb32f::from_fn(1000, 64, |x, _| [0.18 * tone(x).exp2(); 3]);
    let mut s = on(Process::V58);
    (s.light.highlights, s.light.shadows) = (-100.0, 100.0);
    let img = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(1000, 64)).image;
    let (darker, lighter) = (field(&img, 185), field(&img, 335));
    assert!(lighter > darker + 1.5, "{darker} {lighter}");
}

/// Nor do global Shadows and those of a mask, both at +100: the mask's reads the tone that the global one left (review on
/// #6917). Where they add up, as on V53, they do.
#[test]
fn global_shadows_and_those_of_a_mask_never_swap_tones() {
    use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    let shape = MaskShape::LuminanceRange { lo: 0.0, hi: 1.0, lo_feather: 0.1, hi_feather: 0.1 };
    let everywhere = Mask {
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
        adjust: LocalAdjustments { shadows: 100.0, ..Default::default() },
        ..Default::default()
    };
    // ten steps half a stop apart, from `dark` up, beside a sky
    let swaps = |process: Process, (dark, sky): (f32, f32)| {
        let src = Rgb32f::from_fn(1100, 64, |x, _| [0.18 * (if x < 1000 { dark + 0.5 * (x / 100) as f32 } else { sky }).exp2(); 3]);
        let mut s = with_on(process, "light.shadows", 100.0);
        s.masks.push(everywhere.clone());
        let img = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(1100, 64)).image;
        let steps: Vec<f32> = (0..10).map(|i| field(&img, i * 100 + 10)).collect();
        steps.windows(2).any(|w| w[1] < w[0])
    };
    for photo in [(-6.0, 2.4), (-5.0, 1.0)] {
        assert!(!swaps(Process::V58, photo), "{photo:?}");
    }
    assert!(swaps(Process::V53, (-5.0, 1.0)));
}

/// The mean luma of the 80 columns from `x0` of a 64 px high render (8-bit output is dithered).
fn field(img: &Rgba8, x0: usize) -> f32 {
    (0..64 * 80).map(|i| luma(img.data[i / 80 * img.width + x0 + i % 80])).sum::<f32>() / (64.0 * 80.0)
}

#[test]
fn a_crop_leaves_shadows_as_it_is() {
    // five steps from dark to bright, of which the crop keeps the middle three
    let src = Rgb32f::from_fn(1000, 64, |x, _| [0.18 * [-6.0, -4.0, -1.0, 0.5, 2.5f32][x / 200].exp2(); 3]);
    // (Highlights itself follows the crop, but it does not reach down to the first of them)
    for (highlights, steps) in [(0.0, &[0, 200, 400][..]), (-100.0, &[0])] {
        let mut s = with_on(Process::V58, "light.shadows", 100.0);
        s.light.highlights = highlights;
        let whole = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(1000, 64)).image;
        s.crop.geometry.rect = lightcraft_geom::Rect::new(0.2, 0.0, 0.8, 1.0);
        let crop = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(600, 64)).image;
        for x0 in steps {
            let (cropped, before) = (field(&crop, x0 + 60), field(&whole, x0 + 260));
            assert!((cropped - before).abs() < 1.0, "Highlights {highlights}, {x0}: {cropped} {before}");
        }
    }
}

/// A photo full of small lamps on V58, as a preview (`Smooth`) or an export (`Sharp`) renders it. The two shrink it
/// differently to measure it; the picture itself is not shrunk here.
fn lamps(highlights: f64, shadows: f64, downscale: Downscale) -> Rgba8 {
    let src = Rgb32f::from_fn(960, 640, |x, y| if (x * 7 + y * 13) % 97 == 0 { [4.0; 3] } else { [0.02 + 0.0002 * x as f32; 3] });
    let mut s = on(Process::V58);
    (s.light.highlights, s.light.shadows) = (highlights, shadows);
    render(&src, &SourceInfo::default(), &s, &RenderRequest { downscale, ..RenderRequest::fit(960, 640) }).image
}

#[test]
fn a_preview_measures_its_photo_as_the_export_does() {
    for (highlights, shadows) in [(0.0, 100.0), (-100.0, 100.0), (-100.0, 0.0)] {
        let [preview, export] = [Downscale::Smooth, Downscale::Sharp].map(|downscale| lamps(highlights, shadows, downscale));
        assert!(preview == export, "Highlights {highlights}, Shadows {shadows}");
    }
}

#[test]
fn highlights_does_not_jump_when_shadows_leaves_zero() {
    // (nor Shadows when Highlights does)
    for [before, after] in [[(-100.0, 0.0), (-100.0, 0.01)], [(0.0, 100.0), (-0.01, 100.0)]] {
        let [a, b] = [before, after].map(|(highlights, shadows)| lamps(highlights, shadows, Downscale::Smooth));
        let most = a.data.iter().zip(&b.data).flat_map(|(a, b)| (0..3).map(|c| a[c].abs_diff(b[c]))).max();
        assert!(most <= Some(1), "{before:?} to {after:?}: {most:?}");
    }
}

#[test]
fn shadows_does_not_burn_out_a_brightened_jpeg() {
    // Exposure brightens a rendered picture towards white, not past it, and Shadows follows the light that leaves
    let sky = Rgb32f::from_fn(1000, 64, |x, _| [if x < 100 { 0.03 } else { 0.2 + 0.6 * x as f32 / 1000.0 }; 3]);
    let shot = |exposure: f64, shadows: f64| {
        let mut s = with_on(Process::V58, "light.shadows", shadows);
        s.light.exposure = exposure;
        field(&render(&sky, &SourceInfo::default(), &s, &RenderRequest::fit(1000, 64)).image, 150)
    };
    let lift = |exposure: f64| shot(exposure, 100.0) - shot(exposure, 0.0);
    assert!(lift(1.5) < lift(0.0), "{} {}", lift(1.5), lift(0.0));
}

#[test]
fn a_drag_of_exposure_or_dehaze_never_turns_shadows_back() {
    // dark tones below an even sky, which both sliders push towards the few white parts or away from them
    let tones = [0.006, 0.03, 0.06, 0.65, 0.75, 1.0f32];
    let photo = Arc::new(Rgb32f::from_fn(1000, 64, |x, _| [tones[[200, 400, 600, 790, 980].iter().filter(|&&e| x >= e).count()]; 3]));
    let brighter =
        [[(0.0, 0.0), (0.25, 0.0), (0.5, 0.0), (1.0, 0.0), (2.0, 0.0)], [(0.0, 100.0), (0.0, 50.0), (0.0, 0.0), (0.0, -50.0), (0.0, -100.0)]];
    for drag in brighter {
        let steps = drag.map(|(exposure, dehaze)| {
            let mut s = with_on(Process::V58, "light.shadows", 100.0);
            (s.light.exposure, s.effects.dehaze) = (exposure, dehaze);
            render(&photo, &SourceInfo::default(), &s, &RenderRequest::fit(1000, 64)).image
        });
        for x0 in [50, 250, 450] {
            let level = steps.each_ref().map(|img| field(img, x0));
            assert!(level.windows(2).all(|w| w[1] > w[0]), "{x0}: {level:?} at {drag:?}");
        }
    }
}

#[test]
fn shadows_still_lifts_the_darkest_tones_after_dehaze() {
    // a ramp in fog, whose dark end Dehaze pushes far down
    let fog = Rgb32f::from_fn(1000, 640, |x, _| [0.18 * (x as f32 * 0.0035 - 2.7).exp2(); 3]);
    let shot = |dehaze: f64, shadows: f64| {
        let mut s = with_on(Process::V58, "light.shadows", shadows);
        s.effects.dehaze = dehaze;
        field(&render(&fog, &SourceInfo::default(), &s, &RenderRequest::fit(1000, 640)).image, 0)
    };
    let lift = |dehaze: f64| shot(dehaze, 100.0) - shot(dehaze, 0.0);
    assert!(lift(100.0) > 0.5 * lift(0.0), "{} {}", lift(100.0), lift(0.0));
}

#[test]
fn a_photo_never_gets_the_shadows_of_another() {
    // two dark photos that differ in a bright patch, which `optics::fingerprint` does not see (on 64-bit targets)
    let photo = |patch: f32| {
        let tone = |x, y| if (40..80).contains(&x) && (16..56).contains(&y) { patch } else { 0.02 };
        Arc::new(Rgb32f::from_fn(384, 384, |x, y| [tone(x, y); 3]))
    };
    let (plain, lit) = (photo(0.02), photo(0.9));
    let s = with_on(Process::V58, "light.shadows", 100.0);
    let (info, req) = (SourceInfo::default(), RenderRequest::fit(384, 384));
    let (before, after) = (render(&plain, &info, &s, &req).image, render(&lit, &info, &s, &req).image);
    // the patch lifts the dark around it, by as much as in a photo measured afresh, as a borrowed one always is
    assert!(luma(after.data[0]) > luma(before.data[0]) + 3.0, "{:?} {:?}", before.data[0], after.data[0]);
    assert!(after == render(&*lit, &info, &s, &req).image);
}

/// Shadows reads the mean of a colour's channels, and none of a colour that the retouching took away (review on #6917): the
/// place of a blue light that a spot cloned out, and that of a red eye, render as the grey beside them, whether the photo was
/// measured before with them or not.
#[test]
fn what_a_retouch_removed_leaves_no_mark_in_shadows() {
    use lightcraft_develop::{RedEye, Spot, SpotMode};
    use lightcraft_geom::Point;
    let (centre, req) = (Point::new(0.5, 0.625), RenderRequest::fit(384, 384));
    let spot = Spot {
        points: vec![centre],
        size: 0.12,
        feather: 0.0,
        source_offset: Some(Point::new(-0.3, 0.0)),
        mode: SpotMode::Clone,
        ..Default::default()
    };
    let eye = RedEye { center: centre, rx: 0.12, ry: 0.12, darken: 0.0, ..Default::default() };
    for (colour, spots, red_eye) in [([0.0, 0.0, 0.06], vec![spot], vec![]), ([0.2, 0.02, 0.02], vec![], vec![eye])] {
        // the colour in dark grey, between a bright sky, middle grey and a rim near black
        let src = Arc::new(Rgb32f::from_fn(384, 384, |x, y| match (x, y) {
            (_, 0..96) => [0.72; 3],
            (_, 368..) => [0.002; 3],
            (288.., _) => [0.18; 3],
            _ if (x as f32 - 191.5).hypot(y as f32 - 239.5) < 30.0 => colour,
            _ => [0.02; 3],
        }));
        for shadows in [100.0, -100.0] {
            let mut s = with_on(Process::V58, "light.shadows", shadows);
            let before = render(&src, &SourceInfo::default(), &s, &req).image;
            (s.spots, s.red_eye) = (spots.clone(), red_eye.clone());
            // (a borrowed source is always measured afresh)
            for img in [render(&src, &SourceInfo::default(), &s, &req).image, render(&*src, &SourceInfo::default(), &s, &req).image] {
                let at = |img: &Rgba8, x: usize| (0..256).map(|i| luma(img.data[(232 + i / 16) * 384 + x + i % 16])).sum::<f32>() / 256.0;
                assert!(img.get(192, 240) != before.get(192, 240), "{colour:?}: the retouching took it away");
                assert!((at(&img, 184) - at(&img, 40)).abs() < 0.5, "{colour:?}, Shadows {shadows}: {} beside {}", at(&img, 184), at(&img, 40));
            }
        }
    }
}

/// A spot without a source picks one at the size of the output. Shadows reads that one, not the one that its small render would pick.
#[test]
fn shadows_reads_the_source_that_a_spot_picks() {
    use lightcraft_develop::{Spot, SpotMode};
    use lightcraft_geom::Point;
    // stripes that the small render is too small for: a spot on the grey ones matches the blue ones on the left best, and without
    // them the even grey on the right
    let src = Rgb32f::from_fn(1536, 384, |x, y| {
        let line = if y / 2 % 2 == 0 { 0.002 } else { 0.05 };
        match (x, y) {
            (_, 0..100) => [0.5; 3],
            (_, 284..) => [0.002; 3],
            (0..683, _) => [line, line, line + 0.02],
            (683..853, _) => [line; 3],
            _ => [0.026; 3],
        }
    });
    let shot = |source_offset| {
        let mut s = with_on(Process::V58, "light.shadows", 100.0);
        let points = vec![Point::new(0.5, 0.5)];
        s.spots = vec![Spot { points, size: 50.0 / 1536.0, source_offset, mode: SpotMode::Clone, ..Default::default() }];
        render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(1536, 384)).image
    };
    assert!(shot(None) == shot(Some(Point::new(-120.0 / 1536.0, 0.0))));
}

/// Nor does it take the halo that Glow puts around a blue light for grey: it lifts that as one in the photo itself.
#[test]
fn shadows_reads_the_colour_of_a_glow() {
    // a blue light in dark grey, between a rim near black and a middle grey that gives the photo its light
    let dark = Rgb32f::from_fn(384, 384, |x, y| match (x, y) {
        (_, 368..) => [0.002; 3],
        (224.., _) => [0.12; 3],
        _ if (x as f32 - 111.5).hypot(y as f32 - 183.5) < 24.0 => [0.0, 0.0, 4.0],
        _ => [0.01; 3],
    });
    let mut s = with_on(Process::V58, "light.shadows", 100.0);
    let mut glow = s.clone();
    (glow.effects.glow.amount, glow.effects.glow.spread) = (100.0, 100.0);
    let mut lit = dark.clone();
    crate::glow::apply(&mut lit, &glow, 384.0);
    // (the mean of 16 × 16 pixels of the halo)
    let halo = |src: &Rgb32f, s: &DevelopSettings| {
        let img = render(src, &SourceInfo::default(), s, &RenderRequest::fit(384, 384)).image;
        (0..256).map(|i| luma(img.data[(176 + i / 16) * 384 + 144 + i % 16])).sum::<f32>() / 256.0
    };
    let (added, recorded) = (halo(&dark, &glow), halo(&lit, &s));
    assert!((added - recorded).abs() < 2.0, "{added} where Glow added it, {recorded} where the photo has it");
    (s.light.shadows, glow.light.shadows) = (0.0, 0.0);
    assert!((halo(&dark, &glow) - halo(&lit, &s)).abs() < 0.1);
}

#[test]
fn shadows_lifts_blue_less_than_green_as_light() {
    // near black, a dark blue and a dark green of the same luminance, and two bright greys
    let colours = [[0.0007; 3], [0.0100, 0.0125, 0.0300], [0.0100, 0.0149, 0.0040], [0.5; 3], [0.9f32; 3]];
    let src = Rgb32f::from_fn(1000, 64, |x, _| colours[[100, 350, 600, 950].iter().filter(|&&e| x >= e).count()]);
    let shot =
        |shadows: f64| render(&src, &SourceInfo::default(), &with_on(Process::V58, "light.shadows", shadows), &RenderRequest::fit(1000, 64)).image;
    let (before, after) = (shot(0.0), shot(100.0));
    let gain = |x0: usize| field(&after, x0) / field(&before, x0);
    assert!(gain(185) > 1.2 && gain(435) > 1.1 * gain(185), "blue {} green {}", gain(185), gain(435));
}

#[test]
fn zero_highlights_and_shadows_render_without_the_base() {
    let mut s = on(Process::V2);
    s.light.highlights = 0.0;
    s.light.shadows = 0.0;
    controls::set(&mut s, "effects.clarity", 40.0);
    // no base plane is computed or read (the per-pixel stage sees log luminance): the render is
    // the one it always was
    assert_eq!(local::plane_sigmas(&s, 1200.0, 1200.0, Quality::Full, false).base, None);
    assert!(local::plane_sigmas(&with("light.shadows", 1.0), 1200.0, 1200.0, Quality::Full, false).base.is_some());
}

#[test]
fn median_keeps_steps_and_drops_thin_lines() {
    let p = Plane::from_fn(40, 30, |x, y| if x < 20 { -2.0 } else { 2.0 } + if y == 15 || x == 8 { -3.0 } else { 0.0 });
    let m = local::median_hv(&p, 2);
    for y in 0..30 {
        for x in 0..40 {
            let want = if x < 20 { -2.0 } else { 2.0 };
            assert_eq!(m.get(x, y), want, "({x}, {y})");
        }
    }
    assert_eq!(local::median_hv(&p, 0).data, p.data);
    assert_eq!(local::base_detail_radius(5568.0), 8);
    assert_eq!(local::base_detail_radius(300.0), 0);
    assert_eq!(local::base_detail_radius(1e9), local::BASE_DETAIL_MAX);
}

#[test]
fn median_matches_a_plain_per_pixel_median() {
    let p =
        Plane::from_fn(37, 23, |x, y| (((x * 31 + y * 17) * 2_654_435_761usize) % 1000) as f32 / 250.0 - 2.0 + if x % 5 == 0 { 0.5 } else { 0.0 });
    for r in [1, 2, 4, 9] {
        let med = |v: &mut Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v[r]
        };
        let rows = Plane::from_fn(37, 23, |x, y| med(&mut (0..=2 * r).map(|k| p.get((x + k).saturating_sub(r).min(36), y)).collect()));
        let want = Plane::from_fn(37, 23, |x, y| med(&mut (0..=2 * r).map(|k| rows.get(x, (y + k).saturating_sub(r).min(22))).collect()));
        assert_eq!(local::median_hv(&p, r).data, want.data, "r {r}");
    }
}

#[test]
fn median_orders_special_values_and_ties_like_total_cmp() {
    // the running window keeps keys in `f32::total_cmp` order: NaNs of either sign, signed zeros,
    // infinities and long runs of equal values come out bit for bit as a sorted per-pixel window
    // does, also on planes narrower or shorter than the window
    let special = [f32::NAN, -f32::NAN, 0.0, -0.0, f32::INFINITY, f32::NEG_INFINITY, f32::MIN_POSITIVE, -1.0, 1.0, 1.0, 1.0];
    let bits = |p: &Plane| p.data.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    for (w, h) in [(1, 1), (2, 3), (5, 1), (19, 7), (61, 9)] {
        let p = Plane::from_fn(w, h, |x, y| special[(x * 7 + y * 3 + (x * y) % 5) % special.len()]);
        for r in [1, 2, 9, 24] {
            let med = |v: &mut Vec<f32>| {
                v.sort_by(f32::total_cmp);
                v[r]
            };
            let rows = Plane::from_fn(w, h, |x, y| med(&mut (0..=2 * r).map(|k| p.get((x + k).saturating_sub(r).min(w - 1), y)).collect()));
            let want = Plane::from_fn(w, h, |x, y| med(&mut (0..=2 * r).map(|k| rows.get(x, (y + k).saturating_sub(r).min(h - 1))).collect()));
            assert_eq!(bits(&local::median_hv(&p, r)), bits(&want), "{w}x{h} r {r}");
        }
    }
}

/// A row of "8"s (two rings each, strokes 1.3 detail radii `r` wide, neighbours 0.8 radii apart):
/// dark lettering on a bright panel at the size of a bus number, as log luminance.
fn lettering(r: usize) -> (Plane, impl Fn(usize, usize) -> bool) {
    let rf = r as f32;
    let ring = move |x: f32, y: f32, cx: f32, cy: f32, outer: f32| {
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
        d <= outer && d >= outer - 1.3 * rf
    };
    let stroke = move |x: usize, y: usize| {
        let (x, y) = (x as f32, y as f32);
        (0..5).any(|i| {
            let cx = 150.0 + i as f32 * 7.4 * rf;
            ring(x, y, cx, 200.0 - 2.8 * rf, 2.9 * rf) || ring(x, y, cx, 200.0 + 3.2 * rf, 3.3 * rf)
        })
    };
    (Plane::from_fn(900, 400, |x, y| if stroke(x, y) { -4.6 } else { -1.3 }), stroke)
}

#[test]
fn gaps_between_letters_keep_their_own_tone_in_the_base() {
    // At the size of a bus number in a 7000 px photo, a median at the detail radius filled the
    // gaps between the digits and around their waists with the letters' tone: 360 panel pixels
    // sat over 1 EV (up to 2.3 EV) above their base, so Shadows lifted them by up to 1.3 EV into
    // bright blocks. The wider median sees the panel there, so the gaps keep their own tone.
    let ppl = 6960.0;
    let r = local::base_detail_radius(ppl);
    assert_eq!(r, 10);
    let (l, stroke) = lettering(r);
    let (w, h) = (l.width, l.height);
    let base = local::tone_base(&l, 0.015 * ppl as f32, r, true);
    // panel pixels at least 3 px from a stroke (the guided filter's own edge softness aside)
    let panel = |x: usize, y: usize| !(x.saturating_sub(2)..(x + 3).min(w)).any(|a| (y.saturating_sub(2)..(y + 3).min(h)).any(|b| stroke(a, b)));
    let (mut worst, mut under) = (0.0f32, 0usize);
    for y in 0..h {
        for x in (0..w).filter(|&x| panel(x, y)) {
            let d = l.get(x, y) - base.get(x, y);
            worst = worst.max(d);
            under += usize::from(d > 1.0);
        }
    }
    assert!(under == 0 && worst < 1.0, "{under} panel px over 1 EV above their base; worst {worst} EV");
}

#[test]
fn isolated_lines_up_to_the_detail_radius_stay_out_of_the_base() {
    // Light lines 1 to 9 px wide on a dark ground (twigs against a dark wall, r = 10): the base
    // keeps the ground's tone under each, as under the median (#632), so Shadows lifts them with
    // the ground and they keep their contrast. Clamping to the window's quartiles instead let lines
    // of 6 px and more a third to two thirds of the way into the base.
    let ppl = 6960.0;
    let r = local::base_detail_radius(ppl);
    let widths = [1usize, 2, 3, 4, 5, 6, 7, 8, 9];
    let l = Plane::from_fn(1300, 200, |x, _| {
        let (i, off) = (x / 130, x % 130);
        if i < widths.len() && (60..60 + widths[i]).contains(&off) { -2.0 } else { -6.0 }
    });
    let base = local::tone_base(&l, 0.015 * ppl as f32, r, true);
    for (i, wd) in widths.iter().enumerate() {
        let leak = (base.get(i * 130 + 60 + wd / 2, 100) + 6.0) / 4.0;
        assert!(leak.abs() < 0.05, "a {wd} px line is {leak} of the way into the base");
    }
}

#[test]
fn only_process_v8_on_takes_the_detail_free_base() {
    // V2 to V7 keep the plain median (V1 has none): they are released and frozen (`tests_legacy`)
    for p in Process::ALL {
        let s = DevelopSettings { process: p.version(), ..Default::default() };
        assert_eq!(local::base_keeps_gaps(&s), p >= Process::V8, "{p:?}");
    }
    let (l, _) = lettering(10);
    let plain = local::guided_fast(&local::median_hv(&l, 10), 100.0, local::BASE_EPS);
    assert_eq!(local::tone_base(&l, 100.0, 10, false).data, plain.data);
    assert_ne!(local::tone_base(&l, 100.0, 10, true).data, plain.data);
}

#[test]
fn detail_free_keeps_steps_and_regions() {
    // a step between two flat regions, and a flat field, come out as they went in
    let step = Plane::from_fn(90, 60, |x, _| if x < 45 { -4.0 } else { 0.5 });
    assert_eq!(local::detail_free(&step, 6).data, step.data);
    let flat = Plane::from_fn(31, 17, |_, _| -1.25);
    assert_eq!(local::detail_free(&flat, 3).data, flat.data);
    assert_eq!(local::detail_free(&step, 0).data, step.data);
    // tiny and empty planes, and NaNs, are not a panic
    for (w, h) in [(1, 1), (2, 3), (5, 1)] {
        let p = Plane::from_fn(w, h, |x, y| if (x + y) % 2 == 0 { f32::NAN } else { 1.0 });
        assert_eq!(local::detail_free(&p, 4).data.len(), w * h);
    }
    assert!(local::detail_free(&Plane::new(0, 0), 4).data.is_empty());
}

#[test]
fn v1_keeps_the_base_it_always_had() {
    // V1's base is the edge-aware filter of log luminance itself, as before process V2: no median
    // radius, and `tone_base` at 0 is that filter bit for bit
    let v1 = with_on(Process::V1, "light.highlights", -100.0);
    assert_eq!(ProcessVersion::legacy().process(), Process::V1);
    for ppl in [300.0, 1200.0, 5568.0, 1e6] {
        for q in [Quality::Full, Quality::Draft] {
            let sig = local::plane_sigmas(&v1, ppl, ppl, q, false);
            assert!(sig.base.is_some());
            assert_eq!(sig.base_detail, 0, "V1 at {ppl} px");
            assert_eq!(local::tone_base_detail(&v1, ppl), 0);
        }
    }
    let l =
        Plane::from_fn(301, 157, |x, y| (((x * 31 + y * 17) * 2_654_435_761usize) % 1000) as f32 / 250.0 - 2.0 + if x % 5 == 0 { 0.5 } else { 0.0 });
    for sg in [1.0f32, 4.5, 18.0] {
        assert_eq!(local::tone_base(&l, sg, 0, true).data, local::guided_fast(&l, sg, local::BASE_EPS).data, "sigma {sg}");
    }
    // V2 takes the median wherever the image is big enough for one
    let v2 = with("light.highlights", -100.0);
    assert_eq!(local::plane_sigmas(&v2, 5568.0, 5568.0, Quality::Full, false).base_detail, local::base_detail_radius(5568.0));
    assert_eq!(local::plane_sigmas(&v2, 300.0, 300.0, Quality::Full, false).base_detail, 0);
}

#[test]
fn only_v2_keeps_the_twigs_under_highlights() {
    let bright = (40, 540);
    let (p1, p2) = (shot(&on(Process::V1)), shot(&on(Process::V2)));
    // without Highlights / Shadows the processes render alike
    assert!(p1 == p2, "plain renders differ between V1 and V2");
    let (h1, h2, e) =
        (shot(&with_on(Process::V1, "light.highlights", -100.0)), shot(&with("light.highlights", -100.0)), shot(&with("light.exposure", -1.0)));
    let (k1, k2, ke) = (line_contrast(&h1, bright.0, bright.1), line_contrast(&h2, bright.0, bright.1), line_contrast(&e, bright.0, bright.1));
    // V1 is the base from before (≈ 0.73 of Exposure's twig contrast), V2 keeps them
    assert!(k1 < 0.85 * ke && k2 > 0.9 * ke, "twig contrast V1 {k1} EV, V2 {k2} EV, exposure −1 {ke} EV");
}

#[test]
fn the_base_plane_is_cached_per_process() {
    let s1 = with_on(Process::V1, "light.highlights", -100.0);
    let s2 = with("light.highlights", -100.0);
    // moving a photo between processes (Update to Current Process, then undo) with warm caches
    // renders what a fresh render does
    let src = Arc::new(scene());
    let (info, req) = (SourceInfo::default(), RenderRequest::fit(W, H));
    let cache = StageCache::default();
    for s in [&s1, &s2, &s1, &s2] {
        let warm = render_cached(&src, &info, s, &req, &cache).image;
        assert!(warm == render(&src, &info, s, &req).image, "process {:?}", s.process);
    }
    let sig = local::plane_sigmas(&s2, W as f64, W as f64, Quality::Full, false);
    let sg = sig.base.unwrap();
    assert_ne!(local::base_key(&s1, sg, 0), local::base_key(&s2, sg, 0), "the process is part of the key");
    assert_ne!(local::base_key(&s2, sg, 0), local::base_key(&s2, sg, sig.base_detail));
}

/// Issue #1632: past its last fitted knot (here 1.0 stop below the sensor's white, scene 1.0, at
/// 8-bit 233, as on the CC0 ILCE-7CR file) a raw's camera tone curve closed on white exponentially
/// in linear light, so Exposure +1 rendered the sensor's white at 255 and Exposure +2 left the top
/// stop it recorded (scene 0.5..1.0) under one 8-bit code. The latest process rolls off in stops
/// and keeps both apart; V1 to V4 keep their look.
#[test]
fn exposure_keeps_the_highlights_a_camera_curve_recorded() {
    use lightcraft_color::transfer::linear_to_srgb;
    let knots = std::array::from_fn(|i| {
        let x = 0.003 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-3.3 * x).exp()]
    });
    let info = SourceInfo { raw: true, camera_tone: crate::tone::CameraTone::new(knots), ..SourceInfo::default() };
    let at = |process: Process, ev: f32, y: f32| {
        let o = crate::finish::base_tone(&on(process), &info, 1.0).apply(y * ev.exp2());
        (linear_to_srgb(o.clamp(0.0, 1.0)) * 255.0).round()
    };
    for ev in [0.0, 1.0, 2.0] {
        let (white, half) = (at(Process::LATEST, ev, 1.0), at(Process::LATEST, ev, 0.5));
        assert!(white <= 254.0, "Exposure {ev:+}: the sensor's white renders at {white}");
        assert!(white - half >= 1.5, "Exposure {ev:+}: the top stop spans {half}..{white}");
    }
    // the earlier processes are frozen: the sensor's white at 255 from Exposure +1
    for p in [Process::V1, Process::V2, Process::V3, Process::V4] {
        assert_eq!(at(p, 1.0, 1.0), 255.0, "{p:?}");
    }
    // up to the last knot every process renders the camera's curve
    for y in [0.003, 0.02, 0.18, 0.4, 0.5] {
        let (v2, v3) = (crate::finish::base_tone(&on(Process::V2), &info, 1.0), crate::finish::base_tone(&on(Process::LATEST), &info, 1.0));
        assert!((v2.apply(y) - v3.apply(y)).abs() < 1e-6, "{y}");
    }
}

/// Issue #1632: a raw without a camera curve takes the generic curve, which reached white about ¼
/// stop past the sensor's white (scene 1.0) and clipped there, so Exposure +1 rendered the top stop
/// the sensor recorded (scene 0.5..1.0) at 8-bit 255 from its upper half. The latest process rolls
/// off in stops from half a stop below the white point; V1 to V4 keep their look.
#[test]
fn exposure_keeps_the_highlights_the_generic_curve_recorded() {
    use lightcraft_color::transfer::linear_to_srgb;
    let info = SourceInfo { raw: true, ..SourceInfo::default() };
    let at = |process: Process, ev: f32, y: f32| {
        let o = crate::finish::base_tone(&on(process), &info, 1.0).apply(y * ev.exp2());
        (linear_to_srgb(o.clamp(0.0, 1.0)) * 255.0).round()
    };
    for ev in [0.0, 1.0, 2.0] {
        let (white, half) = (at(Process::LATEST, ev, 1.0), at(Process::LATEST, ev, 0.5));
        assert!(white <= 253.0, "Exposure {ev:+}: the sensor's white renders at {white}");
        assert!(white - half >= 3.0, "Exposure {ev:+}: the top stop spans {half}..{white}");
    }
    // the curve still reaches white, 5 stops past the sensor's
    assert_eq!(at(Process::LATEST, 5.0, 1.0), 255.0);
    // the earlier processes are frozen: the sensor's white at 255 from Exposure +1
    for p in [Process::V1, Process::V2, Process::V3, Process::V4] {
        assert_eq!(at(p, 1.0, 1.0), 255.0, "{p:?}");
    }
    assert_eq!(at(Process::V2, 0.0, 1.0), at(Process::V1, 0.0, 1.0));
    // below the knee every process renders the same curve
    let (v2, v3) = (crate::finish::base_tone(&on(Process::V2), &info, 1.0), crate::finish::base_tone(&on(Process::LATEST), &info, 1.0));
    for y in [0.003, 0.02, 0.18, 0.4, 0.6] {
        assert_eq!(v2.apply(y), v3.apply(y), "{y}");
    }
}
