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
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use web_time::Instant;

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
    ("NIKON D750", include_str!("../../../assets/camera-profiles/NIKON_D750.json")),
    ("NIKON D780", include_str!("../../../assets/camera-profiles/NIKON_D780.json")),
    ("NIKON D90", include_str!("../../../assets/camera-profiles/NIKON_D90.json")),
    ("NIKON Z 6_2", include_str!("../../../assets/camera-profiles/NIKON_Z_6_2.json")),
    ("NIKON Z 8", include_str!("../../../assets/camera-profiles/NIKON_Z_8.json")),
    ("X-H2S", include_str!("../../../assets/camera-profiles/X-H2S.json")),
    ("X-T4", include_str!("../../../assets/camera-profiles/X-T4.json")),
];

/// The white balance a profile's samples were balanced at, and a raw's decode balances at: the profile's matrix maps
/// camera RGB balanced that way, so it holds only for raws balanced the same way ([`white_basis`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteBasis {
    /// The white the file records (gains, a neutral or a white point). Also every profile written before the field
    /// existed: a body that records its white was balanced at it then as now; a body that records none was balanced at
    /// no gains, or at an estimate of an earlier version (ERF, MEF), and today's decode estimates it with this one, so
    /// such a profile is not used and the model is to be calibrated again.
    #[default]
    Recorded,
    /// No recorded white and none estimated (the estimate found nothing to measure): the generic white.
    Unbalanced,
    /// A white estimated from the image ([`lightcraft_raw::WB_ESTIMATE_VERSION`] of the estimate).
    Estimated(u32),
}

impl WhiteBasis {
    /// How `calibrate` and its warnings name it.
    pub fn describe(self) -> String {
        match self {
            WhiteBasis::Recorded => "the white the files record".into(),
            WhiteBasis::Unbalanced => "no white (none recorded or estimated)".into(),
            WhiteBasis::Estimated(v) => format!("an estimated white (estimate version {v})"),
        }
    }

    /// Format version of a profile file fitted at this white: 1 at the recorded white (also every file written before
    /// the white was recorded), 2 at any other. Releases before the field read only version 1 and apply a profile to
    /// every raw of its model, so they must skip one fitted at another white rather than correct a raw twice.
    fn format_version(self) -> u32 {
        match self {
            WhiteBasis::Recorded => 1,
            WhiteBasis::Unbalanced | WhiteBasis::Estimated(_) => 2,
        }
    }
}

/// The white `raw`'s decode balanced it at.
pub fn white_basis(raw: &lightcraft_raw::RawImage) -> WhiteBasis {
    if raw.color.wb_estimated {
        WhiteBasis::Estimated(lightcraft_raw::WB_ESTIMATE_VERSION)
    } else if raw.wb_multipliers.is_some() || raw.color.as_shot_neutral.is_some() || raw.color.as_shot_white_xy.is_some() {
        WhiteBasis::Recorded
    } else {
        WhiteBasis::Unbalanced
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraProfile {
    /// [`WhiteBasis::format_version`] of `white`.
    version: u32,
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
    /// The white the samples were balanced at; absent ([`WhiteBasis::Recorded`]) in profiles fitted before it existed.
    #[serde(default)]
    pub white: WhiteBasis,
}

impl CameraProfile {
    pub fn new(model: &str, files: usize, samples: usize, matrix: Mat3, hue_sat: Option<HsvTable>) -> CameraProfile {
        CameraProfile {
            version: WhiteBasis::Recorded.format_version(),
            model: model.to_owned(),
            files,
            samples,
            matrix: matrix.0,
            hue_sat,
            tone: None,
            white: WhiteBasis::Recorded,
        }
    }

    /// The profile fitted on samples balanced at `white`.
    pub fn on(self, white: WhiteBasis) -> CameraProfile {
        CameraProfile { white, version: white.format_version(), ..self }
    }

    /// Whether the profile's colour holds for `raw`: its samples were balanced as `raw` is.
    pub fn fits(&self, raw: &lightcraft_raw::RawImage) -> bool {
        self.white == white_basis(raw)
    }

    /// The profile with its pooled tone curve.
    pub fn with_tone(self, tone: Option<CameraTone>) -> CameraProfile {
        CameraProfile { tone, ..self }
    }

    pub fn matrix(&self) -> Mat3 {
        Mat3(self.matrix)
    }

    /// Whether the data is usable (bounded matrix that a fit would keep, table shape matching its
    /// data). A profile saved before the fit refused implausible matrices (#3973) may hold one.
    fn valid(&self) -> bool {
        let matrix = self.matrix.iter().flatten().all(|v| v.is_finite() && v.abs() < 8.0)
            && Mat3(self.matrix).inverse().is_some()
            && crate::camera_preview::plausible_matrix(&Mat3(self.matrix));
        let table = self.hue_sat.as_ref().is_none_or(|t| {
            let dims = (1..=4096).contains(&t.hue_divisions) && (2..=4096).contains(&t.sat_divisions) && (1..=4096).contains(&t.val_divisions);
            let len = t.hue_divisions.checked_mul(t.sat_divisions).and_then(|n| n.checked_mul(t.val_divisions));
            dims && len == Some(t.data.len()) && t.data.iter().flatten().all(|v| v.is_finite()) && t.data.iter().all(|e| e[1] >= 0.0 && e[2] >= 0.0)
        });
        self.version == self.white.format_version() && !self.model.is_empty() && matrix && table
    }
}

/// LightCraft's configuration folder (settings, GPU marker, camera profiles); one helper for the app.
pub use crate::config::config_dir;

/// Where camera profiles are read from and written to.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("LIGHTCRAFT_CAMERA_PROFILES").map(PathBuf::from).or_else(|| config_dir().map(|d| d.join("camera-profiles")))
}

/// File name of `model`'s profile: letters, digits, `-` and `_` kept, anything else `_`.
pub fn file_name(model: &str) -> String {
    let name: String = model.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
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
    // Drop any cached lookup for this model: an earlier miss must not hide the profile just saved.
    // Other spellings of the model map to the same file (`Foo Bar` and `Foo_Bar`), so drop those too.
    // Lock order is cache, then CACHE_KEY, as in cache_key(). Both are held while the key is refreshed,
    // so a concurrent lookup or render cannot pair the new profile with the old key.
    let mut cache_guard = cache().lock().unwrap_or_else(PoisonError::into_inner);
    cache_guard.retain(|key, _| normalize_for_local_match(&key.1) != normalize_for_local_match(&profile.model));
    let mut key_guard = key_lock().lock().unwrap_or_else(PoisonError::into_inner);
    // The global key always describes dir(), not the directory this save wrote to.
    let global = crate::camera_profiles::dir();
    let fresh = cache_key_for(global.as_deref());
    // If the global key changed (e.g. an external tool added another profile), clear all cached
    // lookups so they are refreshed on next access.
    if key_guard.as_ref().map(|s| s.key) != Some(fresh) {
        cache_guard.clear();
    }
    *key_guard = Some(KeyState { key: fresh, dir: global, scanned: Instant::now() });
    Ok(path)
}

/// Profiles already read, per folder they were read from and model: a lookup pointed at another
/// folder (a test's temporary directory) must not return the profile read from this one.
type Cache = HashMap<(Option<PathBuf>, String), Option<Arc<CameraProfile>>>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The profile for camera `model`: from [`dir`], else built in; read once per process. Whatever white it was calibrated
/// at: a look is fitted with [`for_raw`], so this is for tests only.
#[cfg(test)]
pub(crate) fn get(model: &str) -> Option<Arc<CameraProfile>> {
    get_from(model, dir().as_deref())
}

/// The profile of `raw`'s model when its colour holds for `raw` ([`CameraProfile::fits`]). One balanced at another
/// white is not used, as if the model had none, and a warning (once per process, model and white) says to calibrate
/// again.
pub fn for_raw(raw: &lightcraft_raw::RawImage) -> Option<Arc<CameraProfile>> {
    let profile = get_from(raw.metadata.model.as_deref()?, dir().as_deref())?;
    match stale_note(&profile, raw) {
        None => Some(profile),
        Some(note) => {
            static WARNED: OnceLock<Mutex<std::collections::HashSet<(String, WhiteBasis)>>> = OnceLock::new();
            let first =
                WARNED.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner).insert((profile.model.clone(), profile.white));
            if first {
                eprintln!("lightcraft: {note}");
            }
            None
        }
    }
}

