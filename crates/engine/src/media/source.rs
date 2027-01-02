use super::{Arc, DcpProfile, Deserialize, DevelopSettings, MediaKind, Photo, Rgb32f, Rgba8, Serialize, SourceInfo};
use lightcraft_pipeline::RenderRequest;
use lightcraft_raster::resample;

/// Bump when the pipeline's output changes, to invalidate cached thumbnails.
/// 112: a photo whose own camera look is refused takes its camera profile's colour, not a typical camera's (#7421).
/// 111: a camera look that loses a colour the photo has next to nothing of, or turns it into another, is refused (#7421).
/// 110: processes 18 and 19 render as in 0.23.0 again (#7576).
/// 109: photos of nearly uniform scenes (plain sky) get a camera look instead of the neutral fallback (#7557).
/// 108: a thumbnail drawn from a Smart Preview or a built preview is as sharp as one from the original (#7424).
/// 107: the crop tool's uncropped view anchors the post-crop vignette to the export crop (#3621).
/// 106: RX1RM3 raw baseline exposure and downsized YCbCr white balance change the render.
/// 105: transparent files fitted at decode keep alpha-weighted colour, and transparent PSDs lose their white matte (#2976).
/// 104: a camera look that needed its grey anchored is refused when channels cancel too strongly in it (#6584).
/// 103: DNGs whose raw converter's preview may show embedded develop edits use the default tone in place of a preview fit (#4197).
/// 102: downsized lossless Sony ILCE-7M4, ILCE-7RM5 and ILCE-7CM2 ARWs account for their baked-in white balance (#4078).
/// 101: a straight point curve with its ends moved in is applied (#6567).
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
pub const RENDER_CACHE_VERSION: u64 = 112;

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
    edge_needed((f64::from(p.width.max(1)), f64::from(p.height.max(1))), settings, apply_crop, out_long)
}

/// [`source_edge_needed`] of a picture `w` by `h`.
fn edge_needed((w, h): (f64, f64), settings: &DevelopSettings, apply_crop: bool, out_long: usize) -> usize {
    let (ow, oh) = if settings.orientation.swaps_axes() { (h, w) } else { (w, h) };
    let r = settings.crop.geometry.bounded(ow, oh).rect;
    let shown = if apply_crop { (r.width() * ow).max(r.height() * oh) } else { w.max(h) };
    if !shown.is_finite() || shown < 1.0 {
        return out_long;
    }
    let needed = out_long as f64 * w.max(h) / shown;
    if needed.is_finite() { needed.min(usize::MAX as f64 / 2.0) as usize } else { out_long }
}

/// A picture fitted to `max_edge`, as a decoder fits an original.
fn fitted(image: &Rgb32f, max_edge: usize) -> Arc<Rgb32f> {
    // Lanczos, not a box average: a box at 2-3:1 halves the contrast of detail near
    // the output's resolution limit and aliases what is finer
    Arc::new(resample::fit(image, max_edge, max_edge, resample::Filter::Lanczos3))
}

/// `info` with its transparency fitted as [`fitted`] made `image`.
fn with_fitted_alpha(info: SourceInfo, image: &Rgb32f) -> SourceInfo {
    let alpha = info.alpha.as_ref().map(|a| Arc::new(resample::resize(a, image.width, image.height, resample::Filter::Lanczos3)));
    SourceInfo { alpha, ..info }
}

/// The pixels a thumbnail is rendered from: a source larger than the thumbnail and its crop need (a Smart Preview, a
/// built preview) is fitted first, since the render shrinks more softly than a decoder does.
pub(super) fn thumbnail_source(
    image: &Arc<Rgb32f>,
    info: SourceInfo,
    settings: &DevelopSettings,
    request: &RenderRequest,
) -> (Arc<Rgb32f>, SourceInfo) {
    let out_long = request.max_w.max(request.max_h).max(SourceLevel::Thumb.max_edge());
    let edge = edge_needed((image.width as f64, image.height as f64), settings, request.apply_crop, out_long);
    if image.width.max(image.height) <= edge {
        return (image.clone(), info);
    }
    let image = fitted(image, edge);
    let info = with_fitted_alpha(info, &image);
    (image, info)
}

