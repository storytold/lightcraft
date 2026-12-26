//! Pixel tests of the local (mask) adjustment sliders.

use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
use lightcraft_geom::Point;
use lightcraft_raster::{Rgb32f, Rgba8};
use std::sync::Arc;

use crate::{RenderRequest, SourceInfo, render};

const W: usize = 240;
const H: usize = 120;

/// A deterministic hash in −1..1.
fn noise(x: usize, y: usize, k: u32) -> f32 {
    let mut v = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ k.wrapping_mul(0xcb1a_b31f);
    v ^= v >> 13;
    v = v.wrapping_mul(0x5bd1_e995);
    v ^= v >> 15;
    (v & 0xffff) as f32 / 32768.0 - 1.0
}

/// Settings with one mask covering the left half (x < 0.45), with `adjust`.
fn left_mask(adjust: LocalAdjustments) -> DevelopSettings {
    let shape = MaskShape::Linear { start: Point::new(0.45, 0.5), end: Point::new(0.46, 0.5) };
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape }],
        adjust,
        ..Default::default()
    });
    s
}

fn shot(src: &Rgb32f, s: &DevelopSettings) -> Rgba8 {
    render(src, &SourceInfo::default(), s, &RenderRequest::fit(W, H)).image
}

/// Standard deviation of `f(pixel)` over columns `x0..x1` (rows 4..H-4).
fn spread(img: &Rgba8, x0: usize, x1: usize, f: impl Fn([u8; 4]) -> f32) -> f32 {
    let v: Vec<f32> = (4..H - 4).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| f(img.data[y * W + x])).collect();
    let m = v.iter().sum::<f32>() / v.len() as f32;
    (v.iter().map(|a| (a - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
}

fn luma(p: [u8; 4]) -> f32 {
    0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32
}

fn chroma(p: [u8; 4]) -> f32 {
    p[0] as f32 - p[2] as f32
}

#[test]
fn local_clarity_changes_only_the_visible_mask() {
    // Two identical midtone edges, well inside and well outside the mask.
    let src = Rgb32f::from_fn(W, H, |x, _| [if x % (W / 2) < W / 4 { 0.10 } else { 0.28 }; 3]);
    let mut s = left_mask(LocalAdjustments::default());
    let neutral = shot(&src, &s);
    let clarity_plane = |s: &DevelopSettings| crate::local::plane_sigmas(s, W as f64, W as f64, crate::Quality::Full, false).clarity;
    assert!(clarity_plane(&s).is_none());

    s.masks[0].adjust.clarity = 100.0;
    assert!(clarity_plane(&s).is_some());
    let visible = shot(&src, &s);
    let peak = |center| (center - 4..=center + 4).map(|x| visible.get(x, H / 2)[1].abs_diff(neutral.get(x, H / 2)[1])).max().unwrap_or(0);
    assert!(peak(W / 4) >= 3, "visible Clarity must move the inside edge by at least 3/255");
    assert!(peak(3 * W / 4) <= 1, "the far outside edge must stay within 1/255");

    s.masks[0].visible = false;
    assert!(clarity_plane(&s).is_none());
    assert!(shot(&src, &s).data == neutral.data, "hidden Clarity must not affect the render");
}

#[test]
fn local_noise_smooths_luminance_noise_inside_the_mask() {
    let src = Rgb32f::from_fn(W, H, |x, y| [0.18 * (1.0 + 0.12 * noise(x, y, 1)); 3]);
    let plain = shot(&src, &DevelopSettings::default());
    let base = spread(&plain, 10, 90, luma);
    let on = shot(&src, &left_mask(LocalAdjustments { noise: 100.0, ..Default::default() }));
    let off = shot(&src, &left_mask(LocalAdjustments { noise: -100.0, ..Default::default() }));
    let (smoothed, boosted) = (spread(&on, 10, 90, luma), spread(&off, 10, 90, luma));
    assert!(smoothed < 0.6 * base, "noise +100: {smoothed} vs {base}");
    assert!(boosted > 1.2 * base, "noise −100: {boosted} vs {base}");
    // outside the mask nothing changes
    assert_eq!(spread(&on, 150, 230, luma), spread(&plain, 150, 230, luma));
    // the mean brightness is kept
    let mean = |img: &Rgba8| (4..H - 4).flat_map(|y| (10..90).map(move |x| luma(img.data[y * W + x]))).sum::<f32>() / (80 * (H - 8)) as f32;
    assert!((mean(&on) - mean(&plain)).abs() < 2.0);
}

#[test]
fn local_moire_removes_colour_speckle_inside_the_mask() {
    let src = Rgb32f::from_fn(W, H, |x, y| {
        let n = 0.25 * noise(x, y, 2);
        [0.18 * (1.0 + n), 0.18, 0.18 * (1.0 - n)]
    });
    let plain = shot(&src, &DevelopSettings::default());
    let base = spread(&plain, 10, 90, chroma);
    let on = shot(&src, &left_mask(LocalAdjustments { moire: 100.0, ..Default::default() }));
    let reduced = spread(&on, 10, 90, chroma);
    assert!(reduced < 0.4 * base, "moiré +100: {reduced} vs {base}");
    assert_eq!(spread(&on, 150, 230, chroma), spread(&plain, 150, 230, chroma));
    // luminance is kept
    assert!((spread(&on, 10, 90, luma) - spread(&plain, 10, 90, luma)).abs() < 1.0);
    // positive Noise also calms colour noise (less than Moiré)
    let n = spread(&shot(&src, &left_mask(LocalAdjustments { noise: 100.0, ..Default::default() })), 10, 90, chroma);
    assert!(n < 0.8 * base && n > reduced, "{n}");
}

/// #6007: the stage cache counts the chroma plane a Moiré mask keeps, a whole colour image per cached size.
#[test]
fn the_stage_cache_counts_a_moire_masks_chroma_plane() {
    let src = Arc::new(Rgb32f::from_fn(W, H, |x, y| {
        let n = 0.25 * noise(x, y, 2);
        [0.18 * (1.0 + n), 0.18, 0.18 * (1.0 - n)]
    }));
    let held = |s: &DevelopSettings| {
        let cache = crate::StageCache::default();
        crate::render_cached(&src, &SourceInfo::default(), s, &RenderRequest::fit(W, H), &cache);
        cache.bytes()
    };
    let plain = held(&DevelopSettings::default());
    let moire = held(&left_mask(LocalAdjustments { moire: 100.0, ..Default::default() }));
    assert!(moire >= plain + 12 * W * H, "{moire} vs {plain}: the chroma image is not counted");
}

#[test]
fn local_defringe_desaturates_purple_edges_only() {
    // dark | bright edge at x = 40 (inside the mask) and x = 200 (outside), each with a purple
    // fringe column; a flat purple patch (no edge) at x 60..80
    let src = Rgb32f::from_fn(W, H, |x, _| {
        let fringe = x == 39 || x == 40 || x == 199 || x == 200;
        if fringe {
            [0.25, 0.04, 0.3]
        } else if (60..80).contains(&x) {
            [0.2, 0.08, 0.22]
        } else if (40..120).contains(&x) || x >= 200 {
            [0.7; 3]
        } else {
            [0.02; 3]
        }
    });
    let s = left_mask(LocalAdjustments { defringe: 100.0, ..Default::default() });
    let (plain, on) = (shot(&src, &DevelopSettings::default()), shot(&src, &s));
    let sat = |p: [u8; 4]| p[0].max(p[2]) as f32 - p[1] as f32;
    let at = |img: &Rgba8, x: usize| img.data[60 * W + x];
    assert!(sat(at(&plain, 40)) > 40.0, "a purple fringe to start with: {:?}", at(&plain, 40));
    assert!(sat(at(&on, 40)) < 0.5 * sat(at(&plain, 40)), "fringe in the mask: {:?} vs {:?}", at(&on, 40), at(&plain, 40));
    assert_eq!(at(&on, 200), at(&plain, 200), "outside the mask");
    let flat = |img: &Rgba8| sat(at(img, 70));
    assert!((flat(&on) - flat(&plain)).abs() <= 2.0, "flat purple kept: {} vs {}", flat(&on), flat(&plain));
}

/// Review of #5582 (round 9): an inverted mask with no components selects everything, so the render applies its
/// adjustment to every pixel (as a brush stroke on it assumes); an uninverted one selects nothing. Before, the render
/// skipped both.
#[test]
fn an_inverted_mask_with_no_components_applies_everywhere() {
    let src = Rgb32f::from_fn(W, H, |x, y| [0.05 + 0.3 * (x + y) as f32 / (W + H) as f32; 3]);
    let plain = shot(&src, &DevelopSettings::default());
    for invert in [false, true] {
        let mut s = DevelopSettings::default();
        let mut m = Mask { id: 1, adjust: LocalAdjustments { exposure: 1.0, ..Default::default() }, ..Default::default() };
        if invert {
            m.toggle_invert();
        }
        s.masks.push(m);
        let img = shot(&src, &s);
        let brighter = img.data.iter().zip(&plain.data).filter(|(a, b)| a[1] > b[1] + 10).count();
        let want = if invert { img.data.len() } else { 0 };
        assert_eq!(brighter, want, "invert {invert}: {brighter} of {} pixels brighter", img.data.len());
    }
}

/// Review of #5582 (round 10): an inverted mask with no components selects everything, so every slider on it renders
/// as on a mask covering the whole photo, including those that read a spatial plane (Clarity, Texture, Dehaze,
/// Shadows). Before, the render evaluated the mask but the planes those sliders read were sized without it: they
/// changed nothing until a paint stroke made the mask count, then applied everywhere at once.
#[test]
fn an_inverted_mask_with_no_components_renders_every_slider_as_a_full_cover() {
    let src = Rgb32f::from_fn(W, H, |x, y| {
        let edge = if x % 40 < 20 { 0.08 } else { 0.30 };
        [edge + 0.04 * noise(x, y, 1), edge + 0.04 * noise(x, y, 2), edge + 0.04 * noise(x, y, 3)]
    });
    let plain = shot(&src, &DevelopSettings::default());
    let everywhere = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 10.0, ry: 10.0, angle: 0.0, feather: 0.0, invert: false };
    let sliders: [(&str, fn(&mut LocalAdjustments)); 4] = [
        ("clarity", |a| a.clarity = 100.0),
        ("texture", |a| a.texture = 100.0),
        ("dehaze", |a| a.dehaze = 100.0),
        ("shadows", |a| a.shadows = 100.0),
    ];
    for (name, set) in sliders {
        let mut adjust = LocalAdjustments::default();
        set(&mut adjust);
        let with = |m: Mask| shot(&src, &DevelopSettings { masks: vec![Mask { id: 1, adjust, ..m }], ..Default::default() });
        let inverted = with(Mask { inverted_prefixes: [0].into(), ..Default::default() });
        let full = with(Mask {
            components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape: everywhere.clone() }],
            ..Default::default()
        });
        let mean =
            |a: &Rgba8, b: &Rgba8| a.data.iter().zip(&b.data).map(|(p, q)| (p[1] as f32 - q[1] as f32).abs()).sum::<f32>() / a.data.len() as f32;
        assert!(mean(&full, &plain) > 0.5, "{name}: the full cover changes the photo ({:.2})", mean(&full, &plain));
        assert_eq!(
            inverted.data,
            full.data,
            "{name}: inverted empty vs full cover differ by {:.2} (full vs none {:.2})",
            mean(&inverted, &full),
            mean(&full, &plain)
        );
    }
}

