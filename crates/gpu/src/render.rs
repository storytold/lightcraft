//! The GPU renderer: the CPU pipeline's stages, evaluated on the device where a kernel exists and
//! on the CPU otherwise (per-stage hybrid). Stage results stay on the device and are cached per
//! view exactly like [`lightcraft_pipeline::StageCache`] (same keys, see [`lightcraft_pipeline::Plan`]).

mod lens_blur;

#[cfg(feature = "test-support")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use lightcraft_develop::DevelopSettings;
use lightcraft_geom::Orientation;
use lightcraft_pipeline::finish::{FinishParams, FinishParamsInput, MASK_TERMS, local_curve_luts, mask_terms};
use lightcraft_pipeline::geometry::SampleMode;
use lightcraft_pipeline::haze::HazeMap;
use lightcraft_pipeline::lens_blur::SubjectEstimate;
use lightcraft_pipeline::local::plane_at;
use lightcraft_pipeline::masks::{self as cpu_masks, AlphaCache, AlphaKeys, BrushDabs, alpha_key};
use lightcraft_pipeline::nrc_joint::JointNoise;
use lightcraft_pipeline::{DeepImage, DeepSamples, OutputDepth, Plan, RenderRequest, Rendered, SourceInfo, local, texture};
use lightcraft_raster::resample::Filter;
use lightcraft_raster::{Histogram, Plane, Rgb32f, Rgba8};

use crate::ctx::{Buf, FailKind, Gpu, fail, groups1, groups2};
use crate::params::{DEEP_WRITTEN, MaskTables, Present, finish_block};

/// Device-resident stages of one view, kept next to the CPU [`lightcraft_pipeline::StageCache`]
/// (as its extension). Holds the last two output sizes, like the CPU cache.
#[derive(Default)]
pub struct GpuStages {
    entries: Mutex<Vec<Entry>>,
    /// The uploaded source (a view renders one photo at several sizes).
    source: Mutex<Option<(Weak<Rgb32f>, Arc<Buf>)>>,
    /// V30's whole-frame coefficients, identified by the CPU map that generated them.
    haze: Mutex<Option<(Weak<HazeMap>, Arc<Buf>)>>,
    #[cfg(feature = "test-support")]
    haze_uploads: AtomicU64,
}

const CAPACITY: usize = 2;

#[derive(Clone)]
struct Entry {
    /// Identifies the source without keeping it alive (a source its owner evicted is freed, and its entries go the next time the cache is looked at).
    src: Weak<Rgb32f>,
    geo: u64,
    sampled: Arc<Buf>,
    lin: Option<(u64, Arc<Buf>)>,
    /// The joint colour NR's noise model of the whole frame, keyed by `Plan::noise_key`.
    colour_noise: Option<(u64, JointNoise)>,
    /// The noise at black the signed spot heal works in (`lightcraft_pipeline::black_noise`), keyed by `Plan::black_key`.
    black_noise: Option<(u64, Option<f32>)>,
    planes: Planes,
    masks: MaskStages,
}

/// What one output keeps of its masks between renders.
#[derive(Clone, Default)]
struct MaskStages {
    /// Alphas of the last render's masks, as [`lightcraft_pipeline::masks::AlphaCache`] keeps them
    /// on the CPU (same keys).
    alphas: AlphaCache<Buf>,
    /// What brushes without Auto Mask have painted (at most two planes a component), the least
    /// recently used first.
    painted: Vec<Painted>,
    /// Strokes those brushes have rasterized on the device.
    #[cfg(feature = "test-support")]
    strokes_painted: u64,
}

/// The coverage of a brush's first `strokes` strokes, before the component's invert: a render that
/// has these strokes rasterizes only the ones after them.
#[derive(Clone)]
struct Painted {
    /// Their [`cpu_masks::brush_keys`] key.
    key: u64,
    /// The mask id and component index that keep it (any brush with these strokes may use it).
    by: (u32, usize),
    strokes: usize,
    /// Their dabs and work, which decide between GPU and CPU (see [`paint_brush`]).
    dabs: usize,
    work: f64,
    plane: Arc<Buf>,
}

/// Most device bytes one output keeps in painted planes.
const PAINTED_BYTES: usize = 256 << 20;

/// Spatial planes of one linear image (`key` = its `lin_key`), each tagged with its radius.
#[derive(Clone, Default)]
struct Planes {
    key: u64,
    log_l: Option<Arc<Buf>>,
    base: Option<(local::BaseKey, Arc<Buf>)>,
    clarity: Option<(u32, Arc<Buf>)>,
    texture: Option<(u32, Arc<Buf>)>,
    own: Option<(u32, Arc<Buf>)>,
    sharpen: Option<(local::SharpenKey, Arc<Buf>)>,
    dark: Option<(u32, Arc<Buf>, f32)>,
    chroma: Option<(u32, Arc<Buf>)>,
}

impl GpuStages {
    fn get(&self, src: &Arc<Rgb32f>, geo: u64) -> Option<Entry> {
        self.lock().iter().find(|e| e.geo == geo && std::ptr::eq(e.src.as_ptr(), Arc::as_ptr(src))).cloned()
    }

    fn put(&self, e: Entry) {
        let mut v = self.lock();
        v.retain(|o| !(o.geo == e.geo && std::ptr::eq(o.src.as_ptr(), e.src.as_ptr())));
        v.push(e);
        while v.len() > CAPACITY {
            v.remove(0);
        }
    }

    fn source(&self, src: &Arc<Rgb32f>, upload: impl FnOnce() -> Buf) -> Arc<Buf> {
        let mut g = self.source.lock().unwrap_or_else(|e| e.into_inner());
        match &*g {
            Some((s, b)) if std::ptr::eq(s.as_ptr(), Arc::as_ptr(src)) => b.clone(),
            _ => {
                *g = None; // free the previous photo's buffer first
                let b = Arc::new(upload());
                *g = Some((Arc::downgrade(src), b.clone()));
                b
            }
        }
    }

    fn haze(&self, map: &Arc<HazeMap>, upload: impl FnOnce() -> Buf) -> Arc<Buf> {
        let mut slot = self.haze.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((key, buffer)) = &*slot
            && std::ptr::eq(key.as_ptr(), Arc::as_ptr(map))
        {
            return buffer.clone();
        }
        *slot = None;
        let buffer = Arc::new(upload());
        if !crate::ctx::failed() {
            *slot = Some((Arc::downgrade(map), buffer.clone()));
            #[cfg(feature = "test-support")]
            self.haze_uploads.fetch_add(1, Ordering::Relaxed);
        }
        buffer
    }

    #[cfg(feature = "test-support")]
    pub fn haze_uploads(&self) -> u64 {
        self.haze_uploads.load(Ordering::Relaxed)
    }

    #[cfg(feature = "test-support")]
    pub fn strokes_painted(&self) -> u64 {
        self.lock().iter().map(|e| e.masks.strokes_painted).sum()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|e| e.src.strong_count() > 0); // entries of a freed source can never hit
        let mut s = self.source.lock().unwrap_or_else(|e| e.into_inner());
        if s.as_ref().is_some_and(|(w, _)| w.strong_count() == 0) {
            *s = None; // free the dead source's device upload
        }
        drop(s);
        let mut haze = self.haze.lock().unwrap_or_else(|e| e.into_inner());
        if haze.as_ref().is_some_and(|(map, _)| map.strong_count() == 0) {
            *haze = None;
        }
        g
    }

    /// Number of cached output sizes.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Device bytes held (each buffer counted once).
    pub fn bytes(&self) -> usize {
        let mut seen: Vec<*const Buf> = Vec::new();
        let mut total = 0;
        let mut add = |b: &Arc<Buf>| {
            let p = Arc::as_ptr(b);
            if !seen.contains(&p) {
                seen.push(p);
                total += b.len * 4;
            }
        };
        for e in self.lock().iter() {
            add(&e.sampled);
            if let Some((_, b)) = &e.lin {
                add(b);
            }
            let p = &e.planes;
            p.log_l.iter().for_each(&mut add);
            p.base.iter().for_each(|(_, b)| add(b));
            p.clarity.iter().for_each(|(_, b)| add(b));
            p.texture.iter().for_each(|(_, b)| add(b));
            p.own.iter().for_each(|(_, b)| add(b));
            p.sharpen.iter().for_each(|(_, b)| add(b));
            p.dark.iter().for_each(|(_, b, _)| add(b));
            p.chroma.iter().for_each(|(_, b)| add(b));
            e.masks.alphas.planes().for_each(&mut add);
            e.masks.painted.iter().for_each(|p| add(&p.plane));
        }
        if let Some((_, b)) = &*self.source.lock().unwrap_or_else(|e| e.into_inner()) {
            add(b);
        }
        if let Some((_, b)) = &*self.haze.lock().unwrap_or_else(|e| e.into_inner()) {
            add(b);
        }
        total
    }

    /// Drop everything (e.g. when memory is needed).
    pub fn clear(&self) {
        self.lock().clear();
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.haze.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A render in progress: the device and the commands recorded so far. Reading a result back
/// submits everything recorded before it.
pub(crate) struct Cx<'a> {
    pub gpu: &'a Gpu,
    enc: Option<wgpu::CommandEncoder>,
    /// Kernel invocations recorded since the last submit.
    pending: u64,
    /// Geometry and resampling workgroups expected, and the counter they update on the device.
    grid_groups: u32,
    completed: Option<Buf>,
    partial_crop: bool,
    /// Buffers shared with other renders that recorded commands read from (the resident grain
    /// tables, the planes a brush kept): kept until those commands are submitted. Declared after `enc`, so an unsubmitted
    /// encoder is dropped before them.
    held: Vec<std::sync::Arc<Buf>>,
}

/// Kernel invocations recorded before a render submits them (under one full-size pass over a
/// 24 MP export, several passes over a preview): no single submission runs long.
const FLUSH_INVOCATIONS: u64 = 16 << 20;

/// Target pixels per dispatch of the resampling and finish stages.
const BAND_PIXELS: usize = 4 << 20;

/// The U16 pack kernel consumes two RGB pixels per invocation, 256 invocations per group.
pub(crate) const U16_PACK_PIXELS: usize = 512;

impl<'a> Cx<'a> {
    pub fn new(gpu: &'a Gpu) -> Cx<'a> {
        Cx { gpu, enc: Some(gpu.encoder()), pending: 0, grid_groups: 0, completed: None, partial_crop: false, held: Vec::new() }
    }

    /// Record kernel `name` (see [`Gpu::run`]).
    pub fn run(&mut self, name: &str, p: &[u32], bufs: &[Option<&Buf>], groups: [u32; 3]) {
        // A thin image can fit the buffer limit and still need more groups along
        // one axis than the device supports. A validation error would disable
        // the GPU for every later photo, even those well inside the limits.
        let limit = self.gpu.device.limits().max_compute_workgroups_per_dimension;
        if groups.iter().any(|&n| n > limit) {
            fail(FailKind::Limit, format!("{name} dispatch {groups:?} exceeds the device limit of {limit} groups per axis"));
            return;
        }
        let invocations = groups.iter().map(|g| *g as u64).product::<u64>() * 256;
        if self.pending > 0 && self.pending + invocations > FLUSH_INVOCATIONS {
            self.flush();
        }
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        let completed = self.completed.as_ref().filter(|_| name == "main");
        self.gpu.run(enc, name, p, bufs, groups, completed);
        // every kernel runs 256 invocations per workgroup
        self.pending += invocations;
        if self.pending >= FLUSH_INVOCATIONS {
            self.flush();
        }
    }

    /// Issue #3037: a single full-resolution resample can exceed the submission budget
    /// before `run` gets a chance to flush. Keep each dispatch short and count its tiles:
    /// the finish pass alone cannot tell missing RGB rows from real black pixels.
    fn grid(&mut self, name: &str, params: &[u32], inputs: [Option<&Buf>; 3], (w, h): (usize, usize)) {
        let completed = self.completed.take().unwrap_or_else(|| self.zeroed(1));
        let [nx, ny, _] = groups2(w, h, [16, 16]);
        self.grid_groups += nx * ny;
        let rows = (BAND_PIXELS as u32 / 256 / nx).max(1);
        let mut p = params.to_vec();
        p.push(0);
        // Fault injection: the tail of the dispatch silently disappears.
        let end = if self.partial_crop && name == "sample_affine" { ny * 2 / 3 } else { ny };
        for y in (0..end).step_by(rows as usize) {
            p[params.len()] = y * 16;
            self.run(name, &p, &[inputs[0], inputs[1], inputs[2], Some(&completed)], [nx, rows.min(end - y), 1]);
        }
        self.completed = Some(completed);
    }

    // White balance has no neighbours. Keep each workgroup on 256 contiguous
    // pixels, including across row boundaries, and count it like a grid tile.
    fn white_balance(&mut self, n: usize, matrix: Option<[[f32; 3]; 3]>, signed: bool, src: &Buf, dst: &Buf) {
        let completed = self.completed.take().unwrap_or_else(|| self.zeroed(1));
        self.grid_groups += n.div_ceil(256) as u32;
        let mut p = vec![n as u32, matrix.is_some() as u32];
        p.extend(matrix.unwrap_or_default().iter().flatten().map(|v| v.to_bits()));
        p.push(u32::from(signed));
        for start in (0..n).step_by(BAND_PIXELS) {
            p.push(start as u32);
            self.run("wb_k", &p, &[Some(src), Some(dst), None, Some(&completed)], groups1(BAND_PIXELS.min(n - start)));
            p.pop();
        }
        self.completed = Some(completed);
    }

    /// The finish kernel's `aux` buffer: `aux`, then the crystal grain's tables when it has them
    /// (copied on the GPU from the resident ones, see [`Gpu::grain_tables`]).
    pub fn finish_aux(&mut self, aux: &[f32], grain: Option<&lightcraft_pipeline::finish::GrainModel>) -> Buf {
        let Some(lightcraft_pipeline::finish::GrainModel::Crystal(g)) = grain else { return self.gpu.upload(aux) };
        let tables: usize = g.tile.sats.iter().map(Vec::len).sum();
        let out = self.gpu.buffer(aux.len().saturating_add(tables));
        if !aux.is_empty() && out.raw().size() >= (aux.len() as u64) * 4 {
            self.gpu.queue.write_buffer(out.raw(), 0, bytemuck::cast_slice(aux));
        }
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        self.held.extend(self.gpu.grain_tables(enc, &g.tile, &out, aux.len()));
        out
    }

    /// Submit what is recorded and read back `len` 32-bit words of `b` as `T` values.
    pub async fn read<T: bytemuck::Pod>(&mut self, b: &Buf, len: usize) -> Vec<T> {
        self.pending = 0;
        let enc = self.enc.take().unwrap_or_else(|| self.gpu.encoder());
        let out = self.gpu.finish_and_read(enc, b, len).await;
        self.held.clear();
        out
    }

    /// Submit what is recorded so far without waiting. Renders submit stage by stage and every
    /// [`FLUSH_INVOCATIONS`]: long submissions are what GPU watchdogs reset (Windows TDR, the
    /// i915 hang check; issue #78's iGPU spent seconds on an export recorded as one submission),
    /// and buffers dropped by earlier work become reusable by later work (lower peak memory).
    pub fn flush(&mut self) {
        self.pending = 0;
        if let Some(enc) = self.enc.take() {
            self.gpu.submit([enc.finish()]);
        }
        self.held.clear();
    }

    /// Submit what is recorded and wait for it (profiling only: stage timings).
    pub fn sync(&mut self) {
        self.pending = 0;
        if let Some(enc) = self.enc.take() {
            self.gpu.submit([enc.finish()]);
        }
        self.held.clear();
        let _ = self.gpu.poll(wgpu::PollType::wait_indefinitely());
    }

    /// A zero-filled buffer (the clear is recorded).
    pub fn zeroed(&mut self, len: usize) -> Buf {
        let out = self.gpu.buffer(len);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.clear_buffer(out.raw(), 0, None);
        out
    }

    /// A copy of `b` (recorded).
    pub fn copy(&mut self, b: &Buf) -> Buf {
        let out = self.gpu.buffer(b.len);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_buffer(b.raw(), 0, out.raw(), 0, (b.len * 4) as u64);
        out
    }

    /// `len` values of `b` from `offset` (both in 32-bit words), as a new buffer (recorded).
    pub fn slice(&mut self, b: &Buf, offset: usize, len: usize) -> Buf {
        let out = self.gpu.buffer(len);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_buffer(b.raw(), (offset * 4) as u64, out.raw(), 0, (len * 4) as u64);
        out
    }

    /// Copy all of `src` into `dst` at `offset` (32-bit words; recorded).
    pub fn copy_into(&mut self, src: &Buf, dst: &Buf, offset: usize) {
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_buffer(src.raw(), 0, dst.raw(), (offset * 4) as u64, (src.len * 4) as u64);
    }

    /// Copy `w × h` texels from `b` (rows of `stride` 32-bit texels, a multiple of 64) into
    /// `texture` (recorded).
    pub fn copy_to_texture(&mut self, b: &Buf, stride: usize, texture: &wgpu::Texture, w: usize, h: usize) {
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: b.raw(),
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some((stride * 4) as u32), rows_per_image: Some(h as u32) },
            },
            wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
        );
    }

    /// The rectangle `r` ([x0, y0, x1, y1), in pixels) of `b`, an interleaved RGB image `img_w` pixels
    /// wide, read back (one row copy recorded per row, into a buffer of just the rectangle).
    pub async fn read_rect(&mut self, b: &Buf, img_w: usize, r: [usize; 4]) -> Rgb32f {
        let (cw, ch) = (r[2] - r[0], r[3] - r[1]);
        let out = self.gpu.buffer(cw * ch * 3);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        for y in 0..ch {
            let from = (((r[1] + y) * img_w + r[0]) * 3 * 4) as u64;
            enc.copy_buffer_to_buffer(b.raw(), from, out.raw(), (y * cw * 3 * 4) as u64, (cw * 3 * 4) as u64);
        }
        self.read_rgb(&out, cw, ch).await
    }

    /// `src`, a compact image of the rectangle `r`, written into `dst`, an interleaved RGB image
    /// `img_w` pixels wide (one row copy recorded per row).
    pub fn write_rect(&mut self, src: &Buf, dst: &Buf, img_w: usize, r: [usize; 4]) {
        let (cw, ch) = (r[2] - r[0], r[3] - r[1]);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        for y in 0..ch {
            let to = (((r[1] + y) * img_w + r[0]) * 3 * 4) as u64;
            enc.copy_buffer_to_buffer(src.raw(), (y * cw * 3 * 4) as u64, dst.raw(), to, (cw * 3 * 4) as u64);
        }
    }

    pub async fn read_rgb(&mut self, b: &Buf, w: usize, h: usize) -> Rgb32f {
        Rgb32f { width: w, height: h, data: self.read(b, w * h * 3).await }
    }

    pub async fn read_plane(&mut self, b: &Buf, w: usize, h: usize) -> Plane {
        Plane { width: w, height: h, data: self.read(b, w * h).await }
    }
}

pub(crate) fn rgb_words(img: &Rgb32f) -> &[f32] {
    bytemuck::cast_slice(&img.data)
}

// ---------------------------------------------------------------------------------------------
// Filters (twins of `lightcraft_raster::blur` / `resample` and `lightcraft_pipeline::local`)

/// Rows each `box_v` thread slides its running sum over (at least; longer for large radii, up to
/// the image height, so the priming sum stays a small share of the work).
const CHUNK: usize = 16;

/// Horizontal radius from which the horizontal passes of [`gaussian`] run as vertical passes on the
/// transposed image: two transposes, then O(1) work per pixel per pass instead of `box_h`'s 2r + 1
/// reads per pixel, which at Dehaze's radii runs seconds on an iGPU (long enough for a GPU reset).
/// From `bench_kernels` on 6000 × 4000: at sigma 8 (radii 7–8) the transposed blur takes half the
/// time on an Intel iGPU (Raptor Lake, 222 → 108 ms for one channel) and about the same on an
/// RTX 4060 (one channel 7.9 → 7.1 ms, three 31 → 38 ms); below it `box_h` is as fast.
const TRANSPOSE_FROM: usize = 8;

/// One box pass of radius `r` (clamped edges) over a `w × h` image of `nc` interleaved channels,
/// `src → dst`: horizontal or vertical.
fn box_pass(cx: &mut Cx<'_>, horizontal: bool, src: &Buf, dst: &Buf, (w, h): (usize, usize), nc: usize, r: usize) {
    // Not capped: priming reads at most one pixel per output row (`box_v` primes over the window
    // clamped to the image), so the work per pixel stays bounded at any radius.
    let chunk = (2 * r + 1).max(CHUNK).min(h.max(CHUNK));
    let p = [w as u32, h as u32, nc as u32, r as u32, chunk as u32];
    let (k, groups) = if horizontal { ("box_h", groups2(w, h, [64, 4])) } else { ("box_v", groups2(w, h.div_ceil(chunk), [64, 4])) };
    cx.run(k, &p, &[Some(src), Some(dst)], groups);
}

/// Transpose of a `w × h` image of `nc` interleaved channels, `src → dst` (an `h × w` image).
fn transpose(cx: &mut Cx<'_>, src: &Buf, dst: &Buf, (w, h): (usize, usize), nc: usize) {
    cx.run("transpose", &[w as u32, h as u32, nc as u32], &[Some(src), Some(dst)], groups2(w, h, [16, 16]));
}

/// A step of [`gaussian`]: a box pass over an image of the given dimensions (horizontal or
/// vertical), or a transpose of it.
enum Step {
    Box { horizontal: bool, r: usize, dims: (usize, usize) },
    Transpose((usize, usize)),
}

