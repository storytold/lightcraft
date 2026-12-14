//! Gaussian-like blur by three successive box filters (running sums, O(1) per pixel per pass).

use crate::resample::Pixel;
use crate::{Image, par_rows};

/// The largest blur sigma (pixels) the box radii are made for. A box wider than any image (the
/// encoders' limit is 65535 px) blurs to the same flat result, and a larger sigma made the box
/// width's square overflow (from about 23 170 px: a panic where overflow is checked, a garbage
/// radius of billions of pixels, i.e. a hung render, where it isn't).
pub const MAX_SIGMA: f32 = 65_536.0;

/// Box radii approximating a Gaussian of `sigma` with 3 passes (Kovesi / Wells). A sigma that is
/// not a number counts as 0 (no blur); one above [`MAX_SIGMA`] (infinity too) as `MAX_SIGMA`.
pub fn box_radii(sigma: f32) -> [usize; 3] {
    let sigma = if sigma.is_nan() { 0.0 } else { sigma.clamp(0.0, MAX_SIGMA) };
    let n = 3.0f32;
    let w_ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
    let mut wl = w_ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    // (the square in i64: it passes i32 from a box 46 341 px wide)
    let m_ideal = (12.0 * sigma * sigma - n * (i64::from(wl) * i64::from(wl)) as f32 - 4.0 * n * wl as f32 - 3.0 * n) / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round() as i32;
    std::array::from_fn(|i| (((if (i as i32) < m { wl } else { wu }) - 1) / 2).max(0) as usize)
}

/// Standard deviation (px) of the blur [`gaussian`] actually makes for `sigma`: its boxes are
/// whole pixels wide, so small radii snap to a few steps (0 below about 0.58 px, then √(2/3) px for one
/// 3-px box per axis, …).
pub fn box_sigma(sigma: f32) -> f32 {
    if sigma.is_nan() || sigma <= 0.3 {
        return 0.0;
    }
    box_radii(sigma).iter().map(|&r| (((2 * r + 1) * (2 * r + 1) - 1) as f32) / 12.0).sum::<f32>().sqrt()
}

/// One horizontal box pass over `row` (clamped edges), using `tmp` as scratch.
#[inline]
fn box_row<T: Pixel>(row: &mut [T], tmp: &mut Vec<T>, r: usize) {
    let w = row.len();
    if r == 0 || w == 0 {
        return;
    }
    tmp.clear();
    tmp.extend_from_slice(row);
    let s = &tmp[..];
    let last = w - 1;
    let inv = 1.0 / (2 * r + 1) as f32;
    let mut acc = T::zero();
    // the window [-r, r] with clamped edges: r copies of the first pixel, the pixels 0..=min(r, last), then the
    // last pixel for each offset past it (O(w), not O(r), however large the radius)
    acc = acc.madd(s[0], r as f32);
    for v in &s[..=r.min(last)] {
        acc = acc.madd(*v, 1.0);
    }
    // only when the window reaches past the last pixel: a NaN there must not poison a row it isn't in
    if r > last {
        acc = acc.madd(s[last], (r - last) as f32);
    }
    for x in 0..w {
        row[x] = T::zero().madd(acc, inv);
        acc = acc.madd(s[(x + r + 1).min(last)], 1.0).madd(s[x.saturating_sub(r)], -1.0);
    }
}

/// Rows per running-sum band in the vertical pass. Re-priming every `BAND` rows bounds running-sum
/// drift and keeps finite results bit-identical to the reference band-primed pass.
pub const BAND: usize = 32;

/// Re-prime one column's accumulator for row `y` in the exact clamped `[-r, r]` order.
#[inline]
fn prime_pixel<T: Pixel>(src: &Image<T>, x: usize, y: usize, r: usize) -> T {
    let w = src.width;
    let last = src.height - 1;
    let mut acc = T::zero();
    let below = r.saturating_sub(y);
    if below > 0 {
        let v = src.data[x];
        for _ in 0..below {
            acc = acc.madd(v, 1.0);
        }
    }
    let lo = y.saturating_sub(r);
    let hi = y.saturating_add(r).min(last);
    for yy in lo..=hi {
        acc = acc.madd(src.data[yy * w + x], 1.0);
    }
    let above = y.saturating_add(r).saturating_sub(last);
    if above > 0 {
        let v = src.data[last * w + x];
        for _ in 0..above {
            acc = acc.madd(v, 1.0);
        }
    }
    acc
}

