//! Defringe, spots and red eye on the signed samples process V18 keeps through RAW joint colour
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
    let mut s = DevelopSettings { process: Process::V18.version(), ..Default::default() };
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
/// noise reduction and the clamp to black: signed (V18's order) or clamped at the white balance as
/// before V18.
fn linear(src: &Rgb32f, s: &DevelopSettings, signed: bool) -> (Rgb32f, Rgb32f) {
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut p = plan(src, &info, s, &RenderRequest::fit(N, N));
    assert!(p.signed_nr, "V18 keeps the RAW's signed samples");
    let black = crate::black_noise(src, &info, &p);
    assert_eq!(black.is_some(), !s.spots.is_empty(), "the noise at black is measured for the spots");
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
/// except where red eye's red gate reads a channel that only the sign made the largest.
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
        eprintln!("{name}: {differ} pixels differ after the clamp");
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
        let info = SourceInfo { raw: true, ..Default::default() };
        eprintln!("{name}: noise at black {:?}", crate::black_noise(&src, &info, &plan(&src, &info, &s, &RenderRequest::fit(N, N))));
        let inside = mean_in(&out, |d| d < 12.0);
        let around = mean_in(&out, |d| (30.0..50.0).contains(&d));
        eprintln!("{name}: inside {inside:?}, around {around:?}");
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
    eprintln!("heal without the outlier {ma:?}, with it {mb:?}");
    for c in 0..3 {
        assert!((ma[c] - mb[c]).abs() < 2e-4, "one sample moved the heal: {ma:?} vs {mb:?}");
    }
}
