//! Built-in denoise for a raw whose samples are already interleaved linear camera RGB.
//! Keep the original resolution and signed signal. There is no Bayer packing or second demosaic.

use std::sync::atomic::Ordering;

use lightcraft_raster::Rgb32f;
use rayon::prelude::*;

use super::{CLIPPED, MIN_VARIANCE, NoiseProbe, fit_quiet_blocks, noise_block};
use crate::run::{Control, Error, MAX_PIXELS, allocate};

type Pixel = [f32; 3];
type Noise = [(f32, f32); 3];

/// Fit each channel separately. Adjacent pixels of a demosaiced image share samples, so use
/// two-pixel differences where possible. Spread at most 64 × 64 blocks across the frame.
fn estimate(input: &[Pixel], width: usize, height: usize, clip: f32) -> Noise {
    let probe = NoiseProbe::default();
    let step = if width.min(height) >= 2 * (probe.block + 2) { 2 } else { 1 };
    let (w, h) = (width / step, height / step);
    let side = probe.block.min(w.min(h).saturating_sub(2));
    if side < 6 {
        return [(0.0, MIN_VARIANCE); 3];
    }
    let (nx, ny) = ((w - 2) / side, (h - 2) / side);
    std::array::from_fn(|c| {
        let at = |x: usize, y: usize| input[(y * width + x) * step][c];
        let mut blocks = Vec::with_capacity(nx.min(64) * ny.min(64));
        // Prefer the conservative Bayer margin. A bright linear channel can have no
        // blocks below it and still carry noise all the way up to its own clip level.
        for limit in [CLIPPED.min(clip), clip] {
            for j in (0..ny).step_by(ny.div_ceil(64)) {
                for i in (0..nx).step_by(nx.div_ceil(64)) {
                    if let Some(block) = noise_block(&at, 1 + i * side, 1 + j * side, side, limit) {
                        blocks.push(block);
                    }
                }
            }
            if !blocks.is_empty() || limit >= clip {
                break;
            }
        }
        fit_quiet_blocks(blocks, probe.quantile, probe.correction)
    })
}

/// A joint bilateral average. All channels use one weight, so a change in colour alone can
/// stop smoothing across an edge. In a flat region the squared difference divided by the
/// variance of the pair has expectation one per channel. Roll the weight off above that
/// noise floor, with half weight at a summed distance of eight.
fn filtered(input: &[Pixel], width: usize, height: usize, i: usize, noise: Noise, clip: f32) -> Pixel {
    let center = input[i];
    if center.iter().any(|&v| v >= clip) {
        return center;
    }
    let (x, y) = (i % width, i / width);
    let mut delta = [0.0; 3];
    let mut total = 0.0;
    for row in y.saturating_sub(2)..=(y + 2).min(height - 1) {
        for col in x.saturating_sub(2)..=(x + 2).min(width - 1) {
            let other = input[row * width + col];
            if other.iter().any(|&v| v >= clip) {
                continue;
            }
            let mut distance = 0.0;
            for c in 0..3 {
                let (a, b) = noise[c];
                let variance = a * (center[c].max(0.0) + other[c].max(0.0)) + 2.0 * b;
                let d = center[c] - other[c];
                distance += d * d / variance;
            }
            let z = distance / 8.0;
            let spatial = (3 - x.abs_diff(col)) * (3 - y.abs_diff(row));
            let weight = spatial as f32 / (1.0 + z * z * z);
            total += weight;
            for c in 0..3 {
                delta[c] += weight * (other[c] - center[c]);
            }
        }
    }
    // The centre always participates. Accumulating differences leaves a constant plane exact.
    std::array::from_fn(|c| center[c] + delta[c] / total)
}

