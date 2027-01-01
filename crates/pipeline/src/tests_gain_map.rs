//! A source's gain map in the render (issue #6784): an HDR render that samples the map as it goes
//! must show what it would show of a source brightened by the whole map beforehand, which is what
//! `craft-gainmap` does to a full picture.

use std::sync::Arc;

use craft_gainmap::{GainImage, GainMapMeta};
use lightcraft_color::Mat3;
use lightcraft_develop::{DevelopSettings, controls};
use lightcraft_geom::{Orientation, Rect};
use lightcraft_raster::Rgb32f;

use crate::gain_map::GainMap;
use crate::{DeepSamples, OutputDepth, PixelWindow, RenderRequest, SourceInfo, StageCache, render, render_cached};

const W: usize = 120;
const H: usize = 80;

/// The SDR base as the file stores it: smooth, so that resampling before or after the gain is one.
fn stored() -> Rgb32f {
    Rgb32f::from_fn(W, H, |x, y| {
        let (u, v) = (x as f32 / W as f32, y as f32 / H as f32);
        [0.15 + 0.5 * u, 0.2 + 0.3 * v, 0.45 - 0.2 * u]
    })
}

fn map(channels: usize) -> GainImage {
    let (w, h) = (W / 2, H / 2);
    let code = |i: usize| {
        let (x, y, c) = (i / channels % w, i / channels / w, i % channels);
        (30 + 150 * x / w + 60 * y / h) as u8 + 5 * c as u8
    };
    GainImage { width: w, height: h, channels, data: (0..w * h * channels).map(code).collect() }
}

fn meta(channels: usize) -> GainMapMeta {
    GainMapMeta { multichannel: channels == 3, alternate_headroom: 2.0, min: [-0.5; 3], max: [2.0; 3], gamma: [1.4; 3], ..GainMapMeta::default() }
}

/// The primaries the three-channel map applies in.
fn p3() -> Mat3 {
    lightcraft_color::DISPLAY_P3.to_space(&lightcraft_color::REC2020)
}

fn through(m: &Mat3, p: [f32; 3]) -> [f32; 3] {
    m.to_f32().map(|r| r[0] * p[0] + r[1] * p[1] + r[2] * p[2])
}

/// The source as loaded with its gain map, and the same source brightened beforehand.
fn sources(channels: usize, orientation: Orientation) -> (Rgb32f, SourceInfo, Rgb32f) {
    sources_of(&stored(), map(channels), &meta(channels), &p3(), orientation)
}

/// [`sources`] of the SDR base `stored` and a map whose gains apply in the primaries `own`.
fn sources_of(stored: &Rgb32f, gain: GainImage, meta: &GainMapMeta, own: &Mat3, orientation: Orientation) -> (Rgb32f, SourceInfo, Rgb32f) {
    let into = own.inverse().unwrap();
    let mut lit = stored.map(|p| through(&into, p));
    craft_gainmap::apply(&mut lit.data, stored.width, stored.height, &gain, meta, 1.0).unwrap();
    let lit = lit.map(|p| through(own, p)).oriented(orientation);
    let gain_map = GainMap::new(gain, meta, own, orientation).unwrap();
    (stored.oriented(orientation), SourceInfo { gain_map: Some(Arc::new(gain_map)), ..SourceInfo::default() }, lit)
}

fn hdr() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.hdr.enabled = true;
    s
}

fn deep(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, window: Option<PixelWindow>) -> Vec<f32> {
    deep_of(src, info, s, &RenderRequest { window, ..RenderRequest::fit(W, W) })
}

