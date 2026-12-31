//! Process V46 Clarity (`clarity.rs`): what holds whatever its numbers are.

use std::sync::Arc;

use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, Process, RedEye, Spot, SpotMode, WbMode};
use lightcraft_geom::{Point, Rect};
use lightcraft_raster::{Rgb32f, Rgba8};

use crate::clarity::STRIDE;
use crate::{RenderRequest, SourceInfo, StageCache, plan, plan_shared, render, render_cached};

const W: usize = 480;
const H: usize = 320;

fn scene() -> Rgb32f {
    lightcraft_scenes::demo_library()[0].render(W, H)
}

fn settings(clarity: f64) -> DevelopSettings {
    let mut s = DevelopSettings { process: Process::V46.version(), ..Default::default() };
    s.effects.clarity = clarity;
    s
}

/// [`settings`] with a mask over the whole picture at `local` Clarity.
fn masked(global: f64, local: f64) -> DevelopSettings {
    let mut s = settings(global);
    let shape = MaskShape::Linear { start: Point::new(1.8, 0.5), end: Point::new(1.9, 0.5) };
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
        adjust: LocalAdjustments { clarity: local, ..Default::default() },
        ..Default::default()
    });
    s
}

fn shot(src: &Rgb32f, raw: bool, s: &DevelopSettings, w: usize, h: usize) -> Rgba8 {
    render(src, &SourceInfo { raw, ..Default::default() }, s, &RenderRequest::fit(w, h)).image
}

/// Largest and mean difference of the green channel.
fn differ(a: &Rgba8, b: &Rgba8) -> (u8, f64) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let d = || a.data.iter().zip(&b.data).map(|(a, b)| a[1].abs_diff(b[1]));
    (d().max().unwrap_or(0), d().map(f64::from).sum::<f64>() / a.data.len() as f64)
}

/// Mean difference between horizontal neighbours.
fn roughness(p: &Rgba8) -> f64 {
    let steps = p.data.chunks_exact(p.width).flat_map(|row| row.windows(2).map(|w| f64::from(w[0][1].abs_diff(w[1][1]))));
    steps.sum::<f64>() / p.data.len() as f64
}

#[test]
fn one_tone_stays_as_it_is_and_odd_sources_render() {
    for (w, h) in [(1, 1), (1, 90), (300, 2), (64, 48)] {
        for raw in [false, true] {
            for v in [0.0, 0.02, 0.18, 1.0, 3.0] {
                let src = Rgb32f::from_fn(w, h, |_, _| [v, v * 0.7, v * 0.4]);
                let plain = shot(&src, raw, &settings(0.0), w, h);
                for c in [-100.0, 100.0] {
                    assert_eq!(shot(&src, raw, &settings(c), w, h), plain, "{w}×{h} of {v}, raw {raw}, Clarity {c}");
                }
            }
            // black, white and samples no decoder should give, side by side
            let odd = [0.0, 1.0, -0.5, f32::NAN, f32::INFINITY, 1e-30, 60.0];
            let src = Rgb32f::from_fn(w, h, |x, y| [odd[(x + 3 * y) % odd.len()]; 3]);
            for c in [-100.0, 100.0] {
                assert_eq!(shot(&src, raw, &settings(c), w, h).data.len(), w * h);
            }
        }
    }
}

#[test]
fn positive_strengthens_detail_and_negative_softens_it() {
    let src = scene();
    for raw in [false, true] {
        let [soft, softer, plain, crisp, crisper] = [-50.0, -100.0, 0.0, 50.0, 100.0].map(|c| roughness(&shot(&src, raw, &settings(c), W, H)));
        assert!(softer < soft && soft < plain && plain < crisp && crisp < crisper, "raw {raw}: {softer} {soft} {plain} {crisp} {crisper}");
    }
}

