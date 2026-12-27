// Element-wise kernels (one thread per pixel, 1-D on a 2-D grid). Bindings: a, b, c (inputs), dst.
// P[0] = pixel count; further parameters per kernel. Each mirrors a CPU expression in
// `lightcraft_pipeline::local` (named in the comment).

fn rgb_a(i: u32) -> vec3<f32> {
    return vec3<f32>(a[3u * i], a[3u * i + 1u], a[3u * i + 2u]);
}

fn put_rgb(i: u32, v: vec3<f32>) {
    dst[3u * i] = v.x;
    dst[3u * i + 1u] = v.y;
    dst[3u * i + 2u] = v.z;
}

// `log_lum` of an RGB image.
@compute @workgroup_size(256)
fn log_lum_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    dst[i] = log_lum(rgb_a(i));
}

// The guide of luminance NR (`local::apply_luminance`): `log_lum` of the pixel clamped to black.
@compute @workgroup_size(256)
fn log_lum_pos_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    dst[i] = log_lum(max(rgb_a(i), vec3<f32>(0.0)));
}

// `dark_of`: the dark channel (dehaze).
@compute @workgroup_size(256)
fn dark_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let c = rgb_a(i);
    dst[i] = min(min(c.x, c.y), c.z);
}

// Guided filter input pair (p, p²).
@compute @workgroup_size(256)
fn guided_pre(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let p = a[i];
    dst[2u * i] = p;
    dst[2u * i + 1u] = p * p;
}

// Guided filter coefficients (a, b) from blurred (mean, corr). P[1] = eps.
@compute @workgroup_size(256)
fn guided_ab(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let m = a[2u * i];
    let c = a[2u * i + 1u];
    let v = max(c - m * m, 0.0);
    let k = v / (v + pf(1u));
    dst[2u * i] = k;
    dst[2u * i + 1u] = m - k * m;
}

// `q = a·p + b` (a: p, b: interleaved blurred coefficients).
@compute @workgroup_size(256)
fn guided_apply(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    dst[i] = b[2u * i] * a[i] + b[2u * i + 1u];
}

// `clamp_between` (`local::detail_free`): a clamped between b and c, in either order.
@compute @workgroup_size(256)
fn clamp_between_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let lo = min(b[i], c[i]);
    let hi = max(b[i], c[i]);
    let v = a[i];
    if (v < lo) {
        dst[i] = lo;
    } else if (v > hi) {
        dst[i] = hi;
    } else {
        dst[i] = v;
    }
}

// Cross guided filter (`masks::guided_cross`), a: guide, b: input. P[1] = 0: (guide, input);
// 1: (guide·input, guide²).
@compute @workgroup_size(256)
fn xguided_pre(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let gi = a[i];
    let p = b[i];
    if (pu(1u) == 0u) {
        dst[2u * i] = gi;
        dst[2u * i + 1u] = p;
    } else {
        dst[2u * i] = gi * p;
        dst[2u * i + 1u] = gi * gi;
    }
}

// Coefficients (a, b) from blurred means (a: guide, input) and correlations (b: guide·input,
// guide²). P[1] = eps.
@compute @workgroup_size(256)
fn xguided_ab(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let mi = a[2u * i];
    let mp = a[2u * i + 1u];
    let v = max(b[2u * i + 1u] - mi * mi, 0.0);
    let k = (b[2u * i] - mi * mp) / (v + pf(1u));
    dst[2u * i] = k;
    dst[2u * i + 1u] = mp - k * mi;
}

// q = clamp(a·guide + b, 0, 1) (a: guide, b: blurred coefficients, c: the input p), then
// P[1] = 0: max(p, q) (Auto Mask strokes); 1: p + (q − p)·P[2] (Refine Edges).
@compute @workgroup_size(256)
fn xguided_apply(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let q = clamp(b[2u * i] * a[i] + b[2u * i + 1u], 0.0, 1.0);
    if (pu(1u) == 0u) {
        dst[i] = max(c[i], q);
    } else {
        dst[i] = c[i] + (q - c[i]) * pf(2u);
    }
}

