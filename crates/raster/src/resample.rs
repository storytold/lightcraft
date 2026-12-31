//! Separable resampling with precomputed filter weights.

use crate::{Image, par_rows};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Box,
    Bilinear,
    Mitchell,
    Lanczos3,
}

impl Filter {
    fn support(self) -> f32 {
        match self {
            Filter::Box => 0.5,
            Filter::Bilinear => 1.0,
            Filter::Mitchell => 2.0,
            Filter::Lanczos3 => 3.0,
        }
    }
    /// The filter's weight at distance `x` (pixels of the source).
    pub(crate) fn eval(self, x: f32) -> f32 {
        let x = x.abs();
        match self {
            Filter::Box => {
                if x <= 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
            Filter::Bilinear => (1.0 - x).max(0.0),
            Filter::Mitchell => {
                let (b, c) = (1.0 / 3.0, 1.0 / 3.0);
                if x < 1.0 {
                    ((12.0 - 9.0 * b - 6.0 * c) * x * x * x + (-18.0 + 12.0 * b + 6.0 * c) * x * x + (6.0 - 2.0 * b)) / 6.0
                } else if x < 2.0 {
                    ((-b - 6.0 * c) * x * x * x + (6.0 * b + 30.0 * c) * x * x + (-12.0 * b - 48.0 * c) * x + (8.0 * b + 24.0 * c)) / 6.0
                } else {
                    0.0
                }
            }
            Filter::Lanczos3 => {
                if x == 1.0 || x == 2.0 {
                    0.0
                } else if x < 1e-6 {
                    1.0
                } else if x < 3.0 {
                    let px = std::f32::consts::PI * x;
                    3.0 * px.sin() * (px / 3.0).sin() / (px * px)
                } else {
                    0.0
                }
            }
        }
    }
}

/// Contributions for each output coordinate: (first source index, weights) — the exact taps
/// [`resize`] uses (GPU kernels upload these tables).
pub fn weights(src: usize, dst: usize, filter: Filter) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f32 / dst as f32;
    let fscale = scale.max(1.0);
    let support = filter.support() * fscale;
    (0..dst)
        .map(|i| {
            let center = (i as f32 + 0.5) * scale;
            let lo = ((center - support).floor() as isize).max(0) as usize;
            let hi = ((center + support).ceil() as usize).min(src);
            let mut w: Vec<f32> = (lo..hi).map(|j| filter.eval((j as f32 + 0.5 - center) / fscale)).collect();
            let sum: f32 = w.iter().sum();
            if sum.abs() > 1e-8 {
                w.iter_mut().for_each(|v| *v /= sum);
            } else if !w.is_empty() {
                let n = w.len() as f32;
                w.iter_mut().for_each(|v| *v = 1.0 / n);
            }
            (lo, w)
        })
        .collect()
}

/// Pixel types that can be resampled (linear combination).
pub trait Pixel: Copy + Default + Send + Sync {
    /// Number of scalar `f32` channels exposed via [`Self::channel`] and [`Self::set_channel`].
    ///
    /// A type that overrides [`Self::is_finite`] must also set this to its channel count and
    /// implement `channel` and `set_channel` to match: the box blur recovers from a non-finite
    /// value by replaying channels `0..CHANNELS`, so with the default `0` nothing is replayed and
    /// a non-finite lane keeps the fast pass's result.
    const CHANNELS: usize = 0;
    fn zero() -> Self;
    fn madd(self, o: Self, w: f32) -> Self;
    fn is_finite(self) -> bool {
        true
    }
    #[inline]
    fn channel(self, _c: usize) -> f32 {
        0.0
    }
    #[inline]
    fn set_channel(&mut self, _c: usize, _v: f32) {}
}

impl Pixel for f32 {
    const CHANNELS: usize = 1;
    fn zero() -> Self {
        0.0
    }
    #[inline]
    fn madd(self, o: Self, w: f32) -> Self {
        self + o * w
    }
    #[inline]
    fn is_finite(self) -> bool {
        f32::is_finite(self)
    }
    #[inline]
    fn channel(self, c: usize) -> f32 {
        if c == 0 { self } else { 0.0 }
    }
    #[inline]
    fn set_channel(&mut self, c: usize, v: f32) {
        if c == 0 {
            *self = v;
        }
    }
}

impl Pixel for [f32; 3] {
    const CHANNELS: usize = 3;
    fn zero() -> Self {
        [0.0; 3]
    }
    #[inline]
    fn madd(self, o: Self, w: f32) -> Self {
        [self[0] + o[0] * w, self[1] + o[1] * w, self[2] + o[2] * w]
    }
    #[inline]
    fn is_finite(self) -> bool {
        self[0].is_finite() && self[1].is_finite() && self[2].is_finite()
    }
    #[inline]
    fn channel(self, c: usize) -> f32 {
        self.get(c).copied().unwrap_or(0.0)
    }
    #[inline]
    fn set_channel(&mut self, c: usize, v: f32) {
        if let Some(slot) = self.get_mut(c) {
            *slot = v;
        }
    }
}

