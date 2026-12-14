//! A bake's per-point work over a batch of grid points ([`super::ColorTable::bake`]): the Amount blend, the table's
//! curve back to linear, the matrix to the output and the sRGB curve, one step at a time over the batch.
//!
//! Almost all of a bake's time is its six powers per grid point (three through the table's curve, three through the
//! sRGB curve). Here they are taken over a whole batch at once with [`pow_batch`]: `exp(p · ln x)` with short
//! polynomials around tabulated points, no calls and no divisions, accurate to a few parts in 10¹⁵ — far below the
//! `f32` the bake keeps (a part in 10⁷), so the baked values are those of the platform's `powf` one point at a time
//! (`ColorTable::bake_per_point`, kept for checks) within their last bit. Values the fast form doesn't cover (zero,
//! tiny, huge, not finite) take `powf`, each on its own: the rest of their batch still takes the fast form.

use super::TableTransfer;
use lightcraft_color::Mat3;

/// Grid points per batch: enough for the compiler's wide steps, small enough to stay in cache.
pub(super) const BATCH: usize = 256;

const LN2_HI: f64 = 6.931_471_803_691_238_164_90e-1;
const LN2_LO: f64 = 1.908_214_929_270_587_700_02e-10;
/// 1.5 × 2⁵²: adding it rounds a value below 2⁵¹ to an integer, held in the sum's low bits.
const ROUND: f64 = 6_755_399_441_055_744.0;
/// The bases [`fast_pow`] takes: their logarithm stays within ±162, so a power up to 4 stays far inside `f64`.
const LOW: f64 = 1e-70;
const HIGH: f64 = 1e70;

/// What [`fast_pow`] looks up: for 256 steps of the mantissa (1 + (i + ½)/256) its reciprocal and minus that
/// reciprocal's logarithm, and 2^(j/128) for 128 steps.
struct Tables {
    inv: [f64; 256],
    ln: [f64; 256],
    exp2: [f64; 128],
}

static TABLES: std::sync::LazyLock<Tables> = std::sync::LazyLock::new(|| Tables {
    inv: std::array::from_fn(|i| 1.0 / (1.0 + (i as f64 + 0.5) / 256.0)),
    ln: std::array::from_fn(|i| -(1.0 / (1.0 + (i as f64 + 0.5) / 256.0)).ln()),
    exp2: std::array::from_fn(|j| (j as f64 / 128.0).exp2()),
});

/// `x^p` for `x` in [`LOW`, `HIGH`] and `|p| ≤ 4` (anything else: not a power, [`pow_batch`] doesn't use it), as
/// `exp(p · ln x)` with short polynomials around tabulated points: no calls, no divisions, no branches.
#[inline(always)]
fn fast_pow(t: &Tables, x: f64, p: f64) -> f64 {
    // ln x = e ln 2 − ln(1/c) + ln(1 + r): x = m · 2^e, c the table's point nearest m, r = m/c − 1 (|r| < 2⁻⁹)
    let bits = x.to_bits();
    let e = f64::from_bits(((bits >> 52) & 0x7ff) | 0x4330_0000_0000_0000) - (4_503_599_627_370_496.0 + 1023.0);
    let m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    let i = ((bits >> 44) & 255) as usize;
    let (inv, ln_c) = (t.inv.get(i).copied().unwrap_or(1.0), t.ln.get(i).copied().unwrap_or(0.0));
    let r = m * inv - 1.0;
    // ln(1 + r) to r⁵ (the next term is below 10⁻¹⁷)
    let mut q = 1.0 / 5.0;
    for c in [-1.0 / 4.0, 1.0 / 3.0, -1.0 / 2.0] {
        q = q * r + c;
    }
    let hi = e * LN2_HI + ln_c;
    let lo = r + r * r * q + e * LN2_LO;
    let y = p * hi + p * lo;
    // exp y = 2^(k/128) · exp s, |s| ≤ ln 2 / 256; Taylor to s⁴ (the next term is about 10⁻¹⁵)
    let kb = y * (128.0 * std::f64::consts::LOG2_E) + ROUND;
    let k = kb - ROUND;
    let s = (y - k * (LN2_HI / 128.0)) - k * (LN2_LO / 128.0);
    let mut u = 1.0 / 24.0;
    for c in [1.0 / 6.0, 0.5, 1.0, 1.0] {
        u = u * s + c;
    }
    // k = 128 q + j sits in the low bits of kb's pattern (|k| < 2¹⁷ here): 2^q from q + 1023, 2^(j/128) looked up
    let kbits = kb.to_bits();
    let two_q = f64::from_bits(((kbits.wrapping_add(1023 << 7) >> 7) & 0x7ff) << 52);
    t.exp2.get((kbits & 127) as usize).copied().unwrap_or(1.0) * u * two_q
}