/// Why `profile` is not used for `raw` (`None`: it is): its samples were balanced at another white.
pub fn stale_note(profile: &CameraProfile, raw: &lightcraft_raw::RawImage) -> Option<String> {
    (!profile.fits(raw)).then(|| {
        format!(
            "camera profile {:?} was calibrated on {}, but this file is balanced at {}: not used; run `lightcraft-cli calibrate` on the model's raws again",
            profile.model,
            profile.white.describe(),
            white_basis(raw).describe()
        )
    })
}

/// The profile for camera `model` read from `directory`, else built in; read once per process for
/// that folder.
///
/// `directory` is the profile folder to search for a local profile; [`dir`] resolves it from
/// [`LIGHTCRAFT_CAMERA_PROFILES`] or the config folder. Separating it lets tests point the lookup
/// at a temporary directory without changing process environment variables.
fn get_from(model: &str, directory: Option<&Path>) -> Option<Arc<CameraProfile>> {
    let model = model.trim();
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

    // Refresh the cache key to detect external profile additions/removals before consulting the cache.
    cache_key_at(directory, Instant::now());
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

/// How often the profiles folder is scanned again for [`cache_key`].
const RESCAN_EVERY: Duration = Duration::from_secs(1);

/// The render cache key last computed: the folder it describes, the key and when it was scanned.
struct KeyState {
    key: u64,
    dir: Option<PathBuf>,
    scanned: Instant,
}

static CACHE_KEY: OnceLock<Mutex<Option<KeyState>>> = OnceLock::new();

fn key_lock() -> &'static Mutex<Option<KeyState>> {
    CACHE_KEY.get_or_init(Default::default)
}

/// Identity of the camera profiles and of the currently loaded lens database: part of the render
/// cache keys, so thumbnails rendered before a profile existed or before a lens reload are not reused
/// after. The profiles folder is scanned at most once per [`RESCAN_EVERY`], so a grid of thumbnails
/// does not rescan it per photo. A lens reload changes only the lens part of the key.
pub fn cache_key() -> u64 {
    cache_key_with_lens(profiles_key(), crate::lens_profiles::cache_key())
}

/// The camera profiles' part of [`cache_key`]: the raws decoded in memory were developed with them too.
pub(crate) fn profiles_key() -> u64 {
    cache_key_at(dir().as_deref(), Instant::now())
}

/// What `make` makes, all of it by the same camera profiles: a render job picks a decoded source and then works out the
/// keys its picture is kept under, and the profiles could change in between. It is then made again, once. With the
/// [`profiles_key`] of those profiles: `None` when they changed during the second making too.
pub(crate) fn steady<T>(make: impl FnMut() -> T) -> (T, Option<u64>) {
    steady_by(profiles_key, make)
}

fn steady_by<T>(mut key: impl FnMut() -> u64, mut make: impl FnMut() -> T) -> (T, Option<u64>) {
    let before = key();
    let made = make();
    let after = key();
    if after == before {
        return (made, Some(after));
    }
    let made = make();
    (made, Some(after).filter(|after| key() == *after))
}

