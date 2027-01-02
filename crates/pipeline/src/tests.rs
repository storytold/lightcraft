use lightcraft_develop::{DevelopSettings, Process, controls};
use lightcraft_raster::Rgb32f;

use crate::{RenderRequest, SourceInfo, render};

fn mean_luma(img: &lightcraft_raster::Rgba8) -> f32 {
    img.data.iter().map(|p| 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32).sum::<f32>() / img.len() as f32
}

fn scene() -> Rgb32f {
    lightcraft_scenes::demo_library()[0].render(240, 160)
}

#[test]
fn default_render_is_sane() {
    let r = render(&scene(), &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(240, 240));
    assert_eq!((r.image.width, r.image.height), (240, 160));
    let m = mean_luma(&r.image);
    assert!((40.0..220.0).contains(&m), "{m}");
    assert!(r.histogram.total > 0);
}

#[test]
fn grey_ramp_stays_neutral() {
    let src = Rgb32f::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
    let r = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(64, 8));
    for p in &r.image.data {
        assert!((p[0] as i32 - p[1] as i32).abs() <= 1 && (p[1] as i32 - p[2] as i32).abs() <= 1, "{p:?}");
    }
}

#[test]
fn every_slider_changes_or_keeps_output_without_panicking() {
    let src = scene();
    let base = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(96, 96)).image;
    for c in controls::CONTROLS {
        for v in [c.min, c.max] {
            let mut s = DevelopSettings::default();
            controls::set(&mut s, c.id, v);
            let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(96, 96));
            assert!(r.image.width > 0, "{}", c.id);
            let _ = &base;
        }
    }
}

#[test]
fn exposure_is_monotone() {
    let src = scene();
    let mut prev = -1.0;
    for ev in [-3.0, -1.5, 0.0, 1.0, 2.5] {
        let mut s = DevelopSettings::default();
        s.light.exposure = ev;
        let m = mean_luma(&render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(96, 96)).image);
        assert!(m > prev, "{ev}: {m} <= {prev}");
        prev = m;
    }
}

#[test]
fn directional_sliders() {
    let src = scene();
    let at = |id: &str, v: f64| {
        let mut s = DevelopSettings::default();
        controls::set(&mut s, id, v);
        mean_luma(&render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(96, 96)).image)
    };
    let base = at("light.exposure", 0.0);
    assert!(at("light.shadows", 100.0) > base);
    assert!(at("light.highlights", -100.0) < base);
    assert!(at("light.whites", 100.0) > base);
    assert!(at("light.blacks", -100.0) < base);
    assert!(at("vignette.amount", -100.0) < base);
    assert!(at("vignette.amount", 100.0) > base);
    assert!(at("effects.dehaze", -100.0) != base);
}

/// Dehaze crushed dark regions next to bright ones to black: the dark channel is a blur, not a
/// patch minimum, so near the boundary it credited the dark pixels with the bright side's veil and
/// the subtraction went past zero (#2504). The veil credited to a pixel is now bounded by its own
/// minimum channel, so a uniform dark region renders uniformly under dehaze.
#[test]
fn dehaze_does_not_crush_dark_regions_next_to_bright_ones() {
    // a dark field against a bright hazy sky; the blur bleeds the sky's dark channel ~10 px into
    // the field, which is where the blotches formed
    let src = Rgb32f::from_fn(240, 160, |x, _| if x < 120 { [0.02, 0.03, 0.012] } else { [0.45, 0.5, 0.55] });
    let mut s = DevelopSettings::default();
    s.effects.dehaze = 80.0;
    let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(240, 160)).image;
    for ch in 0..3 {
        let mut v: Vec<u8> = Vec::with_capacity(160 * 100);
        for y in 0..160 {
            for x in 0..100 {
                v.push(r.get(x, y)[ch]);
            }
        }
        v.sort_unstable();
        let mid = v[v.len() / 2] as i32;
        // a field rendered all black would pass the comparison below vacuously
        assert!(mid > 2, "the dark field itself is crushed in ch {ch}: level {mid}");
        for y in 0..160 {
            for x in 0..120 {
                let p = r.get(x, y)[ch] as i32;
                assert!(p >= mid - 2, "crushed at {x},{y} ch {ch}: {p} vs field level {mid}");
            }
        }
    }
}

/// An export's sharp downscale (#2970) keeps more of the fine detail a smaller output can hold
/// than a preview's smooth one, and changes nothing when the output is the source's own size.
#[test]
fn sharp_downscale_keeps_detail() {
    use crate::Downscale;
    // fine stripes: a period of 5 source pixels, 3 output pixels at 600 → 360
    let src = Rgb32f::from_fn(600, 400, |x, _| [0.18 * (1.0 + 0.8 * (x as f32 * std::f32::consts::TAU / 5.0).sin()); 3]);
    let swing = |down: Downscale, edge: usize| {
        let r =
            render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest { downscale: down, ..RenderRequest::fit(edge, edge) });
        let row: Vec<f32> = (40..r.image.width - 40).map(|x| r.image.data[(r.image.height / 2) * r.image.width + x][1] as f32).collect();
        let m = row.iter().sum::<f32>() / row.len() as f32;
        (row.iter().map(|v| (v - m).abs()).sum::<f32>() / row.len() as f32, r.image)
    };
    let ((smooth, _), (sharp, _)) = (swing(Downscale::Smooth, 360), swing(Downscale::Sharp, 360));
    assert!(sharp > smooth * 1.25, "sharp {sharp} vs smooth {smooth}");
    let ((_, a), (_, b)) = (swing(Downscale::Smooth, 600), swing(Downscale::Sharp, 600));
    assert_eq!((b.width, b.height), (600, 400));
    assert_eq!(a.data, b.data, "no resize, no difference");
}

#[test]
fn resolution_independence_of_local_contrast() {
    // Clarity at two preview sizes should give similar results after downscaling.
    let src = lightcraft_scenes::demo_library()[3].render(480, 320);
    let mut s = DevelopSettings::default();
    s.effects.clarity = 80.0;
    s.light.shadows = 60.0;
    let small = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(120, 120)).image;
    let big = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(480, 480)).image;
    let bl = big.to_linear();
    let down = lightcraft_raster::resample::resize(&bl, small.width, small.height, lightcraft_raster::resample::Filter::Box).to_srgb8();
    let err: f32 = small.data.iter().zip(&down.data).map(|(a, b)| (a[1] as f32 - b[1] as f32).abs()).sum::<f32>() / small.len() as f32;
    assert!(err < 9.0, "mean abs error {err}");
}

#[test]
fn crop_and_straighten_output_size() {
    let mut s = DevelopSettings::default();
    s.crop.geometry = lightcraft_geom::crop_fit_angle(240.0, 160.0, 8.0, Some(1.0));
    let r = render(&scene(), &SourceInfo::default(), &s, &RenderRequest::fit(200, 200));
    assert_eq!((r.image.width, r.image.height), (200, 200));
}

#[test]
fn mask_brightens_only_inside() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    let src = Rgb32f::filled(100, 100, [0.1, 0.1, 0.1]);
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 10.0, invert: false },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 2.0, ..Default::default() },
        ..Default::default()
    });
    let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(100, 100)).image;
    assert!(r.get(50, 50)[0] > r.get(5, 5)[0] + 40);
}

/// A radial mask around the centre that only lays a colour over the photo.
fn colour_overlay(rx: f64, feather: f64, color_hue: f64, color_sat: f64) -> lightcraft_develop::Mask {
    use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    let center = lightcraft_geom::Point::new(0.5, 0.5);
    Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center, rx, ry: rx, angle: 0.0, feather, invert: false },
        }],
        adjust: LocalAdjustments { color_hue, color_sat, ..Default::default() },
        ..Default::default()
    }
}

// Given a colour overlay on the whole photo and a second mask with another colour in its middle,
// the first mask's colour stays where the second one only begins: overlapping colour overlays add
// up instead of the last mask replacing the others, which cut the first colour off along the
// second mask's outline (issue #4522)
#[test]
fn overlapping_colour_overlays_add_up() {
    let src = Rgb32f::filled(100, 100, [0.1, 0.1, 0.1]);
    // blue everywhere, then red fading out from the centre to a radius of 0.2
    let masks = vec![colour_overlay(5.0, 0.0, 210.0, 90.0), colour_overlay(0.2, 100.0, 9.0, 90.0)];
    let mut s = DevelopSettings { process: Process::V48.version(), masks, ..Default::default() };
    let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(100, 100)).image;
    let blue = |x, y| r.get(x, y)[2] as i32 - r.get(x, y)[0] as i32;
    let (outside, rim, centre) = (blue(5, 50), blue(68, 50), blue(50, 50));
    assert!(outside > 10, "the first overlay tints the photo blue: {outside}");
    assert!(rim * 2 > outside, "just inside the second mask's rim the blue remains: {rim} of {outside}");
    assert!(centre < rim, "the second overlay pulls its centre towards red: {centre} against {rim}");

    s.process = Process::V41.version();
    let legacy = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(100, 100)).image;
    s.masks.remove(0);
    let last_only = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(100, 100)).image;
    assert_eq!(legacy.get(68, 50), last_only.get(68, 50), "saved edits use only the last overlay where both masks reach");
}

// Given the same full-strength colour overlay on the whole photo four times, the photo is no more
// coloured than with it once: the sum of overlays that agree is capped at what one mask can do
// (review of #5645)
#[test]
fn stacked_colour_overlays_stay_within_one_masks_strength() {
    let src = Rgb32f::filled(100, 100, [0.1, 0.1, 0.1]);
    let blue_with = |count: usize, saturation| {
        let s = DevelopSettings {
            process: Process::V48.version(),
            masks: vec![colour_overlay(5.0, 0.0, 210.0, saturation); count],
            ..Default::default()
        };
        let px = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(100, 100)).image.get(50, 50);
        px[2] as i32 - px[0] as i32
    };
    for saturation in [50.0, 100.0] {
        let (once, four_times) = (blue_with(1, saturation), blue_with(4, saturation));
        assert!(once > 10, "one overlay tints the photo blue: {once}");
        assert!((four_times - once).abs() <= 1, "four agreeing overlays at {saturation} tint like one: {four_times} against {once}");
    }
}

// Given one colour overlay at Amount 200, it tints the photo more than at Amount 100, and as much as
// on V41, which has no cap: the cap on stacked overlays leaves a single mask's own shift alone
// (review of #5645)
#[test]
fn a_single_colour_overlay_keeps_its_amount_above_100() {
    let src = Rgb32f::filled(100, 100, [0.1, 0.1, 0.1]);
    let render_at = |process: Process, amount: f64| {
        let mut mask = colour_overlay(5.0, 0.0, 210.0, 100.0);
        mask.adjust.amount = amount;
        let s = DevelopSettings { process: process.version(), masks: vec![mask], ..Default::default() };
        render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(100, 100)).image.get(50, 50)
    };
    let blue = |px: [u8; 4]| px[2] as i32 - px[0] as i32;
    let (full, double) = (render_at(Process::V48, 100.0), render_at(Process::V48, 200.0));
    assert!(blue(double) > blue(full) + 5, "Amount 200 tints more than Amount 100: {double:?} against {full:?}");
    assert_eq!(double, render_at(Process::V41, 200.0), "a single overlay keeps its whole shift");
}

#[test]
#[ignore]
fn perf_report() {
    let src = lightcraft_scenes::demo_library()[0].render(3000, 2000);
    let mut s = DevelopSettings::default();
    s.light.shadows = 40.0;
    s.effects.clarity = 20.0;
    s.effects.dehaze = 10.0;
    s.color.vibrance = 20.0;
    let t = std::time::Instant::now();
    let n = 5;
    for _ in 0..n {
        let _ = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(2560, 1440));
    }
    eprintln!("render 2160x1440 from 6 MP: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
}

#[test]
fn unedited_rendered_source_is_passthrough() {
    // An sRGB ramp decoded to linear Rec.2020 must render back to the same 8-bit values, white
    // included (issue #1945: neutral 255, 254 and 253 came back one level darker).
    let src8 = lightcraft_raster::Rgba8::from_fn(256, 4, |x, y| [x as u8, (x as u8).wrapping_add(y as u8 * 40), 255 - x as u8, 255]);
    let m = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020);
    let src = src8.to_linear().map(|c| m.apply_f32(c));
    let r = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(256, 4)).image;
    let mut worst = 0i32;
    for (a, b) in src8.data.iter().zip(&r.data) {
        for c in 0..3 {
            worst = worst.max((a[c] as i32 - b[c] as i32).abs());
        }
    }
    assert_eq!(worst, 0, "max error {worst}");
}

#[test]
fn unedited_neutral_near_whites_are_passthrough() {
    // Issue #1945: neutral 255, 254 and 253 rendered one level darker (the display tone map's
    // shoulder ran at neutral settings), so a white background never exported as 255.
    let vals = [255u8, 254, 253, 252, 250, 240, 200, 128, 0];
    let src8 = lightcraft_raster::Rgba8::from_fn(vals.len(), 1, |x, _| {
        let v = vals[x];
        [v, v, v, 255]
    });
    let m = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020);
    let src = src8.to_linear().map(|c| m.apply_f32(c));
    let r = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(vals.len(), 1)).image;
    let got: Vec<[u8; 3]> = r.data.iter().map(|p| [p[0], p[1], p[2]]).collect();
    let want: Vec<[u8; 3]> = vals.iter().map(|&v| [v, v, v]).collect();
    assert_eq!(got, want);
}

fn typical_edits() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.light.exposure = 0.4;
    s.light.highlights = -40.0;
    s.light.shadows = 30.0;
    s.effects.clarity = 15.0;
    s.effects.texture = 10.0;
    s.effects.dehaze = 12.0;
    s.detail.nr_luminance = 30.0;
    s.detail.nr_color = 25.0;
    s.detail.sharpen_amount = 40.0;
    s
}

fn max_diff(a: &lightcraft_raster::Rgba8, b: &lightcraft_raster::Rgba8) -> i32 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    a.data.iter().zip(&b.data).map(|(p, q)| (0..3).map(|c| (p[c] as i32 - q[c] as i32).abs()).max().unwrap_or(0)).max().unwrap_or(0)
}

/// Defringe runs in the cached linear stage: switching the Optics section off or on shows at once.
#[test]
fn switching_the_optics_section_is_not_served_from_the_stage_cache() {
    use crate::{StageCache, render_cached};
    // white | black edge with a purple fringe on it
    let src = std::sync::Arc::new(Rgb32f::from_fn(80, 40, |x, _| match x {
        0..40 => [0.9; 3],
        40..42 => [0.25, 0.05, 0.45],
        _ => [0.02; 3],
    }));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(80, 40);
    let mut on = DevelopSettings::default();
    on.optics.defringe_purple_amount = 10.0;
    let mut off = on.clone();
    off.set_section_enabled("optics", false);
    let fresh = |s: &DevelopSettings| render(&src, &info, s, &req).image;
    assert!(fresh(&on) != fresh(&off), "the picture has a fringe to remove");
    for (first, then) in [(&on, &off), (&off, &on)] {
        let cache = StageCache::default();
        render_cached(&src, &info, first, &req, &cache);
        assert!(render_cached(&src, &info, then, &req, &cache).image == fresh(then));
    }
}