/// One vertical box pass `src → dst` (clamped edges): a running sum per column, vectorized across
/// the row, parallel over horizontal bands. Cache-friendly — no transposes.
fn box_v<T: Pixel>(src: &Image<T>, dst: &mut Image<T>, r: usize) {
    let (w, h) = (src.width, src.height);
    if w == 0 || h == 0 {
        return;
    }
    if r == 0 {
        let n = dst.data.len().min(src.data.len());
        dst.data[..n].copy_from_slice(&src.data[..n]);
        return;
    }
    let win = r.saturating_mul(2).saturating_add(1);
    let inv = 1.0 / win as f32;
    let last = h - 1;
    let row = |y: usize| &src.data[y * w..(y + 1) * w];
    par_rows(&mut dst.data, w * BAND, |b, out| {
        let y0 = b * BAND;
        let mut acc = vec![T::zero(); w];
        // Prime with [y0 - r, y0 + r] clamped to the image in exact base order:
        // keep edge pixels in registers instead of re-reading row 0 / row `last`,
        // without changing addition order or using multiplication.
        let below = r.saturating_sub(y0);
        if below > 0 {
            for (a, &v) in acc.iter_mut().zip(row(0)) {
                for _ in 0..below {
                    *a = a.madd(v, 1.0);
                }
            }
        }
        let lo = y0.saturating_sub(r);
        let hi = y0.saturating_add(r).min(last);
        for yy in lo..=hi {
            for (a, &v) in acc.iter_mut().zip(row(yy)) {
                *a = a.madd(v, 1.0);
            }
        }
        let above = y0.saturating_add(r).saturating_sub(last);
        if above > 0 {
            for (a, &v) in acc.iter_mut().zip(row(last)) {
                for _ in 0..above {
                    *a = a.madd(v, 1.0);
                }
            }
        }
        let rows = out.len() / w;
        if rows == 0 {
            return;
        }
        let last_k = rows - 1;
        for (k, o) in out[..last_k * w].chunks_mut(w).enumerate() {
            let y = y0 + k;
            let add = row(y.saturating_add(r).saturating_add(1).min(last));
            let sub = row(y.saturating_sub(r));
            for (((d, a), &p), &m) in o.iter_mut().zip(&mut acc).zip(add).zip(sub) {
                *d = T::zero().madd(*a, inv);
                *a = a.madd(p, 1.0).madd(m, -1.0);
            }
        }
        // Final row of the band: write output without a dead accumulator slide.
        for (d, &a) in out[last_k * w..rows * w].iter_mut().zip(&acc) {
            *d = T::zero().madd(a, inv);
        }
        // Any non-finite sample entering a column's running sum keeps `acc[x]` non-finite through
        // the end of the band because subtraction cannot clear NaN/Inf. Check once per band and
        // replay only the affected columns, re-priming whenever a non-finite sample leaves.
        if last_k > 0 && acc.iter().any(|a| !a.is_finite()) {
            for (x, &final_acc) in acc.iter().enumerate() {
                if !final_acc.is_finite() {
                    let mut a = prime_pixel(src, x, y0, r);
                    for k in 0..last_k {
                        let y = y0 + k;
                        out[k * w + x] = T::zero().madd(a, inv);
                        let add = src.data[y.saturating_add(r).saturating_add(1).min(last) * w + x];
                        let sub = src.data[y.saturating_sub(r) * w + x];
                        if !sub.is_finite() {
                            a = prime_pixel(src, x, y + 1, r);
                        } else {
                            a = a.madd(add, 1.0).madd(sub, -1.0);
                        }
                    }
                    out[last_k * w + x] = T::zero().madd(a, inv);
                }
            }
        }
    });
}

