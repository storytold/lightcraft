//! Process V58's Dehaze (issue #2369, `crate::haze_around`).

use lightcraft_develop::{DevelopSettings, Process, ProcessVersion};
use lightcraft_raster::Rgb32f;

use crate::{DeepSamples, OutputDepth, PixelWindow, RenderRequest, SourceInfo, render};

const W: usize = 240;
const H: usize = 160;
const SKY: [f32; 3] = [0.62, 0.68, 0.75];

/// Settings on `process` with Dehaze at `amount` (−100..100).
fn dehaze(process: Process, amount: f64) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..Default::default() };
    s.effects.dehaze = amount;
    s
}

/// `src` rendered without 8-bit rounding, in linear light.
fn linear(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, window: Option<PixelWindow>) -> Vec<[f32; 3]> {
    let req = RenderRequest { depth: OutputDepth::F32Linear, window, ..RenderRequest::fit(src.width, src.height) };
    match render(src, info, s, &req).deep.expect("a deep render").samples {
        DeepSamples::F32(v) => v.as_chunks::<3>().0.to_vec(),
        DeepSamples::U16(_) => panic!("float samples"),
    }
}

/// Mean green of the pixels `keep` picks.
fn mean(img: &[[f32; 3]], keep: impl Fn(usize, usize) -> bool) -> f32 {
    let picked: Vec<f32> = img.iter().enumerate().filter(|(i, _)| keep(i % W, i / W)).map(|(_, c)| c[1]).collect();
    picked.iter().sum::<f32>() / picked.len() as f32
}

fn light_tile(x: usize, y: usize) -> bool {
    (x / 2 + y / 2).is_multiple_of(2)
}

/// A bright sky over ground without haze: light stones with dark gaps between them.
fn sky_over_ground() -> Rgb32f {
    Rgb32f::from_fn(W, H, |x, y| match (y < 60, light_tile(x, y)) {
        (true, _) => SKY,
        (false, true) => [0.22, 0.2, 0.17],
        (false, false) => [0.012, 0.01, 0.008],
    })
}

/// Photos saved on a process before V58 keep their Dehaze, also those saved with a number reserved by a pull request
/// that has not landed.
#[test]
fn photos_saved_before_v58_keep_their_dehaze() {
    let (src, info) = (sky_over_ground(), SourceInfo::default());
    let at = |process: ProcessVersion| linear(&src, &info, &DevelopSettings { process, ..dehaze(Process::V53, 60.0) }, None);
    let v53 = at(Process::V53.version());
    for reserved in 54..58 {
        assert_eq!(at(ProcessVersion(reserved)), v53, "a saved {reserved} renders as V53");
    }
    assert_ne!(at(Process::V58.version()), v53);
}

/// Raising Dehaze brings back the detail haze has flattened: dark detail in it darkens more than the light detail
/// beside it.
#[test]
fn raising_dehaze_brings_back_detail_in_haze() {
    let halfway = |c: [f32; 3]| std::array::from_fn(|k| (c[k] + SKY[k]) / 2.0);
    let src = Rgb32f::from_fn(W, H, |x, y| match (y < 40, light_tile(x, y)) {
        (true, _) => SKY,
        (false, true) => halfway([0.2, 0.18, 0.15]),
        (false, false) => halfway([0.03, 0.028, 0.022]),
    });
    let contrast = |amount: f64| {
        let out = linear(&src, &SourceInfo::default(), &dehaze(Process::V58, amount), None);
        let of = |want: bool| mean(&out, |x, y| (90..140).contains(&y) && light_tile(x, y) == want);
        (of(true) / of(false)).ln()
    };
    let (before, after) = (contrast(0.0), contrast(100.0));
    assert!(after > before * 3.0, "the detail's contrast only goes from {before:.3} to {after:.3}");
}

/// Dark things next to a bright sky keep their light at full strength: no black halo along the edge.
#[test]
fn raising_dehaze_leaves_no_black_edge_under_a_bright_sky() {
    let src = Rgb32f::from_fn(W, H, |_, y| if y < 60 { SKY } else { [0.02, 0.03, 0.012] });
    let out = linear(&src, &SourceInfo::default(), &dehaze(Process::V58, 100.0), None);
    let row = |y: usize| mean(&out, |_, v| v == y);
    let far = row(H - 5);
    assert!(far > 0.0);
    for y in 60..H {
        assert!(row(y) > far * 0.9, "row {y}: {} against {far} far from the sky", row(y));
    }
}

/// The haze follows edges: a bright sky keeps its light right up to a dark roof, both ways, instead of a rim around it.
#[test]
fn dehaze_leaves_no_rim_in_the_sky_beside_a_dark_edge() {
    let src = Rgb32f::from_fn(W, H, |_, y| match y {
        0..20 => [1.0; 3],
        20..100 => [0.2; 3],
        _ => [0.005; 3],
    });
    for amount in [-100.0, 100.0] {
        let out = linear(&src, &SourceInfo::default(), &dehaze(Process::V58, amount), None);
        let row = |y: usize| mean(&out, |_, v| v == y);
        // (the wider area's light still changes slowly towards the edge)
        let (beside, near) = (row(98), row(94));
        assert!((beside / near).ln().abs() < 0.25, "Dehaze {amount}: {beside} beside the edge, {near} a little away");
    }
}

