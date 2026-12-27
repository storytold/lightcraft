//! Defringe, spots and red eye on the signed samples process V19 keeps through RAW joint colour
//! noise reduction (#840): they now run before the clamp to black, on a deep shadow whose noise
//! dips below zero.

use crate::{RenderRequest, SourceInfo, local, plan};
use lightcraft_develop::{DevelopSettings, Process, RedEye, Spot, SpotMode};
use lightcraft_geom::Point;
use lightcraft_raster::Rgb32f;

const N: usize = 256;

/// Deterministic standard normal samples (xorshift + Box-Muller).
struct Rng(u64);

impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn normal(&mut self) -> f32 {
        let (u, v) = (self.uniform(), self.uniform());
        (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
    }
}

/// A raw's deep shadow (0.006, noise σ 0.01 per channel: about a quarter of the samples below zero)
/// with a bright square edged by a purple fringe (top left) and a red pupil in a dark iris (bottom left).
fn scene() -> Rgb32f {
    let rng = std::cell::RefCell::new(Rng(0x2598_0840));
    Rgb32f::from_fn(N, N, |x, y| {
        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
        let base = if (32..96).contains(&x) && (32..96).contains(&y) {
            [0.6; 3]
        } else if (29..99).contains(&x) && (29..99).contains(&y) {
            [0.06, 0.01, 0.09]
        } else if (fx - 60.0).hypot(fy - 200.0) < 6.0 {
            [0.3, 0.02, 0.02]
        } else {
            [0.006; 3]
        };
        base.map(|v| v + 0.01 * rng.borrow_mut().normal())
    })
}

fn settings() -> DevelopSettings {
    let mut s = DevelopSettings { process: Process::V19.version(), ..Default::default() };
    s.detail.nr_color = 100.0;
    s.detail.sharpen_amount = 0.0;
    s
}

fn spot(mode: SpotMode) -> Spot {
    let n = N as f64;
    Spot {
        mode,
        points: vec![Point::new(176.0 / n, 176.0 / n)],
        size: 20.0 / n,
        feather: 30.0,
        opacity: 100.0,
        // (Remove picks its own source)
        source_offset: (mode != SpotMode::Remove).then(|| Point::new(0.0, -80.0 / n)),
    }
}

/// Every retouch that runs between the white balance and noise reduction, one at a time.
fn cases() -> Vec<(&'static str, DevelopSettings)> {
    let mut out = Vec::new();
    let mut s = settings();
    s.optics.defringe_purple_amount = 20.0;
    s.optics.defringe_purple_hue_lo = 0.0;
    s.optics.defringe_purple_hue_hi = 100.0;
    s.optics.defringe_green_amount = 20.0;
    s.optics.defringe_green_hue_lo = 0.0;
    s.optics.defringe_green_hue_hi = 100.0;
    out.push(("defringe", s));
    for (name, mode) in [("remove", SpotMode::Remove), ("heal", SpotMode::Heal), ("clone", SpotMode::Clone), ("fill", SpotMode::Fill)] {
        out.push((name, DevelopSettings { spots: vec![spot(mode)], ..settings() }));
    }
    for (name, pet) in [("red eye", false), ("pet eye", true)] {
        let eye = RedEye {
            center: Point::new(60.0 / N as f64, 200.0 / N as f64),
            rx: 10.0 / N as f64,
            ry: 10.0 / N as f64,
            pupil_size: 50.0,
            darken: 50.0,
            pet,
            catchlight: pet.then_some(Point::new(0.3, -0.3)),
        };
        out.push((name, DevelopSettings { red_eye: vec![eye], ..settings() }));
    }
    out
}

