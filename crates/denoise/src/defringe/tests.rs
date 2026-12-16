use super::*;

fn model(out: [f32; 3]) -> Model {
    Model::new(&crate::onnx::read_bytes(&crate::synthetic::defringe_onnx(out)).unwrap()).unwrap()
}

/// A grey picture with a white block on the left whose right edge has a 2 px purple fringe, the same on every row.
fn fringed(w: usize, h: usize) -> (Vec<[f32; 3]>, Vec<bool>) {
    let px = |x: usize| match x {
        0..100 => [1.0, 1.0, 1.0],
        100..102 => [0.45, 0.08, 0.6],
        _ => [0.18, 0.18, 0.18],
    };
    let rgb: Vec<[f32; 3]> = (0..w * h).map(|i| px(i % w)).collect();
    let clip = vec![false; w * h];
    (rgb, clip)
}

fn chroma(p: [f32; 3]) -> f32 {
    let l = oklab(p);
    (l[1] * l[1] + l[2] * l[2]).sqrt()
}

fn run(m: &Model, rgb: &[[f32; 3]], clip: &[bool], w: usize, h: usize) -> Vec<(u32, [f32; 3])> {
    m.correct(rgb, clip, w, h, &|_, _| {}, &AtomicBool::new(false)).unwrap()
}

#[test]
fn a_network_that_asks_for_nothing_changes_nothing() {
    let (rgb, clip) = fringed(300, 280);
    assert!(run(&model([0.0, 0.0, 0.0]), &rgb, &clip, 300, 280).is_empty());
    assert!(run(&model([5.0, -5.0, -20.0]), &rgb, &clip, 300, 280).is_empty());
}

#[test]
fn a_purple_fringe_is_taken_toward_the_grey_around_it_and_nothing_else_moves() {
    let (w, h) = (300, 280);
    let (rgb, clip) = fringed(w, h);
    // purple is +a −b in OkLab: push the other way, everywhere, at full gate
    let changed = run(&model([-3.0, 3.0, 10.0]), &rgb, &clip, w, h);
    assert!(!changed.is_empty());
    for &(i, p) in &changed {
        let (x, i) = (i as usize % w, i as usize);
        assert!((100..102).contains(&x), "pixel at x = {x} changed");
        assert!(chroma(p) < chroma(rgb[i]) * 0.9, "{:?} → {p:?}", rgb[i]);
        assert!((oklab(p)[0] - oklab(rgb[i])[0]).abs() < 1e-4, "lightness changed");
    }
    // every fringe pixel away from the picture's corners
    assert_eq!(changed.len(), 2 * h);
}

#[test]
fn bands_and_tiles_leave_no_seams() {
    use std::sync::{Mutex, atomic::AtomicUsize};

    struct CountingRunner<'a> {
        model: &'a NetRunner,
        calls: AtomicUsize,
    }

    impl TileRunner for CountingRunner<'_> {
        fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.model.run(input)
        }
    }

    // taller than a band and wider than a tile: every row is the same, so every row's change must be too
    let (w, h) = (300, 2 * BAND + 50);
    let (rgb, clip) = fringed(w, h);
    let m = model([-3.0, 3.0, 10.0]);
    let runner = CountingRunner { model: &m.runner, calls: AtomicUsize::new(0) };
    let progress = Mutex::new(Vec::new());
    let changed =
        Model::correct_with_runner(&runner, &rgb, &clip, w, h, &|done, total| progress.lock().unwrap().push((done, total)), &AtomicBool::new(false))
            .unwrap();
    // Both tile columns see the fringe. A tile shared by two bands still has one invocation.
    let tiles = grid(w).len() * grid(h).len();
    assert_eq!(runner.calls.load(Ordering::Relaxed), tiles);
    let progress = progress.into_inner().unwrap();
    assert_eq!(progress.first(), Some(&(0, tiles)));
    assert_eq!(progress.last(), Some(&(tiles, tiles)));
    assert!(progress.iter().all(|&(done, total)| done <= total && total == tiles));
    assert!(progress.windows(2).all(|p| p[0].0 <= p[1].0));

    let mut rows: Vec<Vec<(usize, [f32; 3])>> = vec![Vec::new(); h];
    for &(i, p) in &changed {
        rows[i as usize / w].push((i as usize % w, p));
    }
    for (y, r) in rows.iter().enumerate() {
        assert_eq!(r.len(), 2, "row {y}");
        for (a, b) in r.iter().zip(&rows[0]) {
            assert_eq!(a.0, b.0);
            assert!(a.1.iter().zip(&b.1).all(|(u, v)| (u - v).abs() < 1e-5), "row {y}: {a:?} against {b:?}");
        }
    }
}

