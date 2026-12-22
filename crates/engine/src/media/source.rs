use super::{Arc, DcpProfile, Deserialize, DevelopSettings, MediaKind, Photo, Rgb32f, Rgba8, Serialize, SourceInfo};

/// Bump when the pipeline's output changes, to invalidate cached thumbnails.
/// 100: a partial camera look of a model with measured spectral matrices takes their colour (#3587).
/// 99: the partial look's bright-pair retry can change a raw's fitted look (#631).
/// 98: per-photo camera tone excludes highly saturated JPEG samples when the other samples support a curve (#4898).
/// 97: older Nikon NEFs (D70) are decoded with their as-shot white balance (#6035).
/// 96: the evaluated-mask limit comes from the original photo's size rather than the preview's (#5527).
/// 95: preserve minority colours measured by the per-photo camera matrix (#4972).
/// 94: a camera look whose matrix tinted grey keeps grey neutral (#5230).
/// 93: a camera look is fitted and rendered without the file's baseline exposure on top (Fujifilm RAF skies stay neutral).
/// 92: a conditional-median tone fallback pooled over more than half a stop is refused (#3618).
/// 91: bundled Nikon D780, D750 and D90 camera profiles (#2093).
/// 90: use accepted lens geometry when fitting a CR3 camera look against the embedded JPEG (#3138).
/// 89: a fitted matrix whose rows aren't led by their own channel is refused (#3973).
/// 88: use eligible external lens profiles for camera-preview colour alignment (#2675).
/// 87: a lens database's vignetting correction reaches the look fit only in the share the camera JPEG shows
/// (#3943, which had reserved 83: taken after 86, so a later bump counting up from here can't meet an older cache).
/// 86: pushed shadows keep the camera profile's colour and tone (#2092).
/// 85: raw decoding keeps negative channels (#2278).
/// 84: full-size raw demosaic runs on the white-balanced mosaic with a clip mask (#1328).
pub const RENDER_CACHE_VERSION: u64 = 100;

/// Thumbnails render at one of these long edges (so window/cell size changes reuse the cache).
pub const THUMB_SIZES: [usize; 4] = [128, 256, 384, 512];

/// Face tiles are rendered at a multiple of this many pixels ([`crate::Session::face_job`]): the
/// tile's size follows the thumbnail slider and the screen's scale, and without steps every size
/// in between would render (and cache) every face again.
pub const FACE_EDGE_STEP: usize = 16;

/// The edge a face tile asked to be `edge` pixels across is rendered at: the next
/// [`FACE_EDGE_STEP`], 16..=512.
pub fn face_edge(edge: usize) -> usize {
    edge.clamp(16, SourceLevel::Thumb.max_edge()).div_ceil(FACE_EDGE_STEP).saturating_mul(FACE_EDGE_STEP).min(SourceLevel::Thumb.max_edge())
}

pub fn thumb_bucket(long_edge: usize) -> usize {
    THUMB_SIZES.iter().copied().find(|s| *s >= long_edge).unwrap_or(512)
}

/// Memory budgets.
pub(super) const THUMB_SOURCE_BYTES: usize = 384 << 20;

/// The least memory kept for rendered previews (when the budget allows it).
pub(super) const RENDERED_MEM_BYTES: usize = 128 << 20;

/// The smallest disk budget for the thumbnail and preview cache.
pub const DISK_CACHE_BYTES: u64 = 2 << 30;
/// Estimated space for a 2048 px JPEG and its grid thumbnails.
pub const DISK_CACHE_PER_PHOTO: u64 = 3 << 19;
/// The default disk budget for a library of `photos`: [`DISK_CACHE_BYTES`], or room for every
/// photo's previews ([`DISK_CACHE_PER_PHOTO`]) when that is more.
pub fn default_disk_cache_bytes(photos: usize) -> u64 {
    disk_cache_bytes(photos, 0)
}

/// Additional space for one view larger than the standard preview, by pixel count.
pub(crate) fn preview_extra_bytes(edge: usize) -> u64 {
    let edge = edge.clamp(2048, 8192) as u64;
    DISK_CACHE_PER_PHOTO * (edge * edge - 2048 * 2048) / (2048 * 2048)
}

