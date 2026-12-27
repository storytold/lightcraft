// Mask evaluation (`lightcraft_pipeline::masks`): one component shape → `c`, then combined into
// the mask's alpha plane. Bindings: img (rgb, pre-exposure), log_l, aux (shape data), c, alpha.

// Position of output pixel (x, y) in long-edge units: P[4..10] = affine (a, b, c, d, e, f).
fn pos(x: u32, y: u32) -> vec2<f32> {
    let px = f32(x) + 0.5;
    let py = f32(y) + 0.5;
    return vec2<f32>(pf(4u) * px + pf(6u) * py + pf(8u), pf(5u) * px + pf(7u) * py + pf(9u));
}

// P: w, h, kind, invert, affine[6], then per kind:
//   0 linear: a.xy, d.xy, |d|²         1 radial: centre.xy, cos, sin, rx, ry, feather, invert
//   2 luminance range: lo, hi, lo feather, hi feather, ev
//   3 colour range: tol, gain, sample count (OkLab triples in aux)
//   4 brush: stroke count (stroke records + dabs in aux)
// `masks::chromaticity` of pixel i.
fn chroma_at(i: u32) -> vec3<f32> {
    let c = vec3<f32>(img[3u * i], img[3u * i + 1u], img[3u * i + 2u]);
    return c / max(lum2020(c), 1e-6);
}

// `masks::auto_similarity`.
fn auto_similarity(l: f32, ch: vec3<f32>, rl: f32, rch: vec3<f32>) -> f32 {
    let dl = (l - rl) / AUTO_TOL_EV;
    let dc = length(ch - rch) / AUTO_TOL_CHROMA;
    return 1.0 - sstep(0.5, 1.0, sqrt(dl * dl + dc * dc));
}

@compute @workgroup_size(16, 16)
fn shape(@builtin(global_invocation_id) g: vec3<u32>) {
    shape_impl(g, false);
}

// Separate entry points keep the dab stride constant in the inner loop.
@compute @workgroup_size(16, 16)
fn shape_pressure(@builtin(global_invocation_id) g: vec3<u32>) {
    shape_impl(g, true);
}

