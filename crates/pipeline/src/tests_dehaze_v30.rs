//! V30 Dehaze integration tests adapted from Matthew James Sivak's LightCraft PR #1286 (7988b8bd04).

use std::sync::Arc;

use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, Process};
use lightcraft_geom::Point;
use lightcraft_raster::{Rgb32f, Rgba8};
use lightcraft_scenes::haze::{black_pct, grey_lch, halo_widths, hue_diff, luminance_percentiles};
use lightcraft_scenes::hazy_valley;

use crate::{DeepImage, DeepSamples, OutputDepth, PixelWindow, RenderRequest, SourceInfo, StageCache, render, render_cached};

fn settings(process: Process, amount: f64) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
    s.effects.dehaze = amount;
    s
}

fn shot(src: &Rgb32f, amount: f64, req: &RenderRequest) -> Rgba8 {
    render(src, &SourceInfo::default(), &settings(Process::V30, amount), req).image
}

fn gradient(start: f64, end: f64, amount: f64) -> Mask {
    Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, start), end: Point::new(0.5, end) },
        }],
        adjust: LocalAdjustments { dehaze: amount, ..Default::default() },
        ..Default::default()
    }
}

fn diff(a: &Rgba8, b: &Rgba8) -> (u8, f64) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let diffs = a.data.iter().zip(&b.data).flat_map(|(p, q)| (0..3).map(move |i| p[i].abs_diff(q[i])));
    let (max, sum) = diffs.fold((0, 0u64), |(max, sum), d| (max.max(d), sum + u64::from(d)));
    (max, sum as f64 / (3 * a.data.len().max(1)) as f64)
}

#[test]
fn valley_dehaze_limits_exposure_loss_clipping_and_halos() {
    let src = hazy_valley(600, 400);
    let req = RenderRequest::fit(src.width, src.height);
    let base = shot(&src, 0.0, &req);
    let [before] = luminance_percentiles(&base, [50]);
    let black_before = black_pct(&base);
    let (dark_before, bright_before) = halo_widths(&base);
    let [_, chroma_before, hue_before] = grey_lch(&base);

    for (amount, max_loss, max_black) in [(25.0, 0.2, 1.0), (50.0, 0.5, 3.0), (100.0, 0.9, 8.0)] {
        let img = shot(&src, amount, &req);
        let [after] = luminance_percentiles(&img, [50]);
        let ev = (after / before).log2();
        let black = black_pct(&img) - black_before;
        let (dark, bright) = halo_widths(&img);
        let [_, chroma, hue] = grey_lch(&img);
        // Hue angles near gray are noisy. Measure the hue change in CIELAB units at common chroma.
        let hue_shift = 2.0 * chroma.min(chroma_before) * (0.5 * hue_diff(hue, hue_before).to_radians()).sin().abs();
        assert!(ev >= -max_loss, "+{amount}: {ev:+.2} EV");
        assert!(black <= max_black, "+{amount}: {black:+.2} percentage points clipped to black");
        assert!(dark <= dark_before + 2.0 && bright <= bright_before + 2.0, "+{amount}: halo {dark:.1}px dark, {bright:.1}px bright");
        assert!(hue_shift <= 2.0, "+{amount}: grey patch hue shift {hue_shift:.2} CIELAB units");
    }
}

#[test]
fn negative_dehaze_lifts_low_key_shadows_with_or_without_a_veil() {
    let (w, h) = (180, 120);
    let req = RenderRequest::fit(w, h);
    // A low-key scene with a dim highlight and textured foreground. Add an even veil to make
    // a second exposure of the same scene, with raised shadows and lower contrast.
    for veil in [0.0, 0.025] {
        let src = Rgb32f::from_fn(w, h, |x, y| {
            let value = if y < h / 3 {
                0.16
            } else if (x / 8 + y / 8).is_multiple_of(2) {
                0.003
            } else {
                0.02
            };
            [value * (1.0 - veil) + veil; 3]
        });
        let shadow = |amount| luminance_percentiles(&shot(&src, amount, &req), [5])[0];
        let [base, half, full] = [0.0, -50.0, -100.0].map(shadow);
        let legacy = render(&src, &SourceInfo::default(), &settings(Process::V28, -100.0), &req);
        let [old] = luminance_percentiles(&legacy.image, [5]);
        assert!(full < old, "input veil {veil}: shadows lifted to {full:.5} vs {old:.5} in V28");
        assert!(base < half && half < full, "input veil {veil}: shadows {base:.5} → {half:.5} → {full:.5}");
    }
}