/// Clean active-area camera RGB, before the default crop, colour transform and highlight recovery.
/// A clipped pixel is neither modified nor used to smooth its neighbours.
pub fn denoise(samples: &[f32], width: usize, height: usize, clip: f32, ctl: &Control<'_>) -> Result<Rgb32f, Error> {
    const BATCH: usize = 65_536;
    let cancelled = || ctl.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let (input, rest) = samples.as_chunks::<3>();
    let pixels = input.len();
    if !rest.is_empty() || pixels == 0 || pixels > MAX_PIXELS || width.checked_mul(height) != Some(pixels) {
        return Err(Error::Input("invalid linear raw dimensions or sample count".into()));
    }
    if cancelled() {
        return Err(Error::Cancelled);
    }
    if !clip.is_finite() || clip <= 0.0 || samples.iter().any(|v| !v.is_finite()) {
        return Err(Error::Input("invalid linear raw samples or white level".into()));
    }
    let noise = estimate(input, width, height, clip);
    let mut data = allocate(pixels, [0.0; 3])?;
    for (batch, out) in data.chunks_mut(BATCH).enumerate() {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        out.par_iter_mut().enumerate().for_each(|(j, p)| {
            *p = filtered(input, width, height, batch * BATCH + j, noise, clip);
        });
        if out.iter().flatten().any(|v| !v.is_finite()) {
            return Err(Error::Runtime("the linear raw filter produced a non-finite value".into()));
        }
        if let Some(report) = ctl.progress {
            report(batch + 1, pixels.div_ceil(BATCH));
        }
    }
    Ok(Rgb32f { width, height, data })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn linear_rgb_reduces_noise_without_crossing_a_colour_edge_or_lifting_black() {
        // Two fields with the same green and channel sum, unequal channel noise and a signed shadow.
        let (w, h) = (157, 111);
        let truth = |x: usize| if x < w / 2 { [-0.01, 0.22, 0.35] } else { [0.35, 0.22, -0.01] };
        let mut state = 17u32;
        let mut sample = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as f32 / 8388608.0 - 1.0
        };
        let input: Vec<Pixel> = (0..w * h).map(|i| std::array::from_fn(|c| truth(i % w)[c] + [0.01, 0.025, 0.04][c] * sample())).collect();
        let out = denoise(input.as_flattened(), w, h, 0.99, &Control::default()).unwrap();
        for c in 0..3 {
            let error = |pixels: &[Pixel]| -> f32 { pixels.iter().enumerate().map(|(i, p)| (p[c] - truth(i % w)[c]).powi(2)).sum() };
            assert!(error(&out.data) < error(&input) / 3.0, "channel {c}");
        }
        for x in [w / 2 - 1, w / 2] {
            let mean = out.data.chunks_exact(w).map(|row| row[x][0]).sum::<f32>() / h as f32;
            assert!((mean - truth(x)[0]).abs() < 0.002, "red at column {x}: {mean}");
        }
    }

    #[test]
    fn linear_rgb_reduces_noise_on_a_bright_unclipped_field() {
        let (w, h) = (97, 73);
        let mut state = 23u32;
        let input: Vec<Pixel> = (0..w * h)
            .map(|_| {
                std::array::from_fn(|_| {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    if state >> 31 == 0 { 0.921875 } else { 0.9375 }
                })
            })
            .collect();
        let out = denoise(input.as_flattened(), w, h, 0.99, &Control::default()).unwrap();
        let mean = (0.921875 + 0.9375) / 2.0;
        for c in 0..3 {
            let error = |pixels: &[Pixel]| pixels.iter().map(|p| (p[c] - mean).powi(2)).sum::<f32>();
            assert!(error(&out.data) < error(&input) / 3.0, "channel {c}");
        }
    }

    #[test]
    fn linear_rgb_preserves_clipped_pixels_and_rejects_bad_buffers() {
        let mut rgb = vec![[0.31, 0.6, 0.22]; 41 * 31];
        rgb[50] = [1.4, -0.02, 0.24];
        rgb[51] = [0.02, 0.99, 0.8];
        let clean = |samples: &[f32], w, h| denoise(samples, w, h, 0.99, &Control::default());
        assert_eq!(clean(rgb.as_flattened(), 41, 31).unwrap().data, rgb);
        assert!(clean(&[], 0, 0).is_err());
        assert!(clean(&[0.0; 4], 1, 1).is_err());
        assert!(clean(&[0.0; 3], usize::MAX, usize::MAX).is_err());
        assert!(clean(&[0.0, 0.0, f32::NAN], 1, 1).is_err());
    }

    #[test]
    fn linear_rgb_cancels_between_progress_updates() {
        let stop = AtomicBool::new(false);
        let report = |done, total| {
            assert!(done < total);
            stop.store(true, Ordering::Relaxed);
        };
        let ctl = Control { cancel: Some(&stop), progress: Some(&report) };
        let input = vec![0.1; 3 * 257 * 257];
        assert!(matches!(denoise(&input, 257, 257, 0.99, &ctl), Err(Error::Cancelled)));
        assert!(stop.load(Ordering::Relaxed));
    }
}
