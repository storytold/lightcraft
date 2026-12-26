use super::render::{RenderJob, RenderResult};
use super::source::{PreviewLoader, SourceLevel};
use super::{Arc, Deserialize, Hash128, Hasher128, Histogram, Photo, PhotoId, PreviewCache, Rendered, Rgba8, Serialize, Source, SourceInfo};

/// Where a [`QuickJob`]'s stand-in image came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuickSource {
    /// The photo's own develop render for its current settings (cached view or thumbnail render).
    Cached,
    /// The camera's embedded JPEG (unedited raws).
    Embedded,
    /// A thumbnail-level develop render made for the occasion.
    Small,
}

/// Something to show *now* for a photo while its real render is prepared. Tried in order: cached
/// renders, the embedded preview of an unedited raw, a thumbnail-level render.
#[derive(Clone)]
pub struct QuickJob {
    pub request_id: u64,
    pub photo: PhotoId,
    pub key: u64,
    /// Cached renders to try first, in order: (cache, key).
    pub cached: Vec<(Arc<PreviewCache>, Hash128)>,
    /// Embedded preview of an unedited raw: (path, loader, max edge).
    pub embedded: Option<(String, PreviewLoader, usize)>,
    /// Where a decoded [`Self::embedded`] preview is kept in memory, so stepping back to a photo
    /// shows its camera JPEG again without reading and decoding it (culling goes back and forth):
    /// the cache (memory only, never its disk), the key for this photo and edge, and the cache's
    /// generation when the job was made (a Discard Preview Cache since then keeps the picture out).
    pub embedded_cache: Option<(Arc<PreviewCache>, Hash128, u64)>,
    /// Whether [`Self::embedded_cache`] keeps the decoded preview on disk too: a grid thumbnail,
    /// so a folder seen before fills in from small files at once instead of every raw being read
    /// and its camera JPEG decoded again (the loupe's large stand-ins stay in memory).
    pub embedded_on_disk: bool,
    /// Import tiles need this many pixels when a render can provide them. `None` accepts any
    /// camera JPEG immediately (ordinary transient stand-ins and preview-only imports).
    /// An undersized JPEG remains the fallback if the render fails or is unavailable.
    pub minimum_embedded_edge: Option<usize>,
    /// Last resort: run this thumbnail job.
    pub small: Option<Box<RenderJob>>,
    /// The original's path and the check of whether it is online only: then only kept pictures answer (the cached
    /// renders and a kept embedded preview) and the file is never read ([`RenderJob::cache_only`]).
    pub cache_only: Option<(super::render::CacheOnly, String)>,
    /// LightCraft's own view render to match an embedded preview's tone and colour to (the loupe's
    /// full-size camera JPEG, issue #5629): (cache, key, the original's key when that one is salted
    /// for an offline Smart Preview). Applied to the picture shown, never to a copy kept in
    /// [`Self::embedded_cache`].
    pub tone_reference: Option<(Arc<PreviewCache>, Hash128, Option<Hash128>)>,
}

/// A [`QuickJob::tone_reference`] job's failure: the render to match the camera JPEG to is not
/// kept (or is of another shape), so nothing is shown rather than the camera's own look.
const NO_TONE_REFERENCE: &str = "no render to match the camera preview to";

impl QuickJob {
    /// The stand-in, from the first source that has one. A panic inside is this job's failure
    /// (see [`RenderJob::run`]).
    pub fn run(self) -> RenderResult {
        let (request_id, photo, key) = (self.request_id, self.photo, self.key);
        crate::guard::catch("the render", || self.run_unguarded()).unwrap_or_else(|e| RenderResult {
            request_id,
            source_key: None,
            photo,
            level: SourceLevel::Thumb,
            key,
            rendered: Err(e),
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            frame: None,
            slide_photo: None,
        })
    }