@compute @workgroup_size(256)
fn clamp_rgb_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i < pu(0u)) {
        put_rgb(i, max(rgb_a(i), vec3<f32>(0.0)));
    }
}

// Luminance NR (`local::apply_luminance`, `local::nr_lum_keep`): scale by 2^((f − l)·k·keep).
// a: image, b: log luminance of the clamped pixel l (`log_lum_pos_k`), c: filtered f.
// P[1] = k, P[2] = contrast in 0..=1.
// Contrast 0 keeps the whole residual. At 1 the knee is 0.04 stops and a residual past
// about 0.08 stops is left alone.
@compute @workgroup_size(256)
fn nr_lum(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let delta = c[i] - b[i];
    let contrast = pf(2u);
    var keep = 1.0;
    if (contrast != 0.0) {
        let knee = 0.04 + (1.0 - contrast) * 0.2;
        keep = 1.0 - clamp((abs(delta) - knee) / knee, 0.0, 1.0);
    }
    let d = delta * pf(1u) * keep;
    // (no gain where the signed luminance is at or below zero: process V19's signed samples)
    let c0 = rgb_a(i);
    put_rgb(i, select(c0, c0 * exp2(d), lum2020(c0) > 0.0));
}

// Chromaticity rgb / Y.
@compute @workgroup_size(256)
fn chroma_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let c0 = rgb_a(i);
    let y = max(lum2020(c0), 1e-6);
    put_rgb(i, vec3<f32>(c0.x / y, c0.y / y, c0.z / y));
}

// The luminance of the pixel, at least 0 (`local::chroma_plane`).
@compute @workgroup_size(256)
fn lum_pos_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    dst[i] = max(lum2020(rgb_a(i)), 0.0);
}

// `local::chroma_weigh` (process V37's local Moiré / Noise): rgb / Ŷ, none where Ŷ is 0.
// a: image, b: the blurred luminance Ŷ. The weight is `chroma_weight_k`.
@compute @workgroup_size(256)
fn chroma_weigh_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let around = b[i];
    put_rgb(i, select(vec3<f32>(0.0), rgb_a(i) / around, around > 0.0));
}

// `local::chroma_weight`: Y / Ŷ, none where Ŷ is 0. a: image, b: Ŷ.
@compute @workgroup_size(256)
fn chroma_weight_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let around = b[i];
    dst[i] = select(0.0, max(lum2020(rgb_a(i)), 0.0) / around, around > 0.0);
}

// `local::chroma_unweigh`: the weighted chromaticity (a: blurred `chroma_weigh_k`, b: blurred `chroma_weight_k`).
@compute @workgroup_size(256)
fn chroma_unweigh_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let wt = b[i];
    put_rgb(i, select(vec3<f32>(0.0), rgb_a(i) / wt, wt > 0.0));
}

// Colour NR: blend chromaticity towards its blur and re-apply luminance (a: image, b: chroma,
// c: blurred chroma). P[1] = t.
@compute @workgroup_size(256)
fn nr_col(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let yl = lum2020(rgb_a(i));
    let t = pf(1u);
    let c0 = vec3<f32>(b[3u * i], b[3u * i + 1u], b[3u * i + 2u]);
    let cb = vec3<f32>(c[3u * i], c[3u * i + 1u], c[3u * i + 2u]);
    put_rgb(i, max((c0 + (cb - c0) * t) * yl, vec3<f32>(0.0)));
}

// Every P[1]-th value of `a` (airlight sampling). P[0] = output count.
@compute @workgroup_size(256)
fn subsample(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    dst[i] = a[i * pu(1u)];
}

