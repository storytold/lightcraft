//! CPU ↔ GPU equivalence: the same settings rendered by the CPU pipeline (the reference) and by
//! `lightcraft_gpu::render`, compared in 8-bit sRGB or at the requested export depth.
//!
//! The 8-bit bounds in `docs/gpu-pipeline.md` are mean |Δ| < 0.5 LSB and max |Δ| ≤ 3 LSB per
//! channel. Skips (passes with a note) when no GPU adapter exists;
//! `LIGHTCRAFT_GPU_ALLOW_SOFTWARE=1` runs them on a software adapter (lavapipe, WARP) instead.

use std::sync::Arc;

use lightcraft_develop::{
    BrushStroke, DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, Process, Spot, Treatment, VignetteStyle, WbMode, Wheel,
};
use lightcraft_geom::{Orientation, Point, Rect};
use lightcraft_pipeline::{Quality, RenderRequest, SourceInfo, StageCache, render};
use lightcraft_raster::{Rgb32f, Rgba8};

const MEAN_LSB: f64 = 0.5;
const MAX_LSB: u8 = 3;
/// Float renders have no dither to allow for: the bounds of [`check_hdr`], in 8-bit steps.
const HDR_MEAN_STEPS: f64 = 0.02;
const HDR_MAX_STEPS: f64 = 1.0;

fn gpu() -> bool {
    let ok = lightcraft_gpu::available();
    if !ok {
        let why = lightcraft_gpu::unavailable_reason().unwrap_or_default();
        // no adapter (CI) skips; an adapter whose kernels don't build is a bug in them
        assert!(!why.contains("kernels failed to build"), "{why}");
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
    }
    // which card the comparisons ran on (`LIGHTCRAFT_GPU_ADAPTER` picks one on a machine with two)
    static NAMED: std::sync::Once = std::sync::Once::new();
    NAMED.call_once(|| eprintln!("GPU equivalence tests on {}", lightcraft_gpu::adapter_name().unwrap_or_default()));
    ok
}

fn check_v3_luminance_cutoff(chroma: f32, pixel: [f32; 3], expected: [u8; 4]) {
    if !gpu() {
        return;
    }
    // These uniform nonnegative sources expose cancellation after camera chroma scaling
    // and Contrast, just below the positive Blacks luminance cutoff.
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = (i + 1) as f32 / 33.0;
        [x, x]
    }))
    .unwrap()
    .with_chroma([chroma; 8])
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let src = Arc::new(Rgb32f::filled(64, 64, pixel));
    let mut s = DevelopSettings { process: Process::V4.version(), ..Default::default() };
    s.light.contrast = 100.0;
    s.light.blacks = 80.0;
    let req = RenderRequest::fit(64, 64);
    let cpu = render(&src, &info, &s, &req).image;
    let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("GPU render without CPU fallback").image;
    for image in [&cpu, &gpu] {
        // (8-bit output is dithered: a flat source varies by a level)
        assert!(image.data.iter().all(|p| p.iter().zip(image.data[0]).all(|(a, b)| a.abs_diff(b) <= 1)));
        for (actual, expected) in image.data[0].into_iter().zip(expected) {
            assert!(actual.abs_diff(expected) <= 1, "chroma {chroma}: {:?}, expected {expected}", image.data[0]);
        }
    }
    let (_, max, _) = diff(&cpu, &gpu);
    assert!(max <= 1, "chroma {chroma}: CPU {:?}, GPU {:?}", cpu.data[0], gpu.data[0]);
}

#[test]
fn v3_luminance_cutoff_chroma_2() {
    check_v3_luminance_cutoff(2.0, [0.023_433_316, 0.000_071_107_73, 0.005_175_675], [27, 0, 8, 255]);
}

#[test]
fn v3_luminance_cutoff_chroma_4() {
    check_v3_luminance_cutoff(4.0, [0.035_338_085, 0.000_048_468_723, 0.010_193_758], [47, 0, 19, 255]);
}

#[test]
fn warm_green_wb_zero_crossing_gpu_matches_cpu_on_v10() {
    if !gpu() {
        return;
    }
    let src = scene(2, 160, 120);
    let info = SourceInfo { as_shot_temp: 5500.0, as_shot_tint: 0.0, ..Default::default() };
    let req = RenderRequest::fit(160, 120);
    // Test normal WB, positive s[2] > 0, and negative s[2] <= 0 across the zero crossing on Process::V10.
    for (temp, tint) in [(5500.0, 10.0), (2000.0, 0.0), (2000.0, 30.0), (3000.0, 100.0)] {
        let mut s = DevelopSettings { process: Process::V10.version(), ..Default::default() };
        assert_eq!(s.process.process(), Process::V10);
        (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, temp, tint);
        let cpu = render(&src, &info, &s, &req).image;
        let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("GPU render without CPU fallback").image;
        let (mean, max, _) = diff(&cpu, &gpu);
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "{temp} K tint {tint}: mean {mean:.3}, max {max}");
    }
}

#[test]
fn signed_raw_colour_noise_reduction_matches_cpu_and_window() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(192, 160, |x, y| {
        let n = if (x + y) % 2 == 0 { 1.0 } else { -1.0 };
        [0.008 + 0.022 * n, 0.008 - 0.007 * n, 0.008 + 0.012 * n]
    }));
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings { process: Process::V19.version(), ..Default::default() };
    s.detail.nr_color = 100.0;
    s.detail.sharpen_amount = 0.0;
    let fit = RenderRequest::fit(192, 160);
    let window = lightcraft_pipeline::PixelWindow { x: 48, y: 40, w: 96, h: 80 };
    let full = render(&src, &info, &s, &fit).image;
    for req in [fit, RenderRequest { window: Some(window), ..fit }] {
        assert!(lightcraft_pipeline::plan(&src, &info, &s, &req).signed_nr);
        let cpu = render(&src, &info, &s, &req).image;
        let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("GPU render without fallback").image;
        let (mean, max, _) = diff(&cpu, &gpu);
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "mean {mean:.3}, max {max}");
        if req.window.is_some() {
            for y in 16..window.h - 16 {
                for x in 16..window.w - 16 {
                    let a = full.data[(window.y + y) * full.width + window.x + x];
                    let b = gpu.data[y * window.w + x];
                    assert!(a.into_iter().zip(b).all(|(a, b)| a.abs_diff(b) <= MAX_LSB), "{x},{y}: {a:?} vs {b:?}");
                }
            }
        }
    }
}

/// Luminance noise reduction on V19's signed samples (#2598 review): the device's guide is the clamped
/// pixel's log luminance and a pixel whose signed luminance is at or below zero keeps a gain of 1, as on
/// the CPU, so a deep-shadow pixel with negative luminance and positive blue stays as dark as its own
/// blue instead of becoming a bright speck.
#[test]
fn signed_raw_luminance_nr_matches_cpu_without_specks() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(128, 128, |x, y| {
        if (x, y) == (64, 64) {
            return [-0.002, -0.001, 0.004];
        }
        let n = |k: usize| if (x * 7 + y * 13 + k * 5).is_multiple_of(3) { -1.0 } else { 0.5 };
        std::array::from_fn(|c| 0.003 + 0.0005 * n(c))
    }));
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings { process: Process::V19.version(), ..Default::default() };
    s.light.exposure = 4.0;
    s.detail.nr_luminance = 100.0;
    s.detail.nr_color = 100.0;
    s.detail.sharpen_amount = 0.0;
    let req = RenderRequest::fit(128, 128);
    assert!(lightcraft_pipeline::plan(&src, &info, &s, &req).signed_nr);
    let cpu = render(&src, &info, &s, &req).image;
    let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("GPU render without fallback").image;
    let clamped_first = render(&src, &info, &DevelopSettings { process: Process::V18.version(), ..s.clone() }, &req).image;
    let at = |img: &Rgba8| img.data[64 * img.width + 64];
    let (c, g, v18) = (at(&cpu), at(&gpu), at(&clamped_first));
    assert!(c.into_iter().zip(g).all(|(a, b)| a.abs_diff(b) <= MAX_LSB), "CPU {c:?}, GPU {g:?}");
    assert!(g[2] <= v18[2], "GPU blue {g:?}, the clamp-first order {v18:?}");
    let (mean, max, _) = diff(&cpu, &gpu);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "mean {mean:.3}, max {max}");
}

/// Defringe, spots (Clone, Heal, Remove on the device kernels and the pinned heal) and red eye on the
/// signed samples V19 keeps through RAW joint colour noise reduction: the GPU renders them as the
/// CPU does.
#[test]
fn signed_raw_retouch_matches_cpu() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(256, 256, |x, y| {
        let n = |k: usize| if (x * 7 + y * 13 + k * 5).is_multiple_of(3) { -1.0 } else { 0.5 };
        let base = if (32..96).contains(&x) && (32..96).contains(&y) {
            [0.6; 3]
        } else if (29..99).contains(&x) && (29..99).contains(&y) {
            [0.06, 0.01, 0.09]
        } else if (x as f32 + 0.5 - 60.0).hypot(y as f32 + 0.5 - 200.0) < 6.0 {
            [0.3, 0.02, 0.02]
        } else {
            [0.006; 3]
        };
        std::array::from_fn(|c| base[c] + 0.012 * n(c))
    }));
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings { process: Process::V19.version(), ..Default::default() };
    s.detail.nr_color = 100.0;
    s.detail.sharpen_amount = 0.0;
    s.optics.defringe_purple_amount = 20.0;
    s.optics.defringe_green_amount = 20.0;
    s.red_eye =
        vec![lightcraft_develop::RedEye { center: Point::new(60.0 / 256.0, 200.0 / 256.0), rx: 0.04, ry: 0.04, darken: 50.0, ..Default::default() }];
    let spot = |mode, x: f64, offset: Option<Point>| Spot {
        mode,
        points: vec![Point::new(x, 0.7)],
        size: 0.06,
        feather: 30.0,
        opacity: 100.0,
        source_offset: offset,
    };
    for process in [Process::V13, Process::V18, Process::V19] {
        let mut s = DevelopSettings { process: process.version(), ..s.clone() };
        s.spots = vec![
            spot(lightcraft_develop::SpotMode::Clone, 0.55, Some(Point::new(0.0, -0.3))),
            spot(lightcraft_develop::SpotMode::Heal, 0.75, Some(Point::new(0.0, -0.3))),
            spot(lightcraft_develop::SpotMode::Remove, 0.9, None),
        ];
        let req = RenderRequest::fit(256, 256);
        assert_eq!(lightcraft_pipeline::plan(&src, &info, &s, &req).signed_nr, process == Process::V19);
        check(&format!("signed retouch ({process:?})"), &src, &info, &s, &req);
    }
}

#[test]
fn tone_curves_1024_lut_gpu_matches_cpu_without_fallback() {
    if !gpu() {
        return;
    }
    let src = scene(2, 160, 120);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let mut s = DevelopSettings::default();
    s.curve.highlights = -30.0;
    s.curve.shadows = 25.0;
    s.curve.master = vec![Point::new(0.0, 0.05), Point::new(0.5, 0.58), Point::new(1.0, 0.95)];
    s.curve.red = vec![Point::new(0.0, 0.0), Point::new(0.4, 0.45), Point::new(1.0, 1.0)];
    s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.42), Point::new(1.0, 1.0)];
    s.curve.refine_saturation = 25.0;
    let req = RenderRequest::fit(160, 120);
    let cpu = render(&src, &info, &s, &req).image;
    let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("1024-entry tone curves must run on GPU without CPU fallback").image;
    let (mean, max, _) = diff(&cpu, &gpu);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "mean {mean:.3}, max {max}");
}

#[test]
fn camera_tone_and_relative_wb() {
    if !gpu() {
        return;
    }
    let src = scene(2, 320, 240);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, relative_wb: true, camera_tone: Some(curve), ..Default::default() };
    let mut s = DevelopSettings::default();
    check("camera tone neutral", &src, &info, &s, &RenderRequest::fit(320, 240));
    s.light.exposure = 1.0;
    s.light.contrast = 40.0;
    s.wb.mode = WbMode::Custom;
    s.wb.temp = 8000.0;
    check("camera tone edited", &src, &info, &s, &RenderRequest::fit(320, 240));
    // each process's shoulder past the last knot, with highlights lifted into it (issue #1632)
    for p in Process::ALL {
        let mut lifted = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
        lifted.light.exposure = 2.0;
        check(&format!("camera tone {p:?} exposure +2"), &src, &info, &lifted, &RenderRequest::fit(320, 240));
    }
    // process V31 (issue #1371): even global Blacks after the tone map and Contrast on a camera curve, the
    // fitted default curve and the generic curve, on a dark frame, both signs
    let dark = Arc::new(Rgb32f::from_fn(src.width, src.height, |x, y| src.data[y * src.width + x].map(|v| v / 16.0)));
    let default_curve = SourceInfo { camera_tone: None, default_tone: Some(0.0), ..info.clone() };
    for blacks in [-25.0, 50.0] {
        let mut v31 = DevelopSettings { process: Process::V31.version(), ..DevelopSettings::default() };
        (v31.light.blacks, v31.light.contrast, v31.light.whites) = (blacks, 30.0, 45.0);
        for (name, raw) in [("camera", &info), ("default curve", &default_curve), ("generic", &SourceInfo { camera_tone: None, ..info.clone() })] {
            check(&format!("V31 Blacks {blacks} {name}"), &dark, raw, &v31, &RenderRequest::fit(320, 240));
        }
    }
    // process V50 (issue #7268): Blacks below 0 on a rendered source, after a tone map that keeps Contrast, on the
    // same dark frame
    let mut v50 = DevelopSettings { process: Process::V50.version(), ..DevelopSettings::default() };
    (v50.light.blacks, v50.light.contrast, v50.light.whites) = (-60.0, 30.0, 45.0);
    check("V50 Blacks -60 rendered", &dark, &SourceInfo::default(), &v50, &RenderRequest::fit(320, 240));
    // Apple ProRAW's profile tone curve in Lightroom's chain: per channel, hue-preserving
    let proraw = SourceInfo { proraw: Some(proraw_tone()), relative_wb: false, ..info.clone() };
    let mut lr = DevelopSettings { process: Process::V17.version(), ..s.clone() };
    assert!(lightcraft_pipeline::proraw::active(&lr, &proraw).is_some());
    check("ProRAW edited", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    let neutral = DevelopSettings { process: Process::V17.version(), ..DevelopSettings::default() };
    check("ProRAW neutral", &src, &proraw, &neutral, &RenderRequest::fit(320, 240));
    (lr.light.highlights, lr.light.shadows, lr.light.whites, lr.light.blacks) = (-36.0, 39.0, -28.0, 22.0);
    check("ProRAW tone sliders", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    (lr.light.contrast, lr.light.whites, lr.light.blacks) = (0.0, 0.0, 0.0);
    check("ProRAW highlights / shadows", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    (lr.light.contrast, lr.light.whites) = (40.0, 30.0);
    check("ProRAW highlights / shadows with contrast", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    // a camera chroma curve: richer shadows, highlights bleached toward white
    let curve = curve.with_chroma([1.4, 1.3, 1.1, 1.0, 0.7, 0.4, 0.25, 0.2]).unwrap();
    let info = SourceInfo { camera_tone: Some(curve), ..info };
    check("camera chroma curve", &src, &info, &DevelopSettings::default(), &RenderRequest::fit(320, 240));
    check("camera chroma curve edited", &src, &info, &s, &RenderRequest::fit(320, 240));

    // Include both directions of a steep change and the extension past SDR white.
    let curve = curve.with_chroma([1.1, 1.0, 0.8, 1.2, 0.9, 0.3, 0.7, 1.0]).unwrap();
    let info = SourceInfo { camera_tone: Some(curve), ..info };
    let ramp = Arc::new(Rgb32f::from_fn(512, 32, |x, y| {
        let ray = if y < 16 { [1.0, 1.0, 0.1] } else { [1.0, 0.6, 0.2] };
        ray.map(|v| v * x as f32 / 96.0)
    }));
    let req = RenderRequest::fit(512, 32);
    for p in [Process::V18, Process::V26, Process::V28] {
        let mut s = DevelopSettings { process: p.version(), ..Default::default() };
        check(&format!("{p:?} chroma rebound"), &ramp, &info, &s, &req);
        s.hdr.enabled = true;
        check_hdr(&format!("{p:?} HDR chroma rebound"), &ramp, &info, &s, &req, true);
    }

    // V28 leaves colours outside the destination for the proof warnings, painted alike.
    use lightcraft_pipeline::{DisplaySpace, OutputSpace, Proof};
    let green = Arc::new(Rgb32f::from_fn(512, 32, |x, _| [0.05, 1.0, 0.05].map(|v| v * (0.1 + x as f32 / 1280.0))));
    let s = DevelopSettings { process: Process::V28.version(), ..Default::default() };
    let proof = Some(Proof { space: OutputSpace::Srgb, dest_warning: true, ..Default::default() });
    check_warned("V28 destination warning", &green, &info, &s, &RenderRequest { proof, ..req });
    let proof = Some(Proof { space: OutputSpace::Rec2020, display_warning: true, ..Default::default() });
    let display = DisplaySpace::of(OutputSpace::DisplayP3, 1);
    check_warned("V28 display warning", &green, &info, &s, &RenderRequest { proof, display, ..req });
}

#[test]
fn camera_chroma_ramps_stay_in_order_on_gpu() {
    use lightcraft_pipeline::{DeepSamples, DisplaySpace, OutputDepth, OutputSpace, tone::CameraTone};

    if !gpu() {
        return;
    }
    let curve = CameraTone::new(std::array::from_fn(|i| [(i + 1) as f32 / 33.0; 2])).unwrap();
    // All nonblack combinations of three levels per primary, including the
    // gamut edges. Equal luminance steps on each ray, independent of hue.
    let (w, h) = (512, 26);
    let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| {
        let n = y + 1;
        let c = [n % 3, n / 3 % 3, n / 9].map(|v| v as f32);
        let lum = lightcraft_color::luminance_2020(c);
        c.map(|v| (v / lum) * (x as f32 / 128.0))
    }));
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(w, h) };
    for k in [[0.0, 4.0, 0.0, 4.0, 0.0, 4.0, 0.0, 4.0], [4.0, 0.0, 4.0, 0.0, 4.0, 0.0, 4.0, 1e-7]] {
        let info = SourceInfo { raw: true, camera_tone: curve.with_chroma(k), ..Default::default() };
        let mut s = DevelopSettings { process: Process::V28.version(), ..Default::default() };
        s.detail.sharpen_amount = 0.0;
        s.detail.nr_color = 0.0;
        for hdr in [false, true] {
            s.hdr.enabled = hdr;
            for space in OutputSpace::ALL {
                let result = lightcraft_gpu::try_render(&src, &info, &s, &RenderRequest { space, ..req }, None).unwrap();
                let DeepSamples::F32(samples) = result.deep.unwrap().samples else { panic!("float samples") };
                for (y, row) in samples.chunks_exact(3 * w).enumerate() {
                    assert!(row[3 * w - 3..].iter().any(|&v| v > 0.5));
                    for (a, b) in row.iter().zip(&row[3..]) {
                        assert!(b + 1e-5 * s.hdr.peak() >= *a, "row {y}, {k:?}, HDR {hdr}, {space:?}: {a} to {b}");
                    }
                }
            }
        }
        // on a display (8-bit and dithered: a level of noise)
        s.hdr.enabled = false;
        let display = DisplaySpace::of(OutputSpace::DisplayP3, 1);
        let shown = lightcraft_gpu::try_render(&src, &info, &s, &RenderRequest { display, ..RenderRequest::fit(w, h) }, None).unwrap().image;
        for (y, row) in shown.data.chunks_exact(w).enumerate() {
            for (a, b) in row.iter().zip(&row[1..]) {
                assert!((0..3).all(|c| b[c] >= a[c].saturating_sub(1)), "row {y}, {k:?}: {a:?} to {b:?}");
            }
        }
    }
}

/// An Apple ProRAW-like profile tone curve for Lightroom's chain (`lightcraft_pipeline::proraw`).
fn proraw_tone() -> Arc<lightcraft_pipeline::proraw::ProRawTone> {
    let n = lightcraft_pipeline::proraw::PRORAW_TONE_KNOTS;
    let knots = (0..n)
        .map(|i| {
            let x = 2f32.powf(-12.0 + 12.0 * i as f32 / (n - 1) as f32);
            [x, (x.powf(0.6) * 0.98).min(0.9995)]
        })
        .collect();
    Arc::new(lightcraft_pipeline::proraw::ProRawTone::new(knots, -0.3, Some(-4.0)).unwrap())
}

fn scene(i: usize, w: usize, h: usize) -> Arc<Rgb32f> {
    Arc::new(lightcraft_scenes::demo_library()[i].render(w, h))
}

/// (mean |Δ|, max |Δ|, share of channels with |Δ| > 1).
fn diff(a: &Rgba8, b: &Rgba8) -> (f64, u8, f64) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let (mut sum, mut max, mut over) = (0u64, 0u8, 0u64);
    for (p, q) in a.data.iter().zip(&b.data) {
        for c in 0..3 {
            let d = p[c].abs_diff(q[c]);
            sum += d as u64;
            max = max.max(d);
            over += (d > 1) as u64;
        }
    }
    let n = (a.data.len() * 3) as f64;
    (sum as f64 / n, max, over as f64 / n)
}

fn check(name: &str, src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> (f64, u8) {
    let cpu = render(src, info, s, req).image;
    let gpu = lightcraft_gpu::render(src, info, s, req, None).expect("gpu render");
    let (mean, max, over) = diff(&cpu, &gpu.image);
    eprintln!("{name:<28} {}x{}  mean {mean:.4}  max {max}  >1: {:.4}%", cpu.width, cpu.height, over * 100.0);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "{name}: mean {mean:.4} LSB, max {max} LSB");
    (mean, max)
}

