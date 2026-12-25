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
    let (gain, meta) = (map(channels), meta(channels));
    let (into, back) = (p3().inverse().unwrap(), p3());
    let mut lit = stored().map(|p| through(&into, p));
    craft_gainmap::apply(&mut lit.data, W, H, &gain, &meta, 1.0).unwrap();
    let lit = lit.map(|p| through(&back, p)).oriented(orientation);
    let gain_map = GainMap::new(gain, &meta, &p3(), orientation).unwrap();
    (stored().oriented(orientation), SourceInfo { gain_map: Some(Arc::new(gain_map)), ..SourceInfo::default() }, lit)
}

fn hdr() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.hdr.enabled = true;
    s
}

fn deep(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, window: Option<PixelWindow>) -> Vec<f32> {
    let req = RenderRequest { depth: OutputDepth::F32Hdr, window, ..RenderRequest::fit(W, W) };
    match render(src, info, s, &req).deep.map(|d| d.samples) {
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

/// A picture much smaller than its map shows the map's average, not single codes of it.
#[test]
fn a_small_render_averages_a_fine_map() {
    let src = Rgb32f::from_fn(256, 256, |_, _| [0.4; 3]);
    let checks = GainImage {
        width: 256,
        height: 256,
        channels: 1,
        data: (0..256 * 256).map(|i| if (i % 256 + i / 256) % 2 == 0 { 0 } else { 255 }).collect(),
    };
    let gain_map = GainMap::new(checks, &meta(1), &Mat3::IDENTITY, Orientation::Normal).unwrap();
    let info = SourceInfo { gain_map: Some(Arc::new(gain_map)), ..SourceInfo::default() };
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(25, 25) };
    let Some(DeepSamples::F32(v)) = render(&src, &info, &hdr(), &req).deep.map(|d| d.samples) else { panic!("no float samples") };
    let (min, max) = v.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
    assert!(max < min * 1.1, "one flat tone, not a pattern: {min} to {max}");
}