    fn run_unguarded(self) -> RenderResult {
        let (photo, key) = (self.photo, self.key);
        let request_id = self.request_id;
        let done = |rendered: Result<Rendered, String>, quick| RenderResult {
            request_id,
            source_key: None,
            photo,
            level: SourceLevel::Thumb,
            key,
            rendered,
            gpu_fallback: None,
            loaded: None,
            quick,
            display: None,
            frame: None,
            slide_photo: None,
        };
        let rendered = |image: Rgba8| {
            let histogram = Histogram::of_srgb8(&image);
            Ok(Rendered { image, histogram, deep: None, alpha: None })
        };
        for (cache, k) in &self.cached {
            if let Some(img) = cache.get(*k) {
                return done(rendered(Arc::unwrap_or_clone(img)), Some(QuickSource::Cached));
            }
        }
        // (asked only once no kept picture answered: it reads the file's metadata)
        let cache_only = || self.cache_only.as_ref().is_some_and(|(only, path)| (only.check)(std::path::Path::new(path)));
        let mut embedded_fallback = None;
        if let Some((path, loader, edge)) = &self.embedded {
            let kept =
                self.embedded_cache.as_ref().and_then(|(cache, k, _)| if self.embedded_on_disk { cache.get(*k) } else { cache.get_memory(*k) });
            let image = match kept {
                Some(img) => Some(Arc::unwrap_or_clone(img)),
                None if cache_only() => {
                    // what Build Previews kept at a larger size, shrunk
                    let larger = self.cache_only.as_ref().zip(self.cached.first()).and_then(|((only, _), (cache, _))| only.kept_larger(cache, *edge));
                    if let Some(image) = larger {
                        return done(rendered(image), Some(QuickSource::Cached));
                    }
                    None
                }
                None => {
                    let image = loader(path, *edge);
                    // written for the generation the job was made in: a cache cleared meanwhile stays clear
                    if let (Some(image), Some((cache, k, generation))) = (&image, &self.embedded_cache) {
                        if self.embedded_on_disk {
                            cache.put_deferred_at(*generation, *k, Arc::new(image.clone()));
                        } else {
                            cache.put_memory_at(*generation, *k, Arc::new(image.clone()));
                        }
                    }
                    image
                }
            };
            if let Some(image) = image {
                if self.minimum_embedded_edge.is_none_or(|minimum| image.width.max(image.height) >= minimum) {
                    let mut image = image;
                    // asked to match LightCraft's render: without one to match (or of another
                    // shape) the camera's own look must not show over it (issue #5629)
                    if let Some((cache, key, original)) = &self.tone_reference {
                        // (the original's render first, as the loupe's cached view takes it)
                        let reference = original.and_then(|k| cache.get(k)).or_else(|| cache.get(*key));
                        let matched = reference.is_some_and(|reference| super::tone_match::match_tone(&mut image, &reference));
                        if !matched {
                            return done(Err(NO_TONE_REFERENCE.into()), None);
                        }
                    }
                    return done(rendered(image), Some(QuickSource::Embedded));
                }
                embedded_fallback = Some(image);
            }
        }
        if let Some(job) = self.small.filter(|_| !cache_only()) {
            let r = job.run();
            if r.rendered.is_ok() || embedded_fallback.is_none() {
                return RenderResult { request_id, key, quick: Some(QuickSource::Small), ..r };
            }
        }
        if let Some(image) = embedded_fallback {
            return done(rendered(image), Some(QuickSource::Embedded));
        }
        done(Err(if cache_only() { super::render::ONLINE_ONLY } else { "no quick preview" }.into()), None)
    }
}

/// The thumbnail cache's key for the camera JPEG standing for the thumbnail of cache key `k`.
pub(super) fn embedded_thumb_key(k: Hash128) -> Hash128 {
    Hasher128::new().str("embedded-thumb").u64((k.0 >> 64) as u64).u64(k.0 as u64).finish()
}

/// Whether these settings request an infrared camera look from the photo's raw decoder. An imported camera profile
/// replaces the fitted look, so the setting stays stored but is not in use while one is chosen.
pub(crate) fn uses_infrared(p: &Photo, settings: &super::DevelopSettings) -> bool {
    p.fitted_look() && settings.infrared && !crate::cmd::dcp_profiles::is_dcp_id(&settings.profile.id)
}

pub(crate) fn decoder_key(p: &Photo) -> u64 {
    decoder_key_for(p, &p.develop)
}

/// Distinguish ORF interpretations and infrared fits while preserving the stock decoder keys.
/// This is separate from file content and from products made directly from the mosaic.
pub(super) fn decoder_key_for(p: &Photo, settings: &super::DevelopSettings) -> u64 {
    let orf = p.format.eq_ignore_ascii_case("ORF");
    let infrared = uses_infrared(p, settings);
    if !orf && !infrared {
        return 0;
    }
    // Spread the status bit: this salt is XORed with frontend dimensions, so adjacent
    // integers could cancel a small resize occurring at the same time as a recheck.
    let mut key = Hasher128::new();
    if orf {
        key.str(lightcraft_raw::ORF_DECODER_VERSION).u64(u64::from(p.preview_only.is_some()));
    }
    if infrared {
        key.str("infrared");
    }
    let h = key.finish();
    ((h.0 as u64) ^ ((h.0 >> 64) as u64)) | 1
}