#[test]
fn small_pictures_are_padded() {
    let (rgb, clip) = fringed(150, 40);
    let changed = run(&model([-3.0, 3.0, 10.0]), &rgb, &clip, 150, 40);
    assert_eq!(changed.len(), 2 * 40);
}

#[test]
fn a_correction_stops_at_grey_and_does_not_make_green() {
    // a huge push against the pixel's own colour ends at grey, not past it
    let ab: [f32; 2] = [0.05, -0.05];
    let c = (ab[0] * ab[0] + ab[1] * ab[1]).sqrt();
    let new = compose(ab, c, 1.0, c, [-20.0, 20.0, 20.0]);
    assert!(new[0] >= -1e-6 && new[1] <= 1e-6, "{new:?}");
    // a push across into green on a grey-ish pixel stays under 0.01 of green chroma
    let ab = [0.0, 0.0];
    let new = compose(ab, 0.0, 1.0, 0.2, [-20.0, 5.0, 20.0]);
    let cn = (new[0] * new[0] + new[1] * new[1]).sqrt();
    assert!(cn <= 0.0101, "{new:?}");
    // flat areas are never touched
    assert_eq!(compose([0.03, 0.02], 0.036, 0.0, 0.05, [-5.0, -5.0, 20.0]), [0.03, 0.02]);
}

#[test]
fn oklab_round_trips() {
    // (colours inside Rec.709: the conversion clamps below it, as the model was trained)
    for p in [[0.18, 0.18, 0.18], [0.6, 0.3, 0.4], [0.3, 0.5, 0.25], [1.0, 1.0, 1.0]] {
        let back = lab_to_rgb(oklab(p));
        for (a, b) in p.iter().zip(&back) {
            assert!((a - b).abs() < 1e-4, "{p:?} → {back:?}");
        }
    }
}

/// The square filters before they ran rows in parallel: the largest value, one pixel at a time.
fn max_filter_per_pixel(v: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut rows = vec![0f32; w * h];
    for y in 0..h {
        let line = &v[y * w..(y + 1) * w];
        for x in 0..w {
            rows[y * w + x] = line[x.saturating_sub(r)..(x + r + 1).min(w)].iter().copied().fold(f32::NEG_INFINITY, f32::max);
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = (y.saturating_sub(r)..(y + r + 1).min(h)).map(|yy| rows[yy * w + x]).fold(f32::NEG_INFINITY, f32::max);
        }
    }
    out
}

#[test]
fn square_filters_match_the_per_pixel_filter() {
    let mut seed = 0x2545_f491u32;
    for (w, h) in [(1, 1), (3, 5), (6, 2), (37, 29), (300, 41)] {
        let v: Vec<f32> = (0..w * h)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                // a few exact repeats and both zeros, so ties are covered
                match seed % 7 {
                    0 => 0.0,
                    1 => -0.0,
                    2 => 0.5,
                    _ => seed as f32 / u32::MAX as f32 * 2.0 - 1.0,
                }
            })
            .collect();
        for r in [2, 3] {
            let max = max_filter_per_pixel(&v, w, h, r);
            assert_eq!(
                max_filter(&v, w, h, r).iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                max.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                "max {w}×{h} r {r}"
            );
            // the old lightness minimum: the largest of the negated plane, negated back (zeros compare equal)
            let negated: Vec<f32> = v.iter().map(|x| -x).collect();
            let min: Vec<f32> = max_filter_per_pixel(&negated, w, h, r).iter().map(|x| -x).collect();
            assert_eq!(min_filter(&v, w, h, r), min, "min {w}×{h} r {r}");
        }
    }
}

