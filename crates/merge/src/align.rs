//! Frame alignment for HDR brackets (handheld, small motion): features on exposure-normalised,
//! gamma-encoded luminance at ≤ 1200 px, matched to the reference frame, then a RANSAC homography
//! (falling back to similarity, then translation, then identity when the scene gives too little).

use lightcraft_geom::{Homography, Point};
use lightcraft_raster::resample::{Filter, fit};
use lightcraft_raster::{Plane, Rgb32f};

use crate::features::{self, Features};
use crate::ransac::{self, Model};

/// Long edge of the images features are detected on.
pub const WORK_EDGE: usize = 1200;

/// Default luminance channel weights (camera or linear RGB; not colorimetric).
pub(crate) const LUMA_WEIGHTS: [f32; 3] = [0.25, 0.6, 0.15];

/// The luminance merges align and weigh by (camera or linear RGB; not a colorimetric one).
#[inline]
pub(crate) fn luma(c: [f32; 3]) -> f32 {
    luma_weighted(c, LUMA_WEIGHTS)
}

/// Weighted luminance with explicit channel weights.
#[inline]
pub(crate) fn luma_weighted(c: [f32; 3], w: [f32; 3]) -> f32 {
    w[0] * c[0] + w[1] * c[1] + w[2] * c[2]
}

/// Channel weights for feature-detection luminance. A frame whose as-shot white balance turns red down below green
/// (an infrared raw, where red is much the strongest channel) is weighed by its multipliers; every other frame, also
/// one without valid multipliers, by [`LUMA_WEIGHTS`].
pub(crate) fn wb_luma_weights(wb: Option<[f32; 3]>) -> [f32; 3] {
    let Some(m) = wb else { return LUMA_WEIGHTS };
    if !m.iter().all(|v| v.is_finite() && *v > 0.0) || m[0] >= m[1] {
        return LUMA_WEIGHTS;
    }
    let mean = (m[0] + m[1] + m[2]) / 3.0;
    if !mean.is_finite() || mean <= 0.0 {
        return LUMA_WEIGHTS;
    }
    let mut w = [0, 1, 2].map(|c| LUMA_WEIGHTS[c] * (m[c] / mean).clamp(0.05, 20.0));
    let sum = w[0] + w[1] + w[2];
    if !sum.is_finite() || sum <= 0.0 {
        return LUMA_WEIGHTS;
    }
    for v in &mut w {
        *v /= sum;
    }
    w
}

