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
    /// The decoded layout, once the job knows whether it uses the processor-only X-Trans path.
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
pub(super) struct XTransMosaic {
    mosaic: lightcraft_raw::Normalized,
    cfa: lightcraft_raw::Cfa,
    pattern: lightcraft_denoise::xtrans::Pattern,
    noise: (f32, f32),
    /// The white balance the plain development demosaics with, as red and blue gains.
    gains: [f32; 3],
}

/// What a product is made from.
pub(super) enum SensorMosaic {
    Bayer(lightcraft_raw::Normalized, Layout),
    XTrans(Box<XTransMosaic>),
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

/// The mosaic a product of `spec` is made from. [`MakeError::Unsupported`] for a file Denoise does not apply to.
pub(super) fn sensor_mosaic(spec: &JobSpec, progress: Option<&Progress>) -> Result<SensorMosaic, MakeError> {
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
    // the decode and the normalised mosaic wait their turn at the process-wide memory gate, as every decode does
    {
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
        if raw.cpp == 1 && raw.cfa.as_ref().is_some_and(is_xtrans) {
            if spec.manifest.id != lightcraft_denoise::builtin::ID {
                return Err(MakeError::Unsupported(
                    "this denoise model is for Bayer sensors and this photo is from an X-Trans one: choose the Built-in denoiser for it".into(),
                ));
            }
            if raw.width.saturating_mul(raw.height) > lightcraft_denoise::run::MAX_PIXELS {
                return Err(MakeError::Failed("the picture is too large for denoise".into()));
            }
            if let Some(progress) = progress {
                let _ = progress.is_xtrans.set(true);
            }
            return Ok(SensorMosaic::XTrans(Box::new(xtrans_mosaic(raw, spec.parallel)?)));
        }
        if raw.cpp != 1 || !raw.cfa.as_ref().is_some_and(lightcraft_raw::Cfa::is_bayer) {
            return Err(MakeError::Unsupported(
                "only Bayer and X-Trans raw files can be denoised (this one has another sensor layout or is already demosaiced)".into(),
            ));
        }
        if let Some(progress) = progress {
            let _ = progress.is_xtrans.set(false);
        }
        let n = raw.normalized().map_err(|e| MakeError::Failed(e.to_string()))?;
        drop(raw);
        let layout =
            n.cfa.as_ref().and_then(layout_of).ok_or_else(|| MakeError::Unsupported("the colour filter layout is not a Bayer pattern".into()))?;
        Ok(SensorMosaic::Bayer(n, layout))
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
    let sensor = sensor_mosaic(spec, progress)?;
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let report = |done: usize, total: usize| {
        if let Some(p) = progress {
            p.total.store(total, Ordering::Relaxed);
            p.done.store(done, Ordering::Relaxed);
        }
    };
    let ctl = Control { cancel: progress.map(|p| &p.cancel), progress: Some(&report) };
    let (mosaic, layout) = match sensor {
        SensorMosaic::Bayer(mosaic, layout) => (mosaic, layout),
        SensorMosaic::XTrans(x) => {
            // the mosaic, its working copies and the RGB picture
            let _held = crate::memory::work_gate().acquire(x.mosaic.data.len().saturating_mul(40));
            let rgb = denoise_xtrans(*x, spec.parallel, &ctl)?;
            if cancelled() {
                return Err(MakeError::Cancelled);
            }
            product::write(&spec.product, &rgb, &spec.key).map_err(|e| MakeError::Failed(format!("could not save the denoised picture: {e}")))?;
            return Ok(true);
        }
    };
    let decoded = began.elapsed();
    let model = loaded(spec)?;
    // a model told this photo's noise sets up its runner (and its card) first: it says how much memory a tile needs. Setting
    // a card up runs a check tile on the processor, so that has a permit of its own, given back before the photo's
    let photo = {
        let _setup = crate::memory::work_gate().acquire(model.bytes_per_tile());
        model.for_photo(&mosaic.data, mosaic.width, mosaic.height, spec.run_on)
    };
    // Packed input, returned RGB and the preceding group's RGB overlap while tiles run; the runner chosen for this photo
    // says what one of its tiles needs
    let per_tile = photo.as_ref().map_or_else(|| model.bytes_per_tile(), |p| p.2);
    let scratch = per_tile.saturating_add(128usize.saturating_mul(spec.manifest.tile as usize).saturating_mul(spec.manifest.tile as usize));
    let (_, budget) = crate::memory::work_gate().usage();
    let parallel = spec.parallel.clamp(1, 4).min((budget / scratch.max(1)).max(1));
    let _held = crate::memory::work_gate().acquire(mosaic.data.len().saturating_mul(20).saturating_add(scratch.saturating_mul(parallel)));
    model.prepare(&mosaic.data, mosaic.width, mosaic.height);
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    // a model that splits each tile across threads runs few tiles at once, on the threads the pace allows
    let (runner, parallel, threads) = match &photo {
        Some((r, at_once, _)) => (r.as_ref(), parallel.min(*at_once), spec.parallel.max(1)),
        None => {
            let (r, p) = model.runner(spec.run_on, parallel);
            (r, p, p.max(1))
        }
    };
    let params = Params {
        tile: spec.manifest.tile as usize,
        overlap: spec.manifest.overlap as usize,
        gain: spec.manifest.gain,
        clip: Some(CLIP),
        // the models draw a checkerboard on saturated near-white areas (#4845); the built-in denoiser does not
        protect_saturated: spec.manifest.id != lightcraft_denoise::builtin::ID,
        parallel: parallel.max(1),
    };
    let pool = job_pool(threads)?;
    let rgb = pool.install(|| denoise_bayer(&mosaic.data, mosaic.width, mosaic.height, layout, runner, &params, &ctl))?;
    drop(mosaic);
    if cancelled() {
        return Err(MakeError::Cancelled);
    }
    let ran = began.elapsed();
    product::write(&spec.product, &rgb, &spec.key).map_err(|e| MakeError::Failed(format!("could not save the denoised picture: {e}")))?;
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