/// [`check`] for gamut-warning renders: a warning is a hard decision at the gamut boundary, so a
/// pixel sitting exactly on it may be painted by one renderer and not the other (float rounding).
/// Such flips are allowed for at most 0.01 % of the pixels; everything else is held to [`check`]'s bounds.
fn check_warned(name: &str, src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) {
    let cpu = render(src, info, s, req).image;
    let gpu = lightcraft_gpu::render(src, info, s, req, None).expect("gpu render");
    let (mean, _, over) = diff(&cpu, &gpu.image);
    let flips = cpu.data.iter().zip(&gpu.image.data).filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > MAX_LSB)).count();
    let share = flips as f64 / cpu.data.len() as f64;
    eprintln!("{name:<28} {}x{}  mean {mean:.4}  >1: {:.4}%  boundary flips {flips}", cpu.width, cpu.height, over * 100.0);
    assert!(mean < MEAN_LSB && share <= 1e-4, "{name}: mean {mean:.4} LSB, {flips} pixels differ by more than {MAX_LSB} LSB");
}

type Edit = fn(&mut DevelopSettings);

#[test]
fn curve_input_matches_the_gpu_prefix_and_keeps_later_operations_out() {
    use lightcraft_pipeline::curve_input::{self, CurveInput};
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(128, 64, |x, y| {
        let v = 0.01 + x as f32 / 500.0;
        [v, v * (0.25 + y as f32 / 100.0), v * 0.4]
    }));
    // up to V17 the curves act on the encoded output, so a curve's input is the output of its predecessors; V18 samples
    // where its curve stage reads (`lightcraft_pipeline` `v18_samples_where_the_curve_stage_reads_not_after_the_colour_tools`)
    let mut s = DevelopSettings { process: Process::V17.version(), ..DevelopSettings::default() };
    s.light.exposure = 0.5;
    s.curve.shadows = 45.0;
    s.curve.master = vec![Point::new(0.0, 0.04), Point::new(0.25, 0.65), Point::new(1.0, 0.95)];
    s.curve.red = s.curve.master.clone();
    s.curve.refine_saturation = 25.0;
    s.grain.amount = 60.0;
    let info = SourceInfo::default();
    let req = RenderRequest::fit(128, 64);
    for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red, CurveInput::Green, CurveInput::Blue] {
        let input = curve_input::render(&src, &info, &s, &req, None, ch).unwrap();
        let mut previous = s.clone();
        previous.curve = ch.predecessors(&s.curve);
        previous.grain = Default::default();
        let reference = lightcraft_gpu::render(&src, &info, &previous, &req, None).expect("GPU prefix");
        let (mean, max, _) = diff(&input.image, &reference.image);
        eprintln!("curve input {ch:?}: mean {mean:.4}, max {max} LSB");
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "{ch:?}: mean {mean}, max {max}");
    }
}

fn typical(s: &mut DevelopSettings) {
    s.light.exposure = 0.3;
    s.light.highlights = -40.0;
    s.light.shadows = 30.0;
    s.effects.clarity = 15.0;
    s.effects.texture = 10.0;
    s.effects.dehaze = 10.0;
    s.detail.nr_luminance = 30.0;
    s.detail.nr_color = 25.0;
    s.detail.sharpen_amount = 40.0;
}

/// Issue #960: a preview's noise reduction works in the original's pixels (a smaller radius, a
/// smaller `eps`, faded below one pixel). The GPU takes the same parameters (`local::nr_params`).
#[test]
fn preview_noise_reduction_matches() {
    if !gpu() {
        return;
    }
    let src = scene(3, 640, 480);
    let mut s = DevelopSettings::default();
    s.detail.nr_luminance = 70.0;
    s.detail.nr_detail = 30.0;
    s.detail.nr_color = 60.0;
    s.detail.nr_color_smoothness = 50.0;
    // a preview level of a 6000-px original: loupe-, grid- and tiny-thumbnail-sized outputs
    let info = SourceInfo { raw: true, native_long: Some(6000), ..Default::default() };
    for (name, edge) in [("NR preview 640 of 6000", 640), ("NR preview 320 of 6000", 320), ("NR preview 128 of 6000", 128)] {
        check(name, &src, &info, &s, &RenderRequest::fit(edge, edge));
    }
}

/// A render big enough for the per-pixel stage to run in several bands of rows (and the render
/// in many submissions), with grain (position-dependent) and masks.
#[test]
fn banded_full_size_render_matches() {
    if !gpu() {
        return;
    }
    let (w, h) = (3000, 2000);
    let src = scene(3, w, h);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    s.grain.amount = 30.0;
    s.vignette.amount = -30.0;
    s.masks = vec![Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.9) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: -0.6, ..Default::default() },
        ..Default::default()
    }];
    check("banded 3000×2000", &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
}

/// The crystal grain's tables stay on the GPU between renders: an Amount change reuses them,
/// another pattern (Size, Roughness, seed) replaces them, and going back draws the first again.
#[test]
fn grain_patterns_in_turn_match() {
    if !gpu() {
        return;
    }
    let src = scene(1, 480, 320);
    let info = SourceInfo { raw: true, ..Default::default() };
    let steps: [(&str, f64, f64, f64, u32); 6] = [
        ("grain 50/25/50", 50.0, 25.0, 50.0, 1),
        ("grain 90/25/50 (same pattern)", 90.0, 25.0, 50.0, 1),
        ("grain 50/70/50 (new size)", 50.0, 70.0, 50.0, 1),
        ("grain 50/70/0 (new roughness)", 50.0, 70.0, 0.0, 1),
        ("grain 50/70/0 seed 7", 50.0, 70.0, 0.0, 7),
        ("grain 50/25/50 again", 50.0, 25.0, 50.0, 1),
    ];
    for (name, amount, size, roughness, seed) in steps {
        let mut s = DevelopSettings::default();
        s.grain.amount = amount;
        s.grain.size = size;
        s.grain.roughness = roughness;
        s.grain.seed = seed;
        check(name, &src, &info, &s, &RenderRequest::fit(480, 320));
    }
}

fn local_grain(s: &mut DevelopSettings) {
    let radial = MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.3, ry: 0.25, angle: 0.0, feather: 50.0, invert: false };
    let linear = MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.7) };
    let m =
        |shape, adjust| Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], adjust, ..Default::default() };
    use lightcraft_develop::LocalAdjustments as L;
    s.grain.amount = 25.0;
    s.grain.size = 40.0;
    s.grain.roughness = 60.0;
    s.masks = vec![m(radial, L { grain: 70.0, exposure: 0.2, ..Default::default() }), m(linear, L { grain: 40.0, ..Default::default() })];
}

fn cases() -> Vec<(&'static str, Edit)> {
    vec![
        ("default", |_| {}),
        ("typical", typical),
        ("exposure/contrast/whites", |s| {
            s.light.exposure = -0.7;
            s.light.contrast = 45.0;
            s.light.whites = 30.0;
            s.light.blacks = -25.0;
        }),
        ("vibrance/saturation", |s| {
            s.color.vibrance = 40.0;
            s.color.saturation = -20.0;
        }),
        ("colour mixer", |s| {
            s.mixer.blue.sat = -60.0;
            s.mixer.orange.hue = 30.0;
            s.mixer.green.lum = 40.0;
        }),
        ("point color", |s| {
            use lightcraft_develop::PointColor;
            s.point_colors = vec![
                PointColor {
                    lum: 0.62,
                    chroma: 0.09,
                    hue: 60.0,
                    hue_shift: 40.0,
                    sat_shift: -30.0,
                    lum_shift: 20.0,
                    range: 80.0,
                    ..Default::default()
                },
                PointColor { lum: 0.5, chroma: 0.12, hue: 270.0, variance: -60.0, sat_shift: 40.0, hue_range: 80.0, ..Default::default() },
                PointColor { lum: 0.4, chroma: 0.01, hue: 0.0, lum_shift: -30.0, ..Default::default() },
            ];
        }),
        ("b&w mix", |s| {
            s.treatment = Treatment::Bw;
            s.bw_mix.blue = 60.0;
            s.bw_mix.red = -30.0;
        }),
        ("colour grading", |s| {
            s.grading.shadows = Wheel { hue: 220.0, sat: 40.0, lum: -10.0 };
            s.grading.highlights = Wheel { hue: 40.0, sat: 30.0, lum: 10.0 };
            s.grading.global = Wheel { hue: 300.0, sat: 10.0, lum: 0.0 };
            s.grading.blending = 70.0;
            s.grading.balance = 20.0;
        }),
        ("tone curves", |s| {
            s.curve.highlights = -30.0;
            s.curve.shadows = 25.0;
            s.curve.master = vec![Point::new(0.0, 0.05), Point::new(0.5, 0.55), Point::new(1.0, 0.95)];
            s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.45), Point::new(1.0, 1.0)];
        }),
        ("tone curves + refine saturation", |s| {
            s.curve.master = vec![Point::new(0.0, 0.0), Point::new(0.25, 0.15), Point::new(0.75, 0.88), Point::new(1.0, 1.0)];
            s.curve.lights = 30.0;
            s.curve.refine_saturation = 20.0;
        }),
        ("vignette (highlight)", |s| {
            s.vignette.amount = -60.0;
            s.vignette.highlights = 50.0;
            s.vignette.roundness = -40.0;
        }),
        ("vignette (paint, +)", |s| {
            s.vignette.amount = 40.0;
            s.vignette.style = VignetteStyle::PaintOverlay;
        }),
        ("vignette (paint, -)", |s| {
            s.vignette.amount = -40.0;
            s.vignette.style = VignetteStyle::PaintOverlay;
        }),
        ("vignette (paint, process V19)", |s| {
            s.process = Process::V19.version();
            s.vignette.amount = -40.0;
            s.vignette.style = VignetteStyle::PaintOverlay;
        }),
        ("grain", |s| {
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        // the frozen value-noise grain of the earlier processes (the default is V7's crystals)
        ("grain, process V6", |s| {
            s.process = Process::V6.version();
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("grain, process V1", |s| {
            s.process = Process::V1.version();
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("grain, process V2", |s| {
            s.process = Process::V2.version();
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("dehaze -", |s| s.effects.dehaze = -50.0),
        ("dehaze +", |s| s.effects.dehaze = 60.0),
        ("clarity/texture -", |s| {
            s.effects.clarity = -60.0;
            s.effects.texture = -40.0;
        }),
        ("sharpen radius 2.5 detail 100", |s| {
            s.detail.sharpen_amount = 100.0;
            s.detail.sharpen_radius = 2.5;
            s.detail.sharpen_detail = 100.0;
        }),
        ("sharpen radius 0.6 detail 0", |s| {
            s.detail.sharpen_amount = 80.0;
            s.detail.sharpen_radius = 0.6;
            s.detail.sharpen_detail = 0.0;
        }),
        ("sharpen + texture + masking", |s| {
            s.detail.sharpen_amount = 70.0;
            s.detail.sharpen_masking = 30.0;
            s.effects.texture = 40.0;
        }),
        ("local sharpness", |s| {
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
                }],
                adjust: lightcraft_develop::LocalAdjustments { sharpness: 80.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("sharpen masking", |s| {
            s.detail.sharpen_amount = 90.0;
            s.detail.sharpen_masking = 60.0;
        }),
        ("white balance", |s| {
            s.wb.mode = WbMode::Custom;
            s.wb.temp = 8200.0;
            s.wb.tint = 15.0;
        }),
        ("noise reduction", |s| {
            s.detail.nr_luminance = 70.0;
            s.detail.nr_detail = 30.0;
            s.detail.nr_color = 60.0;
            s.detail.nr_color_smoothness = 50.0;
        }),
        ("crop + straighten + flip", |s| {
            s.crop.geometry.rect = Rect::new(0.1, 0.05, 0.85, 0.9);
            s.crop.geometry.angle = 7.5;
            s.crop.flip_h = true;
        }),
        ("orientation", |s| s.orientation = Orientation::Rotate90),
        ("lens + perspective", |s| {
            s.optics.distortion = 30.0;
            s.optics.vignetting = 40.0;
            s.optics.ca_red = 50.0;
            s.optics.ca_blue = -40.0;
            s.geometry.vertical = 20.0;
        }),
        ("masks (gradients)", |s| {
            s.masks = vec![
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: -0.8, temp: -30.0, saturation: 20.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![
                        MaskComponent {
                            name: None,
                            op: MaskOp::Add,
                            invert: false,
                            shape: MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.25, ry: 0.15, angle: 20.0, feather: 60.0, invert: false },
                        },
                        MaskComponent {
                            name: None,
                            op: MaskOp::Intersect,
                            invert: true,
                            shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 1.0) },
                        },
                    ],
                    adjust: lightcraft_develop::LocalAdjustments {
                        shadows: 40.0,
                        clarity: 30.0,
                        contrast: 20.0,
                        color_hue: 30.0,
                        color_sat: 50.0,
                        hue: 10.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ];
        }),
        ("masks (brush, process V15: flow per radius travelled)", |s| {
            s.process = lightcraft_develop::Process::V15.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)],
                size: 0.04,
                flow: 25.0,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V16: a soft stroke feathered as one dab)", |s| {
            s.process = lightcraft_develop::Process::V16.version();
            let stroke = |flow: f64, erase: bool, y: f64| BrushStroke {
                points: vec![Point::new(0.1, y), Point::new(0.5, y + 0.1), Point::new(0.8, y + 0.05)],
                size: 0.06,
                feather: 100.0,
                flow,
                erase,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Brush { strokes: vec![stroke(100.0, false, 0.3), stroke(50.0, false, 0.55), stroke(100.0, true, 0.45)] },
                }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V16: an Auto Mask stroke keeps V15 accumulation)", |s| {
            s.process = lightcraft_develop::Process::V16.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.45), Point::new(0.85, 0.4)],
                size: 0.06,
                feather: 100.0,
                flow: 40.0,
                auto_mask: true,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V15: a soft stroke's dabs accumulated)", |s| {
            s.process = lightcraft_develop::Process::V15.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)],
                size: 0.06,
                feather: 100.0,
                flow: 100.0,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V14: flow per dab)", |s| {
            s.process = lightcraft_develop::Process::V14.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)],
                size: 0.04,
                flow: 25.0,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush + ranges)", |s| {
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)],
                size: 0.04,
                flow: 60.0,
                ..Default::default()
            };
            let erase = BrushStroke { points: vec![Point::new(0.5, 0.4)], size: 0.03, erase: true, ..Default::default() };
            s.masks = vec![
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::Brush { strokes: vec![stroke, erase] },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: 0.7, whites: 20.0, blacks: -20.0, dehaze: 30.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::LuminanceRange { lo: 0.5, hi: 0.8, lo_feather: 0.1, hi_feather: 0.1 },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { highlights: -50.0, texture: 30.0, sharpness: 40.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::ColorRange { samples: vec![[0.6, -0.05, -0.08]], refine: 50.0 },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { saturation: 40.0, tint: 20.0, ..Default::default() },
                    invert: true,
                    ..Default::default()
                },
            ];
        }),
        ("masks (cpu shapes, ops, amount)", |s| {
            s.masks = vec![
                Mask {
                    components: vec![
                        MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Sky },
                        MaskComponent {
                            name: None,
                            op: MaskOp::Subtract,
                            invert: false,
                            shape: MaskShape::Radial { center: Point::new(0.7, 0.2), rx: 0.1, ry: 0.1, angle: 0.0, feather: 30.0, invert: false },
                        },
                    ],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: -0.5, dehaze: 40.0, amount: 70.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent { name: None, op: MaskOp::Intersect, invert: false, shape: MaskShape::Subject }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: 0.5, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: true, shape: MaskShape::Background }],
                    adjust: lightcraft_develop::LocalAdjustments { saturation: -60.0, ..Default::default() },
                    invert: true,
                    ..Default::default()
                },
            ];
        }),
        ("masks (local noise, moiré, defringe)", |s| {
            let radial = MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.3, ry: 0.25, angle: 0.0, feather: 50.0, invert: false };
            let linear = MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.7) };
            let m = |shape, adjust| Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
                adjust,
                ..Default::default()
            };
            use lightcraft_develop::LocalAdjustments as L;
            s.masks = vec![
                m(radial, L { noise: 80.0, moire: 60.0, defringe: 100.0, ..Default::default() }),
                m(linear, L { noise: -60.0, moire: -40.0, ..Default::default() }),
            ];
        }),
        // V31 blurs every pixel's chromaticity alike, V37 weighs it by its luminance (#2866)
        ("masks (local noise, moiré, process V31)", |s| {
            s.process = Process::V31.version();
            let radial = MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.3, ry: 0.25, angle: 0.0, feather: 50.0, invert: false };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: radial }],
                adjust: lightcraft_develop::LocalAdjustments { noise: 80.0, moire: 60.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        // local grain: the global grain, a radial mask adding to it and a linear one grain-only (crystals, then V6's value noise)
        ("masks (local grain)", local_grain),
        ("masks (local grain, process V6)", |s| {
            s.process = Process::V6.version();
            local_grain(s);
        }),
        ("masks (local grain, no global grain)", |s| {
            local_grain(s);
            s.grain.amount = 0.0;
        }),
        ("masks (auto mask brush)", |s| {
            let st = |pts: &[(f64, f64)], auto_mask, erase| BrushStroke {
                points: pts.iter().map(|p| Point::new(p.0, p.1)).collect(),
                size: 0.06,
                feather: 40.0,
                flow: 80.0,
                auto_mask,
                erase,
                ..Default::default()
            };
            let strokes = vec![
                st(&[(0.2, 0.55), (0.5, 0.6), (0.8, 0.5)], true, false),
                st(&[(0.3, 0.2), (0.6, 0.25)], false, false),
                st(&[(0.5, 0.58)], true, true),
            ];
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: 1.0, saturation: -50.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (local curves)", |s| {
            use lightcraft_develop::{LocalAdjustments as L, PointCurves};
            let pts = |v: &[(f64, f64)]| v.iter().map(|p| Point::new(p.0, p.1)).collect::<Vec<_>>();
            let m = |shape, adjust, curve, invert| Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
                adjust,
                curve,
                invert,
                ..Default::default()
            };
            let radial = MaskShape::Radial { center: Point::new(0.4, 0.55), rx: 0.3, ry: 0.22, angle: 15.0, feather: 70.0, invert: false };
            let linear = MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.7) };
            let s_curve = pts(&[(0.0, 0.05), (0.25, 0.15), (0.5, 0.5), (0.75, 0.88), (1.0, 0.97)]);
            s.masks = vec![
                // RGB + blue curve on a feathered radial, with a slider as well
                m(
                    radial,
                    L { exposure: 0.3, ..Default::default() },
                    PointCurves { master: s_curve, blue: pts(&[(0.0, 0.12), (1.0, 0.9)]), ..Default::default() },
                    false,
                ),
                // a mask without one in between: the slots skip it
                m(linear.clone(), L { saturation: -30.0, ..Default::default() }, PointCurves::default(), false),
                // a red curve at 60 % Amount, inverted
                m(
                    linear,
                    L { amount: 60.0, ..Default::default() },
                    PointCurves {
                        red: pts(&[(0.0, 0.0), (0.4, 0.6), (1.0, 1.0)]),
                        green: pts(&[(0.0, 0.0), (0.6, 0.45), (1.0, 1.0)]),
                        ..Default::default()
                    },
                    true,
                ),
            ];
        }),
        ("masks (local curves past white, inset ends)", |s| {
            use lightcraft_develop::{LocalAdjustments as L, PointCurves};
            let pts = |v: &[(f64, f64)]| v.iter().map(|p| Point::new(p.0, p.1)).collect::<Vec<_>>();
            let m = |end, curve| Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.0, 0.5), end: Point::new(end, 0.5) },
                }],
                adjust: L { amount: 200.0, ..Default::default() },
                curve,
                ..Default::default()
            };
            s.masks = vec![
                // red goes past white, a blue-only curve then leaves it there
                m(0.9, PointCurves { red: pts(&[(0.0, 0.0), (0.5, 0.8), (1.0, 1.0)]), ..Default::default() }),
                m(0.7, PointCurves { blue: pts(&[(0.0, 0.0), (0.5, 0.35), (1.0, 1.0)]), ..Default::default() }),
                // and a curve that ends at white doesn't turn it back; its first point is inset on the diagonal
                m(0.5, PointCurves { master: pts(&[(0.25, 0.25), (1.0, 1.0)]), ..Default::default() }),
            ];
        }),
        ("calibration", |s| {
            s.calibration.shadows_tint = 40.0;
            s.calibration.red_hue = 50.0;
            s.calibration.red_sat = -30.0;
            s.calibration.green_hue = -40.0;
            s.calibration.blue_sat = 60.0;
            s.calibration.blue_hue = 25.0;
        }),
        ("channel mixer + calibration", |s| {
            // an infrared-style swap with a pulled-down channel, composed with calibration (issue #2158)
            s.channel_mixer.red.red = 0.0;
            s.channel_mixer.red.blue = 100.0;
            s.channel_mixer.blue.blue = 0.0;
            s.channel_mixer.blue.red = 100.0;
            s.channel_mixer.green.green = 70.0;
            s.channel_mixer.green.red = -30.0;
            s.calibration.red_hue = 30.0;
        }),
        ("spots + defringe", |s| {
            s.spots = vec![Spot { points: vec![Point::new(0.3, 0.3)], size: 0.03, source_offset: Some(Point::new(0.1, 0.0)), ..Default::default() }];
            s.optics.defringe_purple_amount = 5.0;
        }),
    ]
}

/// A mask's local Curve is drawn by the kernel (not left out, nor handed to the CPU), as the CPU draws it.
#[test]
fn local_curves_render_on_the_gpu() {
    if !gpu() {
        return;
    }
    let src = scene(0, 480, 320);
    let (raw, req) = (SourceInfo { raw: true, ..Default::default() }, RenderRequest::fit(480, 480));
    eprintln!("adapter: {}", lightcraft_gpu::adapter_name().unwrap_or_default());
    // one mask with only an RGB curve, one with only a colour channel's curve, then the three-mask case
    use lightcraft_develop::PointCurves;
    let pts = |v: &[(f64, f64)]| v.iter().map(|p| Point::new(p.0, p.1)).collect::<Vec<_>>();
    let radial = MaskShape::Radial { center: Point::new(0.45, 0.5), rx: 0.32, ry: 0.25, angle: 0.0, feather: 60.0, invert: false };
    let one = |curve| DevelopSettings {
        masks: vec![Mask {
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: radial.clone() }],
            curve,
            ..Default::default()
        }],
        ..Default::default()
    };
    let rgb = one(PointCurves { master: pts(&[(0.0, 0.05), (0.25, 0.15), (0.5, 0.5), (0.75, 0.88), (1.0, 0.97)]), ..Default::default() });
    check("local curve: RGB only", &src, &raw, &rgb, &req);
    let channel = one(PointCurves { blue: pts(&[(0.0, 0.15), (0.5, 0.62), (1.0, 0.9)]), ..Default::default() });
    check("local curve: blue only", &src, &raw, &channel, &req);
    let mut s = DevelopSettings::default();
    let edit = cases().into_iter().find(|(name, _)| *name == "masks (local curves)").map(|c| c.1).unwrap();
    edit(&mut s);
    check("local curves", &src, &raw, &s, &req);
    let with = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu render").image;
    for m in &mut s.masks {
        m.curve = Default::default();
    }
    let without = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu render").image;
    let (mean, max, _) = diff(&with, &without);
    assert!(mean > 2.0 && max > 20, "the curves change the GPU render: mean {mean:.2}, max {max}");
}

