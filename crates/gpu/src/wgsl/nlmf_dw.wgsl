// The nonlocal denoiser's depthwise convolution (one k x k filter per channel, "same" zero padding), NHWC, four channels
// a thread. On the way out: nothing, a ReLU (act 1), or, with `gated`, the shrinkage `gate * sigmoid(v)`.

struct P {
    h: u32,
    w: u32,
    c4: u32,
    k: u32,
    act: u32,
    gated: u32,
    total: u32,
    zero: u32,
}

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> src: array<vec4<f32>>;
// tap-major: [ky * k + kx][c4]
@group(0) @binding(2) var<storage, read> wgt: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> gate: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(256)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) lid: u32) {
    let i = (wg.y * 8192u + wg.x) * 256u + lid;
    if (i >= p.total) {
        return;
    }
    let c = i % p.c4;
    let pix = i / p.c4;
    let y = i32(pix / p.w);
    let x = i32(pix % p.w);
    let pad = i32(p.k / 2u);
    var acc = vec4<f32>(0.0);
    for (var ky = 0u; ky < p.k; ky++) {
        let yy = y + i32(ky) - pad;
        if (yy < 0 || yy >= i32(p.h)) {
            continue;
        }
        for (var kx = 0u; kx < p.k; kx++) {
            let xx = x + i32(kx) - pad;
            if (xx < 0 || xx >= i32(p.w)) {
                continue;
            }
            acc += src[(u32(yy) * p.w + u32(xx)) * p.c4 + c] * wgt[(ky * p.k + kx) * p.c4 + c];
        }
    }
    if (p.gated != 0u) {
        acc = gate[i] / (vec4<f32>(1.0) + exp(-acc));
    } else if (p.act == 1u) {
        acc = max(acc, vec4<f32>(0.0));
    }
    dst[i] = acc;
}