/// The box radii of [`gaussian`] on a `w × h` image (the GPU renderer's twin uses them too), or
/// `None` when the blur leaves the image as it is: `sigma` at most 0.3 or not a number, or an
/// empty image. A sigma wider than twice the image's long side counts as that: a crop a hair
/// wide shown to fit asked the tone and dehaze stages for sigmas of millions of pixels (infinite
/// for a crop of no size), which blur no flatter than that but cost boxes that wide on every row.
pub fn radii_for(sigma: f32, w: usize, h: usize) -> Option<[usize; 3]> {
    if sigma.is_nan() || sigma <= 0.3 || w == 0 || h == 0 {
        return None;
    }
    let cap = (w.max(h) as f32 * 2.0).max(1.0);
    Some(box_radii(sigma.min(cap)))
}

/// Blur with Gaussian `sigma` (pixels). `sigma <= 0.3` returns a copy.
pub fn gaussian<T: Pixel>(img: &Image<T>, sigma: f32) -> Image<T> {
    let Some(radii) = radii_for(sigma, img.width, img.height) else {
        return img.clone();
    };
    let mut a = img.clone();
    par_rows(&mut a.data, img.width, |_, row| {
        let mut tmp = Vec::with_capacity(row.len());
        for r in radii {
            box_row(row, &mut tmp, r);
        }
    });
    let mut b = Image::<T>::new(img.width, img.height);
    for r in radii {
        if r == 0 {
            continue;
        }
        box_v(&a, &mut b, r);
        std::mem::swap(&mut a, &mut b);
    }
    a
}

/// Largest sigma [`gauss_taps`] makes taps for (larger ones are clamped to it). The GPU blur reads
/// the same taps, so it is the limit of both paths.
pub const GAUSS_SIGMA_MAX: f32 = 64.0;

/// Normalized Gaussian taps `[w(-r) .. w(r)]` for `sigma`, `r = ceil(3 sigma)`.
///
/// An exact kernel, unlike the three-box approximation of [`gaussian`], which cannot represent
/// a sigma under about 0.8 px (its boxes collapse to the identity): sharpening needs those.
pub fn gauss_taps(sigma: f32) -> Vec<f32> {
    let sigma = if sigma.is_nan() { 0.05 } else { sigma.clamp(0.05, GAUSS_SIGMA_MAX) };
    let r = (3.0 * sigma).ceil() as i32;
    let k = -0.5 / (sigma * sigma);
    let mut t: Vec<f32> = (-r..=r).map(|i| ((i * i) as f32 * k).exp()).collect();
    let sum: f32 = t.iter().sum();
    t.iter_mut().for_each(|v| *v /= sum);
    t
}

