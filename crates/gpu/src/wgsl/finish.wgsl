// The per-pixel stage: a straight port of `lightcraft_pipeline::finish` (keep in step with it).
// Bindings: img (rgb, pre-exposure), log_l, base, clar, tex, dark (legacy dark plane or V30's and V58's
// interleaved haze coefficients), masks (NMASK planes, then chromaticity when HAS_CHROMA), aux
// (tone LUT | chroma curve | sRGB LUT | curve LUTs | mask terms | mask Point Color | mask grade table |
// mask local-Curve slots and tables | light operators | profile tables | haze compensation | grain tables), out
// (packed RGBA8 or three words per pixel for a deep render, see `F_DEEP`).

// `lightcraft_pipeline::finish::PAINT_LEVEL`: where a painted corner settles, as a fraction of white.
const PAINT_LEVEL: f32 = 0.08;

// `finish::KEEP_SAT`, `KEEP_LUMA`, `TONE_LOSS` and `OUTPUT_LOSS` (process V52).
const KEEP_SAT_FROM: f32 = 0.5;
const KEEP_SAT_FULL: f32 = 0.9;
const KEEP_LUMA_FROM: f32 = 0.7;
const KEEP_LUMA_NONE: f32 = 1.0;
// `finish::HUE_BLUE`
const HUE_BLUE_FROM: f32 = 0.0;
const HUE_BLUE_NONE: f32 = 0.3;
// `finish::HUE_NEGATIVE`
const HUE_NEGATIVE_FROM: f32 = 0.0;
const HUE_NEGATIVE_NONE: f32 = 0.15;
const TONE_LOSS: f32 = 0.3;
const OUTPUT_LOSS: f32 = 0.3;

// `finish::keep_sat`: how much of `c`'s saturation `fit_peak` and `fit_peak_hue` keep.
fn keep_sat(c: vec3<f32>) -> f32 {
    let mx = max(c.x, max(c.y, c.z));
    return sstep(KEEP_SAT_FROM, KEEP_SAT_FULL, clamp((mx - min(c.x, min(c.y, c.z))) / max(mx, 1e-6), 0.0, 1.0));
}

// `finish::tone_keep_weight`: the share of `TONE_LOSS` the tone step may take.
fn tone_keep_weight(o: f32, peak: f32) -> f32 {
    return 1.0 - sstep(KEEP_LUMA_FROM, KEEP_LUMA_NONE, o / peak);
}

// `finish::kept_luminance`: at least `ys`, losing at most about the share `budget` of `y`.
fn kept_luminance(y: f32, ys: f32, budget: f32) -> f32 {
    let d = y - ys;
    let b = budget * y;
    if (b <= 1e-9 || d <= 1e-9) {
        return y;
    }
    return y - d * b / sqrt(d * d + b * b);
}

// `finish::pale_at_peak`: V48's desaturation towards the luminance `y`.
fn pale_at_peak(c: vec3<f32>, mx: f32, y: f32, peak: f32) -> vec3<f32> {
    let t = clamp((mx - peak) / max(mx - y, 1e-6), 0.0, 1.0);
    return c + (vec3<f32>(y) - c) * t;
}

// `finish::fit_peak` (the output map): `c` with its brightest channel brought to `peak`; `y0`: its luminance,
// `luma`: the weights of its space.
fn fit_peak(c: vec3<f32>, luma: vec3<f32>, y0: f32, peak: f32) -> vec3<f32> {
    let mx = max(c.x, max(c.y, c.z));
    if (!(mx > peak)) {
        return c;
    }
    let y = clamp(y0, 0.0, peak);
    let pale = pale_at_peak(c, mx, y, peak);
    let scale = peak / mx;
    let ys = dot(luma, c) * scale;
    let w = straight_share(y, ys, kept_luminance(y, ys, OUTPUT_LOSS), peak) * keep_sat(c);
    return pale + (c * scale - pale) * w;
}

// `finish::straight_share`: how far from V48's colour to the scaled one the luminance is `target_y`.
fn straight_share(y: f32, ys: f32, target_y: f32, peak: f32) -> f32 {
    if (y - ys > 1e-6 * peak) {
        return (y - target_y) / (y - ys);
    }
    return 0.0;
}

// The point `u` of the way from the cube-rooted LMS `lms` to white, in linear Rec.2020.
fn hue_path(lms: vec3<f32>, u: f32) -> vec3<f32> {
    let q = lms + (vec3<f32>(1.0) - lms) * u;
    return mul3(OK_FROM_LMS, q * q * q);
}

// `finish::hue_held`: `c`'s OkLab hue at a brightest channel of 1 and the luminance `target_y`.
fn hue_held(c: vec3<f32>, target_y: f32) -> vec3<f32> {
    let l = mul3(OK_TO_LMS, c);
    let lms = vec3<f32>(cbrt(l.x), cbrt(l.y), cbrt(l.z));
    var lo = 0.0;
    var hi = 1.0;
    for (var i = 0u; i < 14u; i++) {
        let u = 0.5 * (lo + hi);
        let p = hue_path(lms, u);
        if (lum2020(p) < target_y * max(p.x, max(p.y, p.z))) {
            lo = u;
        } else {
            hi = u;
        }
    }
    let p = hue_path(lms, 0.5 * (lo + hi));
    return p * (1.0 / max(p.x, max(p.y, p.z)));
}

// `finish::fit_peak_hue` (the tone step): the same on a constant-OkLab-hue path, blues on the straight one.
fn fit_peak_hue(c: vec3<f32>, y0: f32, peak: f32, ks: f32) -> vec3<f32> {
    let mx = max(c.x, max(c.y, c.z));
    if (!(mx > peak)) {
        return c;
    }
    let y = clamp(y0, 0.0, peak);
    let pale = pale_at_peak(c, mx, y, peak);
    if (ks <= 0.0) {
        return pale;
    }
    let ys = lum2020(c) * (peak / mx);
    // (V48's own luminance, never under `ys`)
    let yp = lum2020(pale);
    let target_y = kept_luminance(yp, ys, TONE_LOSS * tone_keep_weight(yp, peak));
    var point = pale + (c * (peak / mx) - pale) * straight_share(yp, ys, target_y, peak);
    // (0 when blue isn't the brightest channel)
    var hw = 1.0 - sstep(HUE_BLUE_FROM, HUE_BLUE_NONE, max(c.z - max(c.x, c.y), 0.0) / mx);
    hw *= 1.0 - sstep(HUE_NEGATIVE_FROM, HUE_NEGATIVE_NONE, max(-min(c.x, min(c.y, c.z)), 0.0) / mx);
    if (hw > 0.0) {
        let held = hue_held(c / mx, lum2020(point) / peak) * peak;
        point = point + (held - point) * hw;
    }
    return pale + (point - pale) * ks;
}

// `proraw::tone_eval`: the tone table at `aux` offset `o` (linear below its first entry).
fn tone_at(o: u32, y: f32) -> f32 {
    if (y <= 0.0) {
        return 0.0;
    }
    let ev = log2(y / GREY);
    let f = clamp((ev - TONE_MIN_EV) / (TONE_MAX_EV - TONE_MIN_EV), 0.0, 1.0) * f32(TONE_N - 1u);
    let i = min(u32(f), TONE_N - 2u);
    let t = f - f32(i);
    let v = aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * t;
    if (ev < TONE_MIN_EV) {
        return v * (y / (GREY * TONE_MIN_GAIN));
    }
    return v;
}

fn tone_apply(y: f32) -> f32 {
    return tone_at(0u, y);
}

// `finish::roll_off`: `d`, whose largest channel is `top`, brought under white from `knee` on with its channel ratios kept.
fn roll_off(d: vec3<f32>, top: f32, knee: f32) -> vec3<f32> {
    if (top <= knee) {
        return d;
    }
    let over = top - knee;
    let room = 1.0 - knee;
    return d * ((knee + room * over / (over + room)) / top);
}

// The camera chroma curve follows the tone LUT in `aux` (`ToneMap::chroma_scale`).
fn chroma_scale(o: f32) -> f32 {
    let f = clamp(o, 0.0, 1.0) * f32(CHROMA_N - 1u);
    let i = min(u32(f), CHROMA_N - 2u);
    let t = f - f32(i);
    let a = aux[TONE_N + i];
    let b = aux[TONE_N + i + 1u];
    if (a == b) {
        return a;
    }
    return a + (b - a) * t;
}

// `finish::chroma_envelope`: bounds from each node, and from where q' = rise on a rising interval.
fn chroma_envelope(fit: f32, x: f32, p: f32, rise: f32, fall: f32) -> f32 {
    var q = fit;
    var prev = 0.0;
    for (var j = 0u; j < CHROMA_N; j++) {
        let t = f32(j);
        let k = aux[TONE_N + j];
        if (x > t) {
            q = min(q, max(t * k + (x - t) * rise, x * k));
        } else if (t < p) {
            q = min(q, max(t * k + (t - x) * fall, (p - x) * (t * k) / (p - t)));
        }
        let delta = k - prev;
        if (j > 0u && delta > 0.0 && x > t - 1.0) {
            let u = (k + t * delta - rise) / (2.0 * delta);
            if (u > 0.0 && u < 1.0 && x >= t - u) {
                q = min(q, (t - u) * (k - u * delta) + (x - (t - u)) * rise);
            }
        }
        prev = k;
    }
    return q;
}

// `finish::monotone_chroma`: the camera chroma bounded along the colour ray.
fn monotone_chroma(ray: vec3<f32>, o: f32, peak: f32) -> vec3<f32> {
    let s = mul3(mat_at(F_CHROMA_REF_M), ray);
    let rise = 1.0 / max(-min(s.x, min(s.y, s.z)), 1e-9);
    let fall = 1.0 / max(max(s.x, max(s.y, s.z)), 1e-9);
    let n = f32(CHROMA_N - 1u);
    let x = o * n;
    // Preserve small endpoint scales, including the constant HDR extension.
    let i = min(u32(min(x, n)), CHROMA_N - 2u);
    let f = min(x, n) - f32(i);
    var q = x * ((1.0 - f) * aux[TONE_N + i] + f * aux[TONE_N + i + 1u]);
    let bounded = rise < pf(F_CHROMA_NEED) || fall < pf(F_CHROMA_NEED + 1u);
    if (bounded) {
        q = chroma_envelope(q, x, peak * n, rise, fall);
    }
    if (pu(F_KEEP_SAT) == 0u) {
        let top = max(ray.x, max(ray.y, ray.z));
        q = min(q, max(peak - o, 0.0) * n / max(top, 1e-9));
        return vec3<f32>(o) + ray * (q / n);
    }
    // (with no saturation kept, `fit_peak_hue` gives the colour of the q limit above)
    let d = vec3<f32>(o) + ray * (q / n);
    return fit_peak_hue(d, o, peak, keep_sat(vec3<f32>(1.0) + ray));
}

fn encode_srgb(v: f32) -> f32 {
    let o = pu(F_SRGB_OFF);
    let f = clamp(v, 0.0, 1.0) * f32(SRGB_N);
    let i = min(u32(f), SRGB_N - 1u);
    let t = f - f32(i);
    return aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * t;
}

// `linear_to_srgb`: the exact sRGB curve, unbounded above 1 (deep renders encode with it).
fn srgb_exact(v: f32) -> f32 {
    if (v <= 0.0031308) {
        return v * 12.92;
    }
    return 1.055 * pow(v, 1.0 / 2.4) - 0.055;
}

// `srgb_to_linear`.
fn srgb_linear(v: f32) -> f32 {
    if (v <= 0.04045) {
        return v / 12.92;
    }
    return pow((v + 0.055) / 1.055, 2.4);
}

// The curve table at `o` in `aux` (`Lut1::eval`). Above SDR white (an HDR render) a curve
// continues with slope 1 from its end point.
fn curve_at(o: u32, x: f32) -> f32 {
    let f = clamp(x, 0.0, 1.0) * f32(CURVE_N - 1u);
    let i = min(u32(f), CURVE_N - 2u);
    let t = f - f32(i);
    let v = aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * t;
    if (x > 1.0 && pf(F_PEAK) > 1.0) {
        return v + (x - 1.0);
    }
    return v;
}

fn curve(ch: u32, x: f32) -> f32 {
    return curve_at(pu(F_CURVE_OFF) + ch * CURVE_N, x);
}

