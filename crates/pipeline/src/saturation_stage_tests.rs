use super::*;
use crate::{RenderRequest, SourceInfo, render};
use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, Treatment};
use lightcraft_geom::Point;
use lightcraft_raster::Rgb32f;

fn on(p: Process, saturation: f64) -> DevelopSettings {
    let mut s = DevelopSettings { process: p.version(), ..Default::default() };
    s.color.saturation = saturation;
    s
}

fn scene() -> Rgb32f {
    Rgb32f::from_fn(48, 32, |x, y| [0.01 + 0.012 * x as f32, 0.15, 0.02 + 0.015 * y as f32])
}

fn raw() -> SourceInfo {
    SourceInfo { raw: true, default_tone: Some(0.0), ..Default::default() }
}

fn luminance(p: [f32; 3]) -> f32 {
    p.iter().zip(PRO_Y).map(|(v, w)| v * w).sum()
}

/// The slider's percentage is the change in each channel's distance from the colour's grey, and the luminance stays.
#[test]
fn a_colour_moves_away_from_its_grey_by_the_sliders_percentage() {
    let p = [0.42, 0.30, 0.22];
    let y = luminance(p);
    for v in [-1.0f32, -0.5, 0.25, 0.8] {
        let q = rule(p, 1.0 + v);
        for (was, is) in p.iter().zip(q) {
            assert!(((is - y) - (1.0 + v) * (was - y)).abs() < 1e-6, "{v}: {was} went to {is}");
        }
        assert!((luminance(q) - y).abs() < 1e-6, "{v}");
    }
    for grey in [0.0, 0.18, 1.0, 3.0] {
        assert!(rule([grey; 3], 2.0).iter().all(|v| (v - grey).abs() < 1e-5), "{grey}");
    }
}

/// A channel never goes below 0, and one that is there already stays where it was, so the slider leaves 0 without a jump.
#[test]
fn a_channel_stops_at_zero_without_a_jump() {
    let strong = rule([0.5, 0.05, 0.02], 2.0);
    assert!(strong.iter().all(|v| *v >= 0.0) && strong[2] == 0.0, "{strong:?}");
    let outside = [0.3, 0.1, -0.02];
    let near = rule(outside, 1.001);
    assert!(near.iter().zip(outside).all(|(a, b)| (a - b).abs() < 1e-3), "{near:?}");
    assert!(rule(outside, 2.0)[2] >= outside[2]);
}

/// V54 changes Saturation and nothing else, on a raw and on a JPEG: at 0, and in black & white at any value, a photo renders
/// as on V53, and one saved on an earlier number keeps its Saturation until it is updated. Blacks is below 0, which V50
/// changed on a JPEG, so V54 can't pass by rendering as V48 does.
#[test]
fn v54_changes_only_saturation() {
    let src = scene();
    let img = |s: &DevelopSettings, info: &SourceInfo| render(&src, info, s, &RenderRequest::fit(48, 32)).image.data;
    let on = |p: Process, v: f64| {
        let mut s = on(p, v);
        s.light.blacks = -60.0;
        s
    };
    assert!(img(&on(Process::V48, 0.0), &SourceInfo::default()) != img(&on(Process::V53, 0.0), &SourceInfo::default()));
    for info in [raw(), SourceInfo::default()] {
        assert!(img(&on(Process::V53, 0.0), &info) == img(&on(Process::V54, 0.0), &info));
        for v in [-60.0, 60.0] {
            let before = img(&on(Process::V53, v), &info);
            assert!(before != img(&on(Process::V54, v), &info), "{v}");
            let saved = DevelopSettings { process: lightcraft_develop::ProcessVersion(53), ..on(Process::V54, v) };
            assert!(before == img(&saved, &info) && saved.process.is_outdated(), "{v}");
            // Saturation weighs the B&W Mix, so the mix has to be on for a change to that weight to show.
            let bw = |p, v| {
                let mut s = DevelopSettings { treatment: Treatment::Bw, ..on(p, v) };
                (s.bw_mix.red, s.bw_mix.orange, s.bw_mix.blue) = (45.0, -30.0, -60.0);
                s
            };
            assert!(img(&bw(Process::V53, v), &info) != img(&bw(Process::V53, 0.0), &info), "{v}");
            assert!(img(&bw(Process::V53, v), &info) == img(&bw(Process::V54, v), &info), "{v}");
        }
    }
}

/// A mask over the whole photo gives what the slider gives, and the two add up.
#[test]
fn a_masks_saturation_takes_the_same_rule_and_adds_to_the_slider() {
    let src = scene();
    let masked = |global: f64, local: f64| {
        let mut s = on(Process::V54, global);
        let mut mask = Mask::default();
        mask.components.push(MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 4.0, ry: 4.0, angle: 0.0, feather: 0.0, invert: false },
        });
        mask.adjust.saturation = local;
        s.masks.push(mask);
        render(&src, &raw(), &s, &RenderRequest::fit(48, 32)).image.data
    };
    let close = |a: &[[u8; 4]], b: &[[u8; 4]]| a.iter().flatten().zip(b.iter().flatten()).all(|(a, b)| a.abs_diff(*b) <= 1);
    for total in [-80.0, 60.0] {
        let slider = masked(total, 0.0);
        assert!(close(&masked(0.0, total), &slider), "{total}");
        assert!(close(&masked(total * 0.5, total * 0.5), &slider), "{total}");
    }
}