/// `src` through the scene-linear stage (white balance, defringe, spots, red eye), and then through
/// noise reduction and the clamp to black: signed (V19's order) or clamped at the white balance as
/// before V19.
fn linear(src: &Rgb32f, s: &DevelopSettings, signed: bool) -> (Rgb32f, Rgb32f) {
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut p = plan(src, &info, s, &RenderRequest::fit(N, N));
    assert!(p.signed_nr, "V19 keeps the RAW's signed samples");
    let black = crate::black_noise(src, &info, &p);
    let red = p.eyes.iter().any(|e| !e.pet);
    assert_eq!(black.is_some(), !s.spots.is_empty() || red, "the noise at black is measured for the spots and red (not pet) eyes");
    p.signed_nr = signed;
    let mut img = src.clone();
    crate::lin_cpu(&mut img, &info, &p, black);
    let retouched = img.clone();
    local::denoise(&mut img, s, p.detail_scale, None);
    local::clamp_after_nr(&mut img);
    (retouched, img)
}

fn mean_in(img: &Rgb32f, inside: impl Fn(f32) -> bool) -> [f64; 3] {
    let mut sum = [0f64; 3];
    let mut n = 0usize;
    for y in 0..img.height {
        for x in 0..img.width {
            if inside((x as f32 + 0.5 - 176.0).hypot(y as f32 + 0.5 - 176.0)) {
                n += 1;
                for (s, v) in sum.iter_mut().zip(img.get(x, y)) {
                    *s += f64::from(v);
                }
            }
        }
    }
    sum.map(|s| s / n as f64)
}

/// On signed input every stage gives finite pixels with no sign-induced blow-up: the retouched image
/// stays within the input's range (below zero only as far as the noise went), and after noise
/// reduction and the clamp it is finite, nonnegative and as bright as with the clamp first.
#[test]
fn retouch_stages_stay_finite_and_bounded_on_signed_shadows() {
    let src = scene();
    let (lo, hi) = src.data.iter().flatten().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
    assert!(lo < -0.02, "the scene has signed noise: {lo}");
    for (name, s) in cases() {
        let (retouched, out) = linear(&src, &s, true);
        let (_, before) = linear(&src, &s, false);
        for v in retouched.data.iter().flatten() {
            assert!(v.is_finite() && *v >= lo - 1e-6 && *v <= hi.max(0.9) + 1e-6, "{name}: retouched {v} outside {lo}..{hi}");
        }
        assert!(out.data.iter().flatten().all(|v| v.is_finite() && *v >= 0.0), "{name}: output not finite and nonnegative");
        let worst = out.data.iter().zip(&before.data).flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs())).fold(0f32, f32::max);
        // (the signed order only lowers what clamping lifted: the noise's spread, 0.01 here)
        assert!(worst < 0.05, "{name}: {worst} from the clamped-first order");
    }
}

/// Defringe reads the clamped colour and writes only nonnegative pixels, and red eye is a blend
/// of the pixel toward its own channels: clamping after them gives what clamping before them gave,
/// except where red eye's red gate reads a channel that only the sign made the largest (above the
/// noise at black: a red below it is left alone, #5638).
#[test]
fn defringe_and_red_eye_commute_with_the_clamp() {
    let src = scene();
    for (name, s) in cases().into_iter().filter(|(n, _)| !matches!(*n, "remove" | "heal" | "clone" | "fill")) {
        let (signed, _) = linear(&src, &s, true);
        let (clamped, _) = linear(&src, &s, false);
        let mut differ = 0;
        for (a, b) in signed.data.iter().zip(&clamped.data) {
            let a = a.map(|v| v.max(0.0));
            if a != *b {
                differ += 1;
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02), "{name}: {a:?} vs {b:?}");
            }
        }
        if name == "defringe" {
            assert_eq!(differ, 0, "defringe commutes with the clamp");
        }
    }
}

/// A spot in a deep shadow matches its surroundings after colour noise reduction: its pixels keep
/// their signed noise, like the shadow around it, instead of carrying the lift of noise clamped to
/// black into an otherwise unbiased shadow.
#[test]
fn spots_in_a_signed_shadow_match_their_surroundings() {
    let src = scene();
    for (name, s) in cases().into_iter().filter(|(n, _)| matches!(*n, "remove" | "heal" | "clone" | "fill")) {
        let (_, out) = linear(&src, &s, true);
        let inside = mean_in(&out, |d| d < 12.0);
        let around = mean_in(&out, |d| (30.0..50.0).contains(&d));
        for c in 0..3 {
            assert!((inside[c] - around[c]).abs() < 0.0015, "{name}: inside {inside:?}, around {around:?}");
        }
    }
}