// Channel `ch` of mask `m`'s local Curve (of `nm` masks) on the encoded value `v`, `a` of the way
// (`finish::apply_local_curve`): a channel without a table keeps its value, one with a table starts
// from the range the table covers (an SDR render's 0..1).
fn local_curve(m: u32, ch: u32, v: f32, a: f32, nm: u32) -> f32 {
    let slots = pu(F_LCURVE_OFF);
    let slot = aux[slots + m * 3u + ch];
    if (slot < 0.0) {
        return v;
    }
    let from_v = select(clamp(v, 0.0, 1.0), max(v, 0.0), pf(F_PEAK) > 1.0);
    return from_v + (curve_at(slots + (nm * 3u) + u32(slot) * CURVE_N, from_v) - from_v) * a;
}

// Process V4's calibrated Contrast, Blacks (`lightcraft_pipeline::light_v3`): operator `k`'s
// table (linear output over encoded v) at v (`Operator::eval`).
fn light_eval(k: u32, v: f32) -> f32 {
    let o = pu(F_LIGHT_OFF) + k * LIGHT_N;
    let f = clamp(v, 0.0, 1.0) * f32(LIGHT_N - 1u);
    let i = min(u32(f), LIGHT_N - 2u);
    let t = f - f32(i);
    return aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * t;
}

// `Operator::channel`: one linear value; above 1 unchanged, below 0 shifted by F(0).
fn light_channel(k: u32, x: f32) -> f32 {
    if (x > 1.0) {
        return x;
    }
    if (x < 0.0) {
        return aux[pu(F_LIGHT_OFF) + k * LIGHT_N] + x;
    }
    if (pu(F_DEEP) != 0u) {
        return light_eval(k, srgb_exact(x));
    }
    return light_eval(k, encode_srgb(x));
}

// `FrameRange::highlights` (process V22): Highlights scaled by the frame's tonal range HS_RANGE_LO..HS_RANGE_HI.
fn hs_range_highlights(hh: f32, base: f32) -> f32 {
    if (hh == 0.0) {
        return 0.0;
    }
    let span = clamp(pf(F_HS_RANGE_HI) - pf(F_HS_RANGE_LO), 0.1, HS_H_SPAN_MAX);
    let amp = max(HS_H_AMP * pow(span / HS_H_SPAN, HS_H_POW), HS_H_AMP_MIN);
    let low = -1.0 - HS_H_REACH * max(span - HS_H_SPAN, 0.0);
    return hh * amp * sstep(low, 2.8, base);
}

// `default_tone::rgb_tone`: the base tone on the largest and smallest linear ProPhoto channel, the middle
// channel keeping its place between them (process V22 with the fitted default curve).
fn rgb_tone(c: vec3<f32>) -> vec3<f32> {
    let p = max(mul3(PRO_FROM_2020, c), vec3<f32>(0.0));
    let a = max(p.x, max(p.y, p.z));
    let b = min(p.x, min(p.y, p.z));
    let fa = tone_apply(a);
    let fb = tone_apply(b);
    var o = vec3<f32>(fa);
    if (a > b) {
        o = vec3<f32>(fb) + vec3<f32>(fa - fb) * (p - vec3<f32>(b)) / (a - b);
    }
    return mul3(PRO_TO_2020, o);
}

// `vibrance_stage::VibranceStage::apply`: process V41's Vibrance on the scene's light.
fn vibrance_stage(c: vec3<f32>) -> vec3<f32> {
    let gain = pf(F_VSTAGE_GAIN);
    let p = max(mul3(PRO_FROM_2020, c), vec3<f32>(0.0)) * gain;
    let hi = max(p.x, max(p.y, p.z));
    let lo = min(p.x, min(p.y, p.z));
    let span = hi - lo;
    if (!(span > 0.0 && hi <= 3.4e38)) {
        return c;
    }
    let s = span / hi;
    let v = pf(F_VSTAGE);
    var s1 = 0.0;
    var hi1 = 0.0;
    if (v > 0.0) {
        var h = 0.0;
        if (p.x == hi) {
            h = 60.0 * (p.y - p.z) / span;
        } else if (p.y == hi) {
            h = 120.0 + 60.0 * (p.z - p.x) / span;
        } else {
            h = 240.0 + 60.0 * (p.x - p.y) / span;
        }
        if (h < 0.0) {
            h += 360.0;
        }
        let skin = select(max((h - 285.0) / 75.0, 0.0), min((45.0 - h) / 15.0, 1.0), h < 45.0);
        let dark = 1.0 - min(hi / 0.075, 1.0);
        let share = 1.0 - skin * (1.0 - s * s) * (1.0 - 0.52 * v);
        let k = 0.85 * v * (1.0 - dark * dark) * share * max(1.0 - lo, 0.0);
        s1 = s / (1.0 - k * (1.0 - s));
        hi1 = hi * (1.0 + 0.75 * k * s * (1.0 - s) * max(1.0 - 0.75 * hi, 0.0));
    } else {
        s1 = s * (1.0 - pf(F_VSTAGE_FADE) * (1.0 - 0.38 * s - 0.28 * s * s));
        let t = 0.02 / max(hi, 1e-9);
        let stops = -2.9 * pf(F_VSTAGE_DARKEN) * s * (1.0 - 0.9 * s) * (1.0 - 0.95 * min(hi, 1.0)) / (1.0 + t * t);
        hi1 = hi * exp2(stops);
    }
    let q = hi1 * (vec3<f32>(1.0) - s1 * ((vec3<f32>(hi) - p) / span));
    return mul3(PRO_TO_2020, q / gain);
}

// `Operator::luminance`: scaled by F of the ProPhoto luminance over it.
fn light_lum(k: u32, p: vec3<f32>) -> vec3<f32> {
    let y = PRO_Y.x * p.x + PRO_Y.y * p.y + PRO_Y.z * p.z;
    if (!(y > 1e-6) || y > 1.0) {
        return p;
    }
    return p * (light_channel(k, y) / y);
}

// `LightOps::apply`: linear Rec.2020 → ProPhoto, the operators in order, back.
fn light_ops(d: vec3<f32>) -> vec3<f32> {
    var p = mul3(PRO_FROM_2020, d);
    let n = min(pu(F_LIGHT_OPS), 2u);
    for (var k = 0u; k < n; k++) {
        let mode = pu(F_LIGHT_MODE + k);
        if (mode == 0u) {
            p = vec3<f32>(light_channel(k, p.x), light_channel(k, p.y), light_channel(k, p.z));
        } else if (mode == 1u) {
            p = light_lum(k, p);
        } else if (mode == 3u) {
            // hue preserving: F of the largest and smallest channel, the middle one keeps its place between them
            let hi = max(p.x, max(p.y, p.z));
            let lo = min(p.x, min(p.y, p.z));
            let fa = light_channel(k, hi);
            let fb = light_channel(k, lo);
            var o = vec3<f32>(fa);
            if (hi > lo) {
                o = vec3<f32>(fb) + vec3<f32>(fa - fb) * (p - vec3<f32>(lo)) / (hi - lo);
            }
            p = o;
        } else {
            let a = vec3<f32>(light_channel(k, p.x), light_channel(k, p.y), light_channel(k, p.z));
            let b = light_lum(k, p);
            let w = pf(F_LIGHT_W + k);
            p = vec3<f32>(w * a.x + (1.0 - w) * b.x, w * a.y + (1.0 - w) * b.y, w * a.z + (1.0 - w) * b.z);
        }
    }
    return mul3(PRO_TO_2020, p);
}

// `mixer_stage::level`: the lower and upper of three keys around `x` and the upper's weight, clamped.
struct CLevel {
    a: u32,
    b: u32,
    f: f32,
}

fn mstage_level(k: vec3<f32>, x: f32) -> CLevel {
    if (x <= k.x) {
        return CLevel(0u, 0u, 0.0);
    }
    if (x <= k.y) {
        return CLevel(0u, 1u, (x - k.x) / (k.y - k.x));
    }
    if (x <= k.z) {
        return CLevel(1u, 2u, (x - k.y) / (k.z - k.y));
    }
    return CLevel(2u, 2u, 0.0);
}

// `MixerStage::look`, with the level keys at `keys` (9 chroma by lightness level, then 3 lightness) and the table
// after them: (hue shift, chroma factor, lightness change).
fn mstage_look(keys: u32, l: f32, c: f32, h: f32) -> vec3<f32> {
    let t = keys + 12u;
    let hd = ((h * 57.29577951308232) % 360.0 + 360.0) % 360.0 / 5.0;
    let i0 = u32(hd) % 72u;
    let i1 = (i0 + 1u) % 72u;
    let fh = hd - floor(hd);
    let lb = mstage_level(vec3<f32>(aux[keys + 9u], aux[keys + 10u], aux[keys + 11u]), l);
    var r = array<vec3<f32>, 2>(vec3<f32>(0.0), vec3<f32>(0.0));
    for (var j = 0u; j < 2u; j++) {
        let m = select(lb.a, lb.b, j == 1u);
        let ck = vec3<f32>(aux[keys + 3u * m], aux[keys + 3u * m + 1u], aux[keys + 3u * m + 2u]);
        let cb = mstage_level(ck, c);
        var v = vec3<f32>(0.0);
        for (var o = 0u; o < 3u; o++) {
            let r0 = t + ((m * 3u + cb.a) * 3u + o) * 72u;
            let r1 = t + ((m * 3u + cb.b) * 3u + o) * 72u;
            let a = aux[r0 + i0] * (1.0 - fh) + aux[r0 + i1] * fh;
            let b = aux[r1 + i0] * (1.0 - fh) + aux[r1 + i1] * fh;
            v[o] = a * (1.0 - cb.f) + b * cb.f;
        }
        if (c < ck.x) {
            v.z *= max(c / ck.x, 0.0);
        }
        r[j] = v;
    }
    return r[0] * (1.0 - lb.f) + r[1] * lb.f;
}

// `MixerStage::apply`: the colour mixer, through OkLCh.
fn mixer_stage(d: vec3<f32>, offset: u32) -> vec3<f32> {
    let lab = oklab(d);
    let l = lab.x;
    let c = sqrt(lab.y * lab.y + lab.z * lab.z);
    // atan2(0, 0) is undefined in WGSL; the CPU's gives 0
    let h = select(atan2(lab.z, lab.y), 0.0, c == 0.0);
    let r = mstage_look(offset, l, c, h);
    let h2 = h + r.x;
    let c2 = c * r.y;
    return oklab_inv(vec3<f32>(max(l + r.z, 0.0), c2 * cos(h2), c2 * sin(h2)));
}

// A table of process V18's curve stage (`Lut1::eval`) at offset `o` in `aux`.
fn stage_lut(o: u32, x: f32) -> f32 {
    let f = clamp(x, 0.0, 1.0) * f32(CURVE_N - 1u);
    let i = min(u32(f), CURVE_N - 2u);
    let t = f - f32(i);
    return aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * t;
}

// `curve_stage::hue_preserving`: the table at `o` on the largest and smallest channel of `e`, the middle one keeping
// its place between them in linear light (`pc`). Linear, in [0, 1].
fn stage_hue_preserving(o: u32, e: vec3<f32>, pc: vec3<f32>, hi: u32, lo: u32) -> vec3<f32> {
    let la = srgb_linear(stage_lut(o, e[hi]));
    let lb = srgb_linear(stage_lut(o, e[lo]));
    let pa = pc[hi];
    let pb = pc[lo];
    var out = vec3<f32>(0.0);
    for (var k = 0u; k < 3u; k++) {
        var t = 1.0;
        if (pa > pb) {
            t = (pc[k] - pb) / (pa - pb);
        }
        out[k] = clamp(lb + (la - lb) * t, 0.0, 1.0);
    }
    return out;
}