/// How a raw file is decoded for a photo.
#[derive(Clone, Copy, Default)]
pub struct RawDecode<'a> {
    /// The photo's imported camera profile ([`crate::cmd::dcp_profiles`]): a raw file is developed with its colour model.
    pub dcp: Option<&'a DcpProfile>,
    /// Replace a raw's single outlier photosites first ([`DevelopSettings`] `detail.nr_outliers`).
    pub outliers: bool,
    /// Decode for a measured look ([`crate::files::load_vec_for_look`]): a camera with looks leaves its starting
    /// colour's hue/saturation table to the look's finishing stage.
    pub for_look: bool,
    /// Fit the camera look for an infrared photo.
    pub infrared: bool,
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

/// The size of the picture a photo's original decoded to, before it was made smaller for a preview or thumbnail, and
/// whether that is the embedded preview of a raw that doesn't decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedShape {
    width: usize,
    height: usize,
    embedded_preview: bool,
}

impl DecodedShape {
    /// Whether this can be a picture of `stored` size (the catalog's, upright), at that size or made smaller. A loader
    /// that reports no size of its own is judged by its fitted pixels, so a few pixels and a few percent don't count. Always
    /// `true` when the photo develops as a raw (`develops_raw`) and its file was shown from the embedded preview after
    /// all, which may be trimmed.
    pub(super) fn fits(self, stored: (usize, usize), develops_raw: bool) -> bool {
        let (sw, sh, w, h) = (stored.0 as f64, stored.1 as f64, self.width as f64, self.height as f64);
        if (develops_raw && self.embedded_preview) || sw < 1.0 || sh < 1.0 || w < 1.0 || h < 1.0 {
            return true;
        }
        // the side the stored shape gives the picture beside its long one
        let (is, expected) = if w >= h { (h, w * sh / sw) } else { (w, h * sw / sh) };
        (is - expected).abs() <= 2.0 + 0.05 * is.min(expected)
    }
}

/// What a photo's original decoded to since its file last changed ([`super::MediaCache::forget`]).
#[derive(Default)]
pub(super) struct Known {
    /// Each shape once, with the tick it was last learnt at and in that order. All of them count: a decode of the file
    /// as it was, that comes in late, says nothing against one that found another file there.
    pub(super) shapes: Vec<(DecodedShape, u64)>,
    /// What is kept of the earlier file may go: the session found that no other photo needs it
    /// ([`super::MediaCache::drop_earlier`]).
    pub(super) droppable: bool,
}

pub(super) type KnownShapes = Arc<std::sync::Mutex<Known>>;

/// Tells a render job, while it runs, that its photo's file was found to be another than the catalog has. A job made
/// before that may still render the earlier file.
#[derive(Clone, Default)]
pub(crate) struct ShapeWatch {
    known: KnownShapes,
    stored: (usize, usize),
    develops_raw: bool,
    /// Only what was learnt after this tick counts. For a preview-only raw, whose embedded previews may be trimmed in
    /// different ways: what an earlier one looked like must not keep every later view out of the cache. And for a job that
    /// starts after a Reload ([`Self::reads_now`]).
    after: Option<u64>,
    read: crate::cmd::reload::ReadWatch,
}

impl ShapeWatch {
    pub(super) fn new(p: &Photo, known: KnownShapes, read: crate::cmd::reload::ReadWatch) -> Self {
        ShapeWatch {
            known,
            read,
            stored: (p.width as usize, p.height as usize),
            develops_raw: p.develops_raw(),
            after: p.preview_only.is_some().then(lightcraft_preview::next_tick),
        }
    }