/// The signed heal's log scale is the whole frame's noise at black, not anything in the spot's box:
/// one very negative sample in the source moves only the pixels it is copied to, not the heal around
/// them.
#[test]
fn one_outlier_does_not_move_the_heal() {
    let src = scene();
    let s = DevelopSettings { spots: vec![spot(SpotMode::Heal)], ..settings() };
    let mut odd = src.clone();
    // (the source pixel copied to the spot's centre: the heal's source is 80 pixels above it)
    odd.set(176, 96, [-0.5; 3]);
    let (a, _) = linear(&src, &s, true);
    let (b, _) = linear(&odd, &s, true);
    assert!(b.data.iter().flatten().all(|v| v.is_finite()));
    let ring = |img: &Rgb32f| mean_in(img, |d| (5.0..12.0).contains(&d));
    let (ma, mb) = (ring(&a), ring(&b));
    for c in 0..3 {
        assert!((ma[c] - mb[c]).abs() < 2e-4, "one sample moved the heal: {ma:?} vs {mb:?}");
    }
}

/// Luminance noise reduction on V19's signed samples (#2598 review). A deep-shadow pixel whose
/// signed luminance is below zero but whose blue is positive read as about 21 stops below black
/// in the filter's guide; the filter pulled it toward its neighbours and the gain multiplied its
/// blue into a speck brighter than the clamp-first order gave (0.0185 against 0.0100 at Luminance
/// 100). The guide is now the clamped pixel's, and that pixel keeps a gain of 1.
#[test]
fn luminance_nr_on_signed_shadows_makes_no_specks() {
    for (base, sd) in [(0.003f32, 0.0005f32), (0.01, 0.002)] {
        let rng = std::cell::RefCell::new(Rng(7));
        let mut src = Rgb32f::from_fn(N, N, |_, _| [base; 3].map(|v| v + sd * rng.borrow_mut().normal()));
        let odd = [-0.002, -0.001, 0.004];
        src.set(176, 176, odd);
        for (lum, contrast, col) in [(100.0, 0.0, 100.0), (100.0, 0.0, 25.0), (100.0, 50.0, 100.0), (50.0, 0.0, 100.0)] {
            let mut s = settings();
            s.detail.nr_luminance = lum;
            s.detail.nr_contrast = contrast;
            s.detail.nr_color = col;
            let (_, signed) = linear(&src, &s, true);
            let (_, before) = linear(&src, &s, false);
            let at = signed.get(176, 176);
            let case = format!("shadow {base} ± {sd}, Luminance {lum}, Contrast {contrast}, Color {col}");
            assert!(signed.data.iter().flatten().all(|v| v.is_finite() && *v >= 0.0), "{case}");
            assert!(at.iter().zip(odd).all(|(a, o)| *a <= o.max(0.0) + 1e-4), "{case}: {odd:?} became {at:?}");
            let top = |img: &Rgb32f| img.data.iter().flatten().fold(0f32, |m, v| m.max(*v));
            assert!(top(&signed) <= top(&before) + 1e-5, "{case}: brightest {} against {} with the clamp first", top(&signed), top(&before));
        }
    }
}

/// On nonnegative pixels (every process before V19) luminance noise reduction is the shared
/// developer's filter, bit for bit, whatever the guide's clamp and the gain's sign test.
#[test]
fn luminance_nr_on_nonnegative_pixels_is_unchanged() {
    let rng = std::cell::RefCell::new(Rng(11));
    let src = Rgb32f::from_fn(N, N, |x, _| [0.02 + 0.3 * (x as f32 / N as f32); 3].map(|v| (v + 0.01 * rng.borrow_mut().normal()).max(0.0)));
    for lum in [10.0, 60.0, 100.0] {
        let mut s = DevelopSettings { process: Process::V18.version(), ..Default::default() };
        s.detail.nr_luminance = lum;
        let (nr, _) = local::nr_params(&s, 1.0);
        let mut ours = src.clone();
        local::apply_luminance_nr(&mut ours, nr, 0.0);
        let mut shared = src.clone();
        local::apply_nr(&mut shared, nr, None);
        assert!(nr.is_some());
        assert!(ours.data == shared.data, "Luminance {lum}: the filter changed on nonnegative pixels");
    }
}

