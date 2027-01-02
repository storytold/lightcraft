//! HDR merge on synthetic brackets: a procedural scene (scene-linear truth with real highlight
//! headroom) is "photographed" at several exposures with clipping, sensor noise, 14-bit
//! quantisation and small handheld shifts; the merge must recover the radiance.

use lightcraft_merge::frame::Frame;
use lightcraft_merge::hdr::{Deghost, HdrOptions, merge_hdr};
use lightcraft_merge::no_progress;
use lightcraft_raster::Rgb32f;

const W: usize = 640;
const H: usize = 420;
const M: usize = 16;

struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f32 {
        let (a, b) = (self.unit().max(1e-12), self.unit());
        ((-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).cos()) as f32
    }
}

/// Scene radiance (with margin), scaled so the median is ≈ 0.18 at exposure 1.
fn truth() -> Rgb32f {
    let scene = lightcraft_scenes::demo_library().into_iter().find(|s| s.kind == lightcraft_scenes::Kind::OceanSunset).unwrap();
    let img = scene.render(W + 2 * M, H + 2 * M);
    let mut l: Vec<f32> = img.data.iter().map(|p| p[1]).collect();
    l.sort_by(|a, b| a.total_cmp(b));
    let s = 0.18 / l[l.len() / 2].max(1e-6);
    img.map(|p| p.map(|v| v * s))
}

/// A disk of radiance `val` centred at (cx, cy), radius r (truth coordinates).
fn with_object(t: &Rgb32f, cx: f32, cy: f32, r: f32, val: [f32; 3]) -> Rgb32f {
    Rgb32f::from_fn(t.width, t.height, |x, y| {
        let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
        if d < r { val } else { t.get(x, y) }
    })
}

/// Photograph `t` at exposure `k`, content shifted by (dx, dy).
fn shoot(t: &Rgb32f, k: f32, dx: f32, dy: f32, seed: u64) -> Frame {
    let mut rng = Rng(seed * 0x9e37_79b9 + 7);
    let mut img = Rgb32f::from_fn(W, H, |x, y| t.sample_bilinear(x as f32 + 0.5 + M as f32 - dx, y as f32 + 0.5 + M as f32 - dy).map(|v| v * k));
    // shot + read noise, clipping at the white level, 14-bit quantisation
    for p in img.data.iter_mut() {
        for c in 0..3 {
            let s = p[c].max(0.0);
            let sigma = (1e-4 * s + 4e-8).sqrt();
            p[c] = ((s + sigma * rng.gauss()).clamp(0.0, 1.0) * 16383.0).round() / 16383.0;
        }
    }
    let mut f = Frame::from_linear_rec2020(img, Some((k as f64).log2()));
    f.raw = true;
    f.clip = 1.0;
    f
}

fn log_err(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|c| ((a[c] + 0.003).ln() - (b[c] + 0.003).ln()).abs()).fold(0.0, f32::max)
}

fn pct(mut v: Vec<f32>, p: f32) -> f32 {
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f32 * p) as usize]
}

#[test]
fn bracket_merge_recovers_radiance_and_alignment() {
    let t = truth();
    let shifts = [(3.25f32, -2.0f32), (0.0, 0.0), (-4.0, 1.5)];
    let ks = [0.25f32, 1.0, 4.0];
    let frames: Vec<Frame> = (0..3).map(|i| shoot(&t, ks[i], shifts[i].0, shifts[i].1, i as u64 + 1)).collect();
    let t0 = std::time::Instant::now();
    let r = merge_hdr(frames, &HdrOptions { align: true, deghost: Deghost::None }, &no_progress).unwrap();
    eprintln!("merge {W}x{H}: {:?}", t0.elapsed());
    assert_eq!(r.reference, 1);
    // exposure estimates within 0.02 EV of the truth
    for (i, k) in ks.iter().enumerate() {
        assert!((r.ev[i] - (*k as f64).log2()).abs() < 0.02, "ev {:?}", r.ev);
    }
    // alignment: the reference → frame mapping is the content shift
    for i in [0, 2] {
        let a = &r.alignments[i];
        for (x, y) in [(50.0, 50.0), (W as f64 - 50.0, H as f64 - 50.0), (320.0, 200.0)] {
            let p = a.h.apply(lightcraft_geom::Point::new(x, y));
            let err = ((p.x - x - shifts[i].0 as f64).powi(2) + (p.y - y - shifts[i].1 as f64).powi(2)).sqrt();
            assert!(err < 0.3, "frame {i} ({}, {} inliers, rms {:.3}): alignment error {err:.3} px", a.model, a.inliers, a.rms);
        }
    }
    // radiance vs truth (reference geometry), away from the borders, inside the bracket's range
    let mut errs = Vec::new();
    let mut recovered = Vec::new();
    let mut bias = 0f64;
    for y in 12..H - 12 {
        for x in 12..W - 12 {
            let want = t.get(x + M, y + M);
            let m = want[0].max(want[1]).max(want[2]);
            if !(0.002..3.5).contains(&m) {
                continue;
            }
            let e = log_err(r.radiance.get(x, y), want);
            let g = r.radiance.get(x, y)[1];
            bias += ((g + 0.003).ln() - (want[1] + 0.003).ln()) as f64;
            errs.push(e);
            if m > 1.2 {
                recovered.push(e);
            }
        }
    }
    let n_err = errs.len();
    eprintln!("mean signed log error (green): {:.4}", bias / n_err as f64);
    let (med, p95) = (pct(errs.clone(), 0.5), pct(errs, 0.95));
    eprintln!("log error: median {med:.4}, p95 {p95:.4}; highlights recovered: {} px", recovered.len());
    // noise-limited (the error is the worst of three channels); no bias
    assert!(med < 0.03 && p95 < 0.1, "median {med}, p95 {p95}");
    assert!((bias / n_err as f64).abs() < 0.01);
    assert!(recovered.len() > 200, "the scene should have highlights above the reference's clip");
    let rmed = pct(recovered, 0.5);
    assert!(rmed < 0.05, "recovered highlights: median log error {rmed}");
}