/// [`cache_key`] for `directory` as of `now`.
fn cache_key_at(directory: Option<&Path>, now: Instant) -> u64 {
    // Fast path: check if we can reuse the cached key without taking both locks.
    if let Some(state) = key_lock().lock().unwrap_or_else(PoisonError::into_inner).as_ref()
        && state.dir.as_deref() == directory
        && now.saturating_duration_since(state.scanned) < RESCAN_EVERY
    {
        return state.key;
    }
    // Lock order is cache, then CACHE_KEY, as in save(). The scan runs under both locks, so a save()
    // cannot land between the scan and the publishing of its result.
    let mut cache_guard = cache().lock().unwrap_or_else(PoisonError::into_inner);
    let mut guard = key_lock().lock().unwrap_or_else(PoisonError::into_inner);
    // Re-check under the locks: another caller may have refreshed the key while we waited.
    if let Some(state) = guard.as_ref()
        && state.dir.as_deref() == directory
        && now.saturating_duration_since(state.scanned) < RESCAN_EVERY
    {
        return state.key;
    }
    let fresh = cache_key_for(directory);
    if guard.as_ref().map(|s| s.key) != Some(fresh) {
        // The profile set changed outside save(): drop cached lookups (including
        // misses) so a profile added externally is found, not hidden by an old miss.
        cache_guard.clear();
    }
    *guard = Some(KeyState { key: fresh, dir: directory.map(Path::to_path_buf), scanned: now });
    fresh
}

/// Digest of the built-in profiles, computed once per process.
fn bundled_key() -> u64 {
    static KEY: OnceLock<u64> = OnceLock::new();
    *KEY.get_or_init(|| {
        let mut h = lightcraft_preview::Hasher128::new();
        for (model, json) in BUNDLED {
            h.str(model).str(json);
        }
        h.finish().0 as u64
    })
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
    h.u64(bundled_key());
    h.finish().0 as u64
}

/// Per camera model: the photos read and their pooled colour pairs and tone samples.
#[derive(Default)]
pub struct Pool {
    /// By model and the white its photos were balanced at: pairs balanced at different whites are not one camera's.
    models: HashMap<(String, WhiteBasis), Model>,
}

#[derive(Default)]
struct Model {
    /// Photos that gave colour pairs (the colour fit's photo count).
    files: usize,
    /// Photos that gave tone samples only (too dark or colourless for colour pairs).
    tone_files: usize,
    pairs: Vec<([f64; 3], [f64; 3])>,
    tone: Vec<([f64; 3], f64)>,
}

/// What [`Pool::add`] took from one raw file.
#[derive(Clone, Debug, PartialEq)]
pub struct Added {
    pub model: String,
    /// Whether it gave colour pairs; `false`: tone samples only, not counted toward a profile's photos.
    pub colour: bool,
    /// The white its samples were balanced at.
    pub white: WhiteBasis,
}

/// Most colour pairs (and, separately, tone samples) kept per photo, so a few busy photos can't dominate a profile.
const PAIRS_PER_FILE: usize = 4000;

/// Every `n`-th item, `n` chosen to keep at most [`PAIRS_PER_FILE`].
fn thinned<T>(items: Vec<T>) -> impl Iterator<Item = T> {
    let step = items.len().div_ceil(PAIRS_PER_FILE).max(1);
    items.into_iter().step_by(step)
}