/// A Color Range pick in a dark, noisy neutral area is neutral, as the render shows it: the signed samples are
/// clamped to black after noise reduction, not before, which would leave the noise's colour in the pick (#5639).
#[test]
fn a_colour_range_pick_in_a_noisy_shadow_is_neutral() {
    let src = scene();
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(N, N);
    let s = settings();
    assert!(plan(&src, &info, &s, &req).signed_nr, "V19 keeps the RAW's signed samples");
    let chroma = |p: [f64; 3]| p[1].hypot(p[2]);
    let mut worst = 0f64;
    // points in the plain shadow, away from the square, the fringe and the pupil
    for (x, y) in [(200.0, 60.0), (160.0, 160.0), (220.0, 230.0), (130.0, 20.0)] {
        let at = lightcraft_geom::Point::new(x / N as f64, y / N as f64);
        let pick = crate::color_range_sample(&src, &info, &s, &req, at).unwrap();
        worst = worst.max(chroma(pick));
    }
    assert!(worst < 0.01, "a neutral shadow picks a tint: chroma {worst}");
}

/// The noise at black is measured before noise reduction, so moving only Luminance NR keeps the measurement a render
/// cached, while the white balance it is measured after does not (#5637).
#[test]
fn luminance_nr_alone_keeps_the_noise_at_black() {
    let src = scene();
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(N, N);
    let mut s = DevelopSettings { spots: vec![spot(SpotMode::Heal)], ..settings() };
    s.detail.nr_luminance = 20.0;
    let before = plan(&src, &info, &s, &req);
    assert!(before.signed_nr && crate::black_noise(&src, &info, &before).is_some(), "the heal works in the noise at black");

    for (control, change) in [("nr_luminance", 60.0), ("nr_detail", 80.0), ("nr_contrast", 40.0)] {
        let mut moved = s.clone();
        match control {
            "nr_luminance" => moved.detail.nr_luminance = change,
            "nr_detail" => moved.detail.nr_detail = change,
            _ => moved.detail.nr_contrast = change,
        }
        let after = plan(&src, &info, &moved, &req);
        assert_ne!(after.lin_key, before.lin_key, "{control}: the image is rendered again");
        assert_eq!(after.black_key, before.black_key, "{control}: the noise at black is kept");
    }
    let mut tungsten = s.clone();
    tungsten.wb.mode = lightcraft_develop::WbMode::Tungsten;
    assert_ne!(plan(&src, &info, &tungsten, &req).black_key, before.black_key, "the white balance is measured through");

    // it is measured before the retouching: moving a spot keeps it
    let moved = DevelopSettings { spots: vec![Spot { source_offset: Some(Point::new(-0.1, 0.05)), ..spot(SpotMode::Heal) }], ..s.clone() };
    let after = plan(&src, &info, &moved, &req);
    assert_ne!(after.lin_key, before.lin_key, "the moved spot is rendered again");
    assert_eq!(after.black_key, before.black_key, "the moved spot keeps the noise at black");

    // and a red eye's own controls keep it, while the first red eye takes it (a cached `None` isn't reused)
    let bare = DevelopSettings { spots: Vec::new(), ..s.clone() };
    let with_eye = |eye: RedEye| DevelopSettings { red_eye: vec![eye], ..bare.clone() };
    let one = with_eye(dark_eye());
    let eye = plan(&src, &info, &one, &req);
    assert!(crate::black_noise(&src, &info, &eye).is_some(), "measured for the red eye");
    let none = plan(&src, &info, &bare, &req).black_key;
    assert_ne!(eye.black_key, none, "the first red eye takes the measurement");
    let pet = with_eye(RedEye { pet: true, ..dark_eye() });
    assert_eq!(plan(&src, &info, &pet, &req).black_key, none, "a pet eye takes none");
    let n = N as f64;
    for (control, changed) in [
        ("darken", RedEye { darken: 90.0, ..dark_eye() }),
        ("pupil_size", RedEye { pupil_size: 80.0, ..dark_eye() }),
        ("ellipse", RedEye { center: Point::new(176.0 / n, 172.0 / n), rx: 30.0 / n, ..dark_eye() }),
    ] {
        let changed = with_eye(changed);
        let after = plan(&src, &info, &changed, &req);
        assert_ne!(after.lin_key, eye.lin_key, "{control}: the image is rendered again");
        assert_eq!(after.black_key, eye.black_key, "{control}: the noise at black is kept");
    }
}