/// The result doesn't depend on the order the frames come in: every permutation of a bracket gives the same radiance and
/// deghost overlay, bit for bit, and the same per-frame results for each frame. (Real brackets merged in the app's
/// selection order and in the CLI's file order differed on 0.6 % of their pixels: alignment seeds followed the input
/// positions.)
#[test]
fn merge_does_not_depend_on_the_frame_order() {
    let t = truth();
    let shifts = [(3.25f32, -2.0f32), (0.0, 0.0), (-4.0, 1.5)];
    let ks = [0.25f32, 1.0, 4.0];
    let shot: Vec<Frame> = (0..3).map(|i| shoot(&t, ks[i], shifts[i].0, shifts[i].1, i as u64 + 1)).collect();
    let opts = HdrOptions { align: true, deghost: Deghost::Medium };
    let base = merge_hdr(shot.clone(), &opts, &no_progress).unwrap();
    assert_eq!(base.reference, 1);
    for perm in [[2usize, 0, 1], [1, 2, 0], [0, 2, 1]] {
        let r = merge_hdr(perm.iter().map(|&i| shot[i].clone()).collect(), &opts, &no_progress).unwrap();
        assert!(r.radiance.data == base.radiance.data, "{perm:?}: the radiance differs");
        assert!(r.ghost.data == base.ghost.data, "{perm:?}: the deghost overlay differs");
        assert_eq!(perm[r.reference], base.reference, "{perm:?}");
        for (p, &i) in perm.iter().enumerate() {
            assert_eq!(r.ev[p], base.ev[i], "{perm:?}");
            assert_eq!(r.alignments[p].h, base.alignments[i].h, "{perm:?}");
        }
    }
}

/// Pixels demosaiced next to clipped photosites read low in the clipped channel (real ARW brackets: the brightest
/// frame's green 3–5 % low within 2 px of clipped pixels, linear to 1 % elsewhere); the merge must not take them from
/// that frame, or bright windows get magenta fringes. Here the +2 EV frame's green is 5 % low around its clipped areas.
#[test]
fn pixels_next_to_clipped_ones_do_not_tint_the_merge() {
    let t = truth();
    let ks = [0.25f32, 1.0, 4.0];
    let mut frames: Vec<Frame> = (0..3).map(|i| shoot(&t, ks[i], 0.0, 0.0, i as u64 + 1)).collect();
    let (w, h) = (frames[2].image.width, frames[2].image.height);
    let clipped = |img: &Rgb32f, x: usize, y: usize| img.data[y * w + x].iter().any(|&v| v >= 1.0);
    let mut ring = vec![false; w * h];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let img = &frames[2].image;
            ring[y * w + x] = !clipped(img, x, y) && (y - 1..=y + 1).any(|yy| (x - 1..=x + 1).any(|xx| clipped(img, xx, yy)));
        }
    }
    for (p, &r) in frames[2].image.data.iter_mut().zip(&ring) {
        if r {
            p[1] *= 0.95;
        }
    }
    let r = merge_hdr(frames, &HdrOptions { align: false, deghost: Deghost::None }, &no_progress).unwrap();
    let ratio = |p: [f32; 3]| p[1] / (p[0] + p[2]);
    let mut devs = Vec::new();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let want = t.get(x + M, y + M);
            if ring[y * w + x] && want[0] > 0.01 && want[2] > 0.01 {
                devs.push(ratio(r.radiance.get(x, y)) / ratio(want) - 1.0);
            }
        }
    }
    assert!(devs.len() > 500, "ring pixels: {}", devs.len());
    let med = pct(devs, 0.5);
    assert!(med.abs() < 0.01, "green against red and blue on the ring: {:+.2} %", 100.0 * med);
}

