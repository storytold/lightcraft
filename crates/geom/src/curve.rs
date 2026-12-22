//! A smooth curve through evenly spaced samples that never overshoots them.

/// The monotone cubic (Fritsch–Carlson) through `knots` at evenly spaced `t` from 0 to 1, evaluated at `t` (clamped
/// to 0..=1). Between two knots it stays between their values, so a monotonic table gives a monotonic curve with no
/// ring and no overshoot, and it follows a sharp knee (flat, then steep) where a polynomial cannot. No knots: 1.
pub fn monotone_cubic(knots: &[f64], t: f64) -> f64 {
    let n = knots.len();
    let (Some(&first), Some(&last)) = (knots.first(), knots.last()) else { return 1.0 };
    if n < 2 || !t.is_finite() {
        return first;
    }
    let x = t.clamp(0.0, 1.0) * (n - 1) as f64;
    let i = (x as usize).min(n - 2);
    let u = x - i as f64;
    let at = |k: usize| knots.get(k).copied().unwrap_or(last);
    let secant = |k: usize| at(k + 1) - at(k);
    // tangents: zero at a flat stretch or a turn, else the harmonic mean of the neighbouring secants (at most twice
    // the smaller, which keeps every segment monotonic)
    let tangent = |k: usize| {
        if k == 0 {
            secant(0)
        } else if k == n - 1 {
            secant(n - 2)
        } else {
            let (a, b) = (secant(k - 1), secant(k));
            if a * b <= 0.0 { 0.0 } else { 2.0 * a * b / (a + b) }
        }
    };
    let (y0, y1, m0, m1) = (at(i), at(i + 1), tangent(i), tangent(i + 1));
    let (u2, u3) = (u * u, u * u * u);
    (2.0 * u3 - 3.0 * u2 + 1.0) * y0 + (u3 - 2.0 * u2 + u) * m0 + (-2.0 * u3 + 3.0 * u2) * y1 + (u3 - u2) * m1
}

#[cfg(test)]
mod tests {
    use super::monotone_cubic;

    #[test]
    fn passes_through_every_knot_and_never_overshoots_a_knee() {
        let knots = [1.0, 1.0, 1.0, 1.001, 1.002, 1.005, 1.022, 1.055, 1.088, 1.124, 1.165, 1.209, 1.259, 1.342, 1.457, 1.774];
        for (k, &v) in knots.iter().enumerate() {
            assert!((monotone_cubic(&knots, k as f64 / 15.0) - v).abs() < 1e-12, "knot {k}");
        }
        let samples: Vec<f64> = (0..=600).map(|i| monotone_cubic(&knots, i as f64 / 600.0)).collect();
        assert!(samples.windows(2).all(|p| p[1] >= p[0] - 1e-12), "monotonic");
        assert!(samples.iter().all(|&v| (1.0..=1.774).contains(&v)), "within the knots");
    }

    #[test]
    fn degenerate_input_stays_finite() {
        assert_eq!(monotone_cubic(&[], 0.5), 1.0);
        assert_eq!(monotone_cubic(&[2.0], 0.5), 2.0);
        assert_eq!(monotone_cubic(&[1.0, 2.0], f64::NAN), 1.0);
        assert_eq!(monotone_cubic(&[1.0, 2.0], -1.0), 1.0);
        assert_eq!(monotone_cubic(&[1.0, 2.0], 7.0), 2.0);
    }
}
