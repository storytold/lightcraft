//! Separable resampling of interleaved float images, for the model's input and the depth grid.

/// The taps of a triangle (antialiased bilinear) resampling of `from` samples to `to`.
fn taps(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = from as f64 / to.max(1) as f64;
    let support = scale.max(1.0);
    (0..to)
        .map(|i| {
            let centre = (i as f64 + 0.5) * scale;
            let (lo, hi) = ((centre - support).floor().max(0.0) as usize, ((centre + support).ceil() as usize).min(from));
            let mut row: Vec<(usize, f32)> =
                (lo..hi).map(|j| (j, (1.0 - ((j as f64 + 0.5 - centre) / support).abs()).max(0.0) as f32)).filter(|(_, w)| *w > 0.0).collect();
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
    let (xs, ys) = (taps(w, to_w), taps(h, to_h));
    // rows first, then columns
    let mut wide = vec![[0f32; N]; to_w * h];
    for (row_in, row_out) in src.chunks(w.max(1)).zip(wide.chunks_mut(to_w.max(1))) {
        for (out, x_taps) in row_out.iter_mut().zip(&xs) {
            for (x, weight) in x_taps {
                if let Some(px) = row_in.get(*x) {
                    for (o, c) in out.iter_mut().zip(px) {
                        *o += weight * c;
                    }
                }
            }
        }
    }
    let mut out = vec![[0f32; N]; to_w * to_h];
    for (row_out, y_taps) in out.chunks_mut(to_w.max(1)).zip(&ys) {
        for (y, weight) in y_taps {
            if let Some(row_in) = wide.get(y * to_w..(y + 1) * to_w) {
                for (o, px) in row_out.iter_mut().zip(row_in) {
                    for (oc, c) in o.iter_mut().zip(px) {
                        *oc += weight * c;
                    }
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
