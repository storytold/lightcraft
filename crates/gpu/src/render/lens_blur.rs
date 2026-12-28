//! Device-resident disc levels for the CPU-prepared circle of confusion.

use lightcraft_pipeline::lens_blur::{BOOST_GAIN, FOCUS_WEIGHT, LEVELS, level_grid};

use super::{Buf, Cx};

const THREADS: usize = 256;
const GATHER_LANES: usize = 64;
/// Width, height, scale, x/y shift and RGB word offset in the shader's grid parameters.
const GRID_WORDS: usize = 6;
/// Bounds the number of source pixels one gather workgroup can have to reduce.
const MAX_CELL_AREA: usize = 256 * 256;
/// Upper bound on pixel or cell visits in a dispatched batch.
const DISPATCH_WORK: usize = 16 << 20;

struct Grid {
    w: usize,
    h: usize,
    scale: usize,
    shift: (usize, usize),
    rho: f32,
    cell_area: usize,
}

impl Grid {
    fn new(w: usize, h: usize, radius: f32, origin: (usize, usize)) -> Self {
        let (scale, shift, lw, lh) = level_grid(w, h, radius, origin);
        let rho = if radius.is_finite() { (radius / scale as f32).min(lw.max(lh) as f32 + 1.0) } else { 0.0 };
        Self { w: lw, h: lh, scale, shift, rho, cell_area: w.min(scale) * h.min(scale) }
    }

    fn cells(&self) -> usize {
        self.w * self.h
    }
}

/// Blur uniquely owned packed scene-linear RGB in place. CoC has one normalized value per pixel.
/// `retained` is the number of extra words the caller keeps alive across the blur, such as a copy of the image.
/// Returns `false` before recording any blur work if the caller should use its CPU fallback.
pub(super) fn blur(
    cx: &mut Cx<'_>,
    img: &mut Buf,
    (w, h, retained): (usize, usize, usize),
    coc: &[f32],
    radius: f32,
    boost: f32,
    origin: (usize, usize),
) -> bool {
    let Some(rgb_words) = w.checked_mul(h).and_then(|pixels| pixels.checked_mul(3)) else { return false };
    let pixels = rgb_words / 3;
    if pixels == 0 || coc.len() != pixels || img.len != rgb_words || !radius.is_finite() || radius < 0.5 || !boost.is_finite() {
        return false;
    }
    let gpu = cx.gpu;
    if u32::try_from(rgb_words).is_err() || !gpu.fits(rgb_words) || gpu.device.limits().max_compute_workgroups_per_dimension == 0 {
        return false;
    }
    let grids: [Grid; LEVELS] = std::array::from_fn(|i| Grid::new(w, h, radius * (i + 1) as f32 / LEVELS as f32, origin));
    let sums_words = 4 * grids.iter().map(Grid::cells).max().unwrap_or_default();
    let filtered_words = 3 * grids.iter().map(Grid::cells).sum::<usize>();
    if !gpu.fits(sums_words) || !gpu.fits(filtered_words) || grids.iter().any(|g| g.cell_area > MAX_CELL_AREA) {
        return false;
    }

    // The live source is already accounted for in the free-memory estimate.
    // The free estimate can predate the caller's retained copy, so count that too.
    // Add the CoC plane, the reusable sums grid, and the packed filtered grids.
    if let Some(free) = crate::vram::free_bytes(&gpu.info) {
        let renders = super::RENDERS.load(std::sync::atomic::Ordering::Relaxed);
        let budget = super::band_budget_from(free, crate::ctx::memory().pooled, renders);
        if 4 * (retained as u64 + pixels as u64 + sums_words as u64 + filtered_words as u64) > budget as u64 {
            return false;
        }
    }

    let coc = gpu.upload(coc);
    let sums = gpu.buffer(sums_words);
    let blurred = gpu.buffer(filtered_words);
    let bufs = [Some(&*img), Some(&coc), Some(&sums), Some(&blurred)];
    let mut compose = [0; 4 + LEVELS * GRID_WORDS];
    compose[2] = w as u32;
    compose[3] = LEVELS as u32;
    let mut offset = 0;
    for (i, (g, geometry)) in grids.iter().zip(compose[4..].as_chunks_mut::<GRID_WORDS>().0).enumerate() {
        let n = g.cells();
        *geometry = [g.w as u32, g.h as u32, g.scale as u32, g.shift.0 as u32, g.shift.1 as u32, offset];
        offset += 3 * n as u32;
        let mut p = [0; 4 + GRID_WORDS + 5];
        p[..4].copy_from_slice(&[0, 0, w as u32, h as u32]);
        p[4..4 + GRID_WORDS].copy_from_slice(geometry);
        p[4 + GRID_WORDS..].copy_from_slice(&[
            (i as f32 / LEVELS as f32).to_bits(),
            ((i + 1) as f32 / LEVELS as f32).to_bits(),
            (boost * BOOST_GAIN).to_bits(),
            FOCUS_WEIGHT.to_bits(),
            g.rho.to_bits(),
        ]);
        if g.cell_area <= GATHER_LANES {
            dispatch(cx, "lens_gather", &mut p, &bufs, n, THREADS, g.cell_area);
        } else {
            dispatch(cx, "lens_gather_group", &mut p, &bufs, n, 1, g.cell_area.next_multiple_of(GATHER_LANES));
        }
        let diameter = 2 * g.rho.ceil() as usize + 1;
        dispatch(cx, "lens_disc", &mut p, &bufs, n, THREADS, g.w.min(diameter) * g.h.min(diameter));
    }
    // All gathers have read the original RGB. Composition reads and writes only its own pixel.
    dispatch(cx, "lens_compose", &mut compose, &bufs, pixels, THREADS, 8);
    // Retire the scratch buffers before submitting so the next mask can reuse them.
    drop((coc, sums, blurred));
    cx.flush();
    true
}

fn dispatch(cx: &mut Cx<'_>, name: &str, p: &mut [u32], bufs: &[Option<&Buf>; 4], items: usize, items_per_group: usize, work_per_item: usize) {
    let limit = cx.gpu.device.limits().max_compute_workgroups_per_dimension as usize;
    let groups = (DISPATCH_WORK / (items_per_group * work_per_item)).clamp(1, limit);
    let batch = groups * items_per_group;
    for start in (0..items).step_by(batch) {
        let end = (start + batch).min(items);
        p[0] = start as u32;
        p[1] = end as u32;
        cx.run(name, p, bufs, [(end - start).div_ceil(items_per_group) as u32, 1, 1]);
        // Cx counts invocations. These kernels can visit many pixels or cells per invocation.
        if end < items {
            cx.flush();
        }
    }
}
