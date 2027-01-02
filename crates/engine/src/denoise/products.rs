use rayon::prelude::*;

use super::builtin::{BuiltinModel, builtin_marker};
use super::model::{Loader, Model, ModelSlot, RunOn, STACK};
use super::settings::EXT;
use super::{
    Arc, AtomicBool, AtomicUsize, ByteReader, Condvar, Control, DenoiserManifest, DevelopSettings, Domain, HashSet, Hasher128, Layout, LinearSpace,
    Mutex, OnceLock, Ordering, Params, Path, PathBuf, Photo, PoisonError, RunError, Source, SystemTime, denoise_bayer, denoise_linear_rgb, product,
};

/// Most bytes of a raw file read for a denoise product.
const MAX_RAW_BYTES: u64 = 8 << 30;
/// Samples at or above this (white = 1) are clipped: the model leaves them as the camera recorded them.
const CLIP: f32 = 0.99;

/// An installed model and the shared slot used by jobs for this installation.
#[derive(Clone)]
pub(crate) struct Active {
    pub id: String,
    pub manifest: DenoiserManifest,
    pub onnx: PathBuf,
    pub fingerprint: String,
    pub model: ModelSlot,
    pub(super) file_stamp: Option<(u64, SystemTime)>,
}

impl Active {
    pub(super) fn pin(&self) -> super::DenoiseModelPin {
        super::DenoiseModelPin { id: self.id.clone(), version: self.manifest.version.clone(), sha256: self.manifest.sha256.clone() }
    }

    /// Whether the model denoises the picture after its demosaic.
    pub(super) fn demosaiced(&self) -> bool {
        self.manifest.domain == Domain::LinearRgb
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// products

/// The photos whose files can be denoised at all: raw files developed from their sensor data and read from disk.
pub(crate) fn eligible(p: &Photo) -> bool {
    p.develops_raw() && matches!(p.source, Source::File { .. }) && !p.deleted
}

/// The Hot Pixel Limit a product of a photo developed with `settings` is made with: `Some` when Remove Hot Pixels is on,
/// so the denoised picture starts from the same mosaic as the plain one (#5650).
pub(crate) fn hot_pixel_share(settings: &DevelopSettings) -> Option<f64> {
    settings.removes_hot_pixels().then(crate::files::hot_pixel_limit)
}

/// A product's name: what it was made from and with (`hot_pixels` from [`hot_pixel_share`]; a product made without
/// Remove Hot Pixels keeps the name it had before the step was part of it).
pub(crate) fn product_key(fingerprint: &str, p: &Photo, hot_pixels: Option<f64>) -> String {
    let mut h = Hasher128::new();
    h.str("lcdn").u64(u64::from(product::ALGORITHM)).str(fingerprint).str(&crate::media::content_key(p));
    if let Some(share) = hot_pixels {
        h.str("hot pixels").u64(share.to_bits());
    }
    h.finish().to_string()
}

pub(crate) fn product_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.{EXT}"))
}

/// The `.lcdn` files in `dir`: path, size, last change.
pub(super) fn products_in(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == EXT))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (e.path(), m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
        })
        .collect()
}

/// Make sure only one thread writes a product at a time: a second one waits, then finds it made.
fn making() -> &'static (Mutex<HashSet<PathBuf>>, Condvar) {
    static MAKING: OnceLock<(Mutex<HashSet<PathBuf>>, Condvar)> = OnceLock::new();
    MAKING.get_or_init(|| (Mutex::new(HashSet::new()), Condvar::new()))
}

struct Slot(PathBuf);

