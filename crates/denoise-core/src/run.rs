//! Denoising a whole Bayer mosaic with a tile model: cut it into overlapping tiles, run the model on each, bring
//! each tile's scale back to the input's, keep clipped highlights (and, for a model that needs it, strongly saturated
//! near-white areas) as they were, and blend the tiles together.
//!
//! The model itself is a [`TileRunner`], so everything around it (packing, tiling, scale matching, highlight
//! protection, blending, cancelling, progress) is tested without one.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_raster::Rgb32f;
use rayon::prelude::*;

use crate::bayer::{Layout, TileRegion, pack_tile};
use crate::manifest::Gain;
use crate::tiles::{starts, weight};

/// Most pixels one picture may have (guards the allocations that follow from its size).
pub const MAX_PIXELS: usize = 110_000_000;
/// A tile whose mean signal is below this (white = 1) is too dark to measure its scale from.
const MIN_SIGNAL: f32 = 0.003;
/// Cells of the picture around a tile that highlight protection reads: the saturation support looks a cell beside,
/// across and then down, and the 3 × 3 spread a cell further, so a tile's protection does not depend on where its
/// edges fall.
const HALO: usize = 2;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Input(String),
    #[error("the model gave {0}")]
    Model(String),
    #[error("the model could not run: {0}")]
    Runtime(String),
    #[error("the model could not be loaded: {0}")]
    Load(String),
    #[error("cancelled")]
    Cancelled,
}

fn allocate<T: Clone>(n: usize, value: T) -> Result<Vec<T>, Error> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| Error::Input("not enough memory for denoise".into()))?;
    v.resize(n, value);
    Ok(v)
}

/// Something that runs the model on one tile.
pub trait TileRunner: Sync {
    /// `input` is the tile as four planes `[R, G1, G2, B]` of `tile × tile` cells (NCHW, batch 1); the answer is
    /// camera RGB, three planes of `2·tile × 2·tile` pixels (CHW), in the model's own scale.
    fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error>;
}

pub struct Params {
    /// Side of the model's square, in cells.
    pub tile: usize,
    /// Cells neighbouring tiles share.
    pub overlap: usize,
    pub gain: Gain,
    /// White is 1; samples at or above this (minus a little) are clipped and keep their value.
    pub clip: Option<f32>,
    /// Also blend areas strongly saturated with one colour from 75 % of `clip` up (a bright channel with another
    /// near black) toward the plain cell values, smoothly, even where nothing reaches `clip`. For models that draw a
    /// checkerboard there; it costs those areas their denoising and half their resolution, so it is off for a runner
    /// that does not (the built-in denoiser). Does nothing without `clip`.
    pub protect_saturated: bool,
    /// Tiles run at once (each model call may itself be single-threaded).
    pub parallel: usize,
}

#[derive(Default)]
pub struct Control<'a> {
    pub cancel: Option<&'a AtomicBool>,
    /// `(tiles done, tiles in all)`.
    pub progress: Option<&'a (dyn Fn(usize, usize) + Sync)>,
}

/// The tile grid of a picture: `(starts across, starts down)`.
pub fn grid(width: usize, height: usize, layout: Layout, tile: usize, overlap: usize) -> (Vec<usize>, Vec<usize>) {
    let (nx, ny) = layout.cells(width, height);
    (starts(nx, tile, overlap), starts(ny, tile, overlap))
}

/// How many model calls [`denoise_bayer`] makes for a picture.
pub fn tile_count(width: usize, height: usize, layout: Layout, tile: usize, overlap: usize) -> usize {
    let (sx, sy) = grid(width, height, layout, tile, overlap);
    sx.len().saturating_mul(sy.len())
}

