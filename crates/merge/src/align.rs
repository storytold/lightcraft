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

/// The luminance merges align and weigh by (camera or linear RGB; not a colorimetric one).
#[inline]
pub(crate) fn luma(c: [f32; 3]) -> f32 {
    0.25 * c[0] + 0.6 * c[1] + 0.15 * c[2]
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
    let small = if img.width.max(img.height) > max_edge { fit(img, max_edge, max_edge, Filter::Box) } else { img.clone() };
    let scale = small.width as f64 / img.width as f64;
    let p = small.map(|c| {
        let y = luma(c) * gain;
        y.clamp(0.0, 1.0).powf(1.0 / 2.2)
    });
    (p, scale)
}

#[derive(Clone, Copy)]
struct LumaSample {
    value: f32,
    usable: bool,
}

/// Sample observed weighted luminance, including clipped RGB values. A clipped channel need not
/// be a bright pixel; the channel clipping threshold is used only to flag unreliable ranks.
fn luminance_samples(img: &Rgb32f, clip: f32) -> Vec<LumaSample> {
    let step = (img.data.len() / 100_000).max(1);
    let limit = clip * 0.98;
    let mut samples: Vec<_> = img
        .data
        .iter()
        .step_by(step)
        .map(|&p| {
            let y = luma(p);
            let value = if y.is_finite() { y.max(0.0) } else { 0.0 };
            LumaSample { value, usable: value > 0.0 && p[0].max(p[1]).max(p[2]) < limit }
        })
        .collect();
    samples.sort_unstable_by(|a, b| a.value.total_cmp(&b.value).then_with(|| b.usable.cmp(&a.usable)));
    samples
}

/// All frames must use the same ordinal rank: if each pixel is no darker in a brighter exposure,
/// every fixed rank is no darker either. Independent positive-only medians lose that property
/// when a formerly black background becomes slightly positive or clipping changes the support.
fn common_luma_rank(samples: &[Vec<LumaSample>]) -> Option<usize> {
    let len = samples.first()?.len();
    if len == 0 || samples.iter().any(|frame| frame.len() != len) {
        return None;
    }
    let first_positive = samples.iter().map(|frame| frame.partition_point(|p| p.value <= 0.0)).max()?;
    let foreground = len - first_positive;
    if foreground < len.div_ceil(20) {
        // If any frame has less than 5% positive support, isolated highlights (clipped or not)
        // should not outrank a dim image with real background signal.
        return Some(len / 2);
    }
    // Prefer a rank with measured, unsaturated luminance in every exposure. This compares the
    // same part of the sorted distributions even when alignment is not yet available. Avoid
    // choosing an isolated surviving rank: require 1% of the common foreground as support.
    let mut usable = (first_positive..len).filter(|&i| samples.iter().all(|frame| frame[i].usable));
    let count = usable.clone().count();
    if count >= foreground.div_ceil(100) {
        return usable.nth(count / 2);
    }
    // No reliable common unsaturated rank: still compare the same measured foreground rank.
    // In particular, a fully clipped neutral subject remains bright while a clipped red pixel
    // retains its observed weighted luminance instead of being assigned the channel clip value.
    Some(first_positive + foreground / 2)
}

/// Median-like brightness estimate for a single image, ignoring black when there is enough
/// foreground support. For HDR exposures use `bracket_luma` to select a comparable rank.
pub fn median_luma(img: &Rgb32f, clip: f32) -> f32 {
    let samples = luminance_samples(img, clip);
    common_luma_rank(std::slice::from_ref(&samples)).map_or(clip, |i| samples[i].value.max(1e-6))
}

/// Comparable brightness estimates for a bracket of equal-sized frames, before alignment.
pub(crate) fn bracket_luma(frames: &[crate::Frame]) -> Vec<f32> {
    use rayon::prelude::*;

    let samples: Vec<_> = frames.par_iter().map(|f| luminance_samples(&f.image, f.clip)).collect();
    let rank = common_luma_rank(&samples);
    samples.iter().zip(frames).map(|(frame, f)| rank.map_or(f.clip, |i| frame[i].value.max(1e-6))).collect()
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
    fn black_borders_do_not_change_the_exposure_estimate() {
        let bordered = Rgb32f::from_fn(10, 4, |x, _| if (3..7).contains(&x) { [0.2; 3] } else { [0.0; 3] });
        assert!((median_luma(&bordered, 1.0) - 0.2).abs() < 1e-6);
        assert_eq!(median_luma(&Rgb32f::new(10, 4), 1.0), 1e-6);
        assert_eq!(median_luma(&Rgb32f::from_fn(10, 4, |_, _| [1.0; 3]), 1.0), 1.0);
    }

    #[test]
    fn clipped_subject_with_black_borders_is_not_an_all_black_frame() {
        let clipped = Rgb32f::from_fn(10, 4, |x, _| if (3..7).contains(&x) { [1.0; 3] } else { [0.0; 3] });
        let black = Rgb32f::new(10, 4);
        assert_eq!(median_luma(&clipped, 1.0), 1.0);
        assert!(median_luma(&black, 1.0) < median_luma(&clipped, 1.0));
    }

    #[test]
    fn sparse_clipping_does_not_make_a_black_frame_bright() {
        let clipped = Rgb32f::from_fn(100, 100, |x, y| if x == 0 && y == 0 { [1.0; 3] } else { [0.0; 3] });
        let dim = Rgb32f::from_fn(100, 100, |x, y| if x == 0 && y == 0 { [1.0; 3] } else { [0.1; 3] });
        assert_eq!(median_luma(&clipped, 1.0), 1e-6);
        assert!(median_luma(&clipped, 1.0) < median_luma(&dim, 1.0));
    }

    #[test]
    fn fully_clipped_color_subject_keeps_observed_luminance() {
        for (color, expected) in [([1.0, 0.0, 0.0], 0.25), ([0.0, 1.0, 0.0], 0.6), ([0.0, 0.0, 1.0], 0.15)] {
            let subject = Rgb32f::from_fn(10, 4, |x, _| if (3..7).contains(&x) { color } else { [0.0; 3] });
            assert!((median_luma(&subject, 1.0) - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn bracket_luminance_is_monotone_when_background_lifts_and_highlights_clip() {
        let len = 1000;
        for border in [0, 60, 90, 94, 95, 96, 99] {
            for highlight_share in [0, 25, 50, 80, 100] {
                for color in [[0.5; 3], [0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5], [0.1, 0.45, 0.25]] {
                    let black = len * border / 100;
                    let highlights = (len - black) * highlight_share / 100;
                    let mut frames: Vec<_> = [1.0f32, 2.0, 4.0]
                        .into_iter()
                        .map(|gain| {
                            let image = Rgb32f::from_fn(100, 10, |x, y| {
                                let i = y * 100 + x;
                                if i < black {
                                    [0.000004 * (gain - 1.0); 3]
                                } else {
                                    let level = if i < black + highlights { 2.0 } else { 0.4 };
                                    color.map(|v| (v * gain * level).min(1.0))
                                }
                            });
                            let mut frame = crate::Frame::from_linear_rec2020(image, None);
                            frame.clip = 1.0;
                            frame
                        })
                        .collect();
                    let medians = bracket_luma(&frames);
                    assert!(medians.windows(2).all(|p| p[0] <= p[1]), "border {border}, highlights {highlight_share}, RGB {color:?}: {medians:?}");
                    frames.reverse();
                    assert_eq!(bracket_luma(&frames), medians.into_iter().rev().collect::<Vec<_>>());
                }
            }
        }
    }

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
}