#[test]
fn deghost_removes_a_moving_object() {
    let t = truth();
    let ks = [0.25f32, 1.0, 4.0];
    // a dark object at a different place in each frame (truth coordinates)
    let pos = [(200.0f32, 260.0f32), (330.0, 260.0), (460.0, 260.0)];
    let frames = |_: ()| -> Vec<Frame> {
        (0..3).map(|i| shoot(&with_object(&t, pos[i].0, pos[i].1, 28.0, [0.01, 0.012, 0.02]), ks[i], 0.0, 0.0, 10 + i as u64)).collect()
    };
    let ref_truth = with_object(&t, pos[1].0, pos[1].1, 28.0, [0.01, 0.012, 0.02]);
    let err_at = |img: &Rgb32f, cx: f32, cy: f32| -> f32 {
        let mut v = Vec::new();
        for y in (cy - 20.0) as usize..(cy + 20.0) as usize {
            for x in (cx - 20.0) as usize..(cx + 20.0) as usize {
                let (tx, ty) = (x - M, y - M);
                v.push(log_err(img.get(tx, ty), ref_truth.get(x, y)));
            }
        }
        v.iter().sum::<f32>() / v.len() as f32
    };
    let none = merge_hdr(frames(()), &HdrOptions { align: false, deghost: Deghost::None }, &no_progress).unwrap();
    let high = merge_hdr(frames(()), &HdrOptions { align: false, deghost: Deghost::High }, &no_progress).unwrap();
    let med = merge_hdr(frames(()), &HdrOptions { align: false, deghost: Deghost::Medium }, &no_progress).unwrap();
    for (cx, cy) in [pos[0], pos[2]] {
        let (en, eh, em) = (err_at(&none.radiance, cx, cy), err_at(&high.radiance, cx, cy), err_at(&med.radiance, cx, cy));
        eprintln!("ghost at ({cx},{cy}): none {en:.3}, medium {em:.3}, high {eh:.3}");
        assert!(en > 0.15, "without deghosting the object leaves a ghost ({en})");
        assert!(eh < 0.08 && em < 0.12, "deghosting removes it (high {eh}, medium {em})");
        // the overlay marks the ghost
        let g = high.ghost.get((cx - M as f32) as usize, (cy - M as f32) as usize);
        assert!(g > 0.5, "overlay at the ghost: {g}");
    }
    assert!(none.ghost.data.is_empty());
    let mean = high.ghost.data.iter().sum::<f32>() / high.ghost.data.len() as f32;
    assert!(mean < 0.08, "the overlay is local (mean {mean})");
}

/// A dark night sky (≈ 0.3 % of the reference's white) with a soft star of peak `peak` (Gaussian, σ = 3 px) at (cx, cy)
/// in truth coordinates.
fn night_with_star(cx: f32, cy: f32, peak: f32) -> Rgb32f {
    Rgb32f::from_fn(W + 2 * M, H + 2 * M, |x, y| {
        let sky = 0.003 * (1.0 + 0.3 * (x as f32 / (W + 2 * M) as f32));
        let d2 = (x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2);
        [sky + peak * (-d2 / 18.0).exp(); 3]
    })
}

/// Night brackets of a star that moves between the frames (the sky turns during a tripod bracket): its core clips in the
/// reference and in the brighter frame, not in the darkest one.
fn moving_star_frames(xs: [f32; 3]) -> Vec<Frame> {
    let ks = [0.0625f32, 1.0, 8.0];
    (0..3).map(|i| shoot(&night_with_star(xs[i], 210.0 + M as f32, 10.0), ks[i], 0.0, 0.0, 30 + i as u64)).collect()
}

#[test]
fn a_clipped_star_of_the_reference_is_not_erased_by_frames_where_it_moved() {
    let xs = [280.0 + M as f32, 320.0 + M as f32, 360.0 + M as f32];
    let r = merge_hdr(moving_star_frames(xs), &HdrOptions { align: false, deghost: Deghost::None }, &no_progress).unwrap();
    assert_eq!(r.reference, 1);
    // the reference saw the star clipped here, so the scene is at least that bright; the frames where the star had moved
    // read the dark sky there and must not replace it (which left a black hole in real night brackets)
    let core = r.radiance.get(320, 210);
    let m = core[0].max(core[1]).max(core[2]);
    assert!(m > 0.9, "the reference's clipped star core was erased: {core:?}");
}