/// Denoise (and demosaic) the normalised mosaic `mosaic` of `width × height` samples, laid out as `layout`.
/// Gives camera RGB at the mosaic's resolution.
pub fn denoise_bayer(
    mosaic: &[f32],
    width: usize,
    height: usize,
    layout: Layout,
    runner: &dyn TileRunner,
    p: &Params,
    ctl: &Control<'_>,
) -> Result<Rgb32f, Error> {
    let pixels = width
        .checked_mul(height)
        .filter(|&n| n > 0 && n <= MAX_PIXELS)
        .ok_or_else(|| Error::Input("the picture has no size, or is too large".into()))?;
    if mosaic.len() != pixels {
        return Err(Error::Input("the mosaic does not have width × height samples".into()));
    }
    if mosaic.iter().any(|v| !v.is_finite()) {
        return Err(Error::Input("the mosaic has samples that are not finite".into()));
    }
    if !(16..=2048).contains(&p.tile) || p.overlap >= p.tile.div_ceil(2) || layout.dx > 1 || layout.dy > 1 {
        return Err(Error::Input("the tile size and overlap do not fit".into()));
    }
    if let Gain::MatchMean { nominal, max_deviation } = p.gain
        && !(nominal.is_finite() && (1e-6..=1e12).contains(&nominal) && max_deviation.is_finite() && (0.0..=0.5).contains(&max_deviation))
    {
        return Err(Error::Input("the model gain is not finite or within its supported range".into()));
    }
    if p.clip.is_some_and(|v| !v.is_finite() || v <= 0.0) {
        return Err(Error::Input("the highlight clip must be finite and positive".into()));
    }
    let (nx, ny) = layout.cells(width, height);
    let (sx, sy) = (starts(nx, p.tile, p.overlap), starts(ny, p.tile, p.overlap));
    let (cols, rows) = (sx.len(), sy.len());
    if cols == 0 || rows == 0 {
        return Err(Error::Input("the picture needs too many tiles".into()));
    }
    let tiles: Vec<(usize, usize, bool, bool, bool, bool)> = sy
        .iter()
        .enumerate()
        .flat_map(|(j, &y0)| sx.iter().enumerate().map(move |(i, &x0)| (x0, y0, i > 0, i + 1 < cols, j > 0, j + 1 < rows)))
        .collect();
    let total = tiles.len();

    let mut acc = allocate(pixels, [0f32; 3])?;
    let mut wsum = allocate(nx * ny, 0f32)?;
    let group = p.parallel.clamp(1, 4);
    let mut done = 0;
    // where the time goes, printed under `LIGHTCRAFT_PROFILE`
    let (mut t_wait, mut t_total) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    let began = web_time::Instant::now();

    // One group of tiles at a time: pack, run the model, check and bring each to the input's scale, in parallel.
    // Blending (sequential: the tiles add into one picture, in tile order so the result does not depend on timing) of
    // the previous group runs while the next group is on the model, so neither the card nor the cores wait for it.
    type Tile = (usize, usize, bool, bool, bool, bool);
    let compute = |chunk: &[Tile]| -> Vec<Result<Vec<f32>, Error>> {
        chunk
            .par_iter()
            .map(|&(x0, y0, bx, ax, by, ay)| {
                let mut input = allocate(4 * p.tile * p.tile, 0f32)?;
                if !pack_tile(
                    mosaic,
                    layout,
                    TileRegion { mosaic_size: (width, height), cell_origin: (x0 as isize, y0 as isize), tile_size: p.tile },
                    &mut input,
                ) {
                    return Err(Error::Input("a tile could not be packed".into()));
                }
                let mut out = runner.run(&input)?;
                let side = 2 * p.tile;
                if out.len() != 3 * side * side {
                    return Err(Error::Model(format!("{} numbers for a tile, not the {} expected", out.len(), 3 * side * side)));
                }
                if out.iter().any(|v| !v.is_finite()) {
                    return Err(Error::Model("numbers that are not finite".into()));
                }
                // the tile with `HALO` cells of the picture around it, packed the same way, for highlight protection
                let mut around = Vec::new();
                if p.clip.is_some() {
                    let e = p.tile + 2 * HALO;
                    around = allocate(4 * e * e, 0f32)?;
                    let origin = (x0 as isize - HALO as isize, y0 as isize - HALO as isize);
                    if !pack_tile(mosaic, layout, TileRegion { mosaic_size: (width, height), cell_origin: origin, tile_size: e }, &mut around) {
                        return Err(Error::Input("a tile could not be packed".into()));
                    }
                }
                // the cells of `around` that count, across and down: the tile's own (a picture smaller than a tile is
                // padded by mirroring) and the picture's; cells past the picture's edge count as little as they do
                // past a tile's edge when the tile is the whole picture
                let span = |at: usize, n: usize| HALO.saturating_sub(at)..(HALO + p.tile).max((HALO + n).saturating_sub(at)).min(p.tile + 2 * HALO);
                let valid = (span(x0, nx), span(y0, ny));
                finish_tile(&input, &around, valid, &mut out, p, (bx, ax, by, ay));
                if out.iter().any(|v| !v.is_finite()) {
                    return Err(Error::Model("numbers that are not finite after scale matching or highlight protection".into()));
                }
                Ok(out)
            })
            .collect()
    };
    let mut blend = |chunk: &[Tile], outs: Vec<Result<Vec<f32>, Error>>| -> Result<(), Error> {
        for (&(x0, y0, bx, ax, by, ay), r) in chunk.iter().zip(outs) {
            blend_tile(&r?, &mut acc, &mut wsum, (width, height), (nx, ny), layout, (x0, y0), p, (bx, ax, by, ay));
            done += 1;
            if let Some(f) = ctl.progress {
                f(done, total);
            }
        }
        Ok(())
    };
    let mut previous: Option<(&[Tile], Vec<Result<Vec<f32>, Error>>)> = None;
    for chunk in tiles.chunks(group) {
        if ctl.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(Error::Cancelled);
        }
        let (outs, blended) = rayon::join(
            || compute(chunk),
            || match previous.take() {
                Some((c, o)) => {
                    let started = web_time::Instant::now();
                    let r = blend(c, o);
                    (r, started.elapsed())
                }
                None => (Ok(()), std::time::Duration::ZERO),
            },
        );
        blended.0?;
        t_wait += blended.1;
        previous = Some((chunk, outs));
    }
    if let Some((c, o)) = previous.take() {
        let started = web_time::Instant::now();
        blend(c, o)?;
        t_wait += started.elapsed();
    }
    t_total += began.elapsed();
    let started = web_time::Instant::now();
    // normalise by the weights
    let (ox, oy) = (layout.position(0, 0).0, layout.position(0, 0).1);
    acc.par_chunks_mut(width).enumerate().for_each(|(y, row)| {
        let cy = ((y as isize - oy) / 2) as usize;
        for (x, px) in row.iter_mut().enumerate() {
            let cx = ((x as isize - ox) / 2) as usize;
            let w = wsum.get(cy * nx + cx).copied().unwrap_or(0.0);
            if w > 0.0 {
                *px = px.map(|v| v / w);
            }
        }
    });
    if acc.iter().flatten().any(|v| !v.is_finite()) {
        return Err(Error::Model("numbers that are not finite after tile blending".into()));
    }
    if std::env::var_os("LIGHTCRAFT_PROFILE").is_some() {
        eprintln!(
            "[denoise] {total} tiles, {} at once: tiles {:.0} ms (blending, {:.0} ms of it, overlaps the model), normalise {:.0} ms",
            group,
            t_total.as_secs_f64() * 1e3,
            t_wait.as_secs_f64() * 1e3,
            started.elapsed().as_secs_f64() * 1e3
        );
    }
    Ok(Rgb32f { width, height, data: acc })
}