/// `xs[i]^p` for every value: [`fast_pow`] where it applies, `powf` for each value where it doesn't (zero, tiny, huge,
/// not finite). Those are set aside first, and the rest of the batch still takes the straight-line form: a grid's
/// black point (a zero in most batches of the sRGB curve) costs one `powf`, not the whole batch's.
pub(super) fn pow_batch(xs: &mut [f64], p: f64) {
    let t = &*TABLES;
    let mut outside = false;
    for x in xs.iter() {
        outside |= !(LOW..=HIGH).contains(x);
    }
    if !outside {
        for x in xs.iter_mut() {
            *x = fast_pow(t, *x, p);
        }
        return;
    }
    // the values the fast form doesn't take, with where they are (few: a batch's zeros)
    let aside: Vec<(usize, f64)> = xs.iter().copied().enumerate().filter(|(_, x)| !(LOW..=HIGH).contains(x)).collect();
    for x in xs.iter_mut() {
        // (a value set aside gets a stand-in here, replaced below)
        *x = fast_pow(t, if (LOW..=HIGH).contains(x) { *x } else { 1.0 }, p);
    }
    for (i, x) in aside {
        if let Some(slot) = xs.get_mut(i) {
            *slot = x.powf(p);
        }
    }
}

/// Odd-symmetric, unbounded `curve` over a batch: `lin` below `knee` (of |v|), else `pow(base(|v|), p)` then `post`.
fn curve_batch(vs: &mut [f64], knee: f64, lin: impl Fn(f64) -> f64, base: impl Fn(f64) -> f64, p: f64, post: impl Fn(f64) -> f64) {
    let mut store = [0f64; BATCH];
    for vs in vs.chunks_mut(BATCH) {
        let b = store.get_mut(..vs.len()).unwrap_or_default();
        for (b, v) in b.iter_mut().zip(vs.iter()) {
            *b = base(v.abs());
        }
        pow_batch(b, p);
        for (v, b) in vs.iter_mut().zip(b.iter()) {
            let a = v.abs();
            let r = if a <= knee { lin(a) } else { post(*b) };
            *v = r.copysign(*v);
        }
    }
}

/// [`TableTransfer::decode`] over a batch (encoded → linear).
pub(super) fn decode_batch(t: TableTransfer, vs: &mut [f64]) {
    match t {
        // (the scalar forms' own tests: `<=` for sRGB, `<` for Rec. 2020; the knee value itself is linear there)
        TableTransfer::Srgb => curve_batch(vs, 0.04045, |a| a / 12.92, |a| (a + 0.055) / 1.055, 2.4, |p| p),
        TableTransfer::Gamma18 => curve_batch(vs, f64::NEG_INFINITY, |a| a, |a| a, 1.8, |p| p),
        TableTransfer::Gamma22 => curve_batch(vs, f64::NEG_INFINITY, |a| a, |a| a, 563.0 / 256.0, |p| p),
        TableTransfer::Rec2020 => curve_batch(vs, f64::from_bits(0.081f64.to_bits() - 1), |a| a / 4.5, |a| (a + 0.099) / 1.099, 1.0 / 0.45, |p| p),
    }
}

/// The sRGB curve over a batch (linear → encoded), odd-symmetric and unbounded.
pub(super) fn srgb_enc_batch(vs: &mut [f64]) {
    curve_batch(vs, 0.003_130_8, |a| a * 12.92, |a| a, 1.0 / 2.4, |p| 1.055 * p - 0.055);
}