#[test]
fn flat_grey_has_no_haze_to_remove() {
    let req = RenderRequest::fit(80, 60);
    for level in [0.03, 0.18, 0.6] {
        let src = Rgb32f::filled(80, 60, [level; 3]);
        let base = shot(&src, 0.0, &req);
        for amount in [25.0, 100.0] {
            let (max, _) = diff(&base, &shot(&src, amount, &req));
            assert!(max <= 1, "flat grey {level}, +{amount}: {max} levels of change");
        }
    }
}

#[test]
fn negative_dehaze_keeps_true_black_in_v30_and_preserves_the_v28_veil() {
    let src = Rgb32f::from_fn(96, 64, |x, _| [if x < 72 { 0.0 } else { 0.8 }; 3]);
    let req = RenderRequest::fit(src.width, src.height);
    let base = shot(&src, 0.0, &req);
    let blacks = |img: &Rgba8| img.crop(0, 0, 72, 64);
    assert_eq!(blacks(&shot(&src, -100.0, &req)), blacks(&base));
    let legacy = render(&src, &SourceInfo::default(), &settings(Process::V28, -100.0), &req).image;
    assert!(black_pct(&blacks(&legacy)) < black_pct(&blacks(&base)), "V28 keeps its baked-in veil in the darkest tones");
}

#[test]
fn hostile_pixels_do_not_poison_finite_neighbours() {
    let src = Rgb32f::from_fn(96, 64, |x, y| match (x + 3 * y) % 7 {
        0 => [f32::NAN, 0.2, 0.1],
        1 => [f32::INFINITY, 0.5, 0.5],
        2 => [-1.0, 0.0, 0.0],
        3 => [0.0; 3],
        _ => [0.3, 0.32, 0.36],
    });
    let req = RenderRequest { depth: OutputDepth::F32Linear, ..RenderRequest::fit(src.width, src.height) };
    for amount in [-100.0, 100.0] {
        let rendered = render(&src, &SourceInfo::default(), &settings(Process::V30, amount), &req);
        let Some(DeepImage { samples: DeepSamples::F32(samples), .. }) = rendered.deep else { panic!("expected float output") };
        assert_eq!(samples.len(), src.data.len() * 3);
        for (i, p) in samples.as_chunks::<3>().0.iter().enumerate() {
            if src.data[i].iter().all(|v| v.is_finite()) {
                assert!(p.iter().all(|v| v.is_finite()), "Dehaze {amount}, pixel {i}: {p:?}");
            }
        }
    }
}

#[test]
fn switching_from_v28_and_back_preserves_saved_dehaze() {
    let src = Arc::new(hazy_valley(240, 160));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(src.width, src.height);
    let cache = StageCache::default();
    let fresh = |process, amount| render(&src, &info, &settings(process, amount), &req).image;
    assert_eq!(fresh(Process::V28, 0.0), fresh(Process::V30, 0.0));

    let saved = settings(Process::V28, 65.0);
    let before = fresh(Process::V28, saved.effects.dehaze);
    // The reserved number between V28 and V30 must never opt an existing photo into V30.
    let reserved = DevelopSettings { process: lightcraft_develop::ProcessVersion(29), ..saved.clone() };
    assert_eq!(render(&src, &info, &reserved, &req).image, before);
    assert_eq!(render_cached(&src, &info, &saved, &req, &cache).image, before);
    let updated = settings(Process::V30, saved.effects.dehaze);
    let new = render_cached(&src, &info, &updated, &req, &cache).image;
    assert_eq!(new, fresh(Process::V30, saved.effects.dehaze));
    assert_ne!(new, before, "upgrading an active Dehaze should change the rendering");
    assert_eq!(render_cached(&src, &info, &saved, &req, &cache).image, before);
}

#[test]
fn window_matches_the_whole_render_with_global_and_masked_dehaze() {
    let src = hazy_valley(240, 160);
    let info = SourceInfo::default();
    let full = RenderRequest::fit(480, 320);
    let win = PixelWindow { x: 230, y: 145, w: 150, h: 130 };
    let window = RenderRequest { window: Some(win), ..full };
    for (amount, local) in [(-100.0, 0.0), (50.0, 0.0), (0.0, 100.0)] {
        let mut s = settings(Process::V30, amount);
        if local != 0.0 {
            s.masks.push(gradient(0.55, 0.8, local));
        }
        let whole = render(&src, &info, &s, &full).image.crop(win.x, win.y, win.w, win.h);
        let part = render(&src, &info, &s, &window).image;
        let (max, mean) = diff(&whole, &part);
        assert!(max <= 3 && mean <= 1.0, "Dehaze {amount}, mask {local}: max {max}, mean {mean:.3}");
    }
}