// `CurveStage::apply`: the base table on the largest and smallest channel of sRGB-encoded linear ProPhoto, the
// middle one keeping its place between them in linear light, then the red, green and blue curves per channel. Above white
// and below black each channel keeps slope 1.
fn curve_stage(d: vec3<f32>) -> vec3<f32> {
    let p = mul3(PRO_FROM_2020, d);
    var pc = clamp(p, vec3<f32>(0.0), vec3<f32>(1.0));
    var e = vec3<f32>(srgb_exact(pc.x), srgb_exact(pc.y), srgb_exact(pc.z));
    var hi = 0u;
    var lo = 0u;
    for (var k = 1u; k < 3u; k++) {
        if (e[k] > e[hi]) {
            hi = k;
        }
        if (e[k] < e[lo]) {
            lo = k;
        }
    }
    let off = pu(F_STAGE_OFF);
    let base = stage_hue_preserving(off + 3u * CURVE_N, e, pc, hi, lo);
    var curved = vec3<f32>(0.0);
    for (var k = 0u; k < 3u; k++) {
        curved[k] = stage_lut(off + k * CURVE_N, srgb_exact(base[k]));
    }
    var q = vec3<f32>(0.0);
    for (var k = 0u; k < 3u; k++) {
        q[k] = srgb_linear(clamp(curved[k], 0.0, 1.0));
    }
    let rs = pf(F_STAGE_REFINE);
    if (rs < 1.0) {
        // the saturation back towards the input's after Whites, at the curves' luminance
        var reference = e;
        if (pu(F_STAGE_WHITES) != 0u) {
            let w = stage_hue_preserving(off + 4u * CURVE_N, e, pc, hi, lo);
            reference = vec3<f32>(srgb_exact(w.x), srgb_exact(w.y), srgb_exact(w.z));
        }
        let rr = refine_saturation(reference, curved, rs);
        var r = vec3<f32>(0.0);
        for (var k = 0u; k < 3u; k++) {
            r[k] = srgb_linear(clamp(rr[k], 0.0, 1.0));
        }
        let yq = dot(q, PRO_Y);
        let yr = dot(r, PRO_Y);
        q = r;
        if (yr > 1e-6) {
            q = r * (yq / yr);
        }
    }
    for (var k = 0u; k < 3u; k++) {
        q[k] += max(p[k] - 1.0, 0.0) + min(p[k], 0.0);
    }
    return mul3(PRO_TO_2020, q);
}

// `proraw::tone_rgb`: the table at `o` on linear ProPhoto `p`, hue-preserving (the largest and
// smallest channel go through it, the middle one keeps its relative position between them).
fn tone_rgb_at(o: u32, p: vec3<f32>) -> vec3<f32> {
    let hi = max(p.x, max(p.y, p.z));
    let lo = min(p.x, min(p.y, p.z));
    let th = tone_at(o, hi);
    let tl = tone_at(o, lo);
    var q = vec3<f32>(th);
    if (hi - lo > 1e-9) {
        q = tl + (th - tl) * (p - lo) / (hi - lo);
    }
    return q;
}

// `proraw::tone_wb`: Whites / Blacks, hue-preserving moved towards a luminance gain by `ratio`.
fn tone_wb_at(o: u32, ratio: f32, p: vec3<f32>) -> vec3<f32> {
    let curve = tone_rgb_at(o, p);
    if (ratio == 0.0) {
        return curve;
    }
    let y = dot(p, PRO_Y);
    var k = 0.0;
    if (y > 1e-9) {
        k = tone_at(o, y) / y;
    }
    return curve + ratio * (p * k - curve);
}

// `proraw::lr_knot` on the table at field offset `off`.
fn lr_knot(off: u32, l: f32) -> f32 {
    let f = clamp((l - LR_K0) / LR_KSTEP, 0.0, f32(LR_KN - 1u));
    let i = min(u32(f), LR_KN - 2u);
    let t = f - f32(i);
    return pf(off + i) + (pf(off + i + 1u) - pf(off + i)) * t;
}

// `proraw::LrHs::gain`: log2 gain of a pixel at display log luminance `l` in a neighbourhood at `ctx`.
fn lr_hs_gain(l: f32, ctx: f32) -> f32 {
    var o = l;
    let kh = pf(F_LR_HL);
    if (kh != 0.0) {
        o += kh * lr_knot(F_LR_HL_TAB, l + pf(F_LR_HL_ALPHA) * (ctx - l));
    }
    let ks = pf(F_LR_SH);
    if (ks != 0.0) {
        o += ks * lr_knot(F_LR_SH_TAB, l + pf(F_LR_SH_ALPHA) * (ctx - l));
    }
    return min(o, max(l, 0.0)) - l;
}

// `ProRawMap::apply_rgb_hs`: in linear ProPhoto RGB, hue-preserving; Lightroom's stages when Whites /
// Blacks are set, with Highlights / Shadows between the base operator and them (`F_TONE_HS_IN`) for
// a neighbourhood at display log luminance `ctx`.
fn proraw_rgb(c: vec3<f32>, ctx: f32) -> vec3<f32> {
    let p = mul3(PRO_FROM_2020, c);
    var q = vec3<f32>(0.0);
    if (pu(F_TONE_STAGED) != 0u) {
        q = tone_rgb_at(pu(F_TONE_PRE_OFF), p);
        if (pu(F_TONE_HS_IN) != 0u) {
            let shown = tone_rgb_at(pu(F_TONE_PROF_OFF), q);
            let yd = dot(shown, PRO_Y);
            if (yd > 1e-9) {
                let k = lr_hs_gain(log2(max(yd, 1e-6)), ctx);
                if (k != 0.0) {
                    let at = tone_at(pu(F_TONE_PROFINV_OFF), yd);
                    if (at > 1e-12) {
                        q = q * (tone_at(pu(F_TONE_PROFINV_OFF), yd * exp2(k)) / at);
                    }
                }
            }
        }
        if (pu(F_TONE_WH) != 0u) {
            q = tone_wb_at(pu(F_TONE_WH_OFF), pf(F_TONE_KW), q);
        }
        if (pu(F_TONE_BK) != 0u) {
            q = tone_wb_at(pu(F_TONE_BK_OFF), pf(F_TONE_KB), q);
        }
        q = tone_rgb_at(pu(F_TONE_POST_OFF), q);
    } else {
        q = tone_rgb_at(0u, p);
    }
    return mul3(PRO_TO_2020, q);
}

// `ProRawMap::apply_hdr`: an HDR render's highlights lifted past white by the luminance ratio, the
// colour pulled towards its luminance where a channel would pass the peak.
fn proraw_hdr(c: vec3<f32>, d0: vec3<f32>) -> vec3<f32> {
    let peak = pf(F_PEAK);
    let up = tone_at(pu(F_TONE_HDR_OFF), lum2020(c));
    if (up <= 0.0) {
        return d0;
    }
    let o = lum2020(d0);
    let lifted = min(o + up, peak);
    var d = vec3<f32>(lifted);
    if (o > 1e-9) {
        d = d0 * lifted / o;
    }
    let mx = max(d.x, max(d.y, d.z));
    if (mx > peak) {
        let t = clamp((mx - peak) / max(mx - lifted, 1e-6), 0.0, 1.0);
        d = d + (lifted - d) * t;
    }
    return d;
}

// `finish::proraw_tone`: Apple ProRAW's tone in Lightroom's chain on scene-linear `c`, with its
// Highlights / Shadows read at the neighbourhood `base` (log2 over grey after exposure).
fn proraw_tone(c: vec3<f32>, base: f32) -> vec3<f32> {
    var d = vec3<f32>(0.0);
    if (pu(F_LR_HS) == 0u) {
        d = proraw_rgb(c, 0.0);
    } else {
        var cx = 0.0;
        if (pu(F_TONE_HS_IN) != 0u) {
            cx = tone_at(pu(F_TONE_CTX_OFF), GREY * exp2(base));
        } else {
            cx = tone_apply(GREY * exp2(base));
        }
        let ctx = log2(max(cx, 1e-6));
        d = proraw_rgb(c, ctx);
        if (pu(F_TONE_HS_IN) == 0u) {
            let k = lr_hs_gain(log2(max(lum2020(d), 1e-6)), ctx);
            if (k != 0.0) {
                d = d * exp2(k);
            }
        }
        if (pu(F_TONE_CON) != 0u) {
            d = mul3(PRO_TO_2020, tone_rgb_at(pu(F_TONE_CON_OFF), mul3(PRO_FROM_2020, d)));
        }
    }
    if (pu(F_TONE_HDR) != 0u) {
        d = proraw_hdr(c, d);
    }
    return d;
}

fn band_weights(h: f32) -> array<f32, 8> {
    var w: array<f32, 8>;
    for (var i = 0u; i < 8u; i++) {
        let a = pf(F_BANDH + i);
        let b = pf(F_BANDH + (i + 1u) % 8u);
        let span = rem_euclid(wrap_angle(b - a), TAU);
        let d = rem_euclid(wrap_angle(h - a), TAU);
        if (d <= span) {
            let t = d / span;
            let s = 0.5 - 0.5 * cos(t * PI);
            w[i] += 1.0 - s;
            w[(i + 1u) % 8u] += s;
            break;
        }
    }
    return w;
}

// `PointK::apply` for the sample `v` (`PointK::words`: OkLCh in, OkLCh out).
fn point_apply(v: array<f32, POINT_WORDS>, lch: vec3<f32>) -> vec3<f32> {
    let sl = v[0];
    let sc = v[1];
    let sh = v[2];
    let var_k = v[6];
    let wh_ = v[7];
    let wc_ = v[8];
    let wl_ = v[9];
    var l = lch.x;
    var c = lch.y;
    var h = lch.z;
    var wh = 1.0;
    if (sc >= 0.02) {
        wh = (1.0 - sstep(0.5 * wh_, wh_, abs(wrap_angle(h - sh)))) * sstep(0.005, 0.025, c);
    }
    if (wh <= 0.0) {
        return lch;
    }
    let wc = 1.0 - sstep(0.5 * wc_, wc_, abs(c - sc));
    let wl = 1.0 - sstep(0.5 * wl_, wl_, abs(l - sl));
    let w = wh * wc * wl;
    if (w <= 0.0) {
        return lch;
    }
    h += w * (var_k * wrap_angle(h - sh) + v[3]);
    c += w * var_k * (c - sc);
    c = max(c * (1.0 + w * v[4]), 0.0);
    l += w * (var_k * (l - sl) + v[5]);
    return vec3<f32>(l, c, h);
}

// The photo's Point Color sample `k` (parameter block).
fn point_color(k: u32, lch: vec3<f32>) -> vec3<f32> {
    let o = F_PC + k * POINT_WORDS;
    var v: array<f32, POINT_WORDS>;
    for (var j = 0u; j < POINT_WORDS; j++) {
        v[j] = pf(o + j);
    }
    return point_apply(v, lch);
}

// The masks' own Point Color (`apply_masks_points`): each mask in turn moves `d` its alpha of the way to the
// colour its samples give, mixed in OkLab (an alpha above 1 extrapolates). `aux` holds the sample count of every
// mask, then the samples in mask order.
fn mask_points(d_in: vec3<f32>, i: u32, n: u32, nm: u32) -> vec3<f32> {
    var d = d_in;
    let head = pu(F_MPC_OFF);
    var o = head + nm;
    for (var m = 0u; m < nm; m++) {
        let cnt = u32(aux[head + m]);
        let a = masks[m * n + i];
        if (cnt > 0u && a > 0.0) {
            let lab = oklab(d);
            let c0 = sqrt(lab.y * lab.y + lab.z * lab.z);
            var lch = vec3<f32>(lab.x, c0, select(atan2(lab.z, lab.y), 0.0, c0 == 0.0));
            for (var k = 0u; k < cnt; k++) {
                var v: array<f32, POINT_WORDS>;
                for (var j = 0u; j < POINT_WORDS; j++) {
                    v[j] = aux[o + (k * POINT_WORDS) + j];
                }
                lch = point_apply(v, lch);
            }
            let to = vec3<f32>(lch.x, lch.y * cos(lch.z), lch.y * sin(lch.z));
            d = oklab_inv(lab + a * (to - lab));
        }
        o += cnt * POINT_WORDS;
    }
    return d;
}

// The earlier mixer, with three rows of eight coefficients in hue, saturation, luminance order.
fn legacy_mixer(lch: vec3<f32>, offset: u32, masked: bool, amount: f32) -> vec3<f32> {
    let w = band_weights(lch.z);
    var dh = 0.0;
    var ds = 0.0;
    var dl = 0.0;
    for (var i = 0u; i < 8u; i++) {
        if (masked) {
            dh += w[i] * aux[offset + i];
            ds += w[i] * aux[offset + 8u + i];
            dl += w[i] * aux[offset + 16u + i];
        } else {
            dh += w[i] * pf(F_MIX_HUE + i);
            ds += w[i] * pf(F_MIX_SAT + i);
            dl += w[i] * pf(F_MIX_LUM + i);
        }
    }
    let chroma_w = min(lch.y / 0.12, 1.0);
    return vec3<f32>(
        lch.x + amount * (dl * chroma_w * sqrt(max(lch.x, 0.05))),
        lch.y * max(1.0 + amount * ds, 0.0),
        lch.z + amount * (dh * chroma_w),
    );
}

