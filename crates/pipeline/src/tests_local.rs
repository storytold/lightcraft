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

/// Largest per-channel difference between two renders over columns `x0..x1`.
fn max_diff(a: &Rgba8, b: &Rgba8, x0: usize, x1: usize) -> u8 {
    (0..H)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .flat_map(|(x, y)| (0..3).map(move |c| a.data[y * W + x][c].abs_diff(b.data[y * W + x][c])))
        .max()
        .unwrap_or(0)
}

#[test]
fn local_grain_adds_grain_only_inside_the_mask() {
    use lightcraft_develop::Process;
    let src = Rgb32f::from_fn(W, H, |_, _| [0.18; 3]);
    // the crystal grain (the default process) and the frozen value-noise grain
    for process in [Process::V7, Process::V6] {
        let mut s = left_mask(LocalAdjustments { grain: 100.0, ..Default::default() });
        s.process = process.version();
        let img = shot(&src, &s);
        let (inside, outside) = (spread(&img, 10, 90, luma), spread(&img, 150, 230, luma));
        assert!(inside > 1.0, "{process:?}: grain inside the mask: {inside}");
        let plain = spread(&shot(&src, &DevelopSettings::default()), 150, 230, luma);
        assert_eq!(outside, plain, "{process:?}: outside the mask nothing changes");
        assert!(inside > 3.0 * plain.max(0.1), "{process:?}: {inside} vs {plain}");
        // half the amount, half the strength (both models are linear in it)
        let mut half = left_mask(LocalAdjustments { grain: 50.0, ..Default::default() });
        half.process = process.version();
        let ratio = spread(&shot(&src, &half), 10, 90, luma) / inside;
        assert!((ratio - 0.5).abs() < 0.08, "{process:?}: grain 50 vs 100: {ratio}");
    }
}

#[test]
fn local_grain_zero_renders_as_before_and_adds_to_the_global_grain() {
    let src = Rgb32f::from_fn(W, H, |x, y| [0.18 * (1.0 + 0.1 * noise(x, y, 3)); 3]);
    let flat_src = Rgb32f::from_fn(W, H, |_, _| [0.18; 3]);
    for on in [false, true] {
        let global = |mut s: DevelopSettings| {
            s.grain.amount = if on { 40.0 } else { 0.0 };
            s
        };
        // a mask without grain leaves the global grain (on or off) byte-identical
        let plain = shot(&src, &global(DevelopSettings::default()));
        let masked = shot(&src, &global(left_mask(LocalAdjustments::default())));
        assert_eq!(plain.data, masked.data, "global grain {on}");
    }
    // with local grain: the global grain is unchanged outside the mask, stronger inside
    let mut flat = DevelopSettings::default();
    flat.grain.amount = 40.0;
    let mut s = left_mask(LocalAdjustments { grain: 60.0, ..Default::default() });
    s.grain.amount = 40.0;
    let (plain, local) = (shot(&src, &flat), shot(&src, &s));
    let (flat_plain, flat_local) = (shot(&flat_src, &flat), shot(&flat_src, &s));
    assert!(max_diff(&plain, &local, 150, 230) <= 1, "outside the mask the global grain stays");
    let (inside_plain, inside_local) = (spread(&flat_plain, 10, 90, luma), spread(&flat_local, 10, 90, luma));
    assert!(inside_local > 1.8 * inside_plain, "inside the mask the grain adds up: {inside_local} vs {inside_plain}");
    // the Effects eye does not switch a mask's own grain off
    let mut eye = left_mask(LocalAdjustments { grain: 100.0, ..Default::default() });
    eye.disabled_sections.push("effects".into());
    let flat = Rgb32f::from_fn(W, H, |_, _| [0.18; 3]);
    assert!(spread(&shot(&flat, &eye), 10, 90, luma) > 1.0);
}

#[test]
fn local_grain_over_the_whole_frame_matches_the_global_grain() {
    let src = Rgb32f::from_fn(W, H, |_, _| [0.18; 3]);
    let mut global = DevelopSettings::default();
    global.grain.amount = 40.0;
    let mut local = left_mask(LocalAdjustments { grain: 40.0, ..Default::default() });
    // the gradient starts past the right edge, so the mask is full everywhere
    local.masks[0].components[0].shape = MaskShape::Linear { start: Point::new(2.0, 0.5), end: Point::new(2.01, 0.5) };
    let (plain, global, local) = (shot(&src, &DevelopSettings::default()), shot(&src, &global), shot(&src, &local));
    assert!(max_diff(&plain, &global, 0, W) > 1, "the grain changes the photo");
    assert!(max_diff(&global, &local, 0, W) <= 1, "full-frame local grain matches the global grain");
}