fn deep_of(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Vec<f32> {
    match render(src, info, s, &RenderRequest { depth: OutputDepth::F32Hdr, ..*req }).deep.map(|d| d.samples) {
        Some(DeepSamples::F32(v)) => v,
        other => panic!("expected float samples, got {other:?}"),
    }
}

/// The largest difference of two renders, relative to SDR white.
fn difference(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

#[test]
fn the_map_follows_every_geometry() {
    let mut turned = hdr();
    turned.orientation = Orientation::Rotate90;
    let mut cropped = hdr();
    cropped.crop.geometry.rect = Rect { x0: 0.1, y0: 0.15, x1: 0.85, y1: 0.9 };
    cropped.crop.geometry.angle = 7.0;
    cropped.crop.flip_h = true;
    let mut warped = hdr();
    warped.optics.distortion = 40.0;
    // the stages that measure the whole frame on a small copy of it
    let mut toned = hdr();
    controls::set(&mut toned, "light.highlights", -80.0);
    controls::set(&mut toned, "effects.dehaze", 40.0);
    let window = Some(PixelWindow { x: 20, y: 15, w: 40, h: 40 });
    let cases = [
        ("whole", hdr(), None),
        ("rotated", turned, None),
        ("cropped", cropped.clone(), None),
        ("cropped window", cropped, window),
        ("warped", warped, None),
        ("toned", toned.clone(), None),
        ("toned window", toned, window),
    ];
    for channels in [1, 3] {
        for orientation in [Orientation::Normal, Orientation::Rotate90, Orientation::Transverse] {
            let (src, info, lit) = sources(channels, orientation);
            for (name, s, window) in &cases {
                let what = format!("{name}, {channels} channel(s), {orientation:?}");
                let got = deep(&src, &info, s, *window);
                let wanted = deep(&lit, &SourceInfo::default(), s, *window);
                assert!(difference(&got, &wanted) < 0.03, "{what}: {}", difference(&got, &wanted));
                let sdr = deep(&src, &SourceInfo::default(), s, *window);
                assert!(difference(&got, &sdr) > 0.3, "{what}: the map shows");
            }
        }
    }
}

/// Lateral CA correction reads each colour at a place of its own, and its gain belongs there too:
/// beside a sharp edge of the map, red and blue can be on the other side of it than green.
#[test]
fn the_map_follows_each_colour_of_a_lateral_ca_correction() {
    let mut s = hdr();
    // (far past the sliders' ends: the colours are to part by pixels in a picture this small)
    (s.optics.ca_red, s.optics.ca_blue) = (2000.0, -2000.0);
    // half a stop, so that blending gains or light between the edge's two pixels is nearly one
    let meta = |channels| GainMapMeta { multichannel: channels == 3, max: [0.5; 3], ..GainMapMeta::default() };
    for channels in [1, 3] {
        let code = |i: usize| if i / channels % W < W * 3 / 4 { 0 } else { 255 - 40 * (i % channels) as u8 };
        let edge = GainImage { width: W, height: H, channels, data: (0..W * H * channels).map(code).collect() };
        for orientation in [Orientation::Normal, Orientation::Rotate90] {
            let (src, info, lit) = sources_of(&stored(), edge.clone(), &meta(channels), &Mat3::IDENTITY, orientation);
            let (got, wanted) = (deep(&src, &info, &s, None), deep(&lit, &SourceInfo::default(), &s, None));
            assert!(difference(&got, &wanted) < 0.03, "{channels} channel(s), {orientation:?}: {}", difference(&got, &wanted));
        }
    }
}

/// A picture larger than its map shows codes between two whole ones, whose gains `craft-gainmap`
/// has on the curve of the map's gamma: far from a line between the darkest codes.
#[test]
fn codes_between_two_whole_ones_follow_the_gamma() {
    let differences = [(1, [10.0; 3]), (1, [2.2; 3]), (3, [10.0, 2.2, 1.0])].map(|(channels, gamma)| {
        let (w, h) = (W / 10, H / 10);
        let dark = GainImage { width: w, height: h, channels, data: (0..w * h * channels).map(|i| (i / channels % 4) as u8).collect() };
        let meta = GainMapMeta { multichannel: channels == 3, alternate_headroom: 4.0, max: [4.0; 3], gamma, ..GainMapMeta::default() };
        let (src, info, lit) = sources_of(&stored(), dark, &meta, &Mat3::IDENTITY, Orientation::Normal);
        difference(&deep(&src, &info, &hdr(), None), &deep(&lit, &SourceInfo::default(), &hdr(), None))
    });
    assert!(differences.iter().all(|d| *d < 0.001), "gamma 10, gamma 2.2, one per colour: {differences:?}");
}

/// A gain below one takes a dark, saturated colour below zero in some channel of the file's own
/// primaries, and is cut off there: cut off in the working space, it would leave another colour.
#[test]
fn a_single_gain_clamps_in_the_files_own_colours() {
    let own = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020);
    let dark = Rgb32f::from_fn(W, H, |x, y| {
        let (u, v) = (x as f32 / W as f32, y as f32 / H as f32);
        [0.06 * u, 0.06 * v, 0.06 * (1.0 - u)]
    });
    let offset = [1.0 / 64.0; 3];
    let meta = |channels| GainMapMeta { min: [-2.0; 3], max: [0.0; 3], base_offset: offset, alternate_offset: offset, ..meta(channels) };
    let one = map(1);
    let mut before = dark.clone();
    craft_gainmap::apply(&mut before.data, W, H, &one, &GainMapMeta { alternate_offset: [0.0; 3], ..meta(1) }, 1.0).unwrap();
    let below = before.data.iter().filter(|p| p.iter().any(|v| *v < offset[0])).count();
    assert!(below > 0 && below < W * H, "some colours go below zero and some don't: {below}");

    let equal = GainImage { channels: 3, data: one.data.iter().flat_map(|c| [*c; 3]).collect(), ..one };
    let stored = dark.map(|p| through(&own, p));
    let [(single, lit), (planes, _)] = [(1, one), (3, equal)].map(|(channels, gain)| {
        let (src, info, lit) = sources_of(&stored, gain, &meta(channels), &own, Orientation::Normal);
        (deep(&src, &info, &hdr(), None), deep(&lit, &SourceInfo::default(), &hdr(), None))
    });
    let differences = [difference(&single, &planes), difference(&single, &lit), difference(&planes, &lit)];
    assert!(differences.iter().all(|d| *d < 1e-5), "single and planes, single and whole, planes and whole: {differences:?}");
}

/// An HDR edit's SDR and HDR renders share a view's stage cache; only the HDR one has the gain.
#[test]
fn renditions_sharing_a_stage_cache_stay_apart() {
    let (src, info, _) = sources(1, Orientation::Normal);
    let src = Arc::new(src);
    let cache = StageCache::default();
    let s = hdr();
    let sdr = RenderRequest::fit(W, W);
    let deep = RenderRequest { depth: OutputDepth::F32Hdr, ..sdr };
    for req in [sdr, deep, sdr] {
        let (cached, fresh) = (render_cached(&src, &info, &s, &req, &cache), render(&src, &info, &s, &req));
        assert_eq!(cached.image, fresh.image);
        assert_eq!(cached.deep, fresh.deep);
    }
    let plain = render(&src, &SourceInfo::default(), &s, &sdr);
    assert_eq!(render(&src, &info, &s, &sdr).image, plain.image, "an SDR render shows the base alone");
}

/// A picture much smaller than its map shows the mean of the map's light, not single codes of it nor
/// the gain of the mean code: of gains 1 and 16 in equal parts that is 4, where the light's is 8.5.
#[test]
fn a_small_render_averages_a_fine_map() {
    let stored = Rgb32f::from_fn(256, 256, |_, _| [0.1; 3]);
    let checks = GainImage {
        width: 256,
        height: 256,
        channels: 1,
        data: (0..256 * 256).map(|i| if (i % 256 + i / 256) % 2 == 0 { 0 } else { 255 }).collect(),
    };
    let small = RenderRequest::fit(25, 25);
    for (gamma, offset) in [(1.0, 0.0), (2.2, 1.0 / 64.0)] {
        let range = GainMapMeta { alternate_headroom: 4.0, max: [4.0; 3], ..GainMapMeta::default() };
        let meta = GainMapMeta { gamma: [gamma; 3], base_offset: [offset; 3], alternate_offset: [offset; 3], ..range };
        let (src, info, lit) = sources_of(&stored, checks.clone(), &meta, &Mat3::IDENTITY, Orientation::Normal);
        let v = deep_of(&src, &info, &hdr(), &small);
        let (min, max) = v.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
        assert!(max < min * 1.1, "gamma {gamma}: one flat tone, not a pattern: {min} to {max}");
        // half a code is 0.5 % of light here, and a cell of 11 × 11 checks has one more of a kind: 0.8 %
        let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
        let (got, wanted) = (mean(&v), mean(&deep_of(&lit, &SourceInfo::default(), &hdr(), &small)));
        assert!((got / wanted - 1.0).abs() < 0.02, "gamma {gamma}: as bright as the whole picture made small: {got} for {wanted}");
    }
}
