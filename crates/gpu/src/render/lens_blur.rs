//! Device-resident disc levels for the CPU-prepared circle of confusion.

use lightcraft_pipeline::lens_blur::{BOOST_GAIN, FOCUS_WEIGHT, LEVELS, level_grid};

use super::{Buf, Cx};

const THREADS: usize = 256;
const GATHER_LANES: usize = 64;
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
}

/// Blur packed scene-linear RGB. The CoC has one normalized value per pixel and `boost` is 0..1.
/// Returns `None` before recording any blur work if the caller should use its CPU fallback.
pub(super) fn blur(cx: &mut Cx<'_>, img: &Buf, (w, h): (usize, usize), coc: &[f32], radius: f32, boost: f32, origin: (usize, usize)) -> Option<Buf> {
    let pixels = w.checked_mul(h)?;
    let rgb_words = pixels.checked_mul(3)?;
    if pixels == 0 || coc.len() != pixels || img.len != rgb_words || !radius.is_finite() || radius < 0.5 || !boost.is_finite() {
        return None;
    }
    let gpu = cx.gpu;
    if u32::try_from(rgb_words).is_err() || !gpu.fits(rgb_words) || gpu.device.limits().max_compute_workgroups_per_dimension == 0 {
        return None;
    }
    let grids: Vec<_> = (1..=LEVELS).map(|k| Grid::new(w, h, radius * k as f32 / LEVELS as f32, origin)).collect();
    let cells = grids.iter().map(|g| g.w * g.h).max()?;
    if !gpu.fits(cells * 4) || grids.iter().any(|g| g.cell_area > MAX_CELL_AREA) {
        return None;
    }

    // The live source is already accounted for in the free-memory estimate.
    // Add one scalar plane, the RGB result, and seven floats per grid cell.
    if let Some(free) = crate::vram::free_bytes(&gpu.info) {
        let renders = super::RENDERS.load(std::sync::atomic::Ordering::Relaxed);
        let budget = super::band_budget_from(free, crate::ctx::memory().pooled, renders);
        if 16 * pixels as u64 + 28 * cells as u64 > budget as u64 {
            return None;
        }
    }

    // Interpolate each pair into the output as it is produced, reusing both grid buffers.
    let coc = gpu.upload(coc);
    let sums = gpu.buffer(cells * 4);
    let blurred = gpu.buffer(cells * 3);
    let out = gpu.buffer(rgb_words);
    let bufs = [Some(img), Some(&coc), Some(&sums), Some(&blurred), Some(&out)];
    for (i, g) in grids.iter().enumerate() {
        let n = g.w * g.h;
        let mut p = [
            0,
            0, // batch start and end, set by dispatch
            w as u32,
            h as u32,
            g.w as u32,
            g.h as u32,
            g.scale as u32,
            g.shift.0 as u32,
            g.shift.1 as u32,
            (i + 1) as u32,
            LEVELS as u32,
            (i as f32 / LEVELS as f32).to_bits(),
            ((i + 1) as f32 / LEVELS as f32).to_bits(),
            (boost * BOOST_GAIN).to_bits(),
            FOCUS_WEIGHT.to_bits(),
            g.rho.to_bits(),
        ];
        if g.cell_area <= GATHER_LANES {
            dispatch(cx, "lens_gather", &mut p, &bufs, n, THREADS, g.cell_area);
        } else {
            dispatch(cx, "lens_gather_group", &mut p, &bufs, n, 1, g.cell_area.next_multiple_of(GATHER_LANES));
        }
        let diameter = 2 * g.rho.ceil() as usize + 1;
        dispatch(cx, "lens_disc", &mut p, &bufs, n, THREADS, g.w.min(diameter) * g.h.min(diameter));
        dispatch(cx, "lens_compose", &mut p, &bufs, pixels, THREADS, 4);
    }
    // Retire the scratch buffers before submitting so the next mask can reuse them.
    drop((coc, sums, blurred));
    cx.flush();
    Some(out)
}

fn dispatch(cx: &mut Cx<'_>, name: &str, p: &mut [u32; 16], bufs: &[Option<&Buf>; 5], items: usize, items_per_group: usize, work_per_item: usize) {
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