fn mask_mixers(d_in: vec3<f32>, i: u32, n: u32) -> vec3<f32> {
    var d = d_in;
    let head = pu(F_MASK_MIX_OFF);
    for (var k = 0u; k < pu(F_MASK_MIX_COUNT); k++) {
        let record = head + 3u * k;
        let alpha = masks[u32(aux[record]) * n + i];
        if (alpha <= 0.0) {
            continue;
        }
        let off = u32(aux[record + 1u]);
        let lab = oklab(d);
        let c = sqrt(lab.y * lab.y + lab.z * lab.z);
        let h = select(atan2(lab.z, lab.y), 0.0, c == 0.0);
        var lch: vec3<f32>;
        if (aux[record + 2u] != 0.0) {
            let r = mstage_look(off, lab.x, c, h);
            lch = vec3<f32>(max(lab.x + alpha * r.z, 0.0), c * max(1.0 + alpha * (r.y - 1.0), 0.0), h + alpha * r.x);
        } else {
            lch = legacy_mixer(vec3<f32>(lab.x, c, h), off, true, alpha);
        }
        d = oklab_inv(vec3<f32>(lch.x, lch.y * cos(lch.z), lch.y * sin(lch.z)));
    }
    return d;
}

// `ColorOps::apply`.
fn color_ops(rgb: vec3<f32>, local_sat: f32, local_hue: f32) -> vec3<f32> {
    if (pu(F_OPS_IDENTITY) != 0u && local_sat == 0.0 && local_hue == 0.0) {
        return rgb;
    }
    let lab0 = oklab(rgb);
    var l = lab0.x;
    var c = sqrt(lab0.y * lab0.y + lab0.z * lab0.z);
    // a neutral (black or grey) pixel has no hue: atan2(0, 0) is undefined in WGSL (NaN on some
    // GPUs, which a later lightening such as the vignette then shows); the CPU's atan2 gives 0
    var h = select(atan2(lab0.z, lab0.y), 0.0, c == 0.0);
    if (pu(F_MIXER) != 0u) {
        let lch = legacy_mixer(vec3<f32>(l, c, h), 0u, false, 1.0);
        l = lch.x;
        c = lch.y;
        h = lch.z;
    }
    for (var k = 0u; k < pu(F_NPC); k++) {
        let r = point_color(k, vec3<f32>(l, c, h));
        l = r.x;
        c = r.y;
        h = r.z;
    }
    let vib = pf(F_VIBRANCE);
    if (vib != 0.0) {
        let low = 1.0 - clamp(c / 0.22, 0.0, 1.0);
        var skin = 1.0;
        if (vib > 0.0) {
            let q = wrap_angle(h - pf(F_SKIN)) / 0.35;
            skin = 1.0 - 0.6 * exp(-(q * q));
        }
        c *= max(1.0 + vib * low * low * skin * 1.2, 0.0);
    }
    let sat = pf(F_SATURATION);
    if (sat != 0.0 || local_sat != 0.0) {
        c *= max(1.0 + sat + local_sat, 0.0);
    }
    h += local_hue;
    if (pu(F_BW) != 0u) {
        let w = band_weights(h);
        var mix = 0.0;
        for (var i = 0u; i < 8u; i++) {
            mix += w[i] * pf(F_BW_MIX + i);
        }
        l = max(l + mix * min(c / 0.2, 1.0) * 0.25, 0.0);
        c = 0.0;
    }
    var lab = vec3<f32>(l, c * cos(h), c * sin(h));
    if (pu(F_GRADING) != 0u) {
        let m = 0.5 - pf(F_BALANCE) * 0.25;
        let width = 0.15 + pf(F_BLENDING) * 0.5;
        let ws = 1.0 - sstep(m - width, m + width * 0.25, lab.x);
        let wh = sstep(m - width * 0.25, m + width, lab.x);
        let wm = max(1.0 - ws - wh, 0.0);
        let wts = array<f32, 4>(ws, wm, wh, 1.0);
        for (var k = 0u; k < 4u; k++) {
            let wt = wts[k];
            lab.y += pf(F_WHEELS + 3u * k) * wt;
            lab.z += pf(F_WHEELS + 3u * k + 1u) * wt;
            lab.x += pf(F_WHEELS + 3u * k + 2u) * wt;
        }
    }
    if (pu(F_MGRADE) != 0u) {
        lab = measured_grade(lab, pu(F_MGRADE_OFF), pu(F_MGRADE) - 1u);
    }
    return oklab_inv(lab);
}

// `grading_stage` lightness grid (65 entries at `o`), clamped.
fn mgrade_grid(o: u32, l: f32) -> f32 {
    let p = clamp(l, 0.0, 1.0) * 64.0;
    let i = min(u32(p), 63u);
    return aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * (p - f32(i));
}

// `GradingStage::apply`: each wheel's damped tint by its lightness profile, then the Luminance curve.
fn measured_grade(lab: vec3<f32>, off: u32, n: u32) -> vec3<f32> {
    let c = sqrt(lab.y * lab.y + lab.z * lab.z);
    // atan2(0, 0) is undefined in WGSL; the CPU's gives 0
    let hue = select(atan2(lab.z, lab.y), 0.0, c == 0.0);
    var out = lab;
    for (var k = 0u; k < n; k++) {
        let w = off + 65u + k * 85u;
        let p = mgrade_grid(w + 20u, lab.x);
        if (p == 0.0) {
            continue;
        }
        let ta = aux[w];
        let tb = aux[w + 1u];
        let diff = abs(wrap_angle(hue - atan2(tb, ta)));
        // linear between the 30° bins' centres (15°, 45° … 165°)
        let pos = clamp(diff * 57.29577951308232 / 30.0 - 0.5, 0.0, 5.0);
        let j = min(u32(pos), 4u);
        let fa = pos - f32(j);
        let d0 = aux[w + 2u + j] * (1.0 - fa) + aux[w + 3u + j] * fa;
        let d1 = aux[w + 8u + j] * (1.0 - fa) + aux[w + 9u + j] * fa;
        let d2 = aux[w + 14u + j] * (1.0 - fa) + aux[w + 15u + j] * fa;
        // the damping's chroma levels (`grading_stage::CHROMA`)
        var damp = 1.0;
        if (c <= 0.04) {
            damp = 1.0 + (d0 - 1.0) * c / 0.04;
        } else if (c <= 0.08) {
            let f = (c - 0.04) / 0.04;
            damp = d0 * (1.0 - f) + d1 * f;
        } else if (c <= 0.12) {
            let f = (c - 0.08) / 0.04;
            damp = d1 * (1.0 - f) + d2 * f;
        } else {
            damp = d2;
        }
        out.y += p * ta * damp;
        out.z += p * tb * damp;
    }
    out.x = max(lab.x + mgrade_grid(off, lab.x), 0.0);
    return out;
}

fn mask_grades(d_in: vec3<f32>, i: u32, n: u32, nm: u32, head: u32) -> vec3<f32> {
    var d = d_in;
    for (var m = 0u; m < nm; m++) {
        let off = u32(aux[head + m]);
        if (off != 0u) {
            let a = masks[m * n + i];
            if (a > 0.0) {
                let lab = oklab(d);
                let to = measured_grade(lab, off + 1u, u32(aux[off]));
                d = oklab_inv(lab + a * (to - lab));
            }
        }
    }
    return d;
}

// `colorops::calibrate`: primaries matrix, then the shadows tint (luminance kept).
fn calibrate(c0: vec3<f32>) -> vec3<f32> {
    var c = c0;
    if (pu(F_CALIB) != 0u) {
        let m = array<vec3<f32>, 3>(
            vec3<f32>(pf(F_CALIB_M), pf(F_CALIB_M + 1u), pf(F_CALIB_M + 2u)),
            vec3<f32>(pf(F_CALIB_M + 3u), pf(F_CALIB_M + 4u), pf(F_CALIB_M + 5u)),
            vec3<f32>(pf(F_CALIB_M + 6u), pf(F_CALIB_M + 7u), pf(F_CALIB_M + 8u)),
        );
        c = max(mul3(m, c), vec3<f32>(0.0));
    }
    let st = pf(F_SHADOW_TINT);
    if (st != 0.0) {
        let y0 = lum2020(c);
        let w = 1.0 - sstep(-5.0, -0.5, log2(max(y0, 1e-7) / 0.18));
        c.y *= max(1.0 - SHADOW_TINT_K * st * w, 0.0);
        let y1 = max(lum2020(c), 1e-9);
        c = c * y0 / y1;
    }
    return c;
}

// `finish::refine_saturation`.
fn refine_saturation(before: vec3<f32>, after: vec3<f32>, refine: f32) -> vec3<f32> {
    let lw = vec3<f32>(0.2126, 0.7152, 0.0722);
    let y0 = dot(before, lw);
    let y1 = dot(after, lw);
    let s0 = (max(before.x, max(before.y, before.z)) - min(before.x, min(before.y, before.z))) / max(y0, 1e-4);
    let s1 = (max(after.x, max(after.y, after.z)) - min(after.x, min(after.y, after.z))) / max(y1, 1e-4);
    if (s1 <= 1e-6 || s0 <= 1e-6) {
        return after;
    }
    let k = clamp(pow(s0 / s1, 1.0 - refine), 0.0, 4.0);
    return y1 + (after - y1) * k;
}

fn ghash(i: i32, j: i32, seed: u32) -> f32 {
    var v = (bitcast<u32>(i) * GRAIN_H0) ^ (bitcast<u32>(j) * GRAIN_H1) ^ (seed * GRAIN_H2);
    v ^= v >> 13u;
    v = v * GRAIN_H3;
    v ^= v >> 15u;
    return f32(v & 0xffffu) / 32768.0 - 1.0;
}

// Crystal grain (process V4): `lightcraft_pipeline::crystal` (keep in step with it). The tori's
// summed-area tables follow the other tables in `aux` (offsets F_GRAIN_SAT).
fn cg_bilinear(o: u32, t: u32, x: f32, y: f32) -> f32 {
    let s = t + 1u;
    let i = min(u32(max(x, 0.0)), t - 1u);
    let j = min(u32(max(y, 0.0)), t - 1u);
    let fx = x - f32(i);
    let fy = y - f32(j);
    let b = o + j * s + i;
    let a = aux[b] + (aux[b + 1u] - aux[b]) * fx;
    let c = aux[b + s] + (aux[b + s + 1u] - aux[b + s]) * fx;
    return a + (c - a) * fy;
}

fn cg_integral(o: u32, t: u32, x: f32, y: f32) -> f32 {
    let tf = f32(t);
    let wx = x >= tf;
    let wy = y >= tf;
    let rx = select(x, x - tf, wx);
    let ry = select(y, y - tf, wy);
    var v = cg_bilinear(o, t, rx, ry);
    if (wx) {
        v += cg_bilinear(o, t, tf, ry);
    }
    if (wy) {
        v += cg_bilinear(o, t, rx, tf);
    }
    if (wx && wy) {
        v += cg_bilinear(o, t, tf, tf);
    }
    return v;
}

fn cg_box(o: u32, t: u32, x0_: f32, y0_: f32, w: f32) -> f32 {
    let tf = f32(t);
    let x0 = x0_ - floor(x0_ / tf) * tf;
    let y0 = y0_ - floor(y0_ / tf) * tf;
    return cg_integral(o, t, x0 + w, y0 + w) - cg_integral(o, t, x0, y0 + w) - cg_integral(o, t, x0 + w, y0) + cg_integral(o, t, x0, y0);
}

fn cg_lift(v: f32) -> f32 {
    let c = clamp(v, 0.0, 1.0);
    return select((c + 0.055) / 2.4, c, c <= 0.04045);
}

fn cg_srgb_to_linear(v: f32) -> f32 {
    return select(pow((v + 0.055) / 1.055, 2.4), v / 12.92, v <= 0.04045);
}

fn crystal_grain(e: vec3<f32>, gx: f32, gy: f32, scale: f32) -> vec3<f32> {
    let w = pf(F_GRAIN_FOOT);
    let x0 = gx * CRYSTAL_TPL - 0.5 * w;
    let y0 = gy * CRYSTAL_TPL - 0.5 * w;
    let g = (cg_box(pu(F_GRAIN_SAT), CRYSTAL_T0, x0, y0, w) + cg_box(pu(F_GRAIN_SAT + 1u), CRYSTAL_T1, x0, y0, w)) / (w * w);
    let lum = clamp(0.2126 * e.x + 0.7152 * e.y + 0.0722 * e.z, 0.0, 1.0);
    let k = pf(F_GRAIN_K) * scale * g * (1.0 - cg_srgb_to_linear(lum));
    return e + k * vec3<f32>(cg_lift(e.x), cg_lift(e.y), cg_lift(e.z));
}