fn shape_impl(g: vec3<u32>, varying_pressure: bool) {
    let w = pu(0u);
    let h = pu(1u);
    if (g.x >= w || g.y >= h) {
        return;
    }
    let i = g.y * w + g.x;
    let kind = pu(2u);
    var v = 0.0;
    if (kind == 0u) {
        let p = pos(g.x, g.y);
        let a = vec2<f32>(pf(10u), pf(11u));
        let d = vec2<f32>(pf(12u), pf(13u));
        let t = dot(p - a, d) / pf(14u);
        v = 1.0 - sstep(0.0, 1.0, t);
    } else if (kind == 1u) {
        let p = pos(g.x, g.y);
        let d = p - vec2<f32>(pf(10u), pf(11u));
        let co = pf(12u);
        let s = pf(13u);
        let x = d.x * co - d.y * s;
        let y = d.x * s + d.y * co;
        let qx = x / pf(14u);
        let qy = y / pf(15u);
        let r = sqrt(qx * qx + qy * qy);
        let f = pf(16u);
        v = 1.0 - sstep(1.0 - max(f, 0.01), 1.0, r);
        if (pu(17u) != 0u) {
            v = 1.0 - v;
        }
    } else if (kind == 2u) {
        let lo = pf(10u);
        let hi = pf(11u);
        let y = clamp((log_l[i] + pf(14u) + 8.0) / 12.0, 0.0, 1.0);
        v = sstep(lo - pf(12u), lo, y) * (1.0 - sstep(hi, hi + pf(13u), y));
    } else if (kind == 3u) {
        let tol = pf(10u);
        let gain = pf(11u);
        let c = vec3<f32>(img[3u * i], img[3u * i + 1u], img[3u * i + 2u]) * gain;
        let lab = oklab(c / (1.0 + c));
        var best = 3.402823e38;
        for (var k = 0u; k < pu(12u); k++) {
            let s = vec3<f32>(aux[3u * k], aux[3u * k + 1u], aux[3u * k + 2u]);
            let da = lab.y - s.y;
            let db = lab.z - s.z;
            let dl = lab.x - s.x;
            best = min(best, sqrt(da * da + db * db + 0.25 * (dl * dl)));
        }
        v = 1.0 - sstep(tol * 0.5, tol, best);
    } else if (kind == 4u) {
        // stroke record: dab offset, dab count, r, hard, density, rule (0 max, 1 erase, 2 paint that adds
        // its coverage: StrokeRule; plus 4 for a further piece of the ⇧-click line of the stroke before it,
        // masks::BrushDabs::joins), bbox x0 y0 x1 y1, auto,
        // the edge feathered by stroke (process V16: build-up times the highest dab falloff)
        let px = f32(g.x) + 0.5;
        let py = f32(g.y) + 0.5;
        let lp = log_l[i];
        let chp = chroma_at(i);
        let stride = select(3u, 5u, varying_pressure);
        // the open ⇧-click line of pieces whose rule is not max: their coverage by max, combined with v once,
        // by the line's rule, when the line ends (a stroke of one piece is a line too)
        var line = 0.0;
        var line_rule = 0u;
        for (var k = 0u; k < pu(10u); k++) {
            let o = 12u * k;
            let code = u32(aux[o + 5u]);
            let rule = code & 3u;
            if (code < 4u || rule != line_rule) {
                // a stroke that is no further piece of the open line ends it
                v = by_rule(v, line, line_rule);
                line = 0.0;
                line_rule = rule;
            }
            let auto_mask = aux[o + 10u] != 0.0;
            let by_stroke = aux[o + 11u] != 0.0;
            if (px < aux[o + 6u] || py < aux[o + 7u] || px > aux[o + 8u] || py > aux[o + 9u]) {
                continue;
            }
            let off = u32(aux[o]);
            let cnt = u32(aux[o + 1u]);
            let stroke_r = aux[o + 2u];
            let stroke_hard = aux[o + 3u];
            var keep = 1.0;
            var edge = 0.0;
            for (var dab = 0u; dab < cnt; dab++) {
                // dab record: centre x, y, flow, and (with varying pressure) radius and hard core
                let j = off + stride * dab;
                let x = aux[j];
                let y = aux[j + 1u];
                let dx = px - x;
                let dy = py - y;
                let flow = aux[j + 2u];
                var r = stroke_r;
                var hard = stroke_hard;
                if (varying_pressure) {
                    r = aux[j + 3u];
                    hard = aux[j + 4u];
                }
                let dd = sqrt(dx * dx + dy * dy);
                if (dd > r) {
                    continue;
                }
                var a = 1.0;
                if (dd > hard) {
                    a = 1.0 - sstep(hard, r, dd);
                }
                var sim = 1.0;
                if (auto_mask) {
                    let rx = min(u32(max(floor(x), 0.0)), w - 1u);
                    let ry = min(u32(max(floor(y), 0.0)), h - 1u);
                    let ri = ry * w + rx;
                    sim = auto_similarity(lp, chp, log_l[ri], chroma_at(ri));
                }
                if (by_stroke) {
                    // masks::feather_dab (never an Auto Mask stroke): the build-up grows by the flow,
                    // the edge keeps the highest falloff; a dab with no Flow changes neither
                    if (flow > 0.0) {
                        keep *= 1.0 - flow;
                        edge = max(edge, a);
                    }
                } else {
                    keep *= 1.0 - a * sim * flow;
                }
            }
            var sa = min(1.0 - keep, aux[o + 4u]);
            if (by_stroke) {
                // masks::stroke_coverage
                sa = min((1.0 - keep) * edge, aux[o + 4u]);
            }
            if (rule == 0u) {
                v = max(v, sa);
            } else {
                line = max(line, sa);
            }
        }
        v = by_rule(v, line, line_rule);
    }
    if (pu(3u) != 0u) {
        v = 1.0 - v;
    }
    c[i] = v;
}

// A brush's coverage v with a line's coverage a combined by the line's rule (StrokeRule: 1 erase, 2 add; the
// line of max strokes holds nothing).
fn by_rule(v: f32, a: f32, rule: u32) -> f32 {
    if (rule == 1u) {
        return v * (1.0 - a);
    }
    if (rule == 2u) {
        return v + a - v * a;
    }
    return v;
}

// Combine `c` into mask plane P[2]: P[3] = 0 copy, 1 add (max), 2 subtract, 3 intersect, 4 add
// coverage (a + v - a·v, masks::BrushDabs::accumulate).
@compute @workgroup_size(256)
fn combine(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    let n = pu(0u);
    if (i >= n) {
        return;
    }
    let j = pu(2u) * n + i;
    let op = pu(3u);
    let a = alpha[j];
    let v = c[i];
    if (op == 0u) {
        alpha[j] = v;
    } else if (op == 1u) {
        alpha[j] = max(a, v);
    } else if (op == 2u) {
        alpha[j] = a * (1.0 - v);
    } else if (op == 4u) {
        alpha[j] = a + v - a * v;
    } else {
        alpha[j] = a * v;
    }
}

// Finish mask plane P[2]: P[3] = invert, P[4] = amount (applied when ≠ 1).
@compute @workgroup_size(256)
fn finalize(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    let n = pu(0u);
    if (i >= n) {
        return;
    }
    let j = pu(2u) * n + i;
    var a = alpha[j];
    if (pu(3u) != 0u) {
        a = 1.0 - a;
    }
    let amt = pf(4u);
    if (abs(amt - 1.0) > 1e-6) {
        a = a * amt;
    }
    alpha[j] = a;
}