#[test]
fn stage_cache_matches_uncached_render_through_a_slider_session() {
    use crate::{Quality, StageCache, render_cached};
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let full = RenderRequest::fit(200, 200);
    let draft = RenderRequest { quality: Quality::Draft, ..RenderRequest::fit(120, 120) };
    let mut s = typical_edits();
    // every kind of edit: tone, exposure, spatial amounts, NR, WB, crop, colour — at two sizes
    let steps: Vec<Box<dyn Fn(&mut DevelopSettings)>> = vec![
        Box::new(|s| s.light.contrast = 20.0),
        Box::new(|s| s.light.exposure = -0.7),
        Box::new(|s| s.light.highlights = -80.0),
        Box::new(|s| s.effects.clarity = -30.0),
        Box::new(|s| s.effects.dehaze = 0.0),
        Box::new(|s| s.effects.dehaze = 25.0),
        Box::new(|s| s.detail.nr_luminance = 60.0),
        Box::new(|s| {
            s.wb.mode = lightcraft_develop::WbMode::Custom;
            s.wb.temp = 4000.0;
        }),
        Box::new(|s| s.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.1, 0.9, 0.8)),
        Box::new(|s| s.color.saturation = 30.0),
        // optics and geometry (merged after the stage cache): defringe lives in the cached linear stage
        Box::new(|s| s.optics.defringe_purple_amount = 10.0),
        Box::new(|s| s.optics.distortion = 30.0),
        Box::new(|s| s.optics.remove_ca = true),
        Box::new(|s| s.geometry.vertical = 20.0),
    ];
    for (i, step) in steps.iter().enumerate() {
        step(&mut s);
        for req in [&full, &draft] {
            let a = render_cached(&src, &info, &s, req, &cache).image;
            let b = render(&src, &info, &s, req).image;
            if req.quality == Quality::Draft && i == 6 {
                // a draft while noise reduction changes keeps the wide planes of the image before it
                let d = max_diff(&a, &b);
                assert!(d <= 3, "step {i} draft: {d}");
            } else {
                assert_eq!(a, b, "step {i} {:?}", req.quality);
            }
        }
    }
    assert_eq!(cache.len(), 2);
    // both sizes' sampled + linear images at least (12 bytes per pixel each), nothing after clear()
    let b = cache.bytes();
    assert!(b >= 2 * 12 * (200 * 133 + 120 * 80), "{b}");
    cache.clear();
    assert_eq!(cache.bytes(), 0);
    // a different source buffer never hits another source's entries
    let other = Arc::new(Rgb32f::filled(src.width, src.height, [0.3, 0.3, 0.3]));
    assert_eq!(render_cached(&other, &info, &s, &full, &cache).image, render(&other, &info, &s, &full).image);
}

#[test]
fn stage_cache_does_not_keep_its_source_alive() {
    use crate::{StageCache, render_cached};
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(200, 200);
    render_cached(&src, &info, &typical_edits(), &req, &cache);
    assert_eq!(cache.len(), 1);
    let weak = Arc::downgrade(&src);
    drop(src);
    assert!(weak.upgrade().is_none(), "the stage cache kept an evicted source alive");
    assert!(cache.is_empty(), "the dead source's stages waited for the next put");
    // a new photo is cached on its own
    let other = Arc::new(Rgb32f::filled(64, 48, [0.3, 0.3, 0.3]));
    render_cached(&other, &info, &typical_edits(), &req, &cache);
    assert_eq!(cache.len(), 1);
}

/// The mask alphas a stage cache keeps don't keep the photo's segmentation mattes alive: those
/// belong to the media cache, which counts their bytes and frees them when it evicts the photo.
#[test]
fn stage_cache_does_not_keep_the_mattes_alive() {
    use crate::masks::{MatteKind, Mattes};
    use crate::{StageCache, render_cached};
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
    use std::sync::Arc;
    let src = Arc::new(scene());
    let mut mattes = Mattes::default();
    mattes.push(MatteKind::Sky, lightcraft_raster::Image::filled(src.width, src.height, 255u8));
    let mattes = Arc::new(mattes);
    let info = SourceInfo { raw: true, mattes: Some(mattes.clone()), ..Default::default() };
    let mut s = typical_edits();
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Sky }],
        ..Default::default()
    });
    let cache = StageCache::default();
    render_cached(&src, &info, &s, &RenderRequest::fit(200, 200), &cache);
    assert!(cache.bytes() > 0);
    let weak = Arc::downgrade(&mattes);
    drop((info, mattes));
    assert!(weak.upgrade().is_none(), "the stage cache kept a photo's mattes alive");
    assert_eq!(cache.len(), 1, "the photo's stages went with its mattes");
}

#[test]
fn a_kept_source_keeps_its_stages_between_renders() {
    use crate::{StageCache, render_cached};
    use std::sync::Arc;
    let derived = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    cache.keep_source(Some(derived.clone()));
    let req = RenderRequest::fit(200, 200);
    render_cached(&derived, &info, &typical_edits(), &req, &cache);
    let weak = Arc::downgrade(&derived);
    drop(derived);
    assert!(weak.upgrade().is_some(), "the view let go of the source it was asked to keep");
    assert_eq!(cache.len(), 1, "the kept source's stages went, so the next render would miss them");
    cache.keep_source(None);
    assert!(cache.is_empty(), "the stages outlived their source");
    assert!(weak.upgrade().is_none(), "the source outlived the view's hold on it");
}

#[test]
fn drafts_keep_wide_planes_across_a_noise_reduction_change_and_full_renders_do_not() {
    use crate::{Quality, StageCache, render_cached};
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let draft = RenderRequest { quality: Quality::Draft, ..RenderRequest::fit(160, 160) };
    let full = RenderRequest { quality: Quality::Full, ..draft };
    let mut s = typical_edits();
    s.effects.clarity = 60.0;
    s.detail.sharpen_amount = 80.0;
    render_cached(&src, &info, &s, &draft, &cache);
    let clarity_plane = |c: &StageCache| c.entries.lock().unwrap().first().and_then(|e| e.planes.clarity.clone()).unwrap().1;
    let sharpen_plane = |c: &StageCache| c.entries.lock().unwrap().first().and_then(|e| e.planes.sharpen.clone()).unwrap().1;
    let first = clarity_plane(&cache);
    let first_sharpen = sharpen_plane(&cache);
    s.detail.nr_luminance = 50.0;
    render_cached(&src, &info, &s, &draft, &cache);
    assert!(Arc::ptr_eq(&first, &clarity_plane(&cache)), "a draft redid the clarity plane for a noise-reduction change");
    assert!(!Arc::ptr_eq(&first_sharpen, &sharpen_plane(&cache)), "a draft reused the old sharpening plane after noise reduction changed");
    for v in [10.0, 45.0, 80.0] {
        s.detail.nr_luminance = v;
        s.detail.nr_color = v / 2.0;
        let a = render_cached(&src, &info, &s, &draft, &cache).image;
        let d = max_diff(&a, &render(&src, &info, &s, &draft).image);
        // close to the exact draft (a few levels at edges, where clarity is strong)
        assert!(d <= 8, "nr {v}: {d}");
        // a full-quality render after the drafts is exact (it never takes the stand-in planes)
        assert_eq!(render_cached(&src, &info, &s, &full, &cache).image, render(&src, &info, &s, &full).image, "nr {v}");
    }
}

/// [`typical_edits`] plus masks of every kind the alpha cache must tell apart: ones that read
/// only the frame (gradients, a brush), the image (Auto Mask, Subject, Refine Edges) or the image
/// and the exposure (luminance and colour range, Sky).
fn masked_edits() -> DevelopSettings {
    use lightcraft_develop::{BrushStroke, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    let comp = |op: MaskOp, shape: MaskShape| MaskComponent { name: None, op, invert: false, shape };
    let mask = |id: u32, components: Vec<MaskComponent>, refine: f64| Mask {
        id,
        components,
        adjust: LocalAdjustments { exposure: 0.4 * (id as f64 - 3.0), clarity: 20.0, noise: 30.0, ..Default::default() },
        refine,
        ..Default::default()
    };
    let stroke = |y: f64, auto_mask: bool| BrushStroke {
        points: (0..12).map(|k| Point::new(0.1 + k as f64 * 0.06, y)).collect(),
        size: 0.05,
        auto_mask,
        ..Default::default()
    };
    let mut s = typical_edits();
    s.masks = vec![
        mask(
            1,
            vec![
                comp(MaskOp::Add, MaskShape::Radial { center: Point::new(0.4, 0.5), rx: 0.3, ry: 0.2, angle: 10.0, feather: 50.0, invert: false }),
                comp(MaskOp::Subtract, MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(0.0, 0.4) }),
            ],
            0.0,
        ),
        mask(2, vec![comp(MaskOp::Add, MaskShape::Linear { start: Point::new(0.5, 1.0), end: Point::new(0.5, 0.3) })], 60.0),
        mask(3, vec![comp(MaskOp::Add, MaskShape::LuminanceRange { lo: 0.3, hi: 0.7, lo_feather: 0.1, hi_feather: 0.1 })], 0.0),
        mask(4, vec![comp(MaskOp::Add, MaskShape::ColorRange { samples: vec![[0.6, -0.05, -0.08]], refine: 50.0 })], 0.0),
        mask(5, vec![comp(MaskOp::Add, MaskShape::Brush { strokes: vec![stroke(0.3, false), stroke(0.7, true)] })], 0.0),
        mask(6, vec![comp(MaskOp::Add, MaskShape::Sky), comp(MaskOp::Intersect, MaskShape::Background)], 0.0),
    ];
    s
}

/// A cached render with masks is the same image as an uncached one through any edit, global or
/// to a mask, at either size.
#[test]
fn stage_cache_with_masks_matches_uncached_render_through_a_slider_session() {
    use crate::{Quality, StageCache, render_cached};
    use lightcraft_develop::{BrushStroke, MaskShape};
    use lightcraft_geom::Point;
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let full = RenderRequest::fit(200, 200);
    let draft = RenderRequest { quality: Quality::Draft, ..RenderRequest::fit(120, 120) };
    let mut s = masked_edits();
    let steps: Vec<Box<dyn Fn(&mut DevelopSettings)>> = vec![
        Box::new(|_| {}),
        Box::new(|s| s.light.exposure = -0.6),
        Box::new(|s| s.light.contrast = 30.0),
        Box::new(|s| s.masks[0].adjust.exposure = 1.2),
        Box::new(|s| s.masks[0].mixer.orange.sat = -60.0),
        Box::new(|s| s.masks[1].refine = 30.0),
        Box::new(|s| s.masks[2].components[0].shape = MaskShape::LuminanceRange { lo: 0.2, hi: 0.6, lo_feather: 0.1, hi_feather: 0.2 }),
        Box::new(|s| s.masks[3].adjust.amount = 40.0),
        Box::new(|s| s.masks[4].invert = true),
        Box::new(|s| {
            if let MaskShape::Brush { strokes } = &mut s.masks[4].components[0].shape {
                strokes.push(BrushStroke { points: vec![Point::new(0.5, 0.5), Point::new(0.6, 0.55)], erase: true, ..Default::default() });
            }
        }),
        Box::new(|s| s.masks[5].visible = false),
        Box::new(|s| s.masks.swap(0, 1)),
        Box::new(|s| {
            s.wb.mode = lightcraft_develop::WbMode::Custom;
            s.wb.temp = 4200.0;
        }),
        Box::new(|s| s.effects.clarity = -20.0),
        Box::new(|s| s.masks[5].visible = true),
        Box::new(|s| s.crop.geometry.rect = lightcraft_geom::Rect::new(0.05, 0.1, 0.9, 0.85)),
        // a perspective warp, then an old mask (on the corrected frame) with the same coordinates
        Box::new(|s| s.geometry.vertical = 25.0),
        Box::new(|s| s.masks[0].on_photo = false),
        Box::new(|s| s.light.exposure = 0.9),
        // (last: a draft then keeps the wide planes of the image before noise reduction)
        Box::new(|s| s.detail.nr_luminance = 40.0),
    ];
    let nr_step = steps.len() - 1;
    for (i, step) in steps.iter().enumerate() {
        step(&mut s);
        for req in [&full, &draft] {
            let a = render_cached(&src, &info, &s, req, &cache).image;
            let b = render(&src, &info, &s, req).image;
            if i != nr_step || req.quality != Quality::Draft {
                assert_eq!(a, b, "step {i} {:?}", req.quality);
            }
            // and the alphas held are those a cold cache evaluates
            let fresh = StageCache::default();
            render_cached(&src, &info, &s, req, &fresh);
            let (warm, cold) = (cached_alphas(&cache), cached_alphas(&fresh));
            assert_eq!(warm.len(), cold.len(), "step {i} {:?}", req.quality);
            for (k, (a, b)) in warm.iter().zip(&cold).enumerate() {
                assert!(**a == **b, "step {i} {:?}: mask {k} is stale", req.quality);
            }
        }
    }
}

/// The alphas held by the stage cache's most recent entry, in mask order.
fn cached_alphas(cache: &crate::StageCache) -> Vec<std::sync::Arc<lightcraft_raster::Plane>> {
    cache.entries.lock().unwrap().last().unwrap().masks.planes().cloned().collect()
}

#[test]
fn mask_alphas_are_reused_until_what_they_read_changes() {
    use crate::{StageCache, render_cached};
    use lightcraft_develop::MaskShape;
    use lightcraft_geom::Point;
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(200, 200);
    // radial − linear (reads the frame only), linear with Refine Edges (the image), luminance
    // range (the image and the exposure)
    let mut s = masked_edits();
    s.masks.truncate(3);
    render_cached(&src, &info, &s, &req, &cache);
    let step = |s: &DevelopSettings| -> Vec<bool> {
        let before = cached_alphas(&cache);
        render_cached(&src, &info, s, &req, &cache);
        let after = cached_alphas(&cache);
        assert_eq!(after.len(), before.len());
        before.iter().zip(&after).map(|(a, b)| Arc::ptr_eq(a, b)).collect()
    };
    // exposure: only the range mask reads it
    s.light.exposure += 0.5;
    assert_eq!(step(&s), [true, true, false]);
    // a mask's own sliders (except Amount) and global sliders no mask reads
    s.masks[0].adjust.exposure = -1.0;
    s.masks[2].adjust.clarity = 50.0;
    s.effects.clarity = 40.0;
    s.light.highlights = 10.0;
    assert_eq!(step(&s), [true, true, true]);
    s.masks[0].mixer.orange.sat = -60.0;
    assert_eq!(step(&s), [true, true, true], "a mixer edit reuses the alpha planes");
    // Amount scales the alpha
    s.masks[1].adjust.amount = 50.0;
    assert_eq!(step(&s), [true, false, true]);
    // the image changes (white balance): the masks that read it
    s.wb.mode = lightcraft_develop::WbMode::Custom;
    s.wb.temp = 4000.0;
    assert_eq!(step(&s), [true, false, false]);
    // a shape moves: that mask only
    s.masks[0].components[0].shape = MaskShape::Radial { center: Point::new(0.6, 0.5), rx: 0.3, ry: 0.2, angle: 10.0, feather: 50.0, invert: false };
    assert_eq!(step(&s), [false, true, true]);
    // the frame changes (a flip: same size): all of them
    s.crop.flip_h = true;
    assert_eq!(step(&s), [false, false, false]);
    // under a perspective warp, the frame a mask's coordinates are on (#3550): that mask only
    s.geometry.vertical = 25.0;
    assert_eq!(step(&s), [false, false, false]);
    s.masks[1].on_photo = false;
    assert_eq!(step(&s), [true, false, true]);
    // a hidden mask's alpha is let go: only the visible masks' are held
    s.masks[2].visible = false;
    render_cached(&src, &info, &s, &req, &cache);
    assert_eq!(cached_alphas(&cache).len(), 2);
}