#[test]
fn dehaze_masks_add_to_the_slider_and_leave_unselected_pixels_alone() {
    let src = hazy_valley(240, 160);
    let req = RenderRequest::fit(src.width, src.height);
    let info = SourceInfo::default();
    let masked = |global, local, start, end| {
        let mut s = settings(Process::V30, global);
        s.masks.push(gradient(start, end, local));
        render(&src, &info, &s, &req).image
    };
    for (global, local, total) in [(0.0, 60.0, 60.0), (-30.0, 80.0, 50.0), (80.0, 60.0, 100.0), (-80.0, -60.0, -100.0)] {
        let actual = masked(global, local, 3.0, 4.0);
        let expected = shot(&src, total, &req);
        let (max, _) = diff(&actual, &expected);
        assert!(max <= 1, "global {global}, local {local}, expected {total}: {max} levels of difference");
    }

    let part = masked(0.0, 100.0, 0.55, 0.65);
    let base = shot(&src, 0.0, &req);
    let crop = |img: &Rgba8, y| img.crop(0, y, img.width, 16);
    assert_ne!(crop(&part, 72), crop(&base, 72), "selected ridge");
    assert_eq!(crop(&part, 112), crop(&base, 112), "unselected foreground");
}

fn airlight_of(src: &Rgb32f) -> [f32; 3] {
    let s = settings(Process::V30, 50.0);
    let frame = crate::geometry::Frame::new(src.width, src.height, &s, false);
    crate::haze::for_frame(src.into(), &SourceInfo::default(), &s, &frame).air
}

// A map is kept by its photo's buffer: `optics::fingerprint` does not see this bright patch (on 64-bit targets).
#[test]
fn a_photo_changed_in_place_gets_a_haze_map_of_its_own() {
    let mut photo = std::sync::Arc::new(Rgb32f::from_fn(384, 384, |x, _| [0.02 + 0.0002 * x as f32; 3]));
    let s = settings(Process::V30, 100.0);
    let (info, req) = (SourceInfo::default(), RenderRequest::fit(384, 384));
    let before = render(&photo, &info, &s, &req).image;
    let pixels = std::sync::Arc::make_mut(&mut photo);
    for (i, p) in pixels.data.iter_mut().enumerate() {
        if (40..80).contains(&(i % 384)) && (16..56).contains(&(i / 384)) {
            *p = [0.9; 3];
        }
    }
    let after = render(&photo, &info, &s, &req).image;
    assert!(before.crop(200, 200, 100, 100) != after.crop(200, 200, 100, 100));
    assert!(after == render(&*photo, &info, &s, &req).image);
}

// A clipped area wider than the skipped share must not set the airlight, also when it is uneven or
// the proxy is a non-integer downscale of the frame with thin dark detail against the clipped area.
#[test]
fn clipped_highlights_wider_than_the_skipped_share_do_not_set_the_airlight() {
    for (w, h, branches, uneven) in [(100, 100, false, false), (100, 100, false, true), (1100, 800, false, false), (1100, 800, true, false)] {
        let src = Rgb32f::from_fn(w, h, |x, y| {
            if y >= h / 2 {
                [0.2 + 0.1 * x as f32 / w as f32, 0.25, 0.3]
            } else if branches && x % 97 < 4 {
                [0.02; 3]
            } else if uneven && (x + y) % 2 == 0 {
                // One 8-bit level below white.
                [0.991; 3]
            } else {
                [1.0; 3]
            }
        });
        let air = airlight_of(&src);
        assert!(air.iter().all(|c| *c < 0.9), "{w}x{h}, branches {branches}, uneven {uneven}: airlight {air:?} follows the clipped area");
    }
}

#[test]
fn a_flat_image_keeps_all_its_pixels_for_the_airlight() {
    let air = airlight_of(&Rgb32f::filled(40, 40, [0.36; 3]));
    assert!(air.iter().all(|c| (*c - 0.6).abs() < 1e-3), "airlight {air:?}");
}

#[test]
fn a_few_dark_pixels_do_not_set_the_airlight_of_a_flat_image() {
    for dark in [1, 500] {
        let src = Rgb32f::from_fn(100, 100, |x, y| if y * 100 + x < dark { [0.01; 3] } else { [0.36; 3] });
        let air = airlight_of(&src);
        assert!(air.iter().all(|c| (*c - 0.6).abs() < 1e-3), "{dark} dark pixels: airlight {air:?}");
    }
}