impl Pixel for [f32; 4] {
    const CHANNELS: usize = 4;
    fn zero() -> Self {
        [0.0; 4]
    }
    #[inline]
    fn madd(self, o: Self, w: f32) -> Self {
        [self[0] + o[0] * w, self[1] + o[1] * w, self[2] + o[2] * w, self[3] + o[3] * w]
    }
    #[inline]
    fn is_finite(self) -> bool {
        self[0].is_finite() && self[1].is_finite() && self[2].is_finite() && self[3].is_finite()
    }
    #[inline]
    fn channel(self, c: usize) -> f32 {
        self.get(c).copied().unwrap_or(0.0)
    }
    #[inline]
    fn set_channel(&mut self, c: usize, v: f32) {
        if let Some(slot) = self.get_mut(c) {
            *slot = v;
        }
    }
}

/// Resize to `w × h` (separable; horizontal pass then vertical pass, or the other way round when
/// that intermediate would be far larger: widening a tall, narrow strip kept every source row at
/// the new width, gigabytes from a small source).
pub fn resize<T: Pixel>(img: &Image<T>, w: usize, h: usize, filter: Filter) -> Image<T> {
    let (w, h) = (w.max(1), h.max(1));
    if img.width == w && img.height == h {
        return img.clone();
    }
    if w.saturating_mul(img.height) > img.width.saturating_mul(h).saturating_mul(4) {
        return horizontal(&vertical(img, h, filter), w, filter);
    }
    vertical(&horizontal(img, w, filter), h, filter)
}

/// Each row resampled to `w` wide.
fn horizontal<T: Pixel>(img: &Image<T>, w: usize, filter: Filter) -> Image<T> {
    let wx = weights(img.width, w, filter);
    let mut tmp = Image::<T>::new(w, img.height);
    par_rows(&mut tmp.data, w, |y, row| horizontal_row(img.row(y), row, &wx));
    tmp
}

fn horizontal_row<T: Pixel>(src: &[T], row: &mut [T], wx: &[(usize, Vec<f32>)]) {
    for (o, (lo, ws)) in row.iter_mut().zip(wx) {
        let mut acc = T::zero();
        for (k, wt) in ws.iter().enumerate() {
            acc = acc.madd(src[lo + k], *wt);
        }
        *o = acc;
    }
}

/// Like the horizontal-first path of [`resize`], but ask for each source
/// row as it is needed. A decoder can linearize a row at a time instead of
/// allocating the full floating-point image just to make a small preview.
pub fn downsample_rows<T: Pixel>(
    source: (usize, usize),
    target: (usize, usize),
    filter: Filter,
    fill: impl Fn(usize, &mut [T]) + Sync + Send,
) -> Image<T> {
    let (width, height) = source;
    if width == 0 || height == 0 {
        return Image::new(0, 0);
    }
    let w = target.0.clamp(1, width);
    let h = target.1.clamp(1, height);
    let wx = weights(width, w, filter);
    let mut tmp = Image::<T>::new(w, height);
    // Amortize the scratch allocation across a few rows per worker.
    const ROWS: usize = 16;
    par_rows(&mut tmp.data, w.saturating_mul(ROWS), |batch, rows| {
        let mut src = vec![T::zero(); width];
        for (i, row) in rows.chunks_mut(w).enumerate() {
            fill(batch * ROWS + i, &mut src);
            horizontal_row(&src, row, &wx);
        }
    });
    vertical(&tmp, h, filter)
}

/// Each column resampled to `h` tall.
fn vertical<T: Pixel>(img: &Image<T>, h: usize, filter: Filter) -> Image<T> {
    let w = img.width;
    let wy = weights(img.height, h, filter);
    let mut out = Image::<T>::new(w, h);
    par_rows(&mut out.data, w, |y, row| {
        let (lo, ws) = &wy[y];
        row.fill(T::zero());
        for (k, wt) in ws.iter().enumerate() {
            let src = img.row(lo + k);
            for (o, s) in row.iter_mut().zip(src) {
                *o = o.madd(*s, *wt);
            }
        }
    });
    out
}

/// Fit within `max_w × max_h` preserving aspect (never upscales).
pub fn fit<T: Pixel>(img: &Image<T>, max_w: usize, max_h: usize, filter: Filter) -> Image<T> {
    let (w, h) = fit_size(img.width, img.height, max_w, max_h);
    resize(img, w, h, filter)
}

