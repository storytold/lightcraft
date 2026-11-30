//! Camera colour profiles of our own, pooled from many photos of one camera model.
//!
//! A raw file without colour matrices (Sony ARW, Nikon NEF, Fujifilm RAF, Canon CRW) gets its look fitted to its own embedded camera
//! JPEG (`camera_preview`), but one photo shows too little of some colours: a lime shirt covering a
//! few dozen proxy pixels next to a hillside of foliage at the same hue. `lightcraft-cli calibrate`
//! pools the colour pairs of many photos per model and fits one matrix and hue/saturation/value
//! table; photos of that model then only fit their tone and chroma curves.
//!
//! Profiles are JSON files (`<model>.json`) in [`dir`]: `LIGHTCRAFT_CAMERA_PROFILES`, else
//! `<config>/camera-profiles`; a local profile replaces the one built in ([`BUNDLED`], from
//! `assets/camera-profiles/`). They are read once per process for the folder they are looked up
//! in; a damaged or hostile file is ignored with a warning. They hold aggregate colour statistics
//! only, never image content.
use lightcraft_color::Mat3;
use lightcraft_pipeline::tone::CameraTone;
use lightcraft_raw::profile::HsvTable;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Format version of the profile files.
const VERSION: u32 = 1;
/// Largest profile file read (a 5 × 72 × 5 table is ~60 KB of JSON).
const MAX_FILE: u64 = 4 << 20;

/// Profiles built into LightCraft (`assets/camera-profiles/`, see `assets/ATTRIBUTION.md`):
/// `(model, JSON)`.
pub const BUNDLED: &[(&str, &str)] = &[
    ("Canon EOS D60", include_str!("../../../assets/camera-profiles/Canon_EOS_D60.json")),
    ("ILCA-99M2", include_str!("../../../assets/camera-profiles/ILCA-99M2.json")),
    ("ILCE-7CR", include_str!("../../../assets/camera-profiles/ILCE-7CR.json")),
    ("ILCE-7M4", include_str!("../../../assets/camera-profiles/ILCE-7M4.json")),
    ("ILCE-7RM5", include_str!("../../../assets/camera-profiles/ILCE-7RM5.json")),
    ("NIKON D5300", include_str!("../../../assets/camera-profiles/NIKON_D5300.json")),
    ("NIKON Z 6_2", include_str!("../../../assets/camera-profiles/NIKON_Z_6_2.json")),
    ("NIKON Z 8", include_str!("../../../assets/camera-profiles/NIKON_Z_8.json")),
    ("X-H2S", include_str!("../../../assets/camera-profiles/X-H2S.json")),
    ("X-T4", include_str!("../../../assets/camera-profiles/X-T4.json")),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraProfile {
    pub version: u32,
    /// The camera model as the files report it (Exif `Model`), e.g. `ILCE-7M4`.
    pub model: String,
    /// Photos and colour pairs the profile was fitted on.
    pub files: usize,
    pub samples: usize,
    /// White-balanced camera RGB (with the baseline exposure) → linear Rec.2020, rows.
    matrix: [[f64; 3]; 3],
    /// Hue/saturation/value correction after `matrix` (linear ProPhoto RGB).
    pub hue_sat: Option<HsvTable>,
    /// The camera's tone curve pooled over the photos (scene luminance after `matrix` → the camera JPEG's): a photo
    /// follows it past what its own JPEG shows, and takes it whole when its JPEG teaches no curve. Absent in profiles
    /// fitted before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<CameraTone>,
}

impl CameraProfile {
    pub fn new(model: &str, files: usize, samples: usize, matrix: Mat3, hue_sat: Option<HsvTable>) -> CameraProfile {
        CameraProfile { version: VERSION, model: model.to_owned(), files, samples, matrix: matrix.0, hue_sat, tone: None }
    }

    /// The profile with its pooled tone curve.
    pub fn with_tone(self, tone: Option<CameraTone>) -> CameraProfile {
        CameraProfile { tone, ..self }
    }

    pub fn matrix(&self) -> Mat3 {
        Mat3(self.matrix)
    }

    /// Whether the data is usable (bounded matrix, table shape matching its data).
    fn valid(&self) -> bool {
        let matrix = self.matrix.iter().flatten().all(|v| v.is_finite() && v.abs() < 8.0) && Mat3(self.matrix).inverse().is_some();
        let table = self.hue_sat.as_ref().is_none_or(|t| {
            let dims = (1..=4096).contains(&t.hue_divisions) && (2..=4096).contains(&t.sat_divisions) && (1..=4096).contains(&t.val_divisions);
            let len = t.hue_divisions.checked_mul(t.sat_divisions).and_then(|n| n.checked_mul(t.val_divisions));
            dims && len == Some(t.data.len()) && t.data.iter().flatten().all(|v| v.is_finite()) && t.data.iter().all(|e| e[1] >= 0.0 && e[2] >= 0.0)
        });
        self.version == VERSION && !self.model.is_empty() && matrix && table
    }
}

/// LightCraft's configuration folder (settings, GPU marker, camera profiles); one helper for the app.
pub use crate::config::config_dir;

/// Where camera profiles are read from and written to.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("LIGHTCRAFT_CAMERA_PROFILES").map(PathBuf::from).or_else(|| config_dir().map(|d| d.join("camera-profiles")))
}

/// Canonical model key shared by metadata, pairs and profile lookup. Case and interior
/// whitespace are significant: distinct Exif model strings must stay distinct.
pub(crate) fn model_key(model: &str) -> &str {
    model.trim()
}

/// File name of `model`'s profile: letters, digits, `-` and `_` kept, anything else `_`.
pub fn file_name(model: &str) -> String {
    let name: String = model_key(model).chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("{name}.json")
}

/// Read and validate a profile file.
pub fn load(path: &Path) -> Result<CameraProfile, String> {
    let size = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    if size > MAX_FILE {
        return Err(format!("{}: {size} bytes is too large for a camera profile", path.display()));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&bytes, &path.display().to_string())
}

/// Parse and validate a profile's JSON (`origin` names it in errors).
fn parse(json: &[u8], origin: &str) -> Result<CameraProfile, String> {
    let profile: CameraProfile = serde_json::from_slice(json).map_err(|e| format!("{origin}: {e}"))?;
    if !profile.valid() {
        return Err(format!("{origin}: not a usable camera profile (version {}, model {:?})", profile.version, profile.model));
    }
    Ok(profile)
}

/// Model spelling with case and spacing folded away, for matching EXIF variants.
fn normalized_model(model: &str) -> String {
    model.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase()
}

