// Device-encode each pixel of the proxy, writing with the stride required for a texture copy.
// curves[i] packs all three channel tables' entries at input byte i.
@compute @workgroup_size(16, 16)
fn correct_rows(@builtin(global_invocation_id) g: vec3<u32>) {
    if (g.x >= pu(0u) || g.y >= pu(1u)) {
        return;
    }
    let p = px[g.y * pu(0u) + g.x];
    let r = curves[p & 255u] & 255u;
    let gg = curves[(p >> 8u) & 255u] & 0x0000ff00u;
    let b = curves[(p >> 16u) & 255u] & 0x00ff0000u;
    dst[g.y * pu(2u) + g.x] = (p & 0xff000000u) | b | gg | r;
}