#[test]
fn gpu_matches_cpu() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let mut worst = (0.0f64, 0u8);
    for (name, edit) in cases() {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        let (m, x) = check(name, &src, &raw, &s, &req);
        worst = (worst.0.max(m), worst.1.max(x));
    }
    eprintln!("worst: mean {:.4} LSB, max {} LSB", worst.0, worst.1);
}

/// Issue #523: a raw's clipped highlights rebuilt as the raw decode does it (fully clipped ones to the neutral of
/// the colour model applied after them, here a look whose rows don't sum to one) stay neutral when darkened, on
/// the GPU as on the CPU, and the two renders agree.
#[test]
fn clipped_highlights_stay_neutral_on_both() {
    if !gpu() {
        return;
    }
    let wb = [2.4f32, 1.0, 1.6];
    let look = lightcraft_color::Mat3([[0.42, 0.548, 0.04], [0.246, 0.728, 0.033], [-0.247, 0.679, 0.447]]);
    let luma = |c: [f64; 3]| (0..3).map(|i| c[i] * f64::from(lightcraft_color::LUMA_2020[i])).sum::<f64>();
    let n = look.inverse().unwrap().apply([1.0; 3]);
    let white = n.map(|v| (v * luma(look.apply([1.0; 3])) / luma(look.apply(n))) as f32);
    // a grey wall with a fully clipped light, a light clipped in green only, and a dark bar with a purple fringe
    // in front of the second
    let mut cam = Rgb32f::from_fn(320, 240, |x, y| {
        let d = |cx: f32| ((x as f32 - cx).powi(2) + (y as f32 - 120.0).powi(2)).sqrt();
        if d(90.0) < 50.0 {
            [1.0; 3]
        } else if (226..232).contains(&x) && (70..170).contains(&y) {
            [0.02, 0.03, 0.02]
        } else if (x == 225 || x == 232) && (70..170).contains(&y) {
            [0.3, 0.25, 0.6]
        } else if d(228.0) < 50.0 {
            [0.6 / wb[0], 1.0, 0.7 / wb[2]]
        } else {
            [0.3 / wb[0], 0.3, 0.3 / wb[2]]
        }
    });
    lightcraft_raw::highlight::reconstruct_with(&mut cam, wb, 0.99, white);
    let m = look.to_f32();
    let src = Arc::new(cam.map(|p| {
        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        std::array::from_fn(|i| (m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]).max(0.0))
    }));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(320, 240);
    let mut h100 = DevelopSettings::default();
    h100.light.highlights = -100.0;
    let mut issue = DevelopSettings::default();
    let l = &mut issue.light;
    (l.exposure, l.contrast, l.highlights, l.shadows, l.whites, l.blacks) = (-0.88, 5.0, -75.0, 52.0, 6.0, -37.0);
    for (name, s) in [("clipped highlights -100", h100), ("clipped highlights #523", issue)] {
        check(name, &src, &info, &s, &req);
        let cpu = render(&src, &info, &s, &req).image;
        let gpu = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu render").image;
        for (who, img) in [("CPU", &cpu), ("GPU", &gpu)] {
            let p = img.get(90, 120);
            assert!(p[1] < 250 && p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) <= 1, "{name} {who}: clipped light {p:?}");
        }
    }
}

/// Black pixels have no hue. The GPU's `atan2(0, 0)` is undefined (NaN on some GPUs), which made
/// every exactly black pixel NaN once a colour tool ran, and a lightening vignette then showed it:
/// the CPU lifted the black corners, the GPU left them black.
#[test]
fn black_pixels_match_under_colour_tools_and_a_light_vignette() {
    if !gpu() {
        return;
    }
    let base = scene(0, 320, 240);
    // black bars across the frame, reaching into the corners the vignette lightens
    let src = Arc::new(Rgb32f::from_fn(320, 240, |x, y| if y % 40 < 8 || x % 64 < 6 { [0.0; 3] } else { base.get(x, y) }));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(320, 240);
    for (name, f) in [
        ("black, light vignette + saturation", (|s: &mut DevelopSettings| s.color.saturation = 40.0) as fn(&mut DevelopSettings)),
        ("black, light vignette + vibrance", |s| s.color.vibrance = 30.0),
        ("black, light vignette + mixer", |s| s.mixer.yellow.hue = 30.0),
    ] {
        let mut s = DevelopSettings::default();
        s.vignette.amount = 25.0;
        s.vignette.style = VignetteStyle::HighlightPriority;
        f(&mut s);
        check(name, &src, &info, &s, &req);
        let gpu = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu render").image;
        assert!(gpu.get(0, 0)[1] > 0, "{name}: the black corner is not lightened on the GPU");
    }
}

#[test]
fn rendered_sources_and_other_scenes() {
    if !gpu() {
        return;
    }
    // A display-referred source (JPEG-like: display tone map) and other scenes / sizes / draft.
    let jpeg = SourceInfo::default();
    for (i, (w, h)) in [(3usize, (800usize, 533usize)), (5, (640, 960)), (7, (1200, 800))] {
        let src = scene(i, w, h);
        let mut s = DevelopSettings::default();
        typical(&mut s);
        s.color.vibrance = 25.0;
        check(&format!("scene {i} display-referred"), &src, &jpeg, &s, &RenderRequest::fit(700, 700));
        let draft = RenderRequest { quality: Quality::Draft, ..RenderRequest::fit(500, 500) };
        check(&format!("scene {i} draft"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &draft);
        check(&format!("scene {i} full size"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
    }
}

#[test]
fn geometry_variants() {
    if !gpu() {
        return;
    }
    let src = scene(2, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    use Orientation::*;
    for o in [Normal, Rotate90, Rotate180, Rotate270, FlipH, Transverse, FlipV, Transpose] {
        for (crop, req) in [(false, RenderRequest::fit(900, 900)), (true, RenderRequest::fit(500, 500))] {
            let mut s = DevelopSettings { orientation: o, ..Default::default() };
            if crop {
                s.crop.geometry.rect = Rect::new(0.2, 0.1, 0.9, 0.8);
                s.crop.geometry.angle = -4.0;
                s.crop.flip_v = true;
            }
            check(&format!("{o:?} crop={crop}"), &src, &raw, &s, &req);
        }
    }
}

#[test]
fn embedded_lens_perspective_edges_match() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, EmbeddedWarp};
    let src = scene(2, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    // The unrotated case includes a position only 0.000035 px outside the edge.
    // f32 classification previously sampled the photo instead of blank canvas.
    // Embedded DNG lens corrections (per-plane warp + vignette) with manual CA.
    let lens = EmbeddedLens {
        warp: Some(EmbeddedWarp {
            planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002], [1.0, -0.028, 0.01, 0.0, 0.001, -0.002], [1.0, -0.026, 0.01, 0.0, 0.001, -0.002]],
            center: Point::new(0.52, 0.48),
            radius: 0.6,
        }),
        vignette: Some(EmbeddedVignette { k: [0.4, -0.1, 0.02, 0.0, 0.0].into(), center: Point::new(0.5, 0.5), radius: 0.6 }),
        stages: Default::default(),
        source: Default::default(),
    };
    let info = SourceInfo { lens: Some(lens), ..raw };
    let mut s = DevelopSettings::default();
    s.optics.lens_profile = true;
    s.optics.ca_red = 30.0;
    s.geometry.horizontal = -15.0;
    check("embedded lens + perspective", &src, &info, &s, &RenderRequest::fit(700, 700));
    s.orientation = Orientation::Rotate270;
    check("embedded lens rotated", &src, &info, &s, &RenderRequest::fit(700, 700));
}

#[test]
fn steep_database_shading_matches_cpu_through_the_gain_cap() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette};
    let src = scene(2, 600, 400);
    let vignette = EmbeddedVignette {
        k: lightcraft_develop::VignettePolynomial::Attenuation { attenuation: [-0.8, -0.3, 0.05] },
        center: Point::new(0.5, 0.5),
        radius: 0.6,
    };
    let info = SourceInfo { raw: true, lens: Some(EmbeddedLens { vignette: Some(vignette), ..Default::default() }), ..Default::default() };
    let mut s = DevelopSettings::default();
    s.optics.lens_profile = true;
    s.light.exposure = -3.0;
    check("wide-end shading", &src, &info, &s, &RenderRequest::fit(600, 400));
}

#[test]
fn cached_renders_match_uncached() {
    if !gpu() {
        return;
    }
    // Slider drags reuse device-resident stages: the result must equal a fresh render.
    let src = scene(1, 900, 600);
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(640, 640);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    for k in 0..4 {
        s.light.exposure = 0.1 * k as f64;
        s.effects.clarity = 10.0 + 5.0 * (k / 2) as f64;
        s.detail.nr_luminance = 20.0 + 10.0 * (k % 2) as f64;
        let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
        let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
        assert_eq!(warm.image, fresh.image, "step {k}");
    }
}

/// Mask alphas kept on the device across a slider drag: a warm render equals a fresh one whatever
/// the edit (one each mask reads, and ones none of them read), the CPU's result within the bounds,
/// and the alphas count in the stages' device bytes.
#[test]
fn cached_renders_with_masks_match_uncached() {
    if !gpu() {
        return;
    }
    let src = scene(1, 900, 600);
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(640, 640);
    let comp = |shape: MaskShape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
    let mask = |id: u32, shape: MaskShape| Mask { id, components: vec![comp(shape)], ..Default::default() };
    let mut s = DevelopSettings::default();
    typical(&mut s);
    let stroke = BrushStroke { points: (0..10).map(|k| Point::new(0.1 + 0.07 * k as f64, 0.6)).collect(), size: 0.04, ..Default::default() };
    s.masks = vec![
        mask(1, MaskShape::Radial { center: Point::new(0.4, 0.5), rx: 0.3, ry: 0.2, angle: 0.0, feather: 50.0, invert: false }),
        mask(2, MaskShape::Brush { strokes: vec![stroke] }),
        mask(3, MaskShape::LuminanceRange { lo: 0.3, hi: 0.7, lo_feather: 0.1, hi_feather: 0.1 }),
        // no kernel: evaluated on the CPU and uploaded
        mask(4, MaskShape::Subject),
    ];
    for (i, m) in s.masks.iter_mut().enumerate() {
        m.adjust.exposure = 0.3 * i as f64 - 0.4;
        m.adjust.clarity = 20.0;
    }
    let steps: Vec<Box<dyn Fn(&mut DevelopSettings)>> = vec![
        Box::new(|_| {}),
        Box::new(|s| s.light.exposure = 0.8),
        Box::new(|s| s.masks[0].adjust.exposure = 1.0),
        Box::new(|s| s.masks[3].adjust.amount = 50.0),
        Box::new(|s| {
            s.masks[0].components[0].shape =
                MaskShape::Radial { center: Point::new(0.6, 0.4), rx: 0.2, ry: 0.2, angle: 0.0, feather: 30.0, invert: false }
        }),
        Box::new(|s| s.masks.swap(1, 2)),
        Box::new(|s| {
            s.wb.mode = WbMode::Custom;
            s.wb.temp = 4300.0;
        }),
        // a perspective warp, then an old mask (on the corrected frame) with the same coordinates
        Box::new(|s| s.geometry.vertical = 25.0),
        Box::new(|s| s.masks[0].on_photo = false),
        Box::new(|s| s.geometry.vertical = 0.0),
        Box::new(|s| s.masks[1].visible = false),
    ];
    for (i, step) in steps.iter().enumerate() {
        step(&mut s);
        let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
        let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
        assert_eq!(warm.image, fresh.image, "step {i}");
    }
    check("masks after a cached drag", &src, &info, &s, &req);
    // three visible masks of 4 B/px held on the device besides the stages
    let out = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu").image;
    let n = out.width * out.height;
    let with = lightcraft_gpu::stage_bytes(&cache);
    s.masks.clear();
    let fresh = StageCache::default();
    lightcraft_gpu::render(&src, &info, &s, &req, Some(&fresh)).expect("gpu");
    assert!(with >= lightcraft_gpu::stage_bytes(&fresh) + 3 * 4 * n, "{with}");
}

/// A stroke zigzagging across the frame from height `y0` to `y1`, `passes` times.
fn zigzag(passes: usize, y0: f64, y1: f64) -> BrushStroke {
    let points = (0..=passes).map(|k| Point::new(if k % 2 == 0 { 0.05 } else { 0.95 }, y0 + (y1 - y0) * k as f64 / passes as f64)).collect();
    BrushStroke { points, size: 0.02, feather: 60.0, flow: 40.0, ..Default::default() }
}

/// `s` with pen pressure that changes along it.
fn pressed(s: BrushStroke) -> BrushStroke {
    BrushStroke { pressure: (0..s.points.len()).map(|k| if k % 2 == 0 { 0.4 } else { 1.0 }).collect(), ..s }
}

fn brush_mask(strokes: Vec<BrushStroke>) -> Mask {
    Mask {
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 1.5, ..Default::default() },
        ..Default::default()
    }
}

fn strokes_of(s: &mut DevelopSettings) -> &mut Vec<BrushStroke> {
    match &mut s.masks[0].components[0].shape {
        MaskShape::Brush { strokes } => strokes,
        _ => panic!("a brush"),
    }
}

/// What brushes have painted is kept on the device while a mask is edited: a warm render equals a
/// fresh one after every edit, and a stroke that grows is the only one rasterized again.
#[test]
fn painting_goes_on_from_the_strokes_already_painted() {
    if !gpu() {
        return;
    }
    let src = scene(1, 360, 240);
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(240, 160);
    let erase = BrushStroke { erase: true, flow: 100.0, ..zigzag(1, 0.2, 0.7) };
    let strokes = vec![zigzag(3, 0.1, 0.4), pressed(zigzag(4, 0.3, 0.6)), erase, zigzag(1, 0.7, 0.8)];
    let mut s = DevelopSettings { masks: vec![brush_mask(strokes)], ..Default::default() };
    let step = |name: &str, s: &DevelopSettings| {
        let before = lightcraft_gpu::strokes_painted(&cache);
        let warm = lightcraft_gpu::render(&src, &info, s, &req, Some(&cache)).expect("gpu");
        let fresh = lightcraft_gpu::render(&src, &info, s, &req, None).expect("gpu");
        assert_eq!(warm.image, fresh.image, "{name}");
        lightcraft_gpu::strokes_painted(&cache) - before
    };
    let grow = |s: &mut DevelopSettings, x: f64| {
        if let Some(last) = strokes_of(s).last_mut() {
            last.points.push(Point::new(x, 0.9));
        }
    };
    step("first", &s);
    grow(&mut s, 0.2);
    step("first growth", &s);
    let bytes = lightcraft_gpu::stage_bytes(&cache);
    for x in [0.5, 0.8] {
        grow(&mut s, x);
        assert_eq!(step("growth", &s), 1, "only the growing stroke");
        assert_eq!(lightcraft_gpu::stage_bytes(&cache), bytes, "a growing stroke keeps no more planes");
    }
    strokes_of(&mut s).push(zigzag(1, 0.5, 0.55));
    assert_eq!(step("new stroke", &s), 1, "only the new stroke");
    strokes_of(&mut s).pop();
    assert_eq!(step("undo", &s), 0, "kept");
    s.masks[0].components[0].invert = true;
    step("invert", &s);
    s.light.exposure = 0.5;
    step("exposure", &s);
    strokes_of(&mut s)[0].flow = 80.0;
    step("an earlier stroke edited", &s);
    grow(&mut s, 0.3);
    step("growth after it", &s);
    s.masks[0].on_photo = !s.masks[0].on_photo;
    step("on photo", &s);
    strokes_of(&mut s).swap(1, 2);
    step("reorder", &s);
    grow(&mut s, 0.6);
    step("growth before the brush goes", &s);
    let bytes = lightcraft_gpu::stage_bytes(&cache);
    s.masks[0].components[0].shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.3, ry: 0.2, angle: 0.0, feather: 50.0, invert: false };
    step("no longer a brush", &s);
    assert!(lightcraft_gpu::stage_bytes(&cache) < bytes, "its planes are dropped");
}

/// A brush of more dabs than one dispatch takes is painted on the device in several, a longer
/// stroke in parts, and matches the CPU.
#[test]
fn brushes_past_one_dispatch_stay_on_the_gpu() {
    if !gpu() {
        return;
    }
    let src = scene(1, 200, 150);
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(200, 150);
    let mut many: Vec<_> = (0..32).map(|k| zigzag(1, 0.025 * k as f64, 0.025 * k as f64 + 0.2)).collect();
    many[20].erase = true;
    let cases = [
        ("many strokes", many),
        // (over twice a dispatch: it has a middle part)
        ("one long stroke", vec![zigzag(60, 0.1, 0.9)]),
        ("one long pressed stroke, then a short one", vec![pressed(zigzag(60, 0.1, 0.9)), zigzag(1, 0.4, 0.6)]),
    ];
    for (name, strokes) in cases {
        let mut s = DevelopSettings { masks: vec![brush_mask(strokes)], ..Default::default() };
        let plan = lightcraft_pipeline::plan(&src, &info, &s, &req);
        let dabs: usize =
            strokes_of(&mut s.clone()).iter().map(|st| lightcraft_pipeline::masks::brush_dabs(st, &plan.frame, plan.w, plan.h).dabs.len()).sum();
        assert!(dabs > 4096, "{name}: {dabs} dabs");
        check(name, &src, &info, &s, &req);
        let cache = StageCache::default();
        for k in 0..3 {
            let before = lightcraft_gpu::strokes_painted(&cache);
            let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
            let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
            assert_eq!(warm.image, fresh.image, "{name}, step {k}");
            assert!(lightcraft_gpu::strokes_painted(&cache) > before, "{name}, step {k}: painted on the CPU");
            if let Some(last) = strokes_of(&mut s).last_mut() {
                // (a different end each time, so every extension lays new dabs)
                let end = Point::new(0.5 + 0.1 * k as f64, 0.95);
                last.points.push(end);
                if !last.pressure.is_empty() {
                    last.pressure.push(0.7);
                }
            }
        }
    }
}

/// Process V22's Exposure on a display-referred source compresses towards white instead of clipping
/// (`lightcraft_pipeline::finish::expose`): the GPU kernel follows the CPU.
#[test]
fn display_exposure_shoulder_matches() {
    if !gpu() {
        return;
    }
    let src = scene(1, 960, 640);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(960, 640);
    for ev in [0.3, 1.0, 2.5] {
        let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
        s.light.exposure = ev;
        check(&format!("V22 display Exposure +{ev}"), &src, &info, &s, &req);
        // Highlights after the compression takes the compressed luminance on both
        s.light.highlights = -60.0;
        check(&format!("V22 display Exposure +{ev}, Highlights -60"), &src, &info, &s, &req);
        // Dehaze before the compression, in the plain gain's domain of its airlight, on both
        s.effects.dehaze = 60.0;
        check(&format!("V22 display Exposure +{ev}, Highlights -60, Dehaze 60"), &src, &info, &s, &req);
        // a negative Dehaze adds its haze after the compression, towards the compressed airlight, on both
        s.effects.dehaze = -60.0;
        check(&format!("V22 display Exposure +{ev}, Highlights -60, Dehaze -60"), &src, &info, &s, &req);
        // an existing V19 edit keeps its plain gain on both
        s.process = Process::V19.version();
        check(&format!("V19 display Exposure +{ev}, Highlights -60, Dehaze -60"), &src, &info, &s, &req);
        s.effects.dehaze = 60.0;
        check(&format!("V19 display Exposure +{ev}, Highlights -60, Dehaze 60"), &src, &info, &s, &req);
    }
    // a mask brightening the whole frame takes the same shoulder on its own gain, on both
    let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
    s.masks.push(Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 4.0, ry: 4.0, angle: 0.0, feather: 0.0, invert: false },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 1.2, ..Default::default() },
        ..Default::default()
    });
    check("V22 local Exposure +1.2", &src, &info, &s, &req);
    s.light.exposure = 0.8;
    s.effects.dehaze = 60.0;
    check("V22 Exposure +0.8, local +1.2, Dehaze 60", &src, &info, &s, &req);
    // a warm white balance lifting channels past white, brought back by a mask darkening the whole frame: both
    // keep the order above white, also at a tiny Exposure
    let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
    (s.wb.mode, s.wb.temp) = (WbMode::Custom, 12000.0);
    s.masks.push(Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 4.0, ry: 4.0, angle: 0.0, feather: 0.0, invert: false },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: -1.5, ..Default::default() },
        ..Default::default()
    });
    // (a bright ramp, so the white balance lifts its top past white)
    let bright = Arc::new(Rgb32f::from_fn(960, 640, |x, _| [(0.6 + 0.4 * x as f32 / 959.0).powf(2.2); 3]));
    for ev in [0.01, 0.5] {
        s.light.exposure = ev;
        check(&format!("V22 warm white balance, Exposure +{ev}, mask -1.5"), &bright, &info, &s, &req);
    }
}

