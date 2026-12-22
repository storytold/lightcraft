//! Camera-linear RGB correction for Sony lossless M/S: the camera has already demosaiced and white-balanced it.
use super::SonyCa;
use crate::{Normalized, Rect, Rgb32f};
use rayon::prelude::*;

impl SonyCa {
    /// M/S has already been demosaiced and white-balanced by the camera. Warp its decoded camera
    /// channels before any color matrix, look or highlight reconstruction, never working-space RGB.
    pub(super) fn warp_linear(&self, n: &mut Normalized, mask: Option<&mut [u8]>, clip: f32) {
        let mut out = n.data.clone();
        let neutral = self.curves.map(|c| c[..self.knots].iter().all(|&v| v == 0));
        let row = |y, row: &mut [f32], mut mask: Option<&mut [u8]>| {
            for (x, pixel) in row.chunks_exact_mut(3).enumerate() {
                for ch in [0, 2] {
                    if neutral[ch / 2] {
                        continue;
                    }
                    let (sx, sy) = self.source(x, y, ch / 2);
                    let (value, clipped) = sample(n, sx, sy, ch, clip);
                    pixel[ch] = value;
                    if let Some(mask) = &mut mask {
                        mask[3 * x + ch] = u8::from(clipped);
                    }
                }
            }
        };
        let stride = self.width * 3;
        if let Some(mask) = mask {
            out.par_chunks_mut(stride).zip(mask.par_chunks_mut(stride)).enumerate().for_each(|(y, (pixels, flags))| row(y, pixels, Some(flags)));
        } else {
            out.par_chunks_mut(stride).enumerate().for_each(|(y, pixels)| row(y, pixels, None));
        }
        n.data = out;
    }

    /// Crop/bin corrected camera RGB and OR the clipping support of every contributing sample.
    /// This preserves clipping observable in the M/S data; capture-time resampling has already
    /// discarded the original Bayer clipping information, which cannot be recovered here.
    pub(super) fn finish_linear(&self, n: &Normalized, mask: &[u8], bin: Option<usize>) -> (Rgb32f, Vec<u8>) {
        let Rect { x, y, width, height } = self.crop;
        let k = bin.unwrap_or(1);
        let (w, h) = (width / k, height / k);
        let mut out = Rgb32f::new(w, h);
        let mut bits = vec![0; w * h];
        out.data.par_chunks_mut(w).zip(bits.par_chunks_mut(w)).enumerate().for_each(|(by, (row, flags))| {
            for (bx, (pixel, flag)) in row.iter_mut().zip(flags).enumerate() {
                for dy in 0..k {
                    for dx in 0..k {
                        let i = ((y + by * k + dy) * n.width + x + bx * k + dx) * 3;
                        for ch in 0..3 {
                            pixel[ch] += n.data[i + ch];
                            *flag |= mask[i + ch] << ch;
                        }
                    }
                }
                for value in pixel {
                    *value /= (k * k) as f32;
                }
            }
        });
        (out, bits)
    }
}

fn sample(n: &Normalized, x: f64, y: f64, ch: usize, clip: f32) -> (f32, bool) {
    let (x, y) = (x.clamp(0.0, (n.width - 1) as f64), y.clamp(0.0, (n.height - 1) as f64));
    let (ix, iy) = (x as usize, y as usize);
    let (tx, ty) = ((x - ix as f64) as f32, (y - iy as f64) as f32);
    let at = |xx, yy| n.data[(yy * n.width + xx) * 3 + ch];
    let (jx, jy) = ((ix + 1).min(n.width - 1), (iy + 1).min(n.height - 1));
    let v = [at(ix, iy), at(jx, iy), at(ix, jy), at(jx, jy)];
    let used = [tx < 1.0 && ty < 1.0, tx > 0.0 && ty < 1.0, tx < 1.0 && ty > 0.0, tx > 0.0 && ty > 0.0];
    let clipped = v.into_iter().zip(used).any(|(v, used)| used && v >= clip);
    ((v[0] * (1.0 - tx) + v[1] * tx) * (1.0 - ty) + (v[2] * (1.0 - tx) + v[3] * tx) * ty, clipped)
}