#[test]
fn a_crop_a_flip_and_a_preview_show_the_whole_pictures_clarity() {
    let src = scene();
    let plain = shot(&src, true, &settings(0.0), W, H);
    let plain_preview = shot(&src, true, &settings(0.0), W / 4, H / 4);
    // the green channel's mean over the preview pixel `x, y`
    let mean = |p: &Rgba8, x: usize, y: usize| (0..16).map(|i| f64::from(p.get(4 * x + i % 4, 4 * y + i / 4)[1])).sum::<f64>() / 16.0;
    for c in [-100.0, 100.0] {
        let whole = shot(&src, true, &settings(c), W, H);

        // the darker half only: its own tones would give another range and mean
        let mut s = settings(c);
        s.crop.geometry.rect = Rect::new(0.0, 0.5, 0.5, 1.0);
        s.crop.flip_h = true;
        let crop = shot(&src, true, &s, W / 2, H / 2);
        let same = Rgba8::from_fn(W / 2, H / 2, |x, y| whole.get(W / 2 - 1 - x, y + H / 2));
        assert!(differ(&crop, &same).0 <= 2, "Clarity {c}, crop: {:?}", differ(&crop, &same));

        let preview = shot(&src, true, &settings(c), W / 4, H / 4);
        let (mut change, mut off) = (0.0, 0.0);
        for (x, y) in (0..H / 4).flat_map(|y| (0..W / 4).map(move |x| (x, y))) {
            let there = mean(&whole, x, y) - mean(&plain, x, y);
            let here = f64::from(preview.get(x, y)[1]) - f64::from(plain_preview.get(x, y)[1]);
            change += there.abs();
            off += (here - there).abs();
        }
        assert!(off < change / 3.0, "Clarity {c}, the preview's change is {off} off the picture's {change}");
    }
}

#[test]
fn a_mask_scales_the_whole_pictures_clarity() {
    let src = scene();
    let at = |s: &DevelopSettings| shot(&src, true, s, W, H);
    for c in [-100.0, -50.0, 50.0, 100.0] {
        assert_eq!(at(&masked(0.0, c)), at(&settings(c)), "a mask over everything is the slider at {c}");
        assert_eq!(at(&masked(c, c)), at(&settings((2.0 * c).clamp(-100.0, 100.0))), "both add up, to 100 at most: {c}");
    }
    assert_eq!(at(&masked(60.0, -60.0)), at(&settings(0.0)), "opposite amounts cancel");
}

#[test]
fn what_comes_after_clarity_leaves_its_map_alone() {
    let src = scene();
    let info = SourceInfo { raw: true, ..Default::default() };
    let map = |s: &DevelopSettings, side: usize| plan(&src, &info, s, &RenderRequest::fit(side, side)).clarity;
    let first = map(&settings(40.0), 200).expect("Clarity needs a map");
    let mut s = settings(-90.0);
    s.light.exposure = 2.0;
    s.light.highlights = -50.0;
    s.crop.geometry.rect = Rect::new(0.2, 0.2, 0.6, 0.6);
    let again = map(&s, 400).expect("Clarity needs a map");
    assert!(first == again, "Exposure, tone, crop and size come after it");
    s.wb.mode = WbMode::Custom;
    s.wb.temp = 3200.0;
    let warm = map(&s, 400).expect("Clarity needs a map");
    assert!(first != warm, "white balance comes before it");
    assert!(map(&settings(0.0), 200).is_none() && map(&masked(0.0, 0.0), 200).is_none(), "no Clarity, no map");
}

#[test]
fn an_edited_picture_gets_a_map_of_its_own() {
    // one tone, which needs no map, and then a square of another that no quick look at a few pixels is sure to meet
    let edit = |img: &mut Rgb32f| (0..32 * 32).for_each(|i| img.set(200 + i % 32, 200 + i / 32, [0.5; 3]));
    let (info, s, req) = (SourceInfo::default(), settings(80.0), RenderRequest::fit(512, 512));
    let mut own = Rgb32f::filled(512, 512, [0.1; 3]);
    assert!(plan(&own, &info, &s, &req).clarity.is_none());
    edit(&mut own);
    assert!(plan(&own, &info, &s, &req).clarity.is_some(), "a borrowed picture is measured each time");

    let mut shared = Arc::new(Rgb32f::filled(512, 512, [0.1; 3]));
    assert!(plan_shared(&shared, &info, &s, &req).clarity.is_none());
    edit(Arc::make_mut(&mut shared)); // (the same pixels in memory, edited)
    let map = || plan_shared(&shared, &info, &s, &req).clarity.expect("the square needs a map");
    assert!(Arc::ptr_eq(&map(), &map()), "the same picture's map is reused");
}