#[test]
fn v30_dehaze_matches_cpu() {
    use lightcraft_gpu::{Fault, inject_fault};
    use lightcraft_pipeline::PixelWindow;

    if !gpu() {
        return;
    }
    let src = Arc::new(lightcraft_scenes::hazy_valley(900, 600));
    let info = SourceInfo::default();
    let raw = SourceInfo { raw: true, ..Default::default() };
    let whole = RenderRequest::fit(660, 440);
    let mut s = DevelopSettings { process: Process::V30.version(), ..Default::default() };
    s.light.exposure = 1.0;
    for amount in [-100.0, -25.0, 25.0, 100.0] {
        s.effects.dehaze = amount;
        check(&format!("V30 exposed Dehaze {amount}"), &src, &info, &s, &whole);
        check(&format!("V30 raw Dehaze {amount}"), &src, &raw, &s, &whole);
    }

    let mask = |dehaze| Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, 0.2), end: Point::new(0.5, 0.7) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { dehaze, ..Default::default() },
        ..Default::default()
    };
    s.effects.dehaze = 70.0;
    s.masks = vec![mask(90.0)];
    let window = PixelWindow { x: 390, y: 270, w: 740, h: 500 };
    let req = RenderRequest { window: Some(window), ..RenderRequest::fit(1500, 1000) };
    check("V30 global and local Dehaze past +100 in a window", &src, &info, &s, &req);
    // The proxy fits in this binding limit and the window's RGB must be rendered in bands.
    inject_fault(Fault::Limit(4 << 20));
    check("V30 positive Dehaze in a banded window", &src, &info, &s, &req);

    s.disabled_sections.push("effects".into());
    s.masks = vec![mask(-80.0)];
    inject_fault(Fault::Limit(4 << 20));
    check("V30 negative mask-only Dehaze in a banded window", &src, &info, &s, &req);
    let veiled = render(&src, &info, &s, &whole).image;
    s.masks.clear();
    assert!(veiled != render(&src, &info, &s, &whole).image, "the negative-only mask should change the render");
}

#[test]
fn v30_dehaze_uploads_once_per_map() {
    if !gpu() {
        return;
    }
    let src = Arc::new(lightcraft_scenes::hazy_valley(240, 160));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(240, 160);
    let cache = StageCache::default();
    let mut s = DevelopSettings { process: Process::V28.version(), ..Default::default() };
    let render = |s: &DevelopSettings| lightcraft_gpu::render(&src, &info, s, &req, Some(&cache)).expect("GPU render");
    s.effects.dehaze = 50.0;
    render(&s);
    s.process = Process::V30.version();
    s.effects.dehaze = 0.0;
    render(&s);
    assert_eq!(lightcraft_gpu::haze_uploads(&cache), 0);

    for (exposure, amount) in [(0.0, 50.0), (0.2, 80.0), (0.4, -70.0)] {
        s.light.exposure = exposure;
        s.effects.dehaze = amount;
        render(&s);
    }
    assert_eq!(lightcraft_gpu::haze_uploads(&cache), 1, "tone and Dehaze changes reuse the proxy");

    s.wb.mode = WbMode::Custom;
    s.wb.temp = 4000.0;
    render(&s);
    assert_eq!(lightcraft_gpu::haze_uploads(&cache), 2, "white balance changes the proxy");
}

/// Calibrated Contrast and Blacks, legacy Whites, combined edits, windows and cache reuse.
#[test]
fn light_v3_operators_match() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap()
    .with_chroma([1.3, 1.2, 1.1, 1.0, 0.9, 0.7, 0.5, 0.4])
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    for id in ["light.contrast", "light.whites", "light.blacks"] {
        for v in [-100.0, -50.0, 50.0, 100.0] {
            let mut s = DevelopSettings { process: Process::V4.version(), ..Default::default() };
            lightcraft_develop::controls::set(&mut s, id, v);
            check(&format!("V4 {id} {v}"), &src, &info, &s, &req);
            if id == "light.whites" {
                let mut old = s.clone();
                old.process = Process::V2.version();
                assert_eq!(
                    lightcraft_gpu::render(&src, &info, &s, &req, None).unwrap().image,
                    lightcraft_gpu::render(&src, &info, &old, &req, None).unwrap().image
                );
            }
        }
    }
    let mut s = DevelopSettings { process: Process::V4.version(), ..Default::default() };
    typical(&mut s);
    s.light.contrast = 35.0;
    s.light.whites = 40.0;
    s.light.blacks = -30.0;
    check("V4 combined, typical", &src, &info, &s, &req);
    s.color.vibrance = 30.0;
    s.vignette.amount = -20.0;
    check("V4 combined, colour", &src, &info, &s, &req);
    use lightcraft_pipeline::PixelWindow;
    let win = RenderRequest { window: Some(PixelWindow { x: 1200, y: 800, w: 640, h: 480 }), ..RenderRequest::fit(3000, 2000) };
    check("V4 combined, window", &src, &info, &s, &win);
    s.hdr.enabled = true;
    s.hdr.max_ev = 2.0;
    check("V4 HDR preview", &src, &info, &s, &req);
    // Visualize HDR combines separate HDR and SDR renders on the CPU.
    let overlay = RenderRequest { overlay: lightcraft_pipeline::Overlay::HdrRange, ..req };
    assert_eq!(lightcraft_gpu::try_render(&src, &info, &s, &overlay, None).err(), Some(lightcraft_gpu::Fallback::NotTried));
    s.hdr.enabled = false;
    let cache = StageCache::default();
    for k in 0..3 {
        s.light.exposure = 0.3 * k as f64;
        let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
        let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
        assert_eq!(warm.image, fresh.image, "exposure step {k}");
        check(&format!("V4 exposure step {k}"), &src, &info, &s, &req);
    }
}

/// Process V18's curve stage: Whites, the parametric curve, the point curves and Refine Saturation, on a camera curve
/// and without one, in SDR and HDR.
#[test]
fn curve_stage_matches() {
    if !gpu() {
        return;
    }
    use lightcraft_geom::Point;
    let src = scene(0, 960, 640);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let raw = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let v18 = || DevelopSettings { process: Process::V18.version(), ..Default::default() };
    for v in [-100.0, -30.0, 40.0, 100.0] {
        let mut s = v18();
        s.light.whites = v;
        check(&format!("V18 Whites {v}"), &src, &raw, &s, &req);
    }
    let mut s = v18();
    s.curve.highlights = -40.0;
    s.curve.lights = 25.0;
    s.curve.darks = -15.0;
    s.curve.shadows = 30.0;
    check("V18 parametric", &src, &raw, &s, &req);
    s.curve.master = vec![Point { x: 0.0, y: 0.05 }, Point { x: 0.5, y: 0.55 }, Point { x: 1.0, y: 0.95 }];
    s.curve.red = vec![Point { x: 0.0, y: 0.0 }, Point { x: 0.4, y: 0.5 }, Point { x: 1.0, y: 1.0 }];
    s.curve.blue = vec![Point { x: 0.0, y: 0.1 }, Point { x: 1.0, y: 0.9 }];
    s.light.whites = -25.0;
    check("V18 curves", &src, &raw, &s, &req);
    s.curve.refine_saturation = 30.0;
    check("V18 Refine Saturation", &src, &raw, &s, &req);
    check("V18 curves, no camera curve", &src, &SourceInfo::default(), &s, &req);
    s.curve.split_mid = 40.0;
    check("V18 other splits", &src, &raw, &s, &req);
    s.curve.split_mid = 50.0;
    s.hdr.enabled = true;
    s.hdr.max_ev = 2.0;
    check("V18 HDR preview", &src, &raw, &s, &req);
}

/// Process V22's mixer stage matches the CPU's, alone, with Calibration (still V7's operator), with the curve
/// stage after it, and with V7's colour tools (Saturation, B&W) that still follow.
#[test]
fn mixer_stage_matches() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let v22 = || DevelopSettings { process: Process::V22.version(), ..Default::default() };
    let mut s = v22();
    s.mixer.orange.sat = -60.0;
    s.mixer.blue.hue = -40.0;
    s.mixer.green.lum = 70.0;
    s.mixer.magenta.hue = 15.0;
    check("V22 mixer", &src, &raw, &s, &req);
    s.calibration.red_hue = 45.0;
    s.calibration.blue_sat = 60.0;
    s.calibration.shadows_tint = 30.0;
    check("V22 mixer and calibration", &src, &raw, &s, &req);
    s.curve.master = vec![Point { x: 0.0, y: 0.05 }, Point { x: 0.5, y: 0.6 }, Point { x: 1.0, y: 0.95 }];
    s.color.saturation = 20.0;
    check("V22 colour stage, curves, Saturation", &src, &raw, &s, &req);
    check("V22 colour stage, not raw", &src, &SourceInfo::default(), &s, &req);
    s.treatment = lightcraft_develop::Treatment::Bw;
    check("V22 colour stage, B&W", &src, &raw, &s, &req);
}

/// Process V22's measured Colour Grading matches the CPU's: single wheels, all four with Blending and Balance,
/// Luminance only, and together with the mixer stage, the curves and B&W.
#[test]
fn grading_stage_matches() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let v22 = || DevelopSettings { process: Process::V22.version(), ..Default::default() };
    let mut s = v22();
    s.grading.shadows = lightcraft_develop::Wheel { hue: 210.0, sat: 40.0, lum: 0.0 };
    check("V22 shadows wheel", &src, &raw, &s, &req);
    s.grading.midtones = lightcraft_develop::Wheel { hue: 45.0, sat: 22.0, lum: -20.0 };
    s.grading.highlights = lightcraft_develop::Wheel { hue: 46.0, sat: 80.0, lum: 30.0 };
    s.grading.global = lightcraft_develop::Wheel { hue: 300.0, sat: 15.0, lum: 10.0 };
    s.grading.blending = 70.0;
    s.grading.balance = -35.0;
    check("V22 four wheels", &src, &raw, &s, &req);
    let mut l = v22();
    l.grading.highlights.lum = -60.0;
    check("V22 grading Luminance only", &src, &raw, &l, &req);
    s.mixer.orange.sat = 40.0;
    s.curve.master = vec![Point { x: 0.0, y: 0.05 }, Point { x: 0.5, y: 0.6 }, Point { x: 1.0, y: 0.95 }];
    check("V22 grading, mixer, curves", &src, &raw, &s, &req);
    s.treatment = lightcraft_develop::Treatment::Bw;
    check("V22 grading, B&W", &src, &raw, &s, &req);
    // V18 and V19 keep the earlier mixer and grading, after the curve stage (#7576)
    s.treatment = lightcraft_develop::Treatment::Color;
    s.process = Process::V19.version();
    s.light.shadows = 40.0;
    check("V19 grading, mixer, curves, Shadows", &src, &raw, &s, &req);
}

/// Process V22's default curve for a raw whose profile has no tone curve (`default_tone`): the GPU applies it hue
/// preserving on linear ProPhoto channels as the CPU does, alone, with an exposure offset, with Exposure and
/// Contrast, with the curves and colour stages, and in HDR.
#[test]
fn default_tone_matches() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let req = RenderRequest::fit(720, 720);
    let v22 = || DevelopSettings { process: Process::V22.version(), ..Default::default() };
    let plain = SourceInfo { raw: true, default_tone: Some(0.0), ..Default::default() };
    check("V22 default curve", &src, &plain, &v22(), &req);
    let shifted = SourceInfo { default_tone: Some(-0.1), ..plain.clone() };
    let mut s = v22();
    s.light.exposure = 0.7;
    s.light.contrast = 30.0;
    check("V22 default curve, offset, Exposure, Contrast", &src, &shifted, &s, &req);
    s.mixer.orange.sat = 40.0;
    s.grading.shadows = lightcraft_develop::Wheel { hue: 210.0, sat: 40.0, lum: 0.0 };
    s.curve.master = vec![Point { x: 0.0, y: 0.05 }, Point { x: 0.5, y: 0.6 }, Point { x: 1.0, y: 0.95 }];
    check("V22 default curve, mixer, grading, curves", &src, &shifted, &s, &req);
    let mut h = v22();
    h.hdr.enabled = true;
    check("V22 default curve, HDR", &src, &plain, &h, &req);
    // V58's darkest tones, in a dark frame
    let dark = Arc::new(src.map(|c| c.map(|v| v / 64.0)));
    let v58 = DevelopSettings { process: Process::V58.version(), ..Default::default() };
    check("V58 default curve", &dark, &plain, &v58, &req);
    check("V58 default curve, offset", &dark, &shifted, &v58, &req);
    // process V49 adds an offset measured later
    let later = SourceInfo { default_tone_later: 0.35, ..plain };
    let mut v49 = DevelopSettings { process: Process::V49.version(), ..Default::default() };
    v49.color.vibrance = 60.0;
    check("V49 default curve, later offset, Vibrance", &src, &later, &v49, &req);
}

/// Process V41's Vibrance on a raw (`vibrance_stage`): the GPU applies it to the scene's light before the tone map as the
/// CPU does, on every raw tone curve and with a camera's exposure offset, both signs, with other sliders and in HDR, and
/// keeps the earlier Vibrance for black & white and for a JPEG.
#[test]
fn vibrance_stage_matches() {
    if !gpu() {
        return;
    }
    let src = scene(0, 480, 320);
    let req = RenderRequest::fit(360, 360);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let raw = SourceInfo { raw: true, ..Default::default() };
    let sources = [
        ("default curve", SourceInfo { default_tone: Some(0.0), ..raw.clone() }),
        ("default curve, offset", SourceInfo { default_tone: Some(0.4), ..raw.clone() }),
        ("profile curve", SourceInfo { camera_tone: Some(curve), camera_tone_rgb: true, ..raw.clone() }),
        ("camera curve", SourceInfo { camera_tone: Some(curve), ..raw.clone() }),
        ("generic curve", raw.clone()),
        ("JPEG", SourceInfo::default()),
    ];
    for vibrance in [-100.0, -35.0, 40.0, 100.0] {
        let mut s = DevelopSettings { process: Process::V41.version(), ..Default::default() };
        s.color.vibrance = vibrance;
        for (name, info) in &sources {
            check(&format!("V41 Vibrance {vibrance}, {name}"), &src, info, &s, &req);
        }
        let mut hdr = s.clone();
        (hdr.hdr.enabled, hdr.light.exposure) = (true, 1.5);
        check_hdr(&format!("V41 Vibrance {vibrance}, HDR"), &src, &sources[0].1, &hdr, &req, true);
        (s.light.exposure, s.light.contrast, s.light.shadows, s.color.saturation) = (0.6, 25.0, 40.0, 20.0);
        s.mixer.orange.sat = 30.0;
        check(&format!("V41 Vibrance {vibrance} with other sliders"), &src, &sources[1].1, &s, &req);
        s.treatment = lightcraft_develop::Treatment::Bw;
        check(&format!("V41 Vibrance {vibrance}, B&W"), &src, &sources[0].1, &s, &req);
    }
}

/// Process V22's Highlights relative to the frame's tonal range (`hs_range`): the GPU uses the plan's range as the CPU
/// does, darkening and brightening, with Shadows, with Exposure, and in a window of a larger frame.
#[test]
fn hs_range_matches() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let v22 = || DevelopSettings { process: Process::V22.version(), ..Default::default() };
    let mut s = v22();
    s.light.highlights = -100.0;
    check("V22 Highlights -100", &src, &raw, &s, &req);
    s.light.highlights = 60.0;
    s.light.shadows = 40.0;
    s.light.exposure = -0.5;
    check("V22 Highlights +60, Shadows, Exposure", &src, &raw, &s, &req);
    let win = RenderRequest { window: Some(lightcraft_pipeline::PixelWindow { x: 200, y: 120, w: 320, h: 240 }), ..req };
    check("V22 Highlights in a window", &src, &raw, &s, &win);
}

/// Process V58's Shadows relative to the frame, read through its small plane: both directions, with Highlights, Exposure,
/// Dehaze and Shadows in a mask, in a window and at a zoom.
#[test]
fn hs_range_shadows_match() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let mut s = DevelopSettings { process: Process::V58.version(), ..Default::default() };
    s.light.shadows = 100.0;
    check("V58 Shadows +100", &src, &raw, &s, &req);
    s.light.shadows = -100.0;
    check("V58 Shadows -100", &src, &raw, &s, &req);
    s.light.shadows = 70.0;
    s.light.highlights = -50.0;
    s.light.exposure = 0.7;
    s.effects.dehaze = 20.0;
    check("V58 Shadows, Highlights, Exposure, Dehaze", &src, &raw, &s, &req);
    // (Exposure compresses a rendered source towards white)
    check("V58 Shadows, Highlights, Exposure, Dehaze, rendered source", &src, &SourceInfo::default(), &s, &req);
    s.masks = vec![Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.9) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 0.5, shadows: 40.0, ..Default::default() },
        ..Default::default()
    }];
    check("V58 Shadows, in a mask too", &src, &raw, &s, &req);
    let zoomed = RenderRequest::fit(3600, 3600);
    for (req, window) in [
        (req, lightcraft_pipeline::PixelWindow { x: 400, y: 240, w: 320, h: 240 }),
        (zoomed, lightcraft_pipeline::PixelWindow { x: 1500, y: 900, w: 400, h: 300 }),
    ] {
        check("V58 Shadows in a window", &src, &raw, &s, &RenderRequest { window: Some(window), ..req });
    }
}

/// Issue #632: the Highlights / Shadows base of each process (V1: the edge-aware filter of log
/// luminance; V2 to V7: of its fine median, V8 on: of its detail-free plane, a radius that grows with the render) matches the CPU's, and
/// a warm cache never hands one process the other's base.
#[test]
fn highlights_shadows_base_matches_on_every_process() {
    if !gpu() {
        return;
    }
    let raw = SourceInfo { raw: true, ..Default::default() };
    let src = scene(0, 2400, 1600);
    let cache = StageCache::default();
    for &(w, h) in &[(720, 480), (2400, 1600)] {
        let req = RenderRequest::fit(w, h);
        for p in Process::ALL {
            let mut s = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
            s.light.highlights = -100.0;
            s.light.shadows = 60.0;
            check(&format!("{p:?} highlights/shadows {w}"), &src, &raw, &s, &req);
            typical(&mut s);
            check(&format!("{p:?} typical {w}"), &src, &raw, &s, &req);
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.9) },
                }],
                adjust: lightcraft_develop::LocalAdjustments { highlights: -70.0, shadows: 40.0, ..Default::default() },
                ..Default::default()
            }];
            check(&format!("{p:?} local highlights {w}"), &src, &raw, &s, &req);
        }
        for p in [Process::V1, Process::V2, Process::V4, Process::V8, Process::V1, Process::V2, Process::V4, Process::V8] {
            let mut s = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
            s.light.highlights = -100.0;
            let warm = lightcraft_gpu::render(&src, &raw, &s, &req, Some(&cache)).expect("gpu");
            let fresh = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu");
            assert_eq!(warm.image, fresh.image, "{p:?} at {w} px, cached");
        }
    }
}

#[test]
fn sharpening_matches_each_process_and_reduced_source() {
    if !gpu() {
        return;
    }
    let src = scene(0, 256, 192);
    let info = SourceInfo { raw: true, native_long: Some(1024), ..Default::default() };
    let req = RenderRequest::fit(128, 128);
    let cache = StageCache::default();
    for process in [Process::V1, Process::V2, Process::V3, Process::V2, Process::V3] {
        let mut s = DevelopSettings { process: process.version(), ..Default::default() };
        s.detail.sharpen_amount = 80.0;
        s.detail.sharpen_radius = 2.0;
        s.detail.sharpen_detail = 75.0;
        for nr in [0.0, 50.0, 20.0] {
            s.detail.nr_luminance = nr;
            check(&format!("{process:?} sharpening NR {nr}"), &src, &info, &s, &req);
            let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
            let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
            assert_eq!(warm.image, fresh.image, "{process:?} NR {nr}");
        }
    }
}

#[test]
fn overlays_match() {
    if !gpu() {
        return;
    }
    // Diagnostic overlays run on the finished 8-bit image, after either renderer.
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let s = DevelopSettings {
        point_colors: vec![lightcraft_develop::PointColor { lum: 0.6, chroma: 0.05, hue: 300.0, hue_shift: 50.0, range: 90.0, ..Default::default() }],
        ..Default::default()
    };
    let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::PointColorRange(0), ..RenderRequest::fit(640, 640) };
    check("point color range overlay", &src, &raw, &s, &req);
    // Visualize Spots is a binary threshold of a high-pass: a 1-LSB difference near the threshold
    // flips a pixel, so compare the share of differing pixels instead of LSBs.
    let s = DevelopSettings::default();
    for t in [20u8, 50, 90] {
        let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::Spots(t), ..RenderRequest::fit(640, 640) };
        let cpu = render(&src, &raw, &s, &req).image;
        let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
        let differ = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a != b).count() as f64 / cpu.data.len() as f64;
        let white = cpu.data.iter().filter(|p| p[0] == 255).count() as f64 / cpu.data.len() as f64;
        eprintln!("visualize spots t={t:<3}          white {:.3}%  differing {:.4}%", white * 100.0, differ * 100.0);
        assert!(differ < 0.002, "spots t={t}: {differ}");
    }
    // Mask overlays: the alpha the GPU evaluated (or, for a hidden mask, the CPU's) drawn the same way.
    let mut s = DevelopSettings::default();
    let stroke = BrushStroke { points: vec![Point::new(0.2, 0.3), Point::new(0.6, 0.5)], size: 0.05, ..Default::default() };
    s.masks = vec![
        Mask {
            id: 1,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.25, ry: 0.15, angle: 20.0, feather: 60.0, invert: false },
            }],
            ..Default::default()
        },
        Mask {
            id: 2,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
            ..Default::default()
        },
        Mask {
            id: 3,
            visible: false,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
            }],
            ..Default::default()
        },
    ];
    s.masks[0].adjust.exposure = 0.5;
    use lightcraft_pipeline::{MaskView, Overlay};
    for (id, view) in
        [(1, MaskView::Color), (2, MaskView::ColorOnBw), (2, MaskView::WhiteOnBlack), (3, MaskView::ImageOnWhite), (1, MaskView::ImageOnBlack)]
    {
        let req = RenderRequest { overlay: Overlay::Mask { id, view, color: [230, 30, 40], opacity: 50 }, ..RenderRequest::fit(640, 640) };
        check(&format!("mask {id} overlay {}", view.name()), &src, &raw, &s, &req);
    }
    // Alt-drag previews: clipping and greyscale on the finished image; the sharpening views from
    // each renderer's own detail planes (with sharpening on, and off: no texture plane then).
    let mut s = DevelopSettings::default();
    (s.light.whites, s.light.blacks, s.detail.sharpen_masking) = (80.0, -80.0, 40.0);
    for amount in [50.0, 0.0] {
        s.detail.sharpen_amount = amount;
        for o in [Overlay::ClipHighlights, Overlay::ClipShadows, Overlay::Grayscale, Overlay::SharpenDetail, Overlay::SharpenMask] {
            let req = RenderRequest { overlay: o, ..RenderRequest::fit(640, 640) };
            if matches!(o, Overlay::ClipHighlights | Overlay::ClipShadows) {
                // a binary view: a 1-LSB difference at 0 / 255 flips a channel, so compare shares
                let cpu = render(&src, &raw, &s, &req).image;
                let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
                let differ = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a != b).count() as f64 / cpu.data.len() as f64;
                assert!(differ < 0.002, "{o:?} sharpen {amount}: {differ}");
            } else if o == Overlay::Grayscale {
                check(&format!("{o:?} preview"), &src, &raw, &s, &req);
            } else {
                // the sharpening views amplify the detail planes (the mask through a steep
                // smoothstep): allow a few larger differences where the planes differ slightly
                let cpu = render(&src, &raw, &s, &req).image;
                let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
                let (mean, max, _) = diff(&cpu, &gpu);
                let far = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a[0].abs_diff(b[0]) > 8).count() as f64 / cpu.data.len() as f64;
                eprintln!("{o:?} sharpen {amount:<4}  mean {mean:.4}  max {max}  >8: {:.4}%", far * 100.0);
                assert!(mean < 1.0 && far < 0.005, "{o:?} sharpen {amount}: mean {mean:.4}, >8 LSB {far}");
            }
        }
    }
}