#[test]
fn deghost_removes_a_bright_frames_ghost_in_a_dark_sky() {
    let xs = [280.0 + M as f32, 320.0 + M as f32, 360.0 + M as f32];
    let r = merge_hdr(moving_star_frames(xs), &HdrOptions { align: false, deghost: Deghost::High }, &no_progress).unwrap();
    // where only the brightest frame had the star, the sky is what the reference saw: no ring of its unclipped halo
    let mut worst = 0f32;
    for y in 196..224 {
        for x in 346..374 {
            let p = r.radiance.get(x, y);
            worst = worst.max(p[1]);
        }
    }
    assert!(worst < 0.02, "the brightest frame's star is left as a ghost (peak {worst})");
    assert!(r.ghost.get(360, 210) > 0.5, "the overlay marks the ghost");
}

/// A camera's tone curve: lifts and compresses the highlights, darkens the deepest shadows; 1.0 and above is white.
fn camera_curve(x: f32) -> f32 {
    (1.18 * x / (x + 0.18)).clamp(0.0, 1.0).powf(1.3)
}

/// Photograph `t` at exposure `k` as a camera writing an 8-bit sRGB JPEG would: the tone curve `tone`, then the sRGB
/// encoding in 256 levels; decoded back as the codecs do (the sRGB curve undone, the tone curve not).
fn shoot_display(t: &Rgb32f, k: f32, tone: fn(f32) -> f32) -> Frame {
    use lightcraft_color::transfer::{linear_to_srgb, srgb_to_linear};
    let img = Rgb32f::from_fn(W, H, |x, y| t.get(x + M, y + M).map(|v| srgb_to_linear((linear_to_srgb(tone(v * k)) * 255.0).round() / 255.0)));
    Frame { display_referred: true, ..Frame::from_linear_rec2020(img, Some((k as f64).log2())) }
}

/// Median log error of a merge against the truth once the merge's overall scale is taken out (a curve recovered from
/// the bracket alone fixes radiance up to a factor), over the pixels the bracket exposes well somewhere.
fn scaled_log_error(r: &Rgb32f, t: &Rgb32f) -> f32 {
    let mut pairs = Vec::new();
    for y in 0..H {
        for x in 0..W {
            let (got, want) = (r.get(x, y), t.get(x + M, y + M));
            for c in 0..3 {
                if (0.01..3.5).contains(&want[c]) && got[c] > 0.0 {
                    pairs.push(got[c].ln() - want[c].ln());
                }
            }
        }
    }
    let scale = pct(pairs.clone(), 0.5);
    pct(pairs.iter().map(|d| (d - scale).abs()).collect(), 0.5)
}

const NO_ALIGN: HdrOptions = HdrOptions { align: false, deghost: Deghost::None };

/// In a low-key bracket, clipped highlights and a small surviving bright patch must not reverse
/// the exposure order estimated without metadata or pixel pairs that are well exposed in both frames.
#[test]
fn sparse_positive_samples_do_not_reverse_exposure_order() {
    let dark = Rgb32f::from_fn(100, 100, |x, y| if y == 0 { [if x == 0 { 0.9 } else { 0.5 }; 3] } else { [0.0; 3] });
    let bright = Rgb32f::from_fn(100, 100, |_, y| if y == 0 { [1.0; 3] } else { [0.000004; 3] });
    let frame = |img| {
        let mut f = Frame::from_linear_rec2020(img, None);
        f.clip = 1.0;
        f
    };
    let shot = [frame(dark), frame(bright)];
    for order in [[0usize, 1], [1, 0]] {
        let result = merge_hdr(order.iter().map(|&i| shot[i].clone()).collect(), &NO_ALIGN, &no_progress).unwrap();
        let dark_pos = order.iter().position(|&i| i == 0).unwrap();
        let bright_pos = order.iter().position(|&i| i == 1).unwrap();
        assert_eq!(result.reference, bright_pos, "{order:?}: reference, EV {:?}", result.ev);
        assert!(result.ev[dark_pos] < result.ev[bright_pos], "{order:?}: EV {:?}", result.ev);
        assert!(result.ev_exif.is_none());
    }
}

