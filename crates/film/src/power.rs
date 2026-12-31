//! The power the conversion raises its samples to.
//!
//! [`crate::Converter::convert_lanes`] needs one that vectorises, which `libm::powf` does not. The conversion of a single sample
//! uses the same one: the levels, the pre-saturation and the black point subtract nearly equal numbers and clip at 0, and a low
//! gamma then turns a difference in the last bit into a visible one. With one function on both sides there is no such difference.

/// `x^y` for a positive, normal `x`: within 3e-7 of its value, relative, for every unit of `y` past 1. The square, the root and
/// `x` itself are correctly rounded, as they are in `libm::powf`: a whole number of stops over the measured range often asks for
/// them, and a bit more there is a visible grey where the black point clips.
#[inline(always)]
pub(crate) fn power(x: f32, y: f32) -> f32 {
    if y == 2.0 {
        x * x
    } else if y == 1.0 {
        x
    } else if y == 0.5 {
        libm::sqrtf(x)
    } else {
        pow2(log2(x) * y)
    }
}

/// `log2` of a positive, normal `x`, within 2e-7 (Cephes' `logf`), with no branch or call, so a loop of it vectorises.
#[inline(always)]
fn log2(x: f32) -> f32 {
    // x = m · 2^e, with m between √½ and √2
    let i = x.to_bits().wrapping_sub(0x3f35_04f3);
    let e = (i as i32 >> 23) as f32;
    let f = f32::from_bits((i & 0x007f_ffff).wrapping_add(0x3f35_04f3)) - 1.0;
    let mut p = 7.037_683_6e-2;
    for k in [-1.151_461e-1, 1.167_699_9e-1, -1.242_014_1e-1, 1.424_932_3e-1, -1.666_805_8e-1, 2.000_071_5e-1, -2.499_999_4e-1, 3.333_333e-1] {
        p = p * f + k;
    }
    let ln = f + f * f * (f * p - 0.5);
    ln * std::f32::consts::LOG2_E + e
}

/// `2^x`, within 2e-7 of its value (Cephes' `exp2f`), past ±126 the value there. As [`log2`], it vectorises.
#[inline(always)]
fn pow2(x: f32) -> f32 {
    let x = x.clamp(-126.0, 126.0);
    let e = (x + 0.5).floor();
    let f = x - e;
    let mut p = 1.535_336_2e-4;
    for k in [1.339_887_4e-3, 9.618_437e-3, 5.550_332_5e-2, 2.402_264_8e-1, 6.931_472e-1] {
        p = p * f + k;
    }
    (p * f + 1.0) * f32::from_bits(((e as i32 + 127) as u32) << 23)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_stays_close_to_libm() {
        // Ratios to the black point from past it to the densest film, and exponents from a sound measurement to a flat scan.
        for y in [0.2f32, 1.0, 1.7, 2.4, 6.0, 25.0] {
            let mut worst = 0.0f32;
            for i in 0..200_000 {
                let x = libm::exp2f(i as f32 / 200_000.0 * 24.0 / y.max(1.0) - 1.0);
                worst = worst.max((power(x, y) / libm::powf(x, y) - 1.0).abs());
            }
            assert!(worst < 3e-7 * y.max(1.0) + 1e-6, "x^{y} is off by {worst}");
        }
    }

    #[test]
    fn the_exact_powers_are_exact() {
        for i in 0..200_000u32 {
            let x = f32::from_bits(0x3e80_0000 + i * 509);
            for (y, exact) in [(2.0, x * x), (1.0, x), (0.5, x.sqrt())] {
                assert_eq!(power(x, y).to_bits(), exact.to_bits(), "{x}^{y}");
            }
        }
    }

    #[test]
    fn power_holds_at_the_ends() {
        assert_eq!(power(1.0, 7.3), 1.0);
        assert!(power(f32::MAX, 30.0) > 1e37 && power(f32::MAX, 30.0).is_finite());
        assert!(power(f32::MIN_POSITIVE, 30.0) < 1e-37);
    }
}