/// EXIF spellings that differ by more than case and spacing, as `(spelling, bundled model)`.
const ALIASES: &[(&str, &str)] = &[
    ("NIKON Z8", "NIKON Z 8"),
    ("NIKON Z 6-2", "NIKON Z 6_2"),
    ("NIKON Z 6 2", "NIKON Z 6_2"),
    ("Nikon Z8", "NIKON Z 8"),
    ("Nikon Z 6-2", "NIKON Z 6_2"),
    ("Nikon Z 6 2", "NIKON Z 6_2"),
];

/// Normalize a model name for local profile lookup (case, whitespace, and separator folding).
fn normalize_for_lookup(model: &str) -> String {
    normalized_model(model).replace(['-', ' '], "_")
}

/// Normalize a model name for local profile matching: [`ALIASES`] applied as for bundled
/// profiles, then case, whitespace and separators folded to `_`, so a profile saved under one
/// spelling ("NIKON Z8", `NIKON_Z8.json`) is found by another ("NIKON Z 8").
fn normalize_for_local_match(model: &str) -> String {
    let folded = normalize_for_lookup(model);
    ALIASES.iter().find(|(spelling, _)| normalize_for_lookup(spelling) == folded).map_or(folded, |(_, canonical)| normalize_for_lookup(canonical))
}

/// Resolve an EXIF model spelling to the canonical model spelling using
/// [`ALIASES`], so spellings that differ by more than case and spacing
/// (for example "NIKON Z8" versus "NIKON Z 8") match the same profile.
fn canonical_model(model: &str) -> &str {
    let needle = normalized_model(model);
    ALIASES.iter().find(|(spelling, _)| normalized_model(spelling) == needle).map_or(model, |(_, canonical)| *canonical)
}

/// The built-in profile for `model`, if any.
fn bundled(model: &str) -> Option<CameraProfile> {
    let needle = normalized_model(model);
    let needle =
        ALIASES.iter().find(|(spelling, _)| normalized_model(spelling) == needle).map_or(needle, |(_, canonical)| normalized_model(canonical));
    let (_, json) = BUNDLED.iter().find(|(m, _)| normalized_model(m) == needle)?;
    parse(json.as_bytes(), &format!("built-in profile {model}")).inspect_err(|e| eprintln!("lightcraft: ignoring camera profile {e}")).ok()
}

/// Write `profile` to `dir` (created if needed) as `<model>.json`; returns the path.
pub fn save(profile: &CameraProfile, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(file_name(&profile.model));
    let json = serde_json::to_vec_pretty(profile).map_err(|e| e.to_string())?;
    // a fresh temp file renamed over the profile: never a fixed `.tmp` name, which a planted link
    // would have written through
    lightcraft_catalog::safe_file::write_atomic(&path, &json).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Profiles already read, per folder they were read from and model: a lookup pointed at another
/// folder (a test's temporary directory) must not return the profile read from this one.
type Cache = HashMap<(Option<PathBuf>, String), Option<Arc<CameraProfile>>>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The profile for camera `model`: from [`dir`], else built in; read once per process.
pub fn get(model: &str) -> Option<Arc<CameraProfile>> {
    // Capture the process fingerprint before a profile can enter the lookup cache.
    stable_profile_key();
    get_from(model, dir().as_deref())
}

/// The profile for camera `model` read from `directory`, else built in; read once per process for
/// that folder.
///
/// `directory` is the profile folder to search for a local profile; [`dir`] resolves it from
/// [`LIGHTCRAFT_CAMERA_PROFILES`] or the config folder. Separating it lets tests point the lookup
/// at a temporary directory without changing process environment variables.
fn get_from(model: &str, directory: Option<&Path>) -> Option<Arc<CameraProfile>> {
    let model = model_key(model);
    if model.is_empty() {
        return None;
    }
    // EXIF spellings that differ by more than case and spacing (for example
    // "NIKON Z8") resolve to the canonical model ("NIKON Z 8") before the
    // local lookup, and the profile's own model is compared through the same
    // aliases, so a local profile saved under either spelling is found
    // instead of falling back to the bundled profile.
    let model = canonical_model(model);
    let key = (directory.map(Path::to_path_buf), model.to_owned());
    let mut cache = cache().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(hit) = cache.get(&key) {
        return hit.clone();
    }
    // Scan the directory for a local profile. Candidates are regular .json files
    // ranked so a normalized stem match (case, whitespace and separator folding)
    // beats a model-name match; within a rank the sorted path order decides.
    // Selection therefore never depends on read_dir iteration order, and only
    // regular files are loaded, so a FIFO or directory named like a profile
    // cannot block while the cache mutex is held.
    let profile = {
        let needle = normalize_for_local_match(model);
        directory.and_then(|d| {
            let mut entries: Vec<_> = std::fs::read_dir(d).ok()?.flatten().collect();
            entries.sort_by_key(|e| e.path());
            let mut ranked: Vec<(u8, PathBuf)> = Vec::new();
            for e in &entries {
                let path = e.path();
                if path.extension().is_none_or(|x| x != "json") || !path.is_file() {
                    continue;
                }
                let rank = if path.file_stem().is_some_and(|s| normalize_for_local_match(&s.to_string_lossy()) == needle) { 1 } else { 2 };
                ranked.push((rank, path));
            }
            ranked.sort();
            for (_, path) in ranked {
                if let Some(p) = load(&path).ok().filter(|p| normalize_for_local_match(&p.model) == needle) {
                    return Some(Arc::new(p));
                }
            }
            None
        })
    };
    let profile = profile.or_else(|| bundled(model).map(Arc::new));
    cache.insert(key, profile.clone());
    profile
}

/// Identity of the camera-profile lookup cache and of the currently loaded lens database.
/// The camera profiles already loaded by this process outlive file changes on disk. A lens
/// reload changes only the lens part of the key used by thumbnails and rendered views.
pub fn cache_key() -> u64 {
    cache_key_with_lens(stable_profile_key(), crate::lens_profiles::cache_key())
}

fn stable_profile_key() -> u64 {
    static KEY: OnceLock<u64> = OnceLock::new();
    *KEY.get_or_init(|| cache_key_for(dir().as_deref()))
}

fn cache_key_with_lens(profile_key: u64, lens_key: u64) -> u64 {
    lightcraft_preview::Hasher128::new().str("camera-profiles-with-lens-v2").u64(profile_key).u64(lens_key).finish().0 as u64
}

fn cache_key_for(directory: Option<&Path>) -> u64 {
    let entries = directory.and_then(|d| std::fs::read_dir(d).ok());
    let mut files: Vec<(String, u64, std::time::Duration)> = entries
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            Some((e.file_name().to_string_lossy().into_owned(), meta.len(), modified))
        })
        .collect();
    files.sort();
    let mut h = lightcraft_preview::Hasher128::new();
    for (name, len, modified) in &files {
        h.str(name).u64(*len).u64(modified.as_secs()).u64(u64::from(modified.subsec_nanos()));
    }
    for (model, json) in BUNDLED {
        h.str(model).str(json);
    }
    h.finish().0 as u64
}