/// Gaussian blur of a `w × h` image of `nc` interleaved channels: three box passes each way
/// (`lightcraft_raster::blur::gaussian`). Wide horizontal radii run as vertical passes on the
/// transposed image (see [`TRANSPOSE_FROM`]).
pub(crate) fn gaussian(cx: &mut Cx<'_>, src: &Buf, w: usize, h: usize, nc: usize, sigma: f32) -> Buf {
    let steps = gaussian_steps(sigma, w, h);
    if steps.is_empty() {
        return cx.copy(src);
    }
    // ping-pong between two buffers (a transposed image has the same size)
    let mut bufs = [cx.gpu.buffer(w * h * nc), cx.gpu.buffer(w * h * nc)];
    for (i, step) in steps.iter().enumerate() {
        let (out, prev) = (&bufs[i % 2], &bufs[(i + 1) % 2]);
        let from = if i == 0 { src } else { prev };
        match *step {
            Step::Box { horizontal, r, dims } => box_pass(cx, horizontal, from, out, dims, nc, r),
            Step::Transpose(dims) => transpose(cx, from, out, dims, nc),
        }
    }
    let last = (steps.len() - 1) % 2;
    let [a, b] = std::mem::replace(&mut bufs, [cx.gpu.buffer(0), cx.gpu.buffer(0)]);
    if last == 0 { a } else { b }
}

/// The passes of [`gaussian`]; none when `sigma` blurs nothing.
fn gaussian_steps(sigma: f32, w: usize, h: usize) -> Vec<Step> {
    let Some(radii) = lightcraft_raster::blur::radii_for(sigma, w, h) else {
        return Vec::new();
    };
    let nonzero = || radii.iter().copied().filter(|r| *r > 0);
    let mut steps: Vec<Step> = Vec::new();
    if nonzero().any(|r| r >= TRANSPOSE_FROM) {
        steps.push(Step::Transpose((w, h)));
        steps.extend(nonzero().map(|r| Step::Box { horizontal: false, r, dims: (h, w) }));
        steps.push(Step::Transpose((h, w)));
    } else {
        steps.extend(nonzero().map(|r| Step::Box { horizontal: true, r, dims: (w, h) }));
    }
    steps.extend(nonzero().map(|r| Step::Box { horizontal: false, r, dims: (w, h) }));
    steps
}

/// [`gaussian`] of a buffer the caller no longer needs (`lightcraft_raster::blur::gaussian_owned`): `src` is one of
/// the two ping-pong buffers, so the blur takes one more buffer of its size instead of two.
pub(crate) fn gaussian_owned(cx: &mut Cx<'_>, src: Buf, w: usize, h: usize, nc: usize, sigma: f32) -> Buf {
    let steps = gaussian_steps(sigma, w, h);
    if steps.is_empty() {
        return src;
    }
    // step i reads bufs[(i + 1) % 2] and writes bufs[i % 2]: the first reads `src`
    let bufs = [cx.gpu.buffer(w * h * nc), src];
    for (i, step) in steps.iter().enumerate() {
        let (out, from) = (&bufs[i % 2], &bufs[(i + 1) % 2]);
        match *step {
            Step::Box { horizontal, r, dims } => box_pass(cx, horizontal, from, out, dims, nc, r),
            Step::Transpose(dims) => transpose(cx, from, out, dims, nc),
        }
    }
    let [a, b] = bufs;
    if (steps.len() - 1).is_multiple_of(2) { a } else { b }
}

/// Exact Gaussian (`lightcraft_raster::blur::gaussian_taps`) of a one-channel plane.
pub(crate) fn gaussian_fir(cx: &mut Cx<'_>, src: &Buf, w: usize, h: usize, sigma: f32) -> Buf {
    let taps = lightcraft_raster::blur::gauss_taps(sigma);
    let taps_buf = cx.gpu.upload(&taps);
    let r = (taps.len() / 2) as u32;
    let (tmp, out) = (cx.gpu.buffer(w * h), cx.gpu.buffer(w * h));
    let p = [w as u32, h as u32, r];
    cx.run("gauss_h", &p, &[Some(src), Some(&taps_buf), Some(&tmp)], groups2(w, h, [16, 16]));
    cx.run("gauss_v", &p, &[Some(&tmp), Some(&taps_buf), Some(&out)], groups2(w, h, [16, 16]));
    out
}

/// What each pixel stands out by from its neighbours, for V57's Texture (`lightcraft_pipeline::texture::own`).
fn texture_own(cx: &mut Cx<'_>, log_l: &Buf, w: usize, h: usize, sigma: f32) -> Buf {
    let (s, taps) = texture::cells(sigma, w, h);
    let (cw, ch) = (w.div_ceil(s), h.div_ceil(s));
    // levels in a pass: fewer where a cell is a pixel. Two of those take less than the picture's RGB, which the caller
    // has checked the device can hold; four may not fit
    let n = match s {
        1 if cx.gpu.fits(4 * w * h) => 4,
        1 => 2,
        _ => 8,
    };
    let r = (taps.len() / 2) as u32;
    let taps = cx.gpu.upload(&taps);
    let (a, b, own) = (cx.gpu.buffer(cw * ch * n), cx.gpu.buffer(cw * ch * n), cx.gpu.buffer(w * h));
    for first in (0..texture::LEVELS).step_by(n) {
        let p = [w, h, cw, ch, s, first, n].map(|v| v as u32);
        cx.run("texture_cells", &p, &[Some(log_l), None, Some(&a)], groups2(cw, ch, [16, 16]));
        cx.run("gauss_h", &[cw as u32, (ch * n) as u32, r], &[Some(&a), Some(&taps), Some(&b)], groups2(cw, ch * n, [16, 16]));
        cx.run("gauss_v", &[(cw * n) as u32, ch as u32, r], &[Some(&b), Some(&taps), Some(&a)], groups2(cw * n, ch, [16, 16]));
        cx.run("texture_gather", &p, &[Some(log_l), Some(&a), Some(&own)], groups2(w, h, [16, 16]));
    }
    own
}

/// Resample taps of `lightcraft_raster::resample::resize`, packed for the `resize_*` kernels.
fn taps(src: usize, dst: usize, filter: Filter) -> Vec<u32> {
    let w = lightcraft_raster::resample::weights(src, dst, filter);
    let mut t = Vec::with_capacity(dst * 3);
    let mut weights = Vec::new();
    let base = dst * 3;
    for (lo, ws) in &w {
        t.extend_from_slice(&[*lo as u32, ws.len() as u32, (base + weights.len()) as u32]);
        weights.extend(ws.iter().map(|v| v.to_bits()));
    }
    t.extend(weights);
    t
}

/// `lightcraft_raster::resample::resize` of an `nc`-channel image.
pub(crate) fn resize(cx: &mut Cx<'_>, src: &Buf, (sw, sh): (usize, usize), (dw, dh): (usize, usize), nc: usize, filter: Filter) -> Buf {
    let (dw, dh) = (dw.max(1), dh.max(1));
    if (sw, sh) == (dw, dh) {
        return cx.copy(src);
    }
    let tx = cx.gpu.upload(&taps(sw, dw, filter));
    let tmp = cx.gpu.buffer(dw * sh * nc);
    cx.grid("resize_h", &[sw as u32, sh as u32, dw as u32, nc as u32], [Some(src), Some(&tx), Some(&tmp)], (dw, sh));
    let ty = cx.gpu.upload(&taps(sh, dh, filter));
    let out = cx.gpu.buffer(dw * dh * nc);
    cx.grid("resize_v", &[dw as u32, sh as u32, dh as u32, nc as u32], [Some(&tmp), Some(&ty), Some(&out)], (dw, dh));
    out
}

/// An element-wise kernel of the `map` module over `n` items.
pub(crate) fn map(cx: &mut Cx<'_>, k: &str, n: usize, extra: &[u32], ins: [Option<&Buf>; 3], out: &Buf) {
    let mut p = vec![n as u32];
    p.extend_from_slice(extra);
    cx.run(k, &p, &[ins[0], ins[1], ins[2], Some(out)], groups1(n));
}

/// Self-guided filter of a plane (`local::guided`).
fn guided(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, sigma: f32, eps: f32) -> Buf {
    let ab = guided_coeffs(cx, p, w, h, sigma, eps);
    let q = cx.gpu.buffer(w * h);
    map(cx, "guided_apply", w * h, &[], [Some(p), Some(&ab), None], &q);
    q
}

/// Blurred (a, b) coefficients, interleaved.
fn guided_coeffs(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, sigma: f32, eps: f32) -> Buf {
    let n = w * h;
    let pp = cx.gpu.buffer(2 * n);
    map(cx, "guided_pre", n, &[], [Some(p), None, None], &pp);
    let m = gaussian(cx, &pp, w, h, 2, sigma);
    let ab = cx.gpu.buffer(2 * n);
    map(cx, "guided_ab", n, &[eps.to_bits()], [Some(&m), None, None], &ab);
    gaussian(cx, &ab, w, h, 2, sigma)
}

/// Pixels per thread along the pass of `median_h` / `median_v` (`MED_K` in `blur.wgsl`).
const MEDIAN_K: usize = 4;

/// Separable median of a plane (`local::median_hv`).
fn median_hv(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, r: usize) -> Buf {
    if r == 0 || w * h == 0 {
        return cx.copy(p);
    }
    let pr = [w as u32, h as u32, 1, r.min(local::BASE_DETAIL_MAX) as u32];
    let tmp = cx.gpu.buffer(w * h);
    cx.run("median_h", &pr, &[Some(p), Some(&tmp)], groups2(w.div_ceil(MEDIAN_K), h, [16, 16]));
    let out = cx.gpu.buffer(w * h);
    cx.run("median_v", &pr, &[Some(&tmp), Some(&out)], groups2(w, h.div_ceil(MEDIAN_K), [16, 16]));
    out
}

/// The highlights/shadows base (`local::tone_base`; `detail` 0: V1, no detail removal).
fn tone_base(cx: &mut Cx<'_>, l: &Buf, w: usize, h: usize, sigma: f32, detail: usize, keeps_gaps: bool) -> Buf {
    if detail == 0 {
        return guided_fast(cx, l, w, h, sigma, local::BASE_EPS);
    }
    let m = if keeps_gaps { detail_free(cx, l, w, h, detail) } else { median_hv(cx, l, w, h, detail) };
    guided_fast(cx, &m, w, h, sigma, local::BASE_EPS)
}

/// Log luminance without detail finer than `r` px (`local::detail_free`): clamped between its
/// median at `r` and the median of a `local::BASE_COARSE_STEP`× downscaled copy, enlarged.
fn detail_free(cx: &mut Cx<'_>, l: &Buf, w: usize, h: usize, r: usize) -> Buf {
    if r == 0 || w * h == 0 {
        return cx.copy(l);
    }
    let fine = median_hv(cx, l, w, h, r);
    let s = local::BASE_COARSE_STEP;
    let (lw, lh) = (w.div_ceil(s).max(1), h.div_ceil(s).max(1));
    let lo = resize(cx, l, (w, h), (lw, lh), 1, Filter::Box);
    let lo_median = median_hv(cx, &lo, lw, lh, r);
    let coarse = resize(cx, &lo_median, (lw, lh), (w, h), 1, Filter::Bilinear);
    let out = cx.gpu.buffer(w * h);
    map(cx, "clamp_between_k", w * h, &[], [Some(l), Some(&fine), Some(&coarse)], &out);
    out
}

/// Fast guided filter (`local::guided_fast`): coefficients on a subsampled grid.
fn guided_fast(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, sigma: f32, eps: f32) -> Buf {
    let s = local::guided_fast_step(sigma);
    if s <= 1 {
        return guided(cx, p, w, h, sigma, eps);
    }
    let (lw, lh) = (w.div_ceil(s).max(1), h.div_ceil(s).max(1));
    let lo = resize(cx, p, (w, h), (lw, lh), 1, Filter::Box);
    let ab = guided_coeffs(cx, &lo, lw, lh, sigma / s as f32, eps);
    let up = resize(cx, &ab, (lw, lh), (w, h), 2, Filter::Bilinear);
    let q = cx.gpu.buffer(w * h);
    map(cx, "guided_apply", w * h, &[], [Some(p), Some(&up), None], &q);
    q
}

// ---------------------------------------------------------------------------------------------
// Geometry (`Frame::sample`)

/// Integer pixel map `(x, y) → (m0·x + m1·y + m2, m3·x + m4·y + m5)` from an oriented image back
/// to the source of `w × h` (`Image::oriented`: optional horizontal flip, then quarter turns).
pub(crate) fn orient_map(o: Orientation, w: usize, h: usize) -> [i32; 6] {
    let (flip, turns) = o.to_parts();
    let (w, h) = (w as i32, h as i32);
    let mut ops: Vec<fn(i32, i32) -> [i32; 6]> = Vec::new();
    if flip {
        ops.push(|w, _| [-1, 0, w - 1, 0, 1, 0]);
    }
    let cw: fn(i32, i32) -> [i32; 6] = |_, h| [0, 1, 0, -1, 0, h - 1];
    let half: fn(i32, i32) -> [i32; 6] = |w, h| [-1, 0, w - 1, 0, -1, h - 1];
    match turns {
        1 => ops.push(cw),
        2 => ops.push(half),
        3 => {
            ops.push(half);
            ops.push(cw);
        }
        _ => {}
    }
    // compose: T ← T ∘ op, tracking each op's input size
    let mut t = [1, 0, 0, 0, 1, 0];
    let (mut cw_, mut ch_) = (w, h);
    for op in ops {
        let o = op(cw_, ch_);
        t = [
            t[0] * o[0] + t[1] * o[3],
            t[0] * o[1] + t[1] * o[4],
            t[0] * o[2] + t[1] * o[5] + t[2],
            t[3] * o[0] + t[4] * o[3],
            t[3] * o[1] + t[4] * o[4],
            t[3] * o[2] + t[4] * o[5] + t[5],
        ];
        if o[0] == 0 {
            (cw_, ch_) = (ch_, cw_);
        }
    }
    t
}

fn affine_bits(a: &lightcraft_geom::Affine) -> [u32; 6] {
    a.0.map(|v| (v as f32).to_bits())
}

/// The `sample_warp` kernel's parameters (layout documented in `geom.wgsl`).
fn warp_params(
    wp: &lightcraft_pipeline::optics::Warp,
    base: (usize, usize),
    out: (usize, usize),
    o2t: &lightcraft_geom::Affine,
    sx: f64,
    sy: f64,
) -> Vec<u32> {
    let f = |v: f64| (v as f32).to_bits();
    let mut p = vec![base.0 as u32, base.1 as u32, out.0 as u32, out.1 as u32];
    p.extend(affine_bits(o2t));
    p.extend([f(sx), f(sy), f(wp.w), f(wp.h)]);
    let persp = wp.persp != lightcraft_geom::Homography::IDENTITY;
    p.push(persp as u32);
    p.extend(wp.persp_inv.0.map(f));
    p.push(f(wp.k1));
    p.extend(wp.ca.map(f));
    p.push(f(wp.lens_dist));
    let warp = wp.lens.and_then(|l| l.warp);
    p.push(warp.is_some() as u32);
    let w = warp.unwrap_or_default();
    p.extend(w.planes.iter().flatten().map(|v| f(*v)));
    p.extend([f(w.center.x), f(w.center.y), f(w.radius)]);
    p.extend([f(wp.vig_stops), f(wp.vig_power), f(wp.lens_vig)]);
    let vig = wp.lens.and_then(|l| l.vignette);
    p.push(match vig.map(|v| v.k) {
        None => 0,
        Some(lightcraft_develop::VignettePolynomial::Gain(_)) => 1,
        Some(lightcraft_develop::VignettePolynomial::Attenuation { .. }) => 2,
    });
    let v = vig.unwrap_or_default();
    p.extend(v.k.coefficients().map(f));
    p.extend([f(v.center.x), f(v.center.y), f(v.radius)]);
    p.push(wp.per_channel() as u32);
    p.push(wp.has_gain() as u32);
    debug_assert_eq!(p.len(), 65);
    p
}

/// Output rows per block of [`coverage_mask`]; a block is one mask word (32 px) wide. 16 rows measured
/// ~20 % faster than 8 at 6000 × 4000 (fewer interval evaluations, few more edge pixels).
const COVER_ROWS: usize = 16;

/// The largest source (bytes on the device) a view's stages keep uploaded between renders.
const RETAIN_SOURCE_BYTES: usize = 96 << 20;

/// Big sources uploaded to the shared copy so far (diagnostics and tests).
static SOURCE_UPLOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The one big source (the original a zoom window is cut from) kept on the device for all the
/// views of the photo: the Before and After windows and every pan share it, instead of each
/// view's stages holding (or re-uploading) 288 MB of a 24 MP photo. It does not count as a view's
/// stages; it is released with the buffer pool when the app idles.
static SHARED_SOURCE: std::sync::Mutex<Option<(std::sync::Weak<Rgb32f>, Arc<Buf>)>> = std::sync::Mutex::new(None);

fn shared_source(src: &Arc<Rgb32f>, upload: impl FnOnce() -> Buf) -> Arc<Buf> {
    let mut g = SHARED_SOURCE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((weak, buf)) = &*g
        && weak.upgrade().is_some_and(|s| Arc::ptr_eq(&s, src))
    {
        return buf.clone();
    }
    // the previous photo's copy goes (on a render thread it is retired with the render's other
    // buffers, so for a moment both exist)
    *g = None;
    SOURCE_UPLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let buf = Arc::new(upload());
    // a failed upload's buffer holds zeros: this render falls back, and no other may reuse it
    if crate::ctx::failed() {
        return buf;
    }
    *g = Some((Arc::downgrade(src), buf.clone()));
    buf
}

/// Free the shared big source (see [`shared_source`]).
pub(crate) fn release_shared_source() {
    *SHARED_SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Device bytes of the shared big source, 0 when there is none.
pub(crate) fn shared_source_bytes() -> usize {
    SHARED_SOURCE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |(_, b)| b.len * 4)
}

