//! Image regressions for #1237, adapted from Andrew Frahn's LightCraft PR #1283 (7033afbeb3).

use lightcraft_develop::{DevelopSettings, Process};
use lightcraft_raster::{Rgb32f, Rgba8};
use lightcraft_scenes::haze::{black_pct, luminance8};

use crate::{RenderRequest, SourceInfo, render};

const W: usize = 360;
const H: usize = 180;

fn checker(x: usize, y: usize) -> bool {
    (x / 6 + y / 6).is_multiple_of(2)
}

fn shot(src: &Rgb32f, dehaze: f64) -> Rgba8 {
    let mut s = DevelopSettings { process: Process::LATEST.version(), ..DevelopSettings::default() };
    s.effects.dehaze = dehaze;
    render(src, &SourceInfo::default(), &s, &RenderRequest::fit(W, H)).image
}

/// Mean linear luminance of each level of the checkerboard in a strip of ground.
fn levels(img: &Rgba8, x: usize, width: usize) -> [f32; 2] {
    let mut sum = [0.0; 2];
    let mut count = [0; 2];
    for y in 12..H - 12 {
        for x in x..x + width {
            let level = usize::from(!checker(x, y));
            sum[level] += luminance8(img.get(x, y));
            count[level] += 1;
        }
    }
    std::array::from_fn(|i| sum[i] / count[i] as f32)
}

#[test]
fn textured_shadows_next_to_bright_sky_keep_their_detail() {
    // #2550 already covers a uniform dark field. Keep the same edge with both shade and texture.
    let src = Rgb32f::from_fn(W, H, |x, y| {
        let v = if x < W / 2 {
            0.8
        } else if checker(x, y) {
            0.03
        } else {
            0.30
        };
        [v; 3]
    });
    let base = shot(&src, 0.0);
    let interior_x = 3 * W / 4;
    let before = levels(&base, interior_x, 48);
    for amount in [10.0, 50.0, 100.0] {
        let img = shot(&src, amount);
        let ground = img.crop(W / 2, 12, W / 2, H - 24);
        let edge = levels(&img, W / 2, 12);
        let interior = levels(&img, interior_x, 48);
        assert!(black_pct(&ground) < 1.0, "+{amount}: {:.2}% black pixels on textured ground", black_pct(&ground));
        assert!(edge[0] > interior[0] * 0.5, "+{amount}: shadows at the edge {edge:?}, inside {interior:?}");
        assert!(edge[1] - edge[0] > (before[1] - before[0]) * 0.5, "+{amount}: texture {before:?} → {edge:?}");
        if amount == 50.0 {
            let ev = ((interior[0] + interior[1]) / (before[0] + before[1])).log2();
            assert!(ev > -0.5, "+{amount}: haze-free ground loses {ev:.2} EV");
        }
    }
}

#[test]
fn stronger_dehaze_recovers_more_contrast_under_a_veil() {
    // A bright sky sets the airlight. The ground's checker has a uniform veil over it.
    let src = Rgb32f::from_fn(W, H, |x, y| {
        let v = if x < W / 2 {
            0.8
        } else if checker(x, y) {
            0.24
        } else {
            0.42
        };
        [v; 3]
    });
    let contrast = |amount| {
        let [dark, light] = levels(&shot(&src, amount), 3 * W / 4, 48);
        (light - dark) / (light + dark)
    };
    let [base, low, moderate, extreme] = [0.0, 10.0, 50.0, 100.0].map(contrast);
    assert!(moderate > base && extreme > moderate, "contrast {base:.3} → {moderate:.3} → {extreme:.3}");
    assert!(low < moderate, "+10 contrast {low:.3}, +50 {moderate:.3}");
}