/// When most of the subject clips, its small surviving dim patch is not representative of the
/// whole subject. The black border is identical in both frames and there are too few usable pairs.
#[test]
fn partially_clipped_subject_keeps_bracket_exposure_order() {
    let dark = Rgb32f::from_fn(100, 100, |_, y| {
        [if y < 60 {
            0.0
        } else if y == 99 {
            0.1
        } else {
            0.5
        }; 3]
    });
    let bright = Rgb32f::from_fn(100, 100, |_, y| {
        [if y < 60 {
            0.0
        } else if y == 99 {
            0.2
        } else {
            1.0
        }; 3]
    });
    let frame = |img| {
        let mut f = Frame::from_linear_rec2020(img, None);
        f.clip = 1.0;
        f
    };
    let shot = [frame(dark), frame(bright)];
    for order in [[0usize, 1], [1, 0]] {
        let result = merge_hdr(order.iter().map(|&i| shot[i].clone()).collect(), &NO_ALIGN, &no_progress).unwrap();
        let dark_pos = order.iter().position(|&i| i == 0).unwrap();
        let bright_pos = order.iter().position(|&i| i == 1).unwrap();
        assert_eq!(result.reference, bright_pos, "{order:?}: reference, EV {:?}", result.ev);
        let stops = result.ev[bright_pos] - result.ev[dark_pos];
        assert!((stops - 1.0).abs() < 1e-6, "{order:?}: EV {:?}", result.ev);
        assert!(result.ev_exif.is_none());
    }
}

fn assert_no_exif_one_stop(dark: Rgb32f, bright: Rgb32f) {
    let frame = |img| {
        let mut f = Frame::from_linear_rec2020(img, None);
        f.clip = 1.0;
        f
    };
    let shot = [frame(dark), frame(bright)];
    for order in [[0usize, 1], [1, 0]] {
        let result = merge_hdr(order.iter().map(|&i| shot[i].clone()).collect(), &NO_ALIGN, &no_progress).unwrap();
        let dark_pos = order.iter().position(|&i| i == 0).unwrap();
        let bright_pos = order.iter().position(|&i| i == 1).unwrap();
        assert_eq!(result.reference, bright_pos, "{order:?}: reference, EV {:?}", result.ev);
        let stops = result.ev[bright_pos] - result.ev[dark_pos];
        assert!((stops - 1.0).abs() < 1e-6, "{order:?}: EV {:?}", result.ev);
        assert!(result.ev_exif.is_none());
    }
}

/// The bright exposure makes a black background slightly positive, but the same saturated
/// highlights cannot move the estimator to different parts of the two luminance distributions.
#[test]
fn no_exif_clipped_support_with_background_signal_keeps_exposure_order() {
    let dark = Rgb32f::from_fn(100, 100, |_, y| {
        [if y < 94 {
            0.0
        } else if y < 99 {
            1.0
        } else {
            0.1
        }; 3]
    });
    let bright = Rgb32f::from_fn(100, 100, |_, y| {
        [if y < 94 {
            0.000004
        } else if y < 99 {
            1.0
        } else {
            0.2
        }; 3]
    });
    assert_no_exif_one_stop(dark, bright);
}

/// A clipped red channel does not make the luminance of the entire red pixel 1.0. There are
/// only 400 usable neutral pairs, so this exercises the no-EXIF brightness fallback.
#[test]
fn no_exif_clipped_red_channel_keeps_weighted_luminance() {
    let dark = Rgb32f::from_fn(100, 100, |_, y| {
        if y < 60 {
            [0.0; 3]
        } else if y < 96 {
            [0.5, 0.0, 0.0]
        } else {
            [0.125; 3]
        }
    });
    let bright = dark.map(|c| c.map(|v| v * 2.0));
    assert_no_exif_one_stop(dark, bright);
}

/// Gap 29 (#4853): JPEG brackets were merged as if their decoded values were linear light, so the camera's tone curve
/// stayed in the radiance. The curve recovered from the bracket brings the merge far closer to the scene.
#[test]
fn a_jpeg_bracket_is_merged_in_linear_light_once_its_camera_curve_is_recovered() {
    let t = truth();
    let bracket = |display_referred: bool| -> Vec<Frame> {
        [0.25f32, 1.0, 4.0].iter().map(|k| Frame { display_referred, ..shoot_display(&t, *k, camera_curve) }).collect()
    };
    let recovered = merge_hdr(bracket(true), &NO_ALIGN, &no_progress).unwrap();
    let assumed_linear = merge_hdr(bracket(false), &NO_ALIGN, &no_progress).unwrap();
    assert!(recovered.response.is_some(), "a curve is recovered");
    assert!(assumed_linear.response.is_none());
    let (with, without) = (scaled_log_error(&recovered.radiance, &t), scaled_log_error(&assumed_linear.radiance, &t));
    eprintln!("median scaled log error: {with:.4} with the recovered curve, {without:.4} taken as linear");
    assert!(with < 0.5 * without, "recovered curve {with}, linear assumption {without}");
    // the middle level keeps the brightness the linear assumption gave it, so the merge opens about as bright as before
    // (scaled at the top level instead, this one opened 1.4 EV darker)
    let median = |r: &Rgb32f| pct(r.data.iter().map(|p| p[1]).collect(), 0.5);
    let brightness = (median(&recovered.radiance) / median(&assumed_linear.radiance)).log2();
    eprintln!("median brightness with the curve: {brightness:+.3} EV");
    assert!(brightness.abs() < 0.5, "the merge opens {brightness:+.2} EV off the linear assumption's brightness");
}