pub(crate) fn source_uploads() -> u64 {
    SOURCE_UPLOADS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The reference framing decision ([`Warp::covers`](lightcraft_pipeline::optics::Warp::covers)) for every
/// output pixel, one bit per pixel, rows padded to 32-bit words. Blocks of 32 × [`COVER_ROWS`] pixels whose
/// interval bounds place them clearly inside or outside the image are filled at once
/// ([`Warp::block_coverage`](lightcraft_pipeline::optics::Warp::block_coverage), the same formulas evaluated
/// with outward-rounded intervals); only blocks near the image edge evaluate each pixel. Same bits as
/// evaluating every pixel.
fn coverage_mask(wp: &lightcraft_pipeline::optics::Warp, o2t: &lightcraft_geom::Affine, w: usize, h: usize) -> Vec<u32> {
    let words = w.div_ceil(32);
    let mut coverage = vec![0u32; words * h];
    if words == 0 {
        return coverage;
    }
    lightcraft_raster::par_rows(&mut coverage, words * COVER_ROWS, |band, rows| {
        let y0 = band * COVER_ROWS;
        let y1 = y0 + rows.len() / words;
        for word in 0..words {
            let (x0, x1) = (word * 32, (word * 32 + 32).min(w));
            let full = if x1 - x0 == 32 { u32::MAX } else { (1u32 << (x1 - x0)) - 1 };
            let block = wp.block_coverage(o2t, x0, x1, y0, y1);
            for (y, row) in (y0..y1).zip(rows.chunks_exact_mut(words)) {
                let Some(bits) = row.get_mut(word) else { continue };
                *bits = match block {
                    Some(true) => full,
                    Some(false) => 0,
                    None => (x0..x1).filter(|&x| wp.covers(o2t, x, y)).fold(0, |b, x| b | 1 << (x - x0)),
                };
            }
        }
    });
    coverage
}

/// Resample the source into the output frame (`Frame::sample`). May return the source buffer
/// itself when the frame is the identity.
fn sample(cx: &mut Cx<'_>, src: &Arc<Rgb32f>, src_buf: Arc<Buf>, plan: &Plan<'_>) -> Arc<Buf> {
    let (w, h) = (plan.w, plan.h);
    let fr = &plan.frame;
    let sp = fr.sample_plan(src.width, src.height, w, h);
    let oriented = if fr.orient == Orientation::Normal {
        src_buf
    } else {
        let out = cx.gpu.buffer(sp.ow * sp.oh * 3);
        let mut p = vec![src.width as u32, src.height as u32, sp.ow as u32, sp.oh as u32];
        p.extend(orient_map(fr.orient, src.width, src.height).map(|v| v as u32));
        cx.grid("orient", &p, [Some(&src_buf), Some(&out), None], (sp.ow, sp.oh));
        Arc::new(out)
    };
    let (base, (bw, bh)) = match sp.prefilter {
        Some(d) => (Arc::new(resize(cx, &oriented, (sp.ow, sp.oh), d, 3, fr.downscale)), d),
        None => (oriented, (sp.ow, sp.oh)),
    };
    let mut affine = |xf: &lightcraft_geom::Affine| {
        let out = if cx.partial_crop { cx.zeroed(w * h * 3) } else { cx.gpu.buffer(w * h * 3) };
        let mut p = vec![bw as u32, bh as u32, w as u32, h as u32];
        p.extend(affine_bits(xf));
        cx.grid("sample_affine", &p, [Some(&base), Some(&out), None], (w, h));
        Arc::new(out)
    };
    match (&sp.mode, fr.warp.as_ref()) {
        (SampleMode::Copy, _) => base,
        (SampleMode::Affine(xf), _) => affine(xf),
        // `sample_plan` plans a warp only when there is one; without it the same mapping is affine
        (SampleMode::Warp(o2t), None) => affine(&(lightcraft_geom::Affine::scale(sp.sx, sp.sy) * *o2t)),
        (SampleMode::Warp(o2t), Some(wp)) => {
            let out = cx.gpu.buffer(w * h * 3);
            let p = warp_params(wp, (bw, bh), (w, h), o2t, sp.sx, sp.sy);
            // f32 rounding can cross a source edge. Keep the reference f64
            // framing decision in a bit mask; color sampling stays on the GPU.
            let coverage = cx.gpu.upload(&coverage_mask(wp, o2t, w, h));
            cx.grid("sample_warp", &p, [Some(&base), Some(&out), Some(&coverage)], (w, h));
            Arc::new(out)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The render

/// CPU copies made along the way (for stages that still run on the CPU).
#[derive(Default)]
struct Host {
    sampled: Option<Rgb32f>,
    lin: Option<Arc<Rgb32f>>,
    log_l: Option<Arc<Plane>>,
}

impl Host {
    async fn lin(&mut self, cx: &mut Cx<'_>, lin: &Buf, w: usize, h: usize) -> Arc<Rgb32f> {
        if let Some(img) = &self.lin {
            return img.clone();
        }
        let img = Arc::new(cx.read_rgb(lin, w, h).await);
        self.lin.insert(img).clone()
    }

    async fn log_l(&mut self, cx: &mut Cx<'_>, log_l: &Buf, w: usize, h: usize) -> Arc<Plane> {
        if let Some(l) = &self.log_l {
            return l.clone();
        }
        let l = Arc::new(cx.read_plane(log_l, w, h).await);
        self.log_l.insert(l).clone()
    }

    async fn mask_guide(&mut self, cx: &mut Cx<'_>, lin: &Buf, log_l: &Buf, w: usize, h: usize) -> (Arc<Rgb32f>, Arc<Plane>) {
        (self.lin(cx, lin, w, h).await, self.log_l(cx, log_l, w, h).await)
    }
}

pub(crate) fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIGHTCRAFT_PROFILE").is_some())
}

/// A finished render on the window's device, ready to draw: an `Rgba8Unorm` texture (the 8-bit
/// output, encoded for the window's display) that never went through host memory.
#[derive(Clone, Debug)]
pub struct DisplayFrame {
    pub texture: wgpu::Texture,
    pub width: usize,
    pub height: usize,
}

/// What a render produced: pixels in host memory, or (asked for with `display` and possible) a
/// texture on the window's device plus the histogram.
pub enum Output {
    Image(Rendered),
    Display { frame: DisplayFrame, histogram: Histogram },
}

/// Presentation transforms for a matrix/TRC display's quantized RGBA8 proxy.
pub struct DisplayCorrection<'a> {
    /// Must match the render request's display space.
    pub id: u64,
    /// Proxy linear RGB to linear sRGB, row-major with the offset in the fourth column.
    pub matrix: [[f32; 4]; 3],
    /// 256 byte-to-linear entries followed by 4096 encode entries spaced by fourth root.
    pub srgb_tables: &'a [f32],
    /// Proxy RGB byte to device RGB byte, separately per channel. Absent for sRGB curves.
    pub curves: Option<&'a [[u8; 256]; 3]>,
}

pub(crate) enum Presentation<'a> {
    Pixels,
    Unprofiled,
    Profiled(DisplayCorrection<'a>),
}

impl Presentation<'_> {
    /// A direct frame can have a profile correction or use the default encoding.
    fn for_texture(&self, gpu: &Gpu, plan: &Plan<'_>, req: &RenderRequest) -> Option<Option<&DisplayCorrection<'_>>> {
        let correction = match self {
            Self::Pixels => return None,
            Self::Unprofiled => None,
            Self::Profiled(d) => {
                if req.quality != lightcraft_pipeline::Quality::Draft
                    || req.display.is_none_or(|space| space.id != d.id)
                    || d.srgb_tables.len() != 256 + 4096
                    || (d.srgb_tables.len() * 4) as u64 > gpu.limit()
                {
                    return None;
                }
                Some(d)
            }
        };
        can_display(gpu, plan, req).then_some(correction)
    }
}

/// Whether a render of this plan can end in a texture instead of a readback: the device is the
/// window's, nothing is drawn over the image on the CPU (overlays) or cut from it (a window that
/// spots grew), and the texture fits the device.
fn can_display(gpu: &Gpu, plan: &Plan<'_>, req: &RenderRequest) -> bool {
    let max = gpu.device.limits().max_texture_dimension_2d as usize;
    gpu.window && req.overlay == lightcraft_pipeline::Overlay::None && plan.keep.is_none() && plan.w <= max && plan.h <= max && plan.w * plan.h > 0
}

/// Render on `gpu`, reusing `stages` (if given); with `display`, into a texture when
/// [`can_display`]. `None` (or a result the caller discards) when the render failed: the reason is
/// recorded with [`crate::ctx::fail`]. `None` with `declined` set: a render only the CPU does (more
/// mask Point Color samples than the kernel's table holds), given up before any device work.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn render(
    gpu: &Gpu,
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&GpuStages>,
    fault: Option<crate::Fault>,
    display: Presentation<'_>,
    declined: &mut bool,
) -> Option<Output> {
    let _in_flight = InFlight::new(&RENDERS);
    let mut t = profiling().then(std::time::Instant::now);
    // Each stage is submitted on its own; under `LIGHTCRAFT_PROFILE` also waited for, so the
    // timings are real.
    let lap = |what: &str, t: &mut Option<std::time::Instant>, cx: &mut Cx<'_>| match t {
        Some(t) => {
            cx.sync();
            let (peak, now) = crate::ctx::take_peak();
            eprintln!("  gpu {what}: {:.1} ms (device buffers: peak {} MB, now {} MB)", t.elapsed().as_secs_f64() * 1e3, peak >> 20, now >> 20);
            *t = std::time::Instant::now();
        }
        None => cx.flush(),
    };
    // A complete dispatch cannot detect missing source rows: out-of-bounds
    // storage reads can return zeros. Validate the raster before planning,
    // which can itself sample the image on the CPU.
    if src.width == 0 || src.height == 0 || src.width.checked_mul(src.height) != Some(src.data.len()) {
        fail(FailKind::Limit, format!("invalid {}×{} source with {} pixels", src.width, src.height, src.data.len()));
        return None;
    }
    let plan = lightcraft_pipeline::plan_shared(src, info, s, req);
    let (w, h) = (plan.w, plan.h);
    // only the masks this output evaluates go into the kernel's Point Color table
    if !crate::mask_points_fit(&plan.settings, lightcraft_pipeline::masks::evaluated(&plan.settings.masks, &plan.frame, w, h)) {
        *declined = true;
        return None;
    }
    let Some(n) = w.checked_mul(h).filter(|n| n.checked_mul(12).is_some()) else {
        fail(FailKind::Limit, format!("{w}×{h} output is too large"));
        return None;
    };
    let _limit = match fault {
        Some(crate::Fault::Limit(bytes)) => Some(crate::ctx::LimitOverride::new(bytes)),
        _ => None,
    };
    if let Some(map) = &plan.haze
        && !gpu.fits(2 * map.a.data.len())
    {
        fail(FailKind::Limit, format!("the Dehaze proxy exceeds the device's {} MiB storage-buffer limit", gpu.limit() >> 20));
        return None;
    }
    // The largest image binding is either RGB or all visible mask alphas
    // followed by the three optional chromaticity channels.
    let count = lightcraft_pipeline::masks::evaluated(&plan.settings.masks, &plan.frame, w, h).count();
    let chroma =
        count != 0 && local::plane_sigmas(&plan.settings, plan.px_per_long, plan.native_long as f64, req.quality, plan.lr_tone).chroma.is_some();
    let stride = (count + if chroma { 3 } else { 0 }).max(3);
    if n as u64 > gpu.limit() / 4 / stride as u64 {
        let rows = (gpu.limit() / 4 / stride as u64 / w.max(1) as u64) as usize;
        // A view with a stage cache (interactive renders) is not banded: banding redoes the whole CPU preparation
        // on every frame, where the CPU fallback reuses the view's cached stages. Exports have no stage cache.
        if stages.is_some() || rows == 0 || req.overlay != lightcraft_pipeline::Overlay::None || lightcraft_pipeline::check_output_size(w, h).is_err()
        {
            fail(FailKind::Limit, format!("{w}×{h} render exceeds the device's {} MiB storage-buffer limit", gpu.limit() >> 20));
            return None;
        }
        return banded(gpu, src, info, &plan, req, rows.min((BAND_PIXELS / w).max(1)), fault).await.map(Output::Image);
    }
    let s = &*plan.settings;
    let cached = stages.and_then(|c| c.get(src, plan.geo));
    let mut host = Host::default();
    let mut cx = Cx::new(gpu);
    cx.partial_crop = fault == Some(crate::Fault::PartialCrop);
    lap("plan", &mut t, &mut cx);

    // 1. geometry (on the CPU when the source exceeds the device's buffer limit)
    let sampled = match &cached {
        Some(e) => e.sampled.clone(),
        None => sample_source(&mut cx, src, &plan, stages, &mut host),
    };
    lap("sample", &mut t, &mut cx);

    // 2. white balance, defringe, spots, noise reduction, lens blur, Glow
    let mut colour_noise = cached.as_ref().and_then(|e| e.colour_noise).filter(|(k, _)| *k == plan.noise_key);
    let mut black_noise = cached.as_ref().and_then(|e| e.black_noise).filter(|(k, _)| *k == plan.black_key);
    let lin = match cached.as_ref().and_then(|e| e.lin.clone()).filter(|(k, _)| *k == plan.lin_key) {
        Some((_, b)) => b,
        None => {
            if colour_noise.is_none() {
                colour_noise = lightcraft_pipeline::colour_noise(src, info, &plan).map(|n| (plan.noise_key, n));
            }
            let (_, black) = *black_noise.get_or_insert_with(|| (plan.black_key, lightcraft_pipeline::black_noise(src, info, &plan)));
            let img = linear(&mut cx, &sampled, info, &plan, &mut host, colour_noise.as_ref().map(|c| &c.1), black).await;
            Arc::new(linear_effects(&mut cx, img, src, info, &plan).await)
        }
    };
    lap("wb/nr", &mut t, &mut cx);

    // 3. spatial planes
    let mut mask_stages = stages.map(|_| cached.as_ref().map(|e| e.masks.clone()).unwrap_or_default());
    let mut planes = match cached.map(|e| e.planes) {
        Some(p) if p.key == plan.lin_key => p,
        _ => Planes { key: plan.lin_key, ..Default::default() },
    };
    let mut prep = prepare(&mut cx, &lin, &plan, req, &mut planes).await;
    // a window dehazes with the whole frame's airlight
    if let Some(a) = plan.fixed_air {
        prep.air = a;
    }
    lap("planes", &mut t, &mut cx);

    // 4. masks
    let (masks, terms) = masks(&mut cx, &lin, &prep, &plan, &mut host, mask_stages.as_mut()).await;
    lap("masks", &mut t, &mut cx);
    // A concurrent view must not reuse these stages before finish verifies their workgroup count.
    let verified = |output| {
        if let Some((cache, mask_stages)) = stages.zip(mask_stages)
            && !crate::ctx::failed()
        {
            cache.put(Entry {
                src: Arc::downgrade(src),
                geo: plan.geo,
                sampled,
                lin: Some((plan.lin_key, lin.clone())),
                colour_noise,
                black_noise,
                planes,
                masks: mask_stages,
            });
        }
        output
    };

    // 5. per-pixel stage
    let present = Present {
        clarity: prep.clarity.is_some(),
        texture: prep.texture.is_some(),
        sharpen: prep.sharpen.is_some(),
        own: prep.own.is_some(),
        dark: prep.dark.is_some(),
        chroma: masks.is_some() && prep.chroma.is_some(),
    };
    let mut finish = Finish::new(&mut cx, &plan, info, req, prep.air, &terms, &present)?;
    let haze = plan.haze.as_ref().map(|map| {
        let upload = || upload_haze(gpu, map);
        stages.map_or_else(|| Arc::new(upload()), |cache| cache.haze(map, upload))
    });
    // the finish kernel's `tex` binding: the texture plane, then the sharpening plane, then V57's Texture (one
    // binding for all keeps the kernel within the storage-buffer count every supported device has)
    let tex_buf = detail_planes(&mut cx, &prep, n);

    let inputs = FinishInputs {
        lin: &lin,
        log_l: &prep.log_l,
        base: &prep.base,
        clarity: prep.clarity.as_deref(),
        tex: tex_buf.as_deref(),
        dark: haze.as_deref().or(prep.dark.as_deref()),
        masks: masks.as_ref(),
    };
    let out = finish.dispatch(&mut cx, &inputs, 0..h, fault)?;
    if finish.deep {
        let samples = read_deep(&mut cx, &out, n, req.depth).await?;
        let rendered = deep_output(samples, &plan, req);
        lap("finish + readback (deep)", &mut t, &mut cx);
        return rendered.map(Output::Image).map(verified);
    }
    if let Some(correction) = display.for_texture(gpu, &plan, req) {
        return to_texture(&mut cx, &out, w, h, correction).await.map(|(frame, histogram)| Output::Display { frame, histogram }).map(verified);
    }
    // the alpha a mask overlay shows: copied out before the readback below submits
    let overlay_mask = req.overlay.mask(s).map(|m| {
        let list = lightcraft_pipeline::masks::evaluated(&s.masks, &plan.frame, w, h);
        match (list.map(|m| m.id).position(|id| id == m.id), masks.as_ref()) {
            (Some(mi), Some(all)) => Ok(cx.slice(all, mi * n, n)),
            _ => Err(m),
        }
    });
    // every visible mask's alpha, for `Overlay::AllMasks` (one tint over all masks at once).
    // The masks buffer holds each visible mask's alpha back-to-back in the same `list` order the
    // single-mask overlay uses, so read the whole buffer back in ONE GPU->CPU transfer and split it
    // on the CPU, instead of one synchronous readback per mask (which stalls the pipeline N times).
    let all_overlay_alphas = all_mask_alphas(&mut cx, masks.as_ref(), &plan, req).await;
    let image = Rgba8 { width: w, height: h, data: read_pixels(&mut cx, &out, n, None).await? };
    lap("finish + readback", &mut t, &mut cx);
    let region = plan.keep.map_or((0, 0, w, h), |k| (k.x, k.y, k.w, k.h));
    let histogram = histogram(&mut cx, &out, w, region).await;
    lap("histogram", &mut t, &mut cx);
    nonblank(&histogram, n)?;
    let mut image = image;
    let overlay_mask = match overlay_mask {
        Some(mask) => Some(overlay_alpha(&mut cx, &lin, &prep, &plan, &mut host, mask).await),
        // a sharpening view: the detail planes this render sharpened with
        None if req.overlay.reads_detail() => sharpen_view(&mut cx, &prep, &plan, &mut host, req).await,
        None => None,
    };
    lightcraft_pipeline::visualize::apply(&mut image, req.overlay, &plan, overlay_mask.as_ref(), all_overlay_alphas.as_deref());
    // spots grew the window the render worked on: cut it back to the request
    if let Some(k) = plan.keep {
        image = image.crop(k.x, k.y, k.w, k.h);
    }
    Some(verified(Output::Image(Rendered { image, histogram, deep: None, alpha: None })))
}

/// The geometry stage of a view with nothing cached: on the GPU, or on the CPU when the source
/// exceeds the device's buffer limit.
fn sample_source(cx: &mut Cx<'_>, src: &Arc<Rgb32f>, plan: &Plan<'_>, stages: Option<&GpuStages>, host: &mut Host) -> Arc<Buf> {
    let gpu = cx.gpu;
    // (a WarpRectilinear2 chain also goes to the CPU: its degree-14 polynomial needs f64)
    if gpu.fits(src.data.len() * 3) && !plan.frame.warp.as_ref().is_some_and(|w| w.needs_f64()) {
        let upload = || gpu.upload(rgb_words(src));
        // (a source too big for a view's stages to keep is the one shared copy: a window is
        // cut from the photo's own pixels, and what its stages keep is its own sampled pixels)
        let src_buf = match stages {
            Some(c) if src.data.len() * 12 <= RETAIN_SOURCE_BYTES => c.source(src, upload),
            Some(_) => shared_source(src, upload),
            None => Arc::new(upload()),
        };
        return sample(cx, src, src_buf, plan);
    }
    let img = plan.frame.sample(src, plan.w, plan.h);
    let b = Arc::new(gpu.upload(rgb_words(&img)));
    host.sampled = Some(img);
    b
}

/// The texture plane, then the sharpening plane, then V57's Texture (`n` pixels each), or the one there is.
fn detail_planes(cx: &mut Cx<'_>, prep: &Prep, n: usize) -> Option<Arc<Buf>> {
    let detail: Vec<&Arc<Buf>> = [&prep.texture, &prep.sharpen, &prep.own].into_iter().flatten().collect();
    match detail.as_slice() {
        [] => None,
        [one] => Some(Arc::clone(one)),
        planes => {
            let all = cx.gpu.buffer(planes.len() * n);
            for (k, plane) in planes.iter().enumerate() {
                cx.copy_into(plane, &all, k * n);
            }
            Some(Arc::new(all))
        }
    }
}

async fn read_deep(cx: &mut Cx<'_>, out: &Buf, n: usize, depth: OutputDepth) -> Option<DeepSamples> {
    if depth == OutputDepth::U16 {
        return read_u16_samples(cx, out, n, None).await.map(DeepSamples::U16);
    }
    let words = read_sample_words(cx, out, n, None).await?;
    Some(DeepSamples::F32(words.map(f32::from_bits).collect()))
}

// The output was cleared. A missing marker means a driver silently dropped
// work (#78). Reject the whole render as soon as one band fails.
async fn read_pixels(cx: &mut Cx<'_>, out: &Buf, n: usize, band: Option<Band>) -> Option<Vec<[u8; 4]>> {
    let pixels = cx.read(out, n).await;
    written(unwritten(&pixels), n, band)?;
    Some(pixels)
}

async fn read_sample_words(cx: &mut Cx<'_>, out: &Buf, n: usize, band: Option<Band>) -> Option<impl Iterator<Item = u32> + use<>> {
    let words = cx.read::<u32>(out, n * 3).await;
    let missing = words.as_chunks::<3>().0.iter().filter(|p| p.iter().any(|v| v & DEEP_WRITTEN == 0)).count();
    written(missing, n, band)?;
    Some(words.into_iter().map(|v| v & !DEEP_WRITTEN))
}

async fn read_u16_samples(cx: &mut Cx<'_>, marked: &Buf, n: usize, band: Option<Band>) -> Option<Vec<u16>> {
    let n_groups = n.div_ceil(U16_PACK_PIXELS);
    let sample_words = (3 * n).div_ceil(2);
    // Payload plus the completion tail fits wherever the three marked words per pixel fit.
    let packed = cx.zeroed(sample_words + n_groups);
    let groups_per_dispatch = (BAND_PIXELS / U16_PACK_PIXELS).min(cx.gpu.device.limits().max_compute_workgroups_per_dimension as usize);
    for first in (0..n_groups).step_by(groups_per_dispatch) {
        let groups = (n_groups - first).min(groups_per_dispatch);
        cx.run("pack_u16", &[n as u32, first as u32], &[Some(marked), Some(&packed)], [groups as u32, 1, 1]);
    }
    read_packed_u16(cx, &packed, n, band).await
}

async fn read_packed_u16(cx: &mut Cx<'_>, packed: &Buf, n: usize, band: Option<Band>) -> Option<Vec<u16>> {
    if crate::ctx::failed() {
        return None;
    }
    let sample_words = (3 * n).div_ceil(2);
    let mut samples = cx.read::<u16>(packed, sample_words + n.div_ceil(U16_PACK_PIXELS)).await;
    if crate::ctx::failed() {
        return None;
    }
    #[cfg(target_endian = "big")]
    // The GPU's words are little-endian and the low half comes first, so each element has only
    // its bytes reversed on this host; its place, and the tail's low and high halves, are right.
    for sample in &mut samples {
        *sample = sample.swap_bytes();
    }
    // Each tail word counts complete RGB pixels, so a cleared word also detects a skipped
    // packing workgroup. Read the payload directly into its final U16 allocation.
    let missing = samples[2 * sample_words..]
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .map(|(group, &[low, high])| {
            let pixels = (n - group * U16_PACK_PIXELS).min(U16_PACK_PIXELS);
            let valid = usize::from(low) | (usize::from(high) << 16);
            pixels.checked_sub(valid).unwrap_or(pixels)
        })
        .sum();
    written(missing, n, band)?;
    samples.truncate(3 * n);
    Some(samples)
}

/// The rows of a `width`×`height` frame that one banded readback covers.
#[derive(Clone, Copy)]
struct Band {
    y: usize,
    rows: usize,
    width: usize,
    height: usize,
}

fn written(unwritten: usize, n: usize, band: Option<Band>) -> Option<()> {
    if crate::ctx::failed() {
        return None;
    }
    if unwritten > 0 {
        let what = match band.filter(|b| b.rows < b.height) {
            Some(b) => format!("{unwritten} of {n} pixels unwritten in rows {}..{} of the {}×{} image", b.y, b.y + b.rows, b.width, b.height),
            None => format!("{unwritten} of {n} pixels unwritten"),
        };
        fail(FailKind::Incomplete, format!("the GPU returned an incomplete image ({what})"));
        return None;
    }
    Some(())
}

fn nonblank(histogram: &Histogram, n: usize) -> Option<()> {
    let blank = [&histogram.r, &histogram.g, &histogram.b].iter().all(|c| c.first() == Some(&histogram.total));
    check_blank(blank, n)
}

fn check_blank(blank: bool, n: usize) -> Option<()> {
    // An entirely black result (upstream work that did not run would give that too): redo it on
    // the CPU, which costs time only for the rare photo that really is black.
    if n >= 4096 && blank {
        fail(FailKind::Blank, "the GPU result is entirely black; rendering it on the CPU to be sure".into());
        return None;
    }
    Some(())
}

// The photo-wide coordinate system, curves and grain tables stay fixed across
// storage bands. Only buffer-local strides and the first frame row change.
struct Finish {
    texture: bool,
    /// How many planes come before V57's Texture in `tex`, when it has one.
    own: Option<u32>,
    params: Vec<u32>,
    aux: Buf,
    deep: bool,
    width: usize,
}