fn grain_noise(x: f32, y: f32, seed: u32) -> f32 {
    let x0 = floor(x);
    let y0 = floor(y);
    let fx = x - x0;
    let fy = y - y0;
    let i = i32(x0);
    let j = i32(y0);
    let u = fx * fx * (3.0 - 2.0 * fx);
    let v = fy * fy * (3.0 - 2.0 * fy);
    let a = ghash(i, j, seed) + (ghash(i + 1, j, seed) - ghash(i, j, seed)) * u;
    let b = ghash(i, j + 1, seed) + (ghash(i + 1, j + 1, seed) - ghash(i, j + 1, seed)) * u;
    return a + (b - a) * v;
}

// The 3×3 matrix at parameter `o` (row-major).
fn mat_at(o: u32) -> array<vec3<f32>, 3> {
    return array<vec3<f32>, 3>(
        vec3<f32>(pf(o), pf(o + 1u), pf(o + 2u)),
        vec3<f32>(pf(o + 3u), pf(o + 4u), pf(o + 5u)),
        vec3<f32>(pf(o + 6u), pf(o + 7u), pf(o + 8u)),
    );
}

// `finish::out_of_gamut`: needed real desaturation, and isn't a neutral clipping at white/black.
fn out_of_gamut(r: vec3<f32>, t: f32) -> bool {
    let lo = min(r.x, min(r.y, r.z));
    let hi = max(r.x, max(r.y, r.z));
    return t < GAMUT_WARN && (hi - lo) > 0.02 * max(abs(hi), 1e-3) && hi - lo > 1e-3 && (lo < -1e-3 || (hi > 1.0 && lo < 1.0));
}

// `Lut3d::apply` (trilinear) on the LUT profile's table in `aux` (red fastest).
fn lut_at(r: u32, g: u32, b: u32) -> vec3<f32> {
    let n = pu(F_LUT_N);
    let o = pu(F_LUT_OFF) + 3u * (r + n * (g + n * b));
    return vec3<f32>(aux[o], aux[o + 1u], aux[o + 2u]);
}

fn lut_apply(c: vec3<f32>) -> vec3<f32> {
    let n = pu(F_LUT_N);
    let s = f32(n - 1u);
    var idx = vec3<u32>(0u);
    var fr = vec3<f32>(0.0);
    for (var k = 0u; k < 3u; k++) {
        let lo = pf(F_LUT_MIN + k);
        let span = max(pf(F_LUT_MAX + k) - lo, 1e-6);
        let x = clamp((c[k] - lo) / span, 0.0, 1.0) * s;
        let i = min(u32(floor(x)), n - 2u);
        idx[k] = i;
        fr[k] = x - f32(i);
    }
    let r = idx.x;
    let g = idx.y;
    let b = idx.z;
    let c00 = mix(lut_at(r, g, b), lut_at(r + 1u, g, b), fr.x);
    let c10 = mix(lut_at(r, g + 1u, b), lut_at(r + 1u, g + 1u, b), fr.x);
    let c01 = mix(lut_at(r, g, b + 1u), lut_at(r + 1u, g, b + 1u), fr.x);
    let c11 = mix(lut_at(r, g + 1u, b + 1u), lut_at(r + 1u, g + 1u, b + 1u), fr.x);
    return mix(mix(c00, c10, fr.y), mix(c01, c11, fr.y), fr.z);
}

// (`color_table::hdr_axis`) a colour table's bake past SDR white or below 0 has the SDR bake's grid from 0 (at
// `LUT_KNEE0`) to SDR white (at `LUT_KNEE`, `color_table::hdr_knees`) and ones sized to its reach below and above
// them, over `lo`-`hi`: where `c` lies on the even axis `lut_apply` samples.
fn lut_hdr_axis(c: vec3<f32>, lo: vec3<f32>, hi: vec3<f32>) -> vec3<f32> {
    let n = pu(F_LUT_N);
    let last = f32(max(n, 2u) - 1u);
    let k0 = f32(pu(F_LUT_KNEE0));
    let k1 = f32(pu(F_LUT_KNEE));
    var out = c;
    for (var k = 0u; k < 3u; k++) {
        var at = k0 + clamp(c[k], 0.0, 1.0) * (k1 - k0);
        if (c[k] < 0.0 && lo[k] < 0.0) {
            at = (max(c[k], lo[k]) - lo[k]) / -lo[k] * k0;
        } else if (c[k] > 1.0 && hi[k] > 1.0) {
            at = k1 + (min(c[k], hi[k]) - 1.0) / (hi[k] - 1.0) * (last - k1);
        }
        out[k] = lo[k] + at / last * (hi[k] - lo[k]);
    }
    return out;
}

// (`color_table::ClipSpace::hold`) an encoded output colour held to the space of a colour table that clips: to the
// table's linear RGB (`LUT_INTO`), clamped to its cube, and back (`LUT_BACK`), the sRGB curve odd-symmetric. A colour
// outside the table's space is clipped where the table clips it, never to the bake's domain channel by channel first.
fn lut_hold(c: vec3<f32>) -> vec3<f32> {
    var lin = c;
    for (var k = 0u; k < 3u; k++) {
        lin[k] = sign(c[k]) * srgb_linear(abs(c[k]));
    }
    let t = clamp(mul3(mat_at(F_LUT_INTO), lin), vec3<f32>(0.0), vec3<f32>(1.0));
    let o = mul3(mat_at(F_LUT_BACK), t);
    var out = o;
    for (var k = 0u; k < 3u; k++) {
        out[k] = sign(o[k]) * srgb_exact(abs(o[k]));
    }
    return out;
}

// (`color_table::TableTransfer::encode`) linear -> encoded, odd-symmetric and unbounded
// (1 sRGB, 2 gamma 1.8, 3 gamma 2.2 = 563/256, 4 Rec.2020).
fn lut_trc_enc(v: f32) -> f32 {
    let a = abs(v);
    let trc = pu(F_LUT_TRC);
    var e = a;
    if (trc == 1u) {
        e = srgb_exact(a);
    } else if (trc == 2u) {
        if (a > 0.0) {
            e = pow(a, 1.0 / 1.8);
        }
    } else if (trc == 3u) {
        if (a > 0.0) {
            e = pow(a, 256.0 / 563.0);
        }
    } else if (trc == 4u) {
        if (a < 0.018) {
            e = 4.5 * a;
        } else {
            e = 1.099 * pow(a, 0.45) - 0.099;
        }
    }
    return sign(v) * e;
}

// (`color_table::TableTransfer::decode`) encoded -> linear, odd-symmetric and unbounded (inverse of `lut_trc_enc`).
fn lut_trc_dec(e: f32) -> f32 {
    let a = abs(e);
    let trc = pu(F_LUT_TRC);
    var v = a;
    if (trc == 1u) {
        v = srgb_linear(a);
    } else if (trc == 2u) {
        if (a > 0.0) {
            v = pow(a, 1.8);
        }
    } else if (trc == 3u) {
        if (a > 0.0) {
            v = pow(a, 563.0 / 256.0);
        }
    } else if (trc == 4u) {
        if (a < 0.081) {
            v = a / 4.5;
        } else {
            v = pow((a + 0.099) / 1.099, 1.0 / 0.45);
        }
    }
    return sign(e) * v;
}

// (`color_table::ExtendSpace::apply`) an HDR render's Extend colour table applied directly in its own space and
// encoding so the excess outside 0-1 is carried over in the table's curve, never in the output encoding.
fn lut_extend(e: vec3<f32>) -> vec3<f32> {
    let lin = vec3<f32>(
        sign(e.x) * srgb_linear(abs(e.x)),
        sign(e.y) * srgb_linear(abs(e.y)),
        sign(e.z) * srgb_linear(abs(e.z)),
    );
    let t0 = mul3(mat_at(F_LUT_INTO), lin);
    let t = vec3<f32>(lut_trc_enc(t0.x), lut_trc_enc(t0.y), lut_trc_enc(t0.z));
    // a non-finite channel (`abs(t) <= 3.4e38` is false for it, and for NaN) is looked up as 0, carries no excess
    // (it starts from the clamped value) and a non-finite result is held to 0 before the back matrix, as the CPU does
    let fin = abs(t) <= vec3<f32>(3.4e38);
    let cl = select(vec3<f32>(0.0), clamp(t, vec3<f32>(0.0), vec3<f32>(1.0)), fin);
    let m = lut_apply(cl);
    let out_t = select(cl, t, fin) + (m - cl) * pf(F_LUT_AMT);
    let dec = vec3<f32>(lut_trc_dec(out_t.x), lut_trc_dec(out_t.y), lut_trc_dec(out_t.z));
    let out_lin = mul3(mat_at(F_LUT_BACK), select(vec3<f32>(0.0), dec, abs(dec) <= vec3<f32>(3.4e38)));
    return vec3<f32>(
        sign(out_lin.x) * srgb_exact(abs(out_lin.x)),
        sign(out_lin.y) * srgb_exact(abs(out_lin.y)),
        sign(out_lin.z) * srgb_exact(abs(out_lin.z)),
    );
}

// The sRGB curve, odd-symmetric: encoded -> linear and back.
fn srgb_linear_odd(e: vec3<f32>) -> vec3<f32> {
    return sign(e) * vec3<f32>(srgb_linear(abs(e.x)), srgb_linear(abs(e.y)), srgb_linear(abs(e.z)));
}

fn srgb_exact_odd(v: vec3<f32>) -> vec3<f32> {
    return sign(v) * vec3<f32>(srgb_exact(abs(v.x)), srgb_exact(abs(v.y)), srgb_exact(abs(v.z)));
}

// (`color_table::ContinueSpace::apply`) a `.cube` LUT in a render whose output isn't sRGB and that doesn't bake it (HDR,
// or one the bake couldn't give as sRGB does, `color_table::cube_is_baked`): read as sRGB, with what lies above SDR
// white carried over there. A colour outside sRGB gets what the colour an sRGB render maps it to gets, and the rest as
// far as the LUT keeps the colour (`color_table::continued`).
fn lut_continue(e0: vec3<f32>) -> vec3<f32> {
    let into = mat_at(F_LUT_INTO);
    let peak = pf(F_PEAK);
    let hdr = peak > 1.0;
    let top = select(1.0, srgb_exact(peak), hdr);
    let amount = pf(F_LUT_AMT);
    let e = select(vec3<f32>(0.0), e0, abs(e0) <= vec3<f32>(3.4e38));
    let held = clamp(e, vec3<f32>(0.0), vec3<f32>(top));
    let c = srgb_exact_odd(mul3(into, srgb_linear_odd(held)));
    let outside = any(c < vec3<f32>(0.0)) || any(c > vec3<f32>(top));
    var near = c;
    if (outside) {
        let lin = srgb_linear_odd(c);
        let luma = vec3<f32>(0.2126, 0.7152, 0.0722);
        let mapped = gamut_apply(lin, luma, gamut_scale(lin, luma, peak), peak);
        near = clamp(srgb_exact_odd(mapped), vec3<f32>(0.0), vec3<f32>(top));
    }
    let shown = min(near, vec3<f32>(1.0));
    let m = lut_apply(shown) + (near - shown);
    // what grain takes below black or past the peak isn't a colour for the LUT: in HDR all of it is carried over, in
    // SDR what the Amount leaves of it
    var grain = vec3<f32>(0.0);
    if (any(held != e)) {
        let carried = select(1.0 - amount, 1.0, hdr);
        grain = (srgb_exact_odd(mul3(into, srgb_linear_odd(e))) - c) * carried;
    }
    // (cut to what sRGB shows, 0 to SDR white or the render's peak, before it goes to another space: with the grain, as
    // an sRGB render cuts the sum)
    var out = clamp(near + (m - near) * amount + grain, vec3<f32>(0.0), vec3<f32>(top));
    if (outside) {
        let hue_m = m - (m.x + m.y + m.z) / 3.0;
        let hue_near = near - (near.x + near.y + near.z) / 3.0;
        let before = dot(hue_near, hue_near);
        // (a LUT that leaves the colour as it is keeps all of it, however little chroma it has; a colour with no chroma
        // has no hue to keep: the CPU's `UNCHANGED` and `NO_CHROMA`)
        var kept = 0.0;
        if (all(abs(m - near) <= vec3<f32>(1e-6))) {
            kept = 1.0;
        } else if (before > 1e-20) {
            kept = clamp(dot(hue_m, hue_near) / before, 0.0, 1.0);
        }
        out += (c - near) * max(1.0 + (kept - 1.0) * amount, 0.0);
    }
    return srgb_exact_odd(mul3(mat_at(F_LUT_BACK), srgb_linear_odd(out)));
}

