// Space-to-depth for the nonlocal denoiser's 2 x 2, stride-2 convolutions: output pixel (y, x) holds the input pixels
// (2y + dy, 2x + dx) side by side, channel (dy * 2 + dx) * cin + ci, so the convolution is then a 1 x 1 one.

struct P {
    oh: u32,
    ow: u32,
    c4: u32,
    total: u32,
}

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(256)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) lid: u32) {
    let i = (wg.y * 8192u + wg.x) * 256u + lid;
    if (i >= p.total) {
        return;
    }
    let per = 4u * p.c4;
    let q = i % per;
    let pix = i / per;
    let t = q / p.c4;
    let c = q % p.c4;
    let y = 2u * (pix / p.ow) + t / 2u;
    let x = 2u * (pix % p.ow) + t % 2u;
    dst[i] = src[(y * (2u * p.ow) + x) * p.c4 + c];
}