struct FinishInputs<'a> {
    lin: &'a Buf,
    log_l: &'a Buf,
    base: &'a Buf,
    clarity: Option<&'a Buf>,
    tex: Option<&'a Buf>,
    /// Legacy dark plane or the V30 whole-frame haze map's interleaved coefficients.
    dark: Option<&'a Buf>,
    masks: Option<&'a Buf>,
}

impl Finish {
    fn new(
        cx: &mut Cx<'_>,
        plan: &Plan<'_>,
        info: &SourceInfo,
        req: &RenderRequest,
        air: f32,
        terms: &[[f32; MASK_TERMS]],
        present: &Present,
    ) -> Option<Self> {
        let mut fp = FinishParams::new(FinishParamsInput {
            settings: &plan.settings,
            frame: &plan.frame,
            info,
            image_size: (plan.w, plan.h),
            px_per_long: plan.px_per_long,
            air_pre: air,
            hs_range: plan.hs_range,
            space: req.space,
            draft: req.quality == lightcraft_pipeline::Quality::Draft,
            profile_look_applied: plan.profile_look_applied,
        });
        // soft proofing as the CPU's `finish` sets it up (an output-device table never gets here: see `render`)
        fp.proof = req.proof.map(|pr| pr.params(req.space));
        // `finish_deep` uses the requested output space regardless of the monitor profile.
        let deep = req.depth != OutputDepth::U8;
        if let Some(d) = req.display.as_ref().filter(|_| !deep) {
            fp.for_display(d, req.proof);
        }
        // each evaluated mask's own Point Color samples and local Curve, in the order of `terms`
        let evaluated = || lightcraft_pipeline::masks::evaluated(&plan.settings.masks, &plan.frame, plan.w, plan.h);
        let mask_points: Vec<&[lightcraft_pipeline::colorops::PointK]> =
            evaluated().map(|m| fp.mask_points.iter().find(|(id, _)| *id == m.id).map_or(&[][..], |(_, k)| k.as_slice())).collect();
        let curves: Vec<_> = evaluated().map(|m| local_curve_luts(&m.curve)).collect();
        let masks = MaskTables { terms, points: &mask_points, curves: &curves };
        let (p, aux) = finish_block(&fp, &masks, present, req.depth, cx.grid_groups, plan.haze.as_deref());
        if crate::ctx::failed() {
            return None; // a malformed parameter block failed the render: the CPU fallback redoes it
        }
        let aux = cx.finish_aux(&aux, fp.grain.as_ref());

        if crate::ctx::failed() {
            return None;
        }
        let own = present.own.then(|| present.own_offset(1));
        Some(Self { texture: present.texture, own, params: p, aux, deep, width: plan.w })
    }

    fn dispatch(&mut self, cx: &mut Cx<'_>, inputs: &FinishInputs<'_>, band: std::ops::Range<usize>, fault: Option<crate::Fault>) -> Option<Buf> {
        let (w, h, deep, gpu) = (self.width, band.len(), self.deep, cx.gpu);
        let n = w * h;
        // cleared, so that work which never ran cannot pass for an image (see the check below)
        let out = cx.zeroed(if deep { 3 * n } else { n });
        if fault == Some(crate::Fault::Validation) {
            // Bypass the dispatch preflight to exercise the device error scope.
            let enc = cx.enc.get_or_insert_with(|| gpu.encoder());
            let groups = [gpu.device.limits().max_compute_workgroups_per_dimension + 1, 1, 1];
            gpu.run(enc, "box_h", &[0; 5], &[Some(&self.aux), Some(&out)], groups, None);
        }
        // in bands of rows: each dispatch (and submission) stays short on a slow GPU
        let rows = (BAND_PIXELS / w.max(1) / 16 * 16).max(16); // whole workgroups: bands never overlap
        let y0_at = crate::params::index("Y0").unwrap_or(0);
        let p = &mut self.params;
        p[crate::params::index("H")?] = h as u32;
        p[crate::params::index("BAND_Y")?] = band.start as u32;
        if self.texture {
            p[crate::params::index("SHP_OFF")?] = n as u32;
        }
        if let Some(before) = self.own {
            p[crate::params::index("OWN_OFF")?] = before * n as u32;
        }
        for y0 in (0..h).step_by(rows).filter(|_| fault != Some(crate::Fault::DropWork)) {
            p[y0_at] = y0 as u32;
            cx.run(
                "main",
                p,
                &[
                    Some(inputs.lin),
                    Some(inputs.log_l),
                    Some(inputs.base),
                    inputs.clarity,
                    inputs.tex,
                    inputs.dark,
                    inputs.masks,
                    Some(&self.aux),
                    Some(&out),
                ],
                groups2(w, rows.min(h - y0), [16, 16]),
            );
        }

        Some(out)
    }
}

fn upload_haze(gpu: &Gpu, map: &HazeMap) -> Buf {
    let coeffs: Vec<[f32; 2]> = map.a.data.iter().zip(&map.b.data).map(|(&a, &b)| [a, b]).collect();
    gpu.upload(&coeffs)
}

/// One band's staged uploads, recorded into a command encoder of their own so
/// a failed upload drops the encoder and its staging buffers together instead
/// of leaving queued `write_buffer_with` copies behind (#5988).
struct BandUploads<'a> {
    gpu: &'a Gpu,
    // Declared before `staging` so an unsubmitted encoder drops before its sources.
    enc: Option<wgpu::CommandEncoder>,
    staging: Vec<wgpu::Buffer>,
}

impl<'a> BandUploads<'a> {
    fn new(gpu: &'a Gpu) -> Self {
        Self { gpu, enc: Some(gpu.encoder()), staging: Vec::new() }
    }

    /// Stage `data` and record a copy into `dst` at `offset` (in f32 words).
    /// Each readback completes before these bindings are refilled.
    async fn write(&mut self, dst: &Buf, offset: usize, data: &[f32]) -> Option<()> {
        let bytes = bytemuck::cast_slice(data);
        let size = wgpu::BufferSize::new(bytes.len() as u64)?;
        #[cfg(test)]
        if BAND_UPLOAD_FAIL_AT.get() == Some(self.staging.len()) {
            fail(FailKind::OutOfMemory, "out of device memory staging an export band".into());
            return None;
        }
        let oom = self.gpu.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let stage = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("export band staging"),
            size: size.get(),
            // MAP_WRITE avoids wgpu-core creating a hidden staging buffer and queuing its
            // initialization copy in `queue.pending_writes` when `unmap()` runs.
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        if oom.pop().await.is_some() {
            fail(FailKind::OutOfMemory, "out of device memory staging an export band".into());
            return None;
        }
        let Ok(mut view) = stage.get_mapped_range_mut(..) else {
            fail(FailKind::OutOfMemory, "out of device memory staging an export band".into());
            return None;
        };
        view.copy_from_slice(bytes);
        drop(view);
        stage.unmap();
        if let Some(enc) = self.enc.as_mut() {
            enc.copy_buffer_to_buffer(&stage, 0, dst.raw(), offset as u64 * 4, size.get());
        }
        #[cfg(test)]
        let usage = stage.usage();
        self.staging.push(stage);
        #[cfg(test)]
        {
            BAND_STAGING_LIVE.set(BAND_STAGING_LIVE.get() + 1);
            BAND_STAGING_USAGE.set(Some(usage));
        }
        Some(())
    }

    /// Submit the recorded copies before the band's finish dispatch runs.
    fn submit(mut self) {
        if let Some(enc) = self.enc.take() {
            self.gpu.submit([enc.finish()]);
        }
        #[cfg(test)]
        {
            BAND_STAGING_LIVE.set(BAND_STAGING_LIVE.get().saturating_sub(self.staging.len()));
            self.staging.clear();
        }
    }
}

