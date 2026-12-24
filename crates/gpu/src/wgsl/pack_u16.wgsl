// Two adjacent RGB pixels share the middle of three packed words. Each pair and each
// completion word has a single writer. The odd final pixel uses only two payload words.
var<workgroup> valid_pixels: array<u32, 256>;
var<workgroup> partial_counts: array<u32, 32>;

fn rgb16(pixel: u32) -> vec3<u32> {
    let i = 3u * pixel;
    return vec3<u32>(marked[i], marked[i + 1u], marked[i + 2u]);
}

fn complete(rgb: vec3<u32>) -> u32 {
    return ((rgb.x & rgb.y & rgb.z) & DEEP_WRITTEN) >> 31u;
}

@compute @workgroup_size(256)
fn pack_u16(@builtin(workgroup_id) gid: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let n = pu(0u);
    let group = pu(1u) + gid.x;
    let pixel = group * U16_PACK_PIXELS + lane * 2u;
    var valid = 0u;
    if (pixel < n) {
        let a = rgb16(pixel);
        let lo = a & vec3<u32>(0xffffu);
        let base = 3u * (pixel / 2u);
        dst[base] = lo.x | (lo.y << 16u);
        valid = complete(a);
        var middle = lo.z;
        if (pixel + 1u < n) {
            let b = rgb16(pixel + 1u);
            let hi = b & vec3<u32>(0xffffu);
            middle |= hi.x << 16u;
            dst[base + 2u] = hi.y | (hi.z << 16u);
            valid += complete(b);
        }
        dst[base + 1u] = middle;
    }
    // Workgroup memory is not pre-cleared. Inactive lanes contribute zero.
    valid_pixels[lane] = valid;
    workgroupBarrier();

    // Reduce counts within the group, then write one word after the sample payload.
    if (lane < 32u) {
        var count = 0u;
        for (var i = lane; i < 256u; i += 32u) {
            count += valid_pixels[i];
        }
        partial_counts[lane] = count;
    }
    workgroupBarrier();
    if (lane == 0u) {
        var count = 0u;
        for (var i = 0u; i < 32u; i++) {
            count += partial_counts[i];
        }
        dst[(3u * n + 1u) / 2u + group] = count;
    }
}
