// The nonlocal denoiser's grouped 1 x 1 transform: each channel's K neighbours are mixed by a K x K matrix of its own.
// Weights [group][in][out]. One thread makes one output value.

struct P {
    hw: u32,
    groups: u32,
    k: u32,
    total: u32,
}

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> src: array<f32>;
@group(0) @binding(2) var<storage, read> wgt: array<f32>;
@group(0) @binding(3) var<storage, read_write> dst: array<f32>;

@compute @workgroup_size(256)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) lid: u32) {
    let i = (wg.y * 8192u + wg.x) * 256u + lid;
    if (i >= p.total) {
        return;
    }
    let ck = p.groups * p.k;
    let o = i % ck;
    let pix = i / ck;
    let g = o / p.k;
    let ol = o % p.k;
    let row = pix * ck + g * p.k;
    let w0 = g * p.k * p.k + ol;
    var acc = 0.0;
    for (var il = 0u; il < p.k; il++) {
        acc += src[row + il] * wgt[w0 + il * p.k];
    }
    dst[i] = acc;
}
