//! Auto Fix: light and colour in one step (#4856).

use lightcraft_develop::{DevelopSettings, WbMode};
use lightcraft_pipeline::{RenderRequest, SourceInfo, auto, render};
use lightcraft_raster::Rgb32f;

/// A soft gradient of greys, each multiplied by `cast` (a photo taken under coloured light).
fn scene(cast: [f32; 3]) -> Rgb32f {
    Rgb32f::from_fn(96, 64, |x, y| {
        let v = 0.04 + 0.4 * (x as f32 / 95.0) * (0.6 + 0.4 * y as f32 / 63.0);
        [v * cast[0], v * cast[1], v * cast[2]]
    })
}

/// How far the rendered result is from grey: the mean gap between its blue and red channels.
fn blue_minus_red(src: &Rgb32f, s: &DevelopSettings) -> f64 {
    let out = render(src, &SourceInfo::default(), s, &RenderRequest::fit(96, 64)).image;
    let sum: f64 = out.data.iter().map(|p| p[2] as f64 - p[0] as f64).sum();
    sum / out.data.len().max(1) as f64
}

#[test]
fn a_blue_cast_comes_out_closer_to_grey() {
    let src = scene([0.75, 1.0, 1.35]);
    let before = DevelopSettings::default();
    let after = auto::auto_fix(&src, &SourceInfo::default(), &before);
    assert_eq!(after.wb.mode, WbMode::Auto, "the cast is corrected");
    let (b, a) = (blue_minus_red(&src, &before), blue_minus_red(&src, &after));
    assert!(b > 10.0, "the unedited render is visibly blue ({b})");
    assert!(a.abs() < b / 2.0, "Auto Fix brings it towards grey ({b} -> {a})");
}

#[test]
fn a_neutral_photo_keeps_its_white_balance_and_gets_the_tone() {
    let src = scene([1.0, 1.0, 1.0]);
    let before = DevelopSettings::default();
    let after = auto::auto_fix(&src, &SourceInfo::default(), &before);
    assert_eq!(after.wb, before.wb, "no cast: the white balance is left alone");
    let tone = auto::auto_tone(&src, &SourceInfo::default(), &before);
    assert_eq!(after.light.contrast, tone.contrast, "the tone is the one of Auto Settings");
}

#[test]
fn a_second_auto_fix_changes_nothing() {
    for cast in [[0.75, 1.0, 1.35], [1.3, 1.0, 0.7], [1.0, 1.25, 1.0]] {
        let src = scene(cast);
        let once = auto::auto_fix(&src, &SourceInfo::default(), &DevelopSettings::default());
        let twice = auto::auto_fix(&src, &SourceInfo::default(), &once);
        assert_eq!(once, twice, "cast {cast:?}");
    }
}

/// Mean of the rendered result's channels (display-referred, so a darker photo gives a lower number).
fn mean_level(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> f64 {
    let out = render(src, info, s, &RenderRequest::fit(96, 64)).image;
    let sum: f64 = out.data.iter().map(|p| p[0] as f64 + p[1] as f64 + p[2] as f64).sum();
    sum / (3 * out.data.len().max(1)) as f64
}

/// A rendered photo (a JPEG) is already toned: Auto must not leave one of middling lightness
/// clearly darker than it came in, which the rule fitted on raw files did.
#[test]
fn auto_does_not_darken_a_rendered_photo_of_middling_lightness() {
    let src = Rgb32f::from_fn(96, 64, |x, y| [0.03 + 0.55 * (x as f32 / 95.0) * (0.5 + 0.5 * y as f32 / 63.0); 3]);
    let rendered = SourceInfo::default();
    let before = DevelopSettings::default();
    let mut after = before.clone();
    let tone = auto::auto_tone(&src, &rendered, &before);
    after.light.exposure = tone.exposure;
    after.light.contrast = tone.contrast;
    after.light.highlights = tone.highlights;
    after.light.shadows = tone.shadows;
    let (b, a) = (mean_level(&src, &rendered, &before), mean_level(&src, &rendered, &after));
    assert!(a > b * 0.93, "Auto darkened a rendered photo ({b} -> {a})");
    // the same pixels as a raw file get the raw rule, which is lower
    let raw = SourceInfo { raw: true, ..SourceInfo::default() };
    assert!(tone.exposure > auto::auto_tone(&src, &raw, &before).exposure);
    // nothing to measure: Exposure stays 0
    assert_eq!(auto::auto_tone(&Rgb32f::new(0, 0), &rendered, &before).exposure, 0.0);
}