/// What one raw contributed. A tone-only photo does not count toward the colour fit's minimum.
#[derive(Clone, Debug, PartialEq)]
pub struct Added {
    pub model: String,
    pub colour: bool,
}

#[derive(Default)]
struct Model {
    files: usize,
    pairs: Vec<Pair>,
    tone: Vec<ToneSample>,
}

/// One colour pair: white-balanced camera RGB, and the camera JPEG's linear Rec.2020 colour.
pub type Pair = ([f64; 3], [f64; 3]);
/// White-balanced camera RGB paired with the camera JPEG's luminance.
pub type ToneSample = ([f64; 3], f64);

/// The colour pairs of one photo, as pooled for a fit and as shared in a pairs file
/// (`lightcraft-cli calibrate --pairs`, see [`crate::camera_pairs`]).
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoPairs {
    /// The camera model as the file reports it (Exif `Model`).
    pub model: String,
    /// Identifies the photo for de-duplication: a 128-bit hash of the raw file's bytes (32 hex digits). It is
    /// not the file name, path or any metadata.
    pub id: String,
    /// Sony's Dynamic Range Optimizer was on for the photo (`None`: the file doesn't say).
    pub dro: Option<bool>,
    pub pairs: Vec<Pair>,
    pub tone: Vec<ToneSample>,
}

/// The photos read, and their colour pairs, pooled per camera model by [`Pool::fit`].
#[derive(Default)]
pub struct Pool {
    photos: Vec<PhotoPairs>,
}

/// Maximum per photo for colour pairs and, separately, tone samples.
pub(crate) const PAIRS_PER_FILE: usize = 4000;

/// Pairs are held at single precision, so pairs read back from a pairs file are bit-for-bit those
/// sampled from the raw and the same profile comes out of either.
fn single(pair: Pair) -> Pair {
    let f = |v: [f64; 3]| v.map(|x| f64::from(x as f32));
    (f(pair.0), f(pair.1))
}

/// Puts a photo's pairs in value order (all six values, compared in turn): pairs are sampled in scan order over the
/// preview, and that order would keep the photo's coarse layout in a pairs file. Pairs are ordered when they enter the
/// pool, from a raw file or a pairs file, so either route gives the same fit (the fits hold out every third pair by
/// position, so they follow the order).
pub fn canonical_order(pairs: &mut [Pair]) {
    pairs.sort_by(pair_order);
}