/// A dark pupil (red `r` over green and blue at a tenth of it) in noise of deviation `sigma`, in a
/// dark iris and skin, or (`black`) in near-black noise.
fn dark_pupil(r: f32, sigma: f32, black: bool, seed: u64) -> Rgb32f {
    let rng = std::cell::RefCell::new(Rng(seed));
    Rgb32f::from_fn(N, N, |x, y| {
        let d = (x as f32 + 0.5 - 176.0).hypot(y as f32 + 0.5 - 176.0);
        let base = if d < 8.0 {
            [r, 0.1 * r, 0.1 * r]
        } else if black {
            [0.002; 3]
        } else if d < 16.0 {
            [0.01; 3]
        } else {
            [0.03, 0.022, 0.018]
        };
        base.map(|v| v + sigma * rng.borrow_mut().normal())
    })
}

fn dark_eye() -> RedEye {
    let n = N as f64;
    RedEye { center: Point::new(170.0 / n, 180.0 / n), rx: 24.0 / n, ry: 24.0 / n, darken: 50.0, ..Default::default() }
}

/// Red eye on the signed samples of a raw's deep shadow (#5638): a red at the level of the frame's
/// noise at black is noise, whatever green and blue are. Judged by red alone, `[0.001, -0.004,
/// -0.003]` scored four times redder than a pure red and was replaced by its own grey.
#[test]
fn a_red_at_the_noise_floor_is_not_red() {
    use crate::redeye::{EyeK, eye_pixel};
    let eyes = [EyeK { cx: 8.0, cy: 8.0, r: 6.0, darken: 0.5, pet: false, catchlight: None }];
    let odd = [0.001, -0.004, -0.003];
    assert_ne!(eye_pixel(odd, 8.0, 8.0, &eyes, 0.0), odd, "without a floor it counts as red");
    assert_eq!(eye_pixel(odd, 8.0, 8.0, &eyes, 0.004), odd);
    // a red standing above the floor is judged as without one: also a red outside the working gamut,
    // whose green is far below zero
    for c in [[0.2, -0.12, 0.0], [0.06, 0.004, -0.002], [0.3, 0.02, 0.02]] {
        let fixed = eye_pixel(c, 8.0, 8.0, &eyes, 0.004);
        assert_eq!(fixed, eye_pixel(c, 8.0, 8.0, &eyes, 0.0), "{c:?}");
        assert!(fixed[0] < 0.2 * c[0], "{c:?} corrected: {fixed:?}");
    }

    // through the render: red eye over a dark patch of noise and a dark pupil, no spots; the noise
    // at black is measured for red eye, and no pixel whose red is under a quarter of it is touched
    // (the detector finds the pupil at its own size, `the_pupil_is_found_above_the_noise`: the
    // correction is given a disc twice the pupil's, reaching the noise around it)
    let src = dark_pupil(0.012, 0.004, true, 0x5638_0002);
    let s = DevelopSettings { red_eye: vec![dark_eye()], ..settings() };
    let (plain, _) = linear(&src, &settings(), true);
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut p = plan(&src, &info, &s, &RenderRequest::fit(N, N));
    p.eyes = vec![EyeK { cx: 176.0, cy: 176.0, r: 16.0, ..p.eyes[0] }];
    let black = crate::black_noise(&src, &info, &p);
    let mut fixed = src.clone();
    crate::lin_cpu(&mut fixed, &info, &p, black);
    let black = black.unwrap_or(0.0);
    assert!(black > 0.001, "the noise at black is measured: {black}");
    let (mut low, mut witnesses, mut changed) = (0, 0, 0);
    for (i, (a, b)) in fixed.data.iter().zip(&plain.data).enumerate() {
        if b[0] <= 0.25 * black && b[1].max(b[2]) < b[0] {
            low += 1;
            assert_eq!(a, b, "a red at the noise floor counted as red");
            // a low red in the eye's reach that red eye corrects without the floor
            let (x, y) = ((i % N) as f32 + 0.5, (i / N) as f32 + 0.5);
            witnesses += usize::from(eye_pixel(*b, x, y, &p.eyes, 0.0) != *b);
        }
        changed += usize::from(a != b);
    }
    assert!(witnesses > 3 && changed > 100, "the eye reaches low reds ({witnesses} of {low}) and corrects the pupil ({changed})");
}

