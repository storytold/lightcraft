//! Source proxies and render jobs.
//!
//! Sources are decoded (or generated) once per level and cached in memory LRUs: `Thumb` (≤ 512 px
//! long edge) for the grid and filmstrip, `Preview` (≤ 2560 px) for the loupe, `Full` (native
//! resolution, the last one only) for exports larger than a preview. A [`RenderJob`] is
//! self-contained and `Send`: frontends run it on a worker thread; if the source wasn't cached yet
//! the job loads it and hands it back in the [`RenderResult`] so the cache can keep it.
//!
//! Rendered thumbnails are cached too ([`lightcraft_preview::PreviewCache`]: memory LRU, plus a
//! disk cache in the library's `thumbs/` folder), keyed by the photo's content hash, the develop
//! settings hash, the size and [`RENDER_CACHE_VERSION`] — so reopening a library shows its grid
//! without decoding a single original, and an edit simply produces a new key.
//!
//! Opening a photo shows something at once ([`QuickJob`]): the loupe's last render for the current
//! settings (kept in the same cache under a size-independent "view" key), else the camera's
//! embedded JPEG for an unedited raw, else a thumbnail-level render — while the real render is
//! prepared. Grid thumbnails of unedited raws likewise start from the embedded preview.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::{Quality, RenderRequest, Rendered, SourceInfo, StageCache};
use lightcraft_preview::{Hash128, Hasher128, Lru, PreviewCache};
use lightcraft_raster::{Histogram, Rgb32f, Rgba8};
pub use lightcraft_raw::dcp::DcpProfile;
use serde::{Deserialize, Serialize};

mod cache;
mod quick;
mod render;
mod session;
mod settings_hash;
mod source;
mod tone_match;

pub use cache::DenoiseIndex;
pub(crate) use cache::chosen_lens;
#[cfg(test)]
pub(crate) use cache::rendered_budget;
pub(crate) use cache::{FailedScan, FlatScan, scan_fingerprint};
pub use quick::{QuickJob, QuickSource, content_key, lens_key, source_info};
pub(crate) use quick::{decoder_key, uses_infrared};
pub use render::{ONLINE_ONLY, OriginalKeys, RenderJob, RenderResult, ScreenFrame, develop, develop_reporting, fit_cached, fit_for_display};
pub(crate) use session::FrameRead;
#[cfg(test)]
use settings_hash::SETTINGS_HASH_ENTRIES;
use settings_hash::SettingsHashes;
pub use source::{
    DISK_CACHE_BYTES, DISK_CACHE_PER_PHOTO, DecodedSource, DenoiseSpec, FACE_EDGE_STEP, FileLoader, FileProbe, MakeProduct, PairLoader,
    PreviewLoader, ProbeInfo, RENDER_CACHE_VERSION, RawDecode, ReducedLoader, SourceLevel, SourceRef, THUMB_SIZES, Twin, default_disk_cache_bytes,
    face_edge, thumb_bucket,
};
pub(crate) use source::{disk_cache_bytes, preview_extra_bytes};

/// Inputs to the automatic film measurement besides the preview pixels.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct NegativeFrame {
    crop: lightcraft_develop::Crop,
    orientation: lightcraft_geom::Orientation,
    neutral: bool,
    border: f64,
}

impl From<&DevelopSettings> for NegativeFrame {
    fn from(d: &DevelopSettings) -> Self {
        Self { crop: d.crop, orientation: d.orientation, neutral: d.negative.measure_neutral, border: d.negative.measure_border }
    }
}

/// Latest successful replacement per proxy file, shared by every virtual copy and preview worker.
pub(crate) type ProxyRefreshes = Arc<std::sync::Mutex<HashMap<std::path::PathBuf, u64>>>;

/// Virtual copies share the original's proxy and therefore its rendered-cache revision.
pub(crate) fn proxy_scope(p: &Photo) -> Hash128 {
    Hasher128::new().str(&content_key(p)).finish()
}

fn with_proxy_revision(key: Hash128, revision: u64) -> Hash128 {
    if revision == 0 { key } else { Hasher128::new().str("proxy-revision").u64((key.0 >> 64) as u64).u64(key.0 as u64).u64(revision).finish() }
}