#[test]
fn red_eye_matches() {
    if !gpu() {
        return;
    }
    // A face-like patch with a red pupil (left) and a glowing pet pupil (right).
    let src = Arc::new(Rgb32f::from_fn(800, 400, |x, y| {
        let d = |cx: f32, cy: f32| ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
        if d(250.0, 200.0) < 20.0 {
            [0.55, 0.05, 0.04]
        } else if d(560.0, 190.0) < 24.0 {
            [0.5, 0.7, 0.3]
        } else if d(250.0, 200.0) < 40.0 || d(560.0, 190.0) < 45.0 {
            [0.12, 0.1, 0.08]
        } else {
            [0.45, 0.3, 0.22]
        }
    }));
    let info = SourceInfo::default();
    let eyes = vec![
        lightcraft_develop::RedEye { center: Point::new(0.31, 0.5), rx: 0.06, ry: 0.05, darken: 70.0, ..Default::default() },
        lightcraft_develop::RedEye {
            center: Point::new(0.7, 0.48),
            rx: 0.06,
            ry: 0.06,
            pupil_size: 60.0,
            pet: true,
            catchlight: Some(Point::new(-0.35, -0.35)),
            ..Default::default()
        },
    ];
    let s = DevelopSettings { red_eye: eyes.clone(), ..Default::default() };
    check("red + pet eye", &src, &info, &s, &RenderRequest::fit(800, 800));
    let g = lightcraft_gpu::render(&src, &info, &s, &RenderRequest::fit(800, 800), None).expect("gpu").image;
    let (red, pet) = (g.data[200 * 800 + 250], g.data[190 * 800 + 560]);
    assert!(red[0] < 80 && red[0].abs_diff(red[1]) < 10, "red pupil fixed on the GPU: {red:?}");
    assert!(pet[1] < 80 && pet[0].abs_diff(pet[1]) < 5, "pet pupil darkened on the GPU: {pet:?}");
    check("red + pet eye (small)", &src, &info, &s, &RenderRequest::fit(300, 300));
    // with a spot the scene-linear stage runs on the CPU (eyes included)
    let s = DevelopSettings {
        red_eye: eyes,
        spots: vec![Spot { points: vec![Point::new(0.1, 0.2)], size: 0.02, source_offset: Some(Point::new(0.05, 0.0)), ..Default::default() }],
        ..Default::default()
    };
    check("red eye + spot", &src, &info, &s, &RenderRequest::fit(600, 600));
}

fn saturated(s: &mut DevelopSettings) {
    typical(s);
    s.color.saturation = 70.0;
    s.color.vibrance = 40.0;
    s.curve.highlights = 30.0;
    s.curve.shadows = -20.0;
    s.grain.amount = 30.0;
}

#[test]
fn output_spaces_match() {
    if !gpu() {
        return;
    }
    // Export colour spaces: matrix to the target primaries, gamut mapping into the target gamut and
    // its encoding curve, on both renderers. Saturated edits push colours to the gamut edges.
    use lightcraft_pipeline::OutputSpace;
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for space in OutputSpace::ALL {
        for (name, edit) in [("typical", typical as Edit), ("saturated + curves + grain", saturated as Edit)] {
            let mut s = DevelopSettings::default();
            edit(&mut s);
            let req = RenderRequest { space, ..RenderRequest::fit(640, 640) };
            check(&format!("{space:?} {name}"), &src, &raw, &s, &req);
        }
    }
}

/// Process V52 darkens saturated colours past the peak: in the tone step, the output map, soft proofing, HDR and a
/// `.cube` LUT looked up or baked for a wider space, on both renderers.
#[test]
fn saturated_highlights_match() {
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::{OutputSpace, Proof};
    // reds from below the peak to past three stops over it, from saturated to pale
    let src = Arc::new(Rgb32f::from_fn(512, 64, |x, y| {
        let pale = y as f32 / 96.0;
        [1.0, 0.1 + pale, 0.04 + pale].map(|v| v * (0.1 + x as f32 / 48.0))
    }));
    let mut info = SourceInfo { raw: true, ..Default::default() };
    info.profiles.set("lut:gpu-test-v52", lightcraft_pipeline::imported::Registration { lut: Some(look_lut(17, 1.0)), ..Default::default() });
    let req = RenderRequest::fit(512, 64);
    let p3 = RenderRequest { space: OutputSpace::DisplayP3, ..req };
    let proof = Some(Proof { space: OutputSpace::Srgb, ..Default::default() });
    let mut s = DevelopSettings { process: Process::V52.version(), ..Default::default() };
    check("V52 SDR", &src, &info, &s, &req);
    // a camera profile without a tone curve: the default curve, per channel
    let per_channel = SourceInfo { raw: true, default_tone: Some(0.0), ..Default::default() };
    check("V52 per-channel curve", &src, &per_channel, &s, &req);
    check("V52 soft proof", &src, &info, &s, &RenderRequest { space: OutputSpace::Rec2020, proof, ..req });
    s.profile.id = "lut:gpu-test-v52".into();
    for amount in [100.0, 160.0] {
        s.profile.amount = amount;
        check(&format!("V52 LUT {amount} in P3"), &src, &info, &s, &p3);
    }
    s.hdr.enabled = true;
    s.hdr.max_ev = 1.0;
    check_hdr("V52 HDR", &src, &info, &s, &req, true);
    check_hdr("V52 HDR LUT in P3", &src, &info, &s, &p3, true);

    // a camera look whose chroma rebounds, on saturated colours exposed in quarter stops: the chroma path
    let knots = std::array::from_fn(|i| [(i + 1) as f32 / 33.0; 2]);
    let curve = lightcraft_pipeline::tone::CameraTone::new(knots).unwrap();
    let curve = curve.with_chroma([1.006, 0.996, 0.985, 0.866, 0.802, 0.996, 1.0, 1.0]).unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let reds = [[0.5, 0.05, 0.02], [0.5, 0.2, 0.02], [0.5, 0.1, 0.1], [0.5, 0.15, 0.15]];
    // the tone step's hue path fades out from cyan-blue to blue
    let blues = [[0.06, 0.04, 0.5], [0.04, 0.15, 0.5], [0.02, 0.42, 0.5], [0.4, 0.03, 0.5]];
    for (name, colours) in [("reds", reds), ("blues", blues)] {
        let ladder = Arc::new(Rgb32f::from_fn(512, 64, |x, y| colours[y / 16].map(|v: f32| v * 2f32.powf((x / 16) as f32 / 4.0))));
        let mut s = DevelopSettings { process: Process::V52.version(), ..Default::default() };
        check(&format!("V52 camera chroma, {name}"), &ladder, &info, &s, &req);
        s.hdr.enabled = true;
        s.hdr.max_ev = 1.0;
        check_hdr(&format!("V52 camera chroma HDR, {name}"), &ladder, &info, &s, &req, true);
    }

    // a look that boosts chroma leaves yellows with blue below zero, where the hue path fades out
    let curve = lightcraft_pipeline::tone::CameraTone::new(knots).unwrap().with_chroma([1.5; 8]).unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let yellows = [[0.5, 0.5, 0.0], [0.5, 0.45, 0.02], [0.5, 0.5, 0.05], [0.5, 0.35, 0.0]];
    let ladder = Arc::new(Rgb32f::from_fn(512, 64, |x, y| yellows[y / 16].map(|v: f32| v * 2f32.powf((x / 16) as f32 / 4.0))));
    check("V52 camera chroma, yellows", &ladder, &info, &DevelopSettings { process: Process::V52.version(), ..Default::default() }, &req);
}

#[test]
fn tint_directions_match_cpu_for_raw_and_rendered_sources() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::filled(64, 64, [0.18; 3]));
    for info in [
        SourceInfo::default(),
        SourceInfo { raw: true, relative_wb: true, ..Default::default() },
        SourceInfo { raw: true, as_shot_temp: 4200.0, as_shot_tint: 15.0, ..Default::default() },
    ] {
        for delta in [-50.0, 50.0] {
            let mut s = DevelopSettings::default();
            s.wb.mode = WbMode::Custom;
            s.wb.temp = info.as_shot_temp;
            s.wb.tint = info.as_shot_tint + delta;
            check("tint direction", &src, &info, &s, &RenderRequest::fit(64, 64));
        }
    }
}

#[test]
fn overlapping_mask_colours_match() {
    use lightcraft_develop::LocalAdjustments;
    if !gpu() {
        return;
    }
    let overlay = |id, rx, feather, color_hue, amount| Mask {
        id,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx, ry: rx, angle: 0.0, feather, invert: false },
        }],
        adjust: LocalAdjustments { color_hue, color_sat: 50.0, amount, ..Default::default() },
        ..Default::default()
    };
    let src = Arc::new(Rgb32f::filled(400, 400, [0.1; 3]));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(400, 400);
    let mut s = DevelopSettings {
        process: Process::V41.version(),
        masks: vec![overlay(1, 5.0, 0.0, 210.0, 100.0), overlay(2, 0.3, 100.0, 9.0, 200.0), overlay(3, 0.2, 60.0, 210.0, 100.0)],
        ..Default::default()
    };
    check("legacy mask colour", &src, &info, &s, &req);
    s.process = Process::V48.version();
    check("blended mask colours", &src, &info, &s, &req);
}

/// Each mask's own Point Color: two masks with different samples, the second overlapping the first (the masks'
/// samples apply in mask order, each weighted by its alpha), match the CPU; a black & white photo has none, on both.
#[test]
fn mask_point_color_matches() {
    use lightcraft_develop::{LocalAdjustments, PointColor};
    if !gpu() {
        return;
    }
    let radial = |x, rx| MaskShape::Radial { center: Point::new(x, 0.5), rx, ry: 0.4, angle: 0.0, feather: 60.0, invert: false };
    let mask = |id, shape, point_colors| Mask {
        id,
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
        point_colors,
        ..Default::default()
    };
    let warm =
        PointColor { lum: 0.62, chroma: 0.09, hue: 60.0, hue_shift: 60.0, sat_shift: 40.0, lum_shift: 20.0, range: 90.0, ..Default::default() };
    let cool =
        PointColor { lum: 0.5, chroma: 0.12, hue: 270.0, variance: -60.0, sat_shift: -40.0, hue_range: 80.0, range: 90.0, ..Default::default() };
    let grey = PointColor { lum: 0.4, chroma: 0.01, hue: 0.0, lum_shift: -30.0, range: 80.0, ..Default::default() };
    let mut s = DevelopSettings::default();
    s.light.exposure = 0.2;
    s.masks = vec![
        // ahead of the masks with samples, so a wrong table offset or mask index would show: one with no samples of
        // its own (only a tone slider), a hidden one and one whose Point Color section is off, both with samples
        Mask { adjust: LocalAdjustments { exposure: 0.3, ..Default::default() }, ..mask(3, radial(0.5, 0.5), Vec::new()) },
        Mask { visible: false, ..mask(4, radial(0.3, 0.3), vec![cool]) },
        Mask { disabled_sections: vec!["pointColor".into()], ..mask(5, radial(0.7, 0.3), vec![grey]) },
        mask(1, radial(0.35, 0.4), vec![warm, grey]),
        mask(2, radial(0.6, 0.35), vec![cool, warm]),
    ];
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    check("mask point colour", &src, &raw, &s, &req);
    // it does something: the same photo without the samples differs
    let mut plain = s.clone();
    plain.masks.iter_mut().for_each(|m| m.point_colors.clear());
    let (mean, _, _) = diff(&render(&src, &raw, &s, &req).image, &render(&src, &raw, &plain, &req).image);
    assert!(mean > 0.05, "the samples change the render ({mean:.4})");
    s.treatment = Treatment::Bw;
    check("mask point colour, B&W", &src, &raw, &s, &req);
}

#[test]
fn mask_hsl_mixer_matches_for_legacy_and_measured_processes() {
    use lightcraft_develop::{Hsl, LocalAdjustments, Mixer};

    if !gpu() {
        return;
    }
    let mask = |id, x, amount| Mask {
        id,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(x, 0.5), rx: 0.4, ry: 0.4, angle: 0.0, feather: 70.0, invert: false },
        }],
        adjust: LocalAdjustments { amount, ..Default::default() },
        ..Default::default()
    };
    let warm = Mixer { orange: Hsl { hue: 65.0, sat: -70.0, lum: 40.0 }, ..Default::default() };
    let cool = Mixer { blue: Hsl { hue: -75.0, sat: 50.0, lum: -30.0 }, ..Default::default() };
    let mut s = DevelopSettings {
        masks: vec![
            mask(1, 0.5, 100.0),
            Mask { mixer: cool, disabled_sections: vec!["mixer".into()], ..mask(2, 0.4, 100.0) },
            Mask { mixer: warm, ..mask(3, 0.4, 65.0) },
            Mask { mixer: cool, ..mask(4, 0.6, 140.0) },
        ],
        ..Default::default()
    };
    let src = Arc::new(Rgb32f::from_fn(180, 120, |_, y| if y < 60 { [0.30, 0.16, 0.05] } else { [0.04, 0.10, 0.40] }));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(180, 120);
    let mut neutral = s.clone();
    neutral.masks.iter_mut().for_each(|m| m.mixer = Mixer::default());
    for process in [Process::V17, Process::LATEST] {
        s.process = process.version();
        neutral.process = s.process;
        check("masked HSL mixer", &src, &info, &s, &req);
        let cpu = render(&src, &info, &s, &req).image;
        let plain = render(&src, &info, &neutral, &req).image;
        assert_ne!(cpu.data, plain.data, "{process:?}");
    }
    s.treatment = Treatment::Bw;
    neutral.treatment = Treatment::Bw;
    let gpu = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("GPU B&W mixer render");
    let plain = lightcraft_gpu::render(&src, &info, &neutral, &req, None).expect("GPU B&W render");
    assert_eq!(gpu.image.data, plain.image.data);
}

#[test]
fn extra_mask_amount_desaturates_without_reversing_orange() {
    use lightcraft_color::perceptual::{lch_to_lab, oklab_to_2020};
    if !gpu() {
        return;
    }
    let source = oklab_to_2020(lch_to_lab([0.78, 0.09, 50f32.to_radians()]));
    let src = Arc::new(Rgb32f::filled(64, 64, source));
    let req = RenderRequest::fit(64, 64);
    let info = SourceInfo::default();
    let mut mask = Mask {
        id: 1,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.5, ry: 0.5, angle: 0.0, feather: 0.0, invert: false },
        }],
        ..Default::default()
    };
    mask.mixer.orange.sat = -100.0;
    let mut settings = DevelopSettings { process: Process::V22.version(), masks: vec![mask], ..Default::default() };
    let chroma = |p: [u8; 4]| i16::from(p[0]) - i16::from(p[2]);
    let center = |s: &DevelopSettings| {
        let cpu = render(&src, &info, s, &req).image.get(32, 32);
        let gpu = lightcraft_gpu::try_render(&src, &info, s, &req, None).expect("GPU render without CPU fallback").image.get(32, 32);
        [chroma(cpu), chroma(gpu)]
    };
    let full = center(&settings);
    settings.masks[0].adjust.amount = 200.0;
    let stronger = center(&settings);
    for (full, stronger) in full.into_iter().zip(stronger) {
        assert!(stronger >= -1 && stronger < full, "{full} -> {stronger}");
    }
}

#[test]
fn overlapping_mask_grades_match_the_cpu() {
    use lightcraft_develop::{ColorGrading, LocalAdjustments, Wheel};
    if !gpu() {
        return;
    }
    let mask = |id, x, amount, grading| Mask {
        id,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(x, 0.5), rx: 0.4, ry: 0.4, angle: 0.0, feather: 65.0, invert: false },
        }],
        adjust: LocalAdjustments { amount, ..Default::default() },
        grading,
        ..Default::default()
    };
    let warm = ColorGrading { shadows: Wheel { hue: 30.0, sat: 55.0, lum: 10.0 }, blending: 70.0, ..Default::default() };
    let cool = ColorGrading { global: Wheel { hue: 240.0, sat: 40.0, lum: -15.0 }, ..Default::default() };
    let lum = ColorGrading { midtones: Wheel { lum: 40.0, ..Default::default() }, ..Default::default() };
    let s = DevelopSettings {
        grading: warm,
        masks: vec![
            mask(4, 0.5, 100.0, ColorGrading::default()),
            Mask { disabled_sections: vec!["grading".into()], ..mask(8, 0.5, 100.0, lum) },
            Mask { visible: false, ..mask(5, 0.5, 100.0, cool) },
            mask(9, 0.35, 65.0, warm),
            mask(2, 0.6, 125.0, cool),
            mask(3, 0.5, 40.0, lum),
        ],
        ..Default::default()
    };
    let src = scene(0, 640, 480);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(640, 480);
    check("mask color grades", &src, &info, &s, &req);
    let plain = DevelopSettings { masks: Vec::new(), ..s.clone() };
    let (mean, _, _) = diff(&render(&src, &info, &s, &req).image, &render(&src, &info, &plain, &req).image);
    assert!(mean > 0.05, "the mask grades affect the result ({mean:.4})");
}

/// Issue #323: windows of a zoomed frame. The GPU renders the window like the CPU does: the
/// vignette and airlight belong to the whole frame, spots grow the window they work on.
#[test]
fn windows_match() {
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::PixelWindow;
    let src = scene(1, 960, 640);
    let info = SourceInfo { raw: true, ..Default::default() };
    let win = PixelWindow { x: 1200, y: 800, w: 640, h: 480 };
    let req = RenderRequest { window: Some(win), ..RenderRequest::fit(3000, 2000) };
    let mut cases = cases();
    cases.push(("vignette at the corner", |s| {
        s.vignette.amount = -80.0;
        s.vignette.midpoint = 10.0;
    }));
    cases.push(("spot reading from outside", |s| {
        s.spots.push(Spot {
            points: vec![Point::new(0.45, 0.45)],
            size: 0.03,
            feather: 30.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.15, 0.0)),
            ..Default::default()
        });
    }));
    for (name, edit) in cases {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        let name = format!("window: {name}");
        check(&name, &src, &info, &s, &req);
    }
    // the corner window (where the vignette is strong)
    let mut s = DevelopSettings::default();
    s.vignette.amount = -80.0;
    s.vignette.midpoint = 10.0;
    let corner = RenderRequest { window: Some(PixelWindow { x: 2360, y: 1520, w: 640, h: 480 }), ..RenderRequest::fit(3000, 2000) };
    check("window: vignette corner", &src, &info, &s, &corner);
    // Apple ProRAW: Lightroom's Highlights / Shadows read the whole frame's neighbourhood
    let proraw = SourceInfo { proraw: Some(proraw_tone()), ..info };
    let mut s = DevelopSettings { process: Process::V17.version(), ..DevelopSettings::default() };
    assert!(lightcraft_pipeline::proraw::active(&s, &proraw).is_some());
    (s.light.contrast, s.light.highlights, s.light.shadows, s.light.whites) = (25.0, -60.0, 60.0, -20.0);
    check("window: ProRAW highlights / shadows", &src, &proraw, &s, &req);
}

/// Issue #323: a window of a big photo is cut from the whole source on the device (288 MB for 24 MP).
/// Keeping that upload with the view's stages counted it against the stage budget on every tick of
/// a drag and got the stages cleared, and the upload and resampling redone: the window's stages are
/// its own pixels, not the photo's.
// (these two share the process's one big source: a test lock keeps them from replacing each other's)
static BIG_SOURCE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The big photo of these tests: 10.24 MP, a 117 MiB source. That is over what a view keeps with its
/// stages (96 MiB, so it is shared) and within a 128 MiB storage binding (the WebGPU default, and
/// the limit of Mesa's lavapipe), so the source goes to the device on every adapter. A source
/// over the device's limit is resampled on the CPU instead and never uploaded, which would leave
/// these tests nothing to check.
const BIG: usize = 3200;

#[test]
fn a_window_does_not_keep_the_whole_source_on_the_device() {
    let _lock = BIG_SOURCE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::PixelWindow;
    let src = scene(1, BIG, BIG);
    let info = SourceInfo { raw: true, ..Default::default() };
    let stages = StageCache::default();
    let s = DevelopSettings::default();
    let req = RenderRequest { window: Some(PixelWindow { x: 2000, y: 1500, w: 640, h: 480 }), ..RenderRequest::fit(BIG, BIG) };
    let _ = lightcraft_gpu::render(&src, &info, &s, &req, Some(&stages)).expect("gpu render");
    let held = lightcraft_gpu::stage_bytes(&stages);
    assert!(held < 100 << 20, "the view's GPU stages hold {} MiB for a 640×480 window", held >> 20);
    // …and the next tick of a drag reuses what is there
    let mut s2 = s.clone();
    s2.light.exposure = 0.5;
    let again = lightcraft_gpu::render(&src, &info, &s2, &req, Some(&stages)).expect("gpu render");
    assert_eq!((again.image.width, again.image.height), (640, 480));
    assert!(lightcraft_gpu::stage_bytes(&stages) < 100 << 20);
}