#[test]
fn a_removed_object_stays_removed() {
    // gray with a band of another tone, so that the repaired picture still needs a map
    let picture = |object: f32| {
        Rgb32f::from_fn(512, 512, |x, y| {
            let on = (240..272).contains(&x) && (240..272).contains(&y);
            [if on {
                object
            } else if y >= 448 {
                0.05
            } else {
                0.18
            }; 3]
        })
    };
    let (info, req) = (SourceInfo::default(), RenderRequest::fit(512, 512));
    let clean = picture(0.18);
    let clone = Spot {
        mode: SpotMode::Clone,
        points: vec![Point::new(0.5, 0.5)],
        size: 32.0 / 512.0,
        feather: 0.0,
        source_offset: Some(Point::new(0.25, 0.0)),
        ..Default::default()
    };
    for amount in [-100.0, 100.0] {
        let object = Arc::new(picture(1.0));
        let mut s = settings(amount);
        let expected = render(&clean, &info, &s, &req).image;
        // its map without the repair is in the cache when the repair is made
        assert!(plan_shared(&object, &info, &s, &req).clarity.is_some());
        s.spots = vec![clone.clone()];
        assert!(render(&object, &info, &s, &req).image == expected, "measured anew, Clarity {amount}");
        assert!(render_cached(&object, &info, &s, &req, &StageCache::default()).image == expected, "after the unrepaired map, Clarity {amount}");
    }
}

#[test]
fn a_corrected_eye_does_not_shine_again() {
    // Pet Eye turns both glows equally dark, so Clarity can't tell them apart
    let picture = |glow: f32| Rgb32f::from_fn(512, 512, |x, y| [if (x as f32 - 255.5).hypot(y as f32 - 255.5) < 20.0 { glow } else { 0.1 }; 3]);
    let mut s = settings(-100.0);
    s.red_eye = vec![RedEye { rx: 0.06, ry: 0.06, pet: true, ..Default::default() }];
    let centre = |glow| shot(&picture(glow), false, &s, 512, 512).get(256, 256);
    assert_eq!(centre(0.5), centre(1.0));
}

#[test]
fn a_large_step_shrinks_at_the_coarser_levels_and_a_small_one_grows() {
    // two flat halves far apart in tone, the lighter one with a step of its own that is small against that
    let src = Rgb32f::from_fn(512, 256, |x, _| [[0.01, 0.01, 0.4, 0.5][x / 128]; 3]);
    let map = plan(&src, &SourceInfo::default(), &settings(100.0), &RenderRequest::fit(512, 256)).clarity.expect("Clarity needs a map");
    let coarse = |x: usize| map.cells[(128 * map.width + x) * STRIDE];
    let (dark, light) = (coarse(248), coarse(263));
    assert!(dark > 0.0 && light < 0.0, "the large step's sides move together: {dark} {light}");
    let (below, above) = (coarse(380), coarse(387));
    assert!(above > below, "the small step's sides move apart: {below} {above}");
}

#[test]
fn nearly_equal_dark_places_do_not_take_turns() {
    // a dark square on a light ground, and one on a darker ground with faint bars twice as wide as the cells: how dark
    // its darkest cell is, and so which square has the darkest of all, turns on where the bars fall on the cells
    // (as large as the map, whose cells are 8 px)
    let (w, h) = (512, 344);
    let picture = |shift: usize| {
        Rgb32f::from_fn(w, h, |x, y| {
            let x = x + shift;
            let square = |x0: usize| (x0..x0 + 64).contains(&x) && (120..184).contains(&y);
            let v = if square(88) {
                0.0100
            } else if square(328) {
                [0.0098, 0.0104][x / 8 % 2]
            } else if x < w / 2 {
                0.6
            } else {
                0.05
            };
            [v; 3]
        })
    };
    // the mean level inside the first square
    let level = |shift: usize| {
        let p = shot(&picture(shift), false, &settings(100.0), w, h);
        (0..256).map(|i| f64::from(p.get(112 - shift + i % 16, 144 + i / 16)[1])).sum::<f64>() / 256.0
    };
    let still = level(0);
    for shift in 1..8 {
        let moved = level(shift);
        assert!((moved - still).abs() < still / 8.0, "moved by {shift} px: {moved}, not {still}");
    }
}