#[test]
fn a_mask_section_with_its_eye_off_renders_neutral_and_comes_back() {
    let src = Rgb32f::from_fn(W, H, |_, _| [0.18; 3]);
    let plain = shot(&src, &DevelopSettings::default());
    let mut s = left_mask(LocalAdjustments { exposure: 1.0, ..Default::default() });
    let lit = shot(&src, &s);
    assert!(luma(lit.data[60 * W + 20]) > luma(plain.data[60 * W + 20]) + 10.0, "exposure +1 brightens the masked half");
    s.masks[0].set_section_enabled("tone", false);
    let off = shot(&src, &s);
    assert_eq!(off.data, plain.data, "tone off = exposure 0");
    s.masks[0].set_section_enabled("tone", true);
    assert_eq!(shot(&src, &s).data, lit.data, "eye back on restores it");
}

/// A Point Color sample of the colour a rendered pixel shows (OkLCh, as the picker takes it), moving its hue.
fn sample_of(px: [u8; 4], hue_shift: f64) -> lightcraft_develop::PointColor {
    use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020};
    use lightcraft_color::transfer::srgb_to_linear;
    let rgb = [px[0], px[1], px[2]].map(|v| srgb_to_linear(v as f32 / 255.0));
    let [l, c, h] = lab_to_lch(oklab_from_2020(lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020).apply_f32(rgb)));
    lightcraft_develop::PointColor { lum: l as f64, chroma: c as f64, hue: (h as f64).to_degrees(), hue_shift, range: 70.0, ..Default::default() }
}

/// An orange top half and a blue bottom half.
fn two_colours() -> Rgb32f {
    Rgb32f::from_fn(W, H, |_, y| if y < H / 2 { [0.30, 0.16, 0.05] } else { [0.04, 0.10, 0.40] })
}

#[test]
fn a_mask_point_color_moves_only_the_matching_colour_inside_the_mask() {
    let src = two_colours();
    let plain = shot(&src, &DevelopSettings::default());
    let (orange, blue) = (30 * W + 20, 90 * W + 20);
    let mut s = left_mask(LocalAdjustments::default());
    // no sample, or one that shifts nothing: byte-identical to a photo without the mask
    assert_eq!(shot(&src, &s).data, plain.data);
    s.masks[0].point_colors.push(sample_of(plain.data[orange], 0.0));
    assert_eq!(shot(&src, &s).data, plain.data, "a neutral sample renders as none");
    s.masks[0].point_colors[0] = sample_of(plain.data[orange], 80.0);
    let moved = shot(&src, &s);
    let d = |a: [u8; 4], b: [u8; 4]| (0..3).map(|k| a[k].abs_diff(b[k]) as u32).sum::<u32>();
    assert!(d(moved.data[orange], plain.data[orange]) > 30, "the sampled colour moves inside the mask");
    assert_eq!(moved.data[blue], plain.data[blue], "another colour inside the mask stays");
    assert_eq!(max_diff(&plain, &moved, 150, 230), 0, "outside the mask nothing changes");
    // a hidden mask applies nothing
    s.masks[0].visible = false;
    assert_eq!(shot(&src, &s).data, plain.data);
}

#[test]
fn a_mask_point_color_follows_the_mask_amount_and_its_eye() {
    let src = two_colours();
    let plain = shot(&src, &DevelopSettings::default());
    let at = 30 * W + 20;
    let mut s = left_mask(LocalAdjustments::default());
    // lightness is the cleanest to compare: it is linear in the sample's shift
    let mut sample = sample_of(plain.data[at], 0.0);
    sample.lum_shift = 100.0;
    s.masks[0].point_colors.push(sample);
    let (base, full) = (luma(plain.data[at]), luma(shot(&src, &s).data[at]));
    assert!(full > base + 15.0, "{full} vs {base}");
    s.masks[0].adjust.amount = 50.0;
    let half = luma(shot(&src, &s).data[at]);
    assert!(half > base + 0.3 * (full - base) && half < base + 0.7 * (full - base), "half the amount lands between: {half} ({base}..{full})");
    s.masks[0].adjust.amount = 200.0;
    assert!(luma(shot(&src, &s).data[at]) > full + 5.0, "an amount above 100 goes further");
    // the eye: off = as if none, on again restores it
    s.masks[0].adjust.amount = 100.0;
    let on = shot(&src, &s);
    s.masks[0].set_section_enabled("pointColor", false);
    assert_eq!(shot(&src, &s).data, plain.data);
    s.masks[0].set_section_enabled("pointColor", true);
    assert_eq!(shot(&src, &s).data, on.data);
}