/// Bring a tile's output to the input's scale and keep clipped highlights, and with `protect_saturated` strongly
/// saturated areas from 75 % of `clip` up, as they were (in place). `around` is the tile with [`HALO`] cells around
/// it and `valid` the columns and rows of it that count.
fn finish_tile(input: &[f32], around: &[f32], valid: (Range<usize>, Range<usize>), out: &mut [f32], p: &Params, edges: (bool, bool, bool, bool)) {
    let t = p.tile;
    let side = 2 * t;
    if let Gain::MatchMean { nominal, max_deviation } = p.gain {
        // the part of the tile whose scale is measured: away from the edges that blend into a neighbour
        let m = p.overlap / 2;
        let (i0, i1) = (if edges.0 { m } else { 0 }, t - if edges.1 { m } else { 0 });
        let (j0, j1) = (if edges.2 { m } else { 0 }, t - if edges.3 { m } else { 0 });
        let cells = ((i1 - i0) * (j1 - j0)) as f64;
        let plane_sum = |pl: usize| -> f64 {
            (j0..j1)
                .map(|j| input.get(pl * t * t + j * t + i0..pl * t * t + j * t + i1).map_or(0.0, |r| r.iter().map(|&v| f64::from(v)).sum::<f64>()))
                .sum()
        };
        let in_mean = [plane_sum(0) / cells, (plane_sum(1) + plane_sum(2)) / (2.0 * cells), plane_sum(3) / cells];
        for (c, &mean_in) in in_mean.iter().enumerate() {
            let sum_out: f64 = (2 * j0..2 * j1)
                .map(|y| {
                    out.get(c * side * side + y * side + 2 * i0..c * side * side + y * side + 2 * i1)
                        .map_or(0.0, |r| r.iter().map(|&v| f64::from(v)).sum::<f64>())
                })
                .sum();
            let mean_out = sum_out / (4.0 * cells);
            let measured = if mean_in as f32 >= MIN_SIGNAL && mean_out > 0.0 { (mean_out / mean_in) as f32 } else { nominal };
            let g = measured.clamp(nominal * (1.0 - max_deviation), nominal * (1.0 + max_deviation));
            if g.is_finite() && g > 0.0 {
                let inv = 1.0 / g;
                if let Some(plane) = out.get_mut(c * side * side..(c + 1) * side * side) {
                    plane.iter_mut().for_each(|v| *v *= inv);
                }
            }
        }
    }
    if let Some(clip) = p.clip {
        protect_clipped(around, valid, out, t, clip, p.protect_saturated);
    }
}

/// Where the mosaic is at (or within a cell of) white, the output becomes the plain cell values again, so a clipped
/// area stays exactly as clipped as the camera recorded it (highlight recovery later depends on that).
///
/// With `protect_saturated`, the same happens, smoothly, where an area is strongly saturated with one colour
/// approaching white (from 75 % of `clip`) and another near black (deep violet under a near-clipped blue, say): models
/// trained on ordinary pictures disagree with themselves across such a cell's four samples and draw a 2-pixel
/// checkerboard (#4845). That needs no clipped sample in the tile. A line one cell wide of such cells (a sharp neutral
/// edge across them, say) is left alone, as are two cells whose bright samples are not the same ones (a thin neutral
/// line across both); an area two cells wide or more counts.
///
/// `around` is the tile's `t × t` cells with [`HALO`] cells of the picture around them, as four planes; only its
/// columns and rows in `valid` count, and only the tile's own cells change.
fn protect_clipped(around: &[f32], valid: (Range<usize>, Range<usize>), out: &mut [f32], t: usize, clip: f32, protect_saturated: bool) {
    let side = 2 * t;
    let e = t + 2 * HALO;
    let plane = e * e;
    let (Some(r), Some(g1), Some(g2), Some(b)) =
        (around.get(0..plane), around.get(plane..2 * plane), around.get(2 * plane..3 * plane), around.get(3 * plane..4 * plane))
    else {
        return;
    };
    let (xs, ys) = valid;
    let counts = |i: usize| xs.contains(&(i % e)) && ys.contains(&(i / e));
    let cell = |i: usize| [r[i], g1[i], g2[i], b[i]];
    let clipped = (0..plane).any(|i| counts(i) && cell(i).iter().any(|&v| v >= clip));
    if !clipped && !protect_saturated {
        return;
    }
    let lo = clip - 0.03;
    let mut at_white = vec![0f32; plane];
    let mut saturated = vec![0f32; plane];
    for i in (0..plane).filter(|&i| counts(i)) {
        let v = cell(i);
        let hi = v.iter().copied().fold(f32::MIN, f32::max);
        let low = v.iter().copied().fold(f32::MAX, f32::min);
        if clipped {
            at_white[i] = smoothstep((hi - lo) / (clip - lo));
        }
        if protect_saturated {
            saturated[i] = saturated_near_white(hi, low, clip);
        }
    }
    // the cells that count next to cell `i`, across or down
    let beside = |i: usize, horizontal: bool| {
        let (at, step, span) = if horizontal { (i % e, 1, &xs) } else { (i / e, e, &ys) };
        [(at > span.start).then(|| i - step), (at + 1 < span.end).then(|| i + step)].into_iter().flatten()
    };
    // A cell with one sample near white and another near black is also what a sharp neutral edge across the cell
    // looks like, and that is one cell wide; a patch of one saturated colour is wider, and its cells are near white in
    // the same samples. So across and then down, the saturation weight only counts as far as a neighbour has it too and
    // shares the bright samples, before it is spread (below) like the rest.
    let supported = |src: &[f32], horizontal: bool| -> Vec<f32> {
        (0..plane)
            .map(|i| {
                if src[i] <= 0.0 {
                    return 0.0;
                }
                let support = beside(i, horizontal).fold(0f32, |most, k| {
                    let shared = cell(i).iter().zip(cell(k)).fold(0f32, |hi, (&a, b)| hi.max(a.min(b)));
                    most.max(src[k].min(near_white(shared, clip)))
                });
                src[i].min(support)
            })
            .collect()
    };
    let saturated = supported(&supported(&saturated, true), false);
    let mut m: Vec<f32> = at_white.iter().zip(&saturated).map(|(&a, &s)| a.max(s)).collect();
    if !m.iter().any(|&s| s > 0.0) {
        return;
    }
    // 3×3 maximum over cells (separable)
    let dilate =
        |src: &[f32], horizontal: bool| -> Vec<f32> { (0..plane).map(|i| beside(i, horizontal).fold(src[i], |best, k| best.max(src[k]))).collect() };
    m = dilate(&dilate(&m, true), false);
    for j in 0..t {
        for i in 0..t {
            let k = (j + HALO) * e + i + HALO;
            let s = m[k];
            if s <= 0.0 {
                continue;
            }
            let plain = [r[k], 0.5 * (g1[k] + g2[k]), b[k]];
            for (c, &pv) in plain.iter().enumerate() {
                for (sy, sx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    if let Some(v) = out.get_mut(c * side * side + (2 * j + sy) * side + 2 * i + sx) {
                        *v += (pv - *v) * s;
                    }
                }
            }
        }
    }
}