/// The memory a stage cache reports covers every buffer it holds, the mask alphas and the blurred
/// chromaticity (local Noise / Moiré) included.
#[test]
fn stage_cache_bytes_count_mask_alphas_and_the_chroma_plane() {
    use crate::{StageCache, render_cached};
    use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let mut s = DevelopSettings::default();
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.3, ry: 0.3, angle: 0.0, feather: 50.0, invert: false };
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
        adjust: LocalAdjustments { noise: 40.0, ..Default::default() },
        ..Default::default()
    });
    let img = render_cached(&src, &info, &s, &RenderRequest::fit(200, 200), &cache).image;
    let n = img.width * img.height;
    // the sampled and linear images (12 B/px each), log luminance and the texture band that local
    // Noise reads (4 B/px each), the blurred chromaticity (12 B/px) and the mask's alpha (4 B/px)
    assert_eq!(cache.bytes(), (12 + 12 + 4 + 4 + 12 + 4) * n);
}

#[test]
fn exposure_after_spatial_filters_equals_exposing_the_source() {
    // The pipeline filters the image before exposure and applies exposure per pixel; filters on
    // log luminance are shift-equivariant, so this must equal scaling the source.
    let src = scene();
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut s = typical_edits();
    s.light.exposure = 1.3;
    let a = render(&src, &info, &s, &RenderRequest::fit(200, 200)).image;
    let g = 2f32.powf(1.3);
    let scaled = src.map(|c| c.map(|v| v * g));
    s.light.exposure = 0.0;
    let b = render(&scaled, &info, &s, &RenderRequest::fit(200, 200)).image;
    let d = max_diff(&a, &b);
    assert!(d <= 2, "max difference {d}");
}

#[test]
fn color_range_sampling_respects_disabled_sections() {
    use crate::{MaskView, Overlay, color_range_sample};
    let src = Rgb32f::from_fn(32, 24, |_, _| [0.15, 0.25, 0.08]);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(32, 24);
    let point = lightcraft_geom::Point::new(0.5, 0.5);
    let plain = color_range_sample(&src, &info, &DevelopSettings::default(), &req, point).unwrap();
    for section in ["light", "color"] {
        let mut s = DevelopSettings::default();
        if section == "light" {
            s.light.exposure = 3.0;
        } else {
            s.wb.mode = lightcraft_develop::WbMode::Custom;
            s.wb.temp = 12000.0;
            s.wb.tint = 100.0;
        }
        assert_ne!(color_range_sample(&src, &info, &s, &req, point).unwrap(), plain, "enabled {section}");
        s.set_section_enabled(section, false);
        let sample = color_range_sample(&src, &info, &s, &req, point).unwrap();
        assert_eq!(sample, plain, "disabled {section} must not change the picked colour");
        s.masks.push(lightcraft_develop::Mask {
            id: 1,
            components: vec![lightcraft_develop::MaskComponent {
                name: None,
                op: lightcraft_develop::MaskOp::Add,
                invert: false,
                shape: lightcraft_develop::MaskShape::ColorRange { samples: vec![sample], refine: 0.0 },
            }],
            ..Default::default()
        });
        let overlay = RenderRequest { overlay: Overlay::Mask { id: 1, view: MaskView::WhiteOnBlack, color: [255, 0, 0], opacity: 100 }, ..req };
        let img = render(&src, &info, &s, &overlay).image;
        assert_eq!(img.data[12 * 32 + 16], [255; 4], "the sampled colour is selected with {section} off");
    }
}

#[test]
fn color_range_sampling_uses_the_requested_hdr_rendition() {
    use crate::{OutputDepth, color_range_sample};
    let src = Rgb32f::from_fn(32, 24, |_, _| [0.15, 0.25, 0.08]);
    let info = SourceInfo::default();
    let point = lightcraft_geom::Point::new(0.5, 0.5);
    let mut s = DevelopSettings::default();
    s.hdr.enabled = true;
    s.hdr.sdr_brightness = 100.0;
    let req = RenderRequest::fit(32, 24);
    let expected = color_range_sample(&src, &info, &s.sdr_rendition(), &req, point).unwrap();
    assert_eq!(color_range_sample(&src, &info, &s, &req, point).unwrap(), expected, "SDR preview brightness affects the picked colour");
    let hdr = RenderRequest { depth: OutputDepth::F32Hdr, ..req };
    let plain = color_range_sample(&src, &info, &DevelopSettings::default(), &hdr, point).unwrap();
    assert_eq!(color_range_sample(&src, &info, &s, &hdr, point).unwrap(), plain, "HDR does not use the SDR offset");
    assert_ne!(plain, expected);
}

/// A section whose eye is off renders as if it were at its defaults (issue #316): Light, Color
/// and Detail, which the pipeline doesn't switch off where it applies them.
#[test]
fn sections_switched_off_render_as_defaults() {
    let src = Rgb32f::from_fn(32, 24, |x, y| [0.05 + x as f32 / 40.0, 0.1 + y as f32 / 30.0, 0.3]);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(32, 24);
    let plain = render(&src, &info, &DevelopSettings::default(), &req).image;
    let mut s = DevelopSettings::default();
    s.light.exposure = 1.5;
    s.light.contrast = 40.0;
    s.color.saturation = -60.0;
    s.color.vibrance = 30.0;
    s.detail.sharpen_amount = 120.0;
    let edited = render(&src, &info, &s, &req).image;
    assert_ne!(edited.data, plain.data);
    for section in ["light", "color", "detail"] {
        s.set_section_enabled(section, false);
    }
    assert_eq!(render(&src, &info, &s, &req).image.data, plain.data, "every edited section off = the unedited photo");
    // one section back on brings back only its own adjustments
    s.set_section_enabled("light", true);
    let mut light_only = DevelopSettings::default();
    light_only.light.exposure = 1.5;
    light_only.light.contrast = 40.0;
    assert_eq!(render(&src, &info, &s, &req).image.data, render(&src, &info, &light_only, &req).image.data);
    assert!(matches!(DevelopSettings::default().effective(), std::borrow::Cow::Borrowed(_)), "nothing is copied when every section is on");
}

#[test]
fn calibration_shifts_colours_but_keeps_greys() {
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(64, 8);
    // a grey ramp is untouched by the primaries
    let grey = Rgb32f::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
    let mut s = DevelopSettings::default();
    s.calibration.red_hue = 80.0;
    s.calibration.green_sat = -60.0;
    let a = render(&grey, &info, &DevelopSettings::default(), &req).image;
    let b = render(&grey, &info, &s, &req).image;
    assert!(max_diff(&a, &b) <= 1);
    // a red patch rotates towards yellow (green rises relative to blue)
    let red = Rgb32f::filled(16, 16, [0.3, 0.04, 0.03]);
    let r0 = render(&red, &info, &DevelopSettings::default(), &RenderRequest::fit(16, 16)).image.data[0];
    let r1 = render(&red, &info, &s, &RenderRequest::fit(16, 16)).image.data[0];
    assert!(r1[1] as i32 - r1[2] as i32 > r0[1] as i32 - r0[2] as i32 + 5, "{r0:?} -> {r1:?}");
    // shadows tint: magenta (+) lowers green in a dark grey
    let dark = Rgb32f::filled(16, 16, [0.01, 0.01, 0.01]);
    s = DevelopSettings::default();
    s.calibration.shadows_tint = 100.0;
    let d = render(&dark, &info, &s, &RenderRequest::fit(16, 16)).image.data[0];
    assert!(d[1] + 3 < d[0], "{d:?}");
    // the section toggle disables it
    s.set_section_enabled("calibration", false);
    let off = render(&dark, &info, &s, &RenderRequest::fit(16, 16)).image.data[0];
    assert!(off[1].abs_diff(off[0]) <= 1, "{off:?}");
}

#[test]
fn refine_saturation_tames_a_contrast_curve() {
    let info = SourceInfo { raw: true, ..Default::default() };
    let src = Rgb32f::filled(16, 16, [0.12, 0.05, 0.03]);
    let req = RenderRequest::fit(16, 16);
    let sat = |p: [u8; 4]| p[0] as i32 - p[2] as i32;
    let mut s = DevelopSettings::default();
    let flat = render(&src, &info, &s, &req).image.data[0];
    s.curve.master = vec![
        lightcraft_geom::Point::new(0.0, 0.0),
        lightcraft_geom::Point::new(0.3, 0.15),
        lightcraft_geom::Point::new(0.7, 0.85),
        lightcraft_geom::Point::new(1.0, 1.0),
    ];
    let curved = s.clone();
    s.curve.refine_saturation = 0.0;
    let y = |p: [u8; 4], lin: bool| {
        let c = |v: u8| if lin { lightcraft_color::transfer::srgb_to_linear(v as f32 / 255.0) } else { v as f32 };
        0.2126 * c(p[0]) + 0.7152 * c(p[1]) + 0.0722 * c(p[2])
    };
    for process in [Process::V7, Process::V18] {
        let on = |s: &DevelopSettings| render(&src, &info, &DevelopSettings { process: process.version(), ..s.clone() }, &req).image.data[0];
        let (full, refined) = (on(&curved), on(&s));
        assert!(sat(full) > sat(refined), "{process:?}: {flat:?} {full:?} {refined:?}");
        // the curve's tone change stays: up to V17 the encoded luma, from V18 the luminance
        if process < Process::V18 {
            assert!((y(full, false) - y(refined, false)).abs() < 2.0, "{process:?}: {full:?} {refined:?}");
        } else {
            assert!((y(full, true) / y(refined, true) - 1.0).abs() < 0.03, "{process:?}: {full:?} {refined:?}");
        }
    }
}

#[test]
fn soft_proof_maps_into_the_proof_gamut_and_flags_what_does_not_fit() {
    use crate::{OutputSpace, Proof};
    let src = scene();
    let mut s = DevelopSettings::default();
    s.color.saturation = 100.0;
    s.color.vibrance = 100.0;
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = |space, proof| RenderRequest { space, proof, ..RenderRequest::fit(120, 120) };
    let red = |img: &lightcraft_raster::Rgba8| img.data.iter().filter(|p| p[..3] == [255, 0, 0]).count();
    let blue = |img: &lightcraft_raster::Rgba8| img.data.iter().filter(|p| p[2] == 255 && p[0] == 0 && p[1] < 80).count();

    // proofing sRGB on an sRGB render changes nothing but the warning
    let plain = render(&src, &info, &s, &req(OutputSpace::Srgb, None)).image;
    let same = render(&src, &info, &s, &req(OutputSpace::Srgb, Some(Proof { space: OutputSpace::Srgb, ..Default::default() }))).image;
    assert_eq!(plain, same);
    let warned = render(
        &src,
        &info,
        &s,
        &req(OutputSpace::Srgb, Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: false, profile: 0 })),
    )
    .image;
    let n = red(&warned);
    assert!(n > 0 && n < warned.len(), "{n}");
    // …and nothing is flagged on an unsaturated edit of a neutral ramp
    let grey = Rgb32f::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
    let g = render(
        &grey,
        &info,
        &DevelopSettings::default(),
        &RenderRequest {
            proof: Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: true, profile: 0 }),
            ..RenderRequest::fit(64, 8)
        },
    );
    assert_eq!(red(&g.image) + blue(&g.image), 0);

    // a wide-gamut render proofed for sRGB loses the colours sRGB can't hold
    let wide = render(&src, &info, &s, &req(OutputSpace::DisplayP3, None)).image;
    let proofed = render(&src, &info, &s, &req(OutputSpace::DisplayP3, Some(Proof { space: OutputSpace::Srgb, ..Default::default() }))).image;
    assert_ne!(wide, proofed);
    // proofing a wider space than the display: what the display can't show is flagged blue
    let pro = render(
        &src,
        &info,
        &s,
        &req(OutputSpace::Srgb, Some(Proof { space: OutputSpace::ProPhoto, dest_warning: true, display_warning: true, profile: 0 })),
    )
    .image;
    assert!(blue(&pro) > 0);
    assert!(red(&pro) < n, "ProPhoto holds more than sRGB");
}

/// A preview for a monitor with a display profile renders into the display's primaries: for a
/// display that *is* a standard space, exactly what an 8-bit render into that space gives.
#[test]
fn display_space_renders_like_the_matching_output_space() {
    use crate::{DisplaySpace, OutputSpace, Proof};
    let src = scene();
    let mut s = DevelopSettings::default();
    s.color.saturation = 100.0;
    s.color.vibrance = 100.0;
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = |space, display, proof| RenderRequest { space, display, proof, ..RenderRequest::fit(120, 120) };
    for space in [OutputSpace::Srgb, OutputSpace::DisplayP3] {
        let d = DisplaySpace::of(space, 7).unwrap();
        let want = render(&src, &info, &s, &req(space, None, None)).image;
        let got = render(&src, &info, &s, &req(OutputSpace::Srgb, Some(d), None)).image;
        assert!(max_diff(&got, &want) <= 1, "{space:?}: {}", max_diff(&got, &want));
    }
    // a wide display shows the saturated colours sRGB clips
    let srgb = render(&src, &info, &s, &req(OutputSpace::Srgb, None, None)).image;
    let p3 = render(&src, &info, &s, &req(OutputSpace::Srgb, Some(DisplaySpace::of(OutputSpace::DisplayP3, 1).unwrap()), None)).image;
    assert!(max_diff(&srgb, &p3) > 4);

    // soft proofing on a display: the display gamut warning is about *this* display
    let blue = |img: &lightcraft_raster::Rgba8| img.data.iter().filter(|p| p[2] == 255 && p[0] == 0 && p[1] < 80).count();
    let pro = Some(Proof { space: OutputSpace::ProPhoto, dest_warning: false, display_warning: true, profile: 0 });
    let on_srgb = blue(&render(&src, &info, &s, &req(OutputSpace::Srgb, Some(DisplaySpace::of(OutputSpace::Srgb, 2).unwrap()), pro)).image);
    let on_wide = blue(&render(&src, &info, &s, &req(OutputSpace::Srgb, Some(DisplaySpace::of(OutputSpace::Rec2020, 3).unwrap()), pro)).image);
    assert!(on_srgb > 0 && on_wide < on_srgb, "{on_srgb} {on_wide}");
    let plain = blue(&render(&src, &info, &s, &req(OutputSpace::Srgb, None, pro)).image);
    assert_eq!(plain, on_srgb, "an sRGB display warns like no display profile");
}