/// Separable blur with odd-length symmetric `taps` (clamped edges), see [`gauss_taps`].
pub fn gaussian_taps<T: Pixel>(img: &Image<T>, taps: &[f32]) -> Image<T> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || taps.len() < 3 {
        return img.clone();
    }
    let r = (taps.len() / 2) as isize;
    let mut a = Image::<T>::new(w, h);
    par_rows(&mut a.data, w, |y, row| {
        let src = &img.data[y * w..(y + 1) * w];
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = T::zero();
            for (k, t) in taps.iter().enumerate() {
                let xi = (x as isize + k as isize - r).clamp(0, w as isize - 1) as usize;
                acc = acc.madd(src[xi], *t);
            }
            *o = acc;
        }
    });
    let mut b = Image::<T>::new(w, h);
    par_rows(&mut b.data, w, |y, row| {
        for (k, t) in taps.iter().enumerate() {
            let yi = (y as isize + k as isize - r).clamp(0, h as isize - 1) as usize;
            for (o, v) in row.iter_mut().zip(&a.data[yi * w..(yi + 1) * w]) {
                *o = o.madd(*v, *t);
            }
        }
    });
    b
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_non_finite_last_pixel_stays_out_of_windows_that_do_not_reach_it() {
        let mut row = [1.0f32; 8];
        row[7] = f32::NAN;
        box_row(&mut row, &mut Vec::new(), 2);
        assert!(row[..5].iter().all(|v| v.is_finite()), "{row:?}");
    }

    #[test]
    fn fir_gaussian_has_bounded_finite_taps_for_hostile_sigmas() {
        for sigma in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, f32::MAX, -5.0, 0.0, 0.1, 4.0] {
            let taps = super::gauss_taps(sigma);
            assert!(taps.len() <= 385 && taps.len() % 2 == 1);
            assert!(taps.iter().all(|v| v.is_finite() && *v >= 0.0));
            assert!((taps.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        }
    }

    /// The box radii of the formula as it was, for the check below.
    fn box_radii_before(sigma: f32) -> [usize; 3] {
        let n = 3.0f32;
        let w_ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
        let mut wl = w_ideal.floor() as i32;
        if wl % 2 == 0 {
            wl -= 1;
        }
        let wu = wl + 2;
        let m_ideal = (12.0 * sigma * sigma - n * (wl * wl) as f32 - 4.0 * n * wl as f32 - 3.0 * n) / (-4.0 * wl as f32 - 4.0);
        let m = m_ideal.round() as i32;
        std::array::from_fn(|i| (((if (i as i32) < m { wl } else { wu }) - 1) / 2).max(0) as usize)
    }

    /// A blur sigma from a degenerate edit or a deep zoom (found by a UI campaign: a render
    /// worker's blur with a huge sigma) squared the box width past i32, which panics in a debug
    /// build and gave a radius of billions of pixels in a release one. Huge, infinite and NaN
    /// sigmas give bounded radii, and a blur with them is quick and stays finite; every sigma that
    /// worked before keeps exactly its radii.
    #[test]
    fn huge_and_non_finite_sigmas_give_bounded_radii() {
        for sigma in [26_800.0, 46_341.0, 1e5, 1e9, f32::MAX, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, -5.0] {
            let r = box_radii(sigma);
            assert!(r.iter().all(|&r| r <= MAX_SIGMA as usize * 2), "{sigma}: {r:?}");
        }
        assert_eq!(box_radii(f32::NAN), [0, 0, 0]);
        assert_eq!(box_radii(f32::NEG_INFINITY), [0, 0, 0]);
        assert_eq!(box_radii(1e9), box_radii(MAX_SIGMA));
        assert_eq!(box_radii(f32::INFINITY), box_radii(MAX_SIGMA));
        // on an image, the blur is at most twice its long side; NaN and tiny sigmas don't blur
        assert_eq!(radii_for(3.1e7, 1400, 900), Some(box_radii(2800.0)));
        assert_eq!(radii_for(f32::INFINITY, 1400, 900), Some(box_radii(2800.0)));
        assert_eq!(radii_for(40.0, 1400, 900), Some(box_radii(40.0)), "an ordinary sigma is as asked");
        assert_eq!(radii_for(f32::NAN, 1400, 900), None);
        assert_eq!(radii_for(0.2, 1400, 900), None);
        assert_eq!(radii_for(5.0, 0, 900), None);
        let p = crate::Plane { width: 4, height: 3, data: (0..12).map(|i| i as f32).collect() };
        let t = std::time::Instant::now();
        for sigma in [1e9, f32::INFINITY, f32::NAN] {
            let b = gaussian(&p, sigma);
            assert!(b.data.iter().all(|v| v.is_finite()), "{sigma}");
        }
        assert!(t.elapsed().as_secs_f64() < 30.0, "a huge sigma's blur is bounded");
        let mut s = 0.0f32;
        while s < 23_000.0 {
            assert_eq!(box_radii(s), box_radii_before(s), "sigma {s}");
            s = s * 1.013 + 0.07;
        }
    }

    use super::*;

    #[test]
    fn preserves_constant_and_mass() {
        let img = Image::<f32>::filled(50, 30, 0.7);
        let b = gaussian(&img, 4.0);
        assert!(b.data.iter().all(|v| (v - 0.7).abs() < 1e-5));
        let mut imp = Image::<f32>::new(101, 101);
        imp.set(50, 50, 1.0);
        let b = gaussian(&imp, 5.0);
        let sum: f32 = b.data.iter().sum();
        assert!((sum - 1.0).abs() < 1e-3, "{sum}");
        // peak moved to the centre and symmetric
        assert!((b.get(45, 50) - b.get(55, 50)).abs() < 1e-6);
        assert!((b.get(50, 45) - b.get(50, 55)).abs() < 1e-6);
    }

    #[test]
    fn box_sigma_is_the_blur_made() {
        assert_eq!(box_sigma(0.3), 0.0);
        assert_eq!(box_sigma(0.5), 0.0, "no box wider than 1 px");
        assert!((box_sigma(1.0) - (2.0f32 / 3.0).sqrt()).abs() < 1e-6);
        for sigma in [1.0f32, 2.5, 8.0] {
            let mut imp = Image::<f32>::new(201, 1);
            imp.set(100, 0, 1.0);
            let b = gaussian(&imp, sigma);
            let var: f32 = b.data.iter().enumerate().map(|(i, v)| v * ((i as f32 - 100.0).powi(2))).sum();
            assert!((var.sqrt() - box_sigma(sigma)).abs() < 1e-3, "{sigma}: {} vs {}", var.sqrt(), box_sigma(sigma));
        }
    }

    #[test]
    fn variance_close_to_sigma_squared() {
        let mut imp = Image::<f32>::new(201, 1);
        imp.set(100, 0, 1.0);
        let sigma = 8.0;
        let b = gaussian(&imp, sigma);
        let var: f32 = b.data.iter().enumerate().map(|(i, v)| v * ((i as f32 - 100.0).powi(2))).sum();
        assert!((var.sqrt() - sigma).abs() / sigma < 0.1, "{}", var.sqrt());
    }

    #[test]
    fn box_row_matches_the_clamped_window_sum_for_radii_past_the_row() {
        for (w, r) in [(1usize, 1usize), (5, 1), (5, 4), (5, 5), (5, 9), (7, 3)] {
            let mut row: Vec<f32> = (0..w).map(|i| (i * i + 1) as f32).collect();
            let want: Vec<f32> = (0..w as isize)
                .map(|x| (-(r as isize)..=r as isize).map(|j| row[(x + j).clamp(0, w as isize - 1) as usize]).sum::<f32>() / (2 * r + 1) as f32)
                .collect();
            box_row(&mut row, &mut Vec::new(), r);
            for (a, b) in row.iter().zip(&want) {
                assert!((a - b).abs() < 1e-3, "w {w} r {r}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn box_v_matches_reference_across_radii_and_heights() {
        fn noise(w: usize, h: usize, seed: u64, denom: u64) -> Image<f32> {
            Image::from_fn(w, h, |x, y| {
                let mut z = seed.wrapping_add((y * w + x) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z ^= z >> 31;
                (z % denom) as f32 / denom as f32
            })
        }
        fn ref_box_v_exact(src: &Image<f32>, r: usize) -> Image<f32> {
            if r == 0 {
                return src.clone();
            }
            let inv = 1.0 / (2 * r + 1) as f32;
            let last = src.height as isize - 1;
            let ri = r as isize;
            Image::from_fn(src.width, src.height, |x, y| {
                let mut sum = 0.0f32;
                for j in -ri..=ri {
                    let yy = (y as isize + j).clamp(0, last) as usize;
                    sum += src.get(x, yy);
                }
                sum * inv
            })
        }
        fn ref_box_v_f64(src: &Image<f32>, r: usize) -> Image<f32> {
            if r == 0 {
                return src.clone();
            }
            let last = src.height as isize - 1;
            let ri = r as isize;
            let div = (2 * r + 1) as f64;
            Image::from_fn(src.width, src.height, |x, y| {
                let mut sum = 0.0f64;
                for j in -ri..=ri {
                    let yy = (y as isize + j).clamp(0, last) as usize;
                    sum += f64::from(src.get(x, yy));
                }
                (sum / div) as f32
            })
        }

        let w = 13;
        for h in [1usize, 31, 33, 257, 503] {
            // Dyadic fractions (k / 256) sum without rounding error in f32 up to 2^16 terms,
            // so `box_v` must match the direct window sum bit-for-bit across every band boundary.
            let exact_src = noise(w, h, h as u64 + 1, 256);
            // General non-dyadic floats test running-sum drift over taller bands.
            let float_src = noise(w, h, h as u64 + 99, 10_000);
            for r in [0usize, 1, 5, 40, 119] {
                let mut got = Image::<f32>::new(w, h);
                box_v(&exact_src, &mut got, r);
                let want = ref_box_v_exact(&exact_src, r);
                for (i, (a, b)) in got.data.iter().zip(&want.data).enumerate() {
                    assert_eq!(a.to_bits(), b.to_bits(), "exact h={h} r={r} idx={i}: {a} vs {b}");
                }

                let mut got_f = Image::<f32>::new(w, h);
                box_v(&float_src, &mut got_f, r);
                let want_f = ref_box_v_f64(&float_src, r);
                for (i, (a, b)) in got_f.data.iter().zip(&want_f.data).enumerate() {
                    assert!((a - b).abs() < 1e-5, "float h={h} r={r} idx={i}: {a} vs {b}");
                }
            }
        }
    }

    /// Reference copy of `upstream/main`'s vertical box pass (re-primed every 32 rows).
    fn box_v_base<T: Pixel>(src: &Image<T>, dst: &mut Image<T>, r: usize) {
        let (w, h) = (src.width, src.height);
        if w == 0 || h == 0 {
            return;
        }
        let inv = 1.0 / (2 * r + 1) as f32;
        let last = h - 1;
        let row = |y: usize| &src.data[y * w..(y + 1) * w];
        const BASE_BAND: usize = 32;
        par_rows(&mut dst.data, w * BASE_BAND, |b, out| {
            let y0 = b * BASE_BAND;
            let mut acc = vec![T::zero(); w];
            for j in -(r as isize)..=r as isize {
                let yy = (y0 as isize + j).clamp(0, last as isize) as usize;
                for (a, v) in acc.iter_mut().zip(row(yy)) {
                    *a = a.madd(*v, 1.0);
                }
            }
            for (k, o) in out.chunks_mut(w).enumerate() {
                let y = y0 + k;
                for (d, a) in o.iter_mut().zip(&acc) {
                    *d = T::zero().madd(*a, inv);
                }
                let (add, sub) = (row((y + r + 1).min(last)), row(y.saturating_sub(r)));
                for ((a, p), m) in acc.iter_mut().zip(add).zip(sub) {
                    *a = a.madd(*p, 1.0).madd(*m, -1.0);
                }
            }
        });
    }

    #[test]
    fn box_v_is_bit_identical_to_base_on_general_f32() {
        // Explicit non-dyadic edge-clamping case from review: 1×1 `0.1f32` with `r = 4`.
        let one = Image::<f32>::filled(1, 1, 0.1f32);
        let mut got_one = Image::<f32>::new(1, 1);
        let mut base_one = Image::<f32>::new(1, 1);
        box_v(&one, &mut got_one, 4);
        box_v_base(&one, &mut base_one, 4);
        assert_eq!(got_one.data[0].to_bits(), 0x3dccccce);
        assert_eq!(got_one.data[0].to_bits(), base_one.data[0].to_bits());

        fn lcg_plane(w: usize, h: usize, mut state: u64) -> Image<f32> {
            let data = (0..w * h)
                .map(|_| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    ((state >> 40) as f32) / 10_000.0 - 0.37
                })
                .collect();
            Image { width: w, height: h, data }
        }

        // Cover single-pixel, sub-band, multi-band, and tall sizes, including radii where a scaled
        // band would exceed 32 rows.
        for (w, h) in [(1usize, 1usize), (5, 31), (7, 33), (13, 200), (300, 257), (520, 540)] {
            let src = lcg_plane(w, h, (w as u64) * 997 + (h as u64) * 31 + 1);
            for r in [1usize, 4, 15, 20, 40, 119] {
                let mut got = Image::<f32>::new(w, h);
                let mut base = Image::<f32>::new(w, h);
                box_v(&src, &mut got, r);
                box_v_base(&src, &mut base, r);
                for (i, (a, b)) in got.data.iter().zip(&base.data).enumerate() {
                    assert_eq!(a.to_bits(), b.to_bits(), "f32 {w}x{h} r={r} idx={i}: {a} ({:#010x}) vs {b} ({:#010x})", a.to_bits(), b.to_bits());
                }
            }
        }

        // Also check 3-channel RGB pixels across multiple bands and radii > 32.
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_f32 = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 40) as f32) / 10_000.0
        };
        for (w, h) in [(300usize, 200usize), (17, 540)] {
            let data = (0..w * h).map(|_| [next_f32(), next_f32(), next_f32()]).collect();
            let src = Image::<[f32; 3]> { width: w, height: h, data };
            for r in [20usize, 40] {
                let mut got = Image::<[f32; 3]>::new(w, h);
                let mut base = Image::<[f32; 3]>::new(w, h);
                box_v(&src, &mut got, r);
                box_v_base(&src, &mut base, r);
                for (i, (a, b)) in got.data.iter().zip(&base.data).enumerate() {
                    for c in 0..3 {
                        assert_eq!(a[c].to_bits(), b[c].to_bits(), "rgb {w}x{h} r={r} idx={i} ch={c}");
                    }
                }
            }
        }
    }

    #[test]
    fn box_v_non_finite_edge_stays_out_of_windows_that_do_not_reach_it() {
        let mut bot = Image::<f32>::filled(5, 80, 1.0);
        for x in 0..5 {
            bot.set(x, 79, f32::NAN);
        }
        let mut dst = Image::<f32>::new(5, 80);
        box_v(&bot, &mut dst, 5);
        for y in 0..74 {
            assert!(dst.row(y).iter().all(|v| v.is_finite()), "bot row {y}: {:?}", dst.row(y));
        }
        for y in 74..80 {
            assert!(dst.row(y).iter().all(|v| v.is_nan()), "bot row {y}: {:?}", dst.row(y));
        }

        let mut top = Image::<f32>::filled(5, 80, 1.0);
        for x in 0..5 {
            top.set(x, 0, f32::NAN);
        }
        box_v(&top, &mut dst, 5);
        for y in 0..=5 {
            assert!(dst.row(y).iter().all(|v| v.is_nan()), "top row {y}: {:?}", dst.row(y));
        }
        for y in 6..80 {
            assert!(dst.row(y).iter().all(|v| v.is_finite() && *v == 1.0), "top row {y}: {:?}", dst.row(y));
        }

        // Thread 1 case: 1×200, row 0 NaN, rest 1.0, r = 20.
        // Rows 0..=20 contain row 0 in their window -> NaN.
        // Rows 21..200 no longer contain row 0 -> finite and equal to the reference (1.0).
        // `box_v_base` itself leaves rows 21..32 NaN because it only re-primes every 32 rows;
        // on all rows where `box_v_base` is finite (32..200), output matches its bits exactly.
        let mut tall = Image::<f32>::filled(1, 200, 1.0);
        tall.set(0, 0, f32::NAN);
        let mut got = Image::<f32>::new(1, 200);
        let mut base = Image::<f32>::new(1, 200);
        box_v(&tall, &mut got, 20);
        box_v_base(&tall, &mut base, 20);
        let expected_finite = (41.0f32 * (1.0f32 / 41.0f32)).to_bits();
        for y in 0..=20 {
            assert!(got.get(0, y).is_nan(), "tall r=20 row {y} should be NaN");
        }
        for y in 21..200 {
            let v = got.get(0, y);
            assert!(v.is_finite(), "tall r=20 row {y} should be finite, got {v}");
            assert_eq!(v.to_bits(), expected_finite, "tall r=20 row {y}");
            if base.get(0, y).is_finite() {
                assert_eq!(v.to_bits(), base.get(0, y).to_bits(), "tall r=20 row {y} vs base");
            }
        }
        assert!((21..32).all(|y| base.get(0, y).is_nan()), "base leaves 21..32 NaN until next 32-row band");
        assert!((32..200).all(|y| base.get(0, y).is_finite()), "base is finite from row 32 onward");
    }

    #[test]
    fn box_v_non_finite_recovery_matches_base_order_for_non_dyadic_inf_and_interior() {
        let mut got = Image::<f32>::new(1, 200);
        let mut base = Image::<f32>::new(1, 200);

        // Non-dyadic fill with NaN at row 0 (r = 20): recovery uses base addition order.
        let mut tall_nd = Image::<f32>::filled(1, 200, 0.1f32);
        tall_nd.set(0, 0, f32::NAN);
        box_v(&tall_nd, &mut got, 20);
        box_v_base(&tall_nd, &mut base, 20);
        let mut sum41 = 0.0f32;
        for _ in 0..41 {
            sum41 += 0.1f32;
        }
        let expected_row21 = (sum41 * (1.0f32 / 41.0f32)).to_bits();
        assert_eq!(got.get(0, 21).to_bits(), expected_row21, "recovered row 21 matches base prime order");
        for y in 21..200 {
            assert!(got.get(0, y).is_finite(), "non-dyadic row {y} should be finite");
            if base.get(0, y).is_finite() {
                assert_eq!(got.get(0, y).to_bits(), base.get(0, y).to_bits(), "non-dyadic row {y} vs base");
            }
        }

        // Larger radius (r = 40, crossing band boundary 32) and ±Inf leaving the window.
        let mut tall = Image::<f32>::filled(1, 200, 1.0);
        tall.set(0, 0, f32::NAN);
        box_v(&tall, &mut got, 40);
        box_v_base(&tall, &mut base, 40);
        assert!((0..=40).all(|y| got.get(0, y).is_nan()), "tall r=40 rows 0..=40");
        assert!((41..200).all(|y| got.get(0, y).is_finite()), "tall r=40 rows 41..200");
        assert!((41..200).filter(|&y| base.get(0, y).is_finite()).all(|y| got.get(0, y).to_bits() == base.get(0, y).to_bits()));

        let expected_finite = (41.0f32 * (1.0f32 / 41.0f32)).to_bits();
        let mut infs = Image::<f32>::filled(1, 200, 1.0);
        infs.set(0, 0, f32::INFINITY);
        infs.set(0, 5, f32::NEG_INFINITY);
        box_v(&infs, &mut got, 20);
        assert!((0..=25).all(|y| !got.get(0, y).is_finite()), "infs rows 0..=25");
        assert!((26..200).all(|y| got.get(0, y).to_bits() == expected_finite), "infs rows 26..200");

        // Interior NaN in one column must not affect other columns or rows outside its window.
        let mut mid = Image::<f32>::filled(3, 200, 1.0);
        mid.set(1, 40, f32::NAN);
        let mut got3 = Image::<f32>::new(3, 200);
        box_v(&mid, &mut got3, 20);
        for y in 0..200 {
            assert_eq!(got3.get(0, y).to_bits(), expected_finite, "col 0 row {y}");
            assert_eq!(got3.get(2, y).to_bits(), expected_finite, "col 2 row {y}");
            if (20..=60).contains(&y) {
                assert!(got3.get(1, y).is_nan(), "col 1 row {y} should be NaN");
            } else {
                assert_eq!(got3.get(1, y).to_bits(), expected_finite, "col 1 row {y} should be finite");
            }
        }
    }
}