    /// Whether the photo's file was read again, by a Reload say, since the job was made or [`Self::reads_now`]: nothing
    /// the job makes is kept.
    pub(crate) fn read_again(&self) -> bool {
        self.read.outdated()
    }

    /// The job, made after `last_read` ([`super::RenderJob::last_read`]), reads the photo's file only now. Returns the last
    /// read of it that counts for the job. What was learnt of the file before a later one doesn't count: it may be of a
    /// picture that was in its place.
    pub(crate) fn reads_now(&mut self, last_read: u64) -> u64 {
        let (now, noted) = self.read.starts_now();
        if now != last_read {
            self.after = self.after.max(Some(noted));
        }
        now
    }

    /// Whether the photo's file is known to be another by now.
    pub(crate) fn file_is_another(&self) -> bool {
        self.another().is_some()
    }

    /// [`Self::file_is_another`], with whether what is kept of the earlier file may go ([`Known::droppable`]).
    fn another(&self) -> Option<bool> {
        let known = self.known.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let another =
            |(shape, learnt): &(DecodedShape, u64)| self.after.is_none_or(|after| *learnt > after) && !shape.fits(self.stored, self.develops_raw);
        known.shapes.iter().any(another).then_some(known.droppable)
    }

    /// Keep a job's picture in `cache` under `key` with `put`, given the place its write was announced at
    /// ([`super::PreviewCache::announced`]). `None`, and nothing is kept, when the file was read again
    /// ([`Self::read_again`]), or the picture has the stored shape (`fits`) but the file is known to be another: it shows
    /// the earlier one. Either may happen while the picture is written, so it is asked again after.
    pub(crate) fn keep<T>(
        &self,
        fits: bool,
        cache: &super::PreviewCache,
        generation: u64,
        key: super::Hash128,
        put: impl FnOnce(u64) -> T,
    ) -> Option<T> {
        cache.announced(|since| {
            if (fits && self.file_is_another()) || !self.read.keeps(key) {
                return None;
            }
            let kept = put(since);
            let another = self.another().filter(|_| fits);
            let current = self.read.kept(key, !fits, || {
                if another == Some(true) {
                    cache.remove_at(generation, key);
                }
            });
            (current && another.is_none()).then_some(kept)
        })
    }

    /// Keep the camera's own preview `image` of the photo in `cache` under `key` with `put` ([`Self::keep`]), unless
    /// the file was read again ([`Self::read_again`]) before or while it is written. A preview of another shape than the
    /// photo's may be trimmed or of another file: it is kept, and goes when the file is read again.
    pub(super) fn keep_camera_preview(&self, image: &super::Rgba8, cache: &super::PreviewCache, key: super::Hash128, put: impl FnOnce(u64)) {
        cache.announced(|since| {
            if self.read.keeps(key) {
                put(since);
                let shape = DecodedShape { width: image.width, height: image.height, embedded_preview: true };
                self.read.kept(key, !shape.fits(self.stored, false), || ());
            }
        });
    }
}

