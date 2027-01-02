use super::*;
use crate::torch::Tensor;

/// Deterministic numbers in [-1, 1).
fn noise(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        })
        .collect()
}

fn tensor(c: usize, h: usize, w: usize, seed: u64) -> T {
    T { c, h, w, d: noise(c * h * w, seed) }
}

/// A convolution straight from its definition (PyTorch weight layout, zero padding), pixel-major.
fn naive_conv(x: &T, raw: &[f32], cout: usize, k: usize, stride: usize, pad: usize, groups: usize) -> T {
    let (cg, og) = (x.c / groups, cout / groups);
    let oh = (x.h + 2 * pad - k) / stride + 1;
    let ow = (x.w + 2 * pad - k) / stride + 1;
    let mut out = T::zeros(cout, oh, ow).unwrap();
    for oy in 0..oh {
        for ox in 0..ow {
            for co in 0..cout {
                let g = co / og;
                let mut s = 0.0;
                for ci in 0..cg {
                    for ky in 0..k {
                        for kx in 0..k {
                            let (iy, ix) = ((oy * stride + ky) as isize - pad as isize, (ox * stride + kx) as isize - pad as isize);
                            if iy < 0 || ix < 0 || iy >= x.h as isize || ix >= x.w as isize {
                                continue;
                            }
                            let v = x.d[(iy as usize * x.w + ix as usize) * x.c + g * cg + ci];
                            s += v * raw[((co * cg + ci) * k + ky) * k + kx];
                        }
                    }
                }
                out.d[(oy * ow + ox) * cout + co] = s;
            }
        }
    }
    out
}

fn sd(entries: Vec<(&str, Vec<usize>, Vec<f32>)>) -> StateDict {
    entries.into_iter().map(|(n, shape, data)| (n.to_string(), Tensor { shape, data })).collect()
}