/// `0` below 0, `1` above 1, a smooth S between.
fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// How near white a sample `v` is: rising from nothing at 75 % of `clip` to all at 90 %.
fn near_white(v: f32, clip: f32) -> f32 {
    smoothstep((v - 0.75 * clip) / (0.15 * clip))
}

/// How much a cell whose brightest sample is `hi` and darkest `low` is "one colour near white, another near black":
/// rising from nothing at 75 % of `clip` to all at 90 %, times rising from nothing where the darkest sample is 15 % of
/// the brightest to all at 5 %. Neutral, midtone and moderately saturated cells get 0.
fn saturated_near_white(hi: f32, low: f32, clip: f32) -> f32 {
    let near = near_white(hi, clip);
    if near <= 0.0 || hi <= 0.0 {
        return 0.0;
    }
    let ratio = low.max(0.0) / hi;
    near * smoothstep((0.15 - ratio) / 0.10)
}

/// Add a finished tile to the picture with its blend weights.
#[allow(clippy::too_many_arguments)]
fn blend_tile(
    out: &[f32],
    acc: &mut [[f32; 3]],
    wsum: &mut [f32],
    size: (usize, usize),
    cells: (usize, usize),
    layout: Layout,
    at: (usize, usize),
    p: &Params,
    edges: (bool, bool, bool, bool),
) {
    let (width, height) = size;
    let (nx, ny) = cells;
    let (t, side) = (p.tile, 2 * p.tile);
    let fade = p.overlap;
    let wx: Vec<f32> = (0..t).map(|i| weight(i, t, fade, edges.0, edges.1)).collect();
    let wy: Vec<f32> = (0..t).map(|j| weight(j, t, fade, edges.2, edges.3)).collect();
    for j in 0..t {
        let cy = at.1 + j;
        for i in 0..t {
            let cx = at.0 + i;
            // cells past the picture's edge (a picture smaller than one tile is padded) belong to no pixel
            if cx >= nx || cy >= ny {
                continue;
            }
            let (Some(&a), Some(&b)) = (wx.get(i), wy.get(j)) else { continue };
            let w = a * b;
            if let Some(s) = wsum.get_mut(cy * nx + cx) {
                *s += w;
            }
            let (px0, py0) = layout.position(cx as isize, cy as isize);
            for (sy, sx) in [(0isize, 0isize), (0, 1), (1, 0), (1, 1)] {
                let (x, y) = (px0 + sx, py0 + sy);
                if x < 0 || y < 0 || x as usize >= width || y as usize >= height {
                    continue;
                }
                let o = (2 * j + sy as usize) * side + 2 * i + sx as usize;
                let (Some(&r), Some(&g), Some(&bl)) = (out.get(o), out.get(side * side + o), out.get(2 * side * side + o)) else { continue };
                if let Some(px) = acc.get_mut(y as usize * width + x as usize) {
                    px[0] += w * r;
                    px[1] += w * g;
                    px[2] += w * bl;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in model: the cell's samples as an RGB picture at twice the resolution (a plain 2 × 2 "demosaic"),
    /// times `scale`, so the output has a scale of its own like the real model's.
    struct Mock {
        tile: usize,
        scale: f32,
    }
    impl TileRunner for Mock {
        fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
            let (t, side) = (self.tile, 2 * self.tile);
            let plane = t * t;
            let mut out = vec![0.0; 3 * side * side];
            for j in 0..t {
                for i in 0..t {
                    let k = j * t + i;
                    let rgb = [input[k], 0.5 * (input[plane + k] + input[2 * plane + k]), input[3 * plane + k]];
                    for (c, v) in rgb.iter().enumerate() {
                        for (sy, sx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                            out[c * side * side + (2 * j + sy) * side + 2 * i + sx] = v * self.scale;
                        }
                    }
                }
            }
            Ok(out)
        }
    }

    fn params(tile: usize, overlap: usize, gain: Gain) -> Params {
        Params { tile, overlap, gain, clip: None, protect_saturated: true, parallel: 2 }
    }

    #[test]
    fn nonfinite_mosaics_are_rejected_before_inference() {
        struct Counting(std::sync::atomic::AtomicUsize);
        impl TileRunner for Counting {
            fn run(&self, _: &[f32]) -> Result<Vec<f32>, Error> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(vec![0.0; 3 * 32 * 32])
            }
        }
        let model = Counting(std::sync::atomic::AtomicUsize::new(0));
        let layout = Layout { dx: 0, dy: 0 };
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(matches!(denoise_bayer(&[sample], 1, 1, layout, &model, &params(16, 0, Gain::None), &Control::default()), Err(Error::Input(_))));
        }
        assert_eq!(model.0.load(Ordering::Relaxed), 0);
        // Finite scene-linear samples can be negative or exceed SDR white.
        for sample in [-0.25, 2.0] {
            assert!(denoise_bayer(&[sample], 1, 1, layout, &model, &params(16, 0, Gain::None), &Control::default()).is_ok());
        }
    }

    #[test]
    fn finite_model_output_that_overflows_during_gain_matching_is_rejected() {
        struct Extreme;
        impl TileRunner for Extreme {
            fn run(&self, _: &[f32]) -> Result<Vec<f32>, Error> {
                Ok(vec![f32::MAX; 3 * 32 * 32])
            }
        }
        let p = params(16, 0, Gain::MatchMean { nominal: 1e-6, max_deviation: 0.0 });
        assert!(matches!(denoise_bayer(&[0.5], 1, 1, Layout { dx: 0, dy: 0 }, &Extreme, &p, &Control::default()), Err(Error::Model(_))));
    }

    #[test]
    fn overlapping_finite_tiles_that_overflow_the_accumulator_are_rejected() {
        struct Extreme;
        impl TileRunner for Extreme {
            fn run(&self, _: &[f32]) -> Result<Vec<f32>, Error> {
                Ok(vec![f32::MAX; 3 * 32 * 32])
            }
        }
        assert!(matches!(
            denoise_bayer(&vec![0.5; 48 * 48], 48, 48, Layout { dx: 0, dy: 0 }, &Extreme, &params(16, 4, Gain::None), &Control::default()),
            Err(Error::Model(_))
        ));
    }

    #[test]
    fn overflowing_tiles_and_nan_gain_are_errors_before_the_model_runs() {
        let layout = Layout::from_cell([0, 1, 1, 2]).unwrap();
        let model = Mock { tile: 16, scale: 1.0 };
        for (tile, overlap, gain) in [
            (usize::MAX, 0, Gain::None),
            (16, usize::MAX, Gain::None),
            (16, 0, Gain::MatchMean { nominal: 1.0, max_deviation: f32::NAN }),
            (16, 0, Gain::MatchMean { nominal: f32::INFINITY, max_deviation: 0.1 }),
        ] {
            assert!(matches!(denoise_bayer(&[0.5], 1, 1, layout, &model, &params(tile, overlap, gain), &Control::default()), Err(Error::Input(_))));
        }
    }

    /// A smooth picture whose colour at a sample is `base[colour] · (1 + shading)`.
    fn mosaic(w: usize, h: usize, cell: [u8; 4]) -> Vec<f32> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let c = cell[(y % 2) * 2 + x % 2] as usize;
                [0.5, 0.3, 0.2][c] * (0.6 + 0.4 * ((x as f32 / 23.0).sin() * (y as f32 / 31.0).cos()))
            })
            .collect()
    }

    fn reference(m: &[f32], w: usize, h: usize, layout: Layout) -> Rgb32f {
        // what the mock gives for the whole picture in one tile
        let (nx, ny) = layout.cells(w, h);
        let t = nx.max(ny).div_ceil(16) * 16;
        denoise_bayer(m, w, h, layout, &Mock { tile: t, scale: 1.0 }, &params(t, 16, Gain::None), &Control::default()).unwrap()
    }

    #[test]
    fn tiles_blend_to_the_same_picture_as_one_tile_for_every_layout() {
        for cell in [[0u8, 1, 1, 2], [1, 0, 2, 1], [1, 2, 0, 1], [2, 1, 1, 0]] {
            let layout = Layout::from_cell(cell).unwrap();
            let (w, h) = (150usize, 110usize);
            let m = mosaic(w, h, cell);
            let want = reference(&m, w, h, layout);
            let got = denoise_bayer(&m, w, h, layout, &Mock { tile: 32, scale: 1.0 }, &params(32, 8, Gain::None), &Control::default()).unwrap();
            assert_eq!((got.width, got.height), (w, h));
            for (a, b) in got.data.iter().zip(&want.data) {
                for c in 0..3 {
                    assert!((a[c] - b[c]).abs() < 1e-5, "layout {cell:?}: {a:?} vs {b:?}");
                }
            }
        }
    }

    #[test]
    fn the_picture_does_not_depend_on_how_many_tiles_run_at_once_or_how_long_each_takes() {
        // tiles that finish in a different order every time: blending still adds them in tile order
        struct Jittery(Mock);
        impl TileRunner for Jittery {
            fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
                let wait = (input.iter().take(64).sum::<f32>() * 1000.0) as u64 % 7;
                std::thread::sleep(std::time::Duration::from_millis(wait));
                self.0.run(input)
            }
        }
        let layout = Layout { dx: 0, dy: 1 };
        let (w, h) = (150usize, 110usize);
        let m = mosaic(w, h, [1, 0, 2, 1]);
        let run = |parallel: usize| {
            let mut p = params(32, 8, Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 });
            p.parallel = parallel;
            denoise_bayer(&m, w, h, layout, &Jittery(Mock { tile: 32, scale: 1.01e6 }), &p, &Control::default()).unwrap()
        };
        let one = run(1);
        for parallel in [2, 3, 8] {
            assert_eq!(run(parallel).data, one.data, "{parallel} at once");
        }
    }

    #[test]
    fn a_failing_tile_or_a_cancel_ends_the_picture_without_a_panic() {
        struct Fails(Mock, std::sync::atomic::AtomicUsize);
        impl TileRunner for Fails {
            fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
                if self.1.fetch_add(1, Ordering::Relaxed) == 4 {
                    return Err(Error::Runtime("boom".into()));
                }
                self.0.run(input)
            }
        }
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (150usize, 110usize);
        let m = mosaic(w, h, [0, 1, 1, 2]);
        let r = denoise_bayer(
            &m,
            w,
            h,
            layout,
            &Fails(Mock { tile: 32, scale: 1.0 }, Default::default()),
            &params(32, 8, Gain::None),
            &Control::default(),
        );
        assert!(matches!(r, Err(Error::Runtime(_))), "{r:?}");
        let stop = AtomicBool::new(true);
        let ctl = Control { cancel: Some(&stop), progress: None };
        let r = denoise_bayer(&m, w, h, layout, &Mock { tile: 32, scale: 1.0 }, &params(32, 8, Gain::None), &ctl);
        assert!(matches!(r, Err(Error::Cancelled)));
    }

    #[test]
    fn a_scale_of_its_own_is_taken_out_tile_by_tile() {
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (150usize, 110usize);
        let m = mosaic(w, h, [0, 1, 1, 2]);
        let want = reference(&m, w, h, layout);
        let gain = Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 };
        // the scale differs a little from nominal; each tile's own scale is measured and removed
        let got = denoise_bayer(&m, w, h, layout, &Mock { tile: 32, scale: 1.02e6 }, &params(32, 8, gain), &Control::default()).unwrap();
        let mean = |img: &Rgb32f, c: usize| img.data.iter().map(|p| f64::from(p[c])).sum::<f64>() / img.data.len() as f64;
        for c in 0..3 {
            let (a, b) = (mean(&got, c), mean(&want, c));
            assert!((a - b).abs() / b < 0.01, "channel {c}: {a} vs {b}");
        }
        // a scale far from nominal is clamped rather than trusted
        let wild = denoise_bayer(&m, w, h, layout, &Mock { tile: 32, scale: 3.0e6 }, &params(32, 8, gain), &Control::default()).unwrap();
        assert!(mean(&wild, 1) > 2.0 * mean(&want, 1));
    }

    #[test]
    fn a_picture_smaller_than_a_tile_is_padded_by_mirroring() {
        let layout = Layout { dx: 1, dy: 1 };
        let (w, h) = (20usize, 14usize);
        let m = mosaic(w, h, [2, 1, 1, 0]);
        let got = denoise_bayer(&m, w, h, layout, &Mock { tile: 64, scale: 1.0 }, &params(64, 16, Gain::None), &Control::default()).unwrap();
        assert_eq!((got.width, got.height), (w, h));
        assert!(got.data.iter().all(|p| p.iter().all(|v| v.is_finite() && *v > 0.0)));
    }

    #[test]
    fn clipped_highlights_stay_clipped() {
        // a model that darkens everything by 10 % would pull a clipped plateau below white
        struct Dim(Mock);
        impl TileRunner for Dim {
            fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
                Ok(self.0.run(input)?.into_iter().map(|v| v * 0.9).collect())
            }
        }
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (96usize, 96usize);
        let m: Vec<f32> = (0..w * h).map(|i| if i % w > 40 && i % w < 70 { 1.0 } else { 0.4 }).collect();
        let mut p = params(32, 8, Gain::None);
        p.clip = Some(0.99);
        let got = denoise_bayer(&m, w, h, layout, &Dim(Mock { tile: 32, scale: 1.0 }), &p, &Control::default()).unwrap();
        let mid = got.data[48 * w + 55];
        assert!(mid.iter().all(|&v| v > 0.995), "plateau {mid:?}");
        let dark = got.data[48 * w + 10];
        assert!(dark.iter().all(|&v| (v - 0.36).abs() < 0.01), "unclipped area still goes through the model: {dark:?}");
    }

    /// A stand-in for a model that disagrees with itself across a cell's four phases (#4845): a `±delta` checkerboard
    /// over the cell's 2 × 2 output pixels, on top of the plain cell values. `always` puts it everywhere; otherwise only
    /// on cells where one plane is high and another very low, where the real model is out of its depth.
    struct Checker {
        mock: Mock,
        delta: f32,
        always: bool,
    }
    impl TileRunner for Checker {
        fn run(&self, input: &[f32]) -> Result<Vec<f32>, Error> {
            let mut out = self.mock.run(input)?;
            let (t, side) = (self.mock.tile, 2 * self.mock.tile);
            let plane = t * t;
            for k in 0..plane {
                let v = [input[k], input[plane + k], input[2 * plane + k], input[3 * plane + k]];
                let (hi, lo) = (v.iter().copied().fold(f32::MIN, f32::max), v.iter().copied().fold(f32::MAX, f32::min));
                if !(self.always || (hi > 0.5 && lo < 0.1)) {
                    continue;
                }
                let (i, j) = (k % t, k / t);
                for c in 0..3 {
                    for (sy, sx, sign) in [(0, 0, 1.0), (0, 1, -1.0), (1, 0, -1.0), (1, 1, 1.0)] {
                        out[c * side * side + (2 * j + sy) * side + 2 * i + sx] += sign * self.delta;
                    }
                }
            }
            Ok(out)
        }
    }

    /// A mosaic of `back` (RGB) with a patch of `patch` in `24..72` across and down, laid out as `cell`.
    fn patch_mosaic(w: usize, h: usize, cell: [u8; 4], back: [f32; 3], patch: [f32; 3]) -> Vec<f32> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let c = cell[(y % 2) * 2 + x % 2] as usize;
                if (24..72).contains(&x) && (24..72).contains(&y) { patch[c] } else { back[c] }
            })
            .collect()
    }

    /// The largest 2 × 2 phase energy `|p00 + p11 − p01 − p10| / 4` of any channel in the patch's inside.
    fn phase_energy(img: &Rgb32f) -> f32 {
        let w = img.width;
        let px = |x: usize, y: usize| img.data[y * w + x];
        let mut most = 0f32;
        for y in (32..64).step_by(2) {
            for x in (32..64).step_by(2) {
                let (a, b, c, d) = (px(x, y), px(x + 1, y), px(x, y + 1), px(x + 1, y + 1));
                for ch in 0..3 {
                    most = most.max(((a[ch] + d[ch] - b[ch] - c[ch]) / 4.0).abs());
                }
            }
        }
        most
    }

    /// `(with the checkerboard model, with a plain model)` phase energy of a deep-violet patch whose blue is `blue`.
    fn violet(cell: [u8; 4], blue: f32, clip: Option<f32>) -> (f32, f32) {
        patch_energy(cell, [0.6, 0.02, blue], clip)
    }

    /// `(with the checkerboard model, with a plain model)` phase energy of a `patch` (RGB) on a grey background.
    fn patch_energy(cell: [u8; 4], patch: [f32; 3], clip: Option<f32>) -> (f32, f32) {
        let layout = Layout::from_cell(cell).unwrap();
        let (w, h) = (96usize, 96usize);
        let m = patch_mosaic(w, h, cell, [0.4, 0.4, 0.4], patch);
        let mut p = params(32, 8, Gain::None);
        p.clip = clip;
        let run = |r: &dyn TileRunner| denoise_bayer(&m, w, h, layout, r, &p, &Control::default()).unwrap();
        let checker = Checker { mock: Mock { tile: 32, scale: 1.0 }, delta: 0.05, always: false };
        (phase_energy(&run(&checker)), phase_energy(&run(&Mock { tile: 32, scale: 1.0 })))
    }

    #[test]
    fn near_clipped_single_channel_cells_do_not_gain_a_checkerboard() {
        for blue in [0.90, 0.92, 0.93, 0.95, 0.97, 0.99, 1.0] {
            // without protection the stand-in's checkerboard is there to be removed
            let (bare, plain) = violet([0, 1, 1, 2], blue, None);
            assert!(bare > plain + 0.01, "blue {blue}: the stand-in adds no checkerboard ({bare} vs {plain})");
            let (got, plain) = violet([0, 1, 1, 2], blue, Some(0.99));
            assert!(got <= plain + 1e-6, "blue {blue}: phase energy {got} above the plain cells' {plain}");
        }
    }

    #[test]
    fn partly_near_white_saturated_cells_lose_part_of_the_checkerboard() {
        // Below 90 % of clip the near-white weight is partial (about 0.33, 0.73 and 0.98 at blue 0.80, 0.84 and 0.88),
        // and protection blends toward the plain cells by that weight, so a share of the checkerboard is left: less
        // than without protection, and less the closer blue is to white.
        let mut last = f32::INFINITY;
        for blue in [0.80, 0.84, 0.88, 0.90] {
            let (bare, plain) = violet([0, 1, 1, 2], blue, None);
            assert!(bare > plain + 0.01, "blue {blue}: the stand-in adds no checkerboard ({bare} vs {plain})");
            let (got, _) = violet([0, 1, 1, 2], blue, Some(0.99));
            assert!(got < bare, "blue {blue}: protection left phase energy {got}, not below unprotected {bare}");
            assert!(got <= last + 1e-6, "blue {blue}: phase energy {got} rose from {last} as blue neared white");
            if blue < 0.89 {
                // a ramp, not a switch: part of the checkerboard is still there
                assert!(got > plain + 1e-4, "blue {blue}: protection removed the checkerboard whole ({got} vs {plain})");
            }
            last = got;
        }
    }

    #[test]
    fn partly_saturated_near_white_cells_lose_part_of_the_checkerboard() {
        // darkest sample at 10 % of the brightest is halfway along the saturation ramp, so about half the
        // checkerboard is removed
        let patch = [0.9, 0.09, 0.09];
        let (bare, plain) = patch_energy([0, 1, 1, 2], patch, None);
        assert!(bare > plain + 0.01, "the stand-in adds no checkerboard ({bare} vs {plain})");
        let (got, _) = patch_energy([0, 1, 1, 2], patch, Some(0.99));
        assert!(got < bare, "protection left phase energy {got}, not below unprotected {bare}");
        assert!(got > plain + 1e-4, "protection removed the checkerboard whole ({got} vs {plain})");
    }

    #[test]
    fn saturated_patches_two_cells_wide_are_protected() {
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (96usize, 96usize);
        let checker = Checker { mock: Mock { tile: 32, scale: 1.0 }, delta: 0.05, always: false };
        // two cells wide down the picture, across it, and both ways
        for (xs, ys) in [(48..52, 0..96), (0..96, 48..52), (48..52, 48..52)] {
            let m: Vec<f32> = (0..w * h)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    let rgb = if xs.contains(&x) && ys.contains(&y) { [0.6, 0.02, 0.95] } else { [0.4, 0.4, 0.4] };
                    rgb[[0, 1, 1, 2][(y % 2) * 2 + x % 2]]
                })
                .collect();
            let mut p = params(32, 8, Gain::None);
            let bare = denoise_bayer(&m, w, h, layout, &checker, &p, &Control::default()).unwrap();
            let plain = denoise_bayer(&m, w, h, layout, &Mock { tile: 32, scale: 1.0 }, &p, &Control::default()).unwrap();
            p.clip = Some(0.99);
            let got = denoise_bayer(&m, w, h, layout, &checker, &p, &Control::default()).unwrap();
            let off = |a: &Rgb32f| a.data.iter().flatten().zip(plain.data.iter().flatten()).fold(0f32, |most, (a, b)| most.max((a - b).abs()));
            assert!(off(&bare) > 0.01, "patch {xs:?} × {ys:?}: the stand-in adds no checkerboard");
            assert!(off(&got) < 1e-5, "patch {xs:?} × {ys:?}: {} of the checkerboard is left", off(&got));
        }
    }

    #[test]
    fn saturated_patches_across_a_tile_edge_are_protected_like_inside_one() {
        // 64 cells across and down in tiles of 32 with no overlap: two tiles each way that meet at cell 32 (sample
        // 64), so a strip two cells wide over samples 62..66 is one cell wide in each tile
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (128usize, 128usize);
        assert_eq!(grid(w, h, layout, 32, 0), (vec![0, 32], vec![0, 32]));
        let checker = Checker { mock: Mock { tile: 32, scale: 1.0 }, delta: 0.05, always: false };
        for vertical in [true, false] {
            for strip in [40..44, 62..66] {
                let m: Vec<f32> = (0..w * h)
                    .map(|i| {
                        let (x, y) = (i % w, i / w);
                        let rgb = if strip.contains(if vertical { &x } else { &y }) { [0.6, 0.02, 0.95] } else { [0.4, 0.4, 0.4] };
                        rgb[[0, 1, 1, 2][(y % 2) * 2 + x % 2]]
                    })
                    .collect();
                let mut p = params(32, 0, Gain::None);
                let bare = denoise_bayer(&m, w, h, layout, &checker, &p, &Control::default()).unwrap();
                let plain = denoise_bayer(&m, w, h, layout, &Mock { tile: 32, scale: 1.0 }, &p, &Control::default()).unwrap();
                p.clip = Some(0.99);
                let got = denoise_bayer(&m, w, h, layout, &checker, &p, &Control::default()).unwrap();
                let off = |a: &Rgb32f| a.data.iter().flatten().zip(plain.data.iter().flatten()).fold(0f32, |most, (a, b)| most.max((a - b).abs()));
                assert!(off(&bare) > 0.01, "strip {strip:?} (vertical: {vertical}): the stand-in adds no checkerboard");
                assert!(off(&got) < 1e-5, "strip {strip:?} (vertical: {vertical}): {} of the checkerboard is left", off(&got));
            }
        }
    }

    #[test]
    fn without_saturation_protection_only_clipped_areas_are_kept() {
        // a runner that draws no checkerboard of its own keeps its answer on saturated areas below white
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (96usize, 96usize);
        let model = Checker { mock: Mock { tile: 32, scale: 1.0 }, delta: 0.05, always: true };
        for (blue, kept) in [(0.95, false), (1.0, true)] {
            let m = patch_mosaic(w, h, [0, 1, 1, 2], [0.4, 0.4, 0.4], [0.6, 0.02, blue]);
            let mut p = params(32, 8, Gain::None);
            p.protect_saturated = false;
            let bare = denoise_bayer(&m, w, h, layout, &model, &p, &Control::default()).unwrap();
            p.clip = Some(0.99);
            let got = denoise_bayer(&m, w, h, layout, &model, &p, &Control::default()).unwrap();
            if kept {
                assert!(phase_energy(&got) < 1e-6, "a clipped area still takes the plain cells");
            } else {
                assert_eq!(got.data, bare.data, "blue {blue}: a saturated area below white changed");
            }
        }
    }

    #[test]
    fn a_sharp_neutral_edge_across_a_cell_is_not_protected() {
        // bright 0.9 against dark 0.02, the edge between the two columns (or rows) of a cell: that cell alone looks
        // like deep violet, but it is one cell wide, and nothing is clipped, so the model's answer must stand. A dark
        // line two samples wide over the border of two cells splits both, in opposite samples: no patch either.
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (96usize, 96usize);
        let model = Checker { mock: Mock { tile: 32, scale: 1.0 }, delta: 0.05, always: true };
        for (vertical, line) in [(true, false), (false, false), (true, true), (false, true)] {
            let dark = |at: usize| if line { at == 49 || at == 50 } else { at > 48 };
            let m: Vec<f32> = (0..w * h).map(|i| if dark(if vertical { i % w } else { i / w }) { 0.02 } else { 0.9 }).collect();
            let mut p = params(32, 8, Gain::None);
            let bare = denoise_bayer(&m, w, h, layout, &model, &p, &Control::default()).unwrap();
            p.clip = Some(0.99);
            let got = denoise_bayer(&m, w, h, layout, &model, &p, &Control::default()).unwrap();
            assert_eq!(got.data, bare.data, "a neutral edge (vertical: {vertical}, line: {line}) changed by highlight protection");
        }
    }

    #[test]
    fn every_bayer_layout_is_protected() {
        for cell in [[0u8, 1, 1, 2], [1, 0, 2, 1], [1, 2, 0, 1], [2, 1, 1, 0]] {
            for blue in [0.90, 0.95] {
                let (got, plain) = violet(cell, blue, Some(0.99));
                assert!(got <= plain + 1e-6, "layout {cell:?}, blue {blue}: phase energy {got} above the plain cells' {plain}");
            }
        }
    }

    #[test]
    fn unclipped_neutral_and_midtone_areas_are_unchanged() {
        // a model that changes every cell: where nothing is clipped or near-clipped and saturated, protection must not
        // touch its answer
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (96usize, 96usize);
        let model = Checker { mock: Mock { tile: 32, scale: 1.0 }, delta: 0.05, always: true };
        for (back, patch) in [
            ([0.4, 0.4, 0.4], [0.5, 0.5, 0.5]),    // neutral midtones
            ([0.4, 0.4, 0.4], [0.94, 0.94, 0.94]), // neutral highlight just below clip − 0.03
            ([0.4, 0.4, 0.4], [0.6, 0.3, 0.9]),    // bright, moderately saturated
            ([0.2, 0.3, 0.1], [0.3, 0.05, 0.4]),   // saturated but far from white
        ] {
            let m = patch_mosaic(w, h, [0, 1, 1, 2], back, patch);
            let mut p = params(32, 8, Gain::None);
            let bare = denoise_bayer(&m, w, h, layout, &model, &p, &Control::default()).unwrap();
            p.clip = Some(0.99);
            let got = denoise_bayer(&m, w, h, layout, &model, &p, &Control::default()).unwrap();
            assert_eq!(got.data, bare.data, "patch {patch:?} changed by highlight protection");
        }
    }

    #[test]
    fn cancelling_and_progress_work() {
        let layout = Layout { dx: 0, dy: 0 };
        let (w, h) = (150usize, 110usize);
        let m = mosaic(w, h, [0, 1, 1, 2]);
        let cancel = AtomicBool::new(true);
        let r = denoise_bayer(
            &m,
            w,
            h,
            layout,
            &Mock { tile: 32, scale: 1.0 },
            &params(32, 8, Gain::None),
            &Control { cancel: Some(&cancel), progress: None },
        );
        assert!(matches!(r, Err(Error::Cancelled)));
        let seen = std::sync::Mutex::new(Vec::new());
        let f = |d: usize, n: usize| seen.lock().unwrap().push((d, n));
        denoise_bayer(&m, w, h, layout, &Mock { tile: 32, scale: 1.0 }, &params(32, 8, Gain::None), &Control { cancel: None, progress: Some(&f) })
            .unwrap();
        let seen = seen.into_inner().unwrap();
        let total = tile_count(w, h, layout, 32, 8);
        assert!(total > 1);
        assert_eq!(seen.last(), Some(&(total, total)));
        assert!(seen.windows(2).all(|p| p[1].0 == p[0].0 + 1));
    }

    #[test]
    fn hostile_inputs_are_errors() {
        let layout = Layout { dx: 0, dy: 0 };
        let mock = Mock { tile: 32, scale: 1.0 };
        let p = params(32, 8, Gain::None);
        assert!(matches!(denoise_bayer(&[], 0, 0, layout, &mock, &p, &Control::default()), Err(Error::Input(_))));
        assert!(matches!(denoise_bayer(&[0.0; 10], 4, 4, layout, &mock, &p, &Control::default()), Err(Error::Input(_))));
        assert!(matches!(denoise_bayer(&[0.0; 16], 4, 4, layout, &mock, &params(32, 16, Gain::None), &Control::default()), Err(Error::Input(_))));
        struct Bad(Vec<f32>);
        impl TileRunner for Bad {
            fn run(&self, _: &[f32]) -> Result<Vec<f32>, Error> {
                Ok(self.0.clone())
            }
        }
        assert!(matches!(denoise_bayer(&[0.5; 16], 4, 4, layout, &Bad(vec![0.0; 5]), &p, &Control::default()), Err(Error::Model(_))));
        assert!(matches!(denoise_bayer(&[0.5; 16], 4, 4, layout, &Bad(vec![f32::NAN; 3 * 64 * 64]), &p, &Control::default()), Err(Error::Model(_))));
    }

    #[test]
    fn accepts_102_mp_inputs_and_rejects_inputs_above_the_limit() {
        let layout = Layout { dx: 0, dy: 0 };
        let model = Mock { tile: 32, scale: 1.0 };
        let p = params(32, 8, Gain::None);
        assert!(matches!(
            denoise_bayer(&[], 11_648, 8_736, layout, &model, &p, &Control::default()),
            Err(Error::Input(message)) if message == "the mosaic does not have width × height samples"
        ));
        assert!(matches!(
            denoise_bayer(&[], MAX_PIXELS + 1, 1, layout, &model, &p, &Control::default()),
            Err(Error::Input(message)) if message == "the picture has no size, or is too large"
        ));
    }
}