/// The shapes that preview builds decoded on their threads, each with its job's source key and last read, for the
/// session to learn ([`crate::Session::learn_built_shapes`]).
pub(crate) type BuiltShapes = Arc<std::sync::Mutex<Vec<(super::PhotoId, Option<super::Hash128>, u64, DecodedShape)>>>;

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
    /// Decoded or built as an infrared source.
    pub infrared: bool,
    /// The profile chosen by hand the raw was decoded with ([`RawDecode::lens`]): its camera look was fitted with it, so
    /// a cached source decoded with another one (or none) doesn't stand in for it.
    pub lens: Option<lightcraft_develop::EmbeddedLens>,
    /// These pixels came from the photo's smart preview (an offline original), not from its file.
    /// A refresh must never rebuild a proxy from itself: that would stamp its older look as current.
    pub from_proxy: bool,
    /// Developed from a smaller copy of the raw image that the file keeps ([`ReducedLoader`]), not from the image
    /// itself: good for a thumbnail, never for an export.
    pub reduced: bool,
    /// The camera profiles there were when the decode began ([`crate::camera_profiles::profiles_key`]): a raw's pixels
    /// hold their colours.
    pub profiles: u64,
    /// The original as it was right before it was decoded. `None`: not decoded from the photo's file, or not known.
    pub read_from: Option<crate::sync::FileStamp>,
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
            infrared: false,
            lens: None,
            from_proxy: false,
            reduced: false,
            profiles: crate::camera_profiles::profiles_key(),
            read_from: None,
        }
    }

    /// Facts learned from the original file. A Smart Preview's stored facts interpret its pixels only.
    pub(crate) fn original_info(&self) -> Option<&SourceInfo> {
        self.info.as_ref().filter(|_| !self.from_proxy)
    }

    /// The shape of the original's own picture; `None` for a smart preview or a demo scene. (A smaller copy the file
    /// keeps has it too: `lightcraft_raw::decode_reduced` takes no copy of another aspect ratio.)
    pub fn shape(&self) -> Option<DecodedShape> {
        let info = self.original_info()?;
        let (width, height) = info.decoded_size.unwrap_or((self.image.width, self.image.height));
        Some(DecodedShape { width, height, embedded_preview: info.embedded_preview })
    }

    /// Whether a view rendered from this source may be kept for later sessions: not when the photo's stored size
    /// (`header`, the catalog's facts) is wrong. A later session has to decode the file to see that and say so
    /// ([`crate::Session::stored_shape_is_wrong`]). Of a preview-only raw it doesn't say so, because the embedded preview
    /// may be trimmed; such a view is decoded again each session until a reload.
    pub(crate) fn fits_photo(&self, header: &SourceInfo) -> bool {
        header.native_size.is_none_or(|stored| self.shape().is_none_or(|shape| shape.fits(stored, header.raw)))
    }

    /// Whether this source can stand for one decoded with the camera profiles `key` stands for: a raw decode must match
    /// them, nothing else is developed with one.
    pub fn fits_profiles(&self, key: u64) -> bool {
        self.developed_with().is_none_or(|profiles| profiles == key)
    }

    /// The camera profiles a raw was decoded with. `None` for a source that is developed with none.
    pub(crate) fn developed_with(&self) -> Option<u64> {
        let raw = !self.from_proxy && self.info.as_ref().is_some_and(|i| i.raw);
        raw.then_some(self.profiles)
    }

    /// What the decode read of the photo's file, to correct the catalog with. None when the camera profiles changed since
    /// it began: a profile changes the as-shot white balance a decode reads.
    pub fn file_facts(&self) -> Option<&SourceInfo> {
        self.original_info().filter(|_| self.fits_profiles(crate::camera_profiles::profiles_key()))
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
        // Reuse the old mix's pixel buffer unless a render still holds that mix, then blend from the plain pixels.
        // `try_unwrap` and a new `Arc`, not `make_mut`: the stage caches tell sources apart by their `Weak` address,
        // which pins the old one.
        let mut data = memo.take().and_then(|(_, old)| Arc::try_unwrap(old).ok()).map(|old| old.data).unwrap_or_default();
        data.clone_from(&self.image.data);
        let mut mixed = Rgb32f { width: self.image.width, height: self.image.height, data };
        if !lightcraft_denoise::product::blend(&mut mixed, &twin.image, thousandths as f32 / 1000.0) {
            return self.image.clone();
        }
        let mixed = Arc::new(mixed);
        *memo = Some((thousandths, mixed.clone()));
        mixed
    }

    /// Cache cost: pixels, decoder tables, mattes, transparency, denoised twin and room for its lazy mix.
    pub fn bytes(&self) -> usize {
        let mattes = self.info.as_ref().and_then(|i| i.mattes.as_ref()).map_or(0, |m| m.bytes());
        let local = self.info.as_ref().and_then(|i| i.local_tone.as_ref()).map_or(0, |t| t.map.gains.capacity().saturating_mul(4));
        let color = self.info.as_ref().and_then(|i| i.camera_color.as_ref()).map_or(0, |c| c.bytes());
        let alpha = self.info.as_ref().and_then(|i| i.alpha.as_ref()).map_or(0, |a| a.data.capacity().saturating_mul(4));
        self.image
            .data
            .len()
            .saturating_mul(12)
            .saturating_add(64 + std::mem::size_of::<SourceInfo>())
            .saturating_add(mattes)
            .saturating_add(local)
            .saturating_add(color)
            .saturating_add(alpha)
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
        /// Fit the camera look for an infrared photo.
        infrared: bool,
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
    /// The pixels this reference has in memory, if it does.
    pub(crate) fn in_memory(&self) -> Option<&DecodedSource> {
        match self {
            SourceRef::Loaded(source) | SourceRef::Fit { from: source, .. } => Some(source),
            _ => None,
        }
    }

    pub fn load(&self) -> Result<Arc<Rgb32f>, String> {
        self.load_source().map(|s| s.image)
    }

    /// Resolve this reference to pixels and decoder facts, trying a compatible proxy when its original cannot be read.
    pub fn load_source(&self) -> Result<DecodedSource, String> {
        let image = match self {
            SourceRef::Loaded(a) => return Ok((**a).clone()),
            SourceRef::Fit { from, max_edge } => {
                if from.image.width.max(from.image.height) <= *max_edge {
                    return Ok((**from).clone());
                }
                let image = fitted(&from.image, *max_edge);
                let info = from.info.clone().map(|i| with_fitted_alpha(i, &image));
                return Ok(DecodedSource { image, denoised: None, info, ..(**from).clone() });
            }
            SourceRef::Demo { scene, max_edge } => crate::demo::scene_pixels(scene, *max_edge)?,
            SourceRef::File { path, max_edge, loader, fallback, denoise, camera_profile, outliers, infrared, lens, reduced } => {
                let with = RawDecode {
                    dcp: camera_profile.as_ref().map(|(_, p)| p.as_ref()),
                    outliers: *outliers,
                    infrared: *infrared,
                    lens: lens.as_deref(),
                    ..RawDecode::default()
                };
                // (asked before the file is read: a profile that changes during the decode may not be in it)
                let profiles = crate::camera_profiles::profiles_key();
                let read_from = crate::sync::FileStamp::read(path);
                let made_lens = lens.as_deref().copied();
                let made_with = camera_profile.as_ref().map(|(id, _)| id.clone());
                let plain = || match (reduced, loader) {
                    (Some(l), _) => l(path, *max_edge, with).map(|(image, info, reduced)| DecodedSource {
                        reduced,
                        camera_profile: made_with.clone(),
                        outliers: *outliers,
                        infrared: *infrared,
                        lens: made_lens,
                        ..DecodedSource::new(Arc::new(image), Some(info))
                    }),
                    (None, Some(l)) => l(path, *max_edge, with).map(|(image, info)| DecodedSource {
                        camera_profile: made_with.clone(),
                        outliers: *outliers,
                        infrared: *infrared,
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
                                    infrared: *infrared,
                                    lens: made_lens,
                                    from_proxy: false,
                                    reduced: false,
                                    profiles,
                                    read_from: None,
                                })
                            })
                        } else {
                            plain()
                        }
                    }
                    None => plain(),
                };
                let r = r.and_then(|source| {
                    if *infrared && !source.info.as_ref().is_some_and(|info| info.raw) {
                        return Err("infrared requires the original RAW sensor data".into());
                    }
                    Ok(DecodedSource { profiles, read_from, ..source })
                });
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