const BAYER_8X8 = array<f32, 64>(
     0.0, 32.0,  8.0, 40.0,  2.0, 34.0, 10.0, 42.0,
    48.0, 16.0, 56.0, 24.0, 50.0, 18.0, 58.0, 26.0,
    12.0, 44.0,  4.0, 36.0, 14.0, 46.0,  6.0, 38.0,
    60.0, 28.0, 52.0, 20.0, 62.0, 30.0, 54.0, 22.0,
     3.0, 35.0, 11.0, 43.0,  1.0, 33.0,  9.0, 41.0,
    51.0, 19.0, 59.0, 27.0, 49.0, 17.0, 57.0, 25.0,
    15.0, 47.0,  7.0, 39.0, 13.0, 45.0,  5.0, 37.0,
    63.0, 31.0, 55.0, 23.0, 61.0, 29.0, 53.0, 21.0,
);

fn enc8(v: f32, d: f32) -> u32 {
    let y = clamp(v, 0.0, 1.0) * 255.0;
    if (y >= 254.9) {
        return 255u;
    }
    return u32(clamp(y + d, 0.0, 255.0));
}

// sRGB-curve-encoded value → the output space's own curve (`OutputTrc`: 0 sRGB, 1 gamma, 2 Rec.709).
fn out_encode(v: f32) -> f32 {
    let kind = pu(F_OUT_TRC);
    if (kind == 0u) {
        return v;
    }
    let e = clamp(v, 0.0, 1.0);
    var l = e / 12.92;
    if (e > 0.04045) {
        l = pow((e + 0.055) / 1.055, 2.4);
    }
    if (kind == 1u) {
        return pow(l, 1.0 / pf(F_OUT_GAMMA));
    }
    if (l < 0.018) {
        return l * 4.5;
    }
    return 1.099 * pow(l, 0.45) - 0.099;
}

// `finish::gamut_map_to`: the chroma scale that brings `r` into 0..top towards its luminance (1: in gamut) ...
fn gamut_scale(r: vec3<f32>, luma: vec3<f32>, top: f32) -> f32 {
    let yy = clamp(dot(luma, r), 0.0, top);
    var tg = 1.0;
    for (var k = 0u; k < 3u; k++) {
        let cc = r[k];
        if (cc < 0.0) {
            tg = min(tg, yy / max(yy - cc, 1e-9));
        } else if (cc > top) {
            tg = min(tg, (top - yy) / max(cc - yy, 1e-9));
        }
    }
    return tg;
}

// ... and `r` scaled by it; process V52 (`finish::gamut_fit_to`) scales only the negative channels in that way and
// takes the rest through `fit_peak`.
fn gamut_apply(r: vec3<f32>, luma: vec3<f32>, tg: f32, top: f32) -> vec3<f32> {
    if (tg < 1.0) {
        let yy = clamp(dot(luma, r), 0.0, top);
        if (pu(F_KEEP_SAT) != 0u) {
            var low = 1.0;
            for (var k = 0u; k < 3u; k++) {
                if (r[k] < 0.0) {
                    low = min(low, yy / max(yy - r[k], 1e-9));
                }
            }
            var c = r;
            if (low < 1.0) {
                c = yy + (r - yy) * low;
            }
            // (no roll-off by luminance here: a bright yellow inside the gamut must not be whitened)
            return fit_peak(c, luma, yy, top);
        }
        return yy + (r - yy) * tg;
    }
    return r;
}

// Process V22's compression towards white past `knee`, on display-referred sources: the factor that takes a pixel
// `c` already multiplied by Exposure's plain `gain` onto the shoulder (`lightcraft_pipeline::finish::exposure_scale`).
// The scene stage reads it off the pixel right after the plain gain, before Dehaze, and applies it after Dehaze,
// whose airlight is scaled by the plain gain.
fn exposure_scale(c: vec3<f32>, gain: f32, knee: f32) -> f32 {
    let y = max(c.x, max(c.y, c.z));
    if (knee <= 0.0 || gain <= 1.0 || y <= knee) {
        return 1.0;
    }
    let m = y / gain;
    // past the source's white the excess grows with the gain, so raising Exposure never darkens a pixel
    if (m >= 1.0) {
        return (1.0 + (m - 1.0) * gain) / y;
    }
    let zw = (gain - knee) / (1.0 - knee);
    let z = (y - knee) / (1.0 - knee);
    let f = knee + (1.0 - knee) * z * (1.0 + z / (zw * zw)) / (1.0 + z);
    return f / y;
}

// V30 Dehaze (`lightcraft_pipeline::haze`). The proxy covers the whole frame even when the
// current render is windowed or the input bindings hold a band of rows.
fn hz_finite(v: f32) -> bool {
    return (bitcast<u32>(v) & 0x7f800000u) != 0x7f800000u;
}

fn hz_encode(v: f32) -> f32 {
    if (hz_finite(v) && v > 0.0) {
        return sqrt(v);
    }
    return 0.0;
}

fn hz_encode_rgb(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(hz_encode(v.x), hz_encode(v.y), hz_encode(v.z));
}

fn hz_finite_rgb(v: vec3<f32>) -> bool {
    return hz_finite(v.x) && hz_finite(v.y) && hz_finite(v.z);
}

fn hz_axis(n: f32, len: u32) -> vec3<f32> {
    let p = clamp(select(0.5, n, hz_finite(n)) * f32(len) - 0.5, 0.0, f32(len - 1u));
    let i = floor(p);
    return vec3<f32>(i, min(i + 1.0, f32(len - 1u)), p - i);
}

fn hz_at(x: u32, y: u32, w: u32) -> vec2<f32> {
    let i = 2u * (y * w + x);
    return vec2<f32>(dark[i], dark[i + 1u]);
}

fn hz_coeffs(x: u32, y: u32, w: u32) -> vec2<f32> {
    let nx = (pf(F_VIG_VIEW) + f32(x) + 0.5) / pf(F_VIG_VIEW + 2u);
    let ny = (pf(F_VIG_VIEW + 1u) + f32(y) + 0.5) / pf(F_VIG_VIEW + 3u);
    let ax = hz_axis(nx, w);
    let ay = hz_axis(ny, pu(F_HAZE_H));
    let x0 = u32(ax.x);
    let x1 = u32(ax.y);
    let y0 = u32(ay.x);
    let y1 = u32(ay.y);
    let a = hz_at(x0, y0, w);
    let b = hz_at(x1, y0, w);
    let left = a + (hz_at(x0, y1, w) - a) * ay.z;
    let right = b + (hz_at(x1, y1, w) - b) * ay.z;
    return left + (right - left) * ax.z;
}

fn hz_comp_at(i: u32) -> f32 {
    if (i == 0u) {
        return 1.0;
    }
    return aux[pu(F_HAZE_COMP_OFF) + i - 1u];
}

fn hz_comp(k: f32) -> f32 {
    let f = k * f32(HZ_COMP_N);
    let i = u32(floor(f));
    let lo = hz_comp_at(i);
    let hi = hz_comp_at(min(i + 1u, HZ_COMP_N));
    return lo + (hi - lo) * (f - f32(i));
}

fn hz_dehaze(c: vec3<f32>, ab: vec2<f32>, gain: f32, shoulder: f32, k: f32) -> vec3<f32> {
    if (!hz_finite_rgb(c)) {
        return c * shoulder;
    }
    let air = vec3<f32>(pf(F_HAZE_AIR), pf(F_HAZE_AIR + 1u), pf(F_HAZE_AIR + 2u));
    let lin = c / gain;
    let e = hz_encode_rgb(lin);
    let ratio = e / air;
    let guide = min(min(min(ratio.x, ratio.y), ratio.z), HZ_G_MAX);
    let estimate = ab.x * guide + ab.y;
    var d = 0.0;
    if (hz_finite(estimate)) {
        d = clamp(estimate, 0.0, 1.0);
    }
    let magnitude = abs(k);
    let u = magnitude * (0.4 + 0.6 * magnitude);
    if (k < 0.0) {
        let veil = vec3<f32>(pf(F_HAZE_VEIL), pf(F_HAZE_VEIL + 1u), pf(F_HAZE_VEIL + 2u));
        let darkness = min(hz_encode(lum2020(lin) / pf(F_HAZE_VEIL + 3u)), 1.0);
        let v = HZ_VEIL * u * min(d, darkness);
        let compressed = c * shoulder;
        if (v == 0.0 || !hz_finite_rgb(compressed)) {
            return compressed;
        }
        let a = hz_encode_rgb(compressed);
        let blend = a + (veil - a) * v;
        let j = blend * blend;
        if (hz_finite_rgb(j)) {
            return j;
        }
        return compressed;
    }

    let t = max(1.0 - HZ_OMEGA * u * d * d, 1.0 + (HZ_T_FLOOR - 1.0) * u);
    let air_top = max(max(air.x, air.y), air.z);
    let distance = abs(e - air);
    let sky = sstep(0.0, HZ_SKY_K, max(distance.x, max(distance.y, distance.z)) / air_top);
    let air_g = (air * air) * gain;
    let channel = c / air_g;
    let cap = HZ_VEIL_LIMIT * max(0.0, min(channel.x, min(channel.y, channel.z)));
    let share = (1.0 - t) * sky;
    let v = min(share / (t + share), cap);
    var j = max((c - air_g * v) / (1.0 - v), vec3<f32>(0.0));
    j = j * (1.0 + (hz_comp(k) - 1.0) * sky);
    let yj = lum2020(j);
    let yc = lum2020(c);
    if (yj > 1e-9 && yc > 1e-9) {
        j = j + (c * (yj / yc) - j) * HZ_CHROMA_KEEP;
    }
    if (hz_finite_rgb(j)) {
        return j * shoulder;
    }
    return c * shoulder;
}

fn ha_at(x: u32, y: u32, w: u32) -> vec3<f32> {
    let i = 3u * (y * w + x);
    return vec3<f32>(dark[i], dark[i + 1u], dark[i + 2u]);
}

// V58 Dehaze (`lightcraft_pipeline::haze_around`): the light around pixel (x, y) of level `level` after an exposure
// `gain` (the darkest close by, the wider area's, the frame's white).
fn ha_around(x: u32, y: u32, w: u32, level: f32, gain: f32) -> vec3<f32> {
    let ax = hz_axis((pf(F_VIG_VIEW) + f32(x) + 0.5) / pf(F_VIG_VIEW + 2u), w);
    let ay = hz_axis((pf(F_VIG_VIEW + 1u) + f32(y) + 0.5) / pf(F_VIG_VIEW + 3u), pu(F_HAZE_H));
    let y0 = u32(ay.x);
    let y1 = u32(ay.y);
    let left = mix(ha_at(u32(ax.x), y0, w), ha_at(u32(ax.x), y1, w), ay.z);
    let right = mix(ha_at(u32(ax.y), y0, w), ha_at(u32(ax.y), y1, w), ay.z);
    let cell = mix(left, right, ax.z);
    let white = pf(F_HAZE_WHITE) * gain;
    let stops = log2(max(level / white, HA_DARKEST));
    return white * vec3<f32>(exp2(cell.x * stops + cell.y), cell.z, 1.0);
}

