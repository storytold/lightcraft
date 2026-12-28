//! The depth of a photo as a small grid to store, for depth masks.

use crate::resample::resize;
use crate::{Depth, MAX_INPUT_EDGE};

/// The relative depth of `depth` on a `side × side` grid, row-major, over the image stretched to
/// a square: 0 is nearest, 1 farthest.
///
/// The model's inverse depth has an unknown scale and shift, so the values are placed between its
/// 1st and 99th percentile (which keeps a few stray pixels from squashing the rest) and turned
/// around. Pixels that aren't finite are 1, as is everything when there is nothing finite (or the
/// vector doesn't match the size); a flat scene is 0. The grid averages when it is smaller than
/// `depth` and interpolates when larger. A `side` of 0, or beyond [`MAX_INPUT_EDGE`], gives an
/// empty grid.
pub fn relative_depth(depth: &Depth, side: usize) -> Vec<f32> {
    if side == 0 || side > MAX_INPUT_EDGE {
        return Vec::new();
    }
    let nothing = || vec![1.0; side * side];
    let n = depth.width.checked_mul(depth.height);
    if n != Some(depth.disparity.len()) || depth.disparity.is_empty() {
        return nothing();
    }
    let mut sorted: Vec<f32> = depth.disparity.iter().copied().filter(|d| d.is_finite()).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    let percentile = |p: f64| sorted.get((sorted.len().saturating_sub(1) as f64 * p).round() as usize).map(|d| f64::from(*d));
    let (Some(far), Some(near)) = (percentile(0.01), percentile(0.99)) else {
        return nothing();
    };
    // f64: the difference of two f32 values can't overflow
    let span = near - far;
    let field: Vec<[f32; 1]> = depth
        .disparity
        .iter()
        .map(|&d| {
            [if !d.is_finite() {
                1.0
            } else if span > 0.0 {
                (1.0 - (f64::from(d) - far) / span).clamp(0.0, 1.0) as f32
            } else {
                0.0
            }]
        })
        .collect();
    resize(&field, depth.width, depth.height, side, side).into_iter().map(|[v]| v.clamp(0.0, 1.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(width: usize, height: usize, pixel: impl Fn(usize, usize) -> f32) -> Depth {
        Depth { width, height, disparity: (0..width * height).map(|i| pixel(i % width, i / width)).collect() }
    }

    /// Nearest on the left (disparity falls to the right).
    fn ramp(x: usize, _: usize) -> f32 {
        100.0 - x as f32
    }

    #[test]
    fn near_comes_before_far_at_any_grid_size() {
        let depth = scene(40, 30, ramp);
        for side in [8, 64] {
            let d = relative_depth(&depth, side);
            assert_eq!(d.len(), side * side);
            assert!(d.chunks(side).all(|row| row.windows(2).all(|p| p[0] <= p[1]) && row[0] < row[side - 1]), "{side}");
        }
    }

    #[test]
    fn tiny_disparities_keep_their_ordering() {
        let d = relative_depth(&scene(1, 4, |_, y| y as f32 * 1e-8), 4);
        let rows: Vec<_> = d.chunks_exact(4).map(|row| row[0]).collect();
        assert!(rows.windows(2).all(|p| p[0] > p[1]));
    }

    #[test]
    fn a_few_outliers_do_not_squash_the_rest() {
        let depth = scene(64, 64, |x, y| match (x, y) {
            (0, 0) => 1e12,
            (1, 0) => -1e12,
            _ => ramp(x, y),
        });
        let d = relative_depth(&depth, 64);
        let row = &d[64 * 32..64 * 33];
        assert!(row[63] - row[0] > 0.9, "{} {}", row[0], row[63]);
    }

    #[test]
    fn hostile_depth_gives_a_grid_in_range() {
        let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN, 0.0, f32::MIN_POSITIVE];
        let mixed = scene(7, 7, |x, _| bad[x]);
        let mut short = scene(8, 8, ramp);
        short.disparity.pop();
        let mut huge = scene(8, 8, ramp);
        huge.width = usize::MAX;
        let empty = Depth { width: 0, height: 0, disparity: Vec::new() };
        for depth in [&mixed, &short, &huge, &empty] {
            let d = relative_depth(depth, 16);
            assert!(d.len() == 256 && d.iter().all(|v| (0.0..=1.0).contains(v)));
        }
        assert!(relative_depth(&short, 16).iter().all(|v| *v > 0.999), "nothing usable is all far");
        assert!(relative_depth(&scene(8, 8, |_, _| f32::NAN), 16).iter().all(|v| *v > 0.999));
        assert!(relative_depth(&scene(8, 8, |_, _| 3.0), 16).iter().all(|v| *v < 0.001), "a flat scene is all near");
        assert!(relative_depth(&mixed, 0).is_empty() && relative_depth(&mixed, usize::MAX).is_empty());
    }
}