#[cfg(test)]
impl Drop for BandUploads<'_> {
    fn drop(&mut self) {
        if !self.staging.is_empty() {
            BAND_STAGING_LIVE.set(BAND_STAGING_LIVE.get().saturating_sub(self.staging.len()));
            if self.enc.is_some() {
                BAND_STAGING_DROPPED.set(BAND_STAGING_DROPPED.get() + self.staging.len());
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static BAND_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BAND_STAGING_LIVE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BAND_STAGING_DROPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BAND_STAGING_USAGE: std::cell::Cell<Option<wgpu::BufferUsages>> = const { std::cell::Cell::new(None) };
    static BAND_UPLOAD_FAIL_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Keep filters, global statistics and mask evaluation on the whole photo.
/// Only the pointwise finish is independent of neighbouring rows. Read each
/// band before allocating the next so device storage stays bounded.
async fn banded(
    gpu: &Gpu,
    src: &Rgb32f,
    info: &SourceInfo,
    plan: &Plan<'_>,
    req: &RenderRequest,
    rows: usize,
    fault: Option<crate::Fault>,
) -> Option<Rendered> {
    let mut cx = Cx::new(gpu);
    let (w, h) = (plan.w, plan.h);
    // The mask terms and optional planes are known before evaluating any
    // pixels. Bind the actual tables once so a device limit rejects this
    // path before the CPU has run noise reduction and the other filters.
    let terms: Vec<_> = lightcraft_pipeline::masks::evaluated(&plan.settings.masks, &plan.frame, w, h).map(|m| mask_terms(&m.adjust)).collect();
    let planes = local::plane_sigmas(&plan.settings, plan.px_per_long, plan.native_long as f64, req.quality, plan.lr_tone);
    let present = Present {
        clarity: planes.clarity.is_some(),
        texture: planes.texture.is_some(),
        sharpen: planes.sharpen.is_some(),
        own: planes.own.is_some(),
        dark: planes.dark.is_some(),
        chroma: !terms.is_empty() && planes.chroma.is_some(),
    };
    let mut finish = Finish::new(&mut cx, plan, info, req, 0., &terms, &present)?;
    let haze = plan.haze.as_deref().map(|map| upload_haze(gpu, map));
    if crate::ctx::failed() {
        return None;
    }
    #[cfg(test)]
    BAND_PREPARATIONS.set(BAND_PREPARATIONS.get() + 1);
    let p = lightcraft_pipeline::prepare_for_finish(src, info, plan, req);
    // Only airlight depends on the prepared photo. Use the gain resolved
    // by FinishParams, including any changes from the selected profile.
    let gain = f32::from_bits(finish.params[crate::params::index("GAIN")?]);
    finish.params[crate::params::index("AIR_PRE")?] = p.air.to_bits();
    finish.params[crate::params::index("AIR")?] = (p.air * gain).to_bits();
    // Allocate once. Dropping fresh uploads after each readback would fill
    // the device pool with buffers the next upload never uses.
    let cap = rows * w;
    let lin = gpu.buffer(3 * cap);
    let log_l = gpu.buffer(cap);
    let base = (!Arc::ptr_eq(&p.log_l, &p.base)).then(|| gpu.buffer(cap));
    let clarity = present.clarity.then(|| gpu.buffer(cap));
    let dark = present.dark.then(|| gpu.buffer(cap));
    let detail = usize::from(present.texture) + usize::from(present.sharpen) + usize::from(present.own);
    let tex = (detail > 0).then(|| gpu.buffer(cap * detail));
    let masks = (!terms.is_empty()).then(|| gpu.buffer(cap * (terms.len() + if present.chroma { 3 } else { 0 })));
    let inputs = FinishInputs {
        lin: &lin,
        log_l: &log_l,
        base: base.as_ref().unwrap_or(&log_l),
        clarity: clarity.as_ref(),
        tex: tex.as_ref(),
        dark: haze.as_ref().or(dark.as_ref()),
        masks: masks.as_ref(),
    };
    let mut samples = match req.depth {
        OutputDepth::U8 => None,
        OutputDepth::U16 => Some(DeepSamples::U16(Vec::with_capacity(3 * w * h))),
        OutputDepth::F32Linear | OutputDepth::F32Hdr => Some(DeepSamples::F32(Vec::with_capacity(3 * w * h))),
    };
    let mut pixels = Vec::with_capacity(if samples.is_none() { w * h } else { 0 });
    for y in (0..h).step_by(rows) {
        let height = rows.min(h - y);
        let range = y * w..(y + height) * w;
        let n = range.len();
        let mut planes: Vec<(&Buf, usize, &[f32])> =
            vec![(&lin, 0, bytemuck::cast_slice(&p.img.data[range.clone()])), (&log_l, 0, &p.log_l.data[range.clone()])];
        planes.extend(base.as_ref().map(|b| (b, 0, &p.base.data[range.clone()])));
        planes.extend(clarity.as_ref().zip(p.clarity_blur.as_ref()).map(|(b, plane)| (b, 0, &plane.data[range.clone()])));
        planes.extend(dark.as_ref().zip(p.dark.as_ref()).map(|(b, plane)| (b, 0, &plane.data[range.clone()])));
        // The last band can be shorter. The shader uses its actual pixel
        // count as the stride of every packed plane.
        if let Some(b) = &tex {
            let detail = p.texture_blur.iter().chain(&p.sharpen_blur).chain(&p.texture_own);
            planes.extend(detail.enumerate().map(|(i, plane)| (b, i * n, &plane.data[range.clone()])));
        }
        if let Some(b) = &masks {
            planes.extend(p.masks.iter().enumerate().map(|(i, m)| (b, i * n, &m.alpha.data[range.clone()])));
            planes.extend(p.chroma_blur.iter().map(|c| (b, terms.len() * n, bytemuck::cast_slice(&c.data[range.clone()]))));
        }
        let mut uploads = BandUploads::new(gpu);
        for (b, offset, plane) in planes {
            uploads.write(b, offset, plane).await?;
        }
        uploads.submit();
        // Exercise the partial-result case on injected failures, after earlier bands succeeded.
        let last_fault = fault.filter(|_| y + height == h);
        let out = finish.dispatch(&mut cx, &inputs, y..y + height, last_fault)?;
        let band = Some(Band { y, rows: height, width: w, height: h });
        match &mut samples {
            Some(DeepSamples::U16(samples)) => samples.extend(read_u16_samples(&mut cx, &out, n, band).await?),
            Some(DeepSamples::F32(samples)) => samples.extend(read_sample_words(&mut cx, &out, n, band).await?.map(f32::from_bits)),
            None => pixels.extend(read_pixels(&mut cx, &out, n, band).await?),
        }
    }
    drop(p);
    if let Some(samples) = samples {
        return deep_output(samples, plan, req);
    }
    let image = Rgba8 { width: w, height: h, data: pixels };
    let image = match plan.keep {
        Some(k) => image.crop(k.x, k.y, k.w, k.h),
        None => image,
    };
    let histogram = Histogram::of_srgb8(&image);
    nonblank(&histogram, w * h)?;
    Some(Rendered { image, histogram, deep: None, alpha: None })
}

/// Assemble the validated samples in the requested output space.
fn deep_output(samples: DeepSamples, plan: &Plan<'_>, req: &RenderRequest) -> Option<Rendered> {
    let (w, h) = (plan.w, plan.h);
    let deep = DeepImage { width: w, height: h, space: req.space, samples };
    let deep = match plan.keep {
        Some(k) => deep.crop(k.x, k.y, k.w, k.h),
        None => deep,
    };
    let rendered = Rendered::from_deep(deep, req);
    // Keep the HDR safety check. For SDR exports, even a nonzero shadow can round to
    // black in the preview. Check the write markers at native depth instead.
    if req.depth == OutputDepth::F32Hdr {
        nonblank(&rendered.histogram, w * h)?;
    }
    Some(rendered)
}

/// The finished output `out` (`w × h` packed RGBA8) as a texture on the device, with its
/// histogram; the same checks as a readback (every pixel written, not entirely black), done on
/// the device: only the histogram and a pixel count come back.
async fn to_texture(cx: &mut Cx<'_>, out: &Buf, w: usize, h: usize, correction: Option<&DisplayCorrection<'_>>) -> Option<(DisplayFrame, Histogram)> {
    let n = w * h;
    let unwritten = cx.zeroed(1);
    cx.run("unwritten", &[n as u32], &[Some(out), None, Some(&unwritten)], groups1(n));
    // The full-resolution count and (with a profile) a proxy nonblack flag share the histogram readback.
    let read_words = HISTOGRAM_WORDS + 1 + usize::from(correction.is_some());
    let bins = cx.zeroed(read_words);
    count_histogram(cx, out, w, (0, 0, w, h), &bins, correction);
    cx.copy_into(&unwritten, &bins, HISTOGRAM_WORDS);
    let words: Vec<u32> = cx.read(&bins, read_words).await;
    let &left = words.get(HISTOGRAM_WORDS)?;
    written(left as usize, n, None)?;
    let histogram = decode_histogram(&words);
    if correction.is_some() {
        check_blank(*words.get(HISTOGRAM_WORDS + 1)? == 0, n)?;
    } else {
        nonblank(&histogram, n)?;
    }
    // texture copies take rows of a multiple of 256 bytes: pad them unless they already are
    let stride = w.next_multiple_of(64);
    let curves = correction.and_then(|d| d.curves);
    let padded = (stride != w || curves.is_some()).then(|| {
        let b = cx.gpu.buffer(stride * h);
        let p = [w as u32, h as u32, stride as u32];
        let groups = groups2(w, h, [16, 16]);
        if let Some(curves) = curves {
            let packed: [u32; 256] = std::array::from_fn(|i| u32::from_le_bytes([curves[0][i], curves[1][i], curves[2][i], 0]));
            let table = cx.gpu.upload(&packed);
            cx.run("correct_rows", &p, &[Some(out), Some(&b), Some(&table)], groups);
        } else {
            cx.run("pad_rows", &p, &[Some(out), Some(&b), None], groups);
        }
        b
    });
    let texture = cx.gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lightcraft view"),
        size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        // (COPY_SRC: a screenshot or a test can read it back)
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    cx.copy_to_texture(padded.as_ref().unwrap_or(out), stride, &texture, w, h);
    cx.flush();
    if crate::ctx::failed() {
        return None;
    }
    Some((DisplayFrame { texture, width: w, height: h }, histogram))
}

/// Pixels whose alpha is not 255 (cheap: no early exit, so it vectorizes).
fn unwritten(data: &[[u8; 4]]) -> usize {
    data.chunks(4096).filter(|c| c.iter().fold(255u8, |a, p| a & p[3]) != 255).map(|c| c.iter().filter(|p| p[3] != 255).count()).sum()
}

/// The white-balanced, retouched, denoised image, before any lens blur (`colour_noise`: see `denoise`; `black`: see
/// `lightcraft_pipeline::black_noise`).
async fn linear(
    cx: &mut Cx<'_>,
    sampled: &Buf,
    info: &SourceInfo,
    plan: &Plan<'_>,
    host: &mut Host,
    colour_noise: Option<&JointNoise>,
    black: Option<f32>,
) -> Buf {
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let s = &*plan.settings;
    let img = if lightcraft_pipeline::lin_needs_cpu_stage(info, s) {
        // the camera's local tone mapping (ProRAW gain table, off by default) or Convert Negative:
        // the whole scene-linear stage on the CPU
        let mut img = match host.sampled.take() {
            Some(i) => i,
            None => cx.read_rgb(sampled, w, h).await,
        };
        lightcraft_pipeline::lin_cpu(&mut img, info, plan, black);
        cx.gpu.upload(rgb_words(&img))
    } else {
        // `lin_cpu`'s order: white balance, defringe, spots, red eye
        let m = local::wb_matrix_for(info, s);
        let out = cx.gpu.buffer(n * 3);
        cx.white_balance(n, m, plan.signed_nr, sampled, &out);
        let out = defringe(cx, out, plan);
        let out = spots(cx, out, plan, black).await;
        if plan.eyes.is_empty() {
            out
        } else {
            let mut p = vec![w as u32, plan.eyes.len() as u32];
            p.extend(plan.eyes.iter().flat_map(|e| e.words()).map(f32::to_bits));
            let eyed = cx.gpu.buffer(n * 3);
            map(cx, "redeye_k", n, &p, [Some(&out), None, None], &eyed);
            eyed
        }
    };
    let img = denoise(cx, img, plan, colour_noise).await;
    if plan.signed_nr {
        let out = cx.gpu.buffer(n * 3);
        map(cx, "clamp_rgb_k", n, &[], [Some(&img), None, None], &out);
        out
    } else {
        img
    }
}

/// Apply Lens Blur, then run Glow on the CPU before computing the spatial planes.
async fn linear_effects(cx: &mut Cx<'_>, img: Buf, src: &Rgb32f, info: &SourceInfo, plan: &Plan<'_>) -> Buf {
    use lightcraft_pipeline::{glow, lens_blur, masks};
    let s = &plan.settings;
    let (w, h) = (plan.w, plan.h);
    let (img, host_blur) = if lens_blur::renders(s, masks::max_masks(&plan.frame, w, h)) {
        let subject = lens_blur::subject_estimate(src, s, plan.mattes.as_deref());
        match device_lens_blur(cx, img, plan, subject.as_ref()) {
            Ok(blurred) => (blurred, None),
            Err(original) => (original, Some(subject)),
        }
    } else {
        (img, None)
    };
    if host_blur.is_none() && !glow::active(s) {
        return img;
    }
    let mut host_img = cx.read_rgb(&img, w, h).await;
    if let Some(subject) = host_blur {
        lens_blur::apply_with(&mut host_img, s, &plan.frame, plan.px_per_long, plan.mattes.as_deref(), subject.as_ref());
    }
    lightcraft_pipeline::apply_glow(&mut host_img, src, info, plan);
    cx.gpu.upload(rgb_words(&host_img))
}

/// The linear image is private until it enters the cache. A single pass can overwrite it
/// after preflight. For a stack, preserve the original so a later image-dependent mask
/// can replay the whole stack on the CPU without applying earlier passes twice.
fn device_lens_blur(cx: &mut Cx<'_>, mut img: Buf, plan: &Plan<'_>, subject: Option<&SubjectEstimate>) -> Result<Buf, Buf> {
    if lightcraft_pipeline::lens_blur::needs_image(plan, subject) {
        return Err(img);
    }
    let mut original = None;
    let supported = lightcraft_pipeline::lens_blur::for_each_blur(plan, subject, |coc, radius, boost, origin| {
        if original.is_none() && lightcraft_pipeline::lens_blur::multiple_passes(plan) {
            original = Some(cx.copy(&img));
        }
        let retained = original.as_ref().map_or(0, |copy: &Buf| copy.len);
        lens_blur::blur(cx, &mut img, (plan.w, plan.h, retained), coc, radius, boost, origin)
    });
    if supported { Ok(img) } else { Err(original.unwrap_or(img)) }
}

/// Defringe (`optics::defringe`) of the white-balanced image.
fn defringe(cx: &mut Cx<'_>, img: Buf, plan: &Plan<'_>) -> Buf {
    use lightcraft_pipeline::optics;
    let Some(dp) = optics::defringe_params(&plan.settings, plan.px_per_long / optics::DEFRINGE_REF_LONG) else { return img };
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let lab = cx.gpu.buffer(n * 3);
    map(cx, "fringe_lab", n, &[], [Some(&img), None, None], &lab);
    // the lightness channel, then its min and max around each pixel
    let l = cx.gpu.buffer(n);
    map(cx, "subsample", n, &[3], [Some(&lab), None, None], &l);
    // (a radius past the image reads the same pixels as one at its size)
    let r = dp.radius.min(w.max(h)) as u32;
    let filtered = |cx: &mut Cx<'_>, max: u32| {
        let tmp = cx.gpu.buffer(n);
        cx.run("minmax", &[w as u32, h as u32, r, 0, max], &[Some(&l), Some(&tmp)], groups2(w, h, [16, 16]));
        let out = cx.gpu.buffer(n);
        cx.run("minmax", &[w as u32, h as u32, r, 1, max], &[Some(&tmp), Some(&out)], groups2(w, h, [16, 16]));
        out
    };
    let (lo, hi) = (filtered(cx, 0), filtered(cx, 1));
    // the kernel writes only the pixels it changes
    let out = cx.copy(&img);
    let p = [dp.purple.0, dp.purple.1, dp.green.0, dp.green.1, dp.purple_strength, dp.green_strength].map(f32::to_bits);
    map(cx, "fringe_apply", n, &p, [Some(&lab), Some(&lo), Some(&hi)], &out);
    out
}

/// Spot removal (`spots::apply`), spot by spot written to `img` in place: each spot reads its
/// source, target tone and automatic source from a copy of the image as it was before any spot,
/// and blends against the pixel as the earlier spots left it. Fill and spots using the pinned
/// method (V14 on) run on the CPU, reading their patches and writing back their boxes.
async fn spots(cx: &mut Cx<'_>, img: Buf, plan: &Plan<'_>, black: Option<f32>) -> Buf {
    use lightcraft_pipeline::spots;
    let (w, h) = (plan.w, plan.h);
    let method = spots::HealMethod::of(&plan.settings);
    // (as `lin_cpu`: a plan that keeps signed samples heals them signed)
    let black = black.filter(|_| plan.signed_nr);
    let layouts: Vec<_> =
        plan.settings.spots.iter().filter_map(|spot| spots::layout(spot, &plan.frame, w, h, plan.px_per_long)).filter(|l| l.opacity > 0.0).collect();
    if layouts.is_empty() {
        return img;
    }
    // A lone Fill reads and blends the same padded box, so one readback also holds its original.
    let single_fill = matches!(layouts.as_slice(), [spot] if spot.fill);
    let snapshot = (!single_fill).then(|| cx.copy(&img));
    let orig = snapshot.as_ref().unwrap_or(&img);
    for l in layouts {
        let Some(&first) = l.pts.first() else { continue };
        let offset = match l.offset {
            Some(o) => o,
            None => auto_source(cx, orig, w, h, first, l.r).await,
        };
        if method == spots::HealMethod::Pinned || l.fill {
            let bx = [l.bx, l.by, l.bx + l.bw, l.by + l.bh];
            let r = if l.fill { bx } else { spots::spot_reads(&l, offset, method, w, h) };
            let crop = cx.read_rect(orig, w, r).await;
            let patches = spots::read_patches(&crop, (r[0], r[1]), &l, offset, method);
            // only the spot's box changes: it is blended against the box as the earlier spots left it
            let mut cur = if single_fill { crop } else { cx.read_rect(&img, w, bx).await };
            spots::write_spot(&mut cur, (bx[0], bx[1]), l, patches, method, black);
            let up = cx.gpu.upload(rgb_words(&cur));
            cx.write_rect(&up, &img, w, bx);
            continue;
        }
        let pts = cx.gpu.upload(&l.pts.iter().flat_map(|p| [p.0, p.1]).collect::<Vec<f32>>());
        let nb = l.bw * l.bh;
        let (al, sp, df, wt) = (cx.gpu.buffer(nb), cx.gpu.buffer(3 * nb), cx.gpu.buffer(3 * nb), cx.gpu.buffer(nb));
        let mut p = vec![w as u32, h as u32, l.bx as u32, l.by as u32, l.bw as u32, l.bh as u32, l.pts.len() as u32];
        p.extend([l.r, l.inner, l.opacity, offset.0, offset.1].map(f32::to_bits));
        p.push(l.heal as u32);
        let groups = groups2(l.bw, l.bh, [16, 16]);
        cx.run("spot_prep", &p, &[Some(&img), Some(&pts), Some(&al), Some(&sp), Some(&df), Some(&wt), Some(orig)], groups);
        // Heal: the tone correction is the masked difference's normalized blur
        let blurred = l.heal.then(|| {
            let sigma = (l.r * 0.6).max(1.0);
            (gaussian(cx, &df, l.bw, l.bh, 3, sigma), gaussian(cx, &wt, l.bw, l.bh, 1, sigma))
        });
        let (bd, bm) = blurred.as_ref().map_or((&df, &wt), |(d, m)| (d, m));
        cx.run("spot_apply", &p, &[Some(&img), Some(&pts), Some(&al), Some(&sp), Some(bd), Some(bm), Some(orig)], groups);
    }
    img
}

/// `spots::auto_source` on the device, on `orig` (the image before any spot): every candidate scored at once, the 48 scores read back.
async fn auto_source(cx: &mut Cx<'_>, orig: &Buf, w: usize, h: usize, target: (f32, f32), r: f32) -> (f32, f32) {
    use lightcraft_pipeline::spots;
    let cands = spots::candidates(r);
    let mut data: Vec<f32> = cands.iter().flat_map(|d| [d.0, d.1]).collect();
    data.extend(spots::ring_dirs().iter().flat_map(|d| [d.0, d.1]));
    let pts = cx.gpu.upload(&data);
    let [around, within] = spots::score_radii(r);
    let mut p = vec![w as u32, h as u32];
    p.extend([target.0, target.1].iter().chain(&around).chain(&within).map(|v| v.to_bits()));
    let scores = cx.gpu.buffer(cands.len());
    cx.run("spot_score", &p, &[None, Some(&pts), Some(&scores), None, None, None, Some(orig)], [cands.len().div_ceil(64) as u32, 1, 1]);
    let scores: Vec<f32> = cx.read(&scores, cands.len()).await;
    spots::rank(&cands, &scores).first().copied().unwrap_or_else(|| spots::fallback_source(r))
}

const HISTOGRAM_WORDS: usize = 4 * Histogram::BINS + 1;

async fn histogram(cx: &mut Cx<'_>, out: &Buf, w: usize, region: (usize, usize, usize, usize)) -> Histogram {
    let bins = cx.zeroed(HISTOGRAM_WORDS);
    count_histogram(cx, out, w, region, &bins, None);
    decode_histogram(&cx.read(&bins, HISTOGRAM_WORDS).await)
}

/// Count the packed RGBA8 region on the same sampling grid as `Histogram::of_srgb8`.
fn count_histogram(
    cx: &mut Cx<'_>,
    out: &Buf,
    w: usize,
    region: (usize, usize, usize, usize),
    bins: &Buf,
    correction: Option<&DisplayCorrection<'_>>,
) {
    let (x0, y0, rw, rh) = region;
    let step = (((rw * rh) as f64 / 1_000_000.0).sqrt().ceil() as usize).max(1);
    let (nx, ny) = (rw.div_ceil(step), rh.div_ceil(step));
    let p = [w, x0, y0, nx, ny, step].map(|v| v as u32);
    let groups = groups2(nx, ny, [16, 16]);
    if let Some(d) = correction {
        let table = cx.gpu.upload(d.srgb_tables);
        let mut params = [0; 18];
        params[..6].copy_from_slice(&p);
        for (word, value) in params[6..].iter_mut().zip(d.matrix.into_iter().flatten()) {
            *word = value.to_bits();
        }
        cx.run("profile_histogram", &params, &[Some(out), Some(bins), Some(&table)], groups);
    } else {
        cx.run("histogram", &p, &[Some(out), Some(bins)], groups);
    }
}

fn decode_histogram(v: &[u32]) -> Histogram {
    let part = |k: usize| v.get(k * Histogram::BINS..(k + 1) * Histogram::BINS).map_or_else(|| vec![0; Histogram::BINS], <[u32]>::to_vec);
    // (SDR bins: an HDR edit's histogram is made after the render, `media::develop`)
    Histogram {
        r: part(0),
        g: part(1),
        b: part(2),
        luma: part(3),
        total: v.get(4 * Histogram::BINS).copied().unwrap_or(0),
        hdr: None,
        hdr_union: None,
    }
}

/// Noise reduction (`local::denoise`). `colour_noise`: the whole frame's noise model for the joint colour
/// NR (`lightcraft_pipeline::colour_noise`); `None`: measured on `img`.
async fn denoise(cx: &mut Cx<'_>, img: Buf, plan: &Plan<'_>, colour_noise: Option<&JointNoise>) -> Buf {
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let (lum, col) = local::nr_params(&plan.settings, plan.detail_scale);
    let mut img = img;
    if let Some(nr) = lum {
        let l = cx.gpu.buffer(n);
        // (the guide of the clamped pixel: `local::apply_luminance`)
        map(cx, "log_lum_pos_k", n, &[], [Some(&img), None, None], &l);
        let f = guided(cx, &l, w, h, nr.sigma, nr.eps);
        let out = cx.gpu.buffer(n * 3);
        let contrast = local::nr_contrast_weight(&plan.settings);
        map(cx, "nr_lum", n, &[nr.k.to_bits(), contrast.to_bits()], [Some(&img), Some(&l), Some(&f)], &out);
        img = out;
    }
    if col.is_some() && local::joint_colour_nr(&plan.settings) {
        let Some(p) = local::nrc_params(&plan.settings, plan.detail_scale) else { return img };
        let s = &plan.settings.detail;
        let (detail, amount) = ((s.nr_color_detail / 100.0) as f32, (s.nr_color / 100.0) as f32);
        if let Some(out) = color_nr_joint(cx, &img, w, h, &p, detail, amount, colour_noise).await {
            return out;
        }
        // too small for the noise samples, or not even one band fits the device: this step on the CPU
        let mut host = cx.read_rgb(&img, w, h).await;
        let mut d = (*plan.settings).clone();
        d.detail.nr_luminance = 0.0;
        local::denoise(&mut host, &d, plan.detail_scale, colour_noise);
        return cx.gpu.upload(rgb_words(&host));
    }
    if let Some(nr) = col {
        let chroma = cx.gpu.buffer(n * 3);
        map(cx, "chroma_k", n, &[], [Some(&img), None, None], &chroma);
        let b = gaussian(cx, &chroma, w, h, 3, nr.sigma);
        let out = cx.gpu.buffer(n * 3);
        map(cx, "nr_col", n, &[nr.t.to_bits()], [Some(&img), Some(&chroma), Some(&b)], &out);
        img = out;
    }
    img
}

/// Run a `nrcj.wgsl` kernel on `n` items with inputs `a`, `b` and output `out`.
fn nrcj(cx: &mut Cx<'_>, k: &str, n: usize, p: &[u32], a: &Buf, b: Option<&Buf>, out: &Buf) {
    cx.run(k, p, &[Some(a), b, Some(out)], groups1(n));
}

/// Device memory left aside when the joint NR plans its bands from the free memory (the rest of the
/// render, the display, other programs).
const VRAM_RESERVE: u64 = 384 << 20;

/// Renders on the device right now ([`render`]). An export batch renders photos side by side: while one
/// plans its noise reduction bands, each of the others may still allocate the buffers of its other stages.
static RENDERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Held while a noise reduction plans its bands and runs them: two plans made at once from the same free
/// memory would together ask for more than there is.
static BANDS: Mutex<()> = Mutex::new(());

/// Counts a render while it lives. The guard test has its own counter.
struct InFlight<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> InFlight<'a> {
    fn new(counter: &'a std::sync::atomic::AtomicUsize) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The band budget from the device memory free right now and our own pooled buffers (which we reuse), less
/// [`VRAM_RESERVE`] for each render on the device (this one's other stages and every other render's).
fn band_budget_from(free: u64, pooled: u64, renders: usize) -> usize {
    let reserve = VRAM_RESERVE.saturating_mul(renders.max(1) as u64);
    free.saturating_add(pooled).saturating_sub(reserve) as usize
}

/// The joint colour noise reduction (`lightcraft_pipeline::nrc_joint`) on the GPU, the same steps as the
/// CPU: only the noise samples are read back (the noise model is fitted on the CPU, by the same code).
/// Large images are filtered in horizontal bands whose halo covers every step's reach, so each kept pixel
/// gets the whole-image result; the noise model is the whole image's, or `frame_noise` (the whole frame's,
/// for a window). `None` when the image is too small for the noise samples (the caller falls back to the CPU).
#[allow(clippy::too_many_arguments)]
async fn color_nr_joint(
    cx: &mut Cx<'_>,
    img: &Buf,
    w: usize,
    h: usize,
    p: &local::NrcParams,
    detail: f32,
    amount: f32,
    frame_noise: Option<&JointNoise>,
) -> Option<Buf> {
    use lightcraft_pipeline::nrc_joint;
    let strength = nrc_joint::strength(amount);
    let brake = nrc_joint::speck_brake(amount);
    if w < 3 || h < 3 {
        return None;
    }
    if strength <= 0.0 {
        return Some(cx.copy(img));
    }
    let n = w * h;
    let started = profiling().then(std::time::Instant::now);
    let mut noise = match frame_noise {
        Some(noise) => *noise,
        None => {
            // noise samples of the whole image: same pixels as the CPU, fitted by the same code
            let stride = nrc_joint::noise_sample_stride(n);
            let count = n.div_ceil(stride);
            let smp = cx.gpu.buffer(11 * count);
            nrcj(cx, "nrcj_samples", count, &[count as u32, w as u32, h as u32, stride as u32], img, None, &smp);
            let raw: Vec<f32> = cx.read(&smp, 11 * count).await;
            drop(smp);
            if let Some(t) = started {
                eprintln!("  gpu joint samples + read: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            }
            let samples: Vec<nrc_joint::NoiseSample> = raw
                .as_chunks::<11>()
                .0
                .iter()
                .filter(|s| s[0] == 1.0 && s.iter().all(|v| v.is_finite()))
                .map(|s| (s[1], [[s[2], s[3], s[4]], [s[5], s[6], s[7]], [s[8], s[9], s[10]]]))
                .collect();
            nrc_joint::noise_from_samples(samples)
        }
    };
    noise.tolerance = nrc_joint::tolerance(detail);
    if let Some(t) = started {
        eprintln!("  gpu joint noise model: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    }
    let sigma = p.passes.last().map_or(0.0, |q| q.sigma);
    let plan = nrc_joint::scale_plan(sigma, w, h);
    // Rows a kept pixel depends on: a wrong value at a band edge (treated as an image border) moves
    // inwards by delta per vertical sweep, two sweeps per scale; at the farthest row it reaches, a
    // scale's weight and path still read up to delta rows further (at most the largest delta); the
    // guide's blur and pilot reach a few rows, the speck brake two more. Hence 2·Σdelta + max delta + 10.
    let halo = plan.iter().map(|d| 2 * d.0).sum::<usize>() + plan.last().map_or(0, |d| d.0) + 10;
    // Memory: the whole output (3 values per pixel) is held besides the input; a band then holds about
    // 12 values per pixel (guide 3, two chroma buffers 2 + 2, paths 2, weights 2; up to 12 while the
    // speck brake and the guide run). The budget for both together is `band_budget_from` the device memory
    // free right now (where the driver can be asked, `crate::vram`); else a fixed 2 GB. One band plan at a
    // time (`BANDS`), held until the bands are done. PROTOTYPE: `NRV2_GPU_BAND_MB` overrides it.
    // (free memory asked before the lock: the first question for a device waits for the driver)
    let free = crate::vram::free_bytes(&cx.gpu.info);
    let _bands = BANDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixed = std::env::var("NRV2_GPU_BAND_MB").ok().and_then(|v| v.parse::<usize>().ok()).map(|mb| mb << 20);
    let renders = RENDERS.load(std::sync::atomic::Ordering::Relaxed);
    let measured = free.map(|free| band_budget_from(free, crate::ctx::memory().pooled, renders));
    let budget = fixed.or(measured).unwrap_or(2048 << 20);
    if profiling() {
        eprintln!(
            "  gpu joint budget: {} MB ({}, {renders} render(s) on the device)",
            budget >> 20,
            if fixed.is_some() {
                "NRV2_GPU_BAND_MB"
            } else if measured.is_some() {
                "free device memory"
            } else {
                "fixed default"
            }
        );
    }
    let out_bytes = 12 * n;
    let per_row = 48 * w;
    // no band may exceed the device's largest buffer either (3 values per pixel are the largest)
    let limit_rows = (cx.gpu.limit() as usize / (12 * w)).max(1);
    let rows = (budget.saturating_sub(out_bytes) / per_row).min(limit_rows);
    let core = if rows >= h {
        h
    } else if rows > 2 * halo {
        rows - 2 * halo
    } else {
        // not even one band with its halo fits: this stage runs on the CPU (the rest of the render stays here)
        return None;
    };
    let out = cx.gpu.buffer(3 * n);
    let mut y0 = 0;
    while y0 < h {
        let y1 = (y0 + core).min(h);
        let (b0, b1) = if core >= h { (0, h) } else { (y0.saturating_sub(halo), (y1 + halo).min(h)) };
        let filtered = joint_band(cx, img, w, b0, b1 - b0, &noise, brake, &plan);
        let kept = (y1 - y0) * w;
        nrcj(cx, "nrcj_recon", kept, &[kept as u32, strength.to_bits(), (y0 * w) as u32, (b0 * w) as u32], img, Some(&filtered), &out);
        drop(filtered);
        // wait: the driver frees a dropped buffer only once the GPU is done with it, and a band's
        // buffers are large (without waiting, freed memory piled up to the whole 4 GB of a Quadro M2200)
        cx.sync();
        y0 = y1;
    }
    Some(out)
}

/// The filtered chroma pairs of rows `b0 .. b0 + bh` of the image, treated as an image of their own.
#[allow(clippy::too_many_arguments)]
fn joint_band(
    cx: &mut Cx<'_>,
    img: &Buf,
    w: usize,
    b0: usize,
    bh: usize,
    noise: &lightcraft_pipeline::nrc_joint::JointNoise,
    brake: lightcraft_pipeline::nrc_joint::SpeckBrake,
    plan: &[(usize, f32)],
) -> Buf {
    let n = w * bh;
    let mut np = vec![n as u32, w as u32, bh as u32];
    np.extend(noise.model.alpha.iter().chain(&noise.model.beta).chain(&noise.ymax).map(|v| v.to_bits()));
    np.push(noise.tolerance.to_bits());
    let mut yuv = cx.gpu.buffer(3 * n);
    nrcj(cx, "nrcj_yuv", n, &[n as u32, (b0 * w) as u32], img, None, &yuv);
    if brake.share > 0.0 {
        let mut sp = np.clone();
        sp.extend([brake.threshold.to_bits(), brake.share.to_bits()]);
        let despecked = cx.gpu.buffer(3 * n);
        nrcj(cx, "nrcj_speck", n, &sp, &yuv, None, &despecked);
        yuv = despecked;
    }
    let blurred = gaussian(cx, &yuv, w, bh, 3, 0.8);
    let guide = cx.gpu.buffer(3 * n);
    nrcj(cx, "nrcj_pilot", n, &np, &yuv, Some(&blurred), &guide);
    drop(blurred);
    let mut filtered = cx.gpu.buffer(2 * n);
    nrcj(cx, "nrcj_uv", n, &[n as u32], &yuv, None, &filtered);
    drop(yuv);
    // dropped buffers only become reusable (and their memory free) once the GPU is done with them
    cx.sync();
    // paths (exp(−path), as on the CPU) and pair weights; the next scale's paths go to the scratch buffer,
    // free after the diffusion steps, as on the CPU
    let mut paths = cx.gpu.buffer(2 * n);
    nrcj(cx, "nrcj_links1", n, &np, &guide, None, &paths);
    let links = cx.gpu.buffer(2 * n);
    let mut lp = np.clone();
    lp.push(1);
    nrcj(cx, "nrcj_links", n, &lp, &guide, Some(&paths), &links);
    let mut scratch = cx.gpu.buffer(2 * n);
    for (k, &(delta, rate)) in plan.iter().enumerate() {
        let dp = [n as u32, w as u32, bh as u32, delta as u32, rate.to_bits()];
        for _ in 0..2 {
            nrcj(cx, "nrcj_dh", n, &dp, &filtered, Some(&links), &scratch);
            std::mem::swap(&mut filtered, &mut scratch);
            nrcj(cx, "nrcj_dv", n, &dp, &filtered, Some(&links), &scratch);
            std::mem::swap(&mut filtered, &mut scratch);
        }
        if let Some(&(next, _)) = plan.get(k + 1) {
            nrcj(cx, "nrcj_paths", n, &[n as u32, w as u32, bh as u32, delta as u32], &paths, None, &scratch);
            std::mem::swap(&mut paths, &mut scratch);
            let mut lp = np.clone();
            lp.push(next as u32);
            nrcj(cx, "nrcj_links", n, &lp, &guide, Some(&paths), &links);
        }
    }
    drop((scratch, paths, links, guide));
    cx.sync();
    filtered
}

/// The planes the per-pixel stage reads.
struct Prep {
    log_l: Arc<Buf>,
    base: Arc<Buf>,
    clarity: Option<Arc<Buf>>,
    texture: Option<Arc<Buf>>,
    /// What each pixel stands out by, for V57's Texture.
    own: Option<Arc<Buf>>,
    sharpen: Option<Arc<Buf>>,
    dark: Option<Arc<Buf>>,
    /// Blurred chromaticity (local Moiré / Noise).
    chroma: Option<Arc<Buf>>,
    air: f32,
}

/// The spatial planes (`local::prepare`), reusing those in `planes`.
async fn prepare(cx: &mut Cx<'_>, lin: &Buf, plan: &Plan<'_>, req: &RenderRequest, planes: &mut Planes) -> Prep {
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let sig = local::plane_sigmas(&plan.settings, plan.px_per_long, plan.native_long as f64, req.quality, plan.lr_tone);
    let log_l = match &planes.log_l {
        Some(b) => b.clone(),
        None => {
            let l = cx.gpu.buffer(n);
            map(cx, "log_lum_k", n, &[], [Some(lin), None, None], &l);
            let b = Arc::new(l);
            planes.log_l = Some(b.clone());
            b
        }
    };
    // a window on Apple ProRAW reads Highlights / Shadows' neighbourhood from the whole frame
    let whole = plan.frame_context.as_ref().zip(plan.frame.view).filter(|_| sig.base_gaussian);
    let base = match (sig.base.zip(sig.base_key(&plan.settings)), whole) {
        (Some((_, key)), Some((ctx, view))) => plane_at(&mut planes.base, key, || cx.gpu.upload(&local::context_window(ctx, view, w, h).data)),
        (Some((sg, key)), None) if sig.base_gaussian => plane_at(&mut planes.base, key, || gaussian(cx, &log_l, w, h, 1, sg)),
        (Some((sg, key)), None) => {
            plane_at(&mut planes.base, key, || tone_base(cx, &log_l, w, h, sg, sig.base_detail, local::base_keeps_gaps(&plan.settings)))
        }
        (None, _) => log_l.clone(),
    };
    let clarity = sig.clarity.map(|sg| plane_at(&mut planes.clarity, sg.to_bits(), || guided_fast(cx, &log_l, w, h, sg, local::CLARITY_EPS)));
    let texture = sig.texture.map(|sg| plane_at(&mut planes.texture, sg.to_bits(), || gaussian(cx, &log_l, w, h, 1, sg)));
    let own = sig.own.map(|sg| plane_at(&mut planes.own, sg.to_bits(), || texture_own(cx, &log_l, w, h, sg)));
    let sharpen = sig.sharpen.map(|sg| plane_at(&mut planes.sharpen, local::sharpen_key(&plan.settings, sg), || gaussian_fir(cx, &log_l, w, h, sg)));
    let (dark, air) = match sig.dark {
        None => (None, 1.0),
        Some(sg) => match &planes.dark {
            Some((k, d, air)) if *k == sg.to_bits() => (Some(d.clone()), *air),
            _ => {
                let d0 = cx.gpu.buffer(n);
                map(cx, "dark_k", n, &[], [Some(lin), None, None], &d0);
                let d = gaussian(cx, &d0, w, h, 1, sg);
                // airlight: a percentile of every 7th value, as on the CPU
                let m = n.div_ceil(local::AIRLIGHT_STEP);
                let sub = cx.gpu.buffer(m);
                map(cx, "subsample", m, &[local::AIRLIGHT_STEP as u32], [Some(&d), None, None], &sub);
                let air = local::airlight_of(cx.read(&sub, m).await);
                cx.flush();
                let b = Arc::new(d);
                planes.dark = Some((sg.to_bits(), b.clone(), air));
                (Some(b), air)
            }
        },
    };
    let chroma = sig.chroma.map(|sg| {
        let weighted = local::chroma_weighted(&plan.settings, sg, w, h);
        plane_at(&mut planes.chroma, local::chroma_key(sg, weighted), || {
            if weighted {
                // (`local::chroma_plane`: process V37; each buffer is blurred in place and dropped once read, and
                // the flushes make the dropped ones reusable, so the plane holds about as much as V31's)
                let around = {
                    let y = cx.gpu.buffer(n);
                    map(cx, "lum_pos_k", n, &[], [Some(lin), None, None], &y);
                    gaussian_owned(cx, y, w, h, 1, local::chroma_luma_sigma(sg))
                };
                let wt = cx.gpu.buffer(n);
                map(cx, "chroma_weight_k", n, &[], [Some(lin), Some(&around), None], &wt);
                let q = cx.gpu.buffer(n * 3);
                map(cx, "chroma_weigh_k", n, &[], [Some(lin), Some(&around), None], &q);
                drop(around);
                cx.flush();
                let wt = gaussian_owned(cx, wt, w, h, 1, sg);
                let q = gaussian_owned(cx, q, w, h, 3, sg);
                cx.flush();
                let ch = cx.gpu.buffer(n * 3);
                map(cx, "chroma_unweigh_k", n, &[], [Some(&q), Some(&wt), None], &ch);
                ch
            } else {
                let ch = cx.gpu.buffer(n * 3);
                map(cx, "chroma_k", n, &[], [Some(lin), None, None], &ch);
                gaussian(cx, &ch, w, h, 3, sg)
            }
        })
    });
    Prep { log_l, base, clarity, texture, own, sharpen, dark, chroma, air }
}

/// Most brush dabs the mask kernel evaluates per pixel in one dispatch.
const MAX_DABS: usize = 4096;

/// Most dabs of a brush without Auto Mask on the device, over all its dispatches (more: the CPU
/// rasterizes it).
const MAX_BRUSH_DABS: usize = 64 * MAX_DABS;

/// Most work (see [`stroke_work`]) of a brush of more than [`MAX_DABS`] dabs on the device: about
/// what [`MAX_DABS`] over a 4K frame costs.
const MAX_BRUSH_WORK: f64 = (1u64 << 35) as f64;

/// The pixel tests stroke `d` costs the mask kernel: its dabs × the pixels of the frame the kernel
/// tests against its bounding box (at most the box's length plus one pixel centre per axis), and
/// the box test of every pixel in each dispatch it takes part in (a split stroke repeats it in
/// every part).
fn stroke_work(d: &BrushDabs, w: usize, h: usize) -> f64 {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for q in &d.dabs {
        (x0, y0, x1, y1) = (x0.min(q.x - d.r), y0.min(q.y - d.r), x1.max(q.x + d.r), y1.max(q.y + d.r));
    }
    // pixel centres in the closed span `lo..=hi` clipped to the frame: a span of length L holds up to L + 1.
    // The kernel gets the bounds as `f32` (see `brush_aux`), which can widen the span.
    let side = |lo: f64, hi: f64, n: usize| {
        let len = f64::from(hi as f32).min(n as f64) - f64::from(lo as f32).max(0.0);
        if len < 0.0 { 0.0 } else { (len.floor() + 1.0).min(n as f64) }
    };
    let parts = d.dabs.len().div_ceil(MAX_DABS).max(1);
    d.dabs.len() as f64 * side(x0, x1, w) * side(y0, y1, h) + parts as f64 * (w * h) as f64
}

/// Device bytes of the kept planes: a buffer two of them share counts once, and by its own size
/// (a pooled buffer may be up to 25 % larger than asked for).
fn painted_bytes(painted: &[Painted]) -> u64 {
    let first = |(i, p): &(usize, &Painted)| !painted[..*i].iter().any(|o| Arc::ptr_eq(&o.plane, &p.plane));
    painted.iter().enumerate().filter(first).map(|(_, p)| p.plane.raw().size()).sum()
}

/// What the mask kernel paints a brush from, the same for all its strokes.
struct BrushInputs<'a> {
    lin: &'a Buf,
    log_l: &'a Buf,
    frame: &'a lightcraft_pipeline::geometry::Frame,
    size: (usize, usize),
    /// The kernel's words before the stroke count.
    head: &'a [u32],
}

/// The brush component being painted.
struct BrushComponent<'a> {
    strokes: &'a [lightcraft_develop::BrushStroke],
    on_photo: bool,
    /// Its mask id and component index (see [`Painted::by`]).
    by: (u32, usize),
}

/// The coverage of a brush without Auto Mask, before its invert. It goes on from the longest start
/// of its strokes that `kept` holds, in dispatches of at most [`MAX_DABS`] dabs, and (with `keep`)
/// keeps, in place of what component `by` kept before, all the strokes and all but the last, which
/// is where painting goes on from. `None`: too much for the device, so the CPU rasterizes it.
/// Which of the two depends on the strokes and the size alone, never on what is kept.
fn paint_brush(
    cx: &mut Cx<'_>,
    inputs: BrushInputs<'_>,
    component: BrushComponent<'_>,
    mut kept: Option<&mut MaskStages>,
    keep: bool,
) -> Option<Arc<Buf>> {
    let BrushInputs { lin, log_l, frame, size: (w, h), head } = inputs;
    let BrushComponent { strokes, on_photo, by } = component;
    let n = strokes.len();
    let keys = kept.as_ref().map(|_| cpu_masks::brush_keys(strokes, on_photo)).unwrap_or_default();
    let is_start = |p: &Painted| keys.get(p.strokes) == Some(&p.key);
    let base = kept.as_ref().and_then(|c| c.painted.iter().filter(|p| is_start(p)).max_by_key(|p| p.strokes).cloned());
    let (done, mut total, mut work) = base.as_ref().map_or((0, 0, 0.0), |p| (p.strokes, p.dabs, p.work));
    if let Some(p) = &base
        && done == n
    {
        if let Some(c) = kept
            && let Some(i) = c.painted.iter().position(|o| Arc::ptr_eq(&o.plane, &p.plane))
        {
            let used = c.painted.remove(i);
            c.painted.push(used);
        }
        return Some(p.plane.clone());
    }
    let mut before_last = (total, work);
    // no more than what decides is ever built: a stroke may otherwise construct two million dabs (#1520)
    let mut dabs = Vec::new();
    for (i, st) in strokes.iter().enumerate().skip(done) {
        if i + 1 == n {
            before_last = (total, work);
        }
        let d = cpu_masks::brush_dabs_within(st, frame, w, h, MAX_BRUSH_DABS + 1 - total);
        total += d.dabs.len();
        work += stroke_work(&d, w, h);
        if total > MAX_BRUSH_DABS || (total > MAX_DABS && work > MAX_BRUSH_WORK) {
            // the CPU paints it from here on: what this component kept can't be used again
            // (also when this render keeps none: planes of an earlier one may still be there)
            if let Some(c) = kept.as_mut() {
                c.painted.retain(|p| p.by != by);
            }
            return None;
        }
        dabs.push(d);
    }
    // more than one heavy dispatch: each is submitted on its own (GPU watchdogs, see `Cx::flush`)
    let heavy = dabs.iter().map(|d| d.dabs.len()).sum::<usize>() > MAX_DABS;
    // (never written into what is kept)
    let plane = match &base {
        Some(p) => {
            // another thread may release the cache's reference before this copy is submitted
            cx.held.push(p.plane.clone());
            cx.copy(&p.plane)
        }
        None => cx.zeroed(w * h),
    };
    let run = |cx: &mut Cx<'_>, batch: &[BrushDabs], range: std::ops::Range<usize>, part: u32, state: Option<&Buf>| {
        let (kernel, aux) = brush_aux(batch, true, range);
        let mut p = head.to_vec();
        p.extend([batch.len() as u32, 1, part]);
        let aux = cx.gpu.upload(&aux);
        cx.run(kernel, &p, &[Some(lin), Some(log_l), Some(&aux), Some(&plane), state], groups2(w, h, [16, 16]));
        if heavy {
            cx.flush();
        }
    };
    // where in `dabs` the plane of all strokes but the last is taken
    let snapshot_at = (keep && done + 1 < n).then(|| n - 1 - done);
    let mut snapshot = None;
    let mut i = 0;
    while i < dabs.len() {
        // the next strokes that fit in one dispatch
        let end = snapshot_at.filter(|&s| i < s).unwrap_or(dabs.len());
        let (mut j, mut room) = (i, MAX_DABS);
        while j < end && dabs[j].dabs.len() <= room {
            room -= dabs[j].dabs.len();
            j += 1;
        }
        if j > i {
            run(cx, &dabs[i..j], 0..usize::MAX, 0, None);
        } else {
            // a stroke that doesn't fit in one: its parts hand on the build-up and the edge
            j = i + 1;
            let len = dabs[i].dabs.len();
            let state = cx.gpu.buffer(2 * w * h);
            for start in (0..len).step_by(MAX_DABS) {
                let part = u32::from(start > 0) | (u32::from(start + MAX_DABS < len) << 1);
                run(cx, &dabs[i..j], start..start + MAX_DABS, part, Some(&state));
            }
        }
        i = j;
        if Some(i) == snapshot_at {
            snapshot = Some(Arc::new(cx.copy(&plane)));
        }
    }
    let plane = Arc::new(plane);
    if let Some(c) = kept.as_mut() {
        #[cfg(feature = "test-support")]
        {
            c.strokes_painted += dabs.len() as u64;
        }
        if keep && n > 0 {
            // of this component, only the two planes below stay: those of a stroke as it grew
            // never match again
            c.painted.retain(|p| p.by != by);
            c.painted.push(Painted { key: keys[n], by, strokes: n, dabs: total, work, plane: plane.clone() });
            let (dabs, work) = before_last;
            let last_but_one = match base {
                Some(p) if done + 1 == n => Some(Painted { by, ..p }),
                _ => snapshot.map(|plane| Painted { key: keys[n - 1], by, strokes: n - 1, dabs, work, plane }),
            };
            c.painted.extend(last_but_one);
            while painted_bytes(&c.painted) > PAINTED_BYTES as u64 {
                c.painted.remove(0);
            }
        }
    }
    Some(plane)
}

/// The brush kernel and its data: 12-word stroke headers followed by dab records. Each dab
/// stores x, y and flow, followed by radius and hard core if any stroke has varying pressure.
/// Of each stroke only the dabs in `range` are stored (a part of a split stroke); the kernel and
/// the header's bounding box are the whole stroke's, so all its parts agree.
fn brush_aux(dabs: &[BrushDabs], erase: bool, range: std::ops::Range<usize>) -> (&'static str, Vec<f32>) {
    const STROKE_WORDS: usize = 12;
    let varying = dabs.iter().any(|d| d.pressure.windows(2).any(|p| p[0] != p[1]));
    let (kernel, stride) = if varying { ("shape_pressure", 5) } else { ("shape", 3) };
    let mut aux = vec![0.0; STROKE_WORDS * dabs.len()];
    for (k, d) in dabs.iter().enumerate() {
        let off = aux.len();
        let (radius, core, _) = d.dab(0);
        let end = range.end.min(d.dabs.len());
        let part = range.start.min(end)..end;
        aux.reserve(stride * part.len());
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (i, q) in d.dabs.iter().enumerate() {
            // The nominal radius bounds every pressed dab.
            (x0, y0, x1, y1) = (x0.min(q.x - d.r), y0.min(q.y - d.r), x1.max(q.x + d.r), y1.max(q.y + d.r));
            if !part.contains(&i) {
                continue;
            }
            let (r, hard, flow) = d.dab(i);
            aux.extend([q.x as f32, q.y as f32, flow]);
            if varying {
                aux.extend([r as f32, hard as f32]);
            }
        }
        let header = &mut aux[STROKE_WORDS * k..STROKE_WORDS * (k + 1)];
        header.copy_from_slice(&[
            off as f32,
            part.len() as f32,
            radius as f32,
            core as f32,
            d.density,
            (erase && d.erase) as u8 as f32,
            x0 as f32,
            y0 as f32,
            x1 as f32,
            y1 as f32,
            d.auto as u8 as f32,
            d.feather_by_stroke as u8 as f32,
        ]);
    }
    (kernel, aux)
}

/// How [`guided_cross`] combines the filtered plane with its input.
#[derive(Clone, Copy)]
enum Combine {
    /// The larger of the two (Auto Mask strokes).
    Max,
    /// The input moved towards the filtered plane by this much (Refine Edges).
    Mix(f32),
}

/// Cross guided filter (`masks::guided_cross`) of `p` steered by `guide`, combined with `p`.
#[allow(clippy::too_many_arguments)]
fn guided_cross(cx: &mut Cx<'_>, guide: &Buf, p: &Buf, w: usize, h: usize, sigma: f32, eps: f32, how: Combine) -> Buf {
    let n = w * h;
    let (m0, m1) = (cx.gpu.buffer(2 * n), cx.gpu.buffer(2 * n));
    map(cx, "xguided_pre", n, &[0], [Some(guide), Some(p), None], &m0);
    map(cx, "xguided_pre", n, &[1], [Some(guide), Some(p), None], &m1);
    let (b0, b1) = (gaussian(cx, &m0, w, h, 2, sigma), gaussian(cx, &m1, w, h, 2, sigma));
    let ab = cx.gpu.buffer(2 * n);
    map(cx, "xguided_ab", n, &[eps.to_bits()], [Some(&b0), Some(&b1), None], &ab);
    let ab = gaussian(cx, &ab, w, h, 2, sigma);
    let q = cx.gpu.buffer(n);
    let mode = match how {
        Combine::Max => [0, 0],
        Combine::Mix(k) => [1, k.to_bits()],
    };
    map(cx, "xguided_apply", n, &mode, [Some(guide), Some(&ab), Some(p)], &q);
    q
}

/// Evaluate the masks (`lightcraft_pipeline::masks::evaluate`): their alpha planes (concatenated,
/// followed by the blurred chromaticity when local Moiré / Noise need it) and their adjustment
/// terms. Shapes without a kernel (Sky, Subject, …) run on the CPU. A mask whose alpha `kept`
/// holds (same [`alpha_key`]) is copied from there; `kept` keeps this render's.
async fn masks(
    cx: &mut Cx<'_>,
    lin: &Buf,
    prep: &Prep,
    plan: &Plan<'_>,
    host: &mut Host,
    mut kept: Option<&mut MaskStages>,
) -> (Option<Buf>, Vec<[f32; MASK_TERMS]>) {
    use lightcraft_develop::{MaskOp, MaskShape};
    let s = &*plan.settings;
    let list: Vec<_> = lightcraft_pipeline::masks::evaluated(&s.masks, &plan.frame, plan.w, plan.h).collect();
    let old = kept.as_mut().map(|c| c.alphas.take(plan.mattes.as_ref())).unwrap_or_default();
    // brushes keep planes only once a view that held alphas is rendered again (a mask is being
    // edited), so browsing photos costs no device memory
    let keep = !old.is_empty();
    if let Some(c) = &mut kept {
        // planes stay only for a component of a mask this render evaluates that is still a brush
        // with strokes and no Auto Mask
        let paints = |shape: &MaskShape| matches!(shape, MaskShape::Brush { strokes } if !strokes.is_empty() && !strokes.iter().any(|s| s.auto_mask));
        c.painted.retain(|p| list.iter().any(|m| m.id == p.by.0 && m.components.get(p.by.1).is_some_and(|comp| paints(&comp.shape))));
    }
    if list.is_empty() {
        return (None, Vec::new());
    }
    let keys = AlphaKeys { geo: plan.geo, image: plan.lin_key };
    let mut used = Vec::new();
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let frame = &plan.frame;
    let ev = s.light.exposure as f32;
    let long = frame.ow.max(frame.oh);
    let [a, b, c, d, e, f] = frame.out_to_norm(w, h).0;
    let (kx, ky) = (frame.ow / long, frame.oh / long);
    let aff = [a * kx, b * ky, c * kx, d * ky, e * kx, f * ky].map(|v| (v as f32).to_bits());
    let alpha = cx.zeroed(n * list.len() + if prep.chroma.is_some() { 3 * n } else { 0 });
    if let Some(ch) = &prep.chroma {
        cx.copy_into(ch, &alpha, n * list.len());
    }
    let comp_plane = cx.gpu.buffer(n);
    for (mi, m) in list.iter().enumerate() {
        let key = kept.is_some().then(|| alpha_key(m, keys, ev));
        if let Some(key) = key
            && let Some((_, b)) = old.iter().find(|(k, _)| *k == key)
        {
            cx.copy_into(b, &alpha, mi * n);
            used.push((key, b.clone()));
            continue;
        }
        // its coordinates on the photo before the warp (`masks::evaluate_one`): through a lens or
        // perspective warp the kernels' affine positions don't hold, so its shapes run on the CPU
        let mframe = plan.frame.for_mask(m.on_photo);
        let frame = &*mframe;
        let warped = frame.mask_warp().is_some();
        let mut first = true;
        for (ci, comp) in m.components.iter().enumerate() {
            let op = match comp.op {
                _ if first => 0u32,
                MaskOp::Add => 1,
                MaskOp::Subtract => 2,
                MaskOp::Intersect => 3,
            };
            first = false;
            let mut p = vec![w as u32, h as u32, 0, comp.invert as u32];
            p.extend_from_slice(&aff);
            let f32s = |v: &[f64]| v.iter().map(|x| (*x as f32).to_bits()).collect::<Vec<u32>>();
            let mut aux: Vec<f32> = Vec::new();
            let mut own: Option<Arc<Buf>> = None;
            let kind = match &comp.shape {
                MaskShape::Linear { .. } | MaskShape::Radial { .. } if warped => None,
                MaskShape::Linear { start, end } => {
                    let (a, b) = (frame.norm_to_long(*start), frame.norm_to_long(*end));
                    let d = b - a;
                    p.extend(f32s(&[a.x, a.y, d.x, d.y, d.dot(d).max(1e-12)]));
                    Some(0)
                }
                MaskShape::Radial { center, rx, ry, angle, feather, invert } => {
                    let c = frame.norm_to_long(*center);
                    let (sn, co) = (-angle.to_radians()).sin_cos();
                    p.extend(f32s(&[c.x, c.y, co, sn, rx.max(1e-6), ry.max(1e-6), (*feather / 100.0).clamp(0.0, 1.0)]));
                    p.push(*invert as u32);
                    Some(1)
                }
                MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
                    p.extend(f32s(&[*lo, *hi, lo_feather.max(1e-3), hi_feather.max(1e-3)]));
                    p.push(ev.to_bits());
                    Some(2)
                }
                MaskShape::ColorRange { samples, refine } => {
                    let tol = lightcraft_pipeline::masks::color_range_tolerance(*refine);
                    // at most the CPU's samples (`MAX_COLOR_RANGE_SAMPLES`): cost is pixels x samples
                    let samples = samples.iter().take(lightcraft_develop::MAX_COLOR_RANGE_SAMPLES);
                    p.extend([tol.to_bits(), ev.exp2().to_bits(), samples.len() as u32]);
                    aux.extend(samples.flat_map(|s| s.map(|v| v as f32)));
                    Some(3)
                }
                MaskShape::Brush { strokes } if !strokes.iter().any(|s| s.auto_mask) => {
                    p[2] = 4;
                    p[3] = 0;
                    let inputs = BrushInputs { lin, log_l: &prep.log_l, frame, size: (w, h), head: &p };
                    let component = BrushComponent { strokes, on_photo: m.on_photo, by: (m.id, ci) };
                    own = paint_brush(cx, inputs, component, kept.as_deref_mut(), keep);
                    if comp.invert {
                        // on a copy: what is kept is not inverted
                        own = own.map(|plane| {
                            let inverted = cx.copy(&plane);
                            // (a plane kept earlier: another render may drop it before the submit)
                            cx.held.push(plane.clone());
                            let bufs = [None, None, None, Some(&comp_plane), Some(&inverted)];
                            cx.run("finalize", &[n as u32, 0, 0, 1, 1f32.to_bits()], &bufs, groups1(n));
                            Arc::new(inverted)
                        });
                    }
                    None
                }
                MaskShape::Brush { strokes } => {
                    // Auto Mask. At most MAX_DABS across the whole mask, so no more than
                    // that (plus one, to tell "at it" from "past it") is ever built: each stroke
                    // may otherwise construct two million dabs before the sum below rejects them
                    // all (#1520).
                    let mut room = MAX_DABS + 1;
                    let dabs: Vec<_> = strokes
                        .iter()
                        .map(|st| {
                            let d = lightcraft_pipeline::masks::brush_dabs_within(st, frame, w, h, room);
                            room -= d.dabs.len().min(room);
                            d
                        })
                        .collect();
                    if dabs.iter().map(|d| d.dabs.len()).sum::<usize>() <= MAX_DABS {
                        // stroke by stroke (each one refined before it's combined)
                        let brush = cx.zeroed(n);
                        let stroke = cx.gpu.buffer(n);
                        for d in &dabs {
                            let mut q = p.clone();
                            q[2] = 4;
                            q[3] = 0;
                            q.extend([1, 0, 0]);
                            let (kernel, aux) = brush_aux(std::slice::from_ref(d), false, 0..usize::MAX);
                            let aux = cx.gpu.upload(&aux);
                            cx.run(kernel, &q, &[Some(lin), Some(&prep.log_l), Some(&aux), Some(&stroke), Some(&brush)], groups2(w, h, [16, 16]));
                            let refined = d.auto.then(|| {
                                let (sigma, eps) = lightcraft_pipeline::masks::auto_refine(d.r);
                                guided_cross(cx, &prep.log_l, &stroke, w, h, sigma, eps, Combine::Max)
                            });
                            let op = if d.erase { 2 } else { 1 };
                            cx.run(
                                "combine",
                                &[n as u32, 0, 0, op],
                                &[None, None, None, Some(refined.as_ref().unwrap_or(&stroke)), Some(&brush)],
                                groups1(n),
                            );
                        }
                        if comp.invert {
                            cx.run("finalize", &[n as u32, 0, 0, 1, 1f32.to_bits()], &[None, None, None, Some(&stroke), Some(&brush)], groups1(n));
                        }
                        own = Some(Arc::new(brush));
                    }
                    None
                }
                _ => None,
            };
            let painted = own.is_some();
            let plane = match kind {
                _ if painted => own,
                Some(k) => {
                    p[2] = k;
                    let aux = (!aux.is_empty()).then(|| cx.gpu.upload(&aux));
                    cx.run("shape", &p, &[Some(lin), Some(&prep.log_l), aux.as_ref(), Some(&comp_plane), Some(&alpha)], groups2(w, h, [16, 16]));
                    None
                }
                None => {
                    // no kernel: evaluate on the CPU
                    let mattes = plan.mattes.as_deref();
                    let mut v = match cpu_masks::shape_alpha_without_guide(&comp.shape, frame, w, h, ev, mattes) {
                        Some(v) => v,
                        None => {
                            let (img, l) = host.mask_guide(cx, lin, &prep.log_l, w, h).await;
                            cpu_masks::shape_alpha(&comp.shape, frame, w, h, &img, &l, ev, mattes)
                        }
                    };
                    if comp.invert {
                        v.data.iter_mut().for_each(|x| *x = 1.0 - *x);
                    }
                    Some(Arc::new(cx.gpu.upload(&v.data)))
                }
            };
            let cbuf = plane.as_deref().unwrap_or(&comp_plane);
            let k = [n as u32, 0, mi as u32, op];
            cx.run("combine", &k, &[None, None, None, Some(cbuf), Some(&alpha)], groups1(n));
            // a brush plane may be one kept earlier (see `paint_brush`): keep it until the submit
            if painted
                && kept.is_some()
                && let Some(plane) = &plane
            {
                cx.held.push(plane.clone());
            }
        }
        if m.refine > 0.0 {
            // Refine Edges (`masks::evaluate_one`): the combined alpha follows the photo's edges,
            // before the mask's invert and amount
            let k = (m.refine / 100.0).clamp(0.0, 1.0) as f32;
            let sigma = (0.04 * frame.output_long(w, h) as f32 * k).max(1.0);
            let plane = cx.slice(&alpha, mi * n, n);
            let refined = guided_cross(cx, &prep.log_l, &plane, w, h, sigma, 0.02, Combine::Mix(k.sqrt()));
            cx.copy_into(&refined, &alpha, mi * n);
        }
        let amt = (m.adjust.amount / 100.0) as f32;
        cx.run(
            "finalize",
            &[n as u32, 0, mi as u32, m.invert as u32, amt.to_bits()],
            &[None, None, None, Some(&comp_plane), Some(&alpha)],
            groups1(n),
        );
        if let Some(key) = key {
            used.push((key, Arc::new(cx.slice(&alpha, mi * n, n))));
        }
    }
    if let Some(c) = kept {
        c.alphas.keep(plan.mattes.as_ref(), used);
    }
    let terms = list.iter().map(|m| mask_terms(&m.adjust)).collect();
    (Some(alpha), terms)
}

/// Every visible mask's alpha, for [`lightcraft_pipeline::Overlay::AllMasks`]: `masks` holds them back to back.
async fn all_mask_alphas(cx: &mut Cx<'_>, masks: Option<&Buf>, plan: &Plan<'_>, req: &RenderRequest) -> Option<Vec<Plane>> {
    let all = masks.filter(|_| matches!(req.overlay, lightcraft_pipeline::Overlay::AllMasks { .. }))?;
    let (w, h, n) = (plan.w, plan.h, plan.w * plan.h);
    let count = lightcraft_pipeline::masks::evaluated(&plan.settings.masks, &plan.frame, w, h).count();
    let raw: Vec<f32> = if count == 0 { Vec::new() } else { cx.read(all, n * count).await };
    Some(raw.chunks_exact(n.max(1)).take(count).map(|a| Plane { width: w, height: h, data: a.to_vec() }).collect())
}

/// What a sharpening view shows, from the detail planes the render sharpened with.
async fn sharpen_view(cx: &mut Cx<'_>, prep: &Prep, plan: &Plan<'_>, host: &mut Host, req: &RenderRequest) -> Option<Plane> {
    let (w, h) = (plan.w, plan.h);
    let l = host.log_l(cx, &prep.log_l, w, h).await;
    let band = if local::pixel_sharpen(&plan.settings) { &prep.sharpen } else { &prep.texture };
    let blur = match band.as_deref() {
        Some(b) => Some(cx.read_plane(b, w, h).await),
        None => None,
    };
    lightcraft_pipeline::visualize::sharpen_plane(req.overlay, &plan.settings, &l, blur.as_ref(), plan.px_per_long, plan.native_long as f64)
}

/// The alpha a mask overlay shows: read back, or evaluated when `mask` has none on the device.
async fn overlay_alpha(
    cx: &mut Cx<'_>,
    lin: &Buf,
    prep: &Prep,
    plan: &Plan<'_>,
    host: &mut Host,
    mask: Result<Buf, &lightcraft_develop::Mask>,
) -> Plane {
    match mask {
        Ok(b) => cx.read_plane(&b, plan.w, plan.h).await,
        Err(m) => cpu_overlay_mask(cx, lin, prep, plan, host, m).await,
    }
}

/// Evaluate an overlay whose mask has no alpha in the visible mask buffer.
async fn cpu_overlay_mask(cx: &mut Cx<'_>, lin: &Buf, prep: &Prep, plan: &Plan<'_>, host: &mut Host, m: &lightcraft_develop::Mask) -> Plane {
    let (w, h) = (plan.w, plan.h);
    let ev = plan.settings.light.exposure as f32;
    let mattes = plan.mattes.as_deref();
    match cpu_masks::evaluate_one_without_guide(m, &plan.frame, w, h, ev, mattes) {
        Some(plane) => plane,
        None => {
            let (img, l) = host.mask_guide(cx, lin, &prep.log_l, w, h).await;
            cpu_masks::evaluate_one(m, &plan.frame, w, h, &img, &l, ev, mattes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pollster::block_on;

    #[test]
    fn pressure_brush_alpha_matches_cpu() {
        use lightcraft_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape, Process};
        use lightcraft_geom::Point;
        use lightcraft_pipeline::masks::evaluate_one;

        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            return lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (64, 32);
        // A synthetic colour and luminance edge across the brush path for Auto Mask.
        let img = Rgb32f::from_fn(w, h, |x, _| if x < 35 { [0.10, 0.12, 0.18] } else { [0.36, 0.31, 0.22] });
        let log_l = img.map(local::log_lum);
        let lin = gpu.upload(rgb_words(&img));
        let req = RenderRequest::fit(w, h);
        let paint = BrushStroke {
            points: vec![Point::new(0.125, 0.46875), Point::new(0.375, 0.46875), Point::new(0.875, 0.46875)],
            pressure: vec![0.0, 1.0, 0.25],
            size: 0.125,
            feather: 70.0,
            flow: 42.0,
            density: 75.0,
            ..Default::default()
        };
        let erase = BrushStroke {
            points: vec![Point::new(0.3125, 0.5625), Point::new(0.5625, 0.5625)],
            pressure: vec![0.8, 0.2],
            erase: true,
            ..paint.clone()
        };
        let mouse = BrushStroke { points: vec![Point::new(0.375, 0.6875), Point::new(0.75, 0.6875)], pressure: Vec::new(), ..paint.clone() };
        let auto = BrushStroke { auto_mask: true, ..paint.clone() };
        let fixed = BrushStroke { pressure: vec![0.6; 3], ..paint.clone() };
        for process in [Process::V14, Process::V15, Process::V16] {
            let s = DevelopSettings {
                process: process.version(),
                masks: [
                    vec![paint.clone(), mouse.clone()],
                    vec![paint.clone(), mouse.clone(), erase.clone()],
                    vec![auto.clone(), mouse.clone(), erase.clone()],
                    vec![fixed.clone()],
                ]
                .into_iter()
                .enumerate()
                .map(|(id, strokes)| Mask {
                    id: id as u32,
                    components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
                    ..Default::default()
                })
                .collect(),
                ..Default::default()
            };
            let plan = lightcraft_pipeline::plan(&img, &SourceInfo::default(), &s, &req);
            let mut cx = Cx::new(gpu);
            let prep = block_on(prepare(&mut cx, &lin, &plan, &req, &mut Planes::default()));
            let mut host = Host::default();
            let (alpha, _) = block_on(masks(&mut cx, &lin, &prep, &plan, &mut host, None));
            assert!(host.lin.is_none() && host.log_l.is_none(), "{process:?} read back inputs for CPU mask evaluation");
            let got: Vec<f32> = block_on(cx.read(&alpha.expect("brush alpha buffer"), w * h * s.masks.len()));
            let planes = got.chunks_exact(w * h);
            assert_eq!(planes.len(), s.masks.len());
            for (m, plane) in s.masks.iter().zip(planes) {
                let want = evaluate_one(m, &plan.frame, w, h, &img, &log_l, 0.0, None);
                for (i, (&g, &c)) in plane.iter().zip(&want.data).enumerate() {
                    assert!((g - c).abs() < 2e-4, "{process:?}, mask {}, pixel {i}: GPU {g}, CPU {c}", m.id);
                }
            }
            assert!(got[..w * h].iter().zip(&got[w * h..2 * w * h]).any(|(&painted, &erased)| painted - erased > 0.01));
        }
    }

    #[test]
    fn source_matte_masks_match_cpu_without_a_host_guide() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
        use lightcraft_geom::Rect;
        use lightcraft_pipeline::masks::{MatteKind, Mattes};
        use lightcraft_pipeline::visualize::{MaskView, Overlay};
        use lightcraft_raster::Image;

        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            return lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let src = Rgb32f::from_fn(64, 48, |x, _| if x < 28 { [0.10, 0.12, 0.18] } else { [0.36, 0.31, 0.22] });
        let mut mattes = Mattes::default();
        mattes.push(MatteKind::Sky, Image::from_fn(16, 12, |x, y| if 2 * y < x { 240 } else { 0 }));
        mattes.push(MatteKind::Skin, Image::from_fn(16, 12, |x, y| if x < 8 && y > 3 { 210 } else { 0 }));
        mattes.push(MatteKind::Hair, Image::from_fn(16, 12, |x, y| if x > 6 && y < 8 { 170 } else { 0 }));
        let info = SourceInfo { mattes: Some(Arc::new(mattes)), ..Default::default() };
        let people = |parts: &[&str]| MaskShape::People { person: 0, parts: parts.iter().map(ToString::to_string).collect() };
        let cases = [
            ("sky", MaskShape::Sky, false, false, false),
            ("subject", MaskShape::Subject, false, false, false),
            ("background", MaskShape::Background, true, false, false),
            ("person parts", people(&["Face Skin", "Hair"]), false, true, false),
            ("missing part", people(&["Teeth"]), false, false, true),
        ];
        for (label, shape, invert_component, invert_mask, needs_guide) in cases {
            let refine = if matches!(shape, MaskShape::Sky) { 35.0 } else { 0.0 };
            let visible = Mask {
                id: 1,
                invert: invert_mask,
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: invert_component, shape }],
                ..Default::default()
            };
            let hidden = Mask { id: 2, visible: false, refine, ..visible.clone() };
            let mut s = DevelopSettings { orientation: Orientation::Rotate90, masks: vec![visible, hidden], ..Default::default() };
            s.crop.geometry.rect = Rect::new(0.08, 0.13, 0.86, 0.9);
            s.crop.geometry.angle = 4.0;
            s.geometry.horizontal = 12.0;
            let mut req = RenderRequest::fit(48, 64);
            req.overlay = Overlay::Mask { id: 2, view: MaskView::WhiteOnBlack, color: [0; 3], opacity: 100 };
            let plan = lightcraft_pipeline::plan(&src, &info, &s, &req);
            assert!(plan.frame.for_mask(true).mask_warp().is_some());
            let (w, h) = (plan.w, plan.h);
            let img = plan.frame.sample(&src, w, h);
            let log_l = img.map(local::log_lum);
            let lin = gpu.upload(rgb_words(&img));
            let mut cx = Cx::new(gpu);
            let prep = block_on(prepare(&mut cx, &lin, &plan, &req, &mut Planes::default()));

            let mut host = Host::default();
            let (alpha, _) = block_on(masks(&mut cx, &lin, &prep, &plan, &mut host, None));
            assert_eq!((host.lin.is_some(), host.log_l.is_some()), (needs_guide, needs_guide), "{label}, visible");
            let visible_alpha: Vec<f32> = block_on(cx.read(&alpha.expect("visible alpha buffer"), w * h));
            let mut host = Host::default();
            let hidden = req.overlay.mask(&plan.settings).expect("hidden overlay mask");
            let hidden_alpha = block_on(cpu_overlay_mask(&mut cx, &lin, &prep, &plan, &mut host, hidden));
            let needs_guide = needs_guide || refine > 0.0;
            assert_eq!((host.lin.is_some(), host.log_l.is_some()), (needs_guide, needs_guide), "{label}, overlay");
            for (m, got) in [(&plan.settings.masks[0], &visible_alpha), (hidden, &hidden_alpha.data)] {
                let want = cpu_masks::evaluate_one(m, &plan.frame, w, h, &img, &log_l, 0.0, info.mattes.as_deref());
                for (i, (&g, &c)) in got.iter().zip(&want.data).enumerate() {
                    assert!((g - c).abs() < 2e-4, "{label}, mask {}, pixel {i}: GPU {g}, CPU {c}", m.id);
                }
            }
        }
    }

    #[test]
    fn oversized_auxiliary_binding_skips_band_preparation() {
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let src = Arc::new(Rgb32f::from_fn(512, 343, |_, _| [0.2; 3]));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.grain.amount = 25.;
        let req = RenderRequest::fit(512, 343);
        let before = BAND_PREPARATIONS.get();
        crate::inject_fault(crate::Fault::Limit(1 << 20));
        let result = crate::try_render(&src, &info, &s, &req, None);
        assert!(matches!(result, Err(crate::Fallback::Failed(ref why)) if why.contains("exceeds")), "{:?}", result.err());
        assert_eq!(BAND_PREPARATIONS.get(), before);
        s.grain.amount = 0.;
        crate::inject_fault(crate::Fault::Limit(1 << 20));
        assert!(crate::try_render(&src, &info, &s, &req, None).is_ok());
        assert_eq!(BAND_PREPARATIONS.get(), before + 1);
    }

    #[test]
    fn failed_band_upload_drops_staged_copies() {
        // (the injected out-of-memory failure trims the shared buffer pool)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                BAND_UPLOAD_FAIL_AT.set(None);
                BAND_STAGING_USAGE.set(None);
            }
        }
        let _reset = Reset;
        let src = Arc::new(Rgb32f::from_fn(512, 343, |_, _| [0.2; 3]));
        let info = SourceInfo::default();
        let s = DevelopSettings::default();
        let req = RenderRequest::fit(512, 343);
        let live_before = BAND_STAGING_LIVE.get();
        let dropped_before = BAND_STAGING_DROPPED.get();
        BAND_STAGING_USAGE.set(None);
        BAND_UPLOAD_FAIL_AT.set(Some(1));
        crate::inject_fault(crate::Fault::Limit(1 << 20));
        let result = crate::try_render(&src, &info, &s, &req, None);
        assert!(matches!(result, Err(crate::Fallback::Failed(ref why)) if why.contains("out of device memory")), "{:?}", result.err());
        assert_eq!(BAND_STAGING_LIVE.get(), live_before, "no staged band buffer stays live");
        assert_eq!(BAND_STAGING_DROPPED.get(), dropped_before + 1, "first upload dropped unsubmitted");
        assert_eq!(
            BAND_STAGING_USAGE.get(),
            Some(wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC),
            "staging buffer must be directly mappable so unmap does not queue a hidden init copy"
        );
        BAND_UPLOAD_FAIL_AT.set(None);
        crate::inject_fault(crate::Fault::Limit(1 << 20));
        assert!(crate::try_render(&src, &info, &s, &req, None).is_ok());
        assert_eq!(BAND_STAGING_LIVE.get(), live_before, "successful render releases staged band buffers");
    }

    #[test]
    fn packed_u16_readback_preserves_samples_and_checks_each_group() {
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let mut cx = Cx::new(gpu);
        // The largest case visits every U16 value. The small cases exercise single-pixel
        // output, both sides of a group boundary and the half-word at the end of odd images.
        for n in [1, 2, U16_PACK_PIXELS - 1, U16_PACK_PIXELS, U16_PACK_PIXELS + 1, 21847] {
            let expected: Vec<_> = (0..3 * n).map(|i| (i as u16).wrapping_mul(40503)).collect();
            let marked: Vec<_> = expected.iter().map(|&value| u32::from(value) | DEEP_WRITTEN).collect();
            let marked = gpu.upload(&marked);
            let actual = block_on(read_u16_samples(&mut cx, &marked, n, None)).expect("packed U16 readback");
            assert_eq!(actual, expected, "{n} pixels");
        }

        let n = U16_PACK_PIXELS + 1;
        let mut marked = vec![DEEP_WRITTEN; 3 * n];
        for sample in [0, 1, 4, 3 * n - 1] {
            marked[sample] = 0;
        }
        let marked = gpu.upload(&marked);
        assert!(block_on(read_u16_samples(&mut cx, &marked, n, None)).is_none());
        let failure = crate::ctx::take_failure().expect("missing finish markers");
        assert_eq!(failure.kind, FailKind::Incomplete);
        assert!(failure.reason.contains(&format!("3 of {n} pixels unwritten")), "{}", failure.reason);

        let marked = gpu.upload(&vec![DEEP_WRITTEN; 3 * n]);
        for (first, missing) in [(0, 1), (1, U16_PACK_PIXELS)] {
            let packed = cx.zeroed((3 * n).div_ceil(2) + n.div_ceil(U16_PACK_PIXELS));
            // Dispatch one group of valid black. Only the completion words distinguish its
            // payload from the cleared samples of the skipped group.
            cx.run("pack_u16", &[n as u32, first], &[Some(&marked), Some(&packed)], [1, 1, 1]);
            assert!(block_on(read_packed_u16(&mut cx, &packed, n, None)).is_none());
            let failure = crate::ctx::take_failure().expect("missing pack group");
            assert_eq!(failure.kind, FailKind::Incomplete);
            assert!(failure.reason.contains(&format!("{missing} of {n} pixels unwritten")), "{}", failure.reason);
        }
    }

    #[test]
    fn missing_final_storage_band_invalidates_the_whole_render() {
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        // 1 MiB fits 170 RGB rows. Two complete bands precede the last three rows.
        let _limit = crate::ctx::LimitOverride::new(1 << 20);
        let src = Arc::new(Rgb32f::from_fn(512, 343, |_, _| [0.2; 3]));
        let black = Arc::new(Rgb32f::filled(512, 343, [0.0; 3]));
        let info = SourceInfo::default();
        let s = DevelopSettings::default();
        let mut req = RenderRequest::fit(512, 343);
        for depth in [OutputDepth::U8, OutputDepth::U16, OutputDepth::F32Linear, OutputDepth::F32Hdr] {
            req.depth = depth;
            let sdr_deep = matches!(depth, OutputDepth::U16 | OutputDepth::F32Linear);
            let src = if sdr_deep { &black } else { &src };
            crate::inject_fault(crate::Fault::DropWork);
            let result = crate::try_render(src, &info, &s, &req, None);
            crate::reset_failures();
            assert!(
                matches!(result, Err(crate::Fallback::Failed(ref why)) if why.contains("1536 of 1536 pixels unwritten in rows 340..343 of the 512×343 image")),
                "{:?}",
                result.err()
            );
            let rendered = crate::try_render(src, &info, &s, &req, None).expect("complete bands are accepted");
            if sdr_deep {
                assert!(rendered.image.data.iter().all(|&px| px == [0, 0, 0, 255]), "written black pixels at {depth:?}");
            }
        }
    }

    // Comparing whole renders alone would also pass if every edit fell back to the CPU.
    #[test]
    fn lens_blur_keeps_rgb_on_device_and_replays_unsupported_masks_from_the_original() {
        use lightcraft_develop::{FocusShape, Mask, MaskComponent, MaskOp, MaskShape};
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            lightcraft_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let mut cx = Cx::new(gpu);
        // At this width the coarsest cells need the cooperative gather kernel.
        let (w, h) = (2061, 91);
        let src = Rgb32f::from_fn(w, h, |x, y| if (x + y) % 2 == 0 { [0.8; 3] } else { [0.1; 3] });
        let mut s = DevelopSettings::default();
        s.lens_blur.enabled = true;
        s.lens_blur.shape = FocusShape::Round;
        s.lens_blur.amount = 100.0;
        let run = |cx: &mut Cx<'_>, s: &DevelopSettings| {
            let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), s, &RenderRequest::fit(w, h));
            device_lens_blur(cx, gpu.upload(rgb_words(&src)), &plan, None)
        };
        let blurred = run(&mut cx, &s).ok().expect("fixed focus runs on the GPU");
        let actual = block_on(cx.read_rgb(&blurred, w, h));
        let mut expected = src.clone();
        let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h));
        lightcraft_pipeline::lens_blur::apply(&mut expected, &s, &plan.frame, plan.px_per_long, None);
        assert_ne!(expected.data, src.data);
        assert_eq!(actual.data.len(), expected.data.len());
        for (a, b) in rgb_words(&actual).iter().zip(rgb_words(&expected)) {
            assert!((a - b).abs() < 1e-4, "linear RGB mismatch: {a} vs {b}");
        }

        // At a small radius RGB fits this limit, but the four-channel cell sums do not.
        s.lens_blur.amount = 5.0;
        {
            let _limit = crate::ctx::LimitOverride::new((w * h * 12) as u64);
            let original = run(&mut cx, &s).err().expect("the grid exceeds the device limit");
            assert!(!crate::ctx::failed(), "preflight should leave the device usable");
            assert_eq!(block_on(cx.read_rgb(&original, w, h)).data, src.data);
        }

        let shape = MaskShape::LuminanceRange { lo: 0.2, hi: 0.8, lo_feather: 0.1, hi_feather: 0.1 };
        let mut mask = Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], ..Mask::default() };
        mask.adjust.lens_blur = 50.0;
        let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h));
        assert!(!lightcraft_pipeline::lens_blur::needs_image(&plan, None), "a fixed focus needs no image");
        s.masks.push(mask);
        let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h));
        assert!(lightcraft_pipeline::lens_blur::needs_image(&plan, None), "a luminance range needs the image before any pass runs");
        let original = run(&mut cx, &s).err().expect("the range mask needs the blurred RGB");
        assert_eq!(block_on(cx.read_rgb(&original, w, h)).data, src.data);
    }

    #[test]
    fn profile_texture_corrects_each_channel_and_bins_srgb_from_the_proxy() {
        use lightcraft_color::transfer::{linear_to_srgb, srgb_to_linear};

        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            return lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let matrix = lightcraft_color::DISPLAY_P3.to_space(&lightcraft_color::SRGB).to_f32();
        let curves: [[u8; 256]; 3] =
            std::array::from_fn(|c| std::array::from_fn(|i| (srgb_to_linear(i as f32 / 255.0).powf(1.0 / [1.2, 2.2, 3.0][c]) * 255.0).round() as u8));
        let table: Vec<_> =
            (0..256).map(|i| srgb_to_linear(i as f32 / 255.0)).chain((0..4096).map(|i| linear_to_srgb((i as f32 / 4095.0).powi(4)))).collect();
        let correction = DisplayCorrection { id: 1, matrix: matrix.map(|[r, g, b]| [r, g, b, 0.0]), srgb_tables: &table, curves: Some(&curves) };
        let swatches = [[0, 0, 0, 255], [255, 255, 255, 255], [100, 100, 100, 255], [17, 4, 2, 255], [0, 255, 0, 255], [72, 185, 106, 255]];
        for w in [9, 64] {
            let proxy = Rgba8::from_fn(w, 7, |x, y| swatches[(x + y) % swatches.len()]);
            let expected_srgb = Rgba8::from_fn(w, 7, |x, y| {
                let [r, g, b, a] = proxy.get(x, y);
                let [r, g, b] = [r, g, b].map(|v| srgb_to_linear(f32::from(v) / 255.0));
                let [r, g, b] = matrix.map(|[mr, mg, mb]| (linear_to_srgb((mr * r + mg * g + mb * b).clamp(0.0, 1.0)) * 255.0).round() as u8);
                [r, g, b, a]
            });
            let expected_texture = Rgba8::from_fn(w, 7, |x, y| {
                let [r, g, b, a] = proxy.get(x, y);
                [curves[0][usize::from(r)], curves[1][usize::from(g)], curves[2][usize::from(b)], a]
            });
            let out = gpu.upload(&proxy.data);
            let (frame, h) = block_on(to_texture(&mut Cx::new(gpu), &out, w, 7, Some(&correction))).expect("a small profiled frame");
            let actual = crate::read_texture(&gpu.device, &gpu.queue, &frame.texture, frame.width, frame.height).unwrap();
            assert_eq!(actual.data, expected_texture.data);
            assert_eq!(h, Histogram::of_srgb8(&expected_srgb));
            assert_ne!(h, Histogram::of_srgb8(&expected_texture));
        }
    }

    #[test]
    fn display_rejects_an_unwritten_pixel_outside_the_histogram_grid() {
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else { return lightcraft_testkit::skip!(Gpu, "no GPU adapter") };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (1001, 1001);
        let mut pixels = vec![u32::from_le_bytes([32, 64, 128, 255]); w * h];
        // A frame over one megapixel is sampled every other row and column, skipping (1, 1).
        pixels[w + 1] = 0;
        let out = gpu.upload(&pixels);
        assert!(block_on(to_texture(&mut Cx::new(gpu), &out, w, h, None)).is_none());
        assert_eq!(crate::ctx::take_failure().map(|f| f.kind), Some(FailKind::Incomplete));
    }

    /// Two exports side by side: each band plan leaves room for the other render, so the two together
    /// stay within the free memory they both measured.
    #[test]
    fn band_budget_leaves_room_for_every_render_on_the_device() {
        let (free, pooled) = (3000u64 << 20, 200u64 << 20);
        let alone = band_budget_from(free, pooled, 1);
        assert_eq!(alone, (3200usize << 20) - VRAM_RESERVE as usize);
        assert_eq!(band_budget_from(free, pooled, 0), alone, "the render itself is always counted");
        let two = band_budget_from(free, pooled, 2);
        assert_eq!(two, alone - VRAM_RESERVE as usize);
        assert_eq!(band_budget_from(100 << 20, 0, 3), 0, "nothing left: no band fits, the CPU runs the step");
        use std::sync::atomic::{AtomicUsize, Ordering};
        let count = AtomicUsize::new(0);
        {
            let _a = InFlight::new(&count);
            let _b = InFlight::new(&count);
            assert_eq!(count.load(Ordering::Relaxed), 2);
        }
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn coverage_mask_matches_per_pixel_decision() {
        use lightcraft_develop::{EmbeddedLens, EmbeddedWarp};
        let lens = EmbeddedLens {
            warp: Some(EmbeddedWarp {
                planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002]; 3],
                center: lightcraft_geom::Point::new(0.52, 0.48),
                radius: 0.6,
            }),
            vignette: None,
            stages: Default::default(),
            source: Default::default(),
        };
        let mut s = DevelopSettings::default();
        s.optics.lens_profile = true;
        s.optics.distortion = -40.0;
        s.geometry.horizontal = -15.0;
        s.geometry.rotate = 3.0;
        for orientation in [Orientation::Normal, Orientation::Rotate270] {
            s.orientation = orientation;
            let f = lightcraft_pipeline::geometry::Frame::with_lens(900, 600, &s, true, Some(&lens));
            let wp = f.warp.as_ref().expect("warp");
            // widths that do and don't fill the last word; heights that do and don't fill the last band
            for (w, h) in [f.fit(700, 700), (333, 221), (64, 16), (1, 1)] {
                let o2t = f.out_to_oriented(w, h);
                let mask = coverage_mask(wp, &o2t, w, h);
                let words = w.div_ceil(32);
                assert_eq!(mask.len(), words * h);
                for y in 0..h {
                    for x in 0..w {
                        let bit = mask[y * words + x / 32] >> (x % 32) & 1 == 1;
                        assert_eq!(bit, wp.covers(&o2t, x, y), "{orientation:?} {w}x{h}: pixel {x},{y}");
                    }
                    let pad = mask[y * words + words - 1] >> (w % 32);
                    assert!(w.is_multiple_of(32) || pad == 0, "padding bits set");
                }
            }
        }
    }

    /// The perspective horizon in view: its denominator is exactly 0 on output row 75 (clamped to 1e-300) and
    /// changes sign there, so the blocks around it are undecided (clamp, and division by a range that may hold
    /// zero) and are decided per pixel, while blocks clear of it are filled at once.
    #[test]
    fn coverage_mask_with_the_horizon_in_view() {
        use lightcraft_geom::{Affine, Homography};
        let (w, h) = (900, 600);
        let mut wp = lightcraft_pipeline::optics::Warp::identity(w as f64, h as f64);
        // centred coordinates: v = (y − 300) / 450, denominator 2·v + m8, exactly 0 at y = 75.5
        let m8 = -((75.5 - 300.0) / 450.0 * 2.0);
        wp.persp_inv = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, m8]);
        wp.persp = wp.persp_inv.inverse().expect("invertible");
        let o2t = Affine::IDENTITY;
        assert_eq!(wp.block_coverage(&o2t, 0, 32, 64, 80), None, "the block holding the horizon");
        assert_eq!(wp.block_coverage(&o2t, 0, 32, 0, 16), Some(false), "beyond the horizon");
        assert_eq!(wp.block_coverage(&o2t, 448, 480, 288, 304), Some(true), "the centre");
        let mask = coverage_mask(&wp, &o2t, w, h);
        let words = w.div_ceil(32);
        let mut covered = 0;
        for y in 0..h {
            for x in 0..w {
                let bit = mask[y * words + x / 32] >> (x % 32) & 1 == 1;
                assert_eq!(bit, wp.covers(&o2t, x, y), "pixel {x},{y}");
                covered += bit as usize;
            }
        }
        assert!(covered > 0 && covered < w * h, "{covered} px covered");
    }

    /// The blur against `lightcraft_raster::blur::gaussian`: widths that do and don't fill the last
    /// workgroup, windows wider than the image, 1, 2 (as two planes) and 3 channels, and the transposed
    /// path of wide radii (sizes that don't fill the 16×16 transpose tiles, tall and wide).
    #[test]
    fn gaussian_matches_cpu() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use lightcraft_raster::blur;
        let Some(gpu) = crate::device() else { return };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let v = |x: usize, y: usize, c: usize| ((x * 7 + y * 13 + c * 5) % 17) as f32 / 16.0 + if x % 61 < 3 { 2.0 } else { 0.0 };
        for (w, h) in [(1000, 5), (257, 3), (5, 4), (1, 9), (300, 70), (70, 300)] {
            for sigma in [0.8f32, 2.0, 4.5, 30.0, 250.0, 1000.0] {
                let planes: Vec<Plane> = (0..3).map(|c| Plane::from_fn(w, h, |x, y| v(x, y, c))).collect();
                let want: Vec<Plane> = planes.iter().map(|p| blur::gaussian(p, sigma)).collect();
                for nc in [1, 2, 3] {
                    let words: Vec<f32> = (0..w * h).flat_map(|i| (0..nc).map(move |c| (i, c))).map(|(i, c)| planes[c].data[i]).collect();
                    let mut cx = Cx::new(gpu);
                    let src = gpu.upload(&words);
                    let out = gaussian(&mut cx, &src, w, h, nc, sigma);
                    let got: Vec<f32> = block_on(cx.read(&out, w * h * nc));
                    for (i, g) in got.iter().enumerate() {
                        let want = want[i % nc].data[i / nc];
                        assert!((g - want).abs() < 1e-5 * (1.0 + sigma / 10.0), "{w}×{h} nc={nc} sigma={sigma}: word {i} {g} vs {want}");
                    }
                    // blurring a buffer in place gives the same words
                    let owned = gaussian_owned(&mut cx, gpu.upload(&words), w, h, nc, sigma);
                    assert!(block_on(cx.read::<f32>(&owned, w * h * nc)) == got, "{w}×{h} nc={nc} sigma={sigma}: in place");
                }
            }
        }
    }

    /// Kernel timings on a 24 MP plane: `cargo test --release -p lightcraft-gpu -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_kernels() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else { return };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (6000, 4000);
        eprintln!("{} ({:?})", gpu.info.name, gpu.info.backend);
        let src = gpu.upload(&vec![0.5f32; w * h * 3]);
        let time = |name: &str, f: &mut dyn FnMut(&mut Cx<'_>)| {
            let mut best = f64::MAX;
            for _ in 0..5 {
                let mut cx = Cx::new(gpu);
                cx.sync();
                let t = std::time::Instant::now();
                f(&mut cx);
                cx.sync();
                best = best.min(t.elapsed().as_secs_f64() * 1e3);
            }
            // a failed render records no more work (and the failure sticks to this thread): a
            // timing after one would measure nothing
            match crate::ctx::take_failure() {
                Some(f) => eprintln!("{name:<40} failed: {}", f.reason),
                None => eprintln!("{name:<40} {best:.1} ms"),
            }
        };
        for nc in [1, 2, 3] {
            let out = gpu.buffer(w * h * nc);
            // noise reduction's radii, Texture's and Dehaze's at 6000 px
            for r in [2, 8, 16, 32, 64, 120, 500, 2000] {
                for (k, horizontal) in [("box_h", true), ("box_v", false)] {
                    // (a wider `box_h` alone runs seconds on an iGPU, long enough for the driver to
                    // reset the device: what `gaussian`'s transposed passes avoid)
                    if horizontal && r > 120 {
                        continue;
                    }
                    time(&format!("{k} nc={nc} r={r}"), &mut |cx| box_pass(cx, horizontal, &src, &out, (w, h), nc, r));
                }
            }
            let t = gpu.buffer(w * h * nc);
            time(&format!("transpose nc={nc}"), &mut |cx| transpose(cx, &src, &t, (w, h), nc));
        }
        // sigma 120 is Dehaze at 6000 px
        for nc in [1, 3] {
            for sigma in [2.0f32, 8.0, 16.0, 32.0, 120.0, 500.0] {
                time(&format!("gaussian nc={nc} sigma={sigma}"), &mut |cx| drop(gaussian(cx, &src, w, h, nc, sigma)));
            }
        }
        time("gaussian nc=2 sigma=2", &mut |cx| drop(gaussian(cx, &src, w, h, 2, 2.0)));
        time("gaussian nc=3 sigma=4.5 (colour NR)", &mut |cx| drop(gaussian(cx, &src, w, h, 3, 4.5)));
        time("map log_lum", &mut |cx| {
            let o = cx.gpu.buffer(w * h);
            map(cx, "log_lum_k", w * h, &[], [Some(&src), None, None], &o);
        });
        time("guided sigma=1.75", &mut |cx| drop(guided(cx, &src, w, h, 1.75, 0.01)));
    }

    /// The tiled median kernels select exactly what the CPU's sorted window does: edge tiles,
    /// planes smaller than a tile or a window, every radius and many ties.
    #[test]
    fn median_matches_cpu_bit_for_bit() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else { return lightcraft_testkit::skip!(Gpu, "no GPU adapter") };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let mut seed = 0x9e37_79b9_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for (w, h) in [(1, 1), (2, 3), (5, 70), (70, 5), (63, 65), (130, 67), (200, 129)] {
            // a coarse level set gives ties; a smooth ramp and fine noise give distinct values
            let mut p = Plane::new(w, h);
            for (i, o) in p.data.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                *o = match (next() % 3, next()) {
                    (0, v) => (v % 7) as f32 * 0.5 - 2.0,
                    (1, v) => (x + 2 * y) as f32 * 0.01 + (v % 100) as f32 * 1e-4,
                    (_, v) => (v % 10_000) as f32 * 1e-3 - 5.0,
                };
            }
            let src = gpu.upload(&p.data);
            for r in 1..=local::BASE_DETAIL_MAX {
                let mut cx = Cx::new(gpu);
                let out = median_hv(&mut cx, &src, w, h, r);
                let got: Vec<f32> = block_on(cx.read(&out, w * h));
                let want = local::median_hv(&p, r);
                let bad = got.iter().zip(&want.data).position(|(g, c)| g.to_bits() != c.to_bits());
                assert!(bad.is_none(), "{w}×{h} r={r}: pixel {bad:?}");
            }
        }
    }

    /// Highlights/shadows base timings on the #3460 frame size:
    /// `cargo test --release -p lightcraft-gpu bench_tone_base -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_tone_base() {
        let Some(gpu) = crate::device() else { return eprintln!("no gpu: {:?}", crate::unavailable_reason()) };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (6960, 4640);
        let r = local::base_detail_radius(w as f64);
        eprintln!("{} ({:?}) r={r}", gpu.info.name, gpu.info.backend);
        let l: Vec<f32> = (0..w * h).map(|i: usize| ((i.wrapping_mul(2_654_435_761)) % 1000) as f32 / 250.0 - 6.0).collect();
        let src = gpu.upload(&l);
        let time = |name: &str, f: &mut dyn FnMut(&mut Cx<'_>)| {
            let mut ts = Vec::new();
            for _ in 0..9 {
                let mut cx = Cx::new(gpu);
                cx.sync();
                let t = std::time::Instant::now();
                f(&mut cx);
                cx.sync();
                ts.push(t.elapsed().as_secs_f64() * 1e3);
            }
            ts.sort_by(f64::total_cmp);
            eprintln!("{name:<40} min {:.1} ms  median {:.1} ms", ts[0], ts[4]);
        };
        let sigma = 0.015 * w as f32;
        time("median_hv", &mut |cx| drop(median_hv(cx, &src, w, h, r)));
        time("detail_free", &mut |cx| drop(detail_free(cx, &src, w, h, r)));
        time("guided_fast", &mut |cx| drop(guided_fast(cx, &src, w, h, sigma, local::BASE_EPS)));
        time("tone_base", &mut |cx| drop(tone_base(cx, &src, w, h, sigma, r, true)));
    }

    /// The device scores Remove's candidate sources like the CPU and picks the same one.
    #[test]
    fn auto_source_picks_the_cpu_candidate() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            return;
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let img = lightcraft_scenes::demo_library()[3].render(640, 427);
        let buf = gpu.upload(rgb_words(&img));
        let mut differ = Vec::new();
        for (tx, ty, r) in [(25.6, 213.0, 19.2), (320.0, 192.0, 19.2), (100.0, 50.0, 12.0), (600.0, 400.0, 25.0), (320.0, 213.0, 6.0)] {
            let mut cx = Cx::new(gpu);
            let g = block_on(auto_source(&mut cx, &buf, img.width, img.height, (tx, ty), r));
            let c = lightcraft_pipeline::spots::auto_source(&img, (tx, ty), r);
            if g != c {
                differ.push(((tx, ty, r), g, c));
            }
        }
        assert!(differ.is_empty(), "(target, gpu, cpu): {differ:?}");
    }

    #[test]
    fn orient_map_matches_image_oriented() {
        use Orientation::*;
        let img = Rgb32f::from_fn(5, 3, |x, y| [x as f32, y as f32, 0.0]);
        for o in [Normal, Rotate90, Rotate180, Rotate270, FlipH, Transverse, FlipV, Transpose] {
            let r = img.oriented(o);
            let m = orient_map(o, 5, 3);
            for y in 0..r.height {
                for x in 0..r.width {
                    let (x, y) = (x as i32, y as i32);
                    let (sx, sy) = (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                    assert_eq!(r.get(x as usize, y as usize), img.get(sx as usize, sy as usize), "{o:?} at {x},{y}");
                }
            }
        }
    }
}
