// dst = a + b, four values a thread (the residual connections of the nonlocal denoiser).

struct P {
    total4: u32,
    a: u32,
    b: u32,
    c: u32,
}

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> x: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> y: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(256)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) lid: u32) {
    let i = (wg.y * 8192u + wg.x) * 256u + lid;
    if (i >= p.total4) {
        return;
    }
    dst[i] = x[i] + y[i];
}