#[test]
fn the_wrong_shape_of_network_is_refused() {
    let denoiser = crate::onnx::read_bytes(&crate::synthetic::smoothing_onnx()).unwrap();
    assert!(Model::new(&denoiser).is_err());
}

#[test]
fn cancelling_stops_the_run() {
    let (rgb, clip) = fringed(300, 280);
    let r = model([0.0, 0.0, 0.0]).correct(&rgb, &clip, 300, 280, &|_, _| {}, &AtomicBool::new(true));
    assert!(matches!(r, Err(Error::Cancelled)));
}

#[test]
fn the_clip_mask_marks_the_brightest_pixels() {
    let (rgb, _) = fringed(300, 20);
    let t = top(&rgb);
    assert!((t - 1.0).abs() < 1e-6);
    let mask = clip_mask(&rgb, 300, 20, t);
    assert!(mask[10 * 300 + 50] && !mask[10 * 300 + 200] && !mask[10 * 300 + 98]);
}

#[test]
fn cancelling_is_honoured_with_no_tile_to_run() {
    // flat: no tile is run, and the flag is still seen
    let rgb = vec![[0.18f32; 3]; 300 * 280];
    let clip = vec![false; 300 * 280];
    let r = model([0.0, 0.0, 0.0]).correct(&rgb, &clip, 300, 280, &|_, _| {}, &AtomicBool::new(true));
    assert!(matches!(r, Err(Error::Cancelled)));
}

#[test]
fn sizes_that_overflow_are_refused() {
    let r = model([0.0, 0.0, 0.0]).correct(&[], &[], usize::MAX / 2 + 1, 2, &|_, _| {}, &AtomicBool::new(false));
    assert!(matches!(r, Err(Error::Input(_))));
}

#[test]
fn the_clip_mask_matches_a_plain_5_by_5_mean() {
    let (w, h) = (23, 17);
    let rgb: Vec<[f32; 3]> = (0..w * h).map(|i| [((i * 37) % 11) as f32 / 10.0, 0.2, ((i * 13) % 7) as f32 / 6.0]).collect();
    let mask = clip_mask(&rgb, w, h, 0.9);
    for y in 0..h {
        for x in 0..w {
            let (mut s, mut n) = (0f64, 0);
            for yy in y.saturating_sub(2)..(y + 3).min(h) {
                for xx in x.saturating_sub(2)..(x + 3).min(w) {
                    let p = rgb[yy * w + xx];
                    s += f64::from(p[0].max(p[1]).max(p[2]));
                    n += 1;
                }
            }
            assert_eq!(mask[y * w + x], s / n as f64 >= 0.93 * 0.9, "({x}, {y})");
        }
    }
}

#[test]
fn a_change_toward_the_surroundings_stops_at_grey_too() {
    // a red pixel pulled toward a blue-green surround: the step would end past grey
    let a = [0.1f32, 0.0];
    let d = not_past_grey(a, 0.1, [-0.00483 - 0.1, -0.02192]);
    let new = [a[0] + d[0], a[1] + d[1]];
    assert!(new[0] * a[0] + new[1] * a[1] >= -1e-7, "{new:?}");
    // a change that doesn't reach grey is kept as it is
    assert_eq!(not_past_grey(a, 0.1, [-0.05, 0.01]), [-0.05, 0.01]);
}

#[test]
fn a_change_toward_the_surroundings_is_no_more_colourful_than_the_neighbourhood() {
    // a faint orange pixel pulled toward a strongly orange mean from beyond its own 7 × 7 neighbourhood
    let a = [0.02f32, 0.02];
    let n = pulled(a, [0.18, 0.18], 0.05);
    let c = (n[0] * n[0] + n[1] * n[1]).sqrt();
    assert!(c <= 0.05 * 1.2 + 1e-6, "{n:?} has chroma {c}");
    // the direction is kept
    assert!((n[0] - n[1]).abs() < 1e-6, "{n:?}");
    // a pull that stays within the limit is kept as it is
    let n = pulled(a, [0.01, 0.01], 0.05);
    assert!((n[0] - 0.03).abs() < 1e-6 && (n[1] - 0.03).abs() < 1e-6, "{n:?}");
}