/// A dark pupil a few noise deviations above black is corrected about as well with the noise floor
/// as without it: only its reds at the noise level are left, so the red left in the pupil grows by
/// a few percent at most (judging green and blue by magnitude instead let it grow by a quarter to
/// two thirds).
#[test]
fn a_dark_red_eye_in_signed_noise_is_still_corrected() {
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut differ = 0;
    for (r, sigma) in [(0.008f32, 0.004f32), (0.012, 0.004), (0.015, 0.006), (0.02, 0.006), (0.03, 0.01), (0.06, 0.003), (0.01, 0.006)] {
        let src = dark_pupil(r, sigma, false, 0x5638_0001);
        let s = DevelopSettings { red_eye: vec![dark_eye()], ..settings() };
        let p = plan(&src, &info, &s, &RenderRequest::fit(N, N));
        let black = crate::black_noise(&src, &info, &p);
        assert!(black.is_some_and(|b| b > 0.5 * sigma), "{black:?}");
        let render = |black: Option<f32>| {
            let mut img = src.clone();
            crate::lin_cpu(&mut img, &info, &p, black);
            local::denoise(&mut img, &s, p.detail_scale, None);
            local::clamp_after_nr(&mut img);
            img
        };
        let (_, plain) = linear(&src, &settings(), true);
        let before = mean_in(&plain, |d| d < 6.0);
        let left = |img: &Rgb32f| {
            let after = mean_in(img, |d| d < 6.0);
            (after[0] - after[1]) / (before[0] - before[1])
        };
        let (floored, unfloored) = (render(black), render(None));
        differ += usize::from(floored.data != unfloored.data);
        let (with, without) = (left(&floored), left(&unfloored));
        assert!(with <= 1.05 * without, "r {r}, σ {sigma}: {with} of the red left, {without} without the floor");
    }
    assert!(differ > 0, "the floor leaves some pupil's reds");
}

/// A raw's linear patch: a 6 px pupil of colour `pupil` at `at` (pixels), in a dark iris and skin
/// (`iris`) or in near-black, all under noise of deviation 0.004, times `scale` (an exposure).
fn eye_in_noise(pupil: Option<((f32, f32), [f32; 3])>, iris: bool, scale: f32, seed: u64) -> Rgb32f {
    let rng = std::cell::RefCell::new(Rng(seed));
    Rgb32f::from_fn(N, N, |x, y| {
        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
        let base = match pupil {
            Some(((px, py), c)) if (fx - px).hypot(fy - py) < 6.0 => c,
            Some(((px, py), _)) if iris && (fx - px).hypot(fy - py) < 12.0 => [0.01; 3],
            _ if iris => [0.03, 0.022, 0.018],
            _ => [0.0; 3],
        };
        base.map(|v| scale * (v + 0.004 * rng.borrow_mut().normal()))
    })
}