/// Count a large selection only once. Apply the minimum after adding the allowance
/// for its previews, so a small library on a large display keeps the same floor.
pub(crate) fn disk_cache_bytes(photos: usize, extra: u64) -> u64 {
    let photos = photos as u64;
    let extra = extra.min(photos.saturating_mul(preview_extra_bytes(8192)));
    DISK_CACHE_BYTES.max(photos.saturating_mul(DISK_CACHE_PER_PHOTO).saturating_add(extra))
}
/// A cached view render this much smaller than asked for still serves the loupe (rounding: a
/// fit of the same frame into a box one pixel different).
pub(super) const VIEW_REUSE_SLACK: f64 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceLevel {
    Thumb,
    Preview,
    /// The original at its native resolution (exports larger than a preview).
    Full,
}

impl SourceLevel {
    pub fn max_edge(self) -> usize {
        match self {
            SourceLevel::Thumb => 512,
            SourceLevel::Preview => 2560,
            SourceLevel::Full => usize::MAX,
        }
    }
    /// Smallest level that can serve an output of `long_edge` pixels.
    pub fn for_size(long_edge: usize) -> SourceLevel {
        match long_edge {
            0..=520 => SourceLevel::Thumb,
            521..=2560 => SourceLevel::Preview,
            _ => SourceLevel::Full,
        }
    }
}

/// Pixels along the source's long edge that an output `out_long` pixels long needs: a crop shows
/// only part of the photo, so its pixels come from a source that many times larger (the source
/// level is chosen from this, or a tight crop shown at its own pixels would be a stretched preview).
/// The crop is bounded as the render bounds it (issue #2555), so one reaching far past the photo
/// doesn't pick a source too small for the frame it renders. Its rect is in the photo as shown
/// (turned by its orientation), so it is measured with the turned size.
pub(super) fn source_edge_needed(p: &Photo, settings: &DevelopSettings, apply_crop: bool, out_long: usize) -> usize {
    let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
    let (ow, oh) = if settings.orientation.swaps_axes() { (h, w) } else { (w, h) };
    let r = settings.crop.geometry.bounded(ow, oh).rect;
    let shown = if apply_crop { (r.width() * ow).max(r.height() * oh) } else { w.max(h) };
    if !shown.is_finite() || shown < 1.0 {
        return out_long;
    }
    let needed = out_long as f64 * w.max(h) / shown;
    if needed.is_finite() { needed.min(usize::MAX as f64 / 2.0) as usize } else { out_long }
}

/// How a raw file is decoded for a photo.
#[derive(Clone, Copy, Default)]
pub struct RawDecode<'a> {
    /// The photo's imported camera profile ([`crate::cmd::dcp_profiles`]): a raw file is developed with its colour model.
    pub dcp: Option<&'a DcpProfile>,
    /// Replace a raw's single outlier photosites first ([`DevelopSettings`] `detail.nr_outliers`).
    pub outliers: bool,
    /// The profile chosen by hand for the photo ([`lightcraft_develop::LensSource::Chosen`], issue #1049), which the
    /// render applies: the camera look is fitted with it, as with a profile the decode looks up itself, unless the file
    /// has its own correction (what its camera JPEG shows).
    pub lens: Option<&'a lightcraft_develop::EmbeddedLens>,
}

