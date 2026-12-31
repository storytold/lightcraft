//! Process V57's Texture (`crate::texture`).

use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, Process, ProcessVersion};
use lightcraft_geom::Point;
use lightcraft_raster::Rgb32f;

use crate::{DeepSamples, OutputDepth, Quality, RenderRequest, SourceInfo, local, render, texture};

/// Settings on `process` with Texture at `amount` (−100..100).
fn with_texture(process: Process, amount: f64) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..Default::default() };
    s.effects.texture = amount;
    s
}

/// `s` with a mask over the whole photo that has `adjust`.
fn masked(mut s: DevelopSettings, adjust: LocalAdjustments) -> DevelopSettings {
    let shape = MaskShape::Linear { start: Point::new(1.5, 0.5), end: Point::new(1.6, 0.5) };
    s.masks.push(Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], adjust, ..Default::default() });
    s
}

/// The green channel of `src` rendered `long` px wide without 8-bit rounding, in linear light.
fn green(src: &Rgb32f, s: &DevelopSettings, long: usize) -> Vec<f32> {
    let req = RenderRequest { depth: OutputDepth::F32Linear, ..RenderRequest::fit(long, long) };
    match render(src, &SourceInfo::default(), s, &req).deep.expect("a deep render").samples {
        DeepSamples::F32(v) => v.as_chunks::<3>().0.iter().map(|c| c[1]).collect(),
        DeepSamples::U16(_) => panic!("float samples"),
    }
}

/// Faint vertical stripes `period` px apart around the light `level`, in a photo `w` px wide.
fn stripes(w: usize, period: f32, level: f32) -> Rgb32f {
    Rgb32f::from_fn(w, w / 8, |x, _| [level * (0.05 * (std::f32::consts::TAU * x as f32 / period).sin()).exp(); 3])
}

/// How much `s` strengthens the stripes of `src` in a render `long` px wide, away from the frame's ends.
fn gain(src: &Rgb32f, s: &DevelopSettings, long: usize) -> f64 {
    let contrast = |s: &DevelopSettings| {
        let img = green(src, s, long);
        let logs: Vec<f64> =
            img.iter().enumerate().filter(|(i, _)| (long / 6..long * 5 / 6).contains(&(i % long))).map(|(_, v)| f64::from(*v).ln()).collect();
        let mean = logs.iter().sum::<f64>() / logs.len() as f64;
        (logs.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / logs.len() as f64).sqrt()
    };
    contrast(s) / contrast(&with_texture(s.process.process(), 0.0))
}

/// The same detail in the photo gets the same Texture whatever the photo's size. Up to V53 it got more the more pixels
/// the photo had.
#[test]
fn texture_reads_the_photo_as_shot() {
    let at = |process: Process, w: usize| gain(&stripes(w, 12.0, 0.18), &with_texture(process, 100.0), w);
    let (small, large) = (at(Process::V57, 480), at(Process::V57, 1440));
    assert!(small > 1.4 && (small - large).abs() < 0.02, "V57: {small:.3} in the small photo, {large:.3} in the large one");
    let (small, large) = (at(Process::V53, 480), at(Process::V53, 1440));
    assert!(large - small > 0.2, "V53: {small:.3} in the small photo, {large:.3} in the large one");
}

/// Previews and exports of every size show the Texture of the photo itself, whatever the size of the cells it is
/// worked out in.
#[test]
fn texture_is_the_same_at_every_export_size() {
    let src = stripes(1920, 64.0, 0.18);
    for amount in [-100.0, 100.0] {
        let s = with_texture(Process::V57, amount);
        let full = gain(&src, &s, 1920);
        for long in [960, 512, 480, 240] {
            let small = gain(&src, &s, long);
            assert!((small - full).abs() < 0.03, "Texture {amount}: {small:.3} at {long} px, {full:.3} at full size");
        }
    }
}

/// Dark, middle and bright detail change alike, raised and lowered. Reading between the levels it is worked out at
/// leaves the strength a few hundredths apart.
#[test]
fn texture_acts_alike_at_every_brightness() {
    for amount in [-100.0, 100.0] {
        let s = with_texture(Process::V57, amount);
        let middle = gain(&stripes(480, 12.0, 0.18), &s, 480);
        for level in [0.004, 0.03, 0.5] {
            let there = gain(&stripes(480, 12.0, level), &s, 480);
            assert!((there - middle).abs() < 0.03, "Texture {amount}: {there:.3} at {level}, {middle:.3} at middle grey");
        }
    }
}