/// Dimensions [`fit`] would produce, even when a decoder works at reduced
/// resolution and rounds partial blocks up.
pub fn fit_size(width: usize, height: usize, max_w: usize, max_h: usize) -> (usize, usize) {
    let s = (max_w as f64 / width as f64).min(max_h as f64 / height as f64).min(1.0);
    let w = ((width as f64 * s).round() as usize).max(1);
    let h = ((height as f64 * s).round() as usize).max(1);
    (w, h)
}

/// 2× box downsample (pyramid level).
pub fn half<T: Pixel>(img: &Image<T>) -> Image<T> {
    let w = img.width.div_ceil(2).max(1);
    let h = img.height.div_ceil(2).max(1);
    let mut out = Image::<T>::new(w, h);
    par_rows(&mut out.data, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let (sx, sy) = (2 * x as isize, 2 * y as isize);
            *o = T::zero()
                .madd(img.get_clamped(sx, sy), 0.25)
                .madd(img.get_clamped(sx + 1, sy), 0.25)
                .madd(img.get_clamped(sx, sy + 1), 0.25)
                .madd(img.get_clamped(sx + 1, sy + 1), 0.25);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widening_a_tall_strip_resamples_its_columns_first() {
        // 1 × 400 000 to 4000 × 8: horizontal-first kept 400 000 rows of 4000 (25 GB of RGBA f32)
        let mut strip = Image::<[f32; 4]>::new(1, 400_000);
        strip.data.iter_mut().for_each(|p| *p = [0.25, 0.5, 0.75, 1.0]);
        let out = resize(&strip, 4000, 8, Filter::Mitchell);
        assert_eq!((out.width, out.height), (4000, 8));
        assert!(out.data.iter().all(|p| (p[1] - 0.5).abs() < 1e-3), "a flat strip stays flat");
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct OffsetPixel(f32);

    impl Default for OffsetPixel {
        fn default() -> Self {
            Self(1.0)
        }
    }

    impl Pixel for OffsetPixel {
        fn zero() -> Self {
            Self(0.0)
        }
        fn madd(self, o: Self, w: f32) -> Self {
            Self(self.0 + o.0 * w)
        }
    }

    #[test]
    fn vertical_accumulator_uses_pixel_zero_not_default() {
        let img = Image { width: 1, height: 2, data: vec![OffsetPixel(3.0), OffsetPixel(7.0)] };
        let out = vertical(&img, 1, Filter::Box);
        assert_eq!(out.data, vec![OffsetPixel(5.0)]);
    }

    #[test]
    fn lanczos_is_zero_at_integer_distances_one_and_two() {
        assert_eq!(Filter::Lanczos3.eval(1.0), 0.0);
        assert_eq!(Filter::Lanczos3.eval(2.0), 0.0);
        let weights = weights(5, 5, Filter::Lanczos3);
        assert!(weights.iter().all(|(_, ws)| ws.iter().filter(|w| **w != 0.0).count() == 1));
    }

    #[test]
    fn constant_image_stays_constant() {
        let img = Image::<f32>::filled(37, 21, 0.42);
        for f in [Filter::Box, Filter::Bilinear, Filter::Mitchell, Filter::Lanczos3] {
            for (w, h) in [(10, 7), (80, 40), (37, 21), (1, 1)] {
                let r = resize(&img, w, h, f);
                assert!(r.data.iter().all(|v| (v - 0.42).abs() < 1e-5), "{f:?} {w}x{h}");
            }
        }
    }

    #[test]
    fn downscale_preserves_mean() {
        let img = Image::<f32>::from_fn(64, 64, |x, y| ((x * 7 + y * 3) % 11) as f32 / 10.0);
        let mean = img.data.iter().sum::<f32>() / img.len() as f32;
        let r = resize(&img, 16, 16, Filter::Lanczos3);
        let m2 = r.data.iter().sum::<f32>() / r.len() as f32;
        assert!((mean - m2).abs() < 0.01);
        let hh = half(&img);
        assert_eq!((hh.width, hh.height), (32, 32));
        let m3 = hh.data.iter().sum::<f32>() / hh.len() as f32;
        assert!((mean - m3).abs() < 1e-5);
    }

    #[test]
    fn fit_keeps_aspect() {
        let img = Image::<f32>::new(4000, 3000);
        let r = fit(&img, 400, 400, Filter::Box);
        assert_eq!((r.width, r.height), (400, 300));
        let small = fit(&Image::<f32>::new(10, 5), 400, 400, Filter::Box);
        assert_eq!((small.width, small.height), (10, 5));
    }
}
