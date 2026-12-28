//! Separable resampling of interleaved float images, for the model's input and the depth grid.

/// The taps of a separable filter, widened to antialias when shrinking.
fn taps(from: usize, to: usize, radius: f64, filter: impl Fn(f64) -> f64) -> Vec<Vec<(usize, f32)>> {
    let scale = from as f64 / to.max(1) as f64;
    let support = scale.max(1.0);
    (0..to)
        .map(|i| {
            let centre = (i as f64 + 0.5) * scale;
            let (lo, hi) = ((centre - radius * support).floor().max(0.0) as usize, ((centre + radius * support).ceil() as usize).min(from));
            let mut row: Vec<(usize, f32)> =
                (lo..hi).map(|j| (j, filter(((j as f64 + 0.5 - centre) / support).abs()) as f32)).filter(|(_, w)| *w != 0.0).collect();
            let total: f32 = row.iter().map(|(_, w)| w).sum();
            if total > 0.0 {
                row.iter_mut().for_each(|(_, w)| *w /= total);
            } else {
                row = vec![((centre as usize).min(from.saturating_sub(1)), 1.0)];
            }
            row
        })
        .collect()
}

/// Resample `src` (`w × h`) to `to_w × to_h`: averaging when shrinking, bilinear when enlarging.
pub(crate) fn resize<const N: usize>(src: &[[f32; N]], w: usize, h: usize, to_w: usize, to_h: usize) -> Vec<[f32; N]> {
    resize_filtered(src, w, h, to_w, to_h, 1.0, |x| (1.0 - x).max(0.0))
}

/// Antialiased bicubic photo preprocessing with the reference cubic coefficient of -0.5.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resize_photo(src: &[[f32; 3]], w: usize, h: usize, to_w: usize, to_h: usize) -> Vec<[f32; 3]> {
    resize_filtered(src, w, h, to_w, to_h, 2.0, |x| {
        if x < 1.0 {
            ((1.5 * x - 2.5) * x) * x + 1.0
        } else if x < 2.0 {
            -0.5 * (x - 1.0) * (x - 2.0).powi(2)
        } else {
            0.0
        }
    })
}

fn resize_filtered<const N: usize>(
    src: &[[f32; N]],
    w: usize,
    h: usize,
    to_w: usize,
    to_h: usize,
    radius: f64,
    filter: impl Fn(f64) -> f64,
) -> Vec<[f32; N]> {
    let (xs, ys) = (taps(w, to_w, radius, &filter), taps(h, to_h, radius, &filter));
    // Resize the shrinking axis first when that saves space in the intermediate image.
    if w.saturating_mul(to_h) < to_w.saturating_mul(h) {
        horizontal(&vertical(src, w, &ys), w, &xs)
    } else {
        vertical(&horizontal(src, w, &xs), to_w, &ys)
    }
}

fn horizontal<const N: usize>(src: &[[f32; N]], w: usize, xs: &[Vec<(usize, f32)>]) -> Vec<[f32; N]> {
    let mut out = vec![[0f32; N]; xs.len() * (src.len() / w)];
    for (row_in, row_out) in src.chunks_exact(w).zip(out.chunks_exact_mut(xs.len())) {
        for (out, x_taps) in row_out.iter_mut().zip(xs) {
            for &(x, weight) in x_taps {
                for (o, c) in out.iter_mut().zip(row_in[x]) {
                    *o += weight * c;
                }
            }
        }
    }
    out
}

fn vertical<const N: usize>(src: &[[f32; N]], w: usize, ys: &[Vec<(usize, f32)>]) -> Vec<[f32; N]> {
    let mut out = vec![[0f32; N]; w * ys.len()];
    for (row_out, y_taps) in out.chunks_exact_mut(w).zip(ys) {
        for &(y, weight) in y_taps {
            for (o, px) in row_out.iter_mut().zip(&src[y * w..(y + 1) * w]) {
                for (oc, c) in o.iter_mut().zip(px) {
                    *oc += weight * c;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_keeps_a_flat_image_flat_and_averages_when_shrinking() {
        let flat = vec![[0.25f32, 0.5, 0.75]; 40 * 30];
        for (w, h) in [(14, 14), (80, 60), (7, 90)] {
            assert!(resize(&flat, 40, 30, w, h).iter().all(|p| (p[0] - 0.25).abs() < 1e-5 && (p[2] - 0.75).abs() < 1e-5), "{w}×{h}");
        }
        // black and white columns shrink to grey, not to either
        let stripes: Vec<[f32; 3]> = (0..64 * 8).map(|i| if (i % 64) % 2 == 0 { [0.0; 3] } else { [1.0; 3] }).collect();
        assert!(resize(&stripes, 64, 8, 8, 8).iter().all(|p| (p[0] - 0.5).abs() < 0.05));
    }
}