/// Review of #5582: an inverted mask with no components as earlier versions saved it (`invert` alone) was skipped by
/// the render, and opening such a file must not change the photo: its adjustment applies nowhere. A selection of the
/// whole frame with no shapes, as Invert Mask now makes it, is saved as a boundary at 0 and reads back as one: it
/// applies everywhere after a save and reload.
#[test]
fn a_saved_inverted_mask_with_no_components_renders_as_before() {
    let src = Rgb32f::from_fn(W, H, |x, y| [0.05 + 0.3 * (x + y) as f32 / (W + H) as f32; 3]);
    let plain = shot(&src, &DevelopSettings::default());
    let brighter = |s: &DevelopSettings| {
        let img = shot(&src, s);
        img.data.iter().zip(&plain.data).filter(|(a, b)| a[1] > b[1] + 10).count()
    };
    let saved =
        serde_json::json!({"masks": [{"id": 1, "name": "Mask 1", "visible": true, "invert": true, "components": [], "adjust": {"exposure": 1.0}}]});
    let legacy = DevelopSettings::from_untrusted_json(&saved).unwrap();
    assert!(legacy.masks[0].invert && legacy.masks[0].components.is_empty(), "{:?}", legacy.masks[0]);
    assert_eq!(brighter(&legacy), 0, "an old inverted mask with no components still changes nothing");
    let mut whole = DevelopSettings::default();
    let mut m = Mask { id: 1, adjust: LocalAdjustments { exposure: 1.0, ..Default::default() }, ..Default::default() };
    m.toggle_invert();
    whole.masks.push(m);
    let reloaded = DevelopSettings::from_untrusted_json(&whole.to_json()).unwrap();
    assert_eq!(reloaded.masks, whole.masks, "the whole-frame selection reads back as saved");
    assert_eq!(brighter(&reloaded), plain.data.len(), "and applies everywhere");
}