/// …but the source is uploaded once for every window of every view of the photo, not once per
/// window: panning at 1:1, and the Before and After windows, share one device copy of it, which
/// goes when the app idles (`trim_pool(0)`).
#[test]
fn windows_of_a_big_photo_share_one_uploaded_source() {
    let _lock = BIG_SOURCE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::PixelWindow;
    let src = scene(1, BIG, BIG);
    let info = SourceInfo { raw: true, ..Default::default() };
    let s = DevelopSettings::default();
    let (after, before) = (StageCache::default(), StageCache::default());
    let at = |x: usize| RenderRequest { window: Some(PixelWindow { x, y: 1500, w: 640, h: 480 }), ..RenderRequest::fit(BIG, BIG) };
    let start = lightcraft_gpu::source_uploads();
    for (cache, x) in [(&after, 1000), (&after, 1256), (&after, 1512), (&before, 1512), (&before, 1768)] {
        lightcraft_gpu::render(&src, &info, &s, &at(x), Some(cache)).expect("gpu render");
    }
    assert_eq!(lightcraft_gpu::source_uploads() - start, 1, "one upload for five windows of two views");
    assert!(lightcraft_gpu::shared_source_bytes() >= BIG * BIG * 12, "{}", lightcraft_gpu::shared_source_bytes());
    assert!(lightcraft_gpu::stage_bytes(&after) < 100 << 20, "and it is not in the views' stages");
    lightcraft_gpu::trim_pool(0);
    assert_eq!(lightcraft_gpu::shared_source_bytes(), 0, "an idle app gives it back");
    lightcraft_gpu::render(&src, &info, &s, &at(1000), Some(&after)).expect("gpu render");
    assert_eq!(lightcraft_gpu::source_uploads() - start, 2);
}

/// A negative converted with its tones above white kept (process V53) renders on the GPU as on the CPU.
#[test]
fn converted_negatives_with_headroom_match_cpu() {
    if !gpu() {
        return;
    }
    // From past the preset's black to well past its white, with a little colour.
    let src = Arc::new(Rgb32f::from_fn(320, 240, |x, y| {
        let u = x as f32 / 319.0 * 1.4;
        [0.62, 0.33, 0.12].map(|base: f32| base * (-u * 3.6 * (1.0 + 0.1 * (y as f32 / 239.0 - 0.5))).exp2())
    }));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(320, 240);
    for (name, edit) in cases() {
        for (exposure, whites, blacks) in [(0.0, 0.0, 0.0), (-2.0, 0.0, 0.0), (0.0, -100.0, 0.0), (0.0, 0.0, -60.0)] {
            let mut s = DevelopSettings::default();
            edit(&mut s);
            s.negative.enabled = true;
            s.light.exposure += exposure;
            s.light.whites += whites;
            s.light.blacks += blacks;
            check(&format!("converted negative, exposure {exposure}, whites {whites}, blacks {blacks}, {name}"), &src, &info, &s, &req);
        }
    }
}

/// Raw decoding keeps negative channels (near-black sensor noise through a saturating camera matrix, a NIKON D780
/// profile's): pushed and edited, the GPU renders them as the CPU does.
#[test]
fn negative_channels_match_cpu() {
    if !gpu() {
        return;
    }
    let m = [[3.48f32, -2.41, -0.06], [-0.41, 1.57, -0.16], [0.32, -1.86, 2.58]];
    let noise = |x: usize, y: usize, c: usize| {
        let h = ((x * 7919 + y * 104_729 + c * 1_299_709) as u32).wrapping_mul(2_654_435_761);
        (h >> 8) as f32 / (1u32 << 24) as f32 * 0.008 - 0.004
    };
    let src = Arc::new(Rgb32f::from_fn(320, 240, |x, y| {
        let g = 0.0005 * 1.02f32.powi(x as i32);
        let cam: [f32; 3] = std::array::from_fn(|c| g + noise(x, y, c));
        std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2])
    }));
    assert!(src.data.iter().flatten().any(|v| *v < 0.0));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(320, 240);
    for (name, edit) in cases() {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        s.light.exposure += 4.0;
        check(&format!("negatives +4 EV, {name}"), &src, &info, &s, &req);
    }
}

/// A non-trivial 3D LUT (cross-process look: lifted blacks, warm highlights, swapped-ish blues).
fn look_lut(n: usize, domain_max: f32) -> lightcraft_pipeline::lut::Lut3d {
    let mut data = Vec::with_capacity(n * n * n);
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let c = [r, g, b].map(|v| v as f32 / (n - 1) as f32 * domain_max);
                data.push([
                    (0.06 + 0.9 * c[0].powf(0.9) + 0.05 * c[2]).min(1.0),
                    (0.04 + 0.92 * c[1] * (1.0 - 0.1 * c[2])).min(1.0),
                    (0.1 + 0.6 * c[2] + 0.2 * c[0] * c[1]).min(1.0),
                ]);
            }
        }
    }
    lightcraft_pipeline::lut::Lut3d { size: n, data, domain_min: [0.0; 3], domain_max: [domain_max; 3], title: None }
}

/// LUT profiles render on the GPU (the table is applied after grain, blended by the amount).
#[test]
fn lut_profiles_match() {
    if !gpu() {
        return;
    }
    let src = scene(1, 900, 600);
    let mut raw = SourceInfo { raw: true, ..Default::default() };
    // (the render resolves imported profiles through its source info's snapshot of them)
    // (cells narrower than the bake's grid: in P3 such a LUT is looked up in sRGB for each pixel, not baked, as are
    // the domain LUT, whose points lie between the grid's, and any LUT above Amount 100)
    let narrow = lightcraft_pipeline::lut::Lut3d { domain_min: [0.3; 3], domain_max: [0.35; 3], ..look_lut(5, 1.0) };
    for (id, lut) in [("lut:gpu-test-17", look_lut(17, 1.0)), ("lut:gpu-test-domain", look_lut(9, 1.2)), ("lut:gpu-test-narrow", narrow)] {
        raw.profiles.set(id, lightcraft_pipeline::imported::Registration { lut: Some(lut), ..Default::default() });
    }
    for (id, amount) in [
        ("lut:gpu-test-17", 100.0),
        ("lut:gpu-test-17", 160.0),
        ("lut:gpu-test-domain", 60.0),
        ("lut:gpu-test-narrow", 100.0),
        ("lut:gpu-test-narrow", 50.0),
    ] {
        for (name, edit) in [("default", (|_| {}) as Edit), ("saturated + curves + grain", saturated as Edit)] {
            let mut s = DevelopSettings::default();
            edit(&mut s);
            s.profile.id = id.into();
            s.profile.amount = amount;
            check(&format!("{id} {amount} {name}"), &src, &raw, &s, &RenderRequest::fit(640, 640));
            // (outside sRGB output the LUT is baked for the space, or looked up in sRGB when the bake can't give it)
            let p3 = RenderRequest { space: lightcraft_pipeline::OutputSpace::DisplayP3, ..RenderRequest::fit(640, 640) };
            check(&format!("{id} {amount} {name} in P3"), &src, &raw, &s, &p3);
        }
    }
}

/// Profiles with a colour table render on the GPU as on the CPU, the table baked for the render's output: in SDR into
/// the output space and into a display's, and in HDR into the output space (the float HDR render doesn't go into a
/// display's space, so there is no display case for it; `lut_profiles_match` covers `.cube` LUTs only). Tables that clip
/// to their space (sRGB, and Rec. 2020: wider than the output, baked past SDR white in HDR) and one that extends it,
/// at Amounts within and past full strength.
#[test]
fn colour_table_profiles_match() {
    if !gpu() {
        return;
    }
    let src = scene(1, 900, 600);
    let mut info = SourceInfo { raw: true, ..Default::default() };
    let curved = |c: [f64; 3]| [c[0].powf(1.3), (0.7 * c[1] + 0.3 * c[2]).sqrt(), c[2] * (0.6 + 0.4 * c[0])];
    let tables = [("lut:gpu-test-table-clip", 0, 0), ("lut:gpu-test-table-extend", 0, 1), ("lut:gpu-test-table-clip-2020", 4, 0)];
    for (id, primaries, gamut) in tables {
        let text = lightcraft_pipeline::color_table::decode::encode::table(17, curved, (primaries, 1, gamut, 0.0, 2.0));
        let table = lightcraft_pipeline::color_table::decode(&text).unwrap();
        info.profiles.set(id, lightcraft_pipeline::imported::Registration { table: Some(table), ..Default::default() });
    }
    let req = RenderRequest::fit(640, 640);
    let display = RenderRequest { display: lightcraft_pipeline::DisplaySpace::of(lightcraft_pipeline::OutputSpace::DisplayP3, 7), ..req };
    assert!(display.display.is_some());
    for (id, ..) in tables {
        for amount in [60.0, 100.0, 150.0] {
            let mut s = DevelopSettings::default();
            saturated(&mut s);
            s.profile.id = id.into();
            s.profile.amount = amount;
            check(&format!("{id} {amount} SDR"), &src, &info, &s, &req);
            check(&format!("{id} {amount} SDR on a display"), &src, &info, &s, &display);
            s.hdr.enabled = true;
            s.hdr.max_ev = 3.0;
            s.light.exposure = 1.5;
            let over = !id.ends_with("-clip");
            check_hdr(&format!("{id} {amount} HDR"), &src, &info, &s, &req, over);
        }
    }
}

#[test]
fn deep_sdr_gradients_match_at_export_depth() {
    use lightcraft_gpu::{Fault, inject_fault, try_render};
    use lightcraft_pipeline::{DeepSamples, OutputDepth, OutputSpace, PixelWindow};

    if !gpu() {
        return;
    }
    let (w, h) = (769, 129);
    let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| {
        let t = x as f32 / (w - 1) as f32;
        match y {
            0..40 => [0.0; 3],
            40..64 => [0.000_02 + 0.000_8 * t; 3],
            64..96 => [0.05 + 0.75 * t; 3],
            96..112 => [0.7 + t; 3],
            _ => [0.05, 1.0, 0.05].map(|v| v * (0.1 + 0.7 * t)),
        }
    }));
    let info = SourceInfo::default();
    let mut s = DevelopSettings::default();
    s.hdr.enabled = true;
    s.hdr.sdr_brightness = 20.0;
    let crop = PixelWindow { x: 7, y: 5, w: 753, h: 119 };
    // 250 KiB fits 27 rows of RGB. Each band has an odd sample count, including one
    // entirely black band and the partial last band.
    let cases = [
        (OutputSpace::Srgb, None, None),
        (OutputSpace::Srgb, None, Some(250 << 10)),
        (OutputSpace::ProPhoto, Some(crop), None),
        (OutputSpace::Rec2020, None, None),
    ];
    for (space, window, limit) in cases {
        let (out_w, out_h) = window.map_or((w, h), |win| (win.w, win.h));
        for depth in [OutputDepth::U16, OutputDepth::F32Linear] {
            let case = format!("{depth:?} in {space:?}, window {window:?}, limit {limit:?}");
            let req = RenderRequest { depth, space, window, ..RenderRequest::fit(w, h) };
            let cpu = render(&src, &info, &s, &req);
            if let Some(limit) = limit {
                inject_fault(Fault::Limit(limit));
            }
            let gpu = try_render(&src, &info, &s, &req, None).unwrap_or_else(|err| panic!("{case}: {err:?}"));
            let (cd, gd) = (cpu.deep.expect("CPU deep samples"), gpu.deep.expect("GPU deep samples"));
            assert_eq!((gd.width, gd.height, gd.space), (out_w, out_h, space), "{case}");
            assert_eq!((cd.width, cd.height, cd.space), (gd.width, gd.height, gd.space), "{case}");
            assert_eq!(gpu.image, gd.to_rgba8(), "{case}");
            assert_eq!(gpu.histogram, lightcraft_raster::Histogram::of_srgb8(&gpu.image), "{case}");

            if let Some(limit) = limit {
                inject_fault(Fault::Limit(limit));
            }
            let deep_only = RenderRequest { omit_deep_preview: true, ..req };
            let export = try_render(&src, &info, &s, &deep_only, None).unwrap_or_else(|err| panic!("{case}: {err:?}"));
            assert_eq!(export.deep.as_ref(), Some(&gd), "{case}");
            assert_eq!((export.image.width, export.image.height), (0, 0), "{case}");
            assert!(export.image.is_empty(), "{case}");
            assert_eq!(export.histogram.total, 0, "{case}");

            let len = out_w * out_h * 3;
            match (depth, cd.samples, gd.samples) {
                (OutputDepth::U16, DeepSamples::U16(c), DeepSamples::U16(g)) => {
                    assert_eq!((c.len(), g.len()), (len, len), "{case}");
                    assert!(g[..3 * out_w].iter().all(|&v| v == 0), "{case}: black row");
                    let mut max = 0;
                    let mut sum = 0u64;
                    for (a, b) in c.iter().zip(&g) {
                        let d = a.abs_diff(*b);
                        max = max.max(d);
                        sum += u64::from(d);
                    }
                    let mean = sum as f64 / len as f64;
                    assert!(mean < 1.0 && max <= 8, "{case}: mean {mean:.3}, max {max} U16 steps");
                    let start = (80 - window.map_or(0, |win| win.y)) * out_w * 3;
                    let ramp = g[start..start + out_w * 3].as_chunks::<3>().0;
                    assert!(ramp.windows(2).filter(|p| p[0][0] != p[1][0]).count() > 255, "{case}: midtone ramp lost precision");
                }
                (OutputDepth::F32Linear, DeepSamples::F32(c), DeepSamples::F32(g)) => {
                    assert_eq!((c.len(), g.len()), (len, len), "{case}");
                    assert!(g[..3 * out_w].iter().all(|&v| v == 0.0), "{case}: black row");
                    for (i, (&a, &b)) in c.iter().zip(&g).enumerate() {
                        assert!((0.0..=1.0).contains(&b), "{case}: sample {i} is {b}");
                        // Keep a small absolute allowance in deep shadows where an SDR-scale bound would hide clipping.
                        assert!((a - b).abs() <= 2e-6 + 2e-4 * a.abs(), "{case}: sample {i}, CPU {a}, GPU {b}");
                    }
                }
                _ => panic!("{case}: wrong sample format"),
            }
        }
    }
}

/// [`check`] for the float HDR render, compared on the sRGB curve (unbounded above SDR white) in
/// 8-bit steps. `over`: the samples must leave SDR.
fn check_hdr(name: &str, src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, over: bool) {
    use lightcraft_color::transfer::linear_to_srgb;
    use lightcraft_pipeline::{DeepSamples, OutputDepth};
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..*req };
    let cpu = render(src, info, s, &req);
    let gpu = lightcraft_gpu::try_render(src, info, s, &req, None).expect("a float render on the GPU, without the CPU fallback");
    let (cd, gd) = (cpu.deep.expect("CPU float samples"), gpu.deep.expect("GPU float samples"));
    assert_eq!((cd.width, cd.height, cd.space), (gd.width, gd.height, gd.space), "{name}");
    let (DeepSamples::F32(c), DeepSamples::F32(g)) = (&cd.samples, &gd.samples) else { panic!("{name}: float samples") };
    assert_eq!(c.len(), g.len(), "{name}");
    let peak = s.hdr.peak();
    assert!(g.iter().all(|v| (0.0..=peak).contains(v)), "{name}: GPU samples outside 0..{peak}");
    let above = g.iter().filter(|v| **v > 1.0).count() as f64 / g.len() as f64;
    assert_eq!(above > 0.0, over, "{name}: {:.3}% of the samples above SDR white", above * 100.0);
    let (mut sum, mut max) = (0f64, 0f64);
    for (a, b) in c.iter().zip(g) {
        let d = f64::from((linear_to_srgb(*a) - linear_to_srgb(*b)).abs()) * 255.0;
        sum += d;
        max = max.max(d);
    }
    let mean = sum / c.len() as f64;
    eprintln!("{name:<36} {}x{}  mean {mean:.4}  max {max:.3}  above SDR {:.2}%", cd.width, cd.height, above * 100.0);
    assert!(mean < HDR_MEAN_STEPS && max <= HDR_MAX_STEPS, "{name}: mean {mean:.4}, max {max:.3} steps");
    let (mean, max, _) = diff(&cpu.image, &gpu.image);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "{name}: 8-bit image mean {mean:.4}, max {max}");
    assert_eq!(cpu.histogram.total, gpu.histogram.total, "{name}");
}

/// Uneven band heights must leave photo-wide statistics, detail planes,
/// vignette, grain and dither registered, including the final partial band.
#[test]
fn storage_bands_match_the_cpu_and_each_other() {
    use lightcraft_gpu::{Fault, inject_fault, try_render};
    use lightcraft_pipeline::{DeepSamples, OutputDepth};
    if !gpu() {
        return;
    }
    let src = scene(1, 1601, 1067);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let mut req = RenderRequest::fit(1601, 1067);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    s.vignette.amount = -55.0;
    s.grain.amount = 25.0;
    // Exercise both packed bindings with an uneven last band. Lens correction,
    // NR, local and global detail and dehaze all read across the cuts.
    s.optics.distortion = 15.0;
    s.optics.ca_red = 15.0;
    s.masks = vec![Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 1.0) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { moire: 40., exposure: -0.6, sharpness: 20., ..Default::default() },
        ..Default::default()
    }];
    // The crystal grain tables alone need about 12 MiB. A binding too
    // small for auxiliary data still falls back without disabling the GPU.
    inject_fault(Fault::Limit(4 << 20));
    match try_render(&src, &raw, &s, &req, None) {
        Err(lightcraft_gpu::Fallback::Failed(why)) => assert!(why.contains("exceeds"), "{why}"),
        _ => panic!("expected a buffer limit failure"),
    }
    assert!(lightcraft_gpu::available());
    let small = Fault::Limit(14 << 20);
    let large = Fault::Limit(17 << 20);
    inject_fault(small);
    check("banded SDR", &src, &raw, &s, &req);
    for depth in [OutputDepth::U8, OutputDepth::F32Hdr] {
        req.depth = depth;
        if depth == OutputDepth::F32Hdr {
            s.hdr.enabled = true;
            s.hdr.max_ev = 3.0;
            s.light.exposure = 1.5;
            inject_fault(small);
            check_hdr("banded HDR", &src, &raw, &s, &req, true);
        }
        let run = |limit| {
            inject_fault(limit);
            try_render(&src, &raw, &s, &req, None).expect("banded GPU render")
        };
        let (a, b) = (run(small), run(large));
        assert!(a.image.data == b.image.data);
        assert_eq!(a.histogram, lightcraft_raster::Histogram::of_srgb8(&a.image));
        assert_eq!(a.histogram, b.histogram);
        if depth == OutputDepth::F32Hdr {
            let (DeepSamples::F32(x), DeepSamples::F32(y)) = (a.deep.unwrap().samples, b.deep.unwrap().samples) else { panic!("float samples") };
            assert!(x == y);
        }
    }
}