/// Lowering Dehaze adds haze in proportion to a tone's own light: black stays black, a middle tone lifts, and lighter
/// tones stay lighter.
#[test]
fn lowering_dehaze_keeps_black_black_and_the_tones_in_order() {
    let step = |x: usize| (x / 24) as f32 / 9.0;
    let src = Rgb32f::from_fn(W, H, |x, _| [step(x).powf(2.2); 3]);
    let bars = |amount: f64| {
        let out = linear(&src, &SourceInfo::default(), &dehaze(Process::V58, amount), None);
        (0..10).map(|b| mean(&out, |x, _| (24 * b + 9..24 * b + 15).contains(&x))).collect::<Vec<f32>>()
    };
    let (plain, hazy) = (bars(0.0), bars(-100.0));
    assert!(hazy[0] < 0.001, "black renders at {}", hazy[0]);
    assert!(hazy[4] > plain[4] * 1.5, "a middle tone lifts from {} to {}", plain[4], hazy[4]);
    assert!(hazy.windows(2).all(|w| w[1] > w[0]), "lighter tones stay lighter: {hazy:?}");
}

/// A small lit area that gets lighter column by column, in a frame of `around`.
fn small_lit_area(around: f32) -> Rgb32f {
    Rgb32f::from_fn(100, 100, |x, y| match (45..55).contains(&x) && (45..55).contains(&y) {
        true => [0.45 + 0.4 * (x - 45) as f32 / 9.0; 3],
        false => [around; 3],
    })
}

/// A small area much brighter than the rest of the frame keeps its detail in both directions, on screen and in a deep
/// export: the frame's white says nothing about it, so it is not stretched flat against it.
#[test]
fn dehaze_keeps_the_detail_of_a_small_bright_area() {
    for around in [0.05, 0.0] {
        let (src, info) = (small_lit_area(around), SourceInfo::default());
        for amount in [-100.0, -25.0, 25.0, 100.0] {
            let s = dehaze(Process::V58, amount);
            let deep: Vec<f32> = linear(&src, &info, &s, None)[50 * 100 + 45..50 * 100 + 55].iter().map(|c| c[1]).collect();
            assert!(deep.windows(2).all(|w| w[1] > w[0] + 0.005), "Dehaze {amount} in {around}: {deep:?}");
            let screen = render(&src, &info, &s, &RenderRequest::fit(100, 100)).image;
            let screen: Vec<u8> = (45..55).map(|x| screen.get(x, 50)[1]).collect();
            assert!(screen.windows(2).all(|w| w[1] > w[0]), "Dehaze {amount} in {around}, on screen: {screen:?}");
        }
    }
}

/// A frame that is black but for a small lit area still has haze to change, both ways; a frame without light stays black.
#[test]
fn dehaze_reaches_a_small_lit_area_on_black() {
    let info = SourceInfo::default();
    let lit = |amount: f64| linear(&small_lit_area(0.0), &info, &dehaze(Process::V58, amount), None)[50 * 100 + 47][1];
    let plain = lit(0.0);
    assert!(lit(50.0) < plain - 0.01, "+50 leaves {plain} at {}", lit(50.0));
    assert!(lit(-50.0) > plain + 0.01, "-50 leaves {plain} at {}", lit(-50.0));
    let black = Rgb32f::from_fn(60, 40, |_, _| [0.0; 3]);
    for amount in [-100.0, 100.0] {
        let out = linear(&black, &info, &dehaze(Process::V58, amount), None);
        assert!(out.iter().flatten().all(|&v| v == 0.0), "Dehaze {amount} lights a black frame");
    }
}

/// The haze is relative to the photo's own light: a raw exposed a stop darker and lifted by a stop of Exposure dehazes
/// the same.
#[test]
fn dehaze_follows_exposure() {
    let bright = sky_over_ground().map(|c| c.map(|v| v * 0.25));
    let dark = bright.map(|c| c.map(|v| v * 0.5));
    let info = SourceInfo { raw: true, ..Default::default() };
    for amount in [-70.0, 70.0] {
        let s = dehaze(Process::V58, amount);
        let mut lifted = s.clone();
        lifted.light.exposure = 1.0;
        let (a, b) = (linear(&bright, &info, &s, None), linear(&dark, &info, &lifted, None));
        let worst = a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 2e-3, "Dehaze {amount}: {worst} apart");
    }
}

/// A zoomed window takes its haze from the whole frame, so it matches the same part of the whole render.
#[test]
fn a_window_dehazes_like_the_whole_render() {
    let (src, info) = (sky_over_ground(), SourceInfo::default());
    let win = PixelWindow { x: 70, y: 40, w: 90, h: 70 };
    for amount in [-100.0, 100.0] {
        let s = dehaze(Process::V58, amount);
        let (whole, part) = (linear(&src, &info, &s, None), linear(&src, &info, &s, Some(win)));
        assert_eq!(part.len(), win.w * win.h);
        for (i, p) in part.iter().enumerate() {
            let q = whole[(win.y + i / win.w) * W + win.x + i % win.w];
            assert!((0..3).all(|k| (p[k] - q[k]).abs() < 2e-3), "Dehaze {amount}, window pixel {i}: {p:?} against {q:?}");
        }
    }
}

/// Damaged pixels stay where they are: the finite pixels around them still render finite.
#[test]
fn hostile_pixels_do_not_spread() {
    let src = Rgb32f::from_fn(96, 64, |x, y| match (x + 3 * y) % 7 {
        0 => [f32::NAN, 0.2, 0.1],
        1 => [f32::INFINITY, 0.5, 0.5],
        2 => [-1.0, 0.0, 0.0],
        3 => [0.0; 3],
        _ => [0.3, 0.32, 0.36],
    });
    for amount in [-100.0, 100.0] {
        let out = linear(&src, &SourceInfo::default(), &dehaze(Process::V58, amount), None);
        for (i, (p, s)) in out.iter().zip(&src.data).enumerate() {
            assert!(s.iter().any(|v| !v.is_finite()) || p.iter().all(|v| v.is_finite()), "Dehaze {amount}, pixel {i}: {p:?}");
        }
    }
}
