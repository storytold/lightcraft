use super::builtin::{BuiltinModel, builtin_marker};
use super::model::{Loader, Model, ModelSlot, RunOn, STACK};
use super::settings::EXT;
use super::{
    Arc, AtomicBool, AtomicUsize, ByteReader, Condvar, Control, DenoiserManifest, DevelopSettings, HashSet, Hasher128, Layout, Mutex, OnceLock,
    Ordering, Params, Path, PathBuf, Photo, PoisonError, RunError, Source, SystemTime, denoise_bayer, product,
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
    /// Denoise does not apply to this file, regardless of the model.
    Unsupported(String),
    /// This raw can be denoised, but only with another method. An export must say so.
    Incompatible(String),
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
    pub(super) linear_rgb: AtomicBool,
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

/// The built-in filter also takes camera RGB already reconstructed by the camera or the DNG writer.
/// Only a real Bayer mosaic may go to a model expecting packed Bayer cells.
fn prepare_input(raw: &lightcraft_raw::RawImage, builtin: bool) -> Result<(lightcraft_raw::Normalized, Option<Layout>), MakeError> {
    let linear = raw.cpp == 3 && raw.cfa.is_none();
    if linear && !builtin {
        return Err(MakeError::Incompatible("Installed models require a Bayer raw. Choose Built-in for this linear RGB raw.".into()));
    }
    let bayer = raw.cpp == 1 && raw.cfa.as_ref().is_some_and(lightcraft_raw::Cfa::is_bayer);
    if !linear && !bayer {
        return Err(MakeError::Unsupported(
            "AI Denoise supports Bayer raws and three-channel linear raws. Other sensor layouts can use manual noise reduction.".into(),
        ));
    }
    if raw.active_area.width.saturating_mul(raw.active_area.height) > lightcraft_denoise::run::MAX_PIXELS {
        return Err(MakeError::Failed("the picture is too large for denoise".into()));
    }
    let n = raw.normalized().map_err(|e| MakeError::Failed(e.to_string()))?;
    if linear {
        return Ok((n, None));
    }
    let layout =
        n.cfa.as_ref().and_then(layout_of).ok_or_else(|| MakeError::Unsupported("the colour filter layout is not a Bayer pattern".into()))?;
    Ok((n, Some(layout)))
}

/// Keep denoise work off the window's render pool.
fn workers(parallel: usize) -> Result<rayon::ThreadPool, MakeError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(parallel)
        .stack_size(STACK)
        .thread_name(|i| format!("denoise-{i}"))
        .build()
        .map_err(|e| MakeError::Failed(format!("could not start the worker threads: {e}")))
}

/// Make the product of `spec` unless it is there: decode the photo, clean its camera data, write the result.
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
    // The decode and normalisation wait their turn at the process-wide memory gate, as every decode does.
    let (input, layout) = {
        let _held = crate::memory::work_gate().acquire(bytes.len().saturating_mul(4));
        if lightcraft_raw::probe(&bytes).is_none() {
            return Err(MakeError::Unsupported("not a raw file".into()));
        }
        let mut raw = match lightcraft_raw::decode(&bytes) {
            Ok(r) => r,
            Err(lightcraft_raw::RawError::Unsupported(why)) => return Err(MakeError::Unsupported(why)),
            Err(e) => return Err(MakeError::Failed(e.to_string())),
        };
        drop(bytes);
        // the photosites the plain development replaces (`files::load`) are replaced here too, or the model keeps them
        if let Some(share) = spec.hot_pixels {
            raw.suppress_hot_pixels_with(share);
        }
        if let Some(p) = progress {
            p.linear_rgb.store(raw.cpp == 3 && raw.cfa.is_none(), Ordering::Relaxed);
        }
        prepare_input(&raw, spec.manifest.id == lightcraft_denoise::builtin::ID)?
    };
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let decoded = began.elapsed();
    let report = |done: usize, total: usize| {
        if let Some(p) = progress {
            p.total.store(total, Ordering::Relaxed);
            p.done.store(done, Ordering::Relaxed);
        }
    };
    let ctl = Control { cancel: progress.map(|p| &p.cancel), progress: Some(&report) };
    let gate = crate::memory::work_gate();
    let held;
    let rgb = if let Some(layout) = layout {
        let model = loaded(spec)?;
        // Packed input, returned RGB and the preceding group's RGB overlap while tiles run.
        let scratch =
            model.bytes_per_tile().saturating_add(128usize.saturating_mul(spec.manifest.tile as usize).saturating_mul(spec.manifest.tile as usize));
        let (_, budget) = gate.usage();
        let parallel = spec.parallel.clamp(1, 4).min((budget / scratch.max(1)).max(1));
        held = gate.acquire(input.data.len().saturating_mul(20).saturating_add(scratch.saturating_mul(parallel)));
        model.prepare(&input.data, input.width, input.height);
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
        workers(params.parallel)?.install(|| denoise_bayer(&input.data, input.width, input.height, layout, runner, &params, &ctl))?
    } else {
        // Interleaved input and output, plus the small block sample used to measure the noise.
        held = gate.acquire_until(input.data.len().saturating_mul(8).saturating_add(1 << 20), cancelled).ok_or(MakeError::Cancelled)?;
        workers(spec.parallel.clamp(1, 4))?
            .install(|| lightcraft_denoise::builtin::linear_rgb::denoise(&input.data, input.width, input.height, CLIP, &ctl))?
    };
    drop(input);
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let ran = began.elapsed();
    product::write(&spec.product, &rgb, &spec.key).map_err(|e| MakeError::Failed(format!("could not save the denoised picture: {e}")))?;
    drop(held);
    if std::env::var_os("LIGHTCRAFT_PROFILE").is_some() {
        eprintln!(
            "[denoise] read + decode {:.0} ms, model (set-up, tiles, blend) {:.0} ms, write {:.0} ms",
            decoded.as_secs_f64() * 1e3,
            (ran - decoded).as_secs_f64() * 1e3,
            (began.elapsed() - ran).as_secs_f64() * 1e3
        );
    }
    Ok(true)
}