/// A runner whose `(Δa, Δb, gate)` output depends on all five input planes, so any indexing or
/// conversion mismatch in `tile_input` shows up in the output pixels (#5215).
struct InputSensitiveRunner;

impl TileRunner for InputSensitiveRunner {
    fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
        const S: usize = TILE / 2;
        let mut out = vec![0f32; 3 * TILE * TILE];
        for y in 0..TILE {
            for x in 0..TILE {
                let (sub, at) = ((y % 2) * 2 + x % 2, (y / 2) * S + x / 2);
                let plane = |c: usize| input[(c * 4 + sub) * S * S + at];
                let (l, a, b, log_y, clip) = (plane(0), plane(1), plane(2), plane(3), plane(4));
                let o = y * TILE + x;
                out[o] = -4.0 * a + 0.1 * l;
                out[TILE * TILE + o] = -4.0 * b + 0.1 * log_y;
                out[2 * TILE * TILE + o] = 6.0 + 2.0 * clip;
            }
        }
        Ok(out)
    }
}

/// The per-tile edge check before OkLab was precomputed once (#5215).
fn per_call_has_edge(rgb: &[[f32; 3]], pw: usize, ph: usize, ty: usize, tx: usize) -> bool {
    let (y0, x0) = (ty.saturating_sub(3), tx.saturating_sub(3));
    let (y1, x1) = ((ty + TILE + 3).min(ph), (tx + TILE + 3).min(pw));
    let (ww, hh) = (x1 - x0, y1 - y0);
    let l: Vec<f32> = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (y, x))).map(|(y, x)| oklab(rgb[y * pw + x])[0]).collect();
    let (hi, lo) = (max_filter(&l, ww, hh, 3), min_filter(&l, ww, hh, 3));
    (ty - y0..ty - y0 + TILE).any(|y| (tx - x0..tx - x0 + TILE).any(|x| hi[y * ww + x] - lo[y * ww + x] >= EDGE))
}

/// The per-tile input packing before OkLab was precomputed once (#5215).
fn per_call_tile_input(rgb: &[[f32; 3]], clip: &[bool], pw: usize, ty: usize, tx: usize) -> Vec<f32> {
    const S: usize = TILE / 2;
    let mut input = vec![0f32; IN_CHANNELS * S * S];
    for y in 0..TILE {
        for x in 0..TILE {
            let i = (ty + y) * pw + tx + x;
            let p = rgb[i];
            let lab = oklab(p);
            let planes = [lab[0], lab[1], lab[2], log_luminance(p), f32::from(u8::from(clip[i]))];
            let (sub, at) = ((y % 2) * 2 + x % 2, (y / 2) * S + x / 2);
            for (c, v) in planes.into_iter().enumerate() {
                input[(c * 4 + sub) * S * S + at] = v;
            }
        }
    }
    input
}