/// Which decode of a photo a loaded source is: its file's content, decoder identity and database lens profile
/// ([`lens_key`]; the decode fits the starting colour through it). A job's source is kept only when this still
/// matches when the job finishes ([`super::Session::accept`]), so a decode started before a profile change never
/// returns to the cache after `cmd::lens_refresh` has dropped the photo's sources.
pub(super) fn source_identity(p: &Photo, settings: &super::DevelopSettings) -> Hash128 {
    let mut k = Hasher128::new();
    k.str(&content_key(p));
    let decoder = decoder_key_for(p, settings);
    if decoder != 0 {
        k.str("decoder").u64(decoder);
    }
    if let Some(raw) = crate::smart::raw_interpretation(p) {
        k.str("raw-interpretation").u64(u64::from(raw));
    }
    let lens = lens_key(p);
    if lens != 0 {
        k.u64(lens);
    }
    k.finish()
}

pub fn content_key(p: &Photo) -> String {
    match (&p.content_hash, &p.source) {
        (Some(h), _) => h.clone(),
        (None, Source::Demo { scene }) => format!("demo:{scene}"),
        (None, Source::File { path }) => format!("file:{path}:{}", p.file_size),
    }
}

/// What a photo's lens profile adds to its render and thumbnail keys: a database profile (0 without one), with the
/// correction on or off: a raw's starting colour is fitted through the profile's vignetting either way
/// (`camera_preview::starting_colour`), so the decoded picture depends on it. When a database update gives the
/// photo another profile, its cached renders and thumbnails no longer match. (The file's own correction changes only with the file, which the content
/// key covers, so it adds nothing and existing thumbnails stay valid.)
pub fn lens_key(p: &Photo) -> u64 {
    match &p.embedded_lens {
        Some(l) if l.source.from_database() => {
            let k = Hasher128::new().str("lens").str(&format!("{l:?}")).finish();
            (k.0 as u64) ^ ((k.0 >> 64) as u64) | 1
        }
        _ => 0,
    }
}

/// [`lens_key`] for a render of `p` with `settings`: with spots, also the catalog's size and lens data the spot area
/// limit is measured on ([`spot_basis`]), which decide which spots render. Reading the file's own lens data into the
/// catalog leaves the content key as it was but can leave out other spots, so those renders and thumbnails are made
/// afresh. Without spots it is [`lens_key`]: those photos keep their keys and cached files.
pub(crate) fn render_lens_key(p: &Photo, settings: &super::DevelopSettings) -> u64 {
    let lens = lens_key(p);
    if settings.spots.is_empty() {
        return lens;
    }
    let k = Hasher128::new().str("spot-basis").str(&format!("{:?}", spot_basis(p))).finish();
    (lens ^ (k.0 as u64) ^ ((k.0 >> 64) as u64)) | 1
}

pub fn source_info(p: &Photo) -> SourceInfo {
    // Procedural demo scenes are scene-referred HDR (like raw files): use the filmic tone map.
    // (They are drawn afresh at every size, so they have no original size.)
    // (the spot area limit is measured on the catalog's facts at every size: `spot_basis`)
    let spot_basis = Some(std::sync::Arc::new(spot_basis(p)));
    if matches!(p.source, Source::Demo { .. }) {
        return SourceInfo { raw: true, spot_basis, ..Default::default() };
    }
    // the thumbnail and preview levels are smaller copies: noise reduction works in the original's pixels (#960)
    let native_long = Some(p.width.max(p.height) as usize).filter(|&n| n > 0);
    let native_size = (p.width > 0 && p.height > 0).then_some((p.width as usize, p.height as usize));
    SourceInfo { native_long, native_size, spot_basis, ..header_info(p) }
}

/// What the spot area limit measures photo `p`'s spots on, in the catalog's commands and in every render of it: the
/// catalog's size and lens data ([`lightcraft_pipeline::spots::SpotBasis`]). A render corrects its pixels with the
/// lens data its decode found ([`super::source::pinned_lens`]), which the catalog doesn't know.
pub(crate) fn spot_basis(p: &Photo) -> lightcraft_pipeline::spots::SpotBasis {
    lightcraft_pipeline::spots::SpotBasis { size: (p.width as usize, p.height as usize), lens: p.embedded_lens.as_deref().copied() }
}

fn header_info(p: &Photo) -> SourceInfo {
    // A raw shown from its embedded preview is a rendered (display-referred) JPEG: relative white
    // balance and the display tone curve, like any other rendered file.
    if p.develops_raw() {
        let relative = p.relative_wb();
        let (temp, tint) = if relative { (6500.0, 0.0) } else { p.as_shot_wb.unwrap_or((5500.0, 0.0)) };
        SourceInfo {
            raw: true,
            as_shot_temp: temp,
            as_shot_tint: tint,
            lens: p.embedded_lens.as_deref().copied(),
            relative_wb: relative,
            // (a fitted-look raw edited in Kelvin: its camera's matrices give the scale, see `files::WbScaleOf`)
            legacy_relative_wb: p.fitted_look() && !relative,
            ..Default::default()
        }
    } else {
        SourceInfo::default()
    }
}