/// A full-frame mask with `adjust` on process `p`.
fn whole_frame(p: lightcraft_develop::Process, adjust: LocalAdjustments) -> DevelopSettings {
    let mut s = left_mask(adjust);
    s.process = p.version();
    s.masks[0].components[0].shape = MaskShape::Linear { start: Point::new(1.5, 0.5), end: Point::new(1.6, 0.5) };
    s
}

/// The samples of the scene-linear float render at `w × h`.
fn linear_render(src: &Rgb32f, s: &DevelopSettings, (w, h): (usize, usize)) -> Vec<f32> {
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest { depth: crate::OutputDepth::F32Linear, ..RenderRequest::fit(w, h) };
    let Some(crate::DeepSamples::F32(v)) = render(src, &info, s, &req).deep.map(|d| d.samples) else { panic!("no float render") };
    v
}

/// The mean colour over columns `x0..x1` of a `w × h` [`linear_render`]'s samples.
fn column_mean(v: &[f32], (w, h): (usize, usize), x0: usize, x1: usize) -> [f64; 3] {
    let mut sum = [0.0f64; 3];
    for y in 0..h {
        for x in x0..x1 {
            for (c, s) in sum.iter_mut().enumerate() {
                *s += f64::from(v[(y * w + x) * 3 + c]);
            }
        }
    }
    sum.map(|s| s / ((x1 - x0) * h) as f64)
}

/// The scene-linear float render's mean colour over columns `x0..x1`.
fn linear_mean(src: &Rgb32f, s: &DevelopSettings, size: (usize, usize), x0: usize, x1: usize) -> [f64; 3] {
    column_mean(&linear_render(src, s, size), size, x0, x1)
}

/// How far the colour of `m` is from that of `base` (red and blue over green).
fn tint(m: [f64; 3], base: [f64; 3]) -> f64 {
    (m[0] / m[1] - base[0] / base[1]).abs() + (m[2] / m[1] - base[2] / base[1]).abs()
}

/// #2866: from process V37 local Moiré and positive local Noise keep the colour of noisy shadows. V31 averaged every
/// pixel's `rgb / Y` alike, and the darkest pixels, mostly noise over almost nothing, tinted the mask's shadows.
#[test]
fn local_moire_and_noise_keep_the_colour_of_noisy_shadows() {
    use lightcraft_develop::Process;
    // (wide enough for the weighting: below about 1 160 px uncropped its luminance blur is under a pixel, `local::chroma_plane`)
    let (w, h) = (1280, 160);
    // flat dark patches with shot and read noise, signed below black as a raw gives them
    for colour in [[1.0f32, 1.0, 1.0], [0.5, 0.9, 1.7]] {
        let src = Rgb32f::from_fn(w, h, |x, y| {
            std::array::from_fn(|c| {
                let v = 0.0025 * colour[c];
                v + (2e-4 * v + 4e-6f32).sqrt() * 1.7 * noise(x, y, 10 + c as u32)
            })
        });
        let plain = linear_mean(&src, &whole_frame(Process::V37, LocalAdjustments::default()), (w, h), 0, w);
        for adjust in [LocalAdjustments { moire: 100.0, ..Default::default() }, LocalAdjustments { noise: 100.0, ..Default::default() }] {
            let old = tint(linear_mean(&src, &whole_frame(Process::V31, adjust), (w, h), 0, w), plain);
            let new = tint(linear_mean(&src, &whole_frame(Process::V37, adjust), (w, h), 0, w), plain);
            assert!(new < 0.4 * old, "{colour:?}: V37 shifts the colour by {new}, V31 by {old}");
        }
    }
}

/// #2866: the weighting reaches no further across an edge than V31's blur: the dark side of a dark-to-bright edge
/// takes about as much of the bright side's colour (about a fifth more at worst, as measured), and so does the darker
/// side of an edge between saturated colours.
#[test]
fn local_moire_takes_no_more_colour_across_an_edge() {
    use lightcraft_develop::Process;
    let (w, h) = (1536, 64);
    for (dark, bright) in [([0.005; 3], [0.5, 0.05, 0.04]), ([0.03, 0.03, 0.5], [0.5, 0.5, 0.03])] {
        let src = Rgb32f::from_fn(w, h, |x, _| if x < w / 2 { dark } else { bright });
        let worst = |p: Process| {
            let plain = whole_frame(p, LocalAdjustments::default());
            let on = whole_frame(p, LocalAdjustments { moire: 100.0, ..Default::default() });
            let (plain, on) = (linear_render(&src, &plain, (w, h)), linear_render(&src, &on, (w, h)));
            (w / 2 - w / 30..w / 2).map(|x| tint(column_mean(&on, (w, h), x, x + 1), column_mean(&plain, (w, h), x, x + 1))).fold(0.0, f64::max)
        };
        let (old, new) = (worst(Process::V31), worst(Process::V37));
        assert!(old > 0.0 && new <= 1.3 * old, "{dark:?} | {bright:?}: V37 {new}, V31 {old}");
    }
}