/// One batch of a bake: for each grid point's ends `(at 0, at 1)`, the blend at Amount `k` (clamped to 0–1 when the
/// table clips), its curve back to linear, `back` to linear output and the sRGB curve, into `out` (a value that
/// isn't finite: 0). `pairs.len() == out.len() ≤ BATCH`.
pub(super) fn bake_batch(pairs: &[([f64; 3], [f64; 3])], out: &mut [[f32; 3]], k: f64, clip: bool, transfer: TableTransfer, back: &Mat3) {
    let n = pairs.len().min(out.len()).min(BATCH);
    let mut v = [[0f64; BATCH]; 3];
    for (c, ch) in v.iter_mut().enumerate() {
        for (s, (b, t)) in ch.iter_mut().zip(pairs) {
            let x = b[c] + (t[c] - b[c]) * k;
            *s = if clip { x.clamp(0.0, 1.0) } else { x };
        }
        if let Some(ch) = ch.get_mut(..n) {
            decode_batch(transfer, ch);
        }
    }
    let mut w = [[0f64; BATCH]; 3];
    {
        let [v0, v1, v2] = &v;
        let [w0, w1, w2] = &mut w;
        let to = w0.iter_mut().zip(w1.iter_mut()).zip(w2.iter_mut());
        for (((a, b), c), ((x, y), z)) in v0.iter().zip(v1).zip(v2).zip(to).take(n) {
            [*x, *y, *z] = back.apply([*a, *b, *c]);
        }
    }
    for ch in w.iter_mut() {
        if let Some(ch) = ch.get_mut(..n) {
            srgb_enc_batch(ch);
        }
    }
    let [w0, w1, w2] = &w;
    for (o, ((a, b), c)) in out.iter_mut().zip(w0.iter().zip(w1).zip(w2)).take(n) {
        *o = [*a, *b, *c].map(|x| {
            let e = x as f32;
            if e.is_finite() { e } else { 0.0 }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The batch power is `powf` to well within an `f32`'s last bit over the bases a bake meets, and exactly `powf`
    /// outside them (zero, tiny, huge, not finite).
    #[test]
    fn the_batch_power_matches_powf() {
        for p in [1.0 / 2.4, 2.4, 1.8, 563.0 / 256.0, 1.0 / 0.45] {
            let mut xs: Vec<f64> = (0..20_000).map(|i| 1e-6 + f64::from(i) * 4.1e-4).collect();
            xs.extend([0.0, 1e-300, 5e-324, 1e300, f64::INFINITY, f64::NAN, 1.0, f64::MIN_POSITIVE]);
            for chunk in xs.chunks(BATCH) {
                let mut got = chunk.to_vec();
                pow_batch(&mut got, p);
                for (x, g) in chunk.iter().zip(&got) {
                    let want = x.powf(p);
                    if (LOW..=HIGH).contains(x) {
                        assert!(((g - want) / want).abs() < 1e-14, "{x}^{p}: {g}, powf {want}");
                    } else {
                        assert!(g.to_bits() == want.to_bits() || (g.is_nan() && want.is_nan()), "{x}^{p}: {g}, powf {want}");
                    }
                }
            }
        }
    }

    /// A zero (or any value the fast form doesn't take) in a batch gets `powf` on its own: the batch's other values
    /// get the fast form's values, bit for bit what they get in a batch without it, wherever the zero is.
    #[test]
    fn a_zero_in_a_batch_leaves_the_rest_on_the_fast_form() {
        let p = 1.0 / 2.4;
        let clean: Vec<f64> = (0..BATCH).map(|i| 1e-4 + i as f64 * 3.7e-3).collect();
        let mut fast = clean.clone();
        pow_batch(&mut fast, p);
        let t = &*TABLES;
        for (x, g) in clean.iter().zip(&fast) {
            assert_eq!(g.to_bits(), fast_pow(t, *x, p).to_bits(), "{x}");
        }
        for at in [0, 17, BATCH - 1] {
            let mut xs = clean.clone();
            xs[at] = 0.0;
            pow_batch(&mut xs, p);
            assert_eq!(xs[at], 0.0);
            for (i, (g, f)) in xs.iter().zip(&fast).enumerate().filter(|(i, _)| *i != at) {
                assert_eq!(g.to_bits(), f.to_bits(), "value {i} with a zero at {at}: the fast form's");
            }
        }
    }

    /// The batch curves are the scalar ones (same branches at their knees, same sign handling) within `f64` noise.
    #[test]
    fn the_batch_curves_match_the_scalar_ones() {
        let vs: Vec<f64> = (-300..2400).map(|i| f64::from(i) * 7.3e-4).chain([0.04045, 0.081, 0.003_130_8, -0.0, 1.0]).collect();
        let near = |a: f64, b: f64| (a - b).abs() <= 1e-14 * a.abs().max(1e-300) || a == b;
        for t in [TableTransfer::Srgb, TableTransfer::Gamma18, TableTransfer::Gamma22, TableTransfer::Rec2020] {
            for chunk in vs.chunks(BATCH) {
                let mut got = chunk.to_vec();
                decode_batch(t, &mut got);
                for (v, g) in chunk.iter().zip(&got) {
                    assert!(near(t.decode(*v), *g), "{t:?} decode {v}: {g}, scalar {}", t.decode(*v));
                }
            }
        }
        for chunk in vs.chunks(BATCH) {
            let mut got = chunk.to_vec();
            srgb_enc_batch(&mut got);
            for (v, g) in chunk.iter().zip(&got) {
                assert!(near(super::super::srgb_enc(*v), *g), "sRGB encode {v}: {g}");
            }
        }
    }
}