// `redeye::eye_pixel` (a: image). P[1] = width, P[2] = eye count, P[3] = the noise floor below which a red
// doesn't count (`redeye::above_noise`; 0: none), then EYE_WORDS per eye:
// cx, cy, r, darken, pet, has catchlight, catchlight x, y, r (output pixels).
@compute @workgroup_size(256)
fn redeye_k(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let w = pu(1u);
    let x = f32(i % w) + 0.5;
    let y = f32(i / w) + 0.5;
    var c = rgb_a(i);
    for (var e = 0u; e < pu(2u); e++) {
        let o = 4u + e * EYE_WORDS;
        let ex = x - pf(o);
        let ey = y - pf(o + 1u);
        let d = sqrt(ex * ex + ey * ey) / pf(o + 2u);
        var m = 1.0 - sstep(1.0, 1.35, d);
        if (pf(o + 4u) != 0.0) {
            m = 1.0 - sstep(0.95, 1.2, d);
        }
        let darken = pf(o + 3u);
        if (m > 0.0) {
            if (pf(o + 4u) != 0.0) {
                let k = min(lum2020(c), 0.04) * (1.0 - 0.85 * darken);
                c = c + (vec3<f32>(k) - c) * m;
            } else {
                let red = (c.x - max(c.y, c.z)) / max(c.x, 1e-6);
                let f = pf(3u);
                let a = m * sstep(0.25, 0.5, red) * select(1.0, sstep(0.25 * f, 0.5 * f, c.x), f > 0.0);
                let n = 0.5 * (c.y + c.z) * (1.0 - 0.9 * darken);
                c = c + (vec3<f32>(n) - c) * a;
            }
        }
        if (pf(o + 5u) != 0.0) {
            let lx = x - pf(o + 6u);
            let ly = y - pf(o + 7u);
            let dc = sqrt(lx * lx + ly * ly) / pf(o + 8u);
            let mc = 1.0 - sstep(0.5, 1.0, dc);
            if (mc > 0.0) {
                c = c + (vec3<f32>(0.9) - c) * mc;
            }
        }
    }
    put_rgb(i, c);
}

// Defringe, first step (`optics::defringe`): OkLab of the clamped colour (a: image) → dst
// (lightness, a, b interleaved).
@compute @workgroup_size(256)
fn fringe_lab(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    put_rgb(i, oklab(max(rgb_a(i), vec3<f32>(0.0))));
}

// `optics::hue_weight`: membership of hue h (deg) in [lo, hi] with 8° shoulders.
fn hue_weight(h: f32, lo: f32, hi: f32) -> f32 {
    let mid = (lo + hi) / 2.0;
    let half = (hi - lo) / 2.0;
    var d = abs(h - mid) % 360.0;
    if (d > 180.0) {
        d = 360.0 - d;
    }
    return 1.0 - sstep(half, half + 8.0, d);
}

// Defringe, last step: desaturate fringe colours at edges (a: OkLab, b / c: lightness min / max
// around each pixel; dst: the image, written only where it changes, so it starts as a copy).
// P[1..7] = purple lo, hi, green lo, hi, purple strength, green strength.
@compute @workgroup_size(256)
fn fringe_apply(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    let edge = sstep(0.08, 0.25, c[i] - b[i]);
    if (edge <= 0.0) {
        return;
    }
    let lab = rgb_a(i);
    let ch = sqrt(lab.y * lab.y + lab.z * lab.z);
    let chroma_w = sstep(0.015, 0.05, ch);
    if (chroma_w <= 0.0) {
        return;
    }
    let hue = rem_euclid(degrees(atan2(lab.z, lab.y)), 360.0);
    let k = max(pf(5u) * hue_weight(hue, pf(1u), pf(2u)), pf(6u) * hue_weight(hue, pf(3u), pf(4u))) * edge * chroma_w;
    if (k <= 0.0) {
        return;
    }
    let f = 1.0 - min(k, 1.0);
    put_rgb(i, max(oklab_inv(vec3<f32>(lab.x, lab.y * f, lab.z * f)), vec3<f32>(0.0)));
}