/// Reference defringe path that converts pixels to OkLab on demand in `has_edge`, `tile_input` and `band` (#5215).
fn correct_per_call_oklab(runner: &impl TileRunner, rgb: &[[f32; 3]], clip: &[bool], w: usize, h: usize) -> Vec<(u32, [f32; 3])> {
    let (pw, ph) = (w.max(TILE), h.max(TILE));
    let mut prgb = Vec::with_capacity(pw * ph);
    let mut pclip = Vec::with_capacity(pw * ph);
    for y in 0..ph {
        for x in 0..pw {
            prgb.push(rgb[y.min(h - 1) * w + x.min(w - 1)]);
            pclip.push(x < w && y < h && clip[y * w + x]);
        }
    }
    let tiles: Vec<(usize, usize)> = grid(ph)
        .into_iter()
        .flat_map(|y| grid(pw).into_iter().map(move |x| (y, x)))
        .filter(|&(y, x)| per_call_has_edge(&prgb, pw, ph, y, x))
        .collect();
    let ramp = ramp();
    let mut changed = Vec::new();
    for r0 in (0..h).step_by(BAND) {
        let r1 = (r0 + BAND).min(h);
        let e0 = r0.saturating_sub(HALO);
        let e1 = (r1 + HALO).min(h);
        let rows = e1 - e0;
        let mut acc = vec![[0f32; 3]; rows * w];
        let mut wsum = vec![0f32; rows * w];
        for &(ty, tx) in &tiles {
            if ty + TILE <= e0 || ty >= e1 {
                continue;
            }
            let out = runner.run(&per_call_tile_input(&prgb, &pclip, pw, ty, tx)).unwrap();
            for yy in ty.max(e0)..(ty + TILE).min(e1) {
                let wy = ramp[yy - ty];
                for xx in tx..(tx + TILE).min(w) {
                    let wt = wy * ramp[xx - tx];
                    let o = (yy - ty) * TILE + (xx - tx);
                    let i = (yy - e0) * w + xx;
                    for (c, a) in acc[i].iter_mut().enumerate() {
                        *a += out[c * TILE * TILE + o] * wt;
                    }
                    wsum[i] += wt;
                }
            }
        }
        let raw: Vec<[f32; 3]> = acc.iter().zip(&wsum).map(|(a, &s)| if s > 0.0 { a.map(|v| v / s.max(1e-6)) } else { [0.0, 0.0, -20.0] }).collect();
        let (l0, l1) = (e0.saturating_sub(3), (e1 + 3).min(h));
        let mut band_lab = vec![[f32::NAN; 3]; w * h];
        for i in l0 * w..l1 * w {
            band_lab[i] = oklab(rgb[i]);
        }
        band(&band_lab, w, h, (r0, r1, e0, e1), &raw, &mut changed);
    }
    changed
}

/// Synthetic picture with clipped highlights, purple/blue colour fringes crossing tile overlap and band
/// boundaries, flat grey areas, and negative channels so OkLab clamping is exercised (#5215).
fn synthetic_colour_edges(w: usize, h: usize) -> (Vec<[f32; 3]>, Vec<bool>) {
    let mut rgb = Vec::with_capacity(w * h);
    let mut clip = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let p = if x < 80 || ((220..245).contains(&x) && (750..785).contains(&y)) {
                [1.1, 1.05, 1.0]
            } else if (80..82).contains(&x) || (x == 245 && (748..788).contains(&y)) {
                [0.45, 0.08, 0.6]
            } else if (82..84).contains(&x) && y % 5 == 0 {
                [-0.05, 0.12, 0.55]
            } else {
                [0.18, 0.18, 0.18]
            };
            clip.push(p[0] >= 1.0);
            rgb.push(p);
        }
    }
    (rgb, clip)
}

#[test]
fn precomputed_oklab_matches_per_call_conversion() {
    // Cover both a multi-tile/multi-band size (not a multiple of TILE or BAND) and a padded small size (#5215).
    for (w, h) in [(293, BAND + 37), (157, 53)] {
        let (rgb, clip) = synthetic_colour_edges(w, h);
        let expected = correct_per_call_oklab(&InputSensitiveRunner, &rgb, &clip, w, h);
        let actual = Model::correct_with_runner(&InputSensitiveRunner, &rgb, &clip, w, h, &|_, _| {}, &AtomicBool::new(false)).unwrap();
        assert!(!actual.is_empty(), "{w}×{h}: expected colour edges to trigger corrections");
        assert_eq!(actual.len(), expected.len(), "{w}×{h}: changed pixel count mismatch");
        for (a, e) in actual.iter().zip(&expected) {
            assert_eq!(a.0, e.0, "{w}×{h}: pixel index mismatch");
            assert_eq!(a.1.map(f32::to_bits), e.1.map(f32::to_bits), "{w}×{h} pixel {}: {a:?} vs {e:?}", a.0);
        }
    }
}
