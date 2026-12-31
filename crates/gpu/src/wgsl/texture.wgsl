// Process V57's Texture: what each pixel stands out by from its neighbours (`lightcraft_pipeline::texture::own`; keep
// in step with it). `texture_cells` compares the pixels of each cell with some levels of brightness, the kernels of
// `gauss.wgsl` blur the cells, and `texture_gather` adds up what each pixel reads between its two levels and four cells.
// P: w, h (the picture), cw, ch (the cells), s (the side of a cell, px), first (level of this pass), n (levels in it).
// Bindings: log_l, cells, dst. The cells hold their levels row by row, `(j * n + k) * cw + i`: a picture `cw` wide for
// the horizontal blur and one `cw * n` wide for the vertical blur.

const TEXTURE_ALIKE: f32 = 1.15;
const TEXTURE_LOWEST: f32 = -12.0;
const TEXTURE_PER_STOP: f32 = 4.0;
const TEXTURE_LEVELS: u32 = 80u;

// `texture::shade`
fn shade(l: f32) -> f32 {
    return clamp(l, TEXTURE_LOWEST, TEXTURE_LOWEST + f32(TEXTURE_LEVELS - 1u) / TEXTURE_PER_STOP);
}

@compute @workgroup_size(16, 16)
fn texture_cells(@builtin(global_invocation_id) g: vec3<u32>) {
    let size = vec2<i32>(i32(pu(0u)), i32(pu(1u)));
    let cw = pu(2u);
    if (g.x >= cw || g.y >= pu(3u)) {
        return;
    }
    let s = i32(pu(4u));
    let first = pu(5u);
    let n = min(pu(6u), 8u);
    // `texture::tent` in both directions
    let c = vec2<i32>(g.xy);
    let lo = max(((2 * c - 1) * s + 1) >> vec2<u32>(1u), vec2<i32>(0));
    let hi = min(((2 * c + 3) * s) >> vec2<u32>(1u), size);
    let centre = (2 * c + 1) * s;
    var sums: array<f32, 8>;
    var total = 0.0;
    for (var y = lo.y; y < hi.y; y++) {
        let wy = f32(2 * s - abs(2 * y + 1 - centre.y));
        for (var x = lo.x; x < hi.x; x++) {
            let weight = wy * f32(2 * s - abs(2 * x + 1 - centre.x));
            let l = shade(log_l[u32(y * size.x + x)]);
            total += weight;
            for (var k = 0u; k < n; k++) {
                let d = TEXTURE_LOWEST + f32(first + k) / TEXTURE_PER_STOP - l;
                sums[k] += weight * d / (1.0 + d * d * (1.0 / (TEXTURE_ALIKE * TEXTURE_ALIKE)));
            }
        }
    }
    for (var k = 0u; k < n; k++) {
        dst[(g.y * n + k) * cw + g.x] = sums[k] / total;
    }
}

@compute @workgroup_size(16, 16)
fn texture_gather(@builtin(global_invocation_id) g: vec3<u32>) {
    let w = pu(0u);
    if (g.x >= w || g.y >= pu(1u)) {
        return;
    }
    let cw = pu(2u);
    let first = pu(5u);
    let n = pu(6u);
    let i = g.y * w + g.x;
    // `texture::between` in both directions
    let end = vec2<u32>(cw - 1u, pu(3u) - 1u);
    let p = max((vec2<f32>(g.xy) + 0.5) / f32(pu(4u)) - 0.5, vec2<f32>(0.0));
    let a = min(vec2<u32>(p), end);
    let b = min(a + 1u, end);
    let f = p - vec2<f32>(a);
    // `texture::level`
    let q = (shade(log_l[i]) - TEXTURE_LOWEST) * TEXTURE_PER_STOP;
    let below = u32(q);
    let part = q - f32(below);
    // the first pass finds whatever the buffer held before
    var own = 0.0;
    if (first != 0u) {
        own = dst[i];
    }
    for (var m = 0u; m < 2u; m++) {
        let which = below + m;
        if (which < first || which >= first + n) {
            continue;
        }
        let top = (a.y * n + which - first) * cw;
        let bottom = (b.y * n + which - first) * cw;
        let v = mix(mix(cells[top + a.x], cells[top + b.x], f.x), mix(cells[bottom + a.x], cells[bottom + b.x], f.x), f.y);
        own += select(1.0 - part, part, m == 1u) * v;
    }
    dst[i] = own;
}