/// The float HDR render matches the CPU's on every process, through every stage with an HDR rule:
/// tone map and highlight desaturation to the peak, V4's operators, vignette, gamut map, curves
/// above SDR white, grain and LUT profiles.
#[test]
fn hdr_float_render_matches() {
    if !gpu() {
        return;
    }
    let src = scene(1, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(640, 640);
    let hdr = |p: Process| {
        let mut s = DevelopSettings { process: p.version(), ..Default::default() };
        s.hdr.enabled = true;
        s.hdr.max_ev = 3.0;
        s.light.exposure = 1.5;
        s
    };
    for p in Process::ALL {
        let mut s = hdr(p);
        check_hdr(&format!("{p:?} HDR"), &src, &raw, &s, &req, true);
        typical(&mut s);
        s.light.exposure = 1.5;
        s.light.contrast = 35.0;
        s.light.whites = 40.0;
        s.light.blacks = -30.0;
        check_hdr(&format!("{p:?} HDR typical"), &src, &raw, &s, &req, true);
    }
    let mut with_lut = raw.clone();
    with_lut.profiles.set("lut:gpu-test-hdr", lightcraft_pipeline::imported::Registration { lut: Some(look_lut(17, 1.0)), ..Default::default() });
    // profiles' colour tables: one that clips to its space (sRGB: nothing above SDR white is
    // inside it), one that extends it, and one that clips to a wider space than the output's
    // (Rec. 2020: an HDR colour inside it keeps its headroom, baked past SDR white)
    let swap = |c: [f64; 3]| [c[1], c[0], c[2]];
    // (the last one extends a table in its own space and curve, not sRGB's: Rec. 2020 primaries, Gamma 1.8)
    for (id, primaries, transfer, gamut) in [
        ("lut:gpu-test-hdr-clip", 0, 1, 0),
        ("lut:gpu-test-hdr-extend", 0, 1, 1),
        ("lut:gpu-test-hdr-clip-2020", 4, 1, 0),
        ("lut:gpu-test-hdr-extend-2020-g18", 4, 2, 1),
    ] {
        let text = lightcraft_pipeline::color_table::decode::encode::table(9, swap, (primaries, transfer, gamut, 0.0, 2.0));
        let table = lightcraft_pipeline::color_table::decode(&text).unwrap();
        with_lut.profiles.set(id, lightcraft_pipeline::imported::Registration { table: Some(table), ..Default::default() });
    }
    // (name, edit, whether samples leave SDR)
    let cases: [(&str, Edit, bool); 13] = [
        ("HDR vignette out", |s| s.vignette.amount = -40.0, true),
        ("HDR vignette lighten", |s| s.vignette.amount = 40.0, true),
        ("HDR saturated", saturated, true),
        (
            "HDR curves",
            |s| {
                s.curve.master = vec![Point::new(0.0, 0.05), Point::new(0.5, 0.55), Point::new(1.0, 0.95)];
                s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.45), Point::new(1.0, 1.0)];
                s.curve.refine_saturation = 20.0;
            },
            true,
        ),
        (
            "HDR grain",
            |s| {
                s.grain.amount = 50.0;
                s.grain.size = 40.0;
                s.grain.roughness = 60.0;
            },
            true,
        ),
        (
            "HDR LUT",
            |s| {
                s.profile.id = "lut:gpu-test-hdr".into();
                s.profile.amount = 80.0;
            },
            true,
        ),
        (
            "HDR colour table that clips",
            |s| {
                s.profile.id = "lut:gpu-test-hdr-clip".into();
                s.profile.amount = 100.0;
            },
            false,
        ),
        // a Rec. 2020 table that clips, in sRGB output: colours inside its space keep their headroom
        (
            "HDR colour table that clips to a wider space",
            |s| {
                s.profile.id = "lut:gpu-test-hdr-clip-2020".into();
                s.profile.amount = 100.0;
            },
            true,
        ),
        // saturated colours of that space have negative sRGB components: the bake reaches below 0 for them too
        (
            "HDR saturated colour table that clips to a wider space",
            |s| {
                saturated(s);
                s.profile.id = "lut:gpu-test-hdr-clip-2020".into();
                s.profile.amount = 100.0;
            },
            true,
        ),
        (
            "HDR colour table that extends",
            |s| {
                s.profile.id = "lut:gpu-test-hdr-extend".into();
                s.profile.amount = 100.0;
            },
            true,
        ),
        // a table in another space and curve than the output's, at a fractional Amount: the excess above SDR white is
        // carried in the table's own encoding (`lut_extend`), as the CPU does (`ExtendSpace::apply`)
        (
            "HDR colour table that extends in its own space and curve",
            |s| {
                s.profile.id = "lut:gpu-test-hdr-extend-2020-g18".into();
                s.profile.amount = 60.0;
            },
            true,
        ),
        (
            "HDR saturated colour table that extends in its own space and curve",
            |s| {
                saturated(s);
                s.profile.id = "lut:gpu-test-hdr-extend-2020-g18".into();
                s.profile.amount = 60.0;
            },
            true,
        ),
        ("HDR peak 1 stop", |s| s.hdr.max_ev = 1.0, true),
    ];
    for (name, edit, over) in cases {
        let mut s = hdr(Process::LATEST);
        edit(&mut s);
        check_hdr(name, &src, &with_lut, &s, &req, over);
    }
    // colours outside the Rec. 2020 table's space (bright, saturated: past what its space reaches in the sRGB output,
    // so outside its bake's domain) are held to the table's space where the table clips them (`lut_hold`), as the CPU
    // holds them (`ClipSpace::hold`), never to the bake's domain channel by channel first
    let vivid = Arc::new(Rgb32f::from_fn(96, 64, |x, y| {
        let k = 0.5 + 6.0 * x as f32 / 95.0;
        match y / 16 {
            0 => [k, 0.0, 0.0],
            1 => [0.02, k, 0.05],
            2 => [0.1 * k, 0.0, k],
            _ => [k, 0.6 * k, 0.0],
        }
    }));
    let mut s = hdr(Process::LATEST);
    s.profile.id = "lut:gpu-test-hdr-clip-2020".into();
    s.profile.amount = 100.0;
    check_hdr("HDR colours outside a clipping table's space", &vivid, &with_lut, &s, &req, true);
    // a `.cube` LUT in a wider space than sRGB, where it is applied in sRGB (`lut_continue`), colours outside sRGB and
    // grain past black and the peak included
    let wide = RenderRequest { space: lightcraft_pipeline::OutputSpace::DisplayP3, ..req };
    for (name, photo) in [("HDR LUT in P3", &src), ("HDR LUT in P3, vivid colours", &vivid)] {
        for (amount, grain) in [(80.0, 0.0), (160.0, 50.0)] {
            let mut s = hdr(Process::LATEST);
            s.profile.id = "lut:gpu-test-hdr".into();
            s.profile.amount = amount;
            s.grain.amount = grain;
            check_hdr(&format!("{name} at {amount}"), photo, &with_lut, &s, &wide, true);
        }
    }
    // a profile made for SDR only: the photo's darkening vignette darkens the range up to SDR white and keeps the
    // headroom above it (`VIG_KEEP`), in each style
    // (a look that changes the photo, at Amount 100: an empty one, or one at 0 %, isn't in the render at all, and being
    // made for SDR only then keeps nothing)
    let mut look_settings = DevelopSettings::default();
    look_settings.light.contrast = 30.0;
    let look = lightcraft_pipeline::profiles::Look::new(&look_settings, true);
    let (mut sdr_only, mut not_sdr_only) = (raw.clone(), raw.clone());
    let reg = |sdr_only: bool| lightcraft_pipeline::imported::Registration { look: Some(look.clone()), sdr_only, ..Default::default() };
    sdr_only.profiles.set("lut:gpu-test-sdr-only", reg(true));
    not_sdr_only.profiles.set("lut:gpu-test-sdr-only", reg(false));
    for style in [VignetteStyle::HighlightPriority, VignetteStyle::PaintOverlay, VignetteStyle::ColorPriority] {
        let mut s = hdr(Process::LATEST);
        s.profile.id = "lut:gpu-test-sdr-only".into();
        s.profile.amount = 100.0;
        s.vignette.amount = -60.0;
        s.vignette.style = style;
        s.vignette.highlights = 50.0;
        // the headroom kept (`VIG_KEEP`) shows on the CPU first: a bright vignetted pixel differs from the same look
        // without the flag, so the comparison below covers that branch
        let float = |info: &SourceInfo| {
            let r = render(&src, info, &s, &RenderRequest { depth: lightcraft_pipeline::OutputDepth::F32Hdr, ..req });
            match r.deep.map(|d| d.samples) {
                Some(lightcraft_pipeline::DeepSamples::F32(v)) => v,
                _ => panic!("float samples"),
            }
        };
        let (kept, plain) = (float(&sdr_only), float(&not_sdr_only));
        let bright_differs = kept.iter().zip(&plain).any(|(a, b)| a.max(*b) > 1.0 && (a - b).abs() > 1e-3);
        assert!(bright_differs, "{style:?}: being made for SDR only keeps the vignetted headroom");
        check_hdr(&format!("HDR SDR-only vignette {style:?}"), &src, &sdr_only, &s, &req, true);
    }
    // Apple ProRAW: Lightroom's chain with the highlights lifted past white
    let proraw = SourceInfo { proraw: Some(proraw_tone()), ..raw.clone() };
    let mut s = hdr(Process::V17);
    assert!(lightcraft_pipeline::proraw::active(&s, &proraw).is_some());
    check_hdr("ProRAW HDR", &src, &proraw, &s, &req, true);
    (s.light.contrast, s.light.highlights, s.light.shadows, s.light.whites) = (25.0, -40.0, 30.0, 20.0);
    check_hdr("ProRAW HDR edited", &src, &proraw, &s, &req, true);
    let s = hdr(Process::LATEST);
    for space in lightcraft_pipeline::OutputSpace::ALL {
        check_hdr(&format!("HDR in {space:?}"), &src, &raw, &s, &RenderRequest { space, ..req }, true);
    }
    let win = RenderRequest { window: Some(lightcraft_pipeline::PixelWindow { x: 200, y: 100, w: 320, h: 240 }), ..RenderRequest::fit(900, 600) };
    check_hdr("HDR window", &src, &raw, &s, &win, true);
    check_hdr("HDR draft", &src, &raw, &s, &RenderRequest { quality: Quality::Draft, ..req }, true);
    let proof =
        Some(lightcraft_pipeline::Proof { space: lightcraft_pipeline::OutputSpace::Srgb, dest_warning: false, display_warning: false, profile: 0 });
    check_hdr("HDR soft proof", &src, &raw, &s, &RenderRequest { space: lightcraft_pipeline::OutputSpace::Rec2020, proof, ..req }, true);
    // an edit with HDR off: the same request is the linear float render, 0..1
    let mut s = DevelopSettings::default();
    typical(&mut s);
    check_hdr("HDR off", &src, &raw, &s, &req, false);
}

/// The float output in several bands of rows, with position-dependent grain.
#[test]
fn hdr_float_render_matches_in_bands() {
    if !gpu() {
        return;
    }
    let src = scene(3, 3000, 2000);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    s.hdr.enabled = true;
    s.hdr.max_ev = 2.0;
    s.light.exposure = 1.5;
    s.grain.amount = 30.0;
    check_hdr("HDR banded", &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(3000, 2000), true);
}

/// Refine Edges on a mask is the cross guided filter on the device, blended by √refine.
#[test]
fn refine_edges_match() {
    if !gpu() {
        return;
    }
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for refine in [15.0, 60.0, 100.0] {
        let mut s = DevelopSettings::default();
        typical(&mut s);
        s.masks = vec![
            Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Radial { center: Point::new(0.45, 0.55), rx: 0.3, ry: 0.2, angle: 10.0, feather: 30.0, invert: false },
                }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: 0.9, saturation: -30.0, ..Default::default() },
                refine,
                ..Default::default()
            },
            Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.5) },
                }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -0.7, amount: 70.0, ..Default::default() },
                refine: refine / 2.0,
                invert: true,
                ..Default::default()
            },
        ];
        check(&format!("refine edges {refine}"), &src, &raw, &s, &RenderRequest::fit(640, 640));
        let gpu = |s: &DevelopSettings| lightcraft_gpu::render(&src, &raw, s, &RenderRequest::fit(640, 640), None).expect("gpu render").image;
        let unrefined = DevelopSettings { masks: s.masks.iter().map(|m| Mask { refine: 0.0, ..m.clone() }).collect(), ..s.clone() };
        // (a light refine barely moves a soft radial edge; a strong one visibly does)
        assert!(refine < 50.0 || diff(&gpu(&s), &gpu(&unrefined)).1 > 3, "refine {refine} changes the mask");
    }
}

#[test]
fn soft_proofs_match() {
    if !gpu() {
        return;
    }
    // Soft proofing against an output space (matrix proofs): into the proof gamut, back to the
    // output space, with the destination and display gamut warnings painted alike on both renderers.
    // Saturated edits put plenty of colours outside the smaller proof spaces.
    use lightcraft_pipeline::{OutputSpace, Proof};
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for space in [OutputSpace::Srgb, OutputSpace::AdobeRgb, OutputSpace::DisplayP3] {
        for (dest_warning, display_warning) in [(false, false), (true, false), (false, true), (true, true)] {
            for out in [OutputSpace::Srgb, OutputSpace::Rec2020] {
                let mut s = DevelopSettings::default();
                saturated(&mut s);
                let proof = Some(Proof { space, dest_warning, display_warning, profile: 0 });
                let req = RenderRequest { space: out, proof, ..RenderRequest::fit(640, 640) };
                let name = format!("proof {space:?} → {out:?} warn {dest_warning}/{display_warning}");
                if dest_warning || display_warning {
                    check_warned(&name, &src, &raw, &s, &req);
                } else {
                    check(&name, &src, &raw, &s, &req);
                }
            }
        }
    }
    // the case is meaningful: proofing sRGB from Rec. 2020 output warns on some pixels, and the GPU paints the same ones
    let mut s = DevelopSettings::default();
    saturated(&mut s);
    let req = RenderRequest {
        space: OutputSpace::Rec2020,
        proof: Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: false, profile: 0 }),
        ..RenderRequest::fit(640, 640)
    };
    let warned = |i: &Rgba8| i.data.iter().filter(|p| p[1] == 0 && p[2] == 0 && p[0] > 200).count();
    let (cpu, gpu) = (render(&src, &raw, &s, &req).image, lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu render").image);
    assert!(warned(&cpu) > 100, "{} warned pixels", warned(&cpu));
    let (a, b) = (warned(&cpu), warned(&gpu));
    assert!(a.abs_diff(b) as f64 <= 1e-4 * cpu.data.len() as f64, "warned pixels: CPU {a}, GPU {b}");
    // an output-device profile (a 3D table) stays on the CPU
    let n = 2;
    let lut = lightcraft_pipeline::ProofLut::new(n, vec![[0.5, 0.5, 0.5, 0.0]; n * n * n]).unwrap();
    let id = lightcraft_pipeline::register_proof_profile(0x5eed_9f00, lut);
    let req = RenderRequest {
        proof: Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: false, profile: id }),
        ..RenderRequest::fit(64, 64)
    };
    assert!(lightcraft_gpu::render(&src, &raw, &DevelopSettings::default(), &req, None).is_none(), "declined: the CPU renders it");
}

/// Issue #3484: the crop tool's uncropped view frames the post-crop vignette by the crop, on the
/// GPU as on the CPU, whole and as a zoomed window, with flips.
#[test]
fn crop_tool_vignette_matches() {
    if !gpu() {
        return;
    }
    let src = scene(2, 480, 320);
    let mut s = DevelopSettings::default();
    s.vignette.amount = -80.0;
    s.vignette.midpoint = 20.0;
    s.crop.geometry.rect = Rect { x0: 0.12, y0: 0.15, x1: 0.6, y1: 0.75 };
    s.crop.geometry.angle = 5.0;
    let info = SourceInfo::default();
    let req = RenderRequest { apply_crop: false, ..RenderRequest::fit(480, 480) };
    check("crop tool vignette", &src, &info, &s, &req);
    let window = lightcraft_pipeline::PixelWindow { x: 100, y: 60, w: 240, h: 180 };
    check("crop tool vignette, window", &src, &info, &s, &RenderRequest { window: Some(window), ..req });
    s.crop.flip_h = true;
    s.vignette.roundness = -40.0;
    check("crop tool vignette, flip H", &src, &info, &s, &req);

    // a crop below a pixel (0.25 × 0.75 px, around the centre of pixel (192, 128) of this 1:1 view):
    // framed like the export, as a square, on both renderers; the vignette is there and on the crop:
    // that pixel is darkened less than the far corner
    s.crop.flip_h = false;
    s.vignette.roundness = 0.0;
    s.crop.geometry =
        lightcraft_geom::CropGeometry { rect: Rect { x0: 192.4 / 480.0, y0: 128.2 / 320.0, x1: 192.65 / 480.0, y1: 128.95 / 320.0 }, angle: 0.0 };
    s.vignette.feather = 100.0;
    check("crop tool vignette, 0.25 x 0.75 px", &src, &info, &s, &req);
    // (on a flat grey photo every difference is the vignette's)
    let flat = Arc::new(Rgb32f { width: 480, height: 320, data: vec![[0.18; 3]; 480 * 320] });
    check("crop tool vignette, 0.25 x 0.75 px, flat", &flat, &info, &s, &req);
    let gpu_img = lightcraft_gpu::render(&flat, &info, &s, &req, None).expect("gpu render").image;
    assert_eq!((gpu_img.width, gpu_img.height), (480, 320));
    let unvignetted = render(&flat, &info, &DevelopSettings::default(), &req).image;
    let darkened = |x: usize, y: usize| (0..3).map(|c| unvignetted.get(x, y)[c] as i64 - gpu_img.get(x, y)[c] as i64).sum::<i64>();
    assert!(
        darkened(192, 128) + 30 < darkened(477, 317),
        "the 0.25 x 0.75 px crop's vignette isn't on the crop: {} vs {}",
        darkened(192, 128),
        darkened(477, 317)
    );

    // crops f32 can't frame (a size that rounds to 0, an edge that overflows, a power that
    // overflows, a centre f32 can't place): both renderers show the whole-photo vignette, the one
    // of a crop with nothing in it
    s.vignette.feather = 50.0;
    let mut empty = s.clone();
    empty.crop.geometry = lightcraft_geom::CropGeometry { rect: Rect { x0: 0.3, y0: 0.3, x1: 0.3, y1: 0.3 }, angle: 0.0 };
    for (name, at, side, roundness) in [
        ("1e-50", 0.0, 1e-50, 0.0),
        ("1e-39", 0.0, 1e-39, 0.0),
        ("1e-22", 0.0, 1e-22, 0.0),
        ("1e-6 at power 8", 0.0, 1e-6, -100.0),
        ("1e-8 at 0.405", 0.405, 1e-8, 0.0),
    ] {
        s.crop.geometry = lightcraft_geom::CropGeometry { rect: Rect { x0: at, y0: at, x1: at + side, y1: at + side }, angle: 0.0 };
        s.vignette.roundness = roundness;
        empty.vignette.roundness = roundness;
        check(&format!("crop tool vignette, {name}"), &flat, &info, &s, &req);
        let shown = lightcraft_gpu::render(&flat, &info, &s, &req, None).expect("gpu render").image;
        let fallback = lightcraft_gpu::render(&flat, &info, &empty, &req, None).expect("gpu render").image;
        let (mean, max, _) = diff(&shown, &fallback);
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "{name}: the GPU doesn't show the whole-photo vignette: mean {mean:.4}, max {max}");
        let cpu_fallback = render(&flat, &info, &empty, &req).image;
        let (mid, corner) = (cpu_fallback.get(cpu_fallback.width / 2, cpu_fallback.height / 2)[1], cpu_fallback.get(2, 2)[1]);
        assert!(mid as i32 - corner as i32 > 20, "{name}: no whole-photo vignette to fall back to");
    }

    // the dithering keeps the output's origin under the crop's vignette: a window inside the crop,
    // where the vignette leaves the pixels as they are, has the GPU's whole render's pixels exactly
    s.crop.geometry = lightcraft_geom::CropGeometry { rect: Rect { x0: 0.12, y0: 0.15, x1: 0.6, y1: 0.75 }, angle: 5.0 };
    s.vignette.roundness = 0.0;
    s.vignette.midpoint = 100.0;
    let flat = Arc::new(Rgb32f { width: 480, height: 320, data: vec![[0.123456; 3]; 480 * 320] });
    let full = lightcraft_gpu::render(&flat, &info, &s, &req, None).expect("gpu render").image;
    assert!(full.get(2, 2)[1] + 20 < full.get(173, 144)[1], "the vignette darkens outside the crop");
    let at = lightcraft_pipeline::PixelWindow { x: 157, y: 129, w: 32, h: 32 };
    let part = lightcraft_gpu::render(&flat, &info, &s, &RenderRequest { window: Some(at), ..req }, None).expect("gpu render").image;
    for y in 0..at.h {
        for x in 0..at.w {
            assert_eq!(part.get(x, y), full.get(at.x + x, at.y + y), "Bayer phase under the vignette at {x},{y}");
        }
    }
}

/// Spot removal on the device: Clone, Heal and Remove (automatic source, scored on the device),
/// brushed strokes, overlapping spots (each reads the image as it was before any spot), feather 0 and
/// spots cut by the image edge and sources past it; on process V13 by the device kernels, on V14 (the
/// pinned heal) by each spot's box read back, healed on the CPU and written back.
#[test]
fn spots_match() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::{Process, SpotMode};
    let src = scene(3, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let spot = |mode, pts: &[(f64, f64)], size, feather, off: Option<(f64, f64)>| Spot {
        mode,
        points: pts.iter().map(|p| Point::new(p.0, p.1)).collect(),
        size,
        feather,
        opacity: 100.0,
        source_offset: off.map(|o| Point::new(o.0, o.1)),
    };
    let sets: Vec<(&str, Vec<Spot>)> = vec![
        ("clone", vec![spot(SpotMode::Clone, &[(0.3, 0.4)], 0.04, 40.0, Some((0.15, 0.05)))]),
        ("heal", vec![spot(SpotMode::Heal, &[(0.6, 0.5)], 0.05, 60.0, Some((-0.12, 0.1)))]),
        ("remove (auto source)", vec![spot(SpotMode::Remove, &[(0.5, 0.45)], 0.03, 50.0, None)]),
        ("remove near the edge (auto)", vec![spot(SpotMode::Remove, &[(0.04, 0.5)], 0.03, 50.0, None)]),
        ("brushed heal stroke", vec![spot(SpotMode::Heal, &[(0.2, 0.7), (0.3, 0.72), (0.4, 0.69)], 0.02, 30.0, Some((0.0, -0.15)))]),
        ("feather 0, half opacity", vec![Spot { opacity: 50.0, ..spot(SpotMode::Clone, &[(0.7, 0.3)], 0.04, 0.0, Some((-0.2, 0.0))) }]),
        ("source past the edge", vec![spot(SpotMode::Heal, &[(0.1, 0.5)], 0.04, 50.0, Some((-0.2, 0.0)))]),
        ("cut by the edge", vec![spot(SpotMode::Heal, &[(0.99, 0.02)], 0.05, 50.0, Some((-0.2, 0.2)))]),
        (
            "overlapping, auto after manual",
            vec![
                spot(SpotMode::Clone, &[(0.45, 0.5)], 0.04, 50.0, Some((0.1, 0.0))),
                spot(SpotMode::Remove, &[(0.47, 0.52)], 0.04, 50.0, None),
                spot(SpotMode::Heal, &[(0.5, 0.5)], 0.03, 70.0, Some((0.0, 0.12))),
            ],
        ),
    ];
    for ((name, spots), process) in sets.into_iter().flat_map(|set| [Process::V13, Process::V14].map(|p| (set.clone(), p))) {
        let mut s = DevelopSettings { process: process.version(), ..Default::default() };
        typical(&mut s);
        s.spots = spots;
        check(&format!("spots ({process:?}): {name}"), &src, &raw, &s, &RenderRequest::fit(640, 640));
    }
}