/// Proofing against an output-device table: the table's colours are what the render shows, and its
/// gamut distances drive the destination warning.
#[test]
fn soft_proof_through_a_device_table() {
    use crate::{OutputSpace, Proof, ProofLut, register_proof_profile};
    let n = 5;
    // a "paper" that dims everything to 80 % and calls every non-grey colour out of gamut
    let data: Vec<[f32; 4]> = (0..n * n * n)
        .map(|i| {
            let c = [i / (n * n), (i / n) % n, i % n].map(|k| lightcraft_color::transfer::srgb_to_linear(k as f32 / (n - 1) as f32));
            let grey = c[0] == c[1] && c[1] == c[2];
            [c[0] * 0.8, c[1] * 0.8, c[2] * 0.8, if grey { 0.0 } else { 1.0 }]
        })
        .collect();
    assert!(ProofLut::new(n, data[1..].to_vec()).is_none());
    assert!(ProofLut::new(n, vec![[f32::NAN; 4]; n * n * n]).is_none());
    let id = register_proof_profile(0xfeed, ProofLut::new(n, data).unwrap());
    let info = SourceInfo { raw: true, ..Default::default() };
    let white = Rgb32f::from_fn(16, 4, |_, _| [100.0; 3]);
    let req = |proof| RenderRequest { space: OutputSpace::Srgb, proof, ..RenderRequest::fit(16, 4) };
    let plain = render(&white, &info, &DevelopSettings::default(), &req(None)).image;
    let pr = Proof { profile: id, dest_warning: true, ..Default::default() };
    let paper = render(&white, &info, &DevelopSettings::default(), &req(Some(pr))).image;
    assert!(plain.data[0][0] > 250 && paper.data[0][0] < 240 && paper.data[0][0] > 200, "{:?} {:?}", plain.data[0], paper.data[0]);
    // an unknown id falls back to the space proof (sRGB on sRGB: no change)
    let none = render(&white, &info, &DevelopSettings::default(), &req(Some(Proof { profile: 12345, ..Default::default() }))).image;
    assert_eq!(none, plain);
    // saturated colours are flagged
    let src = scene();
    let mut s = DevelopSettings::default();
    s.color.saturation = 100.0;
    let warned = render(&src, &info, &s, &req(Some(pr))).image;
    assert!(warned.data.iter().any(|p| p[..3] == [255, 0, 0]));
}

#[test]
fn display_space_rejects_degenerate_matrices() {
    use crate::DisplaySpace;
    assert!(DisplaySpace::new(lightcraft_color::Mat3([[1.0, 1.0, 0.0], [1.0, 1.0, 0.0], [0.0, 0.0, 1.0]]), 1).is_none());
    assert!(DisplaySpace::new(lightcraft_color::Mat3([[f64::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]), 1).is_none());
    assert!(DisplaySpace::new(lightcraft_color::Mat3::IDENTITY, 1).is_some());
}

#[test]
fn tint_negative_is_green_and_positive_is_magenta() {
    use lightcraft_develop::WbMode;
    let src = Rgb32f::filled(16, 16, [0.18; 3]);
    // Rendered images, uncalibrated RAW and calibrated RAW with a nonzero As Shot tint.
    for info in [
        SourceInfo::default(),
        SourceInfo { raw: true, relative_wb: true, ..Default::default() },
        SourceInfo { raw: true, as_shot_temp: 4200.0, as_shot_tint: 15.0, ..Default::default() },
        // camera-space white balance: the same sign through the camera's own colour model
        SourceInfo { raw: true, as_shot_temp: 4200.0, as_shot_tint: 15.0, camera_color: Some(camera_color(4200.0, 15.0)), ..Default::default() },
    ] {
        let mut s = DevelopSettings::default();
        let neutral = render(&src, &info, &s, &RenderRequest::fit(16, 16)).image.get(8, 8);
        assert!((neutral[0] as i16 - neutral[1] as i16).abs() <= 1);
        assert!((neutral[2] as i16 - neutral[1] as i16).abs() <= 1);
        s.wb.mode = WbMode::Custom;
        s.wb.temp = info.as_shot_temp;
        for delta in [-50.0, 50.0] {
            s.wb.tint = info.as_shot_tint + delta;
            let p = render(&src, &info, &s, &RenderRequest::fit(16, 16)).image.get(8, 8);
            let magenta = (p[0] as f64 + p[2] as f64) / 2.0 - p[1] as f64;
            assert!(magenta * delta > 100.0, "delta {delta} must follow the green/magenta track, got {p:?}");
        }
    }
}

/// Settings written on the relative scale (6500 K / 0 = as shot, no `WbScale`) for a raw whose camera matrices now
/// give it a Kelvin scale render exactly as they did: the same white-balance matrix, and the same pixels, as the
/// relative render; the Kelvin / tint they convert to renders the same again (issue #730, the class of bug of #510).
#[test]
fn legacy_relative_white_balance_renders_as_before_on_a_kelvin_raw() {
    use crate::local::{effective_wb, legacy_to_kelvin, wb_matrix_for};
    use lightcraft_develop::{WbMode, WbScale};
    let old_info = SourceInfo { raw: true, relative_wb: true, as_shot_temp: 6500.0, as_shot_tint: 0.0, ..Default::default() };
    let src = Rgb32f::filled(16, 16, [0.3, 0.18, 0.09]);
    // (as-shot whites the ILCE-7M3 table of issue #730 reads, and the relative slider's whole reach: −100..+100 is
    // 2000..13550 K around 6500 K; a white bluer than 50000 K after the composition has no Kelvin and clamps, so
    // the blue end is paired with as-shot whites up to 7000 K only)
    for (as_t, as_tint) in [(4986.0, -2.4), (2707.0, -4.0), (9338.0, 8.9), (6500.0, 0.0), (3157.0, 40.0), (7000.0, -20.0)] {
        let new_info =
            SourceInfo { raw: true, relative_wb: false, legacy_relative_wb: true, as_shot_temp: as_t, as_shot_tint: as_tint, ..Default::default() };
        let blue_end = as_t <= 7000.0;
        for (temp, tint) in [(6500.0, 0.0), (5800.0, 3.0), (7682.0, 10.0), (4000.0, -30.0), (2000.0, 150.0), (12000.0, 55.0), (13550.0, -150.0)] {
            if temp > 10000.0 && !blue_end {
                continue;
            }
            let mut s = DevelopSettings { process: lightcraft_develop::Process::V8.version(), ..DevelopSettings::default() };
            (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, temp, tint);
            assert_eq!(s.wb.scale, WbScale::Legacy);
            let old = wb_matrix_for(&old_info, &s);
            let new = wb_matrix_for(&new_info, &s);
            let near = |a: Option<[[f32; 3]; 3]>, b: Option<[[f32; 3]; 3]>, tol: f32| match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() <= tol * (1.0 + x.abs())),
                _ => false,
            };
            // the same matrix to f32 precision: the white is composed, not read back through Kelvin / tint
            assert!(near(old, new, 2e-6), "as shot {as_t}/{as_tint}, {temp}/{tint}: {old:?} vs {new:?}");
            // the converted Kelvin values, once written, render the same again to the precision of the Kelvin /
            // tint parametrisation (whose seam at 4000 K costs up to 0.01 %)
            let (kt, ktint) = legacy_to_kelvin(temp, tint, (as_t, as_tint));
            assert_eq!(effective_wb(&new_info, &s), (kt, ktint));
            let mut k = s.clone();
            (k.wb.temp, k.wb.tint, k.wb.scale) = (kt, ktint, WbScale::Kelvin);
            assert!(near(old, wb_matrix_for(&new_info, &k), 3e-4), "as shot {as_t}/{as_tint}, {temp}/{tint} → {kt}/{ktint}");
            // and the rendered pixels agree
            let a = render(&src, &old_info, &s, &RenderRequest::fit(16, 16)).image;
            let b = render(&src, &new_info, &s, &RenderRequest::fit(16, 16)).image;
            let c = render(&src, &new_info, &k, &RenderRequest::fit(16, 16)).image;
            for (x, (y, z)) in a.data.iter().zip(b.data.iter().zip(&c.data)) {
                assert_eq!(x, y, "as shot {as_t}/{as_tint}, {temp}/{tint}");
                assert!(x.iter().zip(z).all(|(p, q)| p.abs_diff(*q) <= 1), "{x:?} {z:?}");
            }
        }
        // as shot on the relative scale is as shot on the Kelvin scale, exactly
        assert_eq!(legacy_to_kelvin(6500.0, 0.0, (as_t, as_tint)), (as_t, as_tint));
    }
    // a preset stored on the relative scale keeps its old look, not the preset's Kelvin value
    let new_info = SourceInfo { raw: true, legacy_relative_wb: true, as_shot_temp: 4986.0, as_shot_tint: -2.4, ..Default::default() };
    let mut s = DevelopSettings::default();
    (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Cloudy, 6500.0 * 6500.0 / 5500.0, 10.0);
    assert_eq!(effective_wb(&new_info, &s), legacy_to_kelvin(s.wb.temp, s.wb.tint, (4986.0, -2.4)));
    s.wb.scale = WbScale::Kelvin;
    assert_eq!(effective_wb(&new_info, &s), WbMode::Cloudy.preset().unwrap());
    // a raw whose file carries the matrices (DNG) never had a relative scale: its old values are Kelvin
    let dng = SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 4.0, ..Default::default() };
    s.wb.scale = WbScale::Legacy;
    (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, 3200.0, 10.0);
    assert_eq!(effective_wb(&dng, &s), (3200.0, 10.0));
    // hostile numbers come back unchanged
    assert!(legacy_to_kelvin(f64::NAN, 0.0, (5000.0, 0.0)).0.is_nan());
    assert_eq!(legacy_to_kelvin(5000.0, f64::INFINITY, (5000.0, 0.0)).1, f64::INFINITY);
    assert_eq!(legacy_to_kelvin(5000.0, 0.0, (f64::NAN, 0.0)), (5000.0, 0.0));
    assert_eq!(legacy_to_kelvin(6500.0, 0.0, (f64::NAN, 0.0)), (6500.0, 0.0));
    assert_eq!(crate::local::legacy_white(f64::NAN, 0.0, (5000.0, 0.0)), None);
    let hostile = SourceInfo { raw: true, legacy_relative_wb: true, as_shot_temp: f64::NAN, as_shot_tint: 0.0, ..Default::default() };
    let _ = render(&Rgb32f::filled(4, 4, [0.2; 3]), &hostile, &s, &RenderRequest::fit(4, 4));
}

/// Before an edit, the settings' white balance is brought onto the source's scale: Kelvin raws mark it (converting
/// relative values once, into a Custom value with the same look), everything else clears it.
#[test]
fn normalize_wb_marks_kelvin_raws_and_converts_relative_values_once() {
    use crate::local::{legacy_to_kelvin, normalize_wb};
    use lightcraft_develop::{WbMode, WbScale};
    let kelvin = SourceInfo { raw: true, legacy_relative_wb: true, as_shot_temp: 4986.0, as_shot_tint: -2.4, ..Default::default() };
    // as shot: marked, values untouched
    let mut s = DevelopSettings::default();
    normalize_wb(&mut s, &kelvin);
    assert_eq!((s.wb.mode, s.wb.temp, s.wb.tint, s.wb.scale), (WbMode::AsShot, 6500.0, 0.0, WbScale::Kelvin));
    // a relative custom value: converted, Custom, marked; a second pass changes nothing
    let mut s = DevelopSettings::default();
    (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Cloudy, 7682.0, 10.0);
    normalize_wb(&mut s, &kelvin);
    let (t, tint) = legacy_to_kelvin(7682.0, 10.0, (4986.0, -2.4));
    assert_eq!((s.wb.mode, s.wb.temp, s.wb.tint, s.wb.scale), (WbMode::Custom, t, tint, WbScale::Kelvin));
    let again = s.clone();
    normalize_wb(&mut s, &kelvin);
    assert_eq!(s, again);
    // a DNG's old values are Kelvin already: marked, untouched
    let dng = SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 4.0, ..Default::default() };
    let mut s = DevelopSettings::default();
    (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, 3200.0, 10.0);
    normalize_wb(&mut s, &dng);
    assert_eq!((s.wb.mode, s.wb.temp, s.wb.tint, s.wb.scale), (WbMode::Custom, 3200.0, 10.0, WbScale::Kelvin));
    // a rendered photo and a raw without matrices: the scale is cleared
    for info in [SourceInfo::default(), SourceInfo { raw: true, relative_wb: true, ..Default::default() }] {
        let mut s = DevelopSettings::default();
        (s.wb.mode, s.wb.temp, s.wb.scale) = (WbMode::Custom, 5800.0, WbScale::Kelvin);
        normalize_wb(&mut s, &info);
        assert_eq!((s.wb.mode, s.wb.temp, s.wb.scale), (WbMode::Custom, 5800.0, WbScale::Legacy));
    }
}

