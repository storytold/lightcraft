// The nonlocal denoiser's neighbour gather: for every pixel, its nh x nw neighbourhood moved by learned offsets and
// sampled bilinearly (zero outside the picture), as deformable convolution samples (Dai et al., arXiv 1703.06211).
// The offsets are the offset network's raw outputs; MAX_SEARCH * tanh bounds them here. Out: channel ch's neighbour n
// at ch * K + n. One thread makes four channels of one neighbour of one pixel.

struct P {
    h: u32,
    w: u32,
    c4: u32,
    nh: u32,
    nw: u32,
    offc: u32,
    total: u32,
    zero: u32,
}

const MAX_SEARCH: f32 = 9.0;

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> off: array<f32>;
@group(0) @binding(3) var<storage, read_write> dst: array<f32>;

fn at(y: i32, x: i32, c: u32) -> vec4<f32> {
    if (y < 0 || x < 0 || y >= i32(p.h) || x >= i32(p.w)) {
        return vec4<f32>(0.0);
    }
    return src[(u32(y) * p.w + u32(x)) * p.c4 + c];
}

@compute @workgroup_size(256)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) lid: u32) {
    let i = (wg.y * 8192u + wg.x) * 256u + lid;
    if (i >= p.total) {
        return;
    }
    let k = p.nh * p.nw;
    let c = i % p.c4;
    let rest = i / p.c4;
    let n = rest % k;
    let pix = rest / k;
    let dy = MAX_SEARCH * tanh(off[pix * p.offc + 2u * n]);
    let dx = MAX_SEARCH * tanh(off[pix * p.offc + 2u * n + 1u]);
    let y = f32(pix / p.w) - f32(p.nh / 2u) + f32(n / p.nw) + dy;
    let x = f32(pix % p.w) - f32(p.nw / 2u) + f32(n % p.nw) + dx;
    var v = vec4<f32>(0.0);
    if (y > -1.0 && y < f32(p.h) && x > -1.0 && x < f32(p.w)) {
        let y0 = floor(y);
        let x0 = floor(x);
        let ly = y - y0;
        let lx = x - x0;
        let iy = i32(y0);
        let ix = i32(x0);
        v = at(iy, ix, c) * ((1.0 - ly) * (1.0 - lx)) + at(iy, ix + 1, c) * ((1.0 - ly) * lx)
            + at(iy + 1, ix, c) * (ly * (1.0 - lx)) + at(iy + 1, ix + 1, c) * (ly * lx);
    }
    let base = pix * (p.c4 * 4u * k) + (c * 4u) * k + n;
    dst[base] = v.x;
    dst[base + k] = v.y;
    dst[base + 2u * k] = v.z;
    dst[base + 3u * k] = v.w;
}