fn pair_order(a: &Pair, b: &Pair) -> Ordering {
    let key = |p: &Pair| -> [f64; 6] { [p.0[0], p.0[1], p.0[2], p.1[0], p.1[1], p.1[2]] };
    key(a).iter().zip(&key(b)).map(|(x, y)| x.total_cmp(y)).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

/// The pool's order: model, then id. Records of one photo can differ (pairs files of different builds, say), so they
/// are ordered too and the first is the one used, whatever order they arrived in: most pairs, then the lowest values
/// (each record's pairs in [`canonical_order`]), then its DRO flag.
pub(crate) fn canonical_tone(samples: &mut [ToneSample]) {
    samples.sort_by(tone_order);
}

fn tone_order(a: &ToneSample, b: &ToneSample) -> Ordering {
    a.0.iter().zip(&b.0).map(|(x, y)| x.total_cmp(y)).find(|o| o.is_ne()).unwrap_or_else(|| a.1.total_cmp(&b.1))
}

fn photo_order(a: &PhotoPairs, b: &PhotoPairs) -> Ordering {
    (&a.model, &a.id)
        .cmp(&(&b.model, &b.id))
        .then_with(|| b.pairs.len().cmp(&a.pairs.len()))
        .then_with(|| a.pairs.iter().zip(&b.pairs).map(|(x, y)| pair_order(x, y)).find(|o| o.is_ne()).unwrap_or(Ordering::Equal))
        .then_with(|| b.tone.len().cmp(&a.tone.len()))
        .then_with(|| a.tone.iter().zip(&b.tone).map(|(x, y)| tone_order(x, y)).find(|o| o.is_ne()).unwrap_or(Ordering::Equal))
        .then_with(|| a.dro.cmp(&b.dro))
}

/// Every `n`-th item, `n` chosen to keep at most [`PAIRS_PER_FILE`].
fn thinned<T>(items: Vec<T>) -> impl Iterator<Item = T> {
    let step = items.len().div_ceil(PAIRS_PER_FILE).max(1);
    items.into_iter().step_by(step)
}

impl Pool {
    /// Add one raw file's colour pairs and tone samples. A photo too dark or colourless for colour pairs still gives
    /// its tone samples (the shadows the pooled curve needs) without counting toward the profile's photos. `Ok(None)`
    /// when the file can't contribute (not an ARW, NEF or RAF without colour matrices, no usable or a black-and-white
    /// camera JPEG).
    pub fn add(&mut self, bytes: &[u8]) -> Result<Option<Added>, String> {
        let mut raw = lightcraft_raw::decode(bytes).map_err(|e| e.to_string())?;
        // colour only: geometric lens corrections would stop the sensor proxy from binning (the pairs still follow
        // the warp the camera applied to its JPEG)
        let correction = crate::camera_preview::correspondence_correction(&raw, bytes);
        let lens = crate::camera_preview::lens_geometry(&raw.opcodes.list3);
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        let Some(model) = raw.metadata.model.as_deref().map(model_key).filter(|m| !m.is_empty()) else { return Ok(None) };
        let Some(samples) = crate::camera_preview::profile_samples(&raw, bytes, lens.as_ref(), correction.as_ref()) else { return Ok(None) };
        let mut pairs: Vec<_> = thinned(samples.colour).map(single).collect();
        let f32_round = |x: f64| f64::from(x as f32);
        let mut tone: Vec<_> = thinned(samples.tone).map(|(rgb, y)| (rgb.map(f32_round), f32_round(y))).collect();
        canonical_order(&mut pairs);
        canonical_tone(&mut tone);
        let colour = !pairs.is_empty();
        self.photos.push(PhotoPairs {
            model: model.to_owned(),
            id: lightcraft_preview::hash_bytes(bytes).to_string(),
            dro: lightcraft_raw::embedded_preview_dynamic_range_optimized(bytes),
            pairs,
            tone,
        });
        Ok(Some(Added { model: model.to_owned(), colour }))
    }

    /// Add photos read from a pairs file (their pairs put in [`canonical_order`]).
    pub fn add_photos(&mut self, mut photos: Vec<PhotoPairs>) {
        for photo in &mut photos {
            photo.model = model_key(&photo.model).to_owned();
            canonical_order(&mut photo.pairs);
            canonical_tone(&mut photo.tone);
        }
        self.photos.extend(photos);
    }

    /// The photos a pairs file can hold: all of [`Pool::photos`] but those with a camera model it refuses (too long,
    /// control characters). Those still count in [`Pool::fit`]; one such raw must not cost the rest of the pool its export.
    pub fn shareable_photos(&self) -> Vec<&PhotoPairs> {
        let mut photos = self.photos();
        photos.retain(|p| crate::camera_pairs::shareable_model(&p.model));
        photos
    }

    /// The pairs file ([`crate::camera_pairs`]) of the pool's [`Pool::shareable_photos`].
    pub fn pairs_file(&self) -> Result<Vec<u8>, String> {
        crate::camera_pairs::write(&self.shareable_photos())
    }

    /// Add the photos of a pairs file; returns how many it held. The pool keeps one record of a photo (same model and
    /// id), the first in [`photo_order`], so importing a file again changes nothing and files that disagree about a
    /// photo give the same result in any order. Refuse an import that would leave more than
    /// [`crate::camera_pairs::MAX_PHOTOS`] distinct photos; each holds at most [`PAIRS_PER_FILE`] pairs.
    pub fn add_pairs_file(&mut self, bytes: &[u8], origin: &str) -> Result<usize, String> {
        let photos = crate::camera_pairs::read(bytes, origin)?;
        let n = photos.len();
        let seen: HashSet<(&str, &str)> = self.photos.iter().chain(&photos).map(|p| (p.model.as_str(), p.id.as_str())).collect();
        if seen.len() > crate::camera_pairs::MAX_PHOTOS {
            return Err(format!("{origin}: {} photos is more than a pairs pool may hold ({})", seen.len(), crate::camera_pairs::MAX_PHOTOS));
        }
        self.add_photos(photos);
        self.photos.sort_by(photo_order);
        self.photos.dedup_by(|a, b| a.model == b.model && a.id == b.id);
        Ok(n)
    }

    /// Photos contributing colour or tone, in stable model and id order. Tone-only photos do not count towards the colour fit minimum.
    pub fn photos(&self) -> Vec<&PhotoPairs> {
        let mut photos: Vec<&PhotoPairs> = self.photos.iter().filter(|p| !p.pairs.is_empty() || !p.tone.is_empty()).collect();
        photos.sort_by(|a, b| photo_order(a, b));
        photos.dedup_by(|a, b| a.model == b.model && a.id == b.id);
        photos
    }

    /// Fit a profile per model with at least `min_files` photos.
    pub fn fit(&self, min_files: usize) -> Vec<Result<CameraProfile, String>> {
        let mut grouped = std::collections::BTreeMap::<&str, Model>::new();
        for photo in self.photos() {
            let m = grouped.entry(&photo.model).or_default();
            m.files += usize::from(!photo.pairs.is_empty());
            m.pairs.extend_from_slice(&photo.pairs);
            m.tone.extend_from_slice(&photo.tone);
        }
        let models = grouped;
        models
            .into_iter()
            .filter(|(_, m)| m.files >= min_files)
            .map(|(model, m)| {
                let (matrix, hue_sat) = crate::camera_preview::fit_profile(&m.pairs).ok_or_else(|| format!("{model}: no usable colour fit"))?;
                let tone = crate::camera_preview::fit_profile_tone(&m.tone, &matrix);
                Ok(CameraProfile::new(model, m.files, m.pairs.len(), matrix, hue_sat).with_tone(tone))
            })
            .collect()
    }

    /// Add another pool's photos and pairs (pools filled on separate threads).
    pub fn merge(&mut self, other: Pool) {
        self.photos.extend(other.photos);
    }

    /// Photos read per model.
    pub fn files(&self) -> Vec<(String, usize)> {
        let mut v: Vec<(String, usize)> = Vec::new();
        for photo in self.photos().into_iter().filter(|p| !p.pairs.is_empty()) {
            match v.last_mut() {
                Some(last) if last.0 == photo.model => last.1 += 1,
                _ => v.push((photo.model.clone(), 1)),
            }
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> CameraProfile {
        let table = HsvTable { hue_divisions: 4, sat_divisions: 2, val_divisions: 1, data: vec![[5.0, 1.2, 1.0]; 8], srgb_value: false };
        CameraProfile::new("ILCE-7M4", 12, 3456, Mat3([[1.6, -0.5, -0.1], [-0.2, 1.3, -0.1], [-0.1, -0.2, 1.3]]), Some(table))
    }

    #[test]
    fn public_cache_key_includes_the_configured_lens_database() {
        const CHILD: &str = "LIGHTCRAFT_TEST_CAMERA_CACHE_KEY_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = std::env::temp_dir().join(format!("lc-camera-key-wiring-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("lens.xml"),
                r#"<lensdatabase><lens><maker>Test</maker><model>18mm</model><mount>T</mount><cropfactor>1.5</cropfactor>
                <calibration><distortion model="poly3" focal="18" k1="-0.03" /></calibration></lens></lensdatabase>"#,
            )
            .unwrap();
            // The loaded snapshots and configured camera-profile folder belong to the child only.
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "camera_profiles::tests::public_cache_key_includes_the_configured_lens_database", "--nocapture"])
                .env(CHILD, "1")
                .env(crate::lens_profiles::ENV, &dir)
                .env("LIGHTCRAFT_CONFIG_DIR", &dir)
                .env("LIGHTCRAFT_CAMERA_PROFILES", &dir)
                .output()
                .unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        assert!(crate::lens_profiles::database().is_some(), "fixture database was loaded by the public loader");
        let lens_key = crate::lens_profiles::cache_key();
        assert_ne!(lens_key, 0);
        let directory = dir().unwrap();
        let profile = profile();
        save(&profile, &directory).unwrap();
        assert_eq!(get(&profile.model).as_deref(), Some(&profile));
        let profile_key = cache_key_for(Some(&directory));
        let first = cache_key();
        assert_eq!(first, cache_key_with_lens(profile_key, lens_key));
        assert_ne!(first, cache_key_with_lens(profile_key, 0), "public camera key must forward the loaded lens key");
        // The culling path now reuses rendered views before decoding. Their identity
        // must follow the same loaded lens snapshot as camera fitting and thumbnails.
        let mut session = crate::Session::with_demo();
        let id = session.active().unwrap();
        let view = session.loupe_job(id, 64, 64, true).unwrap();
        let (views, view_key) = view.view_cache.as_ref().unwrap();
        views.put_memory(*view_key, std::sync::Arc::new(lightcraft_raster::Rgba8::from_fn(64, 64, |_, _| [7, 19, 31, 255])));
        assert!(session.loupe_job(id, 64, 64, true).unwrap().cached_view().is_some());
        let mut replacement = profile.clone();
        replacement.samples *= 100;
        save(&replacement, &directory).unwrap();
        assert_ne!(cache_key_for(Some(&directory)), profile_key, "a fresh process sees a different camera profile fingerprint");
        assert_eq!(get(&profile.model).as_deref(), Some(&profile), "the loaded profile stays cached");

        let file = directory.join("lens.xml");
        let xml = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, xml.replace("-0.03", "-0.05")).unwrap();
        assert_eq!(cache_key(), first, "unreloaded files do not change the loaded database");
        crate::lens_profiles::replaced();
        assert_ne!(cache_key(), first, "camera keys follow runtime lens replacements too");
        let new_lens_key = crate::lens_profiles::cache_key();
        assert_eq!(cache_key(), cache_key_with_lens(profile_key, new_lens_key));
        assert!(session.loupe_job(id, 64, 64, true).unwrap().cached_view().is_none(), "a view from the old snapshot is not reused");
        std::fs::write(&file, xml).unwrap();
        crate::lens_profiles::reload();
        assert_eq!(cache_key(), first, "restored semantic data restores the camera key");
        assert!(session.loupe_job(id, 64, 64, true).unwrap().cached_view().is_some(), "restoring the snapshot restores its view identity");
    }

    #[test]
    fn profiles_round_trip_and_reject_bad_files() {
        let dir = std::env::temp_dir().join(format!("lc-camera-profiles-{}", std::process::id()));
        let path = save(&profile(), &dir).unwrap();
        assert_eq!(path.file_name().unwrap(), "ILCE-7M4.json");
        assert_eq!(load(&path).unwrap(), profile());
        let bad = |p: CameraProfile| {
            let path = dir.join("bad.json");
            std::fs::write(&path, serde_json::to_vec(&p).unwrap()).unwrap();
            load(&path).is_err()
        };
        let mut p = profile();
        p.matrix[0][0] = f64::NAN;
        assert!(bad(p), "non-finite matrix");
        let mut p = profile();
        p.matrix = [[0.0; 3]; 3];
        assert!(bad(p), "singular matrix");
        let mut p = profile();
        if let Some(t) = p.hue_sat.as_mut() {
            t.data.truncate(3);
        }
        assert!(bad(p), "table data doesn't match its shape");
        let mut p = profile();
        p.version = 99;
        assert!(bad(p), "unknown version");
        // a pooled tone curve round-trips; a broken one (knots going backwards) is a damaged file
        let toned = profile().with_tone(lightcraft_pipeline::tone::default_raw_camera_tone());
        let path = save(&toned, &dir).unwrap();
        assert_eq!(load(&path).unwrap(), toned);
        let mut json: serde_json::Value = serde_json::to_value(&toned).unwrap();
        json["tone"]["knots"][3][0] = serde_json::json!(5.0);
        std::fs::write(dir.join("bad.json"), serde_json::to_vec(&json).unwrap()).unwrap();
        assert!(load(&dir.join("bad.json")).is_err(), "invalid tone curve");
        std::fs::write(dir.join("junk.json"), b"{not json").unwrap();
        assert!(load(&dir.join("junk.json")).is_err());
        assert!(load(&dir.join("missing.json")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_profiles_are_valid_and_named_after_their_model() {
        assert!(!BUNDLED.is_empty());
        for (model, json) in BUNDLED {
            let p = parse(json.as_bytes(), model).unwrap();
            assert_eq!(p.model, *model);
            assert!(p.files >= 5 && p.hue_sat.is_some(), "{model}: {} photos", p.files);
            assert_eq!(bundled(model), Some(p));
        }
        assert!(bundled("No Such Camera").is_none());
        // a model name with spaces is stored under its safe file name
        assert!(bundled("Canon EOS D60").is_some_and(|p| p.files > 1000));
        assert_eq!(file_name("Canon EOS D60"), "Canon_EOS_D60.json");
    }

    #[test]
    fn bundled_profile_matches_nikon_model_spelling_variants() {
        for (variant, canonical) in [
            ("Nikon D5300", "NIKON D5300"),
            ("Nikon  D5300", "NIKON D5300"),
            (" Nikon D5300 ", "NIKON D5300"),
            ("Nikon Z 6_2", "NIKON Z 6_2"),
            ("Nikon  Z  6_2", "NIKON Z 6_2"),
            ("Nikon Z 8", "NIKON Z 8"),
            ("Nikon  Z  8", "NIKON Z 8"),
            ("Nikon Z8", "NIKON Z 8"),
            ("NIKON Z8", "NIKON Z 8"),
            ("Nikon Z 6-2", "NIKON Z 6_2"),
            ("Nikon Z 6 2", "NIKON Z 6_2"),
        ] {
            assert!(bundled(canonical).is_some(), "the bundled {canonical:?} profile must load");
            assert_eq!(bundled(variant), bundled(canonical), "NEF spelling {variant:?} must find the bundled {canonical:?} profile");
        }
    }

    #[test]
    fn bundled_profile_matches_nikon_model_spelling_variants_review_regression_1() {
        // Regression test for:
        // 1. Model normalization only folds case/whitespace; EXIF spellings with different
        //    separators (Z8, Z 6-2, Z 6 2) need explicit aliases
        // 2. Local profile lookup uses exact string match instead of normalized matching
        // 3. Staleness test uses dynamic version derivation making it pass incorrectly if
        //    LOOK_VERSION reverts (tested in smart/tests.rs)

        // After fix: EXIF spellings with different separators should match bundled profile via ALIASES
        assert!(bundled("Nikon Z 6-2").is_some(), "Nikon Z 6-2 should match bundled NIKON Z 6_2 profile");
        assert!(bundled("Nikon Z 6 2").is_some(), "Nikon Z 6 2 should match bundled NIKON Z 6_2 profile");
        // Z8 already works via ALIASES
        assert_eq!(bundled("Nikon Z8"), bundled("NIKON Z 8"), "Nikon Z8 should continue to match via ALIASES");

        // After fix: local profile lookup should use normalized matching
        // This would make file_name consistent for variants
        // assert_eq!(file_name("Nikon Z8"), file_name("NIKON Z 8"));

        // Staleness test uses fixed version 13 (tested in smart/tests.rs)
    }

    #[test]
    fn lens_database_identity_invalidates_camera_render_cache() {
        assert_ne!(cache_key_with_lens(1234, 0), cache_key_with_lens(1234, 123));
        assert_ne!(cache_key_with_lens(1234, 123), cache_key_with_lens(1234, 456));
        assert_eq!(cache_key_with_lens(1234, 123), cache_key_with_lens(1234, 123));
    }

    #[test]
    fn same_second_profile_replacement_changes_render_cache_key() {
        let dir = std::env::temp_dir().join(format!("lc-camera-profile-cache-{}", std::process::id()));
        let mut first = profile();
        first.model = "ILCE-7CR".into();
        let path = save(&first, &dir).unwrap();
        let set_modified = |millis| {
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000) + std::time::Duration::from_millis(millis);
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();
            file.metadata().unwrap()
        };
        let before = set_modified(100);
        assert_eq!(load(&path).unwrap(), first);
        let before_key = cache_key_for(Some(&dir));

        let mut second = first;
        second.matrix[0][0] = 1.7;
        save(&second, &dir).unwrap();
        let after = set_modified(350);
        assert_eq!(load(&path).unwrap(), second);
        assert_eq!(before.len(), after.len());
        let before_time = before.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
        let after_time = after.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(before_time.as_secs(), after_time.as_secs());
        assert_ne!(before_time.subsec_nanos(), after_time.subsec_nanos());
        let after_key = cache_key_for(Some(&dir));
        let _ = std::fs::remove_dir_all(dir);

        assert_ne!(before_key, after_key, "a changed profile must not reuse the previous render cache");
    }

    #[test]
    fn metadata_pairs_and_profile_lookup_share_model_keys() {
        let model = BUNDLED[0].0;
        let padded = format!(" \t{model}\r\n");
        assert_eq!(model_key(&padded), model);
        assert_eq!(file_name(&padded), file_name(model));
        assert_eq!(get(&padded), get(model));
        assert!(get(model).is_some());
        let photos = synthetic(&padded, 5, 7);
        let mut pool = Pool::default();
        pool.add_photos(photos.clone());
        assert_eq!(pool.files(), [(model.to_owned(), 5)]);
        let bytes = crate::camera_pairs::write(&photos.iter().collect::<Vec<_>>()).unwrap();
        let mut imported = Pool::default();
        imported.add_pairs_file(&bytes, "test").unwrap();
        assert_eq!(imported.files(), pool.files());
        assert_eq!(imported.photos(), pool.photos());
        assert_eq!(imported.add_pairs_file(&bytes, "repeat").unwrap(), 5);
        assert_eq!(imported.files(), pool.files());
        assert_ne!(model_key("Model A"), model_key("model a"));
        assert_ne!(model_key("Model  A"), model_key("Model A"));
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("ILCE-7M4"), "ILCE-7M4.json");
        assert_eq!(file_name(" DSC-RX100M3 "), "DSC-RX100M3.json");
        assert_eq!(file_name("../../etc/passwd"), "______etc_passwd.json");
        assert_eq!(file_name("Ω 1/2"), "__1_2.json");
    }

    /// Synthetic photos of one model: pairs from a fixed colour mapping with a little structure.
    fn synthetic(model: &str, n: usize, seed: u32) -> Vec<PhotoPairs> {
        let mut state = seed;
        let mut next = move || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(state >> 8) / f64::from(1u32 << 24)
        };
        (0..n)
            .map(|k| PhotoPairs {
                model: model.into(),
                id: format!("{:032x}", u128::from(seed) * 1000 + k as u128 + 1),
                dro: (k % 2 == 0).then_some(k % 4 == 0),
                tone: Vec::new(),
                pairs: (0..300)
                    .map(|_| {
                        let c = [next() * 0.8 + 0.02, next() * 0.8 + 0.02, next() * 0.8 + 0.02];
                        let y = [c[0] * 1.5 - c[1] * 0.3 - c[2] * 0.1, c[1] * 1.3 - c[0] * 0.1, c[2] * 1.4 - c[1] * 0.2 + 0.05 * c[0]]
                            .map(|v| v.clamp(0.001, 1.0));
                        single((c, y))
                    })
                    .collect(),
            })
            .collect()
    }

    #[test]
    fn pairs_files_enforce_cumulative_photo_limit() {
        let photo = |i: usize| PhotoPairs {
            model: "ILCE-7M4".into(),
            id: format!("{i:032x}"),
            dro: None,
            pairs: vec![([0.1; 3], [0.2; 3])],
            tone: Vec::new(),
        };
        let file = |i: usize| crate::camera_pairs::write(&[&photo(i)]).unwrap();
        let max = crate::camera_pairs::MAX_PHOTOS;
        let mut pool = Pool::default();
        pool.add_photos((0..max - 1).map(photo).collect());
        // a photo the pool already holds is skipped, however often it's imported
        for _ in 0..3 {
            assert_eq!(pool.add_pairs_file(&file(0), "again").unwrap(), 1);
        }
        assert_eq!(pool.photos.len(), max - 1);
        assert_eq!(pool.add_pairs_file(&file(max - 1), "at limit").unwrap(), 1);
        assert_eq!(pool.photos.len(), max);
        assert_eq!(pool.add_pairs_file(&file(0), "known at limit").unwrap(), 1, "a known photo still imports at the limit");
        let before = pool.photos.clone();
        let error = pool.add_pairs_file(&file(max), "over limit").unwrap_err();
        assert!(error.contains("over limit: 2001 photos is more than a pairs pool may hold (2000)"), "{error}");
        assert_eq!(pool.photos, before, "rejection must leave the stored pool unchanged");
    }

    #[test]
    fn pairs_files_pool_to_the_same_profile_whatever_the_order_or_split() {
        let photos = synthetic("ILCE-7M4", 8, 7);
        let mut direct = Pool::default();
        direct.add_photos(photos.clone());
        let direct = direct.fit(5).remove(0).unwrap();
        assert_eq!((direct.files, direct.samples), (8, 2400));
        // two contributors' files, one of them listing a photo twice, pooled in the other order
        let (first, second) = photos.split_at(3);
        let write = |p: &[PhotoPairs]| crate::camera_pairs::write(&p.iter().collect::<Vec<_>>()).unwrap();
        let (a, b) = (write(first), write(second));
        let mut pooled = Pool::default();
        assert_eq!(pooled.add_pairs_file(&b, "b").unwrap(), 5);
        assert_eq!(pooled.add_pairs_file(&a, "a").unwrap(), 3);
        assert_eq!(pooled.add_pairs_file(&a, "a again").unwrap(), 3);
        assert_eq!(pooled.files(), vec![("ILCE-7M4".to_owned(), 8)]);
        assert_eq!(pooled.fit(5).remove(0).unwrap(), direct);
        // a pool re-exported as a pairs file holds each photo once
        let again = pooled.pairs_file().unwrap();
        let mut reread = Pool::default();
        assert_eq!(reread.add_pairs_file(&again, "again").unwrap(), 8);
        assert_eq!(reread.fit(5).remove(0).unwrap(), direct);
        // too few photos of a model are left out
        pooled.add_photos(synthetic("X-T4", 2, 9));
        assert_eq!(pooled.fit(5).len(), 1);
    }

    #[test]
    fn local_profile_lookup_uses_normalized_matching() {
        // Local profiles saved under one spelling should be found by another
        // spelling that normalizes to the same key.
        let dir = std::env::temp_dir().join(format!("lc-local-profile-lookup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Save a profile under the canonical spelling
        let profile = CameraProfile::new("NIKON Z 6_2", 10, 100, Mat3::IDENTITY, None);
        let path = save(&profile, &dir).unwrap();
        assert_eq!(path.file_name().unwrap(), "NIKON_Z_6_2.json");

        // Point the lookup at the temporary directory so it finds the local profile
        // instead of the bundled one.
        let found = get_from("Nikon Z 6-2", Some(&dir));
        assert!(found.is_some(), "Nikon Z 6-2 should find local NIKON Z 6_2 profile");
        assert_eq!(found.as_ref().unwrap().model, "NIKON Z 6_2");
        assert_eq!(found.as_ref().unwrap().files, 10, "the local NIKON Z 6_2 profile, not the bundled one, must be used");

        let found = get_from("Nikon Z 6 2", Some(&dir));
        assert!(found.is_some(), "Nikon Z 6 2 should find local NIKON Z 6_2 profile");
        assert_eq!(found.as_ref().unwrap().model, "NIKON Z 6_2");
        assert_eq!(found.as_ref().unwrap().files, 10, "the local NIKON Z 6_2 profile, not the bundled one, must be used");

        let found = get_from("NIKON Z 6-2", Some(&dir));
        assert!(found.is_some(), "NIKON Z 6-2 should find local NIKON Z 6_2 profile");
        assert_eq!(found.as_ref().unwrap().model, "NIKON Z 6_2");
        assert_eq!(found.as_ref().unwrap().files, 10, "the local NIKON Z 6_2 profile, not the bundled one, must be used");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_profile_lookup_uses_normalized_matching_review_regression_1() {
        // Regression: a local NIKON Z 8 profile must be found by the EXIF
        // spelling "NIKON Z8" (alias "NIKON Z8" -> "NIKON Z 8") instead of
        // falling back to the bundled NIKON Z 8 profile.
        // The lookup is pointed at a temporary directory so the local profile
        // is visible instead of the bundled one.
        // The assertion fails until local lookup applies the same alias table
        // as bundled().
        let dir = std::env::temp_dir().join(format!("lc-local-z8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let local = CameraProfile::new("NIKON Z 8", 1, 100, Mat3::IDENTITY, None);
        let path = save(&local, &dir).unwrap();
        assert_eq!(path.file_name().unwrap(), "NIKON_Z_8.json");

        let found = get_from("NIKON Z8", Some(&dir));
        assert!(found.is_some(), "NIKON Z8 should find a NIKON Z 8 profile");
        assert_eq!(found.unwrap().files, 1, "the local NIKON Z 8 profile, not the bundled one, must be used");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_profile_saved_under_the_exif_spelling_is_found() {
        // A profile calibrated from files that report "NIKON Z8" is saved as `NIKON_Z8.json`;
        // asking for the canonical "NIKON Z 8" must find it instead of the bundled profile.
        let dir = std::env::temp_dir().join(format!("lc-local-z8-exif-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let local = CameraProfile::new("NIKON Z8", 2, 100, Mat3::IDENTITY, None);
        let path = save(&local, &dir).unwrap();
        assert_eq!(path.file_name().unwrap(), "NIKON_Z8.json");

        let found = get_from("NIKON Z 8", Some(&dir)).expect("a NIKON Z 8 profile");
        assert_eq!(found.files, 2, "the local NIKON Z8 profile, not the bundled NIKON Z 8 one, must be used");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pairs_files_keep_no_scan_order_and_fit_the_same() {
        // pairs sampled in scan order over a 192x128 gradient preview: red follows the column, green the row
        let (w, h) = (192, 128);
        let scan: Vec<Pair> = (0..w * h)
            .step_by(7)
            .map(|i| {
                let (x, y) = ((i % w) as f64 / w as f64, (i / w) as f64 / h as f64);
                let c = [0.05 + 0.8 * x, 0.05 + 0.8 * y, 0.4 - 0.3 * x * y];
                single((c, [c[0] * 1.4 - c[1] * 0.2, c[1] * 1.3 - c[2] * 0.1, c[2] * 1.2 + 0.05 * c[0]]))
            })
            .collect();
        let rows = |p: &[Pair]| p.windows(2).filter(|w| w[1].0[1] < w[0].0[1]).count();
        assert_eq!(rows(&scan), 0, "in scan order the row channel never steps back");
        let tone: Vec<ToneSample> = (1..512)
            .map(|i| {
                let x = f64::from(i) / 1024.0;
                ([x; 3], f64::from((x * 1.3) as f32))
            })
            .collect();
        let mut photos: Vec<PhotoPairs> = (0..5)
            .map(|k| PhotoPairs { model: "ILCE-7M4".into(), id: format!("{:032x}", k + 1), dro: None, pairs: scan.clone(), tone: tone.clone() })
            .collect();
        photos.push(PhotoPairs { model: "ILCE-7M4".into(), id: format!("{:032x}", 6), dro: None, pairs: Vec::new(), tone });
        let mut pool = Pool::default();
        pool.add_photos(photos.clone());
        let fitted = pool.fit(5).remove(0).unwrap();
        assert!(fitted.tone.is_some(), "the fixture fits a pooled tone curve");
        assert_eq!(fitted.files, 5, "the sixth photo contributes tone only");
        // the written file holds each photo's pairs sorted by value, not in scan order
        let written = crate::camera_pairs::write(&photos.iter().collect::<Vec<_>>()).unwrap();
        assert_eq!(written, pool.pairs_file().unwrap());
        let reread = crate::camera_pairs::read(&written, "t").unwrap();
        assert_eq!(reread.len(), 6);
        assert!(reread[5].pairs.is_empty() && !reread[5].tone.is_empty());
        for photo in &reread[..5] {
            assert_eq!(photo.pairs.len(), scan.len());
            assert_ne!(photo.pairs, scan);
            assert!(photo.pairs.is_sorted_by(|a, b| a.0[0] <= b.0[0]), "sorted by value");
            assert!(rows(&photo.pairs) >= w / 2, "the row channel no longer follows the scan");
            let mut a = photo.pairs.clone();
            let mut b = scan.clone();
            a.sort_by(|p, q| p.partial_cmp(q).unwrap());
            b.sort_by(|p, q| p.partial_cmp(q).unwrap());
            assert_eq!(a, b, "the same pairs");
        }
        // a round trip, or the pairs arriving in any order, gives the same profile
        let mut again = Pool::default();
        again.add_pairs_file(&written, "t").unwrap();
        assert_eq!(again.fit(5).remove(0).unwrap(), fitted);
        let mut reversed = photos;
        for photo in &mut reversed {
            photo.pairs.reverse();
            photo.tone.reverse();
        }
        let mut shuffled = Pool::default();
        shuffled.add_photos(reversed);
        assert_eq!(shuffled.fit(5).remove(0).unwrap(), fitted);
    }

    #[test]
    fn photos_without_pairs_do_not_count() {
        let mut pool = Pool::default();
        let empty =
            |k: usize| PhotoPairs { model: "ILCE-7M4".into(), id: format!("{:032x}", k + 100), dro: None, pairs: Vec::new(), tone: Vec::new() };
        pool.add_photos(synthetic("ILCE-7M4", 1, 3));
        pool.add_photos((0..4).map(empty).collect());
        assert!(pool.fit(5).is_empty(), "one photo's pairs must not pass for five photos");
        assert_eq!(pool.files(), vec![("ILCE-7M4".to_owned(), 1)]);
        pool.add_photos(synthetic("ILCE-7M4", 5, 3));
        let profile = pool.fit(5).remove(0).unwrap();
        assert_eq!((profile.files, profile.samples), (5, 1500));
        assert_eq!(crate::camera_pairs::read(&pool.pairs_file().unwrap(), "t").unwrap().len(), 5);
    }

    /// Two records of one photo (files written by different builds, say) must not make the fit depend on the input order.
    #[test]
    fn conflicting_records_of_a_photo_resolve_the_same_in_any_order() {
        let mut full = synthetic("ILCE-7M4", 6, 11);
        for photo in &mut full {
            canonical_order(&mut photo.pairs);
        }
        let mut fewer = full[0].clone();
        fewer.pairs.truncate(200);
        let mut other_values = full[0].clone();
        other_values.pairs[0].0[0] = f64::from((other_values.pairs[0].0[0] + 0.25) as f32);
        canonical_order(&mut other_values.pairs);
        let mut other_flag = full[0].clone();
        other_flag.dro = None;
        let mut empty = full[0].clone();
        empty.pairs.clear();
        for (variant, expected) in [
            (&fewer, &full[0]),
            (&other_values, if full[0].pairs < other_values.pairs { &full[0] } else { &other_values }),
            (&other_flag, if full[0].dro < other_flag.dro { &full[0] } else { &other_flag }),
            (&empty, &full[0]),
        ] {
            let write = |p: &[&PhotoPairs]| crate::camera_pairs::write(p).unwrap();
            let rest: Vec<&PhotoPairs> = full[1..].iter().collect();
            let (a, b, rest) = (write(&[&full[0]]), write(&[variant]), write(&rest));
            let pooled = |files: [&[u8]; 3]| {
                let mut pool = Pool::default();
                for file in files {
                    pool.add_pairs_file(file, "t").unwrap();
                }
                pool
            };
            let (first, second) = (pooled([&a, &b, &rest]), pooled([&b, &a, &rest]));
            assert_eq!(first.photos.len(), 6, "each photo is held once");
            assert_eq!(first.photos()[0], expected);
            assert_eq!(second.photos()[0], expected);
            assert_eq!(first.fit(5), second.fit(5));
            assert_eq!(first.pairs_file().unwrap(), second.pairs_file().unwrap());
            // through add_photos (the raw route) and merge too, however the threads finished
            let (mut third, mut other) = (Pool::default(), Pool::default());
            third.add_photos(vec![variant.clone()]);
            other.add_photos(vec![full[0].clone()]);
            third.merge(other);
            assert_eq!(third.photos()[0], expected);
        }
    }

    /// A model a pairs file can't hold stays in the fit and only leaves the export, so one such raw can't fail `--pairs`.
    #[test]
    fn unshareable_models_stay_in_the_fit_and_leave_the_export() {
        let long = "a".repeat(65);
        let mut pool = Pool::default();
        pool.add_photos(synthetic("ILCE-7M4", 5, 3));
        pool.add_photos(synthetic(&long, 5, 5));
        pool.add_photos(synthetic(
            "a
b", 5, 7,
        ));
        assert_eq!(pool.fit(5).iter().filter(|r| r.is_ok()).count(), 3);
        assert_eq!(pool.files().len(), 3);
        assert_eq!(pool.shareable_photos().len(), 5);
        let shared = crate::camera_pairs::read(&pool.pairs_file().unwrap(), "t").unwrap();
        assert_eq!(shared.len(), 5);
        assert!(shared.iter().all(|p| p.model == "ILCE-7M4"));
    }

    #[test]
    fn pool_skips_files_that_cannot_contribute() {
        let mut pool = Pool::default();
        assert!(pool.add(b"not a raw file").is_err());
        assert!(pool.fit(1).is_empty());
        assert!(pool.files().is_empty());
    }

    #[test]
    fn local_profile_lookup_uses_normalized_matching_review_regression_2() {
        let dir = std::env::temp_dir().join(format!("lc-local-profile-review-2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // A non-regular file whose name normalizes to the lookup key. The scan must
        // skip it instead of calling `load` on it (a FIFO would block; a directory is
        // not a profile). The name contains a space so it cannot collide with the real
        // profile files on a case-insensitive file system.
        std::fs::create_dir(dir.join("NIKON D5300.json")).unwrap();

        // Two profiles whose names normalize to the same lookup key. The file names
        // differ by separator (not only case) so they stay distinct on case-insensitive
        // file systems; sorted, `nikon-d5300.json` precedes `nikon_d5300.json`.
        let first = CameraProfile::new("nikon d5300", 1, 100, Mat3::IDENTITY, None);
        save(&first, &dir).unwrap();
        let second = CameraProfile::new("nikon-d5300", 2, 100, Mat3::IDENTITY, None);
        save(&second, &dir).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let dir_for_lookup = dir.clone();
        std::thread::spawn(move || {
            let found = get_from("NIKON D5300", Some(&dir_for_lookup));
            let _ = tx.send(found.map(|profile| profile.files));
        });

        let files = rx.recv_timeout(std::time::Duration::from_secs(1)).expect("local profile lookup blocked on a special file");
        assert_eq!(files, Some(2), "local profile selection must not depend on filesystem iteration order");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