/// A dual-illuminant (A / D65) camera colour model, its pixels developed for `temp` / `tint`.
pub(super) fn camera_color(temp: f64, tint: f64) -> std::sync::Arc<crate::CameraColor> {
    use lightcraft_color::Mat3;
    let tags = lightcraft_raw::ColorData {
        illuminant: [17, 21],
        color_matrix: [
            Some(Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
            Some(Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
        ],
        ..Default::default()
    };
    std::sync::Arc::new(crate::CameraColor { tags, developed_for: lightcraft_color::cct::temp_tint_to_xy(temp, tint) })
}

/// Camera-space white balance: a raw source with its colour model is re-developed for the chosen
/// white, so a grey card lit by that white renders neutral. Without the model, or with a relative
/// white balance, the developed pixels are adapted (Bradford, neutral luminance kept).
#[test]
fn custom_white_balance_redevelops_in_camera_space() {
    use crate::local::wb_matrix_for;
    use lightcraft_color::cct::temp_tint_to_xy;
    use lightcraft_develop::WbMode;
    let cc = camera_color(5500.0, 0.0);
    let info = SourceInfo { raw: true, as_shot_temp: 5500.0, as_shot_tint: 0.0, camera_color: Some(cc.clone()), ..Default::default() };
    let mut s = DevelopSettings::default();
    (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, 3200.0, 10.0);
    // a grey card lit by 3200 K / +10, as the camera records it, developed for the as-shot white
    let a = lightcraft_raw::color::camera_transform_of(&cc.tags, cc.developed_for);
    let n = lightcraft_raw::color::camera_neutral(&cc.tags, temp_tint_to_xy(3200.0, 10.0));
    let card = a.matrix.apply(std::array::from_fn(|i| n[i] * a.wb[i] as f64)).map(|v| v as f32);
    let apply = |m: [[f32; 3]; 3], c: [f32; 3]| -> [f32; 3] { std::array::from_fn(|r| m[r][0] * c[0] + m[r][1] * c[1] + m[r][2] * c[2]) };
    let m = wb_matrix_for(&info, &s).unwrap();
    let out = apply(m, card);
    assert!(out.iter().all(|v| (v / out[1] - 1.0).abs() < 1e-4), "{card:?} -> {out:?}");
    // the adaptation path for sources without a colour model, and for relative white balance
    let luma = |c: [f32; 3]| lightcraft_color::luminance_2020(c);
    for other in [SourceInfo { camera_color: None, ..info.clone() }, SourceInfo { relative_wb: true, ..info.clone() }] {
        let b = wb_matrix_for(&other, &s).unwrap();
        assert_ne!(b, m);
        assert!((luma(apply(b, [1.0; 3])) - 1.0).abs() < 1e-4);
    }
    // the white-balance picker / auto white balance invert the same model: the card names its white
    let picked = crate::auto::auto_wb(&Rgb32f::filled(4, 4, card), &info, &s);
    assert_eq!(picked, (3200.0, 10.0));
    // the as-shot white needs nothing
    s.wb.mode = WbMode::AsShot;
    assert!(wb_matrix_for(&info, &s).is_none());
}

#[test]
fn cpu_white_balance_stages_redevelop_the_dual_illuminant_card() {
    use crate::local::{scene_linear_pre, wb_matrix_for, white_balance};
    use lightcraft_color::cct::temp_tint_to_xy;
    use lightcraft_develop::{Process, WbMode};

    let cc = camera_color(5500.0, 0.0);
    let target = temp_tint_to_xy(3200.0, 10.0);
    let neutral = lightcraft_raw::color::camera_neutral(&cc.tags, target);
    let developed_at = |xy| {
        let t = lightcraft_raw::color::camera_transform_of(&cc.tags, xy);
        t.matrix.apply(std::array::from_fn(|c| neutral[c] * f64::from(t.wb[c]))).map(|v| v as f32)
    };
    let card = developed_at(cc.developed_for);
    // Develop the same camera samples directly for the requested white, without either render route.
    let expected = developed_at(target);
    let camera = SourceInfo { raw: true, as_shot_temp: 5500.0, as_shot_tint: 0.0, camera_color: Some(cc), ..Default::default() };
    let relative = SourceInfo { camera_color: None, relative_wb: true, ..camera.clone() };
    let close = |actual: &Rgb32f, want: [f32; 3]| {
        assert_eq!(actual.data.len(), 4);
        for px in &actual.data {
            assert!(px.iter().zip(want).all(|(&v, w)| (v - w).abs() < 1e-4), "wanted {want:?}, got {px:?}");
        }
    };
    for process in [Process::V8, Process::V10] {
        let mut settings = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
        (settings.wb.mode, settings.wb.temp, settings.wb.tint) = (WbMode::Custom, 3200.0, 10.0);
        settings.light.exposure = 1.0;
        let mut wb = Rgb32f::filled(2, 2, card);
        white_balance(&mut wb, &camera, &settings);
        close(&wb, expected);
        let mut scene = Rgb32f::filled(2, 2, card);
        scene_linear_pre(&mut scene, &camera, &settings);
        close(&scene, expected.map(|v| v * 2.0));

        // Without camera facts, the CPU stage still uses the relative Bradford result.
        let m = wb_matrix_for(&relative, &settings).unwrap();
        let relative_expected = m.map(|r| (r[0] * card[0] + r[1] * card[1] + r[2] * card[2]).max(0.0));
        assert!(relative_expected.iter().zip(expected).any(|(&v, w)| (v - w).abs() > 1e-4));
        let mut wb = Rgb32f::filled(2, 2, card);
        white_balance(&mut wb, &relative, &settings);
        close(&wb, relative_expected);
    }
}

#[test]
fn warm_raw_tint_stays_bright_across_the_bradford_boundary() {
    use lightcraft_develop::{WbMode, WbScale};

    // A fitted RAW camera look uses Bradford adaptation. At 2945 K the blue cone response
    // crosses zero between +80 and +81, and a warm patch with little blue exposes the dip (#5615).
    let info = SourceInfo { raw: true, as_shot_temp: 5500.0, legacy_relative_wb: true, ..Default::default() };
    let src = std::sync::Arc::new(Rgb32f::filled(16, 16, [0.28, 0.20, 0.01]));
    let req = RenderRequest::fit(16, 16);
    let mut s = DevelopSettings::default();
    let as_shot = mean_luma(&render(&src, &info, &s, &req).image);
    (s.wb.mode, s.wb.temp, s.wb.scale) = (WbMode::Custom, 2945.0, WbScale::Kelvin);
    let [before, at, after] = [79.0, 80.0, 81.0].map(|tint| {
        s.wb.tint = tint;
        mean_luma(&render(&src, &info, &s, &req).image)
    });
    assert!(before.min(at).min(after) > as_shot * 0.5, "tint +79/+80/+81: {before}, {at}, {after}, as shot: {as_shot}");
    assert!((before - at).abs().max((at - after).abs()) < as_shot * 0.15, "tint +79/+80/+81: {before}, {at}, {after}");

    // Updating a saved edit must also replace the cached white balance at the same slider position.
    let cache = crate::StageCache::default();
    s.wb.tint = 80.0;
    s.process = Process::V24.version();
    let saved = mean_luma(&crate::render_cached(&src, &info, &s, &req, &cache).image);
    s.process = Process::LATEST.version();
    let updated = mean_luma(&crate::render_cached(&src, &info, &s, &req, &cache).image);
    assert!(updated > saved);
    assert_eq!(updated, at);
}

#[test]
fn saved_warm_green_wb_preserves_legacy_bradford_while_v10_uses_checked_fallback() {
    use crate::local::wb_matrix_for;
    use lightcraft_color::REC2020;
    use lightcraft_color::cct::{temp_tint_to_xy, wb_matrix, wb_matrix_checked};
    use lightcraft_develop::{Process, ProcessVersion, WbMode};

    let info = SourceInfo { as_shot_temp: 5500.0, as_shot_tint: 0.0, ..Default::default() };
    // Saved V8 (and reserved V9) edits in the reachable warm-green region (Bradford blue cone
    // response <= 0.0) must reopen without upgrading and must keep the legacy Bradford result.
    for (proc_num, expected_proc) in [(8, Process::V8), (9, Process::V8)] {
        let saved_json = serde_json::json!({
            "process": proc_num,
            "wb": { "mode": "custom", "temp": 2000.0, "tint": 30.0 }
        });
        let saved = DevelopSettings::from_json(&saved_json).unwrap();
        assert_eq!(saved.process, ProcessVersion(proc_num));
        assert_eq!(saved.process.process(), expected_proc);
        assert_eq!(saved.to_json()["process"], serde_json::json!(proc_num));
        let legacy_m = wb_matrix_for(&info, &saved).unwrap();

        // New V10 edit at the same warm-green WB uses the shared checked Mat3::IDENTITY fallback.
        let mut v10 = DevelopSettings { process: Process::V10.version(), ..Default::default() };
        assert_eq!(v10.process.process(), Process::V10);
        (v10.wb.mode, v10.wb.temp, v10.wb.tint) = (WbMode::Custom, 2000.0, 30.0);
        let v10_reopened = DevelopSettings::from_json(&v10.to_json()).unwrap();
        assert_eq!(v10_reopened.process, ProcessVersion(10));
        let v10_m = wb_matrix_for(&info, &v10_reopened).unwrap();

        assert_ne!(legacy_m, v10_m, "saved V{proc_num} edit must not silently adopt V10's checked fallback");
    }

    let saved = DevelopSettings::from_json(&serde_json::json!({
        "process": 8,
        "wb": { "mode": "custom", "temp": 2000.0, "tint": 30.0 }
    }))
    .unwrap();
    let legacy_m = wb_matrix_for(&info, &saved).unwrap();
    let mut v10 = DevelopSettings { process: Process::V10.version(), ..Default::default() };
    (v10.wb.mode, v10.wb.temp, v10.wb.tint) = (WbMode::Custom, 2000.0, 30.0);
    let v10_m = wb_matrix_for(&info, &v10).unwrap();

    // Verify exact correspondence to legacy wb_matrix (V8) vs checked wb_matrix_checked (V10).
    let expected_shot = wb_matrix(&REC2020, temp_tint_to_xy(5500.0, 0.0)).inverse().unwrap();
    let legacy_raw = wb_matrix(&REC2020, temp_tint_to_xy(2000.0, 30.0)).mul(&expected_shot);
    let legacy_g = legacy_raw.apply([1.0, 1.0, 1.0]);
    let legacy_y = legacy_g[0] * 0.2627 + legacy_g[1] * 0.6780 + legacy_g[2] * 0.0593;
    let legacy_expected = legacy_raw.mul(&lightcraft_color::Mat3::diag(1.0 / legacy_y, 1.0 / legacy_y, 1.0 / legacy_y)).to_f32();
    assert_eq!(legacy_m, legacy_expected);

    let v10_raw = wb_matrix_checked(&REC2020, temp_tint_to_xy(2000.0, 30.0)).mul(&expected_shot);
    let v10_g = v10_raw.apply([1.0, 1.0, 1.0]);
    let v10_y = v10_g[0] * 0.2627 + v10_g[1] * 0.6780 + v10_g[2] * 0.0593;
    let v10_expected = v10_raw.mul(&lightcraft_color::Mat3::diag(1.0 / v10_y, 1.0 / v10_y, 1.0 / v10_y)).to_f32();
    assert_eq!(v10_m, v10_expected);
}

#[test]
fn stage_cache_invalidates_wb_on_process_switch_and_undo() {
    use crate::{StageCache, render_cached};
    use lightcraft_develop::{Process, WbMode};

    let src = std::sync::Arc::new(scene());
    let info = SourceInfo { as_shot_temp: 5500.0, as_shot_tint: 0.0, ..Default::default() };
    let req = RenderRequest::fit(src.width, src.height);
    let cache = StageCache::default();

    let mut s_v8 = DevelopSettings { process: Process::V8.version(), ..Default::default() };
    (s_v8.wb.mode, s_v8.wb.temp, s_v8.wb.tint) = (WbMode::Custom, 2000.0, 30.0);

    let s_v10 = DevelopSettings { process: Process::V10.version(), ..s_v8.clone() };

    let ref_v8 = render(&src, &info, &s_v8, &req).image.data;
    let ref_v10 = render(&src, &info, &s_v10, &req).image.data;
    assert_ne!(ref_v8, ref_v10, "V8 and V10 must differ at warm-green WB");

    // Initial render at V8.
    assert_eq!(render_cached(&src, &info, &s_v8, &req, &cache).image.data, ref_v8);
    // Switch to V10 (Update to Current Process): must not reuse V8's cached WB linear image.
    assert_eq!(render_cached(&src, &info, &s_v10, &req, &cache).image.data, ref_v10);
    // Undo back to V8: must not reuse V10's cached WB linear image.
    assert_eq!(render_cached(&src, &info, &s_v8, &req, &cache).image.data, ref_v8);
}

/// Every stored process number renders with a process this build knows: settings saved before
/// process versions existed exactly as V1, and a number from a newer LightCraft exactly as the
/// latest process here (`docs/process-versions.md`). Raw (base tone curve), camera-tone and
/// rendered sources, plain and edited, 8-bit and 16-bit.
#[test]
fn stored_process_numbers_render_with_a_known_process() {
    use lightcraft_develop::{Process, ProcessVersion};
    let src = scene();
    let curve = crate::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let infos = [
        SourceInfo::default(),
        SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 4.0, ..Default::default() },
        SourceInfo { raw: true, relative_wb: true, camera_tone: Some(curve), ..Default::default() },
    ];
    let mut edited = DevelopSettings::for_raw(5200.0, 4.0);
    for (id, v) in [("light.exposure", 0.4), ("light.contrast", 30.0), ("light.highlights", -60.0), ("light.whites", 15.0), ("light.blacks", -20.0)] {
        controls::set(&mut edited, id, v);
    }
    let legacy = |s: &DevelopSettings| {
        let mut v = s.to_json();
        v.as_object_mut().unwrap().remove("process");
        DevelopSettings::from_json(&v).unwrap()
    };
    let with = |s: &DevelopSettings, p: ProcessVersion| DevelopSettings { process: p, ..s.clone() };
    let deep = RenderRequest { depth: crate::OutputDepth::U16, ..RenderRequest::fit(96, 96) };
    for info in &infos {
        for s in [DevelopSettings::default(), edited.clone()] {
            for req in [RenderRequest::fit(96, 96), deep] {
                let out = |s: &DevelopSettings| {
                    let r = render(&src, info, s, &req);
                    (r.image.data, r.deep)
                };
                let v1 = out(&with(&s, ProcessVersion::V1));
                assert_eq!(legacy(&s).process, ProcessVersion::V1);
                assert!(out(&legacy(&s)) == v1, "saved before process versions: rendered as V1");
                let latest = out(&with(&s, Process::LATEST.version()));
                assert!(out(&with(&s, ProcessVersion(Process::LATEST.version().0 + 7))) == latest, "newer than this build: as the latest");
            }
        }
    }
}

/// Paint diverges from Color (and from Highlight) in both vignette directions: when darkening it
/// lifts the black point and lowers corner contrast and saturation; when lightening it lifts
/// channels below `1 - PAINT_LEVEL` and leaves the rest alone; amount 0 is a no-op.
#[test]
fn vignette_paint_style_differs_from_color() {
    use lightcraft_develop::VignetteStyle;
    // A 16x16 frame with a gradient, so the vignette actually covers it. Pixel (0, 0) is the
    // corner furthest from the frame centre in the vignette's radial distance, hence the most
    // strongly vignetted pixel; that is the one the assertions below read.
    let src = Rgb32f::from_fn(16, 16, |x, _| {
        let g = 0.5 + 0.4 * (x as f32 / 15.0);
        [g, g * 0.5, g * 0.25]
    });

    let corner = |img: &lightcraft_raster::Rgba8| img.data[0];

    let sat = |p: [u8; 4]| {
        let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        if mx <= 0.0 { 0.0 } else { (mx - mn) / mx }
    };
    let contrast = |p: [u8; 4]| {
        let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
        r.max(g).max(b) - r.min(g).min(b)
    };

    for &amount in &[-60.0_f64, 60.0] {
        let mut color = DevelopSettings::default();
        color.vignette.amount = amount;
        color.vignette.style = VignetteStyle::ColorPriority;
        color.vignette.midpoint = 0.0;
        color.vignette.highlights = 0.0;
        let mut paint = color.clone();
        paint.vignette.style = VignetteStyle::PaintOverlay;
        let mut high = color.clone();
        high.vignette.style = VignetteStyle::HighlightPriority;

        let rc = render(&src, &SourceInfo::default(), &color, &RenderRequest::fit(16, 16));
        let rp = render(&src, &SourceInfo::default(), &paint, &RenderRequest::fit(16, 16));
        let rh = render(&src, &SourceInfo::default(), &high, &RenderRequest::fit(16, 16));

        // (1) Paint is not the same as Color
        let diff_paint_color = rc.image.data.iter().zip(&rp.image.data).filter(|(a, b)| a != b).count();
        assert!(diff_paint_color > 0, "amount {amount}: Paint identical to Color ({diff_paint_color} differing pixels)");
        // (2) Paint is not the same as HighlightPriority either
        let diff_paint_high = rh.image.data.iter().zip(&rp.image.data).filter(|(a, b)| a != b).count();
        assert!(diff_paint_high > 0, "amount {amount}: Paint identical to HighlightPriority ({diff_paint_high} differing pixels)");

        let pc = corner(&rp.image);
        let cc = corner(&rc.image);

        // (5) every channel in range
        for p in rp.image.data.iter().chain(rc.image.data.iter()).chain(rh.image.data.iter()) {
            for &v in &p[..3] {
                assert!((0..=255).contains(&v), "channel out of range: {v}");
            }
        }

        if amount < 0.0 {
            // (3) the black point is lifted: Paint's corner is lighter than Color's
            let pc_sum = pc[0] as i32 + pc[1] as i32 + pc[2] as i32;
            let cc_sum = cc[0] as i32 + cc[1] as i32 + cc[2] as i32;
            assert!(pc_sum > cc_sum, "amount {amount}: Paint corner {pc:?} not lighter than Color {cc:?}");
            // (4) contrast and saturation fall
            assert!(sat(pc) < sat(cc), "amount {amount}: Paint saturation {} not < Color {}", sat(pc), sat(cc));
            assert!(contrast(pc) < contrast(cc), "amount {amount}: Paint contrast {} not < Color {}", contrast(pc), contrast(cc));
        }
    }

    // (6) amount = 0 is a no-op for Paint
    let mut s = DevelopSettings::default();
    s.vignette.amount = 0.0;
    s.vignette.style = VignetteStyle::PaintOverlay;
    s.vignette.midpoint = 0.0;
    let src2 = Rgb32f::from_fn(16, 16, |x, _| [0.3 + 0.4 * (x as f32 / 15.0), 0.2, 0.1]);
    let r_paint = render(&src2, &SourceInfo::default(), &s, &RenderRequest::fit(16, 16));
    let mut s2 = s.clone();
    s2.vignette.style = VignetteStyle::ColorPriority;
    let r_color = render(&src2, &SourceInfo::default(), &s2, &RenderRequest::fit(16, 16));
    assert_eq!(r_paint.image.data, r_color.image.data, "Paint at amount 0 differs from Color");

    // (7) positive Paint lifts channels below 1 - PAINT_LEVEL and leaves the rest alone
    let paint_corner = |src: &Rgb32f, amount: f64| {
        let mut s = DevelopSettings::default();
        s.vignette.amount = amount;
        s.vignette.style = VignetteStyle::PaintOverlay;
        s.vignette.midpoint = 0.0;
        render(src, &SourceInfo::default(), &s, &RenderRequest::fit(16, 16)).image.data[0]
    };
    let dark = Rgb32f::from_fn(16, 16, |_, _| [0.05, 0.025, 0.0125]);
    let dark0 = paint_corner(&dark, 0.0);
    let dark60 = paint_corner(&dark, 60.0);
    for c in 0..3 {
        assert!(dark60[c] > dark0[c], "channel {c}: positive Paint did not lift the dark corner");
    }
    let bright = Rgb32f::from_fn(16, 16, |_, _| [0.98, 0.96, 0.99]);
    let bright0 = paint_corner(&bright, 0.0);
    let bright60 = paint_corner(&bright, 60.0);
    assert_eq!(bright60, bright0, "positive Paint moved a channel above the paint level");
}

/// Paint is a process change: a photo saved on V19 or earlier keeps rendering it like Color, in both
/// vignette directions; V24 renders it as its own flat paint.
#[test]
fn vignette_paint_style_follows_the_process() {
    use lightcraft_develop::{Process, VignetteStyle};
    let src = Rgb32f::from_fn(16, 16, |x, _| {
        let g = 0.5 + 0.4 * (x as f32 / 15.0);
        [g, g * 0.5, g * 0.25]
    });
    let data = |process: Process, style: VignetteStyle, amount: f64| {
        let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
        s.vignette.amount = amount;
        s.vignette.style = style;
        s.vignette.midpoint = 0.0;
        render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(16, 16)).image.data
    };
    for amount in [-60.0, 60.0] {
        for process in Process::ALL.into_iter().filter(|p| *p < Process::V24) {
            assert_eq!(
                data(process, VignetteStyle::PaintOverlay, amount),
                data(process, VignetteStyle::ColorPriority, amount),
                "{process:?} amount {amount}: Paint renders like Color before V24"
            );
        }
        assert_ne!(
            data(Process::V24, VignetteStyle::PaintOverlay, amount),
            data(Process::V24, VignetteStyle::ColorPriority, amount),
            "V24 amount {amount}: Paint differs from Color"
        );
        assert_ne!(
            data(Process::V24, VignetteStyle::PaintOverlay, amount),
            data(Process::V23, VignetteStyle::PaintOverlay, amount),
            "amount {amount}: V24's Paint differs from V23's"
        );
    }
}

