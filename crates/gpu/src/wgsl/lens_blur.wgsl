// Weighted cells, fractional disc blur, and reconstruction for pipeline/src/lens_blur.rs.
// P starts with batch bounds and image width. Gather and disc then take image height,
// one grid, CoC weight bounds, gain, minimum weight and radius. Compose takes the
// level count followed by all grid parameters in level order.

struct LensGrid {
    size: vec2<u32>,
    scale: u32,
    shift: vec2<u32>,
    offset: u32,
}

fn lens_grid(at: u32) -> LensGrid {
    return LensGrid(vec2<u32>(pu(at), pu(at + 1u)), pu(at + 2u), vec2<u32>(pu(at + 3u), pu(at + 4u)), pu(at + 5u));
}

fn cell_bounds(i: u32) -> vec4<u32> {
    let g = lens_grid(4u);
    let cell = vec2<u32>(i % g.size.x, i / g.size.x);
    let lo = max(cell * g.scale, g.shift) - g.shift;
    let hi = min((cell + vec2<u32>(1u)) * g.scale - g.shift, vec2<u32>(pu(2), pu(3)));
    return vec4<u32>(lo, hi);
}

fn weighted_pixel(i: u32) -> vec4<f32> {
    let j = 3u * i;
    let rgb = vec3<f32>(src[j], src[j + 1u], src[j + 2u]);
    // Omit non-finite RGB before it can spread to neighbouring pixels.
    let exponent = vec3<u32>(0x7f800000u);
    if any((bitcast<vec3<u32>>(rgb) & exponent) == exponent) {
        return vec4<f32>(0.0);
    }
    let weight = pf(13) + sstep(pf(10), pf(11), coc[i]);
    let gain = 1.0 + pf(12) * sstep(0.5, 1.0, lum2020(rgb));
    return vec4<f32>(rgb * (gain * weight), weight);
}

// One invocation per cell on the fine grids.
@compute @workgroup_size(256)
fn lens_gather(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = pu(0) + id.x;
    if i >= pu(1) {
        return;
    }
    let b = cell_bounds(i);
    var sum = vec4<f32>(0.0);
    for (var y = b.y; y < b.w; y++) {
        for (var x = b.x; x < b.z; x++) {
            sum += weighted_pixel(y * pu(2) + x);
        }
    }
    cells[i] = sum;
}

// A full group reads a coarse cell, with consecutive lanes reading consecutive pixels.
var<workgroup> gather_sums: array<vec4<f32>, 64>;

@compute @workgroup_size(64)
fn lens_gather_group(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let i = pu(0) + group.x;
    let b = cell_bounds(i);
    let width = b.z - b.x;
    let count = width * (b.w - b.y);
    var sum = vec4<f32>(0.0);
    for (var j = lane; j < count; j += 64u) {
        let x = b.x + j % width;
        let y = b.y + j / width;
        sum += weighted_pixel(y * pu(2) + x);
    }
    gather_sums[lane] = sum;
    workgroupBarrier();
    for (var stride = 32u; stride > 0u; stride /= 2u) {
        if lane < stride {
            gather_sums[lane] += gather_sums[lane + stride];
        }
        workgroupBarrier();
    }
    if lane == 0u {
        cells[i] = gather_sums[0];
    }
}

@compute @workgroup_size(256)
fn lens_disc(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = pu(0) + id.x;
    if i >= pu(1) {
        return;
    }
    let g = lens_grid(4u);
    let w = i32(g.size.x);
    let h = i32(g.size.y);
    let x = i32(i % g.size.x);
    let y = i32(i / g.size.x);
    let rho = pf(14);
    let n = i32(floor(rho));
    var acc = vec4<f32>(0.0);
    for (var dy = max(-n, -y); dy <= min(n, h - 1 - y); dy++) {
        let half_width = sqrt(max(0.0, rho * rho - f32(dy * dy)));
        let hw = i32(floor(half_width));
        let frac = half_width - f32(hw);
        let row = (y + dy) * w;
        // Interior cells are whole. The two ends contribute their fractional coverage.
        for (var xx = max(0, x - hw); xx <= min(w - 1, x + hw); xx++) {
            acc += cells[u32(row + xx)];
        }
        if frac > 0.0 {
            let left = x - hw - 1;
            let right = x + hw + 1;
            if left >= 0 {
                acc += frac * cells[u32(row + left)];
            }
            if right < w {
                acc += frac * cells[u32(row + right)];
            }
        }
    }
    var rgb = vec3<f32>(0.0);
    if acc.w > 0.0 {
        rgb = acc.xyz / acc.w;
    }
    let j = g.offset + 3u * i;
    blurred[j] = rgb.x;
    blurred[j + 1u] = rgb.y;
    blurred[j + 2u] = rgb.z;
}

fn grid_rgb(p: vec2<i32>, g: LensGrid) -> vec3<f32> {
    let last = vec2<i32>(g.size) - vec2<i32>(1);
    let q = vec2<u32>(clamp(p, vec2<i32>(0), last));
    let j = g.offset + 3u * (q.y * g.size.x + q.x);
    return vec3<f32>(blurred[j], blurred[j + 1u], blurred[j + 2u]);
}

fn sample_level(p: vec2<u32>, level: u32) -> vec3<f32> {
    let g = lens_grid(4u + 6u * (level - 1u));
    let center = vec2<f32>(p + g.shift) + vec2<f32>(0.5);
    let at = center / f32(g.scale) - vec2<f32>(0.5);
    let base = floor(at);
    let frac = at - base;
    let xy = vec2<i32>(base);
    let a = grid_rgb(xy, g);
    let b = grid_rgb(xy + vec2<i32>(1, 0), g);
    let c = grid_rgb(xy + vec2<i32>(0, 1), g);
    let d = grid_rgb(xy + vec2<i32>(1, 1), g);
    let top = a + (b - a) * frac.x;
    let bottom = c + (d - c) * frac.x;
    return top + (bottom - top) * frac.y;
}

@compute @workgroup_size(256)
fn lens_compose(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = pu(0) + id.x;
    if i >= pu(1) {
        return;
    }
    let levels = pu(3);
    let t = clamp(coc[i], 0.0, 1.0) * f32(levels);
    if t == 0.0 {
        return;
    }
    let j = 3u * i;
    let p = vec2<u32>(i % pu(2), i / pu(2));
    var rgb: vec3<f32>;
    if t == f32(levels) {
        rgb = sample_level(p, levels);
    } else {
        let lower = min(u32(t), levels - 1u);
        if lower == 0u {
            rgb = vec3<f32>(src[j], src[j + 1u], src[j + 2u]);
        } else {
            rgb = sample_level(p, lower);
        }
        let blend = t - f32(lower);
        if blend != 0.0 {
            let upper = sample_level(p, lower + 1u);
            rgb = rgb + (upper - rgb) * blend;
        }
    }
    src[j] = rgb.x;
    src[j + 1u] = rgb.y;
    src[j + 2u] = rgb.z;
}