/// Decodes a file into a linear Rec.2020 image no larger than `max_edge` (set by the app), as the third argument says.
pub type FileLoader = Arc<dyn Fn(&str, usize, RawDecode<'_>) -> Result<(Rgb32f, SourceInfo), String> + Send + Sync>;

/// [`FileLoader`] for a thumbnail: a raw file that keeps smaller copies of its raw image (Lightroom's merged DNGs)
/// develops the smallest that covers `max_edge` (set by the app); the flag says it did. Never used for an export,
/// which must render the full image.
pub type ReducedLoader = Arc<dyn Fn(&str, usize, RawDecode<'_>) -> Result<(Rgb32f, SourceInfo, bool), String> + Send + Sync>;

/// A raw file's embedded (camera-rendered) preview as display sRGB, oriented, no larger than
/// `max_edge` (set by the app). `None`: no usable preview.
pub type PreviewLoader = Arc<dyn Fn(&str, usize) -> Option<Rgba8> + Send + Sync>;

/// Makes a photo's denoised picture when it is not cached yet (an export does not wait for the background queue):
/// `Ok(true)` once it is there, `Ok(false)` when denoise does not apply to this photo (render it plain), `Err` when it
/// should have worked and did not.
pub type MakeProduct = Arc<dyn Fn() -> Result<bool, String> + Send + Sync>;

/// A raw photo's cached AI-denoised picture (see [`crate::denoise`]): where the file is and the key it must have been
/// made with. A file that is missing, damaged or made for something else is a cache miss, never an error.
#[derive(Clone)]
pub struct DenoiseSpec {
    pub product: std::path::PathBuf,
    pub key: String,
    /// Run before the picture is read, by a job that must not render without it (an export).
    pub make: Option<MakeProduct>,
}

/// Decodes a raw file once and develops it twice: as usual, and from the denoised picture in `spec` when that can be
/// read (`None` when it cannot). Both are at most `max_edge` long and the same size.
pub type PairLoader = Arc<dyn Fn(&str, usize, &DenoiseSpec, RawDecode<'_>) -> Result<(Rgb32f, Option<Rgb32f>, SourceInfo), String> + Send + Sync>;

/// How deterministic the export's denoise twin/mix charge is: none, certain (kept in the hard
/// RAM refusal), or uncertain (gate admission only, because the render may fall back plain).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DenoiseCharge {
    None,
    Certain,
    Uncertain,
}

/// A photo's denoised picture next to its plain one, and the last mix of the two that was asked for.
pub struct Twin {
    /// Which product a render actually decoded, so a delayed render cannot replace a different model's source.
    pub(super) product_key: String,
    pub image: Arc<Rgb32f>,
    /// The Amount (in thousandths) and the picture mixed for it, so dragging other sliders keeps one source picture.
    mix: std::sync::Mutex<Option<(u32, Arc<Rgb32f>)>>,
}

impl Twin {
    pub fn new(image: Arc<Rgb32f>) -> Twin {
        Twin { image, product_key: String::new(), mix: std::sync::Mutex::new(None) }
    }

    /// Bytes reserved for the twin and its lazy mix, before either cache cost can grow.
    fn bytes(&self) -> usize {
        self.image.data.len().saturating_mul(24)
    }
}

/// Pixels and the source interpretation learned while decoding; they must be cached together.
#[derive(Clone)]
pub struct DecodedSource {
    pub image: Arc<Rgb32f>,
    pub info: Option<SourceInfo>,
    /// A smart preview's stored camera tone curve: the one decoder fact its pixels need that the
    /// catalog's header facts lack (used when `info` is `None`).
    pub camera_tone: Option<lightcraft_pipeline::tone::CameraTone>,
    /// The same picture developed from the AI-denoised mosaic, when the photo has one cached.
    pub denoised: Option<Arc<Twin>>,
    /// The imported camera profile (`dcp:…` id) the raw file was developed with, if any: a cached source made with
    /// another one (or none) doesn't stand in for it.
    pub camera_profile: Option<String>,
    /// Decoded with a raw's single outlier photosites replaced (`detail.nr_outliers`).
    pub outliers: bool,
    /// The profile chosen by hand the raw was decoded with ([`RawDecode::lens`]): its camera look was fitted with it, so
    /// a cached source decoded with another one (or none) doesn't stand in for it.
    pub lens: Option<lightcraft_develop::EmbeddedLens>,
    /// These pixels came from the photo's smart preview (an offline original), not from its file.
    /// A refresh must never rebuild a proxy from itself: that would stamp its older look as current.
    pub from_proxy: bool,
    /// Developed from a smaller copy of the raw image that the file keeps ([`ReducedLoader`]), not from the image
    /// itself: good for a thumbnail, never for an export.
    pub reduced: bool,
}

impl DecodedSource {
    pub fn new(image: Arc<Rgb32f>, info: Option<SourceInfo>) -> Self {
        DecodedSource {
            image,
            info,
            camera_tone: None,
            denoised: None,
            camera_profile: None,
            outliers: false,
            lens: None,
            from_proxy: false,
            reduced: false,
        }
    }

    /// Whether this source can stand for one decoded with the chosen profile `lens` ([`RawDecode::lens`]): a raw decode
    /// must match it; anything without a camera look fitted from the file (a rendered file, a smart preview, a demo
    /// scene) has nothing the profile would change.
    pub fn fits_lens(&self, lens: Option<&lightcraft_develop::EmbeddedLens>) -> bool {
        self.lens.as_ref() == lens || self.from_proxy || !self.info.as_ref().is_some_and(|i| i.raw)
    }

    /// Whether this source can stand for one decoded with `outliers`: a raw decode must match it; anything without a
    /// mosaic (a rendered file, a smart preview, a demo scene) has nothing the flag would change. A smart preview's
    /// facts say `raw` for a raw photo, so it is told apart by `from_proxy`.
    pub fn fits_outliers(&self, outliers: bool) -> bool {
        self.outliers == outliers || self.from_proxy || !self.info.as_ref().is_some_and(|i| i.raw)
    }

    /// The picture to develop for a Denoise `amount` (0 to 1, see [`DevelopSettings::denoise_amount`]): the plain one,
    /// the denoised one, or a mix of the two. A mix is made once per amount and kept, so the stages after it are
    /// reused until the amount changes.
    pub fn image_for(&self, amount: f32) -> Arc<Rgb32f> {
        let Some(twin) = &self.denoised else { return self.image.clone() };
        if amount.is_nan() || amount <= 0.0 || twin.image.width != self.image.width || twin.image.height != self.image.height {
            return self.image.clone();
        }
        if amount >= 1.0 {
            return twin.image.clone();
        }
        let thousandths = (amount * 1000.0).round().clamp(1.0, 999.0) as u32;
        let mut memo = twin.mix.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((t, img)) = memo.as_ref()
            && *t == thousandths
        {
            return img.clone();
        }
        let mut mixed = (*self.image).clone();
        if !lightcraft_denoise::product::blend(&mut mixed, &twin.image, thousandths as f32 / 1000.0) {
            return self.image.clone();
        }
        let mixed = Arc::new(mixed);
        *memo = Some((thousandths, mixed.clone()));
        mixed
    }

    /// Cache cost: pixels, decoder tables, mattes, denoised twin and room for its lazy mix.
    pub fn bytes(&self) -> usize {
        let mattes = self.info.as_ref().and_then(|i| i.mattes.as_ref()).map_or(0, |m| m.bytes());
        let local = self.info.as_ref().and_then(|i| i.local_tone.as_ref()).map_or(0, |t| t.map.gains.capacity().saturating_mul(4));
        let color = self.info.as_ref().and_then(|i| i.camera_color.as_ref()).map_or(0, |c| c.bytes());
        self.image
            .data
            .len()
            .saturating_mul(12)
            .saturating_add(64 + std::mem::size_of::<SourceInfo>())
            .saturating_add(mattes)
            .saturating_add(local)
            .saturating_add(color)
            .saturating_add(self.denoised.as_ref().map_or(0, |t| t.bytes()))
    }

    /// What to render these pixels against: the decoder's facts, else `header` (the catalog's)
    /// with any stored camera tone curve. The original's size comes from `header` either way: the
    /// decoder only sees the level it decoded.
    ///
    /// A lens profile from the lens database is the catalog's too ([`pinned_lens`]): the decoder looks the lens up in
    /// the database in use when it reads the file, which may be newer than the one the photo's profile came from.
    pub fn info_or(&self, header: SourceInfo) -> SourceInfo {
        match &self.info {
            // (the imported profiles are the job's snapshot: the decoder never has them)
            Some(info) => SourceInfo {
                native_long: info.native_long.or(header.native_long),
                native_size: info.native_size.or(header.native_size),
                lens: pinned_lens(info.lens, header.lens),
                profiles: header.profiles,
                ..info.clone()
            },
            None => SourceInfo { camera_tone: self.camera_tone.or(header.camera_tone), ..header },
        }
    }
}

/// The lens profile a render uses: the file's own correction as decoded (`decoded`, it is part of the file), else the
/// catalog's database profile (`catalog`, [`lightcraft_catalog::Photo::embedded_lens`]). A file correction the
/// catalog still holds but the decode no longer finds (the original was replaced) is not restored, and a profile chosen
/// by hand ([`lightcraft_develop::LensSource::Chosen`]) is used over the file's own. A database profile
/// is never taken from the decode, so a cached render, a fresh decode and the Optics panel all use the one profile the photo holds, and a
/// change to it (a database update looked up again, `cmd::lens_refresh`) changes the render keys
/// ([`super::quick::lens_key`]).
pub(crate) fn pinned_lens(
    decoded: Option<lightcraft_develop::EmbeddedLens>,
    catalog: Option<lightcraft_develop::EmbeddedLens>,
) -> Option<lightcraft_develop::EmbeddedLens> {
    use lightcraft_develop::LensSource;
    match (decoded, catalog) {
        // a profile the user chose wins over the file's own correction (issue #1049)
        (_, Some(c)) if c.source == LensSource::Chosen => Some(c),
        (Some(l), _) if l.source == LensSource::File => Some(l),
        (_, catalog) => catalog.filter(|c| c.source == LensSource::Database),
    }
}

#[derive(Clone)]
pub enum SourceRef {
    Loaded(Box<DecodedSource>),
    /// A larger decoded source of the photo, fitted to `max_edge` by the worker: the thumbnail of
    /// the photo open in the loupe is cut from its preview-level source instead of decoding the
    /// file again (a second or more for a 64 MP raw).
    Fit {
        from: Box<DecodedSource>,
        max_edge: usize,
    },
    Demo {
        scene: Box<lightcraft_scenes::Scene>,
        max_edge: usize,
    },
    File {
        path: String,
        max_edge: usize,
        loader: Option<FileLoader>,
        /// The photo's smart preview, used when the original can't be read (offline drive). The
        /// UI thread never checks whether the original is there; the render worker finds out.
        fallback: Option<crate::smart::PreviewPath>,
        /// The photo has a cached denoised picture: load it with the plain one (see [`PairLoader`]).
        denoise: Option<(DenoiseSpec, PairLoader)>,
        /// The photo's imported camera profile (id and profile): its raw file is developed with it.
        camera_profile: Option<(String, Arc<DcpProfile>)>,
        /// Replace a raw's single outlier photosites before developing it (`detail.nr_outliers`).
        outliers: bool,
        /// The profile chosen by hand for the photo ([`RawDecode::lens`]).
        lens: Option<Box<lightcraft_develop::EmbeddedLens>>,
        /// A thumbnail's loader, used instead of `loader` (see [`ReducedLoader`]); `None` for every other job.
        reduced: Option<ReducedLoader>,
    },
    /// A smart preview standing in for a missing original.
    Smart {
        path: crate::smart::PreviewPath,
        /// A single synchronous job keeps validated pixels if the proxy is unlinked before it runs.
        decoded: Option<Box<DecodedSource>>,
    },
}

impl SourceRef {
    pub fn load(&self) -> Result<Arc<Rgb32f>, String> {
        self.load_source().map(|s| s.image)
    }

    /// Whether loading this source pairs a denoised picture: the renderer holds the twin (and,
    /// at a partial amount, its lazy mix) beside the plain picture.
    pub fn has_denoised(&self) -> bool {
        self.has_denoised_for(None, 0)
    }

    /// [`Self::has_denoised`] with the cached probe dimensions and file size known: true when
    /// loading can pair a twin, without the support-certainty distinction [`Self::denoise_charge_for`]
    /// uses for export charging.
    pub(crate) fn has_denoised_for(&self, raw_active_dims: Option<(usize, usize)>, photo_file_size: u64) -> bool {
        !matches!(self.denoise_charge_for(raw_active_dims, photo_file_size, None), DenoiseCharge::None)
    }

    /// How an export should charge the prepared source's denoise twin and lazy mix: `None` when
    /// it pairs no twin, `Certain` when the twin will deterministically be held (an in-memory
    /// twin, a current/readable CRC product matching cached active-area dims, or a pending make
    /// for a cached supported raw with active dims and a loader — a make plan never uses the
    /// smart-preview fallback), and `Uncertain` when a pending or legacy product may still render
    /// plain (missing cached support or active dims, header-only trust, or a cached-only file plan
    /// that can fall back to a smart preview). Certain bytes stay in the hard RAM refusal;
    /// uncertain bytes are admitted by the export gate only.
    pub(crate) fn denoise_charge_for(
        &self,
        raw_active_dims: Option<(usize, usize)>,
        photo_file_size: u64,
        raw_denoise_supported: Option<bool>,
    ) -> DenoiseCharge {
        match self {
            SourceRef::File { path, loader, fallback, denoise, .. } => match denoise {
                Some((spec, _)) => {
                    if spec.make.is_none() && fallback.is_some() && !(loader.is_some() && original_matches(path, photo_file_size)) {
                        return DenoiseCharge::None;
                    }
                    if lightcraft_denoise::product::is_current(&spec.product, &spec.key) {
                        // `make_product` keeps a header/length-current product even if its body is
                        // damaged; the pair loader then drops the twin. The product grid is the raw
                        // active area, which can differ from the catalog's developed/crop dims.
                        if !lightcraft_denoise::product::is_readable(&spec.product, &spec.key) {
                            return DenoiseCharge::None;
                        }
                        match raw_active_dims {
                            Some((active_width, active_height)) => {
                                let Ok(header) = lightcraft_denoise::product::read_header_at(&spec.product) else {
                                    return DenoiseCharge::None;
                                };
                                if header.width != active_width || header.height != active_height {
                                    return DenoiseCharge::None;
                                }
                                match raw_denoise_supported {
                                    Some(false) => DenoiseCharge::None,
                                    Some(true) if loader.is_some() => DenoiseCharge::Certain,
                                    _ => DenoiseCharge::Uncertain,
                                }
                            }
                            // No probed active-area dimensions were stored with this photo (older
                            // catalog): the current, readable product header is the cached grid,
                            // but header-only trust keeps the bytes out of the hard refusal.
                            None => DenoiseCharge::Uncertain,
                        }
                    } else if spec.make.is_some() {
                        // A missing product is made when the plan has a make step; without one the
                        // pair loader finds no twin and renders plain.
                        match raw_denoise_supported {
                            Some(false) => DenoiseCharge::None,
                            Some(true) if raw_active_dims.is_some() && loader.is_some() => DenoiseCharge::Certain,
                            _ => DenoiseCharge::Uncertain,
                        }
                    } else {
                        DenoiseCharge::None
                    }
                }
                None => DenoiseCharge::None,
            },
            SourceRef::Loaded(source) => {
                if source.denoised.is_some() {
                    DenoiseCharge::Certain
                } else {
                    DenoiseCharge::None
                }
            }
            SourceRef::Fit { from, max_edge } => {
                if from.denoised.is_some() && from.image.width.max(from.image.height) <= *max_edge {
                    DenoiseCharge::Certain
                } else {
                    DenoiseCharge::None
                }
            }
            SourceRef::Demo { .. } | SourceRef::Smart { .. } => DenoiseCharge::None,
        }
    }

    /// Pixel dimensions of the picture [`Self::load_source`] will present: a cached or fitted
    /// picture keeps its own size, a smart preview stores its size in the proxy header, and a file
    /// source uses its level fit unless it is missing, changed in size, unopenable or not a
    /// recognized media container while a compatible smart-preview fallback is present. This is a
    /// metadata/header check, not a full decode; damage after a valid header is left to the renderer.
    pub(crate) fn expected_dimensions(&self, photo_dims: (usize, usize), photo_file_size: u64) -> Option<(usize, usize)> {
        let fit = |w: usize, h: usize, max_edge: usize| {
            if w.max(h) <= max_edge { (w, h) } else { lightcraft_raster::resample::fit_size(w, h, max_edge, max_edge) }
        };
        match self {
            SourceRef::Loaded(decoded) => Some((decoded.image.width, decoded.image.height)),
            SourceRef::Fit { from, max_edge } => Some(fit(from.image.width, from.image.height, *max_edge)),
            SourceRef::Demo { scene, max_edge } => Some(fit(scene.width.max(1) as usize, scene.height.max(1) as usize, *max_edge)),
            SourceRef::Smart { decoded, path } => {
                decoded.as_ref().map(|decoded| (decoded.image.width, decoded.image.height)).or_else(|| path.dimensions())
            }
            SourceRef::File { path, max_edge, loader, fallback, denoise, .. } => {
                let full = fit(photo_dims.0, photo_dims.1, *max_edge);
                let fallback_allowed = denoise.as_ref().is_none_or(|(spec, _)| spec.make.is_none());
                if fallback_allowed && let Some(fallback) = fallback {
                    // Only an original that fails the metadata check needs the proxy header read;
                    // an online healthy original keeps its level fit without opening the proxy.
                    let opens = loader.is_some() && original_matches(path, photo_file_size);
                    if !opens && let Some(dims) = fallback.dimensions() {
                        return Some(dims);
                    }
                }
                Some(full)
            }
        }
    }

    /// Resolve this reference to pixels and decoder facts, trying a compatible proxy when its original cannot be read.
    pub fn load_source(&self) -> Result<DecodedSource, String> {
        let image = match self {
            SourceRef::Loaded(a) => return Ok((**a).clone()),
            SourceRef::Fit { from, max_edge } => {
                if from.image.width.max(from.image.height) <= *max_edge {
                    return Ok((**from).clone());
                }
                // Lanczos, not a box average: a box at 2-3:1 halves the contrast of detail near
                // the output's resolution limit and aliases what is finer
                let image = lightcraft_raster::resample::fit(&from.image, *max_edge, *max_edge, lightcraft_raster::resample::Filter::Lanczos3);
                return Ok(DecodedSource { image: Arc::new(image), denoised: None, ..(**from).clone() });
            }
            SourceRef::Demo { scene, max_edge } => crate::demo::scene_pixels(scene, *max_edge)?,
            SourceRef::File { path, max_edge, loader, fallback, denoise, camera_profile, outliers, lens, reduced } => {
                let with = RawDecode { dcp: camera_profile.as_ref().map(|(_, p)| p.as_ref()), outliers: *outliers, lens: lens.as_deref() };
                let made_lens = lens.as_deref().copied();
                let made_with = camera_profile.as_ref().map(|(id, _)| id.clone());
                let plain = || match (reduced, loader) {
                    (Some(l), _) => l(path, *max_edge, with).map(|(image, info, reduced)| DecodedSource {
                        reduced,
                        camera_profile: made_with.clone(),
                        outliers: *outliers,
                        lens: made_lens,
                        ..DecodedSource::new(Arc::new(image), Some(info))
                    }),
                    (None, Some(l)) => l(path, *max_edge, with).map(|(image, info)| DecodedSource {
                        camera_profile: made_with.clone(),
                        outliers: *outliers,
                        lens: made_lens,
                        ..DecodedSource::new(Arc::new(image), Some(info))
                    }),
                    (None, None) => Err(format!("no decoder available for {path}")),
                };
                // the denoised picture comes with the plain one from a single decode; when it cannot be read the
                // pair loader gives the plain picture alone (the cached file is never a reason to fail a render)
                let r = match denoise {
                    Some((spec, pair)) => {
                        // a job that needs the denoised picture has it made first; if that fails the job fails (no smart
                        // preview stands in: an export must not quietly come out without the denoise it was asked for)
                        let made = match &spec.make {
                            Some(make) => make()?,
                            None => true,
                        };
                        if made {
                            pair(path, *max_edge, spec, with).and_then(|(image, twin, info)| {
                                if spec.make.is_some() && twin.is_none() {
                                    return Err("the cached AI Denoise picture could not be read; clear the denoise cache and retry".into());
                                }
                                Ok(DecodedSource {
                                    image: Arc::new(image),
                                    info: Some(info),
                                    camera_tone: None,
                                    denoised: twin.map(|t| Arc::new(Twin { product_key: spec.key.clone(), ..Twin::new(Arc::new(t)) })),
                                    camera_profile: made_with.clone(),
                                    outliers: *outliers,
                                    lens: made_lens,
                                    from_proxy: false,
                                    reduced: false,
                                })
                            })
                        } else {
                            plain()
                        }
                    }
                    None => plain(),
                };
                // An offline original renders from its smart preview (no decoder facts: header ones).
                return match (r, fallback) {
                    #[cfg(not(target_arch = "wasm32"))]
                    (Err(e), Some(sp)) if denoise.as_ref().is_none_or(|(spec, _)| spec.make.is_none()) && sp.any_file_exists() => {
                        sp.load().map_err(|e2| format!("{e}; smart preview: {e2}"))
                    }
                    (r, _) => r,
                };
            }
            #[cfg(not(target_arch = "wasm32"))]
            SourceRef::Smart { path, decoded } => return decoded.as_deref().cloned().map_or_else(|| path.load(), Ok),
            #[cfg(target_arch = "wasm32")]
            SourceRef::Smart { .. } => return Err("smart previews are not available here".into()),
        };
        Ok(DecodedSource::new(image, None))
    }
}

/// Whether `path` opens as a regular non-empty file of the expected size whose first bytes look
/// like a recognized image or raw container. A metadata/header check only; deep decode damage
/// after a valid header is left to the renderer's loader/fallback route.
#[cfg(not(target_arch = "wasm32"))]
fn original_matches(path: &str, expected_size: u64) -> bool {
    use std::io::Read;
    let Ok(file) = crate::read_file::open_regular(path) else { return false };
    let Ok(meta) = file.metadata() else { return false };
    if expected_size > 0 && meta.len() != expected_size {
        return false;
    }
    let mut prefix = Vec::new();
    if file.take(4096).read_to_end(&mut prefix).is_err() || prefix.is_empty() {
        return false;
    }
    // TIFF-based raws need their IFD structure for `probe`, which a short prefix may not hold;
    // their file header alone identifies them as a media container.
    let tiff = prefix.starts_with(b"II*\0") || prefix.starts_with(b"MM\0*") || prefix.starts_with(b"II+\0") || prefix.starts_with(b"MM\0+");
    tiff || lightcraft_raw::probe(&prefix).is_some() || lightcraft_codecs::sniff(&prefix).is_some()
}

#[cfg(target_arch = "wasm32")]
fn original_matches(_path: &str, _expected_size: u64) -> bool {
    true
}

/// What an import learns from a file header (set by the app from `lightcraft-codecs`/`-raw`).
#[derive(Clone, Debug, Default)]
pub struct ProbeInfo {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub kind: MediaKind,
    pub file_size: u64,
    /// Raw sensor active-area dimensions as probed from the file header (see
    /// [`lightcraft_catalog::Photo::raw_active_size`]); `None` for rendered images.
    pub raw_active_size: Option<(u32, u32)>,
    /// Whether the raw sensor layout and coding are denoiseable (see
    /// [`lightcraft_catalog::Photo::raw_denoise_supported`]); `None` for rendered images.
    pub raw_denoise_supported: Option<bool>,
    pub captured: Option<String>,
    /// The file's modification time (ISO 8601, the clock of [`crate::import::system_clock`]): the
    /// capture date of a file whose metadata has none, as Lightroom does (exports saved without
    /// metadata would otherwise all land under "Unknown Date").
    pub file_modified: Option<String>,
    pub meta: lightcraft_catalog::Meta,
    /// The 35 mm equivalent focal length the file's Exif records (the library doesn't keep it): a full-frame body
    /// shooting a crop says so this way. A lens profile chosen by hand is read for that crop (issue #1049).
    pub focal_length_35mm: Option<f64>,
    pub as_shot_wb: Option<(f64, f64)>,
    /// Hash of the file's bytes (hex), for duplicate detection. When it is a 32-digit
    /// [`lightcraft_preview::hash_bytes`] of the whole file (as the native probe computes it),
    /// Import → Copy verifies each copy against it instead of reading the source again.
    pub content_hash: Option<String>,
    /// Lens corrections embedded in the file (DNG opcodes).
    pub embedded_lens: Option<lightcraft_develop::EmbeddedLens>,
    /// An Apple ProRAW carrying its local tone map (`ProfileGainTableMap`): its import turns Camera
    /// local tone mapping on.
    pub proraw_local_tone: bool,
    /// The file's embedded XMP packet, or one made from its Exif rating, for any format: its rating, label and
    /// keywords, and a raw's develop settings stored inside the file.
    pub xmp: Option<String>,
    /// The file's Exif orientation, when it states one: how its stored pixels turn upright (`width` and `height` are
    /// the upright size).
    pub orientation: Option<lightcraft_geom::Orientation>,
    /// The part of [`ProbeInfo::orientation`] the photo is shown by: the file's Exif orientation (a raw's decoder),
    /// without one only the file's XMP states. Face boxes read as drawn on the stored photo
    /// ([`lightcraft_meta::RegionFrame::Stored`]) turn by this alone.
    pub stated_orientation: Option<lightcraft_geom::Orientation>,
    /// A raw variant that can't be decoded yet: why. The file is described (and will be shown and
    /// edited) from its embedded preview; see [`lightcraft_catalog::Photo::preview_only`].
    pub preview_only: Option<String>,
}

impl ProbeInfo {
    /// The file develops as a raw: not one shown from its embedded preview, which is a rendered file
    /// ([`lightcraft_catalog::Photo::develops_raw`] once the photo is made from this).
    pub fn develops_raw(&self) -> bool {
        self.kind == lightcraft_catalog::MediaKind::Raw && self.preview_only.is_none()
    }

    /// Read the face regions again in the frame `frame` says ([`crate::sidecar::XmpPrefs::region_frame`]). A probe
    /// reads them as [`lightcraft_meta::RegionFrame::Detect`] does, from the file alone; the library's setting is the session's, so
    /// it is applied to what the probe found: the packet's boxes as written are turned once, by the file's
    /// orientation the file states (not one only its XMP does), replacing the probe's. Nothing changes under `Detect`, with no regions, or when the packet's
    /// regions say how the photo was turned (`mwg-rs:Rotation`).
    pub fn reframe_regions(&mut self, frame: lightcraft_meta::RegionFrame) {
        if frame == lightcraft_meta::RegionFrame::Detect || self.meta.regions.is_empty() {
            return;
        }
        let Some(orientation) = self.stated_orientation else { return };
        let Some(xmp) = self.xmp.as_deref().and_then(|x| lightcraft_meta::parse_xmp(x).ok()) else { return };
        let Some(drawn_on) = xmp.region_frame_hint() else { return };
        if xmp.metadata.regions.is_empty() {
            return;
        }
        let stored = if orientation.swaps_axes() { (self.height, self.width) } else { (self.width, self.height) };
        self.meta.regions = xmp.metadata.regions;
        lightcraft_meta::upright_regions(&mut self.meta.regions, frame, drawn_on, orientation, Some(stored));
    }
}

pub type FileProbe = Arc<dyn Fn(&str) -> Result<ProbeInfo, String> + Send + Sync>;