/// A crop a hair wide (or of no size, as a command or a sidecar can set) shown to fit made the
/// tone, clarity and dehaze stages blur with sigmas of millions of pixels (infinite for no size):
/// the box width's square overflowed (a panic in debug builds, a radius of billions of pixels and
/// a hung render in release ones). The blur is held to twice the picture's size: the render is
/// quick and its pixels are numbers.
#[test]
fn sliver_crops_render_quickly_with_wide_stages_on() {
    let src = scene();
    for (rect, angle) in [([0.0, 0.0, 1e-9, 1.0], 45.0), ([0.5, 0.5, 0.5, 0.5], 0.0), ([0.0, 0.0, 1e-5, 1.0], -30.0)] {
        let mut s = DevelopSettings::default();
        s.crop.geometry.rect = lightcraft_geom::Rect::new(rect[0], rect[1], rect[2], rect[3]);
        s.crop.geometry.angle = angle;
        s.effects.clarity = 80.0;
        s.effects.dehaze = 50.0;
        s.effects.texture = 40.0;
        s.light.highlights = -60.0;
        s.light.shadows = 60.0;
        let t = std::time::Instant::now();
        let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(280, 180));
        assert!(t.elapsed().as_secs_f64() < 20.0, "{rect:?}: {:?}", t.elapsed());
        assert!(r.image.width >= 1 && r.image.height >= 1, "{rect:?}");
    }
}

/// A raw's linear Rec.2020 as decoding leaves it since it stopped clamping channels at zero: a dark ramp with
/// sensor noise through a saturating camera matrix (a NIKON D780 profile's), so near black many channels are
/// negative, and a few strongly out-of-gamut pixels.
fn negative_noise() -> Rgb32f {
    let m = [[3.48f32, -2.41, -0.06], [-0.41, 1.57, -0.16], [0.32, -1.86, 2.58]];
    // ±0.004 of noise per channel, a hash of the position
    let noise = |x: usize, y: usize, c: usize| {
        let h = ((x * 7919 + y * 104_729 + c * 1_299_709) as u32).wrapping_mul(2_654_435_761);
        (h >> 8) as f32 / (1u32 << 24) as f32 * 0.008 - 0.004
    };
    Rgb32f::from_fn(48, 32, |x, y| {
        if (x + y) % 37 == 0 {
            return [-0.05, 0.01, -0.02];
        }
        let g = 0.0005 * 1.15f32.powi(x as i32);
        let cam: [f32; 3] = std::array::from_fn(|c| g + noise(x, y, c));
        std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2])
    })
}

/// Negative channels from decoding reach every stage after it: every slider at its ends, at every output depth
/// (HDR on and off), and the auto settings give finite values only.
#[test]
fn negative_channels_render_finite_everywhere() {
    use crate::{DeepSamples, OutputDepth, auto};
    let src = negative_noise();
    assert!(src.data.iter().flatten().filter(|v| **v < 0.0).count() > src.data.len() / 4, "the source has few negatives");
    let info = SourceInfo { raw: true, ..Default::default() };
    let finite = |s: &DevelopSettings, depth: OutputDepth, what: &str| {
        let r = render(&src, &info, s, &RenderRequest { depth, ..RenderRequest::fit(48, 48) });
        assert!(r.histogram.total > 0, "{what}");
        match (depth, r.deep.map(|d| d.samples)) {
            (OutputDepth::U8, None) | (OutputDepth::U16, Some(DeepSamples::U16(_))) => {}
            (OutputDepth::F32Linear | OutputDepth::F32Hdr, Some(DeepSamples::F32(v))) => {
                assert!(v.iter().all(|v| v.is_finite()), "{what} {depth:?}: non-finite output");
            }
            _ => panic!("{what} {depth:?}: missing or wrong deep samples"),
        }
    };
    let mut pushed = DevelopSettings::default();
    pushed.light.exposure = 4.0;
    pushed.light.shadows = 100.0;
    pushed.light.blacks = 100.0;
    for hdr in [false, true] {
        let mut s = pushed.clone();
        s.hdr.enabled = hdr;
        for depth in [OutputDepth::U8, OutputDepth::U16, OutputDepth::F32Linear, OutputDepth::F32Hdr] {
            finite(&s, depth, &format!("pushed, hdr {hdr}"));
        }
    }
    for c in controls::CONTROLS {
        for v in [c.min, c.max] {
            let mut s = pushed.clone();
            controls::set(&mut s, c.id, v);
            finite(&s, OutputDepth::F32Linear, &format!("{} = {v}", c.id));
        }
    }
    let tone = auto::auto_tone(&src, &info, &pushed);
    let t = [tone.exposure, tone.contrast, tone.highlights, tone.shadows, tone.whites, tone.blacks, tone.vibrance, tone.saturation];
    assert!(t.iter().all(|v| v.is_finite()), "auto tone {t:?}");
    assert!(auto::auto_bw_mix(&src, &info, &pushed).iter().all(|v| v.is_finite()));
    let (t, k) = auto::auto_wb(&src, &info, &pushed);
    assert!(t.is_finite() && k.is_finite(), "auto WB {t} {k}");
    assert!(auto::scene_log_mean(&src, &info, &pushed).is_none_or(f64::is_finite));
}

/// A raw whose as-shot white V55 reads another way than earlier processes (a Fujifilm X-T4, issue #1364): settings
/// saved before V55 render as they did, V55 works from the new reading, As Shot looks the same under both, and a
/// cached render follows a change of process.
#[test]
fn an_earlier_as_shot_reading_is_kept_by_the_processes_that_used_it() {
    use crate::{StageCache, render_cached};
    use lightcraft_develop::{Process, WbMode};
    let src = std::sync::Arc::new(scene());
    let req = RenderRequest::fit(120, 80);
    let reads = |temp, tint| SourceInfo { raw: true, as_shot_temp: temp, as_shot_tint: tint, ..Default::default() };
    let (new, earlier) = (reads(5060.0, 10.0), reads(4620.0, 7.0));
    let both = SourceInfo { earlier_as_shot: Some((4620.0, 7.0)), ..new.clone() };
    let on = |process: Process, mode| {
        let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::for_raw(5060.0, 10.0) };
        (s.wb.mode, s.wb.temp, s.wb.tint) = (mode, 4000.0, 5.0);
        s
    };
    let draw = |info: &SourceInfo, s: &DevelopSettings| render(&src, info, s, &req).image;
    // (V53: the last process before V55, which changes nothing else)
    let (v53, v55) = (on(Process::V53, WbMode::Custom), on(Process::V55, WbMode::Custom));
    for p in Process::ALL {
        let s = on(p, WbMode::Custom);
        let own = if p < Process::V55 { &earlier } else { &new };
        assert_eq!(draw(&both, &s), draw(own, &s), "{p:?}");
    }
    assert!(max_diff(&draw(&both, &v53), &draw(&both, &v55)) > 0, "the two readings give another change of light");
    let as_shot = |p| on(p, WbMode::AsShot);
    assert_eq!(draw(&both, &as_shot(Process::V53)), draw(&both, &as_shot(Process::V55)), "As Shot is the camera's own light");
    assert_eq!(crate::local::effective_wb(&both, &as_shot(Process::V53)), (4620.0, 7.0));
    assert_eq!(crate::local::effective_wb(&both, &as_shot(Process::V55)), (5060.0, 10.0));
    let cache = StageCache::default();
    for s in [&v53, &v55, &v53] {
        assert_eq!(render_cached(&src, &both, s, &req, &cache).image, draw(&both, s), "{:?} from the cache", s.process);
    }
}

// Given a cached render with one process, a change to a process with another colour filter (Update
// to Current Process, undo) renders like a fresh render, not the cached denoised image
#[test]
fn a_process_change_does_not_reuse_the_other_colour_filter() {
    use crate::{StageCache, render_cached};
    use lightcraft_develop::Process;
    use std::sync::Arc;
    let src = Arc::new(colour_noise_scene(128, 96, 128));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(128, 96);
    let cache = StageCache::default();
    let mut old = DevelopSettings::default();
    old.detail.nr_color = 25.0;
    old.detail.nr_color_smoothness = 0.0;
    old.process = Process::V2.version();
    let current = DevelopSettings { process: Process::LATEST.version(), ..old.clone() };
    let first = render_cached(&src, &info, &old, &req, &cache).image;
    let fresh = render(&src, &info, &current, &req).image;
    assert!(max_diff(&first, &fresh) > 0, "the two colour filters differ on this scene");
    assert_eq!(render_cached(&src, &info, &current, &req, &cache).image, fresh, "process update");
    assert_eq!(render_cached(&src, &info, &old, &req, &cache).image, first, "undo");
}

/// Flat grey with chroma noise: `quiet` columns on the left with little noise, the rest with much.
pub(crate) fn colour_noise_scene(w: usize, h: usize, quiet: usize) -> Rgb32f {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        ((seed >> 11) as f32 / (1u64 << 53) as f32 - 0.5) * 2.0
    };
    let mut img = Rgb32f::new(w, h);
    for (i, p) in img.data.iter_mut().enumerate() {
        let sigma = if i % w < quiet { 0.001 } else { 0.015 };
        let y = 0.04f32;
        let (r, b) = (y + noise() * sigma, y + noise() * sigma);
        *p = [r, (y - 0.2627 * r - 0.0593 * b) / 0.6780, b];
    }
    img
}

/// A crop of no width used to give grain NaN coordinates (and NaN pixels); the render stays finite.
#[test]
fn zero_width_crop_with_grain_renders_finite_pixels() {
    let mut s = DevelopSettings::default();
    s.grain.amount = 60.0;
    s.crop.geometry.rect = lightcraft_geom::Rect::new(0.5, 0.1, 0.5, 0.9);
    let mut req = RenderRequest::fit(240, 240);
    req.depth = crate::OutputDepth::F32Linear;
    let r = render(&scene(), &SourceInfo::default(), &s, &req);
    if let Some(d) = r.deep
        && let crate::DeepSamples::F32(v) = d.samples
    {
        assert!(v.iter().all(|x| x.is_finite()), "non-finite sample in a zero-width crop with grain");
    }
}