/// A display-referred bracket that is already linear once its transfer function is undone (an sRGB PNG rendered from
/// linear light) gets no curve: the fit can't explain it clearly better, and the merge is the one it was.
#[test]
fn a_bracket_that_is_already_linear_keeps_the_linear_assumption() {
    let t = truth();
    let frames: Vec<Frame> = [0.25f32, 1.0, 4.0].iter().map(|k| shoot_display(&t, *k, |x| x.clamp(0.0, 1.0))).collect();
    let r = merge_hdr(frames, &NO_ALIGN, &no_progress).unwrap();
    assert!(r.response.is_none(), "residual ratio {:?}", r.response.as_ref().map(|c| c.residual_ratio));
}

/// A bracket of flat patches gives thousands of samples that repeat a handful of levels: they don't constrain a curve
/// over the rest of the range, so none is recovered (a smooth curve through those few levels fits them almost exactly
/// and would replace the decode of every other level with a guess, CodeRabbit on #4854).
#[test]
fn a_bracket_of_a_few_flat_levels_recovers_no_curve() {
    let patches = Rgb32f::from_fn(W + 2 * M, H + 2 * M, |x, y| match (x * 3 / (W + 2 * M), y * 2 / (H + 2 * M)) {
        (0, 0) => [0.05; 3],
        (1, 0) => [0.12; 3],
        (2, 0) => [0.3; 3],
        (0, _) => [0.08, 0.06, 0.05],
        (1, _) => [0.2, 0.18, 0.15],
        _ => [0.5, 0.45, 0.4],
    });
    let frames: Vec<Frame> = [0.25f32, 1.0, 4.0].iter().map(|k| shoot_display(&patches, *k, camera_curve)).collect();
    let r = merge_hdr(frames, &NO_ALIGN, &no_progress).unwrap();
    assert!(r.response.is_none(), "residual ratio {:?}", r.response.as_ref().map(|c| c.residual_ratio));
}

/// Undoing a recovered curve is a full-resolution pass per frame, so a cancel there is seen before the ratio pass and
/// the deghost stage rather than after every frame is done (vangel76 on #4854).
#[test]
fn a_cancel_while_a_jpeg_bracket_is_linearised_stops_before_the_ratio_pass() {
    let t = truth();
    let frames: Vec<Frame> = [0.25f32, 1.0, 4.0].iter().map(|k| shoot_display(&t, *k, camera_curve)).collect();
    let calls = std::sync::Mutex::new(Vec::<f32>::new());
    // cancel at the first check after the one that opens the stage (0.45)
    let progress = |f: f32, _: &str| {
        let Ok(mut c) = calls.lock() else { return false };
        let opened = c.iter().any(|&g| g >= 0.45);
        c.push(f);
        !(opened && f >= 0.45)
    };
    let r = merge_hdr(frames, &NO_ALIGN, &progress);
    assert!(matches!(r, Err(lightcraft_merge::MergeError::Cancelled)), "the merge stops");
    let last = calls.lock().map(|c| c.last().copied()).ok().flatten();
    assert!(last.is_some_and(|f| f < 0.55), "cancel seen at {last:?}, before the deghost stage (0.55)");
}

/// An HDR AVIF (PQ or HLG) is integer-coded like a JPEG, but its decode is linear light with highlights above 1.0. It is
/// not taken for a display encoding, so its bracket keeps the linear path and its highlights instead of having them
/// clipped to the top level of a recovered curve (wanikhawar on #4854).
#[test]
fn an_hdr_avif_is_not_taken_for_a_display_encoding() {
    let (w, h) = (32u32, 32u32);
    let ramp: Vec<f32> = (0..w * h).flat_map(|i| [(i % w) as f32 / 8.0; 3]).collect();
    for transfer in [lightcraft_codecs::HdrTransfer::Pq, lightcraft_codecs::HdrTransfer::Hlg] {
        let hdr = lightcraft_codecs::encode_avif_hdr(w, h, &ramp, 95, 10, &Default::default(), transfer).unwrap();
        let f = lightcraft_merge::load_frame(&hdr, None, false, false).unwrap();
        assert!(f.image.data.iter().any(|p| p[0] > 1.0), "the {transfer:?} decode keeps its highlights");
        assert!(!f.display_referred, "{transfer:?} is not a display encoding");
    }
    let bytes: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 8) as u8; 3]).collect();
    let sdr =
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::new(w, h, 3, lightcraft_codecs::Samples::U8(&bytes)), &Default::default())
            .unwrap();
    assert!(lightcraft_merge::load_frame(&sdr, None, false, false).unwrap().display_referred, "an 8-bit PNG is");
}