/// The motion models a fit chooses among, simplest first: (model, name, fewest inliers).
pub type Models = [(Model, &'static str, usize)];

/// Of `models` fitted by RANSAC to `a` → `b` (`thresh` px; at least `share` of the points and each
/// model's minimum as inliers; plausible for a `w × h` frame), the simplest that explains (almost) as
/// many points as the one explaining the most: extra degrees of freedom fitted to clustered points
/// extrapolate badly.
pub(crate) fn choose_model(
    models: &Models,
    a: &[Point],
    b: &[Point],
    thresh: f64,
    share: f64,
    (w, h): (f64, f64),
    seed: u64,
) -> Option<(&'static str, ransac::Fit)> {
    let mut fits: Vec<(&'static str, ransac::Fit)> = Vec::new();
    for &(model, name, min) in models {
        let need = ((a.len() as f64 * share).ceil() as usize).max(min);
        if let Some(f) = ransac::ransac(model, a, b, thresh, need, seed)
            && plausible(&f.h, w, h, 0.12)
        {
            fits.push((name, f));
        }
    }
    let most = fits.iter().map(|(_, f)| f.inliers.len()).max()?;
    // the fit with `most` inliers always qualifies
    fits.into_iter().find(|(_, f)| f.inliers.len() as f64 >= most as f64 * 0.97)
}

/// A grey, perceptually encoded work image: `(luminance · gain)^(1/2.2)`, clamped to 0..1, and
/// the scale from full-resolution pixels to work pixels.
pub fn work_image(img: &Rgb32f, gain: f32, max_edge: usize) -> (Plane, f64) {
    work_image_weighted(img, gain, max_edge, LUMA_WEIGHTS)
}

/// [`work_image`] using explicit channel `weights` for luminance.
pub(crate) fn work_image_weighted(img: &Rgb32f, gain: f32, max_edge: usize, weights: [f32; 3]) -> (Plane, f64) {
    let small = if img.width.max(img.height) > max_edge { fit(img, max_edge, max_edge, Filter::Box) } else { img.clone() };
    let scale = small.width as f64 / img.width as f64;
    let p = small.map(|c| {
        let y = luma_weighted(c, weights) * gain;
        y.clamp(0.0, 1.0).powf(1.0 / 2.2)
    });
    (p, scale)
}

/// Median luminance of the (unsaturated, non-black) pixels: a brightness estimate for frames
/// without EXIF. Falls back to all finite pixels when more than 80 % are filtered out (e.g. when a
/// single channel clips across most of an infrared frame).
pub fn median_luma(img: &Rgb32f, clip: f32) -> f32 {
    median_luma_inner(img, clip, LUMA_WEIGHTS, true)
}

/// [`median_luma`] using explicit channel `weights`, treating a pixel as clipped only when its
/// weighted luminance reaches `clip * 0.98` (with the same > 80 % fallback).
pub(crate) fn median_luma_weighted(img: &Rgb32f, clip: f32, weights: [f32; 3]) -> f32 {
    median_luma_inner(img, clip, weights, false)
}

fn median_luma_inner(img: &Rgb32f, clip: f32, weights: [f32; 3], check_all_channels: bool) -> f32 {
    let fallback = if clip.is_finite() && clip > 0.0 { clip } else { 1.0 }.max(1e-6);
    let step = (img.data.len() / 100_000).max(1);
    let threshold = clip * 0.98;
    let mut total = 0usize;
    let mut unclipped: Vec<f32> = Vec::new();
    for p in img.data.iter().step_by(step) {
        let y = luma_weighted(*p, weights);
        if !y.is_finite() {
            continue;
        }
        total += 1;
        let below = if check_all_channels { p[0].max(p[1]).max(p[2]) < threshold } else { y < threshold };
        if below {
            unclipped.push(y);
        }
    }
    if total == 0 {
        return fallback;
    }
    let mut v = if unclipped.len().saturating_mul(5) >= total {
        unclipped
    } else {
        img.data.iter().step_by(step).map(|c| luma_weighted(*c, weights)).filter(|y| y.is_finite()).collect()
    };
    if v.is_empty() {
        return fallback;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v.get(v.len() / 2).copied().unwrap_or(fallback).max(1e-6)
}

#[derive(Clone, Debug)]
pub struct Alignment {
    /// Maps reference pixel coordinates to this frame's coordinates (full resolution).
    pub h: Homography,
    pub model: &'static str,
    pub inliers: usize,
    pub rms: f64,
}

impl Alignment {
    pub fn identity() -> Alignment {
        Alignment { h: Homography::IDENTITY, model: "identity", inliers: 0, rms: 0.0 }
    }
}

/// Conjugate a work-resolution homography to full resolution: S⁻¹ · H · S with S = diag(s, s, 1).
pub fn scale_homography(h: &Homography, s: f64) -> Homography {
    let m = h.0;
    Homography([m[0], m[1], m[2] / s, m[3], m[4], m[5] / s, m[6] * s, m[7] * s, m[8]])
}

/// Whether `h` is a plausible handheld motion for a `w × h` frame: corners move less than
/// `max_frac` of the diagonal and the area changes by < 20 %.
pub fn plausible(h: &Homography, w: f64, ht: f64, max_frac: f64) -> bool {
    let diag = (w * w + ht * ht).sqrt();
    let corners = [Point::new(0.0, 0.0), Point::new(w, 0.0), Point::new(w, ht), Point::new(0.0, ht)];
    let moved: Vec<Point> = corners.iter().map(|&c| h.apply(c)).collect();
    if corners.iter().zip(&moved).any(|(a, b)| a.dist(*b) > max_frac * diag || !b.x.is_finite() || !b.y.is_finite()) {
        return false;
    }
    let area = |p: &[Point]| {
        let mut s = 0.0;
        for i in 0..p.len() {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            s += a.x * b.y - b.x * a.y;
        }
        s.abs() / 2.0
    };
    let r = area(&moved) / (w * ht);
    (0.8..1.25).contains(&r)
}

/// Align `frame` to `reference` (both as work images with features already detected).
pub fn align_pair(ref_feat: &Features, feat: &Features, scale: f64, full_w: usize, full_h: usize, seed: u64) -> Alignment {
    let m = features::match_features(ref_feat, feat, 0.8);
    let a: Vec<Point> = m.iter().map(|(i, _)| Point::new(ref_feat.points[*i].x as f64, ref_feat.points[*i].y as f64)).collect();
    let b: Vec<Point> = m.iter().map(|(_, j)| Point::new(feat.points[*j].x as f64, feat.points[*j].y as f64)).collect();
    let (ww, wh) = (full_w as f64 * scale, full_h as f64 * scale);
    let models = [(Model::Translation, "translation", 5), (Model::Similarity, "similarity", 8), (Model::Homography, "homography", 16)];
    let Some((name, f)) = choose_model(&models, &a, &b, 1.5, 0.0, (ww, wh), seed) else { return Alignment::identity() };
    Alignment { h: scale_homography(&f.h, scale), model: name, inliers: f.inliers.len(), rms: f.rms / scale }
}

/// Resample `img` into the reference geometry: `out(p) = img(h(p))` (Lanczos-3). Returns the warped
/// image and a validity mask (false where `h(p)` falls outside `img`).
pub fn warp(img: &Rgb32f, h: &Homography) -> (Rgb32f, Vec<bool>) {
    if *h == Homography::IDENTITY {
        return (img.clone(), vec![true; img.width * img.height]);
    }
    crate::flow::warp(img, h, &crate::flow::Flow::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homography_scaling_conjugates() {
        let h = Homography([1.01, 0.02, 5.0, -0.01, 0.99, -3.0, 1e-5, 2e-5, 1.0]);
        let s = 0.25;
        let full = scale_homography(&h, s);
        let p = Point::new(400.0, 300.0);
        let w = h.apply(Point::new(p.x * s, p.y * s));
        let f = full.apply(p);
        assert!((f.x * s - w.x).abs() < 1e-9 && (f.y * s - w.y).abs() < 1e-9);
        assert!(plausible(&Homography::IDENTITY, 100.0, 100.0, 0.1));
        assert!(!plausible(&Homography([1.0, 0.0, 50.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]), 100.0, 100.0, 0.1));
    }

    #[test]
    fn median_luma_falls_back_when_one_channel_clips_most_of_the_frame() {
        // 85 % of pixels clip Red at 1.0 while Green/Blue hold midtone detail; 15 % are dark shadows.
        let img = Rgb32f::from_fn(100, 100, |x, _| if x < 15 { [0.02, 0.015, 0.01] } else { [1.0, 0.2, 0.1] });
        let med = median_luma(&img, 1.0);
        assert!(med > 0.25, "fallback median should reflect the frame, not only the 15 % dark shadows: {med}");
        assert_eq!(wb_luma_weights(None), LUMA_WEIGHTS);
        assert_eq!(wb_luma_weights(Some([2.0, 1.0, 1.5])), LUMA_WEIGHTS, "an ordinary white balance changes nothing");
        let ir = wb_luma_weights(Some([0.4, 1.0, 2.5]));
        assert!((ir.iter().sum::<f32>() - 1.0).abs() < 1e-6, "weights sum to 1: {ir:?}");
        assert!(ir[0] < LUMA_WEIGHTS[0] && ir[2] > LUMA_WEIGHTS[2], "IR multipliers de-emphasise red and lift blue: {ir:?}");
    }
}