/// What an import learns from a file header (set by the app from `lightcraft-codecs`/`-raw`).
#[derive(Clone, Debug, Default)]
pub struct ProbeInfo {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub kind: MediaKind,
    pub file_size: u64,
    pub captured: Option<String>,
    /// The file's modification time (ISO 8601, the clock of [`crate::import::system_clock`]): the
    /// capture date of a file whose metadata has none, as Lightroom does (exports saved without
    /// metadata would otherwise all land under "Unknown Date").
    pub file_modified: Option<String>,
    /// Modification time of a native filesystem probe, since the Unix epoch at filesystem precision.
    pub file_modified_stamp: Option<std::time::Duration>,
    /// The file is locked: read-only, as a camera's protect button marks it.
    pub locked: bool,
    /// The native probe successfully read only the raw headers and any required embedded preview.
    pub sparse_header: bool,
    pub meta: lightcraft_catalog::Meta,
    /// The 35 mm equivalent focal length the file's Exif records (the library doesn't keep it): a full-frame body
    /// shooting a crop says so this way. A lens profile chosen by hand is read for that crop (issue #1049).
    pub focal_length_35mm: Option<f64>,
    pub as_shot_wb: Option<(f64, f64)>,
    /// `as_shot_wb` for settings on a process before V55, when it is another reading
    /// ([`lightcraft_pipeline::SourceInfo::earlier_as_shot`]).
    pub earlier_as_shot_wb: Option<(f64, f64)>,
    /// Hash of the file's bytes (hex), for duplicate detection. When it is a 32-digit
    /// [`lightcraft_preview::hash_bytes`] of the whole file (as the native probe computes it),
    /// Import → Copy verifies each copy against it instead of reading the source again.
    pub content_hash: Option<String>,
    /// Lens corrections embedded in the file (DNG opcodes).
    pub embedded_lens: Option<lightcraft_develop::EmbeddedLens>,
    /// An Apple ProRAW carrying its local tone map (`ProfileGainTableMap`): its import turns Camera
    /// local tone mapping on.
    pub proraw_local_tone: bool,
    /// The sharpening, noise reduction, clarity and texture a raw's camera recorded in it (`crd:` XMP,
    /// [`crate::camera_detail`]): its import look starts from them when the Import setting asks.
    pub camera_detail: Option<lightcraft_develop::CameraDetail>,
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
    /// How the stored image is turned into the oriented one `width × height` describes (the
    /// file's EXIF orientation, as the decoder applies it); `None` when not known. Lightroom's
    /// saved Upright matrices are in the stored frame ([`crate::crs::SavedUpright`]). Unlike
    /// [`Self::orientation`] (what the file states, for face regions), it is known for every
    /// file the decoder reads.
    pub frame_orientation: Option<lightcraft_geom::Orientation>,
    /// A DNG that LightCraft wrote itself (its Software tag says so): the writer keeps no Exif IFD or
    /// MakerNote, so the file holds no film recipe whatever its source raw had.
    pub generated_dng: bool,
    /// The raw metadata's merge flag used for lens lookup. Only a decoded DNG can
    /// certify absence. A failed read or an embedded preview tells us nothing.
    pub panorama: Option<bool>,
}

impl ProbeInfo {
    /// The stored image's frame: its orientation and its size before that orientation, when both
    /// are known (see [`crate::sidecar::SidecarData::set_frame`]).
    pub fn stored_frame(&self) -> Option<crate::sidecar::StoredFrame> {
        crate::sidecar::StoredFrame::of_shown(self.frame_orientation?, f64::from(self.width), f64::from(self.height))
    }

    /// [`ProbeInfo::as_shot_wb`] as settings on `process` read it ([`lightcraft_pipeline::SourceInfo::as_shot`]).
    pub(crate) fn as_shot_wb_on(&self, process: lightcraft_develop::ProcessVersion) -> Option<(f64, f64)> {
        self.as_shot_wb.map(|read| lightcraft_pipeline::as_shot_on(process, read, self.earlier_as_shot_wb))
    }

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