fn close(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    assert!(a.iter().chain(b).all(|v| v.is_finite()), "a result that is not a number is never close");
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

#[test]
fn convolutions_match_their_definition_for_every_kernel_stride_and_grouping() {
    let x = tensor(12, 9, 7, 1);
    // (cout, k, stride, groups): the head/tail and offset 3 × 3s, the 2 × 2 down-convolutions, the grouped transforms
    for (cout, k, stride, groups) in [(8, 3, 1, 1), (6, 1, 1, 1), (12, 1, 1, 4), (24, 1, 1, 12), (10, 2, 2, 1)] {
        let raw = noise(cout * (12 / groups) * k * k, 7 + cout as u64);
        let state = sd(vec![("c.weight", vec![cout, 12 / groups, k, k], raw.clone())]);
        let mut w = Weights { sd: &state, prefix: "", params: 0 };
        let c = w.conv("c", [12, cout, k, stride, groups], false).unwrap();
        let x = if stride == 2 { tensor(12, 8, 6, 1) } else { x.clone() };
        let want = naive_conv(&x, &raw, cout, k, stride, c.pad, groups);
        let got = conv(&x, &c).unwrap();
        assert_eq!((got.h, got.w), (want.h, want.w));
        assert!(close(&got.d, &want.d) < 1e-4, "k {k} stride {stride} groups {groups}");
    }
    // a picture taller than one block of rows, so blocks and their edges are exercised
    let tall = tensor(5, 70, 9, 3);
    let raw = noise(4 * 5 * 9, 11);
    let state = sd(vec![("c.weight", vec![4, 5, 3, 3], raw.clone())]);
    let c = Weights { sd: &state, prefix: "", params: 0 }.conv("c", [5, 4, 3, 1, 1], false).unwrap();
    assert!(close(&conv(&tall, &c).unwrap().d, &naive_conv(&tall, &raw, 4, 3, 1, 1, 1).d) < 1e-4);
}

#[test]
fn depthwise_and_up_convolutions_match_their_definition() {
    let x = tensor(6, 7, 5, 2);
    let raw = noise(6 * 9, 5);
    let state = sd(vec![("d.weight", vec![6, 1, 3, 3], raw.clone()), ("u.weight", vec![6, 3, 2, 2], noise(6 * 3 * 4, 9))]);
    let mut w = Weights { sd: &state, prefix: "", params: 0 };
    let d = w.depthwise("d", 6, 3).unwrap();
    assert!(close(&depthwise(&x, &d).unwrap().d, &naive_conv(&x, &raw, 6, 3, 1, 1, 6).d) < 1e-5);
    let u = w.up("u", 6, 3).unwrap();
    let got = up(&x, &u).unwrap();
    let uw = &state["u.weight"].data;
    for oy in 0..14 {
        for ox in 0..10 {
            for co in 0..3 {
                let (iy, ix, t) = (oy / 2, ox / 2, (oy % 2) * 2 + ox % 2);
                let want: f32 = (0..6).map(|ci| x.d[(iy * 5 + ix) * 6 + ci] * uw[(ci * 3 + co) * 4 + t]).sum();
                assert!((got.d[(oy * 10 + ox) * 3 + co] - want).abs() < 1e-5);
            }
        }
    }
}

#[test]
fn the_neighbourhood_is_sampled_where_the_offsets_point() {
    let (h, w) = (6, 7);
    let x = tensor(2, h, w, 4);
    let at = |c: usize, y: isize, xx: isize| {
        if y < 0 || xx < 0 || y >= h as isize || xx >= w as isize { 0.0 } else { x.d[(y as usize * w + xx as usize) * 2 + c] }
    };
    // no offsets: the plain 3 × 5 neighbourhood, zero outside the picture
    let still = gather(&x, &T::zeros(30, h, w).unwrap(), 3, 5).unwrap();
    for p in 0..h * w {
        let (py, px) = ((p / w) as isize, (p % w) as isize);
        for n in 0..15 {
            let (i, j) = ((n / 5) as isize, (n % 5) as isize);
            for c in 0..2 {
                assert_eq!(still.d[p * 30 + c * 15 + n], at(c, py - 1 + i, px - 2 + j));
            }
        }
    }
    // a whole-cell offset moves the sample; half a cell averages two neighbours
    let mut off = T::zeros(30, h, w).unwrap();
    let centre = 7; // (1, 2): the pixel itself
    for p in 0..h * w {
        off.d[p * 30 + 2 * centre] = 1.0; // one row down
        off.d[p * 30 + 2 * centre + 1] = 0.5; // half a column right
    }
    let moved = gather(&x, &off, 3, 5).unwrap();
    let (py, px) = (2isize, 3isize);
    let p = (py as usize) * w + px as usize;
    let want = 0.5 * (at(0, py + 1, px) + at(0, py + 1, px + 1));
    assert!((moved.d[p * 30 + centre] - want).abs() < 1e-6);
}

#[test]
fn a_model_of_the_published_shape_loads_and_cleans_a_tile_into_rgb() {
    let net = Arc::new(Net::from_state_dict(&synthetic_weights(4)).unwrap());
    assert!(net.params() > 0 && net.macs(16) > 0);
    let runner = NlmfRunner { net, noise: Some((0.01, 0.0001)) };
    let t = 16;
    let out = runner.run(&vec![0.3; 4 * t * t]).unwrap();
    assert_eq!(out.len(), 3 * (2 * t) * (2 * t));
    assert!(out.iter().all(|v| v.is_finite()));
    // without the photo's noise the tile measures its own
    assert!(NlmfRunner { noise: None, ..runner.clone() }.run(&vec![0.3; 4 * t * t]).is_ok_and(|o| o.iter().all(|v| v.is_finite())));
    // a tile whose side does not divide by four, and one of the wrong length, are refused
    assert!(runner.run(&vec![0.3; 4 * 18 * 18]).is_err());
    assert!(runner.run(&[0.3; 7]).is_err());
}

#[test]
fn weights_of_another_shape_or_with_bad_numbers_are_refused() {
    let good = synthetic_weights(4);
    assert!(Net::from_state_dict(&good).is_ok());
    let mut missing = good.clone();
    missing.remove("model.body.0.dct_sub.weight");
    assert!(Net::from_state_dict(&missing).is_err());
    let mut wrong = good.clone();
    wrong.insert("model.tail.weight".into(), Tensor { shape: vec![3, 4, 3, 3], data: vec![0.0; 108] });
    assert!(Net::from_state_dict(&wrong).is_err());
    let mut nan = good;
    if let Some(t) = nan.get_mut("model.head.weight") {
        t.data[0] = f32::NAN;
    }
    assert!(Net::from_state_dict(&nan).is_err());
    assert!(Net::from_state_dict(&StateDict::new()).is_err());
}

/// Opt-in: `LC_NLMF_CKPT=<rawnoise_25_15_9nbr.ckpt> cargo test -p lightcraft-denoise --features runtime --release -- --ignored nlmf`
#[test]
#[ignore = "needs the published weights: set LC_NLMF_CKPT"]
fn the_published_model_cleans_noise_much_better_than_doing_nothing() {
    let Some(path) = std::env::var_os("LC_NLMF_CKPT") else { return };
    let sd = crate::torch::read_state_dict(std::path::Path::new(&path)).unwrap();
    let net = Arc::new(Net::from_state_dict(&sd).unwrap());
    eprintln!("{} numbers, {:.1} GMAC per 128-cell tile", net.params(), net.macs(128) as f64 / 1e9);
    assert!((14_000_000..17_000_000).contains(&net.params()), "the paper's model has 15.3 M parameters");
    let check = self_check(&(net.clone() as Arc<dyn Forward>)).unwrap();
    eprintln!("RMS error {:.5} -> {:.5} in {:.0} ms (64-cell tile)", check.rms_before, check.rms_after, check.ms);
    assert!(check.rms_after < check.rms_before * 0.5, "the model should remove most of the noise: {check:?}");
}

#[test]
fn the_joined_inverse_transform_and_aggregation_give_what_the_two_layers_give() {
    let (c, k) = (3, 5);
    let x = tensor(c * k, 6, 4, 8);
    let state = sd(vec![("g.weight", vec![c * k, k, 1, 1], noise(c * k * k, 1)), ("f.weight", vec![c, c * k, 1, 1], noise(c * c * k, 2))]);
    let mut w = Weights { sd: &state, prefix: "", params: 0 };
    let (g, f) = (w.conv("g", [c * k, c * k, 1, 1, c], false).unwrap(), w.conv("f", [c * k, c, 1, 1, 1], false).unwrap());
    let two = conv(&conv(&x, &g).unwrap(), &f).unwrap();
    let one = conv(&x, &compose_grouped(&g, &f).unwrap()).unwrap();
    assert!(close(&one.d, &two.d) < 1e-5);
}

/// Opt-in: does a narrow tile overlap show where tiles meet? A noisy textured mosaic is denoised with a 16-cell and a
/// 48-cell overlap; the two should be about as close to the truth, and close to each other.
#[test]
#[ignore = "needs the published weights: set LC_NLMF_CKPT"]
fn a_narrow_overlap_cleans_as_well_as_a_wide_one() {
    use crate::bayer::Layout;
    use crate::run::{Control, Params, denoise_bayer};
    let Some(path) = std::env::var_os("LC_NLMF_CKPT") else { return };
    let net = Arc::new(Net::from_state_dict(&crate::torch::read_state_dict(std::path::Path::new(&path)).unwrap()).unwrap());
    let (w, h) = (448, 448);
    let (a, b) = (0.004f32, 0.00002f32);
    let gain = [0.5, 1.0, 1.0, 0.7];
    let truth: Vec<f32> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let v = 0.25 + 0.15 * ((x as f32 / 23.0).sin() * (y as f32 / 31.0).cos()) + if (x / 64 + y / 64) % 2 == 0 { 0.1 } else { 0.0 };
            v * gain[(y % 2) * 2 + x % 2]
        })
        .collect();
    let g = noise(w * h, 5);
    let noisy: Vec<f32> = truth.iter().zip(&g).map(|(&v, &n)| v + n * 3f32.sqrt() * (a * v + b).sqrt()).collect();
    let runner = NlmfRunner { net, noise: Some((a, b)) };
    let run = |overlap: usize| {
        let p = Params { tile: 128, overlap, gain: crate::manifest::Gain::None, clip: None, protect_saturated: true, parallel: 1 };
        let t = std::time::Instant::now();
        let out = denoise_bayer(&noisy, w, h, Layout { dx: 0, dy: 0 }, &runner, &p, &Control::default()).unwrap();
        (out, t.elapsed())
    };
    let ((narrow, tn), (wide, tw)) = (run(16), run(48));
    // the camera RGB at each cell's own colour, against the truth there
    let at = |img: &lightcraft_raster::Rgb32f, i: usize| img.data[i][[0, 1, 1, 2][((i / w) % 2) * 2 + (i % w) % 2]];
    let rms = |img: &lightcraft_raster::Rgb32f| ((0..w * h).map(|i| (at(img, i) - truth[i]).powi(2)).sum::<f32>() / (w * h) as f32).sqrt();
    let apart = ((0..w * h).map(|i| (at(&narrow, i) - at(&wide, i)).powi(2)).sum::<f32>() / (w * h) as f32).sqrt();
    eprintln!("overlap 16: rms {:.5} in {tn:?}; overlap 48: rms {:.5} in {tw:?}; apart {apart:.5}", rms(&narrow), rms(&wide));
    assert!(rms(&narrow) < rms(&wide) * 1.1, "a narrow overlap should clean about as well");
    // and where the tiles meet the two must agree as closely as elsewhere: seams would show as a larger difference there
    let seam = |i: usize| {
        let (x, y) = ((i % w) / 2, (i / w) / 2);
        let near = |c: usize| (0..4).any(|k| c.abs_diff(112 * k) <= 8);
        near(x) || near(y)
    };
    let diff = |keep: bool| {
        let d: Vec<f32> = (0..w * h).filter(|&i| seam(i) == keep).map(|i| (at(&narrow, i) - at(&wide, i)).powi(2)).collect();
        (d.iter().sum::<f32>() / d.len().max(1) as f32).sqrt()
    };
    assert!(apart < 0.25 * rms(&wide), "the overlaps should give nearly the same picture ( apart)");
    assert!(diff(true) < 3.0 * diff(false) + 1e-4, "seams: {} near tile edges against {} elsewhere", diff(true), diff(false));
}
