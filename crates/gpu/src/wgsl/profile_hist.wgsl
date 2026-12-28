// Histogram of the 8-bit proxy after converting its primaries to sRGB.
// P[6..18] is the CMS matrix in RGB row order, with one offset per row.
// srgb holds the input decode table (256 entries) followed by the output shaper.

fn profile_channel(row: u32, rgb: vec3<f32>) -> u32 {
    let x = pf(row + 3u) + pf(row) * rgb.r + pf(row + 1u) * rgb.g + pf(row + 2u) * rgb.b;
    // Match the CMS's fourth-root interpolation and 8-bit quantization.
    let u = sqrt(sqrt(clamp(x, 0.0, 1.0))) * 4095.0;
    let i = min(u32(u), 4094u);
    let a = srgb[256u + i];
    let b = srgb[257u + i];
    let v = clamp(a + (b - a) * (u - f32(i)), 0.0, 1.0);
    return u32(v * 255.0 + 0.5);
}

@compute @workgroup_size(16, 16)
fn profile_histogram(@builtin(global_invocation_id) g: vec3<u32>) {
    if (g.x >= pu(3u) || g.y >= pu(4u)) {
        return;
    }
    let proxy = histogram_pixel(g.xy) & 0x00ffffffu;
    let rgb = vec3(srgb[proxy & 255u], srgb[(proxy >> 8u) & 255u], srgb[proxy >> 16u]);
    let r = profile_channel(6u, rgb);
    let gg = profile_channel(10u, rgb);
    let b = profile_channel(14u, rgb);
    bin_rgb(r | (gg << 8u) | (b << 16u));
    // The blank-render check uses the proxy, like the image readback path.
    if (proxy != 0u && atomicLoad(&bins[1026u]) == 0u) {
        atomicStore(&bins[1026u], 1u);
    }
}