#[test]
fn fill_spots_match() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::SpotMode;
    use lightcraft_pipeline::PixelWindow;
    let side = 256;
    let norm = |x: f64| x / side as f64;
    let point = |x, y| Point::new(norm(x), norm(y));
    // Dark blemishes on a flat field, with a bright source outside the Fill box.
    let src = Arc::new(Rgb32f::from_fn(side, side, |x, y| {
        let v = if (x.abs_diff(128) <= 5 && y.abs_diff(128) <= 5) || (x <= 7 && y.abs_diff(64) <= 5) {
            0.03125
        } else if x.abs_diff(192) <= 12 && y.abs_diff(128) <= 12 {
            0.75
        } else {
            0.25
        };
        [v; 3]
    }));
    let fill = |x, y| Spot { mode: SpotMode::Fill, points: vec![point(x, y)], size: norm(12.0), feather: 50.0, opacity: 60.0, ..Default::default() };
    let clone = Spot {
        mode: SpotMode::Clone,
        points: vec![point(128.0, 128.0)],
        size: norm(10.0),
        source_offset: Some(point(64.5, 0.0)),
        ..Default::default()
    };
    let heal = Spot {
        mode: SpotMode::Heal,
        points: vec![point(139.0, 128.0)],
        size: norm(10.0),
        source_offset: Some(point(-11.5, 0.0)),
        ..Default::default()
    };
    // Fill blends over Clone. Heal overlaps Fill and reads the original blemish as its source.
    let mixed = [clone, fill(128.0, 128.0), heal];
    let edge = [fill(2.0, 64.0)];
    let fit = RenderRequest::fit(side, side);
    let zoom = RenderRequest { window: Some(PixelWindow { x: 124, y: 122, w: 22, h: 14 }), ..fit };
    let info = SourceInfo::default();
    for process in [Process::V13, Process::V14] {
        for (name, spots, req) in [("overlap", mixed.as_slice(), fit), ("edge", edge.as_slice(), fit), ("zoom", mixed.as_slice(), zoom)] {
            let mut s = DevelopSettings { process: process.version(), spots: spots.to_vec(), ..Default::default() };
            let cpu = render(&src, &info, &s, &req).image;
            let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None)
                .unwrap_or_else(|e| panic!("{process:?} Fill {name} must render on the GPU: {e:?}"))
                .image;
            let (mean, max, _) = diff(&cpu, &gpu);
            assert!(mean < MEAN_LSB && max <= MAX_LSB, "{process:?} Fill {name}: mean {mean:.4} LSB, max {max} LSB");

            s.spots.retain(|s| s.mode != SpotMode::Fill);
            let without_fill = render(&src, &info, &s, &req).image;
            assert!(diff(&cpu, &without_fill).1 > MAX_LSB, "{process:?} Fill {name} should change the image");
        }
    }
}

/// Defringe on the device: purple and green at several amounts and hue ranges, at preview and
/// full size (its filter radius follows the output size).
#[test]
fn defringe_matches() {
    if !gpu() {
        return;
    }
    let src = scene(1, 1800, 1200);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for (purple, green, hue) in [(4.0, 0.0, (30.0, 70.0)), (0.0, 10.0, (20.0, 80.0)), (20.0, 15.0, (0.0, 100.0))] {
        let mut s = DevelopSettings::default();
        typical(&mut s);
        s.color.saturation = 40.0;
        s.optics.defringe_purple_amount = purple;
        s.optics.defringe_green_amount = green;
        s.optics.defringe_purple_hue_lo = hue.0;
        s.optics.defringe_purple_hue_hi = hue.1;
        s.optics.defringe_green_hue_lo = hue.0;
        s.optics.defringe_green_hue_hi = hue.1;
        for edge in [640, 1800] {
            check(&format!("defringe {purple}/{green} {hue:?} @{edge}"), &src, &raw, &s, &RenderRequest::fit(edge, edge));
        }
    }
}

/// The histogram counted on the device is exactly the CPU's count of the image the GPU returned,
/// for whole frames (small and over 1 MP, where it samples) and for windows cut back after spots.
#[test]
fn device_histogram_is_exact() {
    if !gpu() {
        return;
    }
    let raw = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings::default();
    typical(&mut s);
    for (w, h) in [(640, 427), (2400, 1600)] {
        let src = scene(0, w, h);
        let r = lightcraft_gpu::render(&src, &raw, &s, &RenderRequest::fit(w, h), None).expect("gpu render");
        assert_eq!(r.histogram, lightcraft_raster::Histogram::of_srgb8(&r.image), "{w}x{h}");
    }
    // a window with a spot reading from outside it: the render grows, the histogram is of the cut
    let src = scene(0, 3000, 2000);
    s.spots = vec![Spot { points: vec![Point::new(0.5, 0.5)], size: 0.02, source_offset: Some(Point::new(0.15, 0.0)), ..Default::default() }];
    let req = RenderRequest { window: Some(lightcraft_pipeline::PixelWindow { x: 1200, y: 800, w: 500, h: 400 }), ..RenderRequest::fit(3000, 2000) };
    let r = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu render");
    assert_eq!((r.image.width, r.image.height), (500, 400));
    assert_eq!(r.histogram, lightcraft_raster::Histogram::of_srgb8(&r.image), "window");
}

/// Glow has no GPU kernel (it runs on the CPU in both renderers): this guards the readback and upload
/// around it, so a Glow edit still renders through the device and matches.
#[test]
fn glow_survives_the_gpu_readback() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::GlowStyle;
    let src = Arc::new(Rgb32f::from_fn(192, 128, |x, y| if (80..100).contains(&x) && (50..70).contains(&y) { [3.0, 2.0, 1.0] } else { [0.02; 3] }));
    let info = SourceInfo::default();
    for style in [GlowStyle::Bloom, GlowStyle::Diffusion, GlowStyle::Halation, GlowStyle::Motion, GlowStyle::Streak] {
        let mut s = DevelopSettings::default();
        s.effects.glow.style = style;
        s.effects.glow.amount = 70.0;
        s.effects.glow.spread = 80.0;
        let req = RenderRequest::fit(192, 128);
        let cpu = render(&src, &info, &s, &req).image;
        let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("Glow must render through the GPU path").image;
        let (mean, max, _) = diff(&cpu, &gpu);
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "{style:?}: mean {mean}, max {max}");
    }
}

/// A flat image exposes a shifted Bayer pattern even with the vignette disabled.
#[test]
fn dithering_window_keeps_the_full_output_phase_without_a_vignette() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::filled(480, 320, [0.123456; 3]));
    let info = SourceInfo::default();
    let s = DevelopSettings::default();
    let req = RenderRequest { apply_crop: false, ..RenderRequest::fit(480, 480) };
    let at = lightcraft_pipeline::PixelWindow { x: 7, y: 12, w: 120, h: 80 };
    let full = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu render").image;
    let part = lightcraft_gpu::render(&src, &info, &s, &RenderRequest { window: Some(at), ..req }, None).expect("gpu render").image;
    assert!(full.data.iter().any(|p| p[0] != full.data[0][0]), "the flat image must exercise Bayer quantization");
    assert_eq!((part.width, part.height), (at.w, at.h));
    for y in 0..at.h {
        for x in 0..at.w {
            assert_eq!(part.get(x, y), full.get(at.x + x, at.y + y), "GPU Bayer phase at {x},{y}");
        }
    }
}

/// Issue #5147: an imported camera profile's curve, per channel in linear ProPhoto
/// (`SourceInfo::camera_tone_rgb`), renders the same on the GPU as on the CPU.
#[test]
fn profile_tone_curve_per_channel() {
    if !gpu() {
        return;
    }
    // an S-shaped curve with a toe, like a camera profile's `ProfileToneCurve`
    let s = |x: f32| x.powf(1.6) / (x.powf(1.6) + 0.25f32.powf(1.6));
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 2f32.powf(-12.0 + 12.0 * i as f32 / 31.0);
        [x, (s(x) / s(1.0)).min(0.9995)]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), camera_tone_rgb: true, ..Default::default() };
    // saturated reds and oranges at several levels, a few greys and blues, some above white
    let mut src = Rgb32f::filled(64, 64, [0.0; 3]);
    for (i, p) in src.data.iter_mut().enumerate() {
        let (x, y) = ((i % 64) as f32 / 63.0, (i / 64) as f32 / 63.0);
        let level = 0.02 + 1.4 * x;
        *p = match (y * 4.0) as usize {
            0 => [level, level * 0.15, level * 0.05],
            1 => [level, level * 0.45, level * 0.1],
            2 => [level * 0.2, level * 0.3, level],
            _ => [level; 3],
        };
    }
    let src = Arc::new(src);
    let s = DevelopSettings::default();
    let req = RenderRequest::fit(64, 64);
    let cpu = render(&src, &info, &s, &req).image;
    let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("GPU render without CPU fallback").image;
    let (_, max, _) = diff(&cpu, &gpu);
    assert!(max <= 1, "CPU and GPU differ by {max} levels");
    // and it is not the luminance tone map
    let lum = render(&src, &SourceInfo { camera_tone_rgb: false, ..info }, &s, &req).image;
    let (_, max, _) = diff(&cpu, &lum);
    assert!(max > 4, "the per-channel curve renders like the luminance one");
}

/// #3037: an oriented JPEG (also the input for preview-only raws). The crop spans
/// multiple geometry dispatches and ends partway through a 16×16 workgroup.
#[test]
fn banded_straightened_jpeg_matches_cpu() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(3001, 2001, |x, y| [0.1 + x as f32 / 5000.0, 0.1 + y as f32 / 4000.0, 0.3]));
    let mut s = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    s.crop.geometry.rect = Rect::new(0.05, 0.05, 0.95, 0.95);
    s.crop.geometry.angle = -3.0;
    check("portrait JPEG crop", &src, &SourceInfo::default(), &s, &RenderRequest::exact(1801, 2701));
}

/// A white-balance band can end mid-row. The next pixel must get the
/// same colour transform, including the incomplete final workgroup.
#[test]
fn white_balance_across_pixel_bands_matches_cpu() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(2049, 2049, |x, y| [0.12, 0.1 + (x % 13) as f32 / 30.0, 0.1 + (y % 7) as f32 / 20.0]));
    let mut s = DevelopSettings::default();
    (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, 4600.0, 15.0);
    check("white balance across bands", &src, &SourceInfo::default(), &s, &RenderRequest::fit(2049, 2049));
}

fn assert_lens_blur_parity(name: &str, expected: &Rgba8, actual: &Rgba8) {
    let (mean, max, _) = diff(expected, actual);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "{name}: mean {mean:.4} LSB, max {max} LSB");
}

#[test]
fn fixed_lens_blur_focus_matches_in_full_render_and_cached_zoom() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::{FocusArea, FocusShape};
    use lightcraft_pipeline::PixelWindow;

    let src = Arc::new(Rgb32f::from_fn(400, 240, |_, y| if y % 8 < 4 { [0.4; 3] } else { [0.1; 3] }));
    let info = SourceInfo::default();
    let full = RenderRequest::exact(400, 240);
    let win = PixelWindow { x: 153, y: 99, w: 128, h: 44 };
    let zoom = RenderRequest { window: Some(win), ..full };
    let cache = StageCache::default();
    let draw = |name: &str, s: &DevelopSettings, req: &RenderRequest, cache: Option<&StageCache>| {
        let cpu = render(&src, &info, s, req).image;
        let gpu = lightcraft_gpu::try_render(&src, &info, s, req, cache).expect("lens blur render").image;
        assert_lens_blur_parity(name, &cpu, &gpu);
        gpu
    };
    let contrast = |image: &Rgba8, x| {
        let values = (116..124).map(|y| image.get(x, y)[1]);
        values.clone().max().unwrap() - values.min().unwrap()
    };
    let mut s = DevelopSettings::default();
    let sharp = contrast(&draw("blur disabled", &s, &full, None), 168);
    s.lens_blur.enabled = true;
    s.lens_blur.amount = 100.0;
    s.lens_blur.shape = FocusShape::Wide;
    s.lens_blur.transition = 25.0;
    // Move the focus across the same window without changing its read halo.
    for (name, center, inside, outside) in [("left focus", 0.34, 168, 259), ("right focus", 0.65, 259, 168)] {
        s.lens_blur.area = Some(FocusArea { center: Point::new(center, 0.5), rx: 0.16, ry: 0.10 });
        let image = draw(name, &s, &full, None);
        assert!(contrast(&image, inside).abs_diff(sharp) <= MAX_LSB, "{name}: focus lost stripe contrast");
        assert!(contrast(&image, outside) < sharp / 3, "{name}: stripes outside focus stayed sharp");
        let cached = draw(name, &s, &zoom, Some(&cache));
        let fresh = lightcraft_gpu::try_render(&src, &info, &s, &zoom, None).expect("fresh lens blur zoom").image;
        assert_eq!(cached, fresh, "{name}: cached zoom differs from a fresh render");
        assert_lens_blur_parity(name, &image.crop(win.x, win.y, win.w, win.h), &cached);
    }
}

#[test]
fn lens_blur_export_spreads_light_and_boosts_bokeh() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::FocusShape;
    use lightcraft_pipeline::{DeepSamples, OutputDepth};

    let (w, h) = (200, 160);
    let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| {
        let bokeh_light = (39..42).contains(&x) && (39..42).contains(&y);
        if bokeh_light || (x, y) == (100, 80) { [1.0; 3] } else { [0.05; 3] }
    }));
    let info = SourceInfo::default();
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::exact(w, h) };
    let draw = |name, s: &DevelopSettings| {
        let cpu = render(&src, &info, s, &req);
        let gpu = lightcraft_gpu::try_render(&src, &info, s, &req, None).expect("lens blur export");
        assert_lens_blur_parity(name, &cpu.image, &gpu.image);
        [cpu, gpu].map(|result| {
            let deep = result.deep.expect("linear export samples");
            assert_eq!((deep.width, deep.height), (w, h));
            let DeepSamples::F32(samples) = deep.samples else { panic!("expected a float export") };
            assert_eq!(samples.len(), w * h * 3);
            samples
        })
    };
    let mut s = DevelopSettings::default();
    let sharp = draw("sharp export", &s);
    s.lens_blur.enabled = true;
    s.lens_blur.amount = 100.0;
    s.lens_blur.shape = FocusShape::Round;
    let blurred = draw("blurred export", &s);
    s.lens_blur.boost = 100.0;
    let boosted = draw("boosted export", &s);

    let at = |samples: &[f32], x: usize, y: usize| samples[(y * w + x) * 3 + 1];
    for (i, renderer) in ["CPU", "GPU"].into_iter().enumerate() {
        let (sharp, blurred, boosted) = (&sharp[i], &blurred[i], &boosted[i]);
        let background = at(sharp, 40, 55);
        let excess = |samples: &[f32], x, y| at(samples, x, y) - background;
        let energy = |samples: &[f32]| (25..56).flat_map(|y| (25..56).map(move |x| excess(samples, x, y))).sum::<f32>();
        let peak = excess(blurred, 40, 40);
        assert!(peak > 0.0 && peak < excess(sharp, 40, 40) / 2.0, "{renderer}: the highlight should spread");
        for (x, y) in [(46, 40), (40, 46)] {
            assert!(excess(blurred, x, y) > peak / 4.0, "{renderer}: the disc should reach ({x}, {y})");
        }
        assert!(excess(blurred, 47, 47).abs() < peak / 10.0, "{renderer}: the disc should fall off diagonally");
        let retained = energy(blurred) / energy(sharp);
        assert!((0.85..1.15).contains(&retained), "{renderer}: retained {retained:.3} of the highlight energy");
        assert!(energy(boosted) > 2.0 * energy(blurred), "{renderer}: Boost should brighten the bokeh");
        assert!(excess(boosted, 40, 55).abs() < 1e-4, "{renderer}: Boost changed the background");
        assert!((at(boosted, 100, 80) - at(sharp, 100, 80)).abs() < 1e-4, "{renderer}: Boost changed the in-focus light");
    }
}

#[test]
fn overlapping_geometric_lens_blurs_match_in_both_mask_orders() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(200, 160, |x, y| if (68..72).contains(&x) && (66..94).contains(&y) { [0.9; 3] } else { [0.05; 3] }));
    let info = SourceInfo::default();
    let req = RenderRequest::exact(200, 160);
    let mask = |id, x| Mask {
        id,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(x, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 0.0, invert: false },
        }],
        adjust: lightcraft_develop::LocalAdjustments { lens_blur: 100.0, ..Default::default() },
        ..Default::default()
    };
    let mut s = DevelopSettings { masks: vec![mask(1, 0.30), mask(2, 0.575)], ..Default::default() };
    let draw = |name, s: &DevelopSettings| {
        let cpu = render(&src, &info, s, &req).image;
        let gpu = lightcraft_gpu::try_render(&src, &info, s, &req, None).expect("sequential lens blur render").image;
        assert_lens_blur_parity(name, &cpu, &gpu);
        gpu
    };
    let left_first = draw("left mask first", &s);
    s.masks.swap(0, 1);
    let right_first = draw("right mask first", &s);
    // The left blur spreads the bar into the overlap so the right blur can spread it farther.
    let probe = |image: &Rgba8| image.get(81, 80)[1];
    assert!(probe(&left_first) > probe(&right_first).saturating_add(MAX_LSB), "mask order should change how far the light spreads");
}

/// The full output controls the budget even when we only draw a tiny window.
/// Keep the read halo identical across the swap to exercise the linear cache key.
#[test]
fn lens_blur_follows_mask_order_in_a_cached_window() {
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::{PixelWindow, masks::max_masks, plan, render_cached};
    let src = Arc::new(Rgb32f::from_fn(1200, 800, |x, _| if x % 4 < 2 { [0.5; 3] } else { [0.1; 3] }));
    let info = SourceInfo::default();
    let win = PixelWindow { x: 2920, y: 1940, w: 160, h: 120 };
    let req = RenderRequest { window: Some(win), ..RenderRequest::fit(6000, 4000) };
    let mut s = DevelopSettings::default();
    let limit = {
        let p = plan(&src, &info, &s, &req);
        max_masks(&p.frame, p.w, p.h)
    };
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 0.0, invert: false };
    let plain = Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], ..Default::default() };
    s.masks = (1..=limit as u32).map(|id| Mask { id, ..plain.clone() }).collect();
    let cache = StageCache::default();
    let draw = |s: &DevelopSettings| {
        let cpu = render(&src, &info, s, &req).image;
        assert_eq!(render_cached(&src, &info, s, &req, &cache).image, cpu);
        let device = |cache| lightcraft_gpu::try_render(&src, &info, s, &req, cache).expect("gpu").image;
        let fresh = device(None);
        assert_eq!(device(Some(&cache)), fresh);
        let (mean, max, _) = diff(&cpu, &fresh);
        eprintln!("mask budget: mean {mean:.4} LSB, max {max} LSB");
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "mean {mean}, max {max}");
        cpu
    };
    let sharp = draw(&s);
    let mut blur = Mask { id: limit as u32 + 1, ..plain.clone() };
    blur.adjust.lens_blur = 4.0;
    blur.adjust.lens_blur_transition = 0.0;
    s.masks.push(blur);
    assert!(draw(&s) == sharp, "over-budget blur changed the window");
    s.masks.swap(limit - 1, limit);
    let blurred = draw(&s);
    assert!(blurred != sharp);
    // Same radius, but the selected side is now outside the window.
    s.masks[limit].adjust = s.masks[limit - 1].adjust;
    s.masks[limit].adjust.lens_blur_outside = true;
    s.masks.swap(limit - 1, limit);
    assert!(draw(&s) == sharp);
    s.masks.swap(limit - 1, limit);
    s.masks.insert(0, Mask { id: limit as u32 + 2, ..plain });
    assert!(draw(&s) == sharp);
}

/// #2866: process V37's luminance-weighted chromaticity for local Moiré and Noise, in an HDR float render large enough
/// for its luminance blur to reach past a pixel (uncropped, over about 1 160 px on the long edge; smaller uncropped
/// renders weigh every pixel as V31 does, so the cases above at 720 px don't reach it).
#[test]
fn local_moire_and_noise_weighting_matches_cpu_in_hdr() {
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::{DeepSamples, OutputDepth};
    let src = scene(1, 1800, 1200);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(1800, 1200);
    let at = |p: Process| {
        let mut s = DevelopSettings { process: p.version(), ..Default::default() };
        s.hdr.enabled = true;
        s.hdr.max_ev = 3.0;
        s.light.exposure = 1.5;
        let radial = MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.3, ry: 0.25, angle: 0.0, feather: 50.0, invert: false };
        s.masks = vec![Mask {
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: radial }],
            adjust: lightcraft_develop::LocalAdjustments { noise: 80.0, moire: 60.0, ..Default::default() },
            ..Default::default()
        }];
        s
    };
    // the weighting is reached: the CPU renders V37 apart from V31 at this size
    let samples = |p: Process| {
        let deep = render(&src, &raw, &at(p), &RenderRequest { depth: OutputDepth::F32Hdr, ..req }).deep.expect("float samples");
        let DeepSamples::F32(v) = deep.samples else { panic!("float samples") };
        v
    };
    assert!(samples(Process::V31) != samples(Process::V37), "V37 renders as V31 at 1800 px");
    check_hdr("HDR local noise and moiré (V37, 1800 px)", &src, &raw, &at(Process::V37), &req, true);
}

/// #2866: around the largest render whose local Moiré luminance blur blurs nothing (`local::chroma_weighted`), the GPU
/// takes the same path as the CPU: V31's plane at that size, black pixels included, and the weighting one pixel wider.
#[test]
fn local_moire_weighting_starts_at_the_same_size_as_on_the_cpu() {
    if !gpu() {
        return;
    }
    let h = 32;
    let at = |p: Process| {
        let mut s = DevelopSettings { process: p.version(), ..Default::default() };
        let linear = MaskShape::Linear { start: Point::new(1.5, 0.5), end: Point::new(1.6, 0.5) };
        s.masks = vec![Mask {
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: linear }],
            adjust: lightcraft_develop::LocalAdjustments { moire: 100.0, ..Default::default() },
            ..Default::default()
        }];
        s
    };
    let weighted = |w: usize| {
        let s = at(Process::V37);
        let sg = lightcraft_pipeline::local::plane_sigmas(&s, w as f64, w as f64, Quality::Full, false).chroma.expect("a chroma plane");
        lightcraft_pipeline::local::chroma_weighted(&s, sg, w, h)
    };
    let edge = (2..4000).find(|&w| weighted(w)).expect("weighted at some size") - 1;
    let raw = SourceInfo { raw: true, ..Default::default() };
    for w in [edge, edge + 1] {
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, _| if x % 2 == 0 { [0.0; 3] } else { [0.1; 3] }));
        let req = RenderRequest::fit(w, h);
        check(&format!("local moiré, black stripes, {w} px"), &src, &raw, &at(Process::V37), &req);
        let gpu = |p: Process| lightcraft_gpu::render(&src, &raw, &at(p), &req, None).expect("gpu render").image.data;
        assert_eq!(gpu(Process::V31) == gpu(Process::V37), w == edge, "{w} px: V37 against V31 on the GPU");
    }
}
