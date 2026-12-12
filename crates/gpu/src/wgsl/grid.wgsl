// Cx::grid appends the first row of this band to P. Count each workgroup
// once, including the partial tiles on the right and bottom edges.
fn grid_pixel(id: vec3<u32>, first: u32) -> vec2<u32> {
    if ((id.x & 15u) == 0u && (id.y & 15u) == 0u) {
        atomicAdd(&completed[0], 1u);
    }
    return vec2<u32>(id.x, id.y + first);
}