/// Each channel's curve was scaled so that its top level is 1.0, but no sample weighs the top level: it is extrapolated,
/// and differently for a channel whose samples stop short of it. All channels are scaled at the middle level instead,
/// so a neutral grey stays neutral (wanikhawar on #4854).
#[test]
fn a_neutral_grey_stays_neutral_when_one_channel_never_reaches_the_highlights() {
    // left: a neutral ramp that stays below the highlights in every frame; right: an orange whose red and green reach
    // them in the brighter frames while its blue stays dark
    let (tw, th) = (W + 2 * M, H + 2 * M);
    let scene = Rgb32f::from_fn(tw, th, |x, y| {
        let t = y as f32 / th as f32;
        if x < tw / 2 { [0.002 + 0.054 * t; 3] } else { [0.02 + 1.2 * t, 0.01 + 0.5 * t, 0.003] }
    });
    let bracket = |display_referred: bool| -> Vec<Frame> {
        [0.25f32, 1.0, 4.0].iter().map(|k| Frame { display_referred, ..shoot_display(&scene, *k, camera_curve) }).collect()
    };
    let r = merge_hdr(bracket(true), &NO_ALIGN, &no_progress).unwrap();
    assert!(r.response.is_some(), "a curve is recovered");
    let cast: Vec<f32> = (0..H)
        .flat_map(|y| (8..W / 2 - M - 8).map(move |x| (x, y)))
        .map(|(x, y)| r.radiance.get(x, y))
        .filter(|p| p[2] > 0.0)
        .map(|p| (p[0] / p[2]).ln().abs())
        .collect();
    let cast = pct(cast, 0.5);
    assert!(cast < 0.02, "a neutral grey comes out with a cast of {cast} (ln red/blue)");
}

/// [`shoot_display`] with JPEG-like noise: `sigma` levels of Gaussian noise on the 8-bit code values.
fn shoot_noisy(t: &Rgb32f, k: f32, sigma: f32, seed: u64) -> Frame {
    use lightcraft_color::transfer::{linear_to_srgb, srgb_to_linear};
    let mut rng = Rng(seed * 0x9e37_79b9 + 11);
    let mut img = t.clone();
    for p in img.data.iter_mut() {
        for v in p.iter_mut() {
            *v = srgb_to_linear(((linear_to_srgb(camera_curve(*v * k)) * 255.0 + sigma * rng.gauss()).round().clamp(0.0, 255.0)) / 255.0);
        }
    }
    Frame { display_referred: true, ..Frame::from_linear_rec2020(img, Some((k as f64).log2())) }
}

/// The merge dialog's preview runs on frames of at most 1,024 px, the final merge at full size. The curve is fitted on
/// frames box-filtered to the same size in both, so JPEG noise can't pass the tests at one size and fail them at the
/// other, leaving the written DNG tone-curved while the preview showed it linearised (wanikhawar on #4854).
#[test]
fn a_noisy_bracket_gets_the_same_curve_at_preview_size_and_at_full_size() {
    use lightcraft_merge::response::{FIT_EDGE, recover};
    use lightcraft_raster::resample::{Filter, fit};
    let scene = lightcraft_scenes::demo_library().into_iter().find(|s| s.kind == lightcraft_scenes::Kind::OceanSunset).unwrap();
    let img = scene.render(2 * FIT_EDGE, 4 * FIT_EDGE / 3);
    let mut l: Vec<f32> = img.data.iter().map(|p| p[1]).collect();
    l.sort_by(|a, b| a.total_cmp(b));
    let s = 0.18 / l[l.len() / 2].max(1e-6);
    let t = img.map(|p| p.map(|v| v * s));
    let ks = [0.25f32, 1.0, 4.0];
    let full: Vec<Frame> = ks.iter().zip(1..).map(|(k, seed)| shoot_noisy(&t, *k, 3.0, seed)).collect();
    let preview: Vec<Frame> = full.iter().map(|f| Frame { image: fit(&f.image, FIT_EDGE, FIT_EDGE, Filter::Box), ..f.clone() }).collect();
    let ln_dt: Vec<f64> = ks.iter().map(|k| f64::from(*k).ln()).collect();
    let valid = vec![None; ks.len()];
    let (at_full, at_preview) = (recover(&full, &valid, &ln_dt), recover(&preview, &valid, &ln_dt));
    let (a, b) = (at_full.expect("a curve at full size"), at_preview.expect("a curve at preview size"));
    let worst = (0..3).flat_map(|c| (32..224).map(move |z| (c, z))).map(|(c, z)| (a.levels[c][z] / b.levels[c][z]).ln().abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.05, "the two curves differ by up to {worst} (ln)");
}