/// The pupil red eye finds in `src` (centre and radius, in units of `src`'s width) rendered at
/// `size` with `s` (red eye added), on process V19 or (`!signed`) V18, as before.
fn found_with(src: &Rgb32f, s: &DevelopSettings, signed: bool, size: usize) -> ((f32, f32), f32) {
    let n = N as f64;
    let eye = RedEye { center: Point::new(176.0 / n, 176.0 / n), rx: 28.0 / n, ry: 28.0 / n, ..Default::default() };
    let mut s = DevelopSettings { red_eye: vec![eye], ..s.clone() };
    if !signed {
        s.process = Process::V18.version();
    }
    let info = SourceInfo { raw: true, ..Default::default() };
    let p = plan(src, &info, &s, &RenderRequest::fit(size, size));
    let k = N as f32 / p.w as f32;
    p.eyes.first().map_or(((0.0, 0.0), 0.0), |e| ((e.cx * k, e.cy * k), e.r * k))
}

fn found(src: &Rgb32f, signed: bool, size: usize) -> ((f32, f32), f32) {
    found_with(src, &settings(), signed, size)
}

fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// The pupil detector judges a red against the noise at black of the source it reads, as the
/// correction does against the frame's (#5638): on signed RAW samples, noise at black whose
/// channels sum to about zero scored far redder than a real pupil and pulled the pupil found
/// towards it. Synthetic linear patches: a real pupil alone, noise alone, both, a very dark pupil,
/// a scaled exposure.
#[test]
fn the_pupil_is_found_above_the_noise() {
    let pupil = (160.0, 176.0);
    let seed = 0x5638_1001;
    // a real pupil alone, in an iris: found where it was found before
    for c in [[0.3, 0.03, 0.03], [0.012, 0.0012, 0.0012]] {
        let src = eye_in_noise(Some(((170.0, 178.0), c)), true, 1.0, seed);
        let (with, without) = (found(&src, true, N), found(&src, false, N));
        assert!(dist(with.0, (170.0, 178.0)) < 2.5, "{c:?}: {with:?}");
        assert!(dist(with.0, without.0) < 1.0 && with.1 > 0.75 * without.1, "{c:?}: {with:?} against {without:?}");
    }
    // noise alone: nothing is found, as on a plain grey (the ellipse's centre and default size)
    let none = found(&Rgb32f::from_fn(N, N, |_, _| [0.2; 3]), true, N);
    let noise = eye_in_noise(None, false, 1.0, seed);
    assert_eq!(found(&noise, true, N), none, "noise alone is no pupil");
    assert_ne!(found(&noise, false, N), none, "the fixture's noise is taken for a pupil when judged by its sum");
    // both, and a very dark pupil, in near-black noise filling the rest of the ellipse
    for c in [[0.06, 0.006, 0.006], [0.02, 0.002, 0.002]] {
        let src = eye_in_noise(Some((pupil, c)), false, 1.0, seed);
        let (with, without) = (found(&src, true, N), found(&src, false, N));
        assert!(dist(with.0, pupil) < 2.0 && (with.1 - 6.0).abs() < 1.5, "{c:?}: {with:?}");
        assert!(dist(without.0, pupil) > 8.0, "{c:?}: the noise pulled the pupil without the floor: {without:?}");
        // the source is read signed with or without colour noise reduction
        let plain =
            found_with(&src, &DevelopSettings { detail: lightcraft_develop::Detail { nr_color: 0.0, ..settings().detail }, ..settings() }, true, N);
        assert_eq!(plain, with, "{c:?} without colour noise reduction");
        // the source's noise, whatever the render's size
        let small = found(&src, true, N / 4);
        assert!(dist(small.0, with.0) < 0.5, "{c:?}: {small:?} at a quarter size, {with:?}");
        // a scaled exposure scales the noise with it: the same pupil
        for k in [0.25, 4.0] {
            let scaled = found(&eye_in_noise(Some((pupil, c)), false, k, seed), true, N);
            assert!(dist(scaled.0, with.0) < 0.5 && (scaled.1 - with.1).abs() < 0.5, "{c:?} ×{k}: {scaled:?}, {with:?}");
        }
    }
}