#[test]
fn overlay_alphas_all_caps_masks_and_reuses_or_evaluates_planes() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    use lightcraft_raster::{Plane, Rgba8};
    use std::borrow::Cow;
    use std::sync::Arc;

    let src = Rgb32f::from_fn(4, 4, |_, _| [0.2; 3]);
    let info = SourceInfo::default();
    let shape = MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) };
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 100,
        visible: false,
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
        ..Default::default()
    });
    s.masks.push(Mask { id: 101, visible: true, components: Vec::new(), ..Default::default() });
    for id in 1..=18u32 {
        s.masks.push(Mask {
            id,
            visible: true,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
            ..Default::default()
        });
    }
    let req = RenderRequest { window: Some(crate::PixelWindow { x: 0, y: 0, w: 4, h: 4 }), ..RenderRequest::fit(13_000, 13_000) };
    let p = crate::plan(&src, &info, &s, &req);
    let sampled = Arc::new(p.frame.sample(&src, p.w, p.h));
    let mut planes = crate::local::Planes::default();
    let mut prep = crate::local::prepare(sampled, &p, req.quality, &mut planes, None);
    assert_eq!(prep.masks.len(), 3);
    assert!(crate::overlay_alphas_all(crate::Overlay::None, &p, &prep).is_none());

    let o = crate::Overlay::AllMasks { view: crate::MaskView::WhiteOnBlack, color: [255, 0, 0], opacity: 100 };
    let alphas = crate::overlay_alphas_all(o, &p, &prep).unwrap();
    assert_eq!(alphas.len(), 3);
    assert!(alphas.iter().all(|a| matches!(a, Cow::Borrowed(_))));

    // Removing one prepared mask exercises the owned fallback evaluation path.
    prep.masks.pop();
    let mixed = crate::overlay_alphas_all(o, &p, &prep).unwrap();
    assert_eq!(mixed.len(), 3);
    assert!(matches!(mixed[0], Cow::Borrowed(_)));
    assert!(matches!(mixed[2], Cow::Owned(_)));

    // Exercise the owned-slice `visualize::apply` wrapper as well as `apply_borrowed`.
    let mut img = Rgba8 { width: 4, height: 4, data: vec![[0, 0, 0, 255]; 16] };
    let mut a = Plane::new(4, 4);
    a.data[0] = 1.0;
    let mut b = Plane::new(4, 4);
    b.data[15] = 1.0;
    crate::visualize::apply(&mut img, o, &p, None, Some(&[a, b]));
    assert_eq!(img.data[0], [255; 4]);
    assert_eq!(img.data[15], [255; 4]);
    assert_eq!(img.data[5], [0, 0, 0, 255]);
}

/// A camera look with identity luminance knots and the chroma scales `k`.
fn chroma_look(k: [f32; 8]) -> SourceInfo {
    let knots = std::array::from_fn(|i| [(i + 1) as f32 / 33.0; 2]);
    let curve = crate::tone::CameraTone::new(knots).unwrap().with_chroma(k).unwrap();
    SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() }
}

/// Chroma that drops and recovers in the highlights.
const CHROMA_DIP: [f32; 8] = [1.15, 1.1, 1.05, 1.0, 0.9, 0.55, 0.45, 0.8];

fn chroma_settings(process: Process) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..Default::default() };
    s.detail.sharpen_amount = 0.0;
    s.detail.nr_color = 0.0;
    s
}

fn linear_samples(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Vec<f32> {
    let deep = render(src, info, s, req).deep.unwrap();
    let crate::DeepSamples::F32(v) = deep.samples else { panic!("linear samples") };
    v
}

/// The linear sRGB colour a flat field of `rgb` renders as under `process`.
fn field_colour(rgb: [f32; 3], info: &SourceInfo, process: Process) -> [f32; 3] {
    let req = RenderRequest { depth: crate::OutputDepth::F32Linear, ..RenderRequest::fit(16, 16) };
    let v = linear_samples(&Rgb32f::filled(16, 16, rgb), info, &chroma_settings(process), &req);
    [v[0], v[1], v[2]]
}

/// #5368: V52 darkens a saturated colour past the display peak instead of desaturating it, on the luminance tone
/// path and on a camera look's chroma path alike; pale highlights and mid-tones render as on V48.
#[test]
fn saturated_highlights_keep_their_saturation_from_v52() {
    let saturation = |c: [f32; 3]| {
        let mx = c[0].max(c[1]).max(c[2]);
        (mx - c[0].min(c[1]).min(c[2])) / mx
    };
    let plain = SourceInfo { raw: true, ..Default::default() };
    for (path, info) in [("luminance", plain), ("camera chroma", chroma_look(CHROMA_DIP))] {
        let led = [0.5, 0.08, 0.03].map(|v| v * 2.0);
        let (old, new) = (field_colour(led, &info, Process::V48), field_colour(led, &info, Process::V52));
        assert!(saturation(new) > saturation(old) + 0.05, "{path}: V48 {old:?}, V52 {new:?}");
        for rgb in [[0.9, 1.0, 1.3], [0.2, 0.12, 0.08]] {
            let (old, new) = (field_colour(rgb, &info, Process::V48), field_colour(rgb, &info, Process::V52));
            assert!(old.iter().zip(new).all(|(a, b)| (a - b).abs() < 1e-4), "{path} {rgb:?}: V48 {old:?}, V52 {new:?}");
        }
    }
}

/// #5368: with a camera curve applied per channel, the tone-mapped luminance isn't the colour's own; V52 never darkens
/// an orange as it is exposed more there.
#[test]
fn saturated_highlights_do_not_darken_under_a_per_channel_curve_from_v52() {
    let luminance = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let knots = std::array::from_fn(|i| {
        let x = (i + 1) as f32 / 33.0;
        [x, x.powf(1.5)]
    });
    let curve = crate::tone::CameraTone::new(knots).unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), camera_tone_rgb: true, ..Default::default() };
    let at = |gain: f32| field_colour([1.0, 0.5, 0.1].map(|v| v * gain), &info, Process::V52);
    let (a, b) = (at(1.1341), at(1.1342));
    assert!(luminance(b) >= luminance(a) - 1e-3, "{a:?} to {b:?}");
    let mut brightest = 0.0f32;
    for i in 0..=600 {
        let c = at(0.8 + i as f32 * 0.002);
        assert!(luminance(c) >= brightest - 1e-3, "step {i}: {c:?} {} after {brightest}", luminance(c));
        brightest = brightest.max(luminance(c));
    }
}

/// #5368: a camera look that boosts the chroma of a yellow leaves its blue below zero; V52 has no jump there.
#[test]
fn saturated_yellows_with_negative_blue_do_not_jump_from_v52() {
    let info = chroma_look([1.5; 8]);
    let at = |a: f32| field_colour([a, a, 0.0], &info, Process::V52);
    let near = |x: [f32; 3], y: [f32; 3]| x.iter().zip(y).all(|(a, b)| (a - b).abs() < 0.01);
    let (a, b) = (at(0.9712), at(0.9713));
    assert!(near(a, b), "{a:?} to {b:?}");
    // (steps so fine that only a jump, not the steep way to white, moves a channel by the limit)
    let mut last = at(0.95);
    for i in 1..=1500 {
        let c = at(0.95 + i as f32 * 0.0001);
        assert!(near(last, c), "step {i}: {last:?} to {c:?}");
        last = c;
    }
}

/// #5368: past the display peak V52 holds a colour's OkLab hue in the tone step, where V48 lets it drift.
#[test]
fn saturated_highlights_keep_their_hue_from_v52() {
    let hue = |c: [f32; 3]| {
        // linear sRGB to Rec.2020
        let m = [[0.6274, 0.3293, 0.0433], [0.0691, 0.9195, 0.0114], [0.0164, 0.088, 0.8956]];
        let lab = lightcraft_color::perceptual::oklab_from_2020(m.map(|r: [f32; 3]| r[0] * c[0] + r[1] * c[1] + r[2] * c[2]));
        lab[2].atan2(lab[1])
    };
    let plain = SourceInfo { raw: true, ..Default::default() };
    for (path, info) in [("luminance", plain), ("camera chroma", chroma_look(CHROMA_DIP))] {
        let orange = [0.5, 0.15, 0.02];
        let below = hue(field_colour(orange.map(|v| v * 0.5), &info, Process::V52));
        let past = orange.map(|v| v * 2.0);
        let (old, new) = (field_colour(past, &info, Process::V48), field_colour(past, &info, Process::V52));
        assert!((hue(new) - below).abs() < (hue(old) - below).abs(), "{path}: from {below}, V48 {old:?} {}, V52 {new:?} {}", hue(old), hue(new));
    }
}

/// #5368: a violet-blue light (a 405 nm laser) stays violet past the peak, not azure, and more saturated than on V48.
#[test]
fn saturated_violet_lights_stay_violet_from_v52() {
    let saturation = |c: [f32; 3]| {
        let mx = c[0].max(c[1]).max(c[2]);
        (mx - c[0].min(c[1]).min(c[2])) / mx
    };
    let plain = SourceInfo { raw: true, ..Default::default() };
    for (path, info) in [("luminance", plain), ("camera chroma", chroma_look(CHROMA_DIP))] {
        for gain in [4.0, 8.0] {
            let violet = [0.06, 0.04, 0.5].map(|v| v * gain);
            let (old, new) = (field_colour(violet, &info, Process::V48), field_colour(violet, &info, Process::V52));
            assert!(old[0] >= old[1] && new[0] >= new[1], "{path} x{gain}: V48 {old:?}, V52 {new:?}");
            assert!(saturation(new) > saturation(old) + 0.01, "{path} x{gain}: V48 {old:?}, V52 {new:?}");
        }
    }
}

/// #5368: V52 leaves a pale colour as V48 has it, also under a camera look whose chroma drops and recovers. (A Rec.2020
/// output, so the output map doesn't act.)
#[test]
fn pale_highlights_are_unchanged_by_v52() {
    let req = RenderRequest { depth: crate::OutputDepth::F32Linear, space: crate::OutputSpace::Rec2020, ..RenderRequest::fit(16, 16) };
    for (look, k) in [("dip", CHROMA_DIP), ("rebound", CHROMA_REBOUND)] {
        let info = chroma_look(k);
        // gains half a stop apart, from below the peak to well past it
        for i in 0..=12 {
            let src = Rgb32f::filled(16, 16, [1.0, 0.8, 0.6].map(|v| v * 0.5 * 2f32.powf(i as f32 / 2.0)));
            let [old, new] = [Process::V48, Process::V52].map(|p| linear_samples(&src, &info, &chroma_settings(p), &req));
            assert!(old[..3].iter().zip(&new[..3]).all(|(a, b)| (a - b).abs() < 1e-4), "{look} step {i}: V48 {:?}, V52 {:?}", &old[..3], &new[..3]);
        }
    }
}

/// Chroma that drops and recovers in the mid-range (a Pentax K-3 fit): a clipped red gets more saturated, and so
/// darker scaled to the peak, as it is exposed more.
const CHROMA_REBOUND: [f32; 8] = [1.006, 0.996, 0.985, 0.866, 0.802, 0.996, 1.0, 1.0];

/// V52 keeps saturation only up to bright tone-mapped luminances: as a red or an orange light is pushed, it never gets
/// darker and it still ends near white.
#[test]
fn saturated_lights_roll_off_to_white_without_darkening_from_v52() {
    let luminance = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let saturation = |c: [f32; 3]| {
        let mx = c[0].max(c[1]).max(c[2]);
        (mx - c[0].min(c[1]).min(c[2])) / mx
    };
    let plain = SourceInfo { raw: true, ..Default::default() };
    for (path, info) in [("luminance", plain), ("chroma dip", chroma_look(CHROMA_DIP)), ("chroma rebound", chroma_look(CHROMA_REBOUND))] {
        for rgb in [[0.5, 0.05, 0.02], [0.5, 0.2, 0.02], [0.5, 0.1, 0.1], [0.5, 0.15, 0.15]] {
            // gains 1 to 64 in eighth stops
            let ladder: Vec<[f32; 3]> = (0..=48).map(|i| field_colour(rgb.map(|v| v * 2f32.powf(i as f32 / 8.0)), &info, Process::V52)).collect();
            let mut brightest = 0.0f32;
            for (i, &c) in ladder.iter().enumerate() {
                assert!(luminance(c) >= brightest - 1e-4, "{path} {rgb:?} at step {i}: {c:?} after {brightest}");
                brightest = brightest.max(luminance(c));
            }
            // (index 8: gain 2)
            assert!(saturation(ladder[48]) < saturation(ladder[8]) - 0.3, "{path} {rgb:?}: {ladder:?}");
        }
    }
}

/// A channel below luminance can fall where the camera chroma rebounds. Above
/// luminance the opposite happens on a steep fall, even with a decreasing tail.
/// V28 keeps every channel in order after the gamut map: in every output space,
/// colours outside sRGB included, on a display and in HDR.
#[test]
fn camera_chroma_keeps_channels_in_order() {
    let fit = RenderRequest::fit(512, 16);
    for (ray, k, falls) in [
        ([1.0, 1.0, 0.1], [1.0, 1.0, 1.0, 1.0, 1.0, 0.8, 0.6, 1.0], Some(2)),
        ([1.0, 0.7, 0.4], [1.0, 1.0, 1.0, 1.0, 1.0, 0.9, 0.2, 0.1], Some(0)),
        ([1.0, 1.0, 0.1], CHROMA_DIP, Some(2)),
        // far outside sRGB
        ([0.05, 1.0, 0.05], CHROMA_DIP, None),
    ] {
        let info = chroma_look(k);
        let src = Rgb32f::from_fn(512, 16, |x, _| ray.map(|v| v * (0.3 + x as f32 / 512.0)));
        if let Some(channel) = falls {
            let req = RenderRequest { depth: crate::OutputDepth::F32Linear, ..fit };
            // (V18 and V26, the process V28 builds on, keep the original interpolation)
            for process in [Process::V18, Process::V26] {
                let old = linear_samples(&src, &info, &chroma_settings(process), &req);
                let fell = old[..512 * 3].iter().zip(&old[3..512 * 3]).skip(channel).step_by(3).any(|(a, b)| a - b > 1e-4);
                assert!(fell, "{process:?} {ray:?}");
            }
        }
        for hdr in [false, true] {
            let mut s = chroma_settings(Process::V28);
            s.hdr.enabled = hdr;
            let depth = if hdr { crate::OutputDepth::F32Hdr } else { crate::OutputDepth::F32Linear };
            for space in crate::OutputSpace::ALL {
                let new = linear_samples(&src, &info, &s, &RenderRequest { space, depth, ..fit });
                for (a, b) in new[..512 * 3].iter().zip(&new[3..512 * 3]) {
                    assert!(a - b < 4e-6, "{ray:?} {space:?} HDR {hdr}: {a} to {b}");
                }
            }
        }
        let display = crate::DisplaySpace::of(crate::OutputSpace::DisplayP3, 1);
        let shown = render(&src, &info, &chroma_settings(Process::V28), &RenderRequest { display, ..fit }).image;
        // (8-bit and dithered: a level of noise)
        for (a, b) in shown.data[..512].iter().zip(&shown.data[1..512]) {
            assert!((0..3).all(|c| b[c] >= a[c].saturating_sub(1)), "{ray:?} on the display: {a:?} to {b:?}");
        }
    }
}