/// The strength rises over the whole slider, fastest at 0, with no step anywhere.
#[test]
fn the_strength_rises_over_the_whole_slider() {
    let at: Vec<f32> = (-100..=100).map(|v| texture::strength(v as f32 / 100.0)).collect();
    assert_eq!(at[100], 0.0);
    assert!(at.windows(2).all(|w| w[1] > w[0] && w[1] - w[0] < 0.014), "{at:?}");
}

/// A mask's Texture adds to the photo's, and the sum is held to ±100.
#[test]
fn a_masks_texture_adds_to_the_photos() {
    let src = stripes(480, 12.0, 0.18);
    let same = |global: f64, local: f64, total: f64| {
        let mask = masked(with_texture(Process::V57, global), LocalAdjustments { texture: local, ..Default::default() });
        let (a, b) = (green(&src, &mask, 480), green(&src, &with_texture(Process::V57, total), 480));
        let worst = a.iter().zip(&b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 1e-4, "{global} and {local} in a mask against {total}: {worst} apart");
    };
    same(0.0, 60.0, 60.0);
    same(30.0, 40.0, 70.0);
    same(30.0, -70.0, -40.0);
    same(80.0, 80.0, 100.0);
}

/// Beside a hard edge the light changes by a quarter of a stop at most, and by less the stronger the edge past one stop.
/// Black stays black, and lights up nothing beside it.
#[test]
fn a_strong_edge_hardly_changes_what_is_beside_it() {
    // the largest change (stops) on the bright side of an edge with `dark` left of 0.18
    let change = |dark: f32, amount: f64| {
        let src = Rgb32f::from_fn(480, 60, |x, _| if x < 240 { [dark; 3] } else { [0.18; 3] });
        let (flat, out) = (green(&src, &with_texture(Process::V57, 0.0), 480), green(&src, &with_texture(Process::V57, amount), 480));
        if dark == 0.0 {
            assert!(out[30 * 480..30 * 480 + 240].iter().all(|&v| v < 1e-4), "Texture {amount} lifts black");
        }
        (240..480).map(|x| (out[30 * 480 + x] / flat[30 * 480 + x]).log2().abs()).fold(0.0, f32::max)
    };
    for amount in [-100.0, 100.0] {
        let by_edge = [0.09, 0.045, 0.01125, 0.0028, 0.0].map(|dark| change(dark, amount));
        assert!(by_edge[0] > 0.1 && by_edge[0] < 0.25 && by_edge.windows(2).all(|w| w[1] < w[0]), "Texture {amount}: {by_edge:?}");
        assert!(by_edge[4] < 0.05, "Texture {amount} beside black: {by_edge:?}");
    }
}

/// Photos saved on a process before V57 keep their Texture, also those saved with a number that open work has taken;
/// a photo without Texture renders as before on every process.
#[test]
fn photos_saved_before_v57_keep_their_texture() {
    let src = stripes(480, 12.0, 0.18);
    for amount in [-60.0, 0.0, 60.0] {
        let at = |process: ProcessVersion| green(&src, &DevelopSettings { process, ..with_texture(Process::V53, amount) }, 480);
        let earlier = at(Process::V53.version());
        for saved in 41..57 {
            assert!(at(ProcessVersion(saved)) == earlier, "Texture {amount}: a saved {saved} doesn't render as V53");
        }
        assert_eq!(at(Process::V57.version()) == earlier, amount == 0.0, "Texture {amount}: V57 against V53");
        for process in Process::ALL.into_iter().filter(|p| *p < Process::V57) {
            let planes = local::plane_sigmas(&with_texture(process, amount), 1500.0, 6000.0, Quality::Full, false);
            assert!(planes.own.is_none() && (amount == 0.0 || planes.texture.is_some()), "Texture {amount} on {process:?}: {planes:?}");
        }
    }
}

/// Local Noise and Defringe keep the fine band they read, which V57's Texture no longer makes for itself.
#[test]
fn local_noise_and_defringe_keep_their_band() {
    let planes = |s: &DevelopSettings| local::plane_sigmas(s, 1500.0, 6000.0, Quality::Full, false);
    let alone = planes(&with_texture(Process::V57, 40.0));
    assert_eq!((alone.texture, alone.own), (None, Some(3.45)));
    for adjust in [LocalAdjustments { noise: 50.0, ..Default::default() }, LocalAdjustments { defringe: 50.0, ..Default::default() }] {
        let (v53, v57) = (planes(&masked(with_texture(Process::V53, 40.0), adjust)), planes(&masked(with_texture(Process::V57, 40.0), adjust)));
        assert!(v53.texture.is_some() && v53.own.is_none());
        assert_eq!((v57.texture, v57.own), (v53.texture, Some(3.45)));
    }
}