pub struct MediaCache {
    settings_hashes: SettingsHashes,
    /// Decoded thumbnail-level sources (LRU by bytes).
    thumbs: Lru<PhotoId, DecodedSource>,
    /// Decoded previews, last use ([`lightcraft_preview::next_tick`]) and any frame that failed
    /// automatic film measurement. The failure expires with the pixels.
    previews: Vec<(PhotoId, DecodedSource, u64, Option<NegativeFrame>)>,
    /// Frames that failed automatic film measurement on a read that may not be cached (a batch, a
    /// paste), with the fingerprint of the scan read. Dropped when a preview of other pixels arrives.
    unmeasurable_scans: HashMap<PhotoId, (NegativeFrame, Hash128)>,
    /// The last full-resolution originals (exports, zoomed views; ~300 MB each at 24 MP), with
    /// their last use. Normally one; see [`Self::set_full_capacity`].
    full: Vec<(PhotoId, DecodedSource, u64)>,
    /// The one source the White Balance Selector reads that the preview slot does not have: one it loaded that the slot
    /// refuses (a fallback without the denoised picture the photo has on record), or the photo's thumbnail-level source
    /// after its preview-level load failed. With what it was decoded for. Only the selector reads it: it is never a source
    /// a render stands on ([`Self::standing_source`]).
    wb_held: Option<(PhotoId, crate::wb_sample::WbSourceKey, DecodedSource)>,
    /// How many full-resolution originals to keep (LRU, at least one).
    full_capacity: usize,
    /// The photo the loupe shows ([`Self::set_on_screen`]): its original is not evicted for the budget.
    on_screen: Option<PhotoId>,
    /// How many previews to keep (LRU).
    pub preview_capacity: usize,
    /// Bytes all decoded sources and rendered previews in memory may take together (the cache
    /// share of [`crate::memory::budget`]); the least recently used entry of any of them goes first.
    budget: usize,
    pub file_loader: Option<FileLoader>,
    /// What grid thumbnails load files with (see [`ReducedLoader`]); `None`: [`Self::file_loader`].
    pub reduced_loader: Option<ReducedLoader>,
    pub file_probe: Option<FileProbe>,
    pub preview_loader: Option<PreviewLoader>,
    /// Whether a file is online only in a cloud folder ([`crate::cloud_files::path_is_placeholder`]; tests swap it):
    /// grid thumbnails then come only from the thumbnail cache ([`RenderJob::cache_only`]).
    pub online_only: fn(&std::path::Path) -> bool,
    /// Reads a photo file's bytes (Photo Merge); `None` = the local file system.
    pub file_bytes: Option<crate::merge::ByteReader>,
    /// The library's smart previews folder (originals offline: render from the proxy).
    pub smart_dir: Option<std::path::PathBuf>,
    /// Changes when the Smart Previews folder or current library changes, so a worker that
    /// captured the folder can tell, under the write lock, that its write would land in a retired one.
    pub smart_folder_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Whether originals (and smart previews) are on disk: cached and checked off the UI thread
    /// in the app (see [`crate::availability`]).
    pub availability: crate::availability::Availability,
    /// Compatible, decodable smart previews: background-checked for UI status in the app.
    pub smart_availability: crate::smart::Availability,
    scenes: Vec<lightcraft_scenes::Scene>,
    /// Rendered thumbnails (memory, plus disk once a library is attached).
    pub rendered: Arc<PreviewCache>,
    /// Invalidates old proxy decodes without giving workers ownership of the media cache.
    pub(crate) proxy_refreshes: ProxyRefreshes,
    /// Which photos have a cached denoised picture, and how to read it.
    pub denoise: DenoiseIndex,
    /// Imported camera profiles by id ([`crate::cmd::dcp_profiles`]), handed to the decoder of photos using them.
    pub camera_profiles: std::collections::HashMap<String, LoadedCameraProfile>,
    /// The imported creative profiles (`.cube` LUTs, profiles read from XMP) a render can resolve a profile id to
    /// ([`crate::cmd::lut_profiles`]): this session's own catalogue. Each render job takes a snapshot of it
    /// ([`MediaCache::with_profiles`]) for its pixels and its cache keys alike.
    pub imported_profiles: lightcraft_pipeline::imported::ImportedProfiles,
}

/// An imported camera profile ready for the decoder, with a fingerprint of its file: decoded sources and cached renders
/// made with it carry the fingerprint, so a profile deleted, or replaced by another under the same id, never has
/// its old pictures stand in.
#[derive(Clone, Debug)]
pub struct LoadedCameraProfile {
    pub profile: Arc<DcpProfile>,
    /// Never 0 (0 is "no camera profile" in a render key).
    pub fingerprint: u64,
}

impl LoadedCameraProfile {
    /// Parse a `.dcp` file's bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, lightcraft_raw::dcp::DcpError> {
        let profile = lightcraft_raw::dcp::parse_dcp(bytes)?;
        Ok(LoadedCameraProfile { profile: Arc::new(profile), fingerprint: Hasher128::new().update(bytes).finish().0 as u64 | 1 })
    }
}

#[cfg(test)]
mod thumbnail_hash_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod curve_input_tests;