/// V28's bound is taken against sRGB whatever the destination: a colour inside
/// sRGB exports the same through a wider space, after Saturation and a point curve
/// too, and the curve input sample does not depend on the display.
#[test]
fn camera_chroma_does_not_depend_on_the_destination() {
    use lightcraft_color::{PROPHOTO, SRGB};
    let info = chroma_look(CHROMA_DIP);
    let colours = [[1.0, 0.8, 0.5], [0.6, 0.8, 1.0], [1.0, 0.7, 0.8], [0.7, 1.0, 0.7], [1.0, 0.9, 0.4], [1.0, 0.6, 0.5]];
    let src = std::sync::Arc::new(Rgb32f::from_fn(256, 6, |x, y| colours[y].map(|v: f32| v * (0.1 + x as f32 / 320.0))));
    let mut s = chroma_settings(Process::V28);
    s.color.saturation = 40.0;
    s.curve.master = vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(0.5, 0.6), lightcraft_geom::Point::new(1.0, 1.0)];
    let req = RenderRequest { depth: crate::OutputDepth::F32Linear, ..RenderRequest::fit(256, 6) };
    let srgb = linear_samples(&src, &info, &s, &req);
    let wide = linear_samples(&src, &info, &s, &RenderRequest { space: crate::OutputSpace::ProPhoto, ..req });
    let m = PROPHOTO.to_space(&SRGB).to_f32();
    let mut inside = 0;
    for (a, w) in srgb.as_chunks::<3>().0.iter().zip(wide.as_chunks::<3>().0) {
        if a.iter().all(|v| (0.01..0.99).contains(v)) {
            inside += 1;
            for (a, row) in a.iter().zip(&m) {
                let b = row[0] * w[0] + row[1] * w[1] + row[2] * w[2];
                assert!((a - b).abs() < 1e-4, "sRGB {a}, through ProPhoto {b}");
            }
        }
    }
    assert!(inside > 256, "{inside} pixels inside sRGB");

    let input = |display| {
        let req = RenderRequest { display, ..RenderRequest::fit(256, 6) };
        crate::curve_input::render(&src, &info, &s, &req, None, crate::curve_input::CurveInput::Master).unwrap()
    };
    let (plain, p3) = (input(None), input(crate::DisplaySpace::of(crate::OutputSpace::DisplayP3, 1)));
    assert_eq!(plain.histogram, p3.histogram);
    assert_eq!(plain.image, p3.image);
}

/// V28 does not clip to the destination itself, so the soft-proof warnings still
/// see the colours it cannot hold.
#[test]
fn camera_chroma_leaves_colours_for_the_proof_warnings() {
    use crate::{DisplaySpace, OutputSpace, Proof};
    let info = chroma_look([1.15, 1.1, 1.05, 1.0, 0.9, 0.7, 0.5, 0.4]);
    let src = Rgb32f::from_fn(128, 8, |x, _| [0.05, 1.0, 0.05].map(|v| v * (0.1 + x as f32 / 320.0)));
    let s = chroma_settings(Process::V28);
    let fit = RenderRequest::fit(128, 8);
    let destination = RenderRequest { proof: Some(Proof { space: OutputSpace::Srgb, dest_warning: true, ..Default::default() }), ..fit };
    let red = render(&src, &info, &s, &destination).image.data.iter().filter(|p| p[0] == 255 && p[1] == 0 && p[2] == 0).count();
    assert!(red > 512, "{red} destination warnings");
    let display = RenderRequest {
        display: DisplaySpace::of(OutputSpace::DisplayP3, 1),
        proof: Some(Proof { space: OutputSpace::Rec2020, display_warning: true, ..Default::default() }),
        ..fit
    };
    // (the warning blue, its middle channel dithered)
    let blue = render(&src, &info, &s, &display).image.data.iter().filter(|p| p[0] == 0 && (63..=65).contains(&p[1]) && p[2] == 255).count();
    assert!(blue > 512, "{blue} display warnings");
}

/// The bound is process V28's: a photo saved with V26 (or with 20 or 27, which name no process in this
/// build and render as V19 and V26) keeps the original interpolation; V28 changes it.
#[test]
fn camera_chroma_bound_starts_at_v28() {
    use lightcraft_develop::ProcessVersion;
    let info = chroma_look(CHROMA_DIP);
    let src = Rgb32f::from_fn(256, 4, |x, _| [1.0, 1.0, 0.1].map(|v| v * (0.3 + x as f32 / 256.0)));
    let req = RenderRequest { depth: crate::OutputDepth::F32Linear, ..RenderRequest::fit(256, 4) };
    let at = |process: ProcessVersion| {
        let s = DevelopSettings { process, ..chroma_settings(Process::V28) };
        linear_samples(&src, &info, &s, &req)
    };
    assert_eq!(ProcessVersion(20).process(), Process::V19);
    assert_eq!(ProcessVersion(27).process(), Process::V26);
    let v26 = at(Process::V26.version());
    assert_eq!(at(ProcessVersion(27)), v26, "a saved 27 renders as V26");
    assert_eq!(at(ProcessVersion(20)), at(Process::V19.version()), "a saved 20 renders as V19");
    let v28 = at(Process::V28.version());
    assert!(v26.iter().zip(&v28).any(|(a, b)| (a - b).abs() > 1e-4), "V28 bounds the camera chroma, V26 does not");
}

#[test]
fn a_color_range_blur_pick_includes_earlier_blur_passes() {
    use crate::{ColorRangePicker, select_lab_3x3};
    use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;

    let (w, h) = (160, 120);
    let (x, y) = (w / 2, h / 2);
    let src = Rgb32f::from_fn(w, h, |cx, _| if cx.abs_diff(x) <= 1 { [1.0, 0.35, 0.1] } else { [0.06; 3] });
    let info = SourceInfo::default();
    let req = RenderRequest::fit(w, h);
    let at = Point::new((x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64);
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::LuminanceRange { lo: 0.0, hi: 1.0, lo_feather: 0.1, hi_feather: 0.1 },
        }],
        adjust: LocalAdjustments { lens_blur: 100.0, ..Default::default() },
        ..Default::default()
    });
    let plan = crate::plan(&src, &info, &s, &req);
    let guide = crate::prepare_for_finish(&src, &info, &plan, &req);
    let expected = select_lab_3x3(&guide.img, 0..w, 0..h, x, y, 1.0);
    let no_blur = crate::color_range_sample(&src, &info, &DevelopSettings::default(), &req, at).unwrap();
    assert_ne!(expected, no_blur, "the first blur changes the picked colour");

    s.masks.push(Mask {
        id: 2,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::ColorRange { samples: vec![expected], refine: 100.0 },
        }],
        adjust: LocalAdjustments { lens_blur: 100.0, ..Default::default() },
        ..Default::default()
    });
    s.effects.glow.amount = 100.0;
    let picked = ColorRangePicker::new(&src, &info, &s, &req, Some(2)).point(at).unwrap();
    assert_eq!(picked, expected);
}

#[test]
fn color_range_area_sampling_picks_the_colours_under_the_rectangle() {
    use crate::{Covered, color_range_sample, color_range_sample_area};
    use lightcraft_geom::Point;
    // two flat colours side by side
    let src = Rgb32f::from_fn(640, 64, |x, _| if x < 320 { [0.3, 0.05, 0.05] } else { [0.05, 0.1, 0.35] });
    let info = SourceInfo::default();
    let s = DevelopSettings::default();
    let req = RenderRequest::fit(640, 64);
    let point = |x: f64| color_range_sample(&src, &info, &s, &req, Point::new(x, 0.5)).unwrap();
    let (left, right) = (point(0.2), point(0.8));
    let area = |a: (f64, f64), b: (f64, f64), near: &[[f64; 3]]| {
        color_range_sample_area(&src, &info, &s, &req, [Point::new(a.0, a.1), Point::new(b.0, b.1)], Covered { colors: near, refine: 50.0 }, 8)
            .map(|f| f.colors)
    };
    let close = |a: &[f64; 3], b: &[f64; 3]| crate::masks::color_range_distance(a.map(|v| v as f32), b.map(|v| v as f32)) < 0.02;

    let both = area((0.1, 0.1), (0.9, 0.9), &[]).unwrap();
    assert!(both.iter().any(|c| close(c, &left)) && both.iter().any(|c| close(c, &right)), "{both:?}");
    assert!(both.iter().all(|c| close(c, &left) || close(c, &right)), "{both:?}");
    assert!(area((0.1, 0.1), (0.9, 0.9), &both).unwrap().is_empty(), "nothing new the second time");

    // (a grid as fine as the pixels has points on the edge: their blend is not one of the colours)
    let edge = area((0.475, 0.1), (0.525, 0.9), &[]).unwrap();
    assert!(edge.iter().all(|c| close(c, &left) || close(c, &right)), "{edge:?}");

    let half = area((0.05, 0.1), (0.4, 0.9), &[]).unwrap();
    assert!(!half.is_empty() && half.iter().all(|c| close(c, &left)), "{half:?}");
    let past = area((0.6, -0.5), (1.8, 1.7), &[]).unwrap();
    assert!(!past.is_empty() && past.iter().all(|c| close(c, &right)), "clipped to the photo: {past:?}");
    assert!(area((1.2, 0.2), (1.6, 0.8), &[]).is_none(), "wholly outside");
}

#[test]
fn color_range_area_sampling_reads_coverage_at_the_masks_refine() {
    use crate::{Covered, color_range_sample, color_range_sample_area};
    use lightcraft_geom::Point;
    // two flat colours side by side, the right one a little off the left one
    let src = Rgb32f::from_fn(640, 64, |x, _| if x < 320 { [0.3, 0.05, 0.05] } else { [0.3, 0.07, 0.05] });
    let info = SourceInfo::default();
    let s = DevelopSettings::default();
    let req = RenderRequest::fit(640, 64);
    let left = color_range_sample(&src, &info, &s, &req, Point::new(0.2, 0.5)).unwrap();
    let right = color_range_sample(&src, &info, &s, &req, Point::new(0.8, 0.5)).unwrap();
    let apart = crate::masks::color_range_distance(left.map(|v| v as f32), right.map(|v| v as f32));
    // the right colour is selected fully at Refine 100 but not at Refine 0
    assert!(apart <= crate::masks::color_range_tolerance(100.0) * 0.5 && apart > crate::masks::color_range_tolerance(0.0) * 0.5, "{apart}");
    let on_right = |refine: f64| {
        color_range_sample_area(&src, &info, &s, &req, [Point::new(0.6, 0.1), Point::new(0.9, 0.9)], Covered { colors: &[left], refine }, 8).unwrap()
    };
    assert!(on_right(100.0).colors.is_empty(), "covered at Refine 100");
    assert!(!on_right(0.0).colors.is_empty(), "not covered at Refine 0");
}

#[test]
fn color_range_area_sampling_averages_nothing_outside_the_rectangle() {
    use crate::{Covered, color_range_sample, color_range_sample_area};
    use lightcraft_geom::Point;
    // two flat colours side by side, and a narrow rectangle in the left one, against the edge
    let src = Rgb32f::from_fn(640, 64, |x, _| if x < 320 { [0.3, 0.05, 0.05] } else { [0.05, 0.1, 0.35] });
    let info = SourceInfo::default();
    let s = DevelopSettings::default();
    let req = RenderRequest::fit(640, 64);
    let left = color_range_sample(&src, &info, &s, &req, Point::new(0.2, 0.5)).unwrap();
    let corners = [Point::new(316.5 / 640.0, 0.1), Point::new(319.5 / 640.0, 0.9)];
    let found = color_range_sample_area(&src, &info, &s, &req, corners, Covered { colors: &[], refine: 50.0 }, 8).unwrap();
    let close = |a: &[f64; 3]| crate::masks::color_range_distance(a.map(|v| v as f32), left.map(|v| v as f32)) < 0.001;
    assert!(!found.colors.is_empty() && found.colors.iter().all(close), "{found:?}");
}

#[test]
fn color_range_area_colours_select_what_they_stand_for() {
    use crate::{Covered, representative_colors};
    // shades 0.01 apart: one group, but further from its mean than Refine 0 selects (0.0075)
    let shade = |a: f64| [0.6, a, 0.0];
    let selects = |colors: &[[f64; 3]], p: &[f64; 3]| {
        colors
            .iter()
            .any(|c| crate::masks::color_range_distance(c.map(|v| v as f32), p.map(|v| v as f32)) <= crate::masks::color_range_tolerance(0.0) * 0.5)
    };
    for (shades, near) in [(vec![-0.01, 0.0, 0.01], vec![]), (vec![-0.01, 0.01], vec![shade(0.0)])] {
        let points: Vec<[f64; 3]> = shades.iter().flat_map(|a| [shade(*a); 20]).collect();
        let found = representative_colors(points.clone(), Covered { colors: &near, refine: 0.0 }, 8);
        let all: Vec<[f64; 3]> = near.iter().chain(&found.colors).copied().collect();
        assert!(points.iter().all(|p| selects(&all, p)), "{shades:?}: {found:?}");
    }
}

#[test]
fn color_range_area_sampling_says_what_it_left_out() {
    use crate::{Covered, color_range_sample_area};
    use lightcraft_geom::Point;
    // a large flat area with a small bird (under 5 %) and a second large colour
    let src = Rgb32f::from_fn(640, 64, |x, _| match x {
        0..=299 => [0.3, 0.05, 0.05],
        300..=319 => [0.05, 0.3, 0.05],
        _ => [0.05, 0.1, 0.35],
    });
    let info = SourceInfo::default();
    let s = DevelopSettings::default();
    let req = RenderRequest::fit(640, 64);
    let area = |near: &[[f64; 3]], max: usize| {
        color_range_sample_area(&src, &info, &s, &req, [Point::new(0.0, 0.0), Point::new(1.0, 1.0)], Covered { colors: near, refine: 50.0 }, max)
            .unwrap()
    };
    let all = area(&[], 8);
    assert!(all.colors.len() >= 2 && !all.capped, "{all:?}");
    let capped = area(&[], 1);
    assert!(capped.colors.len() == 1 && capped.capped, "{capped:?}");
    // with the two large colours already sampled, the speck is left out, and says so
    let big: Vec<[f64; 3]> = all.colors.iter().take(2).copied().collect();
    let rest = area(&big, 8);
    assert!(rest.colors.is_empty() && rest.specks && !rest.capped, "{rest:?}");
    // with the speck sampled too, there is nothing left out
    let green = crate::color_range_sample(&src, &info, &s, &req, Point::new(0.49, 0.5)).unwrap();
    let near: Vec<[f64; 3]> = all.colors.iter().copied().chain([green]).collect();
    let covered = area(&near, 8);
    assert!(covered.colors.is_empty() && !covered.specks, "{covered:?}");
}