/// An HDR panorama's brackets get one curve fitted from all of them. On its own, a position of flat patches (sky) gives
/// none while its neighbours are linearised, which shows as seams; together they share one (wanikhawar on #4854).
#[test]
fn an_hdr_panoramas_brackets_share_one_curve() {
    let t = truth();
    let patches = Rgb32f::from_fn(W + 2 * M, H + 2 * M, |x, y| match (x * 3 / (W + 2 * M), y * 2 / (H + 2 * M)) {
        (0, 0) => [0.05; 3],
        (1, 0) => [0.12; 3],
        (2, 0) => [0.3; 3],
        (0, _) => [0.08, 0.06, 0.05],
        (1, _) => [0.2, 0.18, 0.15],
        _ => [0.5, 0.45, 0.4],
    });
    let bracket = |scene: &Rgb32f| -> Vec<Frame> { [0.25f32, 1.0, 4.0].iter().map(|k| shoot_display(scene, *k, camera_curve)).collect() };
    let alone = merge_hdr(bracket(&patches), &NO_ALIGN, &no_progress).unwrap();
    assert!(alone.response.is_none(), "on its own, the flat position gets no curve");
    assert_eq!(alone.linear, Some(lightcraft_merge::response::Linear::TooFewLevels), "and says why");
    let r = lightcraft_merge::merge_hdr_brackets(vec![bracket(&t), bracket(&patches)], &NO_ALIGN, &no_progress).unwrap();
    let curves: Vec<_> = r.iter().map(|r| r.response.clone()).collect();
    assert!(curves[0].is_some(), "the panorama gets a curve");
    assert_eq!(curves[0], curves[1], "every position the same one");
}

/// EXIF exposure times are nominal (1/60 s for 1/64 s, a rounded auto ISO). The fit takes them as they are, so their
/// errors could pass for curve shape and also inflate the linear assumption's residual, making the gain test easier to
/// pass. With errors of a sixth of a stop, a curved bracket still gets its curve and a linear one still gets none
/// (wanikhawar on #4854).
#[test]
fn rounded_exif_exposures_still_recover_a_curve_only_where_there_is_one() {
    let t = truth();
    // the frames' true exposures; EXIF says otherwise by up to a sixth of a stop
    let shots = [(0.25f32, 0.16), (1.0, -0.1), (4.0, 0.12)];
    let bracket = |tone: fn(f32) -> f32| -> Vec<Frame> {
        shots.iter().map(|(k, off)| Frame { exposure: Some((*k as f64).log2() + off), ..shoot_display(&t, *k, tone) }).collect()
    };
    let curved = merge_hdr(bracket(camera_curve), &NO_ALIGN, &no_progress).unwrap();
    assert!(curved.response.is_some(), "the camera curve is still recovered");
    let linear = merge_hdr(bracket(|x| x.clamp(0.0, 1.0)), &NO_ALIGN, &no_progress).unwrap();
    assert!(linear.response.is_none(), "a linear bracket still gets none: residual ratio {:?}", linear.response.map(|c| c.residual_ratio));
    let assumed_linear =
        merge_hdr(bracket(camera_curve).into_iter().map(|f| Frame { display_referred: false, ..f }).collect(), &NO_ALIGN, &no_progress).unwrap();
    let (with, without) = (scaled_log_error(&curved.radiance, &t), scaled_log_error(&assumed_linear.radiance, &t));
    assert!(with < 0.5 * without, "recovered curve {with}, linear assumption {without}");
}

/// Undoing a recovered curve goes through a table per channel rather than the sRGB encoding of every value of every
/// frame (wanikhawar on #4854). The table gives the curve's own values, near black and at the clip as in between.
#[test]
fn a_frame_linearised_through_the_table_gets_the_curves_values() {
    let t = truth();
    let frames: Vec<Frame> = [0.25f32, 1.0, 4.0].iter().map(|k| shoot_display(&t, *k, camera_curve)).collect();
    let curve = merge_hdr(frames, &NO_ALIGN, &no_progress).unwrap().response.expect("a curve is recovered");
    let ramp: Vec<f32> = (0..=4000).map(|i| (i as f32 / 4000.0).powi(3) * 1.1).collect();
    let mut f = Frame::from_linear_rec2020(Rgb32f::from_fn(ramp.len(), 1, |x, _| [ramp[x]; 3]), None);
    curve.linearise(&mut f);
    for (x, v) in ramp.iter().enumerate() {
        for c in 0..3 {
            let (got, want) = (f.image.get(x, 0)[c], curve.apply(c, *v));
            assert!((got - want).abs() <= 2e-3 * want + 2e-5, "channel {c} at {v}: {got} through the table, {want} exact");
        }
    }
}