impl Slot {
    fn enter(path: &Path) -> Slot {
        let (set, cv) = making();
        let mut g = set.lock().unwrap_or_else(PoisonError::into_inner);
        while g.contains(path) {
            g = cv.wait(g).unwrap_or_else(PoisonError::into_inner);
        }
        g.insert(path.to_path_buf());
        Slot(path.to_path_buf())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let (set, cv) = making();
        set.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
        cv.notify_all();
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// making a product

/// Everything a thread needs to make one product, detached from the session.
#[derive(Clone)]
pub(crate) struct JobSpec {
    /// The original file.
    pub path: String,
    pub read: Option<ByteReader>,
    pub product: PathBuf,
    pub key: String,
    pub manifest: DenoiserManifest,
    pub onnx: PathBuf,
    pub model: ModelSlot,
    pub loader: Loader,
    pub warm_model: Arc<super::model::WarmModel>,
    /// Tiles run at once.
    pub parallel: usize,
    /// Where the model runs (the setting).
    pub run_on: RunOn,
    /// Replace the raw's single outlier photosites first, with this Hot Pixel Limit ([`hot_pixel_share`]).
    pub hot_pixels: Option<f64>,
}

/// Why a product was not made.
#[derive(Debug, PartialEq)]
pub(crate) enum MakeError {
    /// Denoise does not apply to this file (its sensor layout, or no sensor data): nothing is wrong.
    Unsupported(String),
    Failed(String),
    Cancelled,
}

impl From<RunError> for MakeError {
    fn from(e: RunError) -> Self {
        match e {
            RunError::Cancelled => MakeError::Cancelled,
            other => MakeError::Failed(other.to_string()),
        }
    }
}

/// Progress and cancel of a running job.
#[derive(Default)]
pub(crate) struct Progress {
    pub(super) done: AtomicUsize,
    pub(super) total: AtomicUsize,
    /// Whether the job uses the built-in denoiser's processor-only X-Trans path, once the file's headers told.
    pub(super) is_xtrans: OnceLock<bool>,
    cancel: AtomicBool,
}

impl Progress {
    /// Ask the job to stop at the next tile.
    pub(crate) fn cancel_now(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The loaded model, loading it first when it is not (kept for the next photo).
pub(super) fn loaded(spec: &JobSpec) -> Result<Arc<dyn Model>, MakeError> {
    if spec.manifest.id == lightcraft_denoise::builtin::ID {
        return Ok(Arc::new(BuiltinModel::new(&builtin_marker(&spec.onnx))));
    }
    if let Some(m) = spec.model.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        return Ok(m);
    }
    if let Some(expected) = &spec.manifest.sha256 {
        let hash =
            lightcraft_denoise::hash::sha256_file(&spec.onnx).map_err(|e| MakeError::Failed(format!("could not verify denoise model: {e}")))?;
        if hash != *expected {
            return Err(MakeError::Failed("the installed denoise model no longer matches its recorded SHA-256".into()));
        }
    }
    let m = (spec.loader)(&spec.onnx, &spec.manifest).map_err(|e| MakeError::Failed(format!("the denoise model could not be loaded: {e}")))?;
    spec.warm_model.keep(&spec.model, m.clone());
    Ok(m)
}

/// The cell `[(0,0), (1,0), (0,1), (1,1)]` colours of a Bayer mosaic and so its layout.
fn layout_of(cfa: &lightcraft_raw::Cfa) -> Option<Layout> {
    Layout::from_cell([cfa.color_at(0, 0), cfa.color_at(1, 0), cfa.color_at(0, 1), cfa.color_at(1, 1)])
}

struct LinearRec2020Transform {
    inv_matrix: lightcraft_color::Mat3,
    wb: [f32; 3],
}

enum DenoiseInput {
    Bayer {
        mosaic: lightcraft_raw::Normalized,
        layout: Layout,
    },
    LinearRgb {
        camera_rgb: lightcraft_raster::Rgb32f,
        color_transform: Option<LinearRec2020Transform>,
        /// `max(R, G, B)` per pixel in the camera's own domain, taken before the colour transform: which pixels the
        /// sensor clipped is not readable from the converted values the model sees.
        clip_from: Option<Vec<f32>>,
    },
}

/// Bytes the memory gate holds while a raw picture becomes a product, from the file's header, before anything is
/// allocated: the model's scratch, and the picture's own allocations at their peak.
///
/// For a Bayer model that is the mosaic and the tiles. For a linear-RGB model the demosaic's own needs (the samples the
/// decode stored, the normalised mosaic and the 12 B/px RGB it makes) and the tiles' (the model's input and the result
/// accumulator at 12 B/px each, its weights at 4 B/px and, for a converted input, the camera-domain clip map at 4 B/px) do
/// not overlap in time, but the RGB lives through both, so the larger of the two is reserved.
fn reservation(domain: Domain, space: LinearSpace, pixels: usize, cpp: usize, scratch: usize, parallel: usize) -> usize {
    let (tile_bytes, demosaic_bytes) = match domain {
        Domain::BayerToRgb => (20, 0),
        // while the demosaic runs, the samples the decode stored (up to 4 B each) sit beside the normalised mosaic (another
        // 4 B each) and the 12 B/px RGB it makes, plus the model's own scratch
        Domain::LinearRgb => (if space.is_default() { 28 } else { 32 }, 12 + cpp.saturating_mul(8)),
    };
    let tiles = pixels.saturating_mul(tile_bytes).saturating_add(scratch.saturating_mul(parallel));
    if demosaic_bytes == 0 {
        return tiles;
    }
    tiles.max(pixels.saturating_mul(demosaic_bytes).saturating_add(16 * 1024 * 1024))
}

/// Whether a colour filter is X-Trans, which the built-in denoiser cleans on the mosaic itself.
pub(crate) fn is_xtrans(cfa: &lightcraft_raw::Cfa) -> bool {
    let xtrans = lightcraft_raw::Cfa::xtrans();
    // the same layout, starting at any of its photosites
    let from = |dx: usize, dy: usize| (0..36).all(|i| cfa.color_at(i % 6, i / 6) == xtrans.color_at(i % 6 + dx, i / 6 + dy));
    (cfa.width, cfa.height, cfa.pattern.len()) == (6, 6, 36) && (0..36).any(|i| from(i % 6, i / 6))
}

/// The worker threads of one job, so a busy window's renders keep theirs.
fn job_pool(threads: usize) -> Result<rayon::ThreadPool, MakeError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .stack_size(STACK)
        .thread_name(|i| format!("denoise-{i}"))
        .build()
        .map_err(|e| MakeError::Failed(format!("could not start the worker threads: {e}")))
}

/// An X-Trans mosaic with what the built-in denoiser needs to know about it.
struct XTransMosaic {
    mosaic: lightcraft_raw::Normalized,
    cfa: lightcraft_raw::Cfa,
    pattern: lightcraft_denoise::xtrans::Pattern,
    noise: (f32, f32),
    /// The white balance the plain development demosaics with, as red and blue gains.
    gains: [f32; 3],
}

/// The X-Trans mosaic of `raw` and its noise.
fn xtrans_mosaic(raw: lightcraft_raw::RawImage, threads: usize) -> Result<XTransMosaic, MakeError> {
    use lightcraft_denoise::xtrans;
    let mosaic = raw.normalized().map_err(|e| MakeError::Failed(e.to_string()))?;
    let usable = |m: &[f32; 3]| m.iter().all(|v| v.is_finite() && (1.0 / 64.0..=64.0).contains(v));
    let neutral = raw.color.as_shot_neutral.map(|n| n.map(|v| 1.0 / v as f32));
    let wb = raw.wb_multipliers.filter(usable).or(neutral.filter(usable)).unwrap_or([1.0; 3]);
    drop(raw);
    let cfa = mosaic.cfa.clone().ok_or_else(|| MakeError::Unsupported("the raw file has no colour filter layout".into()))?;
    let pattern: xtrans::Pattern = std::array::from_fn(|y| std::array::from_fn(|x| cfa.color_at(x, y)));
    // (a photo that is clipped nearly all over, or tiny: there is nothing to go by, and an export goes on without)
    let noise = job_pool(threads)?
        .install(|| xtrans::measure_noise(&mosaic.data, mosaic.width, mosaic.height, &pattern))
        .ok_or_else(|| MakeError::Unsupported("the photo has too little unclipped picture to measure its noise".into()))?;
    Ok(XTransMosaic { mosaic, cfa, pattern, noise, gains: [wb[0] / wb[1], 1.0, wb[2] / wb[1]] })
}

/// The denoised camera RGB of an X-Trans raw: its mosaic cleaned by the built-in denoiser, then demosaiced as the plain
/// development does (white balanced, and back on the sensor's scale after it).
fn denoise_xtrans(x: XTransMosaic, threads: usize, ctl: &Control) -> Result<lightcraft_raster::Rgb32f, MakeError> {
    use lightcraft_denoise::xtrans;
    let XTransMosaic { mosaic: mut n, cfa, pattern, noise, gains } = x;
    job_pool(threads)?.install(|| {
        n.data = xtrans::denoise(&n.data, n.width, n.height, &pattern, noise, &xtrans::Params::default(), ctl)?;
        for (y, row) in n.data.chunks_exact_mut(n.width.max(1)).enumerate() {
            for (x, v) in row.iter_mut().enumerate() {
                *v *= gains.get(usize::from(cfa.color_at(x, y))).copied().unwrap_or(1.0);
            }
        }
        let mut rgb = lightcraft_raw::demosaic::demosaic(&n, lightcraft_raw::Method::Ahd);
        for p in &mut rgb.data {
            p[0] /= gains[0];
            p[2] /= gains[2];
        }
        Ok(rgb)
    })
}

/// The bytes of the file of `spec` and what its headers say. [`MakeError::Unsupported`] for a file the model does not
/// apply to: the headers tell, so nothing is decoded and no model is loaded for it.
fn read_raw(spec: &JobSpec) -> Result<(Vec<u8>, lightcraft_raw::RawInfo), MakeError> {
    let bytes = match &spec.read {
        Some(r) => r(&spec.path).map_err(MakeError::Failed)?,
        None => {
            // the file's size is held at the memory gate while it is read, as every decode does: a large file waits
            // for the memory in use to drain before its bytes are allocated
            let len = std::fs::metadata(&spec.path).map_or(0, |m| usize::try_from(m.len()).unwrap_or(usize::MAX));
            let _reading = crate::memory::work_gate().acquire(len);
            lightcraft_catalog::safe_file::read_regular(&spec.path, MAX_RAW_BYTES).map_err(|e| MakeError::Failed(format!("{}: {e}", spec.path)))?
        }
    };
    if lightcraft_raw::probe(&bytes).is_none() {
        return Err(MakeError::Unsupported("not a raw file".into()));
    }
    // headers only: how big the picture is decides what making it reserves, before it is allocated. (The headers of a few
    // formats are only complete once their samples are decoded, so the probe waits its turn at the memory gate too)
    let probed = {
        let _probing = crate::memory::work_gate().acquire(bytes.len().saturating_mul(4));
        lightcraft_raw::probe_info(&bytes)
    };
    let info = match probed {
        Ok(info) => info,
        Err(lightcraft_raw::RawError::Unsupported(why)) => return Err(MakeError::Unsupported(why)),
        Err(e) => return Err(MakeError::Failed(e.to_string())),
    };
    // what the file is decides whether a model takes it at all: the headers say so, and a model need not be loaded for a
    // file it cannot run on
    match spec.manifest.domain {
        Domain::BayerToRgb => {
            let builtin = spec.manifest.id == lightcraft_denoise::builtin::ID;
            if info.cpp == 1 && info.cfa.as_ref().is_some_and(is_xtrans) {
                if !builtin {
                    return Err(MakeError::Unsupported(
                        "this denoise model is for Bayer sensors and this photo is from an X-Trans one: choose the Built-in denoiser or a linear-RGB model for it"
                            .into(),
                    ));
                }
            } else if info.cpp != 1 || !info.cfa.as_ref().is_some_and(lightcraft_raw::Cfa::is_bayer) {
                return Err(MakeError::Unsupported(
                    if builtin {
                        "the Built-in denoiser takes only Bayer and X-Trans raw files (this one has another sensor layout or is already demosaiced)"
                    } else {
                        "only Bayer raw files can be denoised with a Bayer model (this one has another sensor layout or is already demosaiced)"
                    }
                    .into(),
                ));
            }
        }
        Domain::LinearRgb => {
            if info.cpp != 1 && info.cpp != 3 {
                return Err(MakeError::Unsupported("only raw files with 1 or 3 samples per pixel can be denoised".into()));
            }
        }
    }
    // every way of denoising has this limit: a larger picture is refused before its samples and its RGB are allocated
    if info.active_area.width.saturating_mul(info.active_area.height) > lightcraft_denoise::run::MAX_PIXELS {
        return Err(MakeError::Failed("the picture is too large for denoise".into()));
    }
    Ok((bytes, info))
}

/// The decoded raw of `spec`, without the photosites the plain development replaces (`files::load`), or the model keeps
/// them. That is before any demosaic, which would spread one over its neighbours.
fn decode_raw(spec: &JobSpec, bytes: Vec<u8>) -> Result<lightcraft_raw::RawImage, MakeError> {
    let mut raw = match lightcraft_raw::decode(&bytes) {
        Ok(r) => r,
        Err(lightcraft_raw::RawError::Unsupported(why)) => return Err(MakeError::Unsupported(why)),
        Err(e) => return Err(MakeError::Failed(e.to_string())),
    };
    if let Some(share) = spec.hot_pixels {
        raw.suppress_hot_pixels_with(share);
    }
    Ok(raw)
}

/// The normalised mosaic of a Bayer `raw`, and its layout.
fn bayer_mosaic(raw: lightcraft_raw::RawImage) -> Result<(lightcraft_raw::Normalized, Layout), MakeError> {
    let n = raw.normalized().map_err(|e| MakeError::Failed(e.to_string()))?;
    let layout =
        n.cfa.as_ref().and_then(layout_of).ok_or_else(|| MakeError::Unsupported("the colour filter layout is not a Bayer pattern".into()))?;
    Ok((n, layout))
}

/// The camera RGB of the whole active area of `raw`. Demosaiced white balanced and divided back, as the plain development
/// is: on the sensor's own scale the interpolation gives neutral edges coloured outlines, which no later white balance
/// takes out. What the plain development does after its demosaic (`OpcodeList3`, the crop, the pixels' shape) is left
/// for the load of the product to do.
fn balanced_demosaic(mut raw: lightcraft_raw::RawImage, wb: [f32; 3]) -> Result<lightcraft_raster::Rgb32f, MakeError> {
    raw.opcodes.list3 = Default::default();
    raw.crop = lightcraft_raw::Rect::new(0, 0, raw.active_area.width, raw.active_area.height);
    raw.pixel_aspect = 1.0;
    let (rgb, _) = raw
        .take_develop_balanced_masked(lightcraft_raw::Method::Ahd, wb, crate::files::HIGHLIGHT_CLIP)
        .map_err(|e| MakeError::Failed(e.to_string()))?;
    Ok(rgb)
}

/// Whether a product of `spec` could be made from its file, without loading the model or demosaicing.
/// [`MakeError::Unsupported`] for a file Denoise does not apply to.
pub(super) fn check_file(spec: &JobSpec) -> Result<(), MakeError> {
    let (bytes, _) = read_raw(spec)?;
    let _held = crate::memory::work_gate().acquire(bytes.len().saturating_mul(4));
    let raw = decode_raw(spec, bytes)?;
    match spec.manifest.domain {
        // (a photo with no noise to measure is exported without denoise, so the noise is measured here too)
        Domain::BayerToRgb if raw.cfa.as_ref().is_some_and(is_xtrans) => xtrans_mosaic(raw, spec.parallel).map(|_| ()),
        Domain::BayerToRgb => bayer_mosaic(raw).map(|_| ()),
        Domain::LinearRgb => raw.normalized().map(|_| ()).map_err(|e| MakeError::Failed(e.to_string())),
    }
}

/// Make the product of `spec` unless it is there: decode the photo, run the model over its mosaic, write the result.
/// `Ok(true)` when it was made now, `Ok(false)` when it already existed.
pub(crate) fn make_product(spec: &JobSpec, progress: Option<&Progress>) -> Result<bool, MakeError> {
    let _slot = Slot::enter(&spec.product);
    if product::is_current(&spec.product, &spec.key) {
        return Ok(false);
    }
    let began = web_time::Instant::now();
    let cancelled = || progress.is_some_and(|p| p.cancel.load(Ordering::Relaxed));
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let (bytes, info) = read_raw(spec)?;
    // the built-in denoiser cleans an X-Trans mosaic itself, on the processor; a linear-RGB model takes it demosaiced
    let on_mosaic = spec.manifest.domain == Domain::BayerToRgb && info.cfa.as_ref().is_some_and(is_xtrans);
    if let Some(p) = progress {
        let _ = p.is_xtrans.set(on_mosaic);
    }
    let report = |done: usize, total: usize| {
        if let Some(p) = progress {
            p.total.store(total, Ordering::Relaxed);
            p.done.store(done, Ordering::Relaxed);
        }
    };
    let ctl = Control { cancel: progress.map(|p| &p.cancel), progress: Some(&report) };
    let pixels = info.active_area.width.saturating_mul(info.active_area.height);
    if on_mosaic {
        // the mosaic, its working copies and the RGB picture
        let _held = crate::memory::work_gate().acquire(pixels.saturating_mul(40).max(bytes.len().saturating_mul(4)));
        if cancelled() {
            return Err(MakeError::Cancelled);
        }
        let mosaic = xtrans_mosaic(decode_raw(spec, bytes)?, spec.parallel)?;
        if cancelled() {
            return Err(MakeError::Cancelled);
        }
        let rgb = denoise_xtrans(mosaic, spec.parallel, &ctl)?;
        if cancelled() {
            return Err(MakeError::Cancelled);
        }
        product::write(&spec.product, &rgb, &spec.key).map_err(|e| MakeError::Failed(format!("could not save the denoised picture: {e}")))?;
        return Ok(true);
    }
    let model = loaded(spec)?;
    // Packed input, returned RGB and the preceding group's RGB overlap while tiles run.
    let scratch =
        model.bytes_per_tile().saturating_add(128usize.saturating_mul(spec.manifest.tile as usize).saturating_mul(spec.manifest.tile as usize));
    let (_, budget) = crate::memory::work_gate().usage();
    let parallel = spec.parallel.clamp(1, 4).min((budget / scratch.max(1)).max(1));
    // one reservation for the whole making, taken before the first allocation: the samples the decode leaves and the RGB
    // the demosaic makes are charged from the moment they exist, never held uncharged while the model loads or the tiles
    // wait for their turn
    let reserved = reservation(spec.manifest.domain, spec.manifest.space, pixels, info.cpp, scratch, parallel);
    let _held = crate::memory::work_gate().acquire(reserved.max(bytes.len().saturating_mul(4)));
    // the wait for room can be long, and a job the user has given up on does not decode a picture for nothing
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let read = began.elapsed();
    let demosaic_started = web_time::Instant::now();
    let input = {
        let raw = decode_raw(spec, bytes)?;
        match spec.manifest.domain {
            Domain::BayerToRgb => {
                let (mosaic, layout) = bayer_mosaic(raw)?;
                DenoiseInput::Bayer { mosaic, layout }
            }
            Domain::LinearRgb => {
                let (matrix, wb) = lightcraft_raw::color::camera_to_rec2020(&raw, lightcraft_raw::color::as_shot_white_xy(&raw));
                let color_transform_info = match spec.manifest.space {
                    LinearSpace::CameraRgb => None,
                    LinearSpace::LinRec2020 => {
                        if wb.iter().any(|&w| !w.is_finite() || w <= 0.0) {
                            return Err(MakeError::Failed("invalid camera white balance multipliers".into()));
                        }
                        let inv_matrix = matrix.inverse().ok_or_else(|| MakeError::Failed("camera color matrix is not invertible".into()))?;
                        Some((matrix, inv_matrix, wb))
                    }
                };
                let mut camera_rgb = balanced_demosaic(raw, wb)?;
                let (color_transform, clip_from) = match color_transform_info {
                    None => (None, None),
                    Some((matrix, inv_matrix, wb)) => {
                        // Clipping is a property of the sensor, so measure it before the white balance and the colour
                        // matrix move the values into Rec.2020, where "at white" no longer means the camera clipped.
                        let clip_from: Vec<f32> = camera_rgb.data.iter().map(|px| px[0].max(px[1]).max(px[2])).collect();
                        let m = matrix.to_f32();
                        camera_rgb.data.par_iter_mut().for_each(|px| {
                            let balanced = [px[0] * wb[0], px[1] * wb[1], px[2] * wb[2]];
                            let r = m[0][0] * balanced[0] + m[0][1] * balanced[1] + m[0][2] * balanced[2];
                            let g = m[1][0] * balanced[0] + m[1][1] * balanced[1] + m[1][2] * balanced[2];
                            let b = m[2][0] * balanced[0] + m[2][1] * balanced[1] + m[2][2] * balanced[2];
                            *px = [r, g, b];
                        });
                        (Some(LinearRec2020Transform { inv_matrix, wb }), Some(clip_from))
                    }
                };
                DenoiseInput::LinearRgb { camera_rgb, color_transform, clip_from }
            }
        }
    };
    let decoded = demosaic_started.elapsed();
    let tiled = web_time::Instant::now();
    // the built-in denoiser measures the whole photo's noise once, from its mosaic; a linear-RGB model has no mosaic to measure
    if let DenoiseInput::Bayer { mosaic, .. } = &input {
        model.prepare(&mosaic.data, mosaic.width, mosaic.height);
    }
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let (runner, parallel) = model.runner(spec.run_on, parallel);
    let params = Params {
        tile: spec.manifest.tile as usize,
        overlap: spec.manifest.overlap as usize,
        gain: spec.manifest.gain,
        clip: Some(CLIP),
        // the models draw a checkerboard on saturated near-white areas (#4845); the built-in denoiser does not
        protect_saturated: spec.manifest.id != lightcraft_denoise::builtin::ID,
        parallel: parallel.max(1),
    };
    // the tiles run on threads of their own, so a busy window's renders keep theirs
    let pool = job_pool(params.parallel)?;
    let (mut rgb, color_transform) = match input {
        DenoiseInput::Bayer { mosaic, layout } => {
            (pool.install(|| denoise_bayer(&mosaic.data, mosaic.width, mosaic.height, layout, runner, &params, &ctl))?, None)
        }
        DenoiseInput::LinearRgb { camera_rgb, color_transform, clip_from } => {
            (pool.install(|| denoise_linear_rgb(&camera_rgb, clip_from.as_deref(), runner, &params, &ctl))?, color_transform)
        }
    };
    if let Some(transform) = color_transform {
        let inv_m = transform.inv_matrix.to_f32();
        let wb = transform.wb;
        rgb.data.par_iter_mut().for_each(|px| {
            let r = inv_m[0][0] * px[0] + inv_m[0][1] * px[1] + inv_m[0][2] * px[2];
            let g = inv_m[1][0] * px[0] + inv_m[1][1] * px[1] + inv_m[1][2] * px[2];
            let b = inv_m[2][0] * px[0] + inv_m[2][1] * px[1] + inv_m[2][2] * px[2];
            // Negatives are kept, as the CameraRgb and Bayer paths keep them: the inverse matrix puts colours outside the
            // camera's gamut below zero and noise does the same in the dark, and clipping them here would move hue; only a
            // sample that is not a number is replaced. The display transform clips, not this step.
            let cr = r / wb[0];
            let cg = g / wb[1];
            let cb = b / wb[2];
            *px = [if cr.is_finite() { cr } else { 0.0 }, if cg.is_finite() { cg } else { 0.0 }, if cb.is_finite() { cb } else { 0.0 }];
        });
    }
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let modelled = tiled.elapsed();
    let ran = began.elapsed();
    product::write(&spec.product, &rgb, &spec.key).map_err(|e| MakeError::Failed(format!("could not save the denoised picture: {e}")))?;
    if std::env::var_os("LIGHTCRAFT_PROFILE").is_some() {
        eprintln!(
            "[denoise] load + read (with the memory wait) {:.0} ms, decode + demosaic {:.0} ms, model (set-up, tiles, blend) {:.0} ms, write {:.0} ms",
            read.as_secs_f64() * 1e3,
            decoded.as_secs_f64() * 1e3,
            modelled.as_secs_f64() * 1e3,
            (began.elapsed() - ran).as_secs_f64() * 1e3
        );
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