/// #2866: process V37 changes only the colour local Moiré and Noise blur: a photo without them renders as on V31.
#[test]
fn a_photo_without_local_moire_or_noise_renders_as_on_v31() {
    use lightcraft_develop::Process;
    let src = Rgb32f::from_fn(W, H, |x, y| [0.02 + 0.3 * x as f32 / W as f32, 0.1 * (1.0 + 0.2 * noise(x, y, 3)), 0.05]);
    for adjust in
        [LocalAdjustments { exposure: 0.7, saturation: -30.0, ..Default::default() }, LocalAdjustments { noise: -50.0, ..Default::default() }]
    {
        let at = |p: Process| shot(&src, &whole_frame(p, adjust)).data;
        assert!(at(Process::V31) == at(Process::V37), "{adjust:?}");
    }
}

/// #2866: a fit-size render (the preview) and the full size (the export) of a noisy dark patch under local Moiré get the
/// same mean colour from process V37. On V31 the full size took the tint of its noisiest pixels and the fit size, whose
/// resampling had averaged them, did not.
#[test]
fn a_fit_render_and_the_full_size_of_noisy_shadows_get_the_same_colour() {
    use lightcraft_develop::Process;
    let (w, h) = (2400, 240);
    let colour = [0.5f32, 0.9, 1.7];
    let src = Rgb32f::from_fn(w, h, |x, y| {
        std::array::from_fn(|c| {
            let v = 0.0025 * colour[c];
            v + (2e-4 * v + 4e-6f32).sqrt() * 1.7 * noise(x, y, 20 + c as u32)
        })
    });
    let apart = |p: Process| {
        let s = whole_frame(p, LocalAdjustments { moire: 100.0, ..Default::default() });
        let (fit, full) = (linear_mean(&src, &s, (w / 3, h / 3), 0, w / 3), linear_mean(&src, &s, (w, h), 0, w));
        tint(fit, full)
    };
    let (old, new) = (apart(Process::V31), apart(Process::V37));
    assert!(new < 0.25 * old, "fit vs full size: V37 {new}, V31 {old}");
}

/// #2866: the largest long edge whose local Moiré luminance blur blurs nothing (`local::chroma_weighted`), found
/// from the planes the render asks for.
fn widest_unweighted_moire(h: usize) -> usize {
    use lightcraft_develop::Process;
    let s = whole_frame(Process::V37, LocalAdjustments { moire: 100.0, ..Default::default() });
    let weighted = |w: usize| {
        let sg = crate::local::plane_sigmas(&s, w as f64, w as f64, crate::Quality::Full, false).chroma.expect("a chroma plane");
        crate::local::chroma_weighted(&s, sg, w, h)
    };
    let w = (2..4000).find(|&w| weighted(w)).expect("weighted at some size") - 1;
    assert!((w + 1..w + 200).all(weighted), "weighted from {} on", w + 1);

    w
}

/// #2866: where process V37's luminance blur blurs nothing (an uncropped render under about 1 160 px), local Moiré renders as on
/// V31, black pixels included: with each pixel's weight 1 but a black pixel's 0, the grey between black columns took
/// the full colour of grey where V31 averaged it with black's none. Just above, the weighting is on.
#[test]
fn local_moire_renders_as_v31_where_its_luminance_blur_blurs_nothing() {
    use lightcraft_develop::Process;
    let h = 32;
    let edge = widest_unweighted_moire(h);
    let render_at = |p: Process, w: usize| {
        let src = Rgb32f::from_fn(w, h, |x, _| if x % 2 == 0 { [0.0; 3] } else { [0.1; 3] });
        let s = whole_frame(p, LocalAdjustments { moire: 100.0, ..Default::default() });
        let info = SourceInfo { raw: true, ..Default::default() };
        let req = RenderRequest { depth: crate::OutputDepth::F32Linear, ..RenderRequest::fit(w, h) };
        match render(&src, &info, &s, &req).deep.map(|d| d.samples) {
            Some(crate::DeepSamples::F32(v)) => v,
            _ => panic!("no float render"),
        }
    };
    assert!(render_at(Process::V31, edge) == render_at(Process::V37, edge), "{edge} px: V37 differs from V31");
    assert!(render_at(Process::V31, edge + 1) != render_at(Process::V37, edge + 1), "{} px: V37 renders as V31", edge + 1);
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