impl Pool {
    /// Add one raw file's colour pairs and tone samples. A photo too dark or colourless for colour pairs still gives
    /// its tone samples (the shadows the pooled curve needs) without counting toward the profile's photos. `Ok(None)`
    /// when the file can't contribute (not a supported RAW without colour matrices, no usable or a black-and-white
    /// camera JPEG).
    pub fn add(&mut self, bytes: &[u8]) -> Result<Option<Added>, String> {
        let mut raw = lightcraft_raw::decode(bytes).map_err(|e| e.to_string())?;
        // colour only: geometric lens corrections would stop the sensor proxy from binning (the pairs still follow
        // the warp the camera applied to its JPEG)
        let correction = crate::camera_preview::correspondence_correction(&raw, bytes);
        let lens = crate::camera_preview::lens_geometry(&raw.opcodes.list3);
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        let Some(model) = raw.metadata.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) else { return Ok(None) };
        let Some(samples) = crate::camera_preview::profile_samples(&raw, bytes, lens.as_ref(), correction.as_ref()) else { return Ok(None) };
        let white = white_basis(&raw);
        let entry = self.models.entry((model.to_owned(), white)).or_default();
        let colour = !samples.colour.is_empty();
        if colour {
            entry.files += 1;
            entry.pairs.extend(thinned(samples.colour));
        } else {
            entry.tone_files += 1;
        }
        entry.tone.extend(thinned(samples.tone));
        Ok(Some(Added { model: model.to_owned(), colour, white }))
    }

    /// Fit a profile per model with at least `min_files` photos, on the white most of its photos were balanced at (a
    /// model has one profile); photos balanced at another white are left out, with an error that says so.
    pub fn fit(&self, min_files: usize) -> Vec<Result<CameraProfile, String>> {
        let mut models: Vec<_> = self.models.iter().collect();
        // per model, the white with the most photos first (then the order of the whites, for a tie)
        models.sort_by(|a, b| a.0.0.cmp(&b.0.0).then(b.1.files.cmp(&a.1.files)).then(a.0.1.cmp(&b.0.1)));
        let mut fitted: Vec<&str> = Vec::new();
        let mut out = Vec::new();
        for ((model, white), m) in models {
            if fitted.contains(&model.as_str()) {
                if m.files > 0 {
                    out.push(Err(format!(
                        "{model}: {} photo(s) balanced at {} left out (the profile is fitted on another white)",
                        m.files,
                        white.describe()
                    )));
                }
                continue;
            }
            if m.files < min_files {
                continue;
            }
            fitted.push(model.as_str());
            out.push(crate::camera_preview::fit_profile(&m.pairs).ok_or_else(|| format!("{model}: no usable colour fit")).map(
                |(matrix, hue_sat)| {
                    let tone = crate::camera_preview::fit_profile_tone(&m.tone, &matrix);
                    CameraProfile::new(model, m.files, m.pairs.len(), matrix, hue_sat).with_tone(tone).on(*white)
                },
            ));
        }
        out
    }

    /// Add another pool's photos and pairs (pools filled on separate threads).
    pub fn merge(&mut self, other: Pool) {
        for (model, m) in other.models {
            let entry = self.models.entry(model).or_default();
            entry.files += m.files;
            entry.tone_files += m.tone_files;
            entry.pairs.extend(m.pairs);
            entry.tone.extend(m.tone);
        }
    }

    /// Photos read per model, on the white most of them were balanced at (the one [`Pool::fit`] fits on).
    pub fn files(&self) -> Vec<(String, usize)> {
        let mut most: HashMap<&str, usize> = HashMap::new();
        for ((name, _), m) in &self.models {
            let n = most.entry(name.as_str()).or_default();
            *n = (*n).max(m.files);
        }
        let mut v: Vec<_> = most.into_iter().map(|(name, n)| (name.to_owned(), n)).collect();
        v.sort();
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
    fn what_the_profiles_change_under_is_made_again() {
        let key = std::cell::Cell::new(1);
        let made_while_it_becomes = |to: &dyn Fn(u64) -> u64| {
            steady_by(
                || key.get(),
                || {
                    let source = key.get();
                    key.set(to(source));
                    (source, key.get())
                },
            )
        };
        let ((source, kept_under), profiles) = made_while_it_becomes(&|_| 2);
        assert_eq!((source, profiles), (kept_under, Some(source)), "all by the same profiles");
        let ((source, kept_under), profiles) = made_while_it_becomes(&|now| now + 1);
        assert!(source != kept_under && profiles.is_none(), "changed both times: it stands for no profiles");
    }

    /// `sources_with` and `wb_source_now` make a read again when a new profile was saved while it ran, and fail when the
    /// second is caught as well. `caught`: how many of the next reads are; `reads`: how many there were.
    fn a_read_caught_by_a_profile_is_made_again(
        session: &mut crate::Session,
        raw: lightcraft_catalog::PhotoId,
        caught: &std::sync::atomic::AtomicUsize,
        reads: &std::sync::atomic::AtomicUsize,
    ) {
        use std::sync::atomic::Ordering::SeqCst;
        let level = crate::media::SourceLevel::Preview;
        let last_read = || 4999.0 + reads.load(SeqCst) as f64;
        let stale = last_read() + 1.0;
        let as_shot = |s: &crate::Session| s.catalog.photo(raw).unwrap().as_shot_wb.map(|wb| wb.0);
        caught.store(1, SeqCst);
        let read = session.sources_with(&[(raw, None)], level).remove(0).1;
        assert_eq!(read.unwrap().1.as_shot_temp, last_read(), "facts of the second read");
        assert_ne!(last_read(), stale);
        assert_ne!(as_shot(session), Some(stale), "the catalog learnt nothing from the first");
        assert!(session.media.get(raw, level).is_some(), "the second read is kept");
        session.media.forget(raw);
        caught.store(2, SeqCst);
        assert!(session.sources_with(&[(raw, None)], level).remove(0).1.is_err(), "the second read was caught too");
        assert!(session.media.get(raw, level).is_none());
        assert_ne!(as_shot(session), Some(last_read()), "nor is its white balance the catalog's");
        // the White Balance Selector's read, the same
        caught.store(1, SeqCst);
        let (_, facts) = session.wb_source_now(raw, true).unwrap();
        assert_eq!(facts.as_shot_temp, last_read(), "facts of the second read");
        session.media.forget(raw);
        caught.store(2, SeqCst);
        assert!(session.wb_source_now(raw, true).is_err(), "the second read was caught too");
        assert!(session.media.get(raw, level).is_none());
        // a raw in memory, caught by a profile saved while another photo of the batch is decoded: read from its file
        // again (once), not served from the decode in memory
        let other = {
            let mut photo = (**session.catalog.photo(raw).unwrap()).clone();
            photo.id = lightcraft_catalog::PhotoId(session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
            let id = photo.id;
            session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            id
        };
        caught.store(0, SeqCst);
        assert!(session.sources_with(&[(raw, None)], level).remove(0).1.is_ok());
        assert!(session.media.get(raw, level).is_some(), "in memory");
        let before = reads.load(SeqCst);
        caught.store(1, SeqCst);
        let batch = session.sources_with(&[(raw, None), (other, None)], level);
        assert!(batch.iter().all(|(_, r)| r.is_ok()), "the profiles changed once");
        let from_file = batch[0].1.as_ref().unwrap().1.as_shot_temp;
        assert!(from_file >= 5000.0 + before as f64, "the raw in memory was read again, not served as it was");
        session.media.forget(raw);
        session.media.forget(other);
    }

    /// A camera profile saved while previews are built: the photos it catches are built with it, not counted as failed,
    /// and those not begun are not read first only to be thrown away.
    fn a_build_goes_on_with_a_profile_saved_meanwhile(
        session: &mut crate::Session,
        raw: lightcraft_catalog::PhotoId,
        save_newer: &(dyn Fn() + Sync),
        caught: &std::sync::atomic::AtomicUsize,
        reads: &std::sync::atomic::AtomicUsize,
    ) {
        use crate::activity::Lane::Previews;
        use crate::cmd::previews::test_gate::{self, PreviewGate};
        use crate::cmd::previews::{Built, PreviewBuild, build_photo, jobs_for};
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        use std::sync::atomic::Ordering::SeqCst;
        let mut ids = vec![raw];
        for n in 1..6 {
            let path = format!("/not connected/build-{n}.nef");
            let photo = Photo { id: PhotoId(raw.0 + 100 + n), source: Source::File { path }, ..(**session.catalog.photo(raw).unwrap()).clone() };
            ids.push(photo.id);
            session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        let asked: Vec<u64> = ids.iter().map(|id| id.0).collect();
        for wait in [true, false] {
            save_newer();
            // the profile comes when the first photos are about to be read, and before any is built
            let gate = std::sync::Arc::new(PreviewGate::default());
            test_gate::install(gate.clone());
            let save_then_go_on = || {
                assert!(gate.wait_entered(1));
                save_newer();
                gate.release();
            };
            let params = serde_json::json!({"ids": asked, "edge": 256, "wait": wait});
            let first = std::thread::scope(|scope| {
                if wait {
                    scope.spawn(save_then_go_on);
                }
                session.execute("library.buildPreviews", &params).unwrap();
                session.preview_build.clone().unwrap()
            });
            if !wait {
                save_then_go_on();
            }
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                // (first: photos a build has set aside are only in line after this)
                session.start_waiting();
                if session.follow_ups.is_empty() && !session.activity.lane_busy(Previews) && !session.activity.lane_waiting(Previews) {
                    break;
                }
                assert!(Instant::now() < deadline, "the builds end");
                std::thread::sleep(Duration::from_millis(5));
            }
            // a build that is waited for builds them itself; another leaves them to the one that follows it
            assert_eq!((first.done.load(SeqCst), first.again()), if wait { (ids.len(), 0) } else { (0, ids.len()) });
            let last = session.preview_build.clone().unwrap();
            assert_eq!((last.done.load(SeqCst), last.again()), (ids.len(), 0), "wait: {wait}");
            assert_eq!((first.failed.load(SeqCst), last.failed.load(SeqCst)), (0, 0), "wait: {wait}");
            for job in ids.iter().flat_map(|id| jobs_for(session, *id, Some(256))) {
                let (cache, key) = job.view_cache.as_ref().or(job.cache.as_ref()).unwrap();
                assert!(cache.get_at(job.cache_generation, *key).is_some(), "wait: {wait}");
            }
        }
        let jobs = jobs_for(session, raw, Some(256));
        save_newer();
        let before = reads.load(SeqCst);
        let build = PreviewBuild { total: 1, raws: [raw.0].into(), ..Default::default() };
        assert_eq!(build_photo(&build, raw.0, jobs, true, &Default::default()), Built::Outdated);
        assert_eq!(reads.load(SeqCst), before, "the file isn't read for a picture that is not kept");
        // one saved during the read: the picture is made, with the profile before
        let jobs = jobs_for(session, raw, Some(256));
        caught.store(1, SeqCst);
        assert_eq!(build_photo(&build, raw.0, jobs, true, &Default::default()), Built::Outdated);
        assert_eq!((reads.load(SeqCst), caught.load(SeqCst)), (before + 1, 0));
    }

    /// Through the loads themselves: a new profile is saved while they read the file.
    fn a_profile_saved_during_a_read_is_not_mixed_in(
        session: &mut crate::Session,
        raw: lightcraft_catalog::PhotoId,
        profile: CameraProfile,
        directory: PathBuf,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let level = crate::media::SourceLevel::Preview;
        let saves = std::sync::Arc::new(AtomicUsize::new(0));
        let save_newer = move || {
            let mut newer = profile.clone();
            newer.samples += 1 + saves.fetch_add(1, SeqCst);
            save(&newer, &directory).map(|_| ()).map_err(|e| e.to_string())
        };
        // how many of the next reads are caught by a new profile, and how many there were
        let [caught, reads] = [(); 2].map(|_| std::sync::Arc::new(AtomicUsize::new(0)));
        let (catch, read, save_too) = (caught.clone(), reads.clone(), save_newer.clone());
        session.media.file_loader = Some(std::sync::Arc::new(move |_, _, _| {
            if catch.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() {
                save_too()?;
            }
            let as_shot_temp = 5000.0 + read.fetch_add(1, SeqCst) as f64;
            let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp, ..Default::default() };
            Ok((lightcraft_raster::Rgb32f::new(8, 8), info))
        }));
        a_read_caught_by_a_profile_is_made_again(session, raw, &caught, &reads);
        let last_read = || 4999.0 + reads.load(SeqCst) as f64;
        let as_shot = |s: &crate::Session| s.catalog.photo(raw).unwrap().as_shot_wb.map(|wb| wb.0);
        // a worker's read, learnt from only after a newer profile came
        for newer_since in [true, false] {
            let read = session.frame_reads(&[(raw, None)], level).remove(0);
            let learned = read.learned(&read.load().unwrap());
            if newer_since {
                save_newer().unwrap();
            }
            session.learn_from_reads(&learned.into_iter().collect::<Vec<_>>());
            assert_eq!(as_shot(session) == Some(last_read()), !newer_since);
        }
        caught.store(1, SeqCst);
        assert!(session.source_now(raw, level).is_ok());
        assert!(session.media.get(raw, level).is_some(), "read once more, with the profile there is now");
        assert_eq!(session.source_info(raw).as_shot_temp, last_read(), "and its facts are of that read");

        save_newer().unwrap();
        caught.store(2, SeqCst);
        assert!(session.source_now(raw, level).is_err(), "the second read was caught too");
        assert_ne!(session.source_info(raw).as_shot_temp, last_read(), "nothing is taken from it");

        // Auto White Balance works from the facts of the read it makes (nothing to measure here: as shot)
        session.execute("library.select", &serde_json::json!({"ids": [raw.0]})).unwrap();
        let auto = session.execute("develop.wb", &serde_json::json!({"mode": "auto"})).unwrap();
        assert_eq!(auto["temp"], last_read());

        // a profile saved before a job reads the file, and after it was made: the read is as good as any, but its picture
        // is not kept under the job's keys, which stand for the profile before
        for newer_since in [true, false] {
            let mut slots = Vec::new();
            for thumbnail in [false, true] {
                save_newer().unwrap();
                let job = if thumbnail { session.thumb_job(raw, 256) } else { session.loupe_job(raw, 64, 64, true) }.unwrap();
                slots.extend(job.cache.clone().into_iter().chain(job.view_cache.clone()).map(|slot| (job.cache_generation, slot)));
                if newer_since {
                    save_newer().unwrap();
                }
                let done = job.run();
                assert!(done.rendered.is_ok() && done.loaded.is_some());
                session.accept(&done);
                assert!(session.media.get(raw, done.level).is_some());
            }
            assert_eq!(slots.len(), 2, "a thumbnail and a view");
            for (generation, (cache, key)) in slots {
                assert_eq!(cache.get_at(generation, key).is_none(), newer_since);
            }
            // Build Previews writes its pictures itself: such a photo is not built
            for force in [false, true] {
                save_newer().unwrap();
                let jobs = crate::cmd::previews::jobs_for(session, raw, Some(64));
                if newer_since {
                    save_newer().unwrap();
                }
                assert_eq!(crate::cmd::previews::run_photo(jobs, force), !newer_since, "force: {force}");
            }
        }

        // what a worker read teaches the catalog, unless the profiles changed since; a smart preview has none
        for (from_proxy, newer_since) in [(false, false), (false, true), (true, true)] {
            let read = session.frame_reads(&[(raw, None)], level).remove(0);
            let mut source = read.load().unwrap();
            source.from_proxy = from_proxy;
            let learned = read.learned(&source).unwrap();
            if newer_since {
                save_newer().unwrap();
            }
            assert_eq!(learned.still_hold(), from_proxy || !newer_since);
        }
        a_build_goes_on_with_a_profile_saved_meanwhile(session, raw, &|| save_newer().unwrap(), &caught, &reads);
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

        // A saved profile applies at once: the lookup returns it, the camera key changes and so does what a raw is decoded
        // as, and one decoded before is not used again (issue #6670). The JPEG's decode is all there is of it: its drive
        // is not connected.
        use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
        let [raw, jpeg] = [("a.nef", "NEF", MediaKind::Raw), ("b.jpg", "JPEG", MediaKind::Image)].map(|(name, format, kind)| {
            let id = PhotoId(session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
            let path = directory.join("not connected").join(name).to_string_lossy().into_owned();
            // (the raw's white balance is in Kelvin: the catalog learns it from a decode)
            let source_relative_wb = (kind == MediaKind::Raw).then_some(false);
            let photo = Photo { kind, source_relative_wb, ..Photo::new(id, Source::File { path }, name, format, 64, 64, "") };
            session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            id
        });
        let level = crate::media::SourceLevel::Preview;
        let decoded = |raw: bool| {
            let info = lightcraft_pipeline::SourceInfo { raw, as_shot_temp: 4321.0, ..Default::default() };
            crate::media::DecodedSource::new(std::sync::Arc::new(lightcraft_raster::Rgb32f::new(8, 8)), Some(info))
        };
        let old = decoded(true);
        session.media.insert_source(raw, level, old.clone());
        session.media.insert_source(jpeg, level, decoded(false));
        let decoded_as = session.wb_source_key(raw);
        let on_screen = |s: &mut crate::Session| [raw, jpeg].map(|id| s.loupe_job(id, 64, 64, true).unwrap().key);
        let shown = on_screen(&mut session);
        assert_eq!(on_screen(&mut session), shown);
        assert!(session.media.get(raw, level).is_some());
        assert_eq!(session.source_info(raw).as_shot_temp, 4321.0);
        let mut replacement = profile.clone();
        replacement.samples *= 100;
        save(&replacement, &directory).unwrap();
        assert_ne!(session.source_info(raw).as_shot_temp, 4321.0, "what the old decode said no longer counts");
        assert!(session.media.get(raw, level).is_none(), "the old decode is not used");
        session.media.insert_source(raw, level, old);
        assert!(session.media.get(raw, level).is_none(), "nor kept when it ends only now");
        assert!(session.wb_source_key(raw) != decoded_as);
        assert!(session.source_now(jpeg, level).is_ok(), "a JPEG has no camera profile: Auto Tone still has its pixels");
        let now = on_screen(&mut session);
        assert_ne!(now[0], shown[0], "an open raw is drawn again without an edit");
        assert_eq!(now[1], shown[1], "an open JPEG is not");
        assert_ne!(cache_key_for(Some(&directory)), profile_key, "the saved profile changes the camera profile fingerprint");
        assert_eq!(get(&profile.model).as_deref(), Some(&replacement), "a saved profile replaces the loaded one");
        assert_ne!(cache_key(), first, "a saved profile changes the camera render key");
        a_profile_saved_during_a_read_is_not_mixed_in(&mut session, raw, replacement, directory);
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
        let mut p = profile();
        // #3973's refused fit: blue led by red and blue together, an orange turns magenta
        p.matrix[2] = [2.97, -4.50, 2.57];
        assert!(bad(p), "a matrix the fit would refuse");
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
    fn saved_profile_is_found_after_earlier_miss() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let model = format!("TESTMISS-{}-{stamp}", std::process::id());
        let isolated = std::env::temp_dir().join(format!("lc-camera-profile-miss-{}-{stamp}", std::process::id()));
        let mut saved = profile();
        saved.model = model.clone();

        // A lookup before anything is saved caches the miss.
        assert!(get_from(&model, Some(&isolated)).is_none(), "no profile saved yet");

        // Saving replaces the on-disk file that the lookup reads.
        let saved_path = save(&saved, &isolated).unwrap();

        assert_eq!(get_from(&model, Some(&isolated)).as_deref(), Some(&saved), "a profile saved after the first lookup must be returned");
        let _ = std::fs::remove_file(saved_path);
        let _ = std::fs::remove_dir_all(&isolated);
    }

    #[test]
    fn saved_profile_is_found_after_earlier_miss_review_regression_1() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let alias = format!("TESTALIAS {} {stamp}", std::process::id());
        let saved_model = alias.replace(' ', "_");
        assert_eq!(file_name(&alias), file_name(&saved_model));
        cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert((None, alias.clone()), None);
        let dir = std::env::temp_dir().join(format!("lc-camera-profile-alias-{}-{stamp}", std::process::id()));
        let mut saved = profile();
        saved.model = saved_model;
        save(&saved, &dir).unwrap();
        let still_cached = cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains_key(&(None, alias.clone()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!still_cached, "saving a profile must invalidate the cached miss for {alias:?}, which maps to the same file");
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("ILCE-7M4"), "ILCE-7M4.json");
        assert_eq!(file_name(" DSC-RX100M3 "), "DSC-RX100M3.json");
        assert_eq!(file_name("../../etc/passwd"), "______etc_passwd.json");
        assert_eq!(file_name("Ω 1/2"), "__1_2.json");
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

    /// A raw of `model` without colour matrices, balanced as `white` says: at the gains it records, at an estimate, or
    /// at none.
    fn raw_balanced(model: &str, white: WhiteBasis) -> lightcraft_raw::RawImage {
        let area = lightcraft_raw::Rect::new(0, 0, 2, 2);
        let mut raw = lightcraft_raw::RawImage {
            format: lightcraft_raw::RawFormat::Crw,
            width: 2,
            height: 2,
            cpp: 1,
            data: lightcraft_raw::RawData::U16(vec![0; 4]),
            cfa: lightcraft_raw::Cfa::bayer("RGGB"),
            bits: 12,
            black: Default::default(),
            white: vec![4095.0],
            active_area: area,
            crop: area,
            orientation: Default::default(),
            color: Default::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: Default::default(),
            metadata: lightcraft_raw::Metadata { make: Some("Canon".into()), model: Some(model.into()), ..Default::default() },
            lens_metadata: Default::default(),
        };
        match white {
            WhiteBasis::Recorded => raw.wb_multipliers = Some([2.0, 1.0, 1.5]),
            WhiteBasis::Estimated(_) => {
                raw.wb_multipliers = Some([1.9, 1.0, 1.6]);
                raw.color.wb_estimated = true;
            }
            WhiteBasis::Unbalanced => {}
        }
        raw
    }

    /// A profile's colour maps camera RGB balanced at the white its samples had: calibrated at unit gains (a raw that
    /// records no white, decoded before its white was estimated), it is not used for a raw now decoded at an estimate,
    /// and says to calibrate again. A profile written before the field existed counts as balanced at the recorded white:
    /// it keeps working for every body that records one, and no longer for a body that records none.
    #[test]
    fn a_profile_holds_only_for_raws_balanced_at_its_white() {
        let estimate = WhiteBasis::Estimated(lightcraft_raw::WB_ESTIMATE_VERSION);
        let [recorded, estimated, unbalanced] =
            [WhiteBasis::Recorded, estimate, WhiteBasis::Unbalanced].map(|w| raw_balanced("Canon PowerShot G6", w));
        assert_eq!([&recorded, &estimated, &unbalanced].map(white_basis), [WhiteBasis::Recorded, estimate, WhiteBasis::Unbalanced]);
        // a recorded neutral or white point is a recorded white as gains are
        let mut neutral = raw_balanced("Canon PowerShot G6", WhiteBasis::Unbalanced);
        neutral.color.as_shot_neutral = Some([0.5, 1.0, 0.7]);
        assert_eq!(white_basis(&neutral), WhiteBasis::Recorded);
        let mut xy = raw_balanced("Canon PowerShot G6", WhiteBasis::Unbalanced);
        xy.color.as_shot_white_xy = Some(lightcraft_color::Xy { x: 0.33, y: 0.34 });
        assert_eq!(white_basis(&xy), WhiteBasis::Recorded);

        let g6 = CameraProfile { model: "Canon PowerShot G6".into(), ..profile() };
        // calibrated at unit gains, decoded now at an estimate
        let at_unit_gains = g6.clone().on(WhiteBasis::Unbalanced);
        assert!(at_unit_gains.fits(&raw_balanced("Canon PowerShot G6", WhiteBasis::Unbalanced)));
        assert!(!at_unit_gains.fits(&estimated), "calibrated at unit gains: not for a raw balanced at an estimate");
        let note = stale_note(&at_unit_gains, &estimated).expect("a note");
        assert!(note.contains("calibrate") && note.contains("Canon PowerShot G6") && note.contains("estimated"), "{note}");
        // calibrated at today's estimate: used; at another version of the estimate: not
        assert!(g6.clone().on(estimate).fits(&estimated) && stale_note(&g6.clone().on(estimate), &estimated).is_none());
        assert!(!g6.clone().on(WhiteBasis::Estimated(lightcraft_raw::WB_ESTIMATE_VERSION + 1)).fits(&estimated), "another estimate");
        assert!(!g6.clone().on(estimate).fits(&recorded), "an estimate is not the recorded white");

        // a file written before the field: what an earlier build saved (no `white`)
        let mut old: serde_json::Value = serde_json::to_value(&g6).unwrap();
        old.as_object_mut().unwrap().remove("white");
        let old = parse(&serde_json::to_vec(&old).unwrap(), "old profile").unwrap();
        assert_eq!(old.white, WhiteBasis::Recorded);
        assert!(old.fits(&recorded), "a body that records its white: as before");
        assert!(!old.fits(&estimated) && !old.fits(&unbalanced), "a body that records none was balanced otherwise then");
        assert!(stale_note(&old, &estimated).is_some_and(|n| n.contains("calibrate")));
        // a new file says which white it was calibrated at, and reads back the same
        let new = g6.on(estimate);
        let json = serde_json::to_string(&new).unwrap();
        assert!(json.contains("\"white\""), "{json}");
        assert_eq!(parse(json.as_bytes(), "new profile").unwrap(), new);
        assert!(
            parse(br#"{"version":1,"model":"X","files":5,"samples":9,"matrix":[[1,0,0],[0,1,0],[0,0,1]],"hue_sat":null,"white":"sideways"}"#, "bad")
                .is_err()
        );
    }

    /// A profile fitted at a white other than the recorded one is written as format version 2, which releases before
    /// the field refuse, so they don't apply it to the raws they decode at another white; one fitted at the recorded
    /// white stays version 1, which they keep using. A file whose version and white disagree is refused.
    #[test]
    fn a_profile_at_another_white_is_a_format_older_releases_refuse() {
        let dir = std::env::temp_dir().join(format!("lc-camera-profile-white-version-{}", std::process::id()));
        // what a release before the field accepts: version 1 (it ignores fields it doesn't know)
        let release_reads = |path: &Path| serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap()).unwrap()["version"] == 1;
        let whites =
            [WhiteBasis::Recorded, WhiteBasis::Unbalanced, WhiteBasis::Estimated(lightcraft_raw::WB_ESTIMATE_VERSION), WhiteBasis::Estimated(7)];
        for white in whites {
            let profile = profile().on(white);
            let path = save(&profile, &dir).unwrap();
            assert_eq!(load(&path).unwrap(), profile, "{white:?}: this build reads it back");
            assert_eq!(release_reads(&path), white == WhiteBasis::Recorded, "{white:?}: an older release uses it only at the recorded white");
            // the version written goes with the white: either one changed alone is a damaged file
            let mut json: serde_json::Value = serde_json::to_value(&profile).unwrap();
            json["version"] = if white == WhiteBasis::Recorded { 2 } else { 1 }.into();
            assert!(parse(&serde_json::to_vec(&json).unwrap(), "swapped").is_err(), "{white:?} with the other version");
        }
        // an older file (version 1, no white) reads as recorded; a version 2 file without a white is refused
        let mut json: serde_json::Value = serde_json::to_value(profile()).unwrap();
        json.as_object_mut().unwrap().remove("white");
        assert_eq!(parse(&serde_json::to_vec(&json).unwrap(), "old").unwrap().white, WhiteBasis::Recorded);
        json["version"] = 2.into();
        assert!(parse(&serde_json::to_vec(&json).unwrap(), "no white").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The lookup the camera look is fitted with: the built-in profile of a body that records its white is used as it
    /// is, byte for byte; for a raw of that model balanced at another white the model has no profile.
    #[test]
    fn the_lookup_leaves_out_a_profile_balanced_at_another_white() {
        for (model, json) in BUNDLED {
            let built_in = parse(json.as_bytes(), model).unwrap();
            assert_eq!(built_in.white, WhiteBasis::Recorded, "{model}: every built-in body records its white");
            let mut json: serde_json::Value = serde_json::from_str(json).unwrap();
            json.as_object_mut().unwrap().insert("white".into(), serde_json::json!("recorded"));
            assert_eq!(parse(&serde_json::to_vec(&json).unwrap(), model).unwrap(), built_in, "{model}: the same profile");
        }
        let model = "ILCE-7M4";
        let used = for_raw(&raw_balanced(model, WhiteBasis::Recorded)).expect("the built-in profile");
        assert_eq!(Some(used), get(model));
        for white in [WhiteBasis::Estimated(lightcraft_raw::WB_ESTIMATE_VERSION), WhiteBasis::Unbalanced] {
            assert!(for_raw(&raw_balanced(model, white)).is_none(), "{white:?}: as a model without a profile");
        }
        assert!(for_raw(&lightcraft_raw::RawImage { metadata: Default::default(), ..raw_balanced(model, WhiteBasis::Recorded) }).is_none());
    }

    /// Pairs balanced at different whites are not pooled: a model's profile is fitted on the white most of its photos
    /// have, and the others are left out with an error that says so.
    #[test]
    fn a_pool_fits_one_white_per_model() {
        let truth = Mat3([[1.5, -0.4, -0.1], [-0.2, 1.4, -0.2], [0.0, -0.3, 1.3]]);
        let pairs: Vec<([f64; 3], [f64; 3])> = (0..6usize)
            .flat_map(|r| (0..6usize).flat_map(move |g| (0..6usize).map(move |b| [r, g, b].map(|v| 0.05 + v as f64 * 0.15))))
            .map(|c| (c, truth.apply(c)))
            .collect();
        let model = |files: usize| Model { files, tone_files: 0, pairs: pairs.clone(), tone: Vec::new() };
        let estimate = WhiteBasis::Estimated(lightcraft_raw::WB_ESTIMATE_VERSION);
        let mut pool = Pool::default();
        pool.models.insert(("G6".into(), WhiteBasis::Unbalanced), model(2));
        pool.models.insert(("G6".into(), estimate), model(7));
        pool.models.insert(("D60".into(), WhiteBasis::Recorded), model(5));
        let mut other = Pool::default();
        other.models.insert(("G6".into(), WhiteBasis::Unbalanced), model(4));
        pool.merge(other);
        assert_eq!(pool.files(), vec![("D60".into(), 5), ("G6".into(), 7)]);
        let fitted = pool.fit(5);
        let profiles: Vec<_> = fitted.iter().filter_map(|r| r.as_ref().ok()).map(|p| (p.model.as_str(), p.files, p.white)).collect();
        assert_eq!(profiles, vec![("D60", 5, WhiteBasis::Recorded), ("G6", 7, estimate)]);
        let left_out: Vec<_> = fitted.iter().filter_map(|r| r.as_ref().err()).collect();
        assert!(left_out.len() == 1 && left_out[0].contains("G6: 6 photo(s)") && left_out[0].contains("left out"), "{left_out:?}");
        // the other way round, the white with more photos wins
        pool.models.insert(("G6".into(), WhiteBasis::Unbalanced), model(9));
        assert!(pool.fit(5).iter().flatten().any(|p| p.model == "G6" && p.white == WhiteBasis::Unbalanced && p.files == 9));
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

    #[test]
    fn external_profile_addition_changes_cache_key() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let profiles_dir = std::env::temp_dir().join(format!("lc-camera-profile-external-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&profiles_dir).unwrap();
        let now = Instant::now();
        let before = cache_key_at(Some(&profiles_dir), now);
        let mut external = profile();
        external.model = format!("TESTEXT-{}-{stamp}", std::process::id());
        let path = profiles_dir.join(file_name(&external.model));
        std::fs::write(&path, serde_json::to_vec(&external).unwrap()).unwrap();
        let after = cache_key_at(Some(&profiles_dir), now + RESCAN_EVERY);
        let _ = std::fs::remove_dir_all(&profiles_dir);
        assert_ne!(before, after, "a profile added outside save() must change the render cache key");
    }
}