fn ha_dehaze(color: vec3<f32>, x: u32, y: u32, w: u32, gain: f32, shoulder: f32, amount: f32) -> vec3<f32> {
    if (!hz_finite_rgb(color) || pf(F_HAZE_WHITE) <= 0.0) {
        return color * shoulder;
    }
    let seen = mul3(PRO_FROM_2020, color);
    var around = ha_around(x, y, w, (seen.x + seen.y + seen.z) / 3.0, gain);
    let k = min(abs(amount), 1.0);
    var c = color;
    var after = shoulder;
    var shape = HA_REMOVE;
    var omega = k * (HA_REMOVE_RATE.x - HA_REMOVE_RATE.y * k);
    if (amount < 0.0) {
        // added haze goes on after the compression, in surroundings compressed the same way
        let knee = pf(F_EXPO_KNEE);
        around = around * vec3<f32>(
            exposure_scale(vec3<f32>(around.x), gain, knee),
            exposure_scale(vec3<f32>(around.y), gain, knee),
            exposure_scale(vec3<f32>(around.z), gain, knee),
        );
        c = color * shoulder;
        after = 1.0;
        shape = HA_ADD;
        omega = -HA_ADD_RATE.x * (exp(HA_ADD_RATE.y * k) - 1.0);
    }
    let p = mul3(PRO_FROM_2020, c);
    let level = (p.x + p.y + p.z) / 3.0;
    if (!(level > HA_BLACK && around.z > HA_BLACK)) {
        return c * after;
    }
    let most = select(HA_ADD_MAX, max(HA_REMOVE_MAX * min(p.x, min(p.y, p.z)) / level, 0.0), amount > 0.0);
    let haze = min(pow(max(around.x, HA_BLACK) / level, shape.y) * pow(max(around.y, HA_BLACK) / level, shape.z), most);
    let scaled = max(1.0 - omega * haze, HA_KEEP_MIN);
    let removed = omega * haze * level;
    let stretch = max(1.0 - removed / (shape.x * around.z), HA_STRETCH_MIN);
    let o = max((1.0 - shape.w) * p * scaled + shape.w * (p - removed), HA_KEEP_MIN * p) / stretch;
    let out = max(mul3(PRO_TO_2020, o), vec3<f32>(0.0));
    if (hz_finite_rgb(out)) {
        return out * after;
    }
    return c * after;
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = pu(F_W);
    let h = pu(F_H);
    let x = gid.x;
    let row = gid.y + pu(F_Y0);
    // Leave the output unwritten on incomplete geometry. The same check then
    // rejects a display texture, an 8-bit readback and a deep export.
    if (pu(F_GRID_DONE) != pu(F_GRID_GROUPS)) {
        return;
    }
    if (x >= w || row >= h) {
        return;
    }
    let i = row * w + x;
    let y = row + pu(F_BAND_Y);
    let n = w * h;
    let gain = pf(F_GAIN);
    let ev = pf(F_EV);
    let peak = pf(F_PEAK);
    let hdr = peak > 1.0;
    let depth = pu(F_DEEP);
    let deep = depth != 0u;
    var c = vec3<f32>(img[3u * i], img[3u * i + 1u], img[3u * i + 2u]);
    if (gain != 1.0) {
        c = c * gain;
    }
    // (the shoulder's factor is read here, off the plain gain's pixel, and applied after Dehaze; a negative Dehaze
    // adds its haze after it)
    var shoulder = exposure_scale(c, gain, pf(F_EXPO_KNEE));
    let l_pre = log_l[i];
    let l0 = l_pre + ev;

    // --- local (mask) contributions
    var lt: array<f32, MASK_SUMS>;
    var tint_on = false;
    let blend_mask_colours = pu(F_BLEND_MASK_COLOURS) != 0u;
    var tint = vec2<f32>(0.0, 0.0);
    var tint_longest = 0.0;
    let nm = pu(F_NMASK);
    for (var m = 0u; m < nm; m++) {
        let a = masks[m * n + i];
        if (a <= 0.0) {
            continue;
        }
        let t = pu(F_MASK_OFF) + m * MASK_TERMS;
        for (var k = 0u; k < MASK_SUMS; k++) {
            lt[k] += a * aux[t + k];
        }
        if (aux[t + MASK_SUMS] > 0.0) {
            tint_on = true;
            let amount = a * aux[t + MASK_SUMS + 3u];
            let shift = vec2<f32>(aux[t + MASK_SUMS + 1u], aux[t + MASK_SUMS + 2u]) * 0.08 * amount;
            if (blend_mask_colours) {
                tint_longest = max(tint_longest, length(shift));
                tint += shift;
            } else {
                tint = shift;
            }
        }
    }
    if (blend_mask_colours && tint_on) {
        let tint_len = length(tint);
        if (tint_len > tint_longest) {
            tint *= tint_longest / tint_len;
        }
    }
    let l_exp = lt[0];
    let l_temp = lt[1];
    let l_tint = lt[2];
    let l_noise = lt[14];

    // --- local Moiré (and the colour part of Noise): chromaticity towards its blur
    let mt = clamp(lt[15] + 0.5 * max(l_noise, 0.0), -1.0, 1.0);
    if (mt != 0.0 && pu(F_HAS_CHROMA) != 0u) {
        let raw = vec3<f32>(img[3u * i], img[3u * i + 1u], img[3u * i + 2u]);
        let y = lum2020(c);
        let ch0 = raw / max(lum2020(raw), 1e-6);
        let o = nm * n + 3u * i;
        let cb = vec3<f32>(masks[o], masks[o + 1u], masks[o + 2u]);
        c = max((ch0 + (cb - ch0) * mt) * y, vec3<f32>(0.0));
    }
    // --- local Defringe: desaturate purple / green fringes along edges
    let df = clamp(lt[16], 0.0, 1.0);
    if (df > 0.0 && pu(F_HAS_TEX) != 0u) {
        let yd = max(lum2020(c), 1e-6);
        let purple = (min(c.x, c.z) - c.y) / yd;
        let green = (c.y - max(c.x, c.z)) / yd;
        let k = df * sstep(0.04, 0.3, abs(l_pre - tex[i])) * max(sstep(0.02, 0.2, purple), sstep(0.02, 0.2, green));
        if (k > 0.0) {
            let y = lum2020(c);
            c = c + (y - c) * k;
        }
    }

    // --- dehaze (scene linear)
    let dz = pf(F_DEHAZE) + lt[10];
    let haze_w = pu(F_HAZE_W);
    if (haze_w != 0u) {
        if (dz != 0.0 && hz_finite(dz) && gain > 0.0 && hz_finite(gain)) {
            if (pu(F_HAZE_AROUND) != 0u) {
                c = ha_dehaze(c, x, y, haze_w, gain, shoulder, dz);
            } else {
                c = hz_dehaze(c, hz_coeffs(x, y, haze_w), gain, shoulder, clamp(dz, -1.0, 1.0));
            }
            shoulder = 1.0;
        }
    } else if (dz != 0.0 && pu(F_HAS_DARK) != 0u) {
        // the dark channel is a blur, not a patch minimum: never attribute more veil than the
        // pixel's own minimum channel, or dark pixels next to bright ones crush to black (#2504)
        let air = pf(F_AIR);
        let cmin = min(c.x, min(c.y, c.z));
        let d = clamp(min(select(0.0, dark[i] / pf(F_AIR_PRE), pf(F_AIR_PRE) > 0.0), select(0.0, cmin / air, air > 0.0)), 0.0, 1.0);
        if (dz > 0.0) {
            let t = max(1.0 - 0.95 * min(dz, 1.0) * d, 0.12);
            c = max((c - air * (1.0 - t)) / t, vec3<f32>(0.0));
        } else {
            let k = min(-dz, 1.0) * 0.7 * (0.35 + 0.65 * d);
            // the haze goes on after the compression, towards the airlight compressed the same way, so a darker
            // pixel's larger factor can't lift it past a brighter neighbour (`adjust_scene_pixel`)
            let air_c = air * exposure_scale(vec3<f32>(air), gain, pf(F_EXPO_KNEE));
            c = c * shoulder;
            shoulder = 1.0;
            c = c + (air_c * 0.9 - c) * k;
        }
    }
    c = c * shoulder;

    // --- local exposure / temp / tint
    if (l_exp != 0.0) {
        // a brush or mask's brightening takes the same shoulder as the global Exposure
        let lg = exp2(l_exp);
        c = c * lg;
        c = c * exposure_scale(c, lg, pf(F_EXPO_KNEE));
    }
    if (l_temp != 0.0 || l_tint != 0.0) {
        let y0 = lum2020(c);
        c = vec3<f32>(c.x * (1.0 + 0.3 * l_temp), c.y * (1.0 - 0.22 * l_tint), c.z * max(1.0 - 0.3 * l_temp, 0.0));
        let y1 = max(lum2020(c), 1e-9);
        c = c * y0 / y1;
    }

    // --- local tone in log luminance
    var l1 = l0;
    // (Exposure's compression towards white changes the pixel's luminance from `l0`'s plain gain)
    if (dz != 0.0 || l_exp != 0.0 || (pf(F_EXPO_KNEE) > 0.0 && gain > 1.0)) {
        l1 = log_lum(c);
    }
    let shift = l1 - l0;
    let base = base_p[i] + ev + shift;
    var delta = 0.0;
    let hh = pf(F_HL) + lt[4];
    let ss = pf(F_SH) + lt[5];
    if (hh != 0.0 || ss != 0.0) {
        let ws = 1.0 - sstep(-4.8, 0.3, base);
        delta += ss * 1.7 * ws * sqrt(ws);
        if (pu(F_HS_RANGE) != 0u) {
            delta += hs_range_highlights(hh, base);
        } else {
            delta += hh * 1.7 * sstep(-1.0, 2.8, base);
        }
    }
    if (lt[6] != 0.0) {
        delta += lt[6] * 0.8 * sstep(0.5, 3.0, l1);
    }
    if (lt[7] != 0.0) {
        delta += lt[7] * 0.8 * (1.0 - sstep(-6.0, -1.5, l1));
    }
    if (lt[3] != 0.0) {
        delta += lt[3] * 0.14 * clamp(l1, -6.0, 4.0);
    }
    let cl = pf(F_CLAR) + lt[9];
    if (cl != 0.0 && pu(F_HAS_CLAR) != 0u) {
        let det = clamp(l_pre - clar[i], -2.5, 2.5);
        let q = base / 3.2;
        let mid = exp(-(q * q));
        delta += cl * 0.85 * det * (0.35 + 0.65 * mid);
    }
    let tx = pf(F_TEX) + lt[8];
    if (tx != 0.0 && pu(F_HAS_TEX) != 0u) {
        let det = l_pre - tex[i];
        let tame = 1.0 - 0.6 * sstep(0.4, 1.6, abs(det));
        delta += tx * 1.1 * clamp(det, -1.0, 1.0) * tame;
    }
    let sp = lt[13] * 0.6 + pf(F_SHARPEN);
    if (pu(F_SHARPEN_V3) != 0u && sp != 0.0 && pu(F_HAS_SHP) != 0u) {
        let det = l_pre - tex[pu(F_SHP_OFF) + i];
        let sm = pf(F_SHARPEN_MASK);
        var mk = 1.0;
        if (sm > 0.0) {
            mk = sstep(sm * 0.1, sm * 0.1 + 0.06, abs(det));
        }
        delta += sp * pf(F_SHARPEN_GAIN) * 7.0 * mk * det / (1.0 + abs(det) / pf(F_SHARPEN_LIMIT));
    } else if (pu(F_SHARPEN_V3) == 0u && sp != 0.0 && pu(F_HAS_TEX) != 0u) {
        let det = l_pre - tex[i];
        let sm = pf(F_SHARPEN_MASK);
        var mk = 1.0;
        if (sm > 0.0) {
            mk = sstep(sm * 0.25, sm * 0.25 + 0.15, abs(det));
        }
        delta += sp * 1.3 * clamp(det, -0.8, 0.8) * mk;
    }
    // local Noise: smooth (or, negative, boost) small-amplitude detail, keep edges
    if (l_noise != 0.0 && pu(F_HAS_TEX) != 0u) {
        let det = l_pre - tex[i];
        delta -= clamp(l_noise, -1.0, 1.0) * 0.9 * det * (1.0 - sstep(0.1, 0.5, abs(det)));
    }
    if (delta != 0.0) {
        c = c * exp2(delta);
    }

    // --- calibration (scene linear, before the tone map)
    if (pu(F_CALIB) != 0u || pf(F_SHADOW_TINT) != 0.0) {
        c = calibrate(c);
    }

    // --- tone map: on luminance with highlight desaturation, or Apple ProRAW's in Lightroom's
    // chain (per channel, with its Highlights / Shadows)
    var d = vec3<f32>(0.0);
    if (pu(F_TONE_RGB) != 0u) {
        d = proraw_tone(c, base);
    } else {
        // --- process V41: Vibrance on the scene's light
        if (pf(F_VSTAGE) != 0.0) {
            c = vibrance_stage(c);
        }
        let yl = lum2020(c);
        let o = tone_apply(yl);
        if (pu(F_MONOTONE_CHROMA) != 0u) {
            if (yl > 1e-9) {
                d = monotone_chroma(c / yl - vec3<f32>(1.0), o, peak);
            }
        } else {
            if (pu(F_RGB_TONE) != 0u) {
                d = rgb_tone(c);
            } else if (yl > 1e-9) {
                d = c * o / yl;
            }
            let k = chroma_scale(o);
            if (k != 1.0) {
                d = vec3<f32>(o) + (d - vec3<f32>(o)) * k;
            }
            let mx = max(d.x, max(d.y, d.z));
            if (pf(F_ROLLOFF) > 0.0) {
                d = roll_off(d, mx, pf(F_ROLLOFF));
            } else if (mx > peak) {
                if (pu(F_KEEP_SAT) != 0u) {
                    d = fit_peak_hue(d, o, peak, keep_sat(d));
                } else {
                    let t = clamp((mx - peak) / max(mx - o, 1e-6), 0.0, 1.0);
                    d = d + (o - d) * t;
                }
            }
        }
    }

    // --- process V4: calibrated Contrast, Blacks
    if (pu(F_LIGHT_OPS) != 0u) {
        d = light_ops(d);
    }

    // --- from process V22 the colour mixer, then V18's Whites and tone curves
    if (pu(F_MSTAGE) != 0u) {
        d = mixer_stage(d, pu(F_MSTAGE_OFF));
    }
    if (pu(F_STAGE) != 0u) {
        d = curve_stage(d);
    }

    // --- colour
    d = color_ops(d, lt[11], lt[12]);
    if (tint_on) {
        let lab = oklab(d);
        d = oklab_inv(vec3<f32>(lab.x, lab.y + tint.x, lab.z + tint.y));
    }

    // --- the masks' own HSL mixers and Point Color, each weighted by its alpha
    if (pu(F_MASK_MIX_COUNT) != 0u) {
        d = mask_mixers(d, i, n);
    }
    if (pu(F_HAS_MPC) != 0u) {
        d = mask_points(d, i, n, nm);
    }
    let mask_grade_off = pu(F_MASK_GRADE_OFF);
    if (mask_grade_off != 0u) {
        d = mask_grades(d, i, n, nm, mask_grade_off);
    }

    // --- vignette (display linear, post-crop)
    if (pu(F_VIG) != 0u) {
        // the vignette belongs to its frame (the whole output, or the crop), not to the pixels drawn
        let fw = pf(F_VIG_SIZE);
        let fh = pf(F_VIG_SIZE + 1u);
        let aspect = fw / fh;
        let amount = pf(F_VIG_AMOUNT);
        let mixa = pf(F_VIG_ASPECT_MIX);
        let power = pf(F_VIG_POWER);
        let px = f32(x) + 0.5;
        let py = f32(y) + 0.5;
        let u = (pf(F_VIG_AFF) * px + pf(F_VIG_AFF + 2u) * py + pf(F_VIG_AFF + 4u)) / fw * 2.0 - 1.0;
        let vv = (pf(F_VIG_AFF + 1u) * px + pf(F_VIG_AFF + 3u) * py + pf(F_VIG_AFF + 5u)) / fh * 2.0 - 1.0;
        let sx = 1.0 + (aspect - 1.0) * mixa;
        let sy = 1.0 + (1.0 / aspect - 1.0) * mixa;
        let ax = abs(u * max(sx, 1.0) / max(sx, sy));
        let ay = abs(vv * max(sy, 1.0) / max(sx, sy));
        let dist = pow(pow(ax, power) + pow(ay, power), 1.0 / power);
        let start = pf(F_VIG_START);
        let t = sstep(start, start + pf(F_VIG_WIDTH), dist);
        if (t > 0.0) {
            let lum = clamp(lum2020(d), 0.0, 1.0);
            let style = pu(F_VIG_STYLE);
            if (amount < 0.0) {
                var scale = 1.0 + amount * t;
                var base = 0.0;
                if (style == 2u) {
                    // paint the corner: it settles on the paint's own level instead of scaling towards zero
                    let k = (-amount) * t;
                    scale = 1.0 - k;
                    base = PAINT_LEVEL * k;
                } else if (style == 1u) {
                    scale += (1.0 - scale) * pf(F_VIG_HL) * sstep(0.4, 1.0, lum);
                }
                if (pu(F_VIG_KEEP) != 0u) {
                    // the part up to SDR white darkens, the excess above it stays (an SDR-only profile in HDR)
                    d = min(d, vec3<f32>(1.0)) * scale + vec3<f32>(base) + max(d - 1.0, vec3<f32>(0.0));
                } else {
                    d = d * scale + vec3<f32>(base);
                }
            } else if (style == 2u) {
                let k = amount * t;
                let flat = 1.0 - PAINT_LEVEL;
                // never pulls a pixel down, so anything brighter than the paint (HDR highlights included)
                // is left alone
                d = d + max(vec3<f32>(flat) - d, vec3<f32>(0.0)) * k;
            } else if (hdr) {
                // lighten towards SDR white; never pull HDR highlights down to it
                d = d + max(1.0 - d, vec3<f32>(0.0)) * amount * t * 0.85;
            } else {
                d = d + (1.0 - d) * amount * t * 0.85;
            }
        }
    }

    // --- gamut map to the output space (desaturate towards luminance until in range);
    // soft proofing maps into the proof space first and shows that in the output space
    // (warn: 0 none, 1 destination gamut, 2 display gamut)
    var warn = 0u;
    var r: vec3<f32>;
    if (pu(F_PROOF) != 0u) {
        let q0 = mul3(mat_at(F_PROOF_M), d);
        let tq = gamut_scale(q0, vec3<f32>(pf(F_PROOF_Y), pf(F_PROOF_Y + 1u), pf(F_PROOF_Y + 2u)), peak);
        if (pu(F_PROOF_DEST_WARN) != 0u && out_of_gamut(q0, tq)) {
            warn = 1u;
        }
        r = mul3(mat_at(F_PROOF_OUT), gamut_apply(q0, vec3<f32>(pf(F_PROOF_Y), pf(F_PROOF_Y + 1u), pf(F_PROOF_Y + 2u)), tq, peak));
    } else {
        r = mul3(mat_at(F_OUT_M), d);
    }
    let oy = vec3<f32>(pf(F_OUT_Y), pf(F_OUT_Y + 1u), pf(F_OUT_Y + 2u));
    let tg = gamut_scale(r, oy, peak);
    if (pu(F_PROOF) != 0u && pu(F_PROOF_DISP_WARN) != 0u && warn == 0u && out_of_gamut(r, tg)) {
        warn = 2u;
    }
    r = gamut_apply(r, oy, tg, peak);

    // --- encode, curves, grain
    var e = vec3<f32>(encode_srgb(r.x), encode_srgb(r.y), encode_srgb(r.z));
    if (deep) {
        // the exact curve; an HDR render's values above SDR white encode above 1
        let q = select(clamp(r, vec3<f32>(0.0), vec3<f32>(1.0)), max(r, vec3<f32>(0.0)), hdr);
        e = vec3<f32>(srgb_exact(q.x), srgb_exact(q.y), srgb_exact(q.z));
    }
    if (pu(F_CURVES) != 0u) {
        let e0 = e;
        e = vec3<f32>(curve(0u, e.x), curve(1u, e.y), curve(2u, e.z));
        let rs = pf(F_REFINE_SAT);
        if (rs < 1.0) {
            e = refine_saturation(e0, e, rs);
        }
    }
    // --- the masks' local Curves, in mask order, each weighted by its mask (`finish::apply_local_curves`)
    if (pu(F_LCURVES) != 0u) {
        for (var m = 0u; m < nm; m++) {
            let a = masks[m * n + i];
            if (a > 0.0) {
                e = vec3<f32>(local_curve(m, 0u, e.x, a, nm), local_curve(m, 1u, e.y, a, nm), local_curve(m, 2u, e.z, a, nm));
            }
        }
    }
    // 1 with the photo's own Amount; with local grain the per-pixel amount (the model is at Amount 100)
    let grain_scale = select(1.0, clamp(pf(F_GRAIN_BASE) + lt[17], 0.0, 1.0), pu(F_GRAIN_LOCAL) != 0u);
    if (pu(F_GRAIN) != 0u && grain_scale > 0.0) {
        let px = f32(x) + 0.5;
        let py = f32(y) + 0.5;
        let gx = pf(F_GRAIN_AFF) * px + pf(F_GRAIN_AFF + 2u) * py + pf(F_GRAIN_AFF + 4u);
        let gy = pf(F_GRAIN_AFF + 1u) * px + pf(F_GRAIN_AFF + 3u) * py + pf(F_GRAIN_AFF + 5u);
        if (pu(F_GRAIN_MODEL) == 1u) {
            e = crystal_grain(e, gx, gy, grain_scale);
        } else {
            let sc = pf(F_GRAIN_SC);
            let rough = pf(F_GRAIN_ROUGH);
            let seed = pu(F_GRAIN_SEED);
            var g = grain_noise(gx * sc, gy * sc, seed);
            g = g * (1.0 - rough * 0.5) + grain_noise(gx * sc * 2.3, gy * sc * 2.3, seed ^ 0x55u) * rough * 0.7;
            var lum = 0.2126 * e.x + 0.7152 * e.y + 0.0722 * e.z;
            if (hdr) {
                lum = clamp(lum, 0.0, 1.0);
            }
            let k = pf(F_GRAIN_AMT) * grain_scale * g * (0.35 + 2.6 * lum * (1.0 - lum));
            e = e + k;
        }
    }
    if (pu(F_LUT) != 0u) {
        let clips = hdr && pu(F_LUT_CLIP) != 0u;
        let extend_lut = hdr && pu(F_LUT_EXTEND) != 0u;
        // (`lut_hdr` in finish.rs) a colour table that clips to its space is baked over that space
        // past SDR white and below 0: the colour is held to the table's space (`lut_hold`), which lies within the
        // bake's domain, never to the output's 0-1 first
        let lo = select(vec3<f32>(0.0), vec3<f32>(pf(F_LUT_MIN), pf(F_LUT_MIN + 1u), pf(F_LUT_MIN + 2u)), clips);
        let hi = select(vec3<f32>(1.0), max(vec3<f32>(pf(F_LUT_MAX), pf(F_LUT_MAX + 1u), pf(F_LUT_MAX + 2u)), lo), clips);
        // (a branch, not `select`: `select` evaluates both sides, so every pixel would pay for `lut_hold` whenever a
        // table is on, SDR and tables that don't clip included)
        if (extend_lut) {
            e = lut_extend(e);
        } else if (pu(F_LUT_CONTINUE) != 0u) {
            e = lut_continue(e);
        } else {
            var held = e;
            if (clips) {
                held = lut_hold(e);
            }
            let lc = clamp(held, lo, hi);
            let two = clips && (any(hi > vec3<f32>(1.0)) || any(lo < vec3<f32>(0.0)));
            let m = lut_apply(select(lc, lut_hdr_axis(lc, lo, hi), two));
            if (hdr) {
                // the LUT sees SDR values; the part above SDR white is carried over, except through a
                // colour table that clips to its space (its result is all there is)
                let base = select(e, lc, clips);
                e = base + (m - lc) * pf(F_LUT_AMT);
            } else {
                e = e + (m - e) * pf(F_LUT_AMT);
            }
        }
    }
    if (warn == 1u) {
        e = vec3<f32>(PROOF_DEST_R, PROOF_DEST_G, PROOF_DEST_B);
    } else if (warn == 2u) {
        e = vec3<f32>(PROOF_DISP_R, PROOF_DISP_G, PROOF_DISP_B);
    }
    if (deep) {
        // `finish_deep`: integer samples use the output transfer curve and round without dithering.
        // Float samples stay linear up to peak (1 for SDR). The high bit marks every written word
        // so valid zeros differ from the cleared output.
        let o3 = 3u * i;
        for (var k = 0u; k < 3u; k++) {
            var word = 0u;
            if (e[k] > 0.0) {
                if (depth == DEEP_U16) {
                    word = u32(clamp(out_encode(e[k]), 0.0, 1.0) * 65535.0 + 0.5);
                } else {
                    word = bitcast<u32>(min(srgb_linear(e[k]), peak));
                }
            }
            out[o3 + k] = word | DEEP_WRITTEN;
        }
        return;
    }
    e = vec3<f32>(out_encode(e.x), out_encode(e.y), out_encode(e.z));
    let abs_x = u32(pf(F_VIG_VIEW)) + x;
    let abs_y = u32(pf(F_VIG_VIEW + 1u)) + y;
    let dither = (BAYER_8X8[(abs_y & 7u) * 8u + (abs_x & 7u)] + 0.5) / 64.0;
    out[i] = enc8(e.x, dither) | (enc8(e.y, dither) << 8u) | (enc8(e.z, dither) << 16u) | (255u << 24u);
}
