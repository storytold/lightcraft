//! Smart previews: a compact proxy of each photo (its decoded preview-size source, about 1 MB)
//! kept in the library, so photos stay editable — and exportable at proxy size — while their
//! originals are offline (an unplugged drive). The proxy is the scene-linear source scaled into
//! 0..1 by a stored factor, sRGB-encoded and saved as a JPEG after a one-line header. The header
//! also keeps the decoder's file-local camera tone curve (Sony ARW camera look), which is applied
//! at render time and is not baked into the pixels, and the file's other decoder facts (its colour
//! model, gain table map, semantic mattes and, for a camera with measured looks, how the pixels
//! relate to the camera's own colour) ride in a tail after the JPEG, so offline edits
//! interpret the stored pixels the same way the online source did.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::Photo;
use lightcraft_color::transfer::linear_to_srgb;
use lightcraft_pipeline::SourceInfo;
use lightcraft_pipeline::masks::{MatteKind, Mattes};
use lightcraft_pipeline::tone::CameraTone;
use lightcraft_raster::{Image, Rgb32f, Rgba8};

mod availability;
pub use availability::Availability;

const MAGIC: &[u8] = b"LCSP1\n";

/// Raw proxies retain their sensor/preview interpretation; rendered-image identities stay unchanged.
pub(crate) fn raw_interpretation(p: &Photo) -> Option<bool> {
    (p.kind == lightcraft_catalog::MediaKind::Raw).then(|| p.develops_raw())
}

/// The proxy's file name by content and raw interpretation, so matching copies share one.
pub fn file_name(p: &Photo) -> String {
    let mut key = lightcraft_preview::Hasher128::new();
    key.str(&crate::media::content_key(p));
    if let Some(raw) = raw_interpretation(p) {
        key.str("raw-proxy-v1").u64(u64::from(raw)).u64(crate::media::decoder_key(p));
    }
    format!("{:032x}.lcsp", key.finish().0)
}

/// The default sharded location of a proxy; the two-character prefix bounds each folder.
pub fn sharded_file_path(dir: &Path, p: &Photo) -> PathBuf {
    shard(dir, &file_name(p))
}

fn shard(dir: &Path, name: &str) -> PathBuf {
    match name.get(..2) {
        Some(shard) => dir.join(shard).join(name),
        None => dir.join(name),
    }
}

/// Immutable proxy candidates. Construction does no I/O; workers check stored interpretation.
#[derive(Clone)]
pub struct PreviewPath {
    dir: PathBuf,
    current: PathBuf,
    previous: Option<PathBuf>,
    raw: Option<bool>,
    infrared: bool,
    orf: bool,
    trust_pre_facts: bool,
}

impl PreviewPath {
    pub(crate) fn new(dir: &Path, p: &Photo) -> Self {
        let raw = raw_interpretation(p);
        let infrared = crate::media::uses_infrared(p, &p.develop);
        let previous = raw.filter(|_| !infrared).map(|_| {
            let h = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(p)).finish();
            shard(dir, &format!("{:032x}.lcsp", h.0))
        });
        let orf = p.format.eq_ignore_ascii_case("ORF");
        let trust_pre_facts = !p.sensor_promoted;
        Self { dir: dir.to_path_buf(), current: sharded_file_path(dir, p), previous, raw, infrared, orf, trust_pre_facts }
    }

    /// Current and content-only legacy identities, including files retained only for recovery.
    pub(crate) fn candidates(&self) -> Vec<PathBuf> {
        self.paths(true)
    }

    /// Raw facts do not identify an old ORF writer; only this decoder's sensor identity is trusted.
    /// Candidate selection is independent of disk state, including for worker-checked UI status.
    pub(crate) fn load_candidates(&self) -> impl Iterator<Item = (PathBuf, Compatibility)> + '_ {
        self.paths(!self.legacy_sensor_orf()).into_iter().map(|path| {
            let compatibility =
                if self.is_legacy(&path) { self.legacy_compatibility(self.raw, self.trust_pre_facts) } else { Compatibility::strict(self.raw) };
            (path, compatibility)
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn require_facts(&mut self) {
        self.trust_pre_facts = false;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn current_candidates(&self) -> Vec<PathBuf> {
        self.paths(false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_legacy_sensor_proxy(&self) -> std::io::Result<bool> {
        for path in self.candidates().into_iter().filter(|path| self.is_legacy(path)) {
            if compatible_facts(&path, Compatibility::LegacySensorRaw)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn is_legacy(&self, path: &Path) -> bool {
        self.previous.as_ref().is_some_and(|old| old.file_name() == path.file_name())
    }

    fn legacy_sensor_orf(&self) -> bool {
        self.raw == Some(true) && self.orf
    }

    fn legacy_compatibility(&self, raw: Option<bool>, trusted: bool) -> Compatibility {
        if raw == Some(true) && !self.orf && trusted { Compatibility::LegacySensorRaw } else { Compatibility::strict(raw) }
    }

    fn paths(&self, legacy: bool) -> Vec<PathBuf> {
        std::iter::once(&self.current)
            .chain(self.previous.iter().filter(|_| legacy))
            .flat_map(|path| std::iter::once(path.clone()).chain(path.file_name().map(|name| self.dir.join(name))))
            .collect()
    }

    /// Rebuilds write only their captured interpretation; older identities remain read-only.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn write_path(&self) -> &Path {
        &self.current
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn expected_raw(&self) -> Option<bool> {
        self.raw
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn expected_infrared(&self) -> bool {
        self.infrared
    }

    /// A legacy proxy with verified opposite facts is kept for Undo. An old facts-less
    /// proxy may also be retained, while an opening refresh can build a separate usable copy.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn retained_for_undo(&self, path: &Path, allow_pre_facts: bool) -> std::io::Result<bool> {
        if let Some(raw) = self.raw
            && self.is_legacy(path)
        {
            return compatible_facts(path, self.legacy_compatibility(Some(!raw), allow_pre_facts));
        }
        Ok(false)
    }

    /// Retention and repair need to find any remaining file, even when its pixels cannot be used.
    pub(crate) fn resolve(&self) -> PathBuf {
        self.candidates().into_iter().find(|path| path.exists()).unwrap_or_else(|| self.current.clone())
    }

    /// Whether any candidate file exists, so a failed original is not blamed on a missing proxy.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn any_file_exists(&self) -> bool {
        self.candidates().iter().any(|path| path.exists())
    }

    /// A headless job can choose the proxy route without retaining pixels for the whole queue.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_candidate(&self) -> bool {
        self.load_candidates().any(|(path, compatibility)| compatible_header(&path, compatibility))
    }

    /// Existing but incompatible/damaged proxies must not make the opening refresh look complete.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn needs_refresh(&self, is_stale: impl FnOnce(&Path) -> bool) -> bool {
        // An opening scan checks framing, interpretation and versions. Full JPEG validation
        // belongs to the worker about to reuse or render the pixels.
        let mut found = self.legacy_sensor_orf() && self.candidates().iter().any(|path| path.exists());
        for (path, compatibility) in self.load_candidates() {
            if path.exists() {
                found = true;
                if compatible_header(&path, compatibility) {
                    return is_stale(&path);
                }
            }
        }
        found
    }

    /// Give the file this identity's usable proxy holds to `to`, for a photo whose raw data are unchanged under
    /// another identity (a lossless conversion): the same interpretation only, and nothing that `to` already has.
    /// The proxy is linked, or copied where links are not possible; the old name stays for Undo.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn carry_to(&self, to: &PreviewPath) -> std::io::Result<bool> {
        if self.raw != to.raw || self.infrared != to.infrared || to.load().is_ok() {
            return Ok(false);
        }
        let Ok((from, source)) = self.load_with_path() else { return Ok(false) };
        // A pre-facts sensor proxy is usable only at its content-only identity.
        if self.raw.is_some() && source.info.is_none() {
            return Ok(false);
        }
        let target = to.write_path();
        if let Some(dir) = target.parent()
            && !dir.is_dir()
        {
            std::fs::create_dir(dir)?;
        }
        if std::fs::hard_link(&from, target).is_err() {
            copy_proxy(&from, target)?;
        }
        Ok(true)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn load(&self) -> Result<crate::media::DecodedSource, String> {
        self.load_with_path().map(|(_, source)| source)
    }

    /// Framing alone cannot establish that the JPEG decodes or the facts match its consumer.
    pub(crate) fn load_with_path(&self) -> Result<(PathBuf, crate::media::DecodedSource), String> {
        let mut error = None;
        for (path, compatibility) in self.load_candidates() {
            match load_compatible(&path, compatibility) {
                Ok(mut source) => {
                    source.infrared = self.infrared;
                    return Ok((path, source));
                }
                Err(e) if error.is_none() && !matches!(path.try_exists(), Ok(false)) => {
                    error = Some(format!("{}: {e}", path.display()));
                }
                Err(_) => {}
            }
        }
        let error = error.unwrap_or_else(|| format!("{}: missing or incomplete smart preview", self.current.display()));
        Err(format!("{error}; reconnect the original and use Build Smart Previews"))
    }
}

/// The facts needed to reuse pixels at a particular proxy identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Compatibility {
    Rendered,
    PreviewRaw,
    SensorRaw,
    LegacySensorRaw,
}

impl Compatibility {
    fn strict(raw: Option<bool>) -> Self {
        match raw {
            None => Self::Rendered,
            Some(false) => Self::PreviewRaw,
            Some(true) => Self::SensorRaw,
        }
    }

    fn accepts(self, head: &serde_json::Value, raw: Option<bool>) -> bool {
        match (self, raw) {
            (Self::Rendered, _) | (Self::PreviewRaw, Some(false)) | (Self::SensorRaw | Self::LegacySensorRaw, Some(true)) => true,
            // Only content-key sensor proxies can fall back to the catalog's RAW facts.
            (Self::LegacySensorRaw, None) => {
                head.get("tail").is_none() && head.get(ENC_FIELD).is_none_or(|enc| enc.as_u64().is_some_and(|v| v < FACTS_ENCODE_VERSION))
            }
            _ => false,
        }
    }
}

fn load_compatible(path: &Path, compatibility: Compatibility) -> Result<crate::media::DecodedSource, String> {
    if !compatible_header(path, compatibility) {
        return Err("missing or incompatible smart preview".into());
    }
    // Recheck compatibility with the actual bytes; the file may have changed since the prefilter.
    load_proxy(path, compatibility)
}

/// Locate any existing proxy for retention/repair, in either layout or identity.
/// Use `PreviewPath` loading to check whether its pixels are compatible.
pub fn file_path(dir: &Path, p: &Photo) -> PathBuf {
    let preview = PreviewPath::new(dir, p);
    let current = preview.resolve();
    if let Some(raw) = preview.raw
        && !preview.infrared
        && !current.exists()
    {
        // Undo may have changed the interpretation since the last Build. Only retention
        // considers this other identity, never loading, rendering or discarding.
        let mut other = p.clone();
        other.preview_only = raw.then(String::new);
        let retained = PreviewPath::new(dir, &other).resolve();
        if retained.exists() {
            return retained;
        }
    }
    current
}

/// Resolve a sharded path to an older flat file when present. Call only off the UI thread:
/// checking a removable drive synchronously could stall drawing.
pub fn existing_file_path(dir: &Path, sharded: PathBuf) -> PathBuf {
    if sharded.exists() {
        return sharded;
    }
    let Some(name) = sharded.file_name() else { return sharded };
    let legacy = dir.join(name);
    if legacy.exists() { legacy } else { sharded }
}

/// Publish the copy only after the complete proxy has been written and verified.
#[cfg(not(target_arch = "wasm32"))]
fn copy_proxy(from: &Path, to: &Path) -> std::io::Result<()> {
    let bytes = lightcraft_catalog::safe_file::read_regular(from, FILE_MAX as u64)?;
    lightcraft_catalog::safe_file::write_new(to, &bytes)
}

/// The most header [`is_valid`] reads (the JSON line before the JPEG).
const HEADER_MAX: u64 = 4096;

/// Bound JSON independently of matte planes without dropping supported DNG tables. At 24 JSON
/// bytes per float, two 2^22-gain maps plus three 2^20-entry RGB profile tables need 408 MiB;
/// 512 MiB leaves room for their structure and the other facts. Keep encode and reads in agreement.
const FACTS_MAX: usize = 512 * 1024 * 1024;

/// Total encoded proxy budget, including JPEG, facts and matte planes. Leave another 512 MiB
/// beyond the supported facts budget for pixels and mattes; reject larger proxies explicitly
/// rather than allocating from an untrusted file length. Encoding obeys the same limit.
const FILE_MAX: usize = 1024 * 1024 * 1024;

/// Check framing and declared facts without decoding JPEG pixels or copying matte planes.
fn compatible_header(path: &Path, compatibility: Compatibility) -> bool {
    compatible_facts(path, compatibility).unwrap_or(false)
}

fn compatible_facts(path: &Path, compatibility: Compatibility) -> std::io::Result<bool> {
    use std::io::{ErrorKind, Read, Seek, SeekFrom};
    let mut file = match crate::read_file::open_regular(path) {
        Ok(file) => file,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => return Ok(false),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    if len > FILE_MAX as u64 {
        return Ok(false);
    }
    let Some((header, tail)) = framed_header(&mut file, len)? else { return Ok(false) };
    if tail == 0 {
        return Ok(compatibility.accepts(&header, None));
    }
    if tail < 4 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(len - tail))?;
    let mut n = [0; 4];
    file.read_exact(&mut n)?;
    let n = u64::from(u32::from_le_bytes(n));
    // Stream only the bounded facts JSON. The raw flag does not require its matte planes.
    if n > FACTS_MAX as u64 || n > tail - 4 {
        return Ok(false);
    }
    let facts: SmartFacts = match serde_json::from_reader(std::io::BufReader::new(file.take(n))) {
        Ok(facts) => facts,
        Err(e) if e.is_io() => return Err(std::io::Error::from(e)),
        Err(_) => return Ok(false),
    };
    Ok(compatibility.accepts(&header, Some(facts.raw)) && matte_bytes(&facts.mattes) == Some(tail - 4 - n))
}

/// The header field that records which version of the camera-look fit (`camera_preview::LOOK_VERSION`)
/// wrote the proxy's pixels (colour matrix and profile are baked into them) and stored tone curve.
const LOOK_FIELD: &str = "look_version";

/// Geometry database used by the camera-look fit baked into the proxy's pixels.
const LENS_FIELD: &str = "lens_db";

/// The JPEG quality a smart preview's pixels are stored at. The original 92 left the 8×8 DCT's
/// quantised DC — each block's own mean, luma and chroma — visible as block steps across the frame
/// and as a small constant colour shift; that is the largest part of what a proxy gets wrong
/// against the original, and the only part a parameter can reach. 97 shrinks those quantisers to
/// roughly 1/2.6 of their steps, which is what removes the steps, at about twice the file size
/// (~1 MB per preview at 2560 px). What is left is the 8-bit sRGB quantisation itself, which only
/// a lossless proxy format can close. (ICED: the measured change is printed by the fidelity test
/// below; drop this to 95 for ~1.4× the size and roughly half the gain.)
const JPEG_QUALITY: u8 = 97;

/// The header field that records which version of this module's own encoding wrote a proxy's pixels
/// (the source mapping above and [`JPEG_QUALITY`]). Not to be confused with [`LOOK_FIELD`], which
/// tracks the camera-look fit that is baked into those pixels.
const ENC_FIELD: &str = "enc";

/// The first encode version to write decoder facts.
const FACTS_ENCODE_VERSION: u64 = 3;

/// The value of [`ENC_FIELD`] this build writes. Bump it whenever [`encode`]'s mapping, JPEG
/// settings or stored facts change, so proxies an older build wrote are rebuilt: a missing field
/// reads as 0, which makes every proxy from before this version stale. Version 2 is the first to
/// record the field at all (a version 1 proxy is stored at JPEG quality 92, which this build
/// raises to [`JPEG_QUALITY`]); version 3 is the first to store the decoder facts in the tail;
/// version 4 adds Apple ProRAW's profile curve for Lightroom's tone chain (process V17); version 5
/// adds the source colour facts needed for measured camera looks, which only a camera with measured looks has
/// (see [`ENCODE_VERSION_MEASURED`]); version 6 stores the same facts for the X-T5, whose looks came after version 5.
/// A stale proxy whose original is offline is kept as it is (see [`is_stale`]).
/// Crate-visible so the look-marker test pins the marker format to it instead of to a literal.
pub(crate) const ENCODE_VERSION: u64 = 6;

/// The first [`ENCODE_VERSION`] whose proxy of a photo shot on a camera with measured looks is up to date: it stores the
/// colour facts those looks render from for every such camera (an X-T5 proxy from before 6 has none; an X-T4 one
/// written as 5 is rebuilt too, as the check doesn't tell the cameras apart). A photo of another camera gets nothing
/// new from versions 5 and 6, so its version 4 proxy stays current and is not rebuilt for them.
///
/// **Raise this, and [`ENCODE_VERSION`] with it, when looks are added for another camera**, or its proxies (and the
/// folders already checked) pass for current.
const ENCODE_VERSION_MEASURED: u64 = 6;

/// The first [`ENCODE_VERSION`] whose proxy is up to date for every other photo (the last bump that changed the
/// pixels or facts every photo has).
pub(crate) const ENCODE_VERSION_PLAIN: u64 = 4;

/// The oldest encoding version that is up to date for a photo, by whether its camera has measured looks.
const fn required_encode_version(measured: bool) -> u64 {
    if measured { ENCODE_VERSION_MEASURED } else { ENCODE_VERSION_PLAIN }
}

/// The version of how a raw's preview-size source is decoded from its sensor data, apart from the camera-look fit
/// (`camera_preview::LOOK_VERSION`). A smart preview keeps that source, so a raw's proxy written by an older one is
/// rebuilt from its original when that is online, like one from an older fit. This version does not stale other photos.
///
/// **Bump this whenever a change makes the decode give different pixels at preview size** (the demosaic, highlight
/// reconstruction, the colour model). `RENDER_CACHE_VERSION` covers renders and in-memory sources; this covers the
/// persisted ones.
///
/// 0: no field (before it existed); 1: raws that don't bin at preview size (`files::bin_factor` is `None`: Bayer
/// sensors under about 4600 px on the long side, X-Trans under about 5760 px) demosaic the white-balanced mosaic with
/// the clip mask (#1328).
/// 2: downsized lossless Sony ILCE-7M4, ILCE-7RM5 and ILCE-7CM2 ARWs carry their baked-in white balance in the colour model (#4078).
/// 3: RX1RM3 raw sources carry the baseline exposure and separate baked-in and remaining YCbCr white-balance gains.
pub const SOURCE_VERSION: u32 = 3;

/// The header field that records [`SOURCE_VERSION`].
const SOURCE_FIELD: &str = "source_version";

/// The decoder facts a render interprets its settings against, stored with the proxy's pixels so
/// an offline original edits like it did online (the catalog's header facts cannot carry them).
/// In the proxy's tail, not its header: a real file's gain table map runs far past any header
/// budget (up to 12 336 gains).
#[derive(serde::Serialize, serde::Deserialize)]
struct SmartFacts {
    raw: bool,
    as_shot_temp: f64,
    as_shot_tint: f64,
    relative_wb: bool,
    legacy_relative_wb: bool,
    lens: Option<lightcraft_develop::EmbeddedLens>,
    // Older readers expect a five-element gain array inside the lens. An unknown coefficient shape
    // would discard the whole tail, including white balance and mattes. They ignore this sibling field.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient_fact")]
    lens_attenuation: Option<lightcraft_develop::EmbeddedVignette>,
    camera_color: Option<lightcraft_pipeline::CameraColor>,
    local_tone: Option<lightcraft_pipeline::local_tone::LocalTone>,
    /// How the pixels relate to the camera's own colour, for a camera with measured looks.
    #[serde(default, deserialize_with = "lenient_fact")]
    camera_rgb: Option<lightcraft_pipeline::looks::CameraRgb>,
    /// `SourceInfo::default_tone`. Smart previews are built without the photo's imported camera profile,
    /// but can still carry the default-tone offset of a DNG whose embedded edits prevented a preview fit.
    #[serde(default)]
    default_tone: Option<f32>,
    /// Apple ProRAW's profile curve for Lightroom's tone chain (absent before version 4: such a
    /// proxy renders ProRAW on the camera-curve path, retaining V16 behavior).
    #[serde(default, deserialize_with = "lenient_fact")]
    proraw: Option<lightcraft_pipeline::proraw::ProRawTone>,
    /// The semantic mattes whose bytes follow the facts, in this order.
    #[serde(default, deserialize_with = "read_mattes")]
    mattes: Vec<StoredMatte>,
    /// The stored camera tone is an imported profile's curve, applied per channel
    /// ([`lightcraft_pipeline::SourceInfo::camera_tone_rgb`]; absent in older proxies: on luminance).
    #[serde(default)]
    camera_tone_rgb: bool,
}

/// Deserialize optional curves leniently so a damaged or incompatible curve is ignored
/// instead of discarding the rest of `SmartFacts` and its stored mattes.
fn lenient_fact<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: serde::de::DeserializeOwned,
    D: serde::Deserializer<'de>,
{
    let value: Option<serde_json::Value> = serde::Deserialize::deserialize(deserializer)?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

/// One stored matte's shape; its `len` bytes of 0..255 alpha follow the facts.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredMatte {
    kind: u8,
    w: usize,
    h: usize,
    len: usize,
}

/// Bound the list during deserialization, including when scanning a large facts tail.
const MAX_STORED_MATTES: usize = 64;

fn read_mattes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<StoredMatte>, D::Error> {
    struct Shapes;
    impl<'de> serde::de::Visitor<'de> for Shapes {
        type Value = Vec<StoredMatte>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list of smart preview mattes")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut mattes = Vec::new();
            while let Some(matte) = seq.next_element()? {
                if mattes.len() == MAX_STORED_MATTES {
                    return Err(serde::de::Error::custom("too many smart preview mattes"));
                }
                mattes.push(matte);
            }
            Ok(mattes)
        }
    }
    deserializer.deserialize_seq(Shapes)
}

/// Most pixels of a proxy's picture (8192 x 8192; a preview is about 2560 px on its long edge).
const MAX_PROXY_PIXELS: u64 = 1 << 26;

/// Use the same shape and length checks for compatibility and decoding, without allocating
/// matte planes just to inspect an offline proxy. Every tail byte must belong to a known matte.
fn parse_facts(json: &[u8], plane_bytes: u64) -> Option<SmartFacts> {
    if json.len() > FACTS_MAX {
        return None;
    }
    let facts: SmartFacts = serde_json::from_slice(json).ok()?;
    (matte_bytes(&facts.mattes)? == plane_bytes).then_some(facts)
}

fn matte_bytes(mattes: &[StoredMatte]) -> Option<u64> {
    let mut total = 0_u64;
    for m in mattes {
        MatteKind::from_code(m.kind)?;
        if m.w == 0 || m.h == 0 || m.w.checked_mul(m.h)? != m.len {
            return None;
        }
        total = total.checked_add(m.len as u64)?;
    }
    Some(total)
}

/// The facts and mattes a proxy's tail holds: the length-prefixed JSON, then one byte plane per
/// stored matte. `None` means the declared tail is malformed and must not be used.
fn stored_facts(head: &serde_json::Value, bytes: &[u8]) -> Option<(SmartFacts, Mattes)> {
    let tail = usize::try_from(head.get("tail")?.as_u64()?).ok()?;
    if tail == 0 || tail > bytes.len() {
        return None;
    }
    let t = bytes.get(bytes.len() - tail..)?;
    let n = u32::from_le_bytes(t.get(..4)?.try_into().ok()?) as usize;
    let mut at = 4_usize.checked_add(n)?;
    let mut facts = parse_facts(t.get(4..at)?, t.len().checked_sub(at)? as u64)?;
    if let Some(lens) = &mut facts.lens {
        lens.vignette = lens.vignette.or(facts.lens_attenuation);
    }
    let mut mattes = Mattes::default();
    for m in &facts.mattes {
        let kind = MatteKind::from_code(m.kind)?;
        let end = at.checked_add(m.len)?;
        mattes.push(kind, Image { width: m.w, height: m.h, data: t.get(at..end)?.to_vec() });
        at = end;
    }
    Some((facts, mattes))
}

/// Encode a source image and its decoder facts (the camera tone curve and the [`SourceInfo`] the
/// render interprets settings against, if given) as a smart preview.
///
/// The pixels are the plain decode's whatever the photo's profile is: a source decoded for a measured look has its
/// starting colour completed first, so the preview serves every profile and every copy of the photo.
pub fn encode(img: &Rgb32f, info: Option<&SourceInfo>) -> Result<Vec<u8>, String> {
    encode_with_lens_key(img, info, crate::lens_profiles::cache_key())
}

/// Encode pixels with the database identity captured by their producer, rather than a later
/// database that may have replaced it while the image was decoded or encoded.
pub(crate) fn encode_with_lens_key(img: &Rgb32f, info: Option<&SourceInfo>, lens_key: u64) -> Result<Vec<u8>, String> {
    // Refuse an unrepresentable tail rather than writing a proxy that loses all of its source facts.
    if info.and_then(|i| i.mattes.as_deref()).is_some_and(|mattes| mattes.iter().take(MAX_STORED_MATTES + 1).count() > MAX_STORED_MATTES) {
        return Err(format!("smart preview can store at most {MAX_STORED_MATTES} semantic mattes"));
    }
    let camera = info.and_then(|i| i.camera_rgb.as_deref());
    let mut plain = None;
    if let Some(c) = camera.filter(|c| c.deferred) {
        c.apply_starting_colour(plain.insert(img.clone()));
    }
    let img = plain.as_ref().unwrap_or(img);
    // scale so all but the brightest 0.05 % fit into 0..1
    let mut lum: Vec<f32> = img.data.iter().map(|c| c[0].max(c[1]).max(c[2])).filter(|v| v.is_finite()).collect();
    let scale = if lum.is_empty() {
        1.0
    } else {
        let k = ((lum.len() as f64) * 0.9995) as usize;
        let k = k.min(lum.len() - 1);
        let (_, v, _) = lum.select_nth_unstable_by(k, f32::total_cmp);
        v.max(1.0)
    };
    let data: Vec<[u8; 4]> = img
        .data
        .iter()
        .map(|c| {
            let e = |v: f32| (linear_to_srgb((v / scale).clamp(0.0, 1.0)) * 255.0).round() as u8;
            [e(c[0]), e(c[1]), e(c[2]), 255]
        })
        .collect();
    let rgba = Rgba8 { width: img.width, height: img.height, data };
    let jpg = lightcraft_codecs::encode_jpeg(
        &lightcraft_codecs::EncodeImage::rgba8(&rgba),
        JPEG_QUALITY,
        lightcraft_codecs::ChromaSubsampling::S444,
        &Default::default(),
    )
    .map_err(|e| e.to_string())?;
    let mut out = MAGIC.to_vec();
    let mut head = serde_json::json!({
        "w": img.width,
        "h": img.height,
        "scale": scale,
        LOOK_FIELD: crate::camera_preview::LOOK_VERSION,
        LENS_FIELD: lens_key,
        ENC_FIELD: ENCODE_VERSION,
        SOURCE_FIELD: SOURCE_VERSION,
    });
    // The tail: the decoder facts (and the file's semantic mattes) after the JPEG, so the header
    // stays small. `tail` records its byte count from the end of the file, so a header rewritten
    // in place (an edited look version) keeps pointing at it.
    let mut tail: Vec<u8> = Vec::new();
    if let Some(i) = info {
        if let Some(t) = &i.camera_tone {
            head["tone"] = serde_json::to_value(t).map_err(|e| e.to_string())?;
        }
        let matte_list: Vec<StoredMatte> = i
            .mattes
            .as_deref()
            .map(|m| m.iter().map(|(kind, a)| StoredMatte { kind: kind.code(), w: a.width, h: a.height, len: a.data.len() }).collect())
            .unwrap_or_default();
        let mut lens = i.lens;
        let lens_attenuation =
            lens.as_mut().and_then(|l| l.vignette.take_if(|v| matches!(v.k, lightcraft_develop::VignettePolynomial::Attenuation { .. })));
        let facts = SmartFacts {
            raw: i.raw,
            as_shot_temp: i.as_shot_temp,
            as_shot_tint: i.as_shot_tint,
            relative_wb: i.relative_wb,
            legacy_relative_wb: i.legacy_relative_wb,
            lens,
            lens_attenuation,
            camera_color: i.camera_color.as_deref().cloned(),
            local_tone: i.local_tone.as_deref().cloned(),
            camera_rgb: camera.map(|c| lightcraft_pipeline::looks::CameraRgb { deferred: false, ..c.clone() }),
            default_tone: i.default_tone,
            proraw: i.proraw.as_deref().cloned(),
            mattes: matte_list,
            camera_tone_rgb: i.camera_tone_rgb,
        };
        let facts = serde_json::to_vec(&facts).map_err(|e| e.to_string())?;
        if facts.len() > FACTS_MAX {
            return Err("smart preview facts too large".into());
        }
        let n = u32::try_from(facts.len()).map_err(|_| "smart preview facts too large")?;
        tail.extend_from_slice(&n.to_le_bytes());
        tail.extend_from_slice(&facts);
        if let Some(m) = i.mattes.as_deref() {
            for (_, a) in m.iter() {
                if tail.len().checked_add(a.data.len()).is_none_or(|n| n > FILE_MAX) {
                    return Err("smart preview exceeds the file-size budget".into());
                }
                tail.extend_from_slice(&a.data);
            }
        }
        head["tail"] = serde_json::json!(tail.len());
    }
    let head = head.to_string();
    let total = out
        .len()
        .checked_add(head.len())
        .and_then(|n| n.checked_add(1))
        .and_then(|n| n.checked_add(jpg.len()))
        .and_then(|n| n.checked_add(tail.len()));
    if total.is_none_or(|n| n > FILE_MAX) {
        return Err("smart preview exceeds the file-size budget".into());
    }
    out.extend_from_slice(head.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&jpg);
    out.extend_from_slice(&tail);
    Ok(out)
}

/// Decode a smart preview back into a source image, its stored camera tone curve and the stored
/// decoder facts. Older proxies without a tail remain supported; a declared malformed tail fails.
pub fn decode(bytes: &[u8]) -> Result<(Rgb32f, Option<CameraTone>, Option<SourceInfo>), String> {
    decode_proxy(bytes, Compatibility::Rendered)
}

fn decode_proxy(bytes: &[u8], compatibility: Compatibility) -> Result<(Rgb32f, Option<CameraTone>, Option<SourceInfo>), String> {
    if bytes.len() > FILE_MAX {
        return Err("smart preview exceeds the file-size budget".into());
    }
    let rest = bytes.strip_prefix(MAGIC).ok_or("not a smart preview")?;
    let nl = rest.iter().take(HEADER_MAX as usize - MAGIC.len()).position(|b| *b == b'\n').ok_or("bad smart preview")?;
    let head: serde_json::Value = serde_json::from_slice(&rest[..nl]).map_err(|e| e.to_string())?;
    let scale = head["scale"].as_f64().unwrap_or(1.0) as f32;
    let tone = head.get("tone").and_then(|t| serde_json::from_value::<CameraTone>(t.clone()).ok());
    let tail = match head.get("tail") {
        None => 0,
        Some(t) => usize::try_from(t.as_u64().ok_or("bad smart preview tail")?).map_err(|_| "bad smart preview tail")?,
    };
    let start = MAGIC.len() + nl + 1;
    let end = bytes.len().saturating_sub(tail);
    if end <= start {
        return Err("bad smart preview".into());
    }
    let facts = if tail == 0 { None } else { Some(stored_facts(&head, bytes).ok_or("bad smart preview facts")?) };
    if !compatibility.accepts(&head, facts.as_ref().map(|(facts, _)| facts.raw)) {
        return Err("smart preview has no compatible source facts".into());
    }
    let opts = lightcraft_codecs::DecodeOptions { max_pixels: MAX_PROXY_PIXELS, ..Default::default() };
    let d = lightcraft_codecs::decode(bytes.get(start..end).ok_or("bad smart preview")?, opts).map_err(|e| e.to_string())?;
    // the decoder undoes the sRGB encoding; the values are the source's own primaries
    let mut img = d.image;
    img.data.iter_mut().for_each(|c| *c = c.map(|v| v * scale));
    let info = facts.map(|(f, mattes)| SourceInfo {
        raw: f.raw,
        as_shot_temp: f.as_shot_temp,
        as_shot_tint: f.as_shot_tint,
        relative_wb: f.relative_wb,
        legacy_relative_wb: f.legacy_relative_wb,
        lens: f.lens,
        camera_color: f.camera_color.map(Arc::new),
        camera_tone: tone,
        // (missing from a preview made before its camera had looks: a measured look can't render from it,
        // `camera_looks::missing`)
        camera_rgb: f.camera_rgb.filter(|c| !c.deferred && c.is_usable()).map(Arc::new),
        camera_tone_rgb: f.camera_tone_rgb,
        default_tone: f.default_tone,
        mattes: (!mattes.is_empty()).then(|| Arc::new(mattes)),
        local_tone: f.local_tone.map(Arc::new),
        proraw: f.proraw.map(Arc::new),
        native_long: None,
        native_size: None,
        profiles: Default::default(),
        // (a smart preview keeps no transparency: an offline original exports onto white)
        alpha: None,
    });
    Ok((img, tone, info))
}

/// Where a library keeps its smart previews.
pub fn dir(library: &Path) -> PathBuf {
    library.join("Smart Previews")
}

/// Check that smart previews can be written to `dir`: it must be (or, when its parent exists,
/// become) a directory that accepts a new file. Never creates missing parents, so an unplugged
/// drive's mount point is not silently recreated on the system drive.
pub fn check_writable(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        let parent_ok = dir.parent().is_some_and(|p| p.is_dir());
        if !parent_ok {
            return Err(format!("{} is not available — reconnect the drive or choose another folder", dir.display()));
        }
        std::fs::create_dir(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    }
    // The probe is a new entry of ours, created exclusively (never through a link planted under
    // its name). A name already taken is someone's file, or a probe a crash left: it is never
    // opened or removed, the next name is tried. Only the probe created here is removed.
    let mut last = None;
    for n in 0..PROBE_NAMES {
        let probe = match n {
            0 => dir.join(format!(".lightcraft-write-test-{}", std::process::id())),
            n => dir.join(format!(".lightcraft-write-test-{}-{n}", std::process::id())),
        };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(mut f) => {
                let wrote = std::io::Write::write_all(&mut f, b"x");
                drop(f);
                let _ = std::fs::remove_file(&probe);
                return wrote.map_err(|e| format!("{} is not writable (is the drive full or read-only?): {e}", dir.display()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(format!("{} is not writable (is the drive full or read-only?): {e}", dir.display())),
        }
    }
    let e = last.map_or_else(String::new, |e| e.to_string());
    Err(format!("{} is not writable: every probe name is taken ({e})", dir.display()))
}

/// How many probe names [`check_writable`] tries before it gives up.
const PROBE_NAMES: u32 = 16;

/// Suffix of a preview renamed aside by [`migrate`] while it proves that the destination is a second
/// copy. [`stats`] counts such a file with the folder's previews (so a change of folder asks what to
/// do with it); [`migrate`] renames it back, or moves or deletes it with the others. Only a change of
/// folder looks for such files: in the folder still in use after a crash, the preview is missing under
/// its name (and is rebuilt like any missing one) until the folder is changed.
const ASIDE: &str = ".aside";

/// `name` without every [`ASIDE`] at its end, and whether there was one. A preview set aside while it
/// was itself set aside ([`migrate`] moving or deleting one that could not go back) has it twice.
fn without_aside(name: &str) -> (&str, bool) {
    let base = name.trim_end_matches(ASIDE);
    (base, base.len() != name.len())
}

/// The smart preview files in both layouts, and those left renamed aside (by a crash inside
/// [`migrate`]). Do not follow symlinked directories or traverse unrelated folders inside a
/// user-selected smart preview directory.
fn scan(dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return (Vec::new(), Vec::new()) };
    let (mut found, mut aside) = (Vec::new(), Vec::new());
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        // legacy layout: only the name a flat preview is looked up by, plus ASIDE when set aside
        if kind.is_file()
            && let Some(set_aside) = preview_name(&e.file_name())
        {
            if set_aside { &mut aside } else { &mut found }.push(e.path());
        } else if kind.is_dir() {
            let shard_name = e.file_name();
            let Some(shard) = shard_name.to_str() else { continue };
            if shard.len() != 2 || !shard.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
                continue;
            }
            let Ok(children) = std::fs::read_dir(e.path()) else { continue };
            for child in children.flatten() {
                let name = child.file_name();
                let Some(name) = name.to_str() else { continue };
                // a preview set aside has the name of a preview here, plus ASIDE
                let (name, set_aside) = without_aside(name);
                let Some(stem) = name.strip_suffix(".lcsp") else { continue };
                if preview_stem(stem) && stem.starts_with(shard) && child.file_type().is_ok_and(|kind| kind.is_file()) {
                    if set_aside { &mut aside } else { &mut found }.push(child.path());
                }
            }
        }
    }
    (found, aside)
}

/// Whether `stem` is the name of a smart preview without its extension: 32 lowercase hex digits.
fn preview_stem(stem: &str) -> bool {
    stem.len() == 32 && stem.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Whether `name` is the file name of a smart preview (`Some(false)`) or of one set aside
/// (`Some(true)`, the name plus [`ASIDE`]): `<32 lowercase hex digits>.lcsp`.
fn preview_name(name: &std::ffi::OsStr) -> Option<bool> {
    let (name, set_aside) = without_aside(name.to_str()?);
    name.strip_suffix(".lcsp").is_some_and(preview_stem).then_some(set_aside)
}

/// What a name in a smart previews folder holds, by the rule of [`held`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// Nothing.
    Free,
    /// A complete smart preview of ours.
    Complete,
    /// A smart preview of ours that is not complete (cut short, or the reservation of [`restore`]).
    Damaged,
}

/// The one rule for "this is ours", used by every step of [`migrate`] and its recovery that renames
/// over, writes over or deletes a name: a file there is ours only when it is a regular file of its
/// own (not a link, folder, FIFO or socket), has the name of a smart preview (or of one set aside,
/// [`preview_name`]) and its bytes begin as a smart preview's do: they start with [`MAGIC`] (which
/// the reader requires and every writer puts first), or they are all of the file and a part of
/// [`MAGIC`] (empty included), as a write cut short leaves it: builds that wrote previews in place,
/// a copy across drives by them, or the reservation of [`restore`] before its bytes are written.
/// Such a file holds nothing but our own bytes, so it is a damaged preview of ours. Anything else at
/// the name is not ours: an `AlreadyExists` error, so it is never replaced, moved or deleted and the
/// caller reports it. A file that can't be opened or read to the end is an error too (it may be a
/// complete preview). The check reads a few bytes, and the header and the JPEG end marker of a
/// preview.
fn held(path: &Path) -> std::io::Result<Held> {
    use std::io::{Read, Seek, SeekFrom};
    let status = match std::fs::symlink_metadata(path) {
        Ok(status) => status,
        Err(e) if missing(&e) => return Ok(Held::Free),
        Err(e) => return Err(e),
    };
    let not_ours = || {
        let msg = format!("{} is not a smart preview of LightCraft, so it is kept", path.display());
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, msg)
    };
    if !status.is_file() || path.file_name().and_then(preview_name).is_none() {
        return Err(not_ours());
    }
    let mut file = crate::read_file::open_regular(path)?;
    let mut head = Vec::with_capacity(MAGIC.len());
    (&mut file).take(MAGIC.len() as u64).read_to_end(&mut head)?;
    if head != MAGIC {
        // shorter than MAGIC only at the end of the file: a write of ours cut short there
        return if MAGIC.starts_with(&head) { Ok(Held::Damaged) } else { Err(not_ours()) };
    }
    #[cfg(test)]
    if let Some(fault) = tests::READ_FAULT.with(std::cell::Cell::get) {
        fault(path)?;
    }
    file.seek(SeekFrom::Start(0))?;
    let len = file.metadata()?.len();
    match framed_header(&mut file, len) {
        Ok(Some(_)) => Ok(Held::Complete),
        // ours, but shorter than its header says or not framed: cut short, not unreadable
        Ok(None) => Ok(Held::Damaged),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(Held::Damaged),
        Err(e) => Err(e),
    }
}

/// The number of smart previews in `dir` and their total size in bytes, those a crash left set aside
/// included.
pub fn stats(dir: &Path) -> (usize, u64) {
    let (found, aside) = scan(dir);
    found.into_iter().chain(aside).fold((0usize, 0u64), |(count, bytes), path| {
        let size = std::fs::metadata(path).map_or(0, |m| m.len());
        (count.saturating_add(1), bytes.saturating_add(size))
    })
}

/// What to do with the smart previews in the old folder when the location changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existing {
    /// Move them to the new folder (copy and delete across drives).
    Move,
    /// Leave them where they are (they stop being used; build again in the new folder).
    Leave,
    /// Delete them.
    Discard,
}

impl Existing {
    pub fn parse(s: &str) -> Option<Existing> {
        match s {
            "move" => Some(Existing::Move),
            "leave" => Some(Existing::Leave),
            "discard" => Some(Existing::Discard),
            _ => None,
        }
    }
}

/// Apply `what` to the smart previews in `from` for the new folder `to` → (moved or removed, failed).
/// A preview is removed only once a second copy is proved (see [`remove_if_second_copy`]): `to` may reach
/// `from` under a name no identity test recognises (a share under another host name, a second
/// mount), and then the file found at the destination is the preview itself (issue #6896).
pub fn migrate(from: &Path, to: &Path, what: Existing) -> (usize, Vec<String>) {
    migrate_tracked(from, to, what, &[], &|_, _| true)
}

/// [`migrate`] on a worker: `go(done, total)` is called before each preview and stops it when it returns false; the
/// previews not reached stay in `from`. The previews named in `keep` (newer than their copy, which could not be
/// brought up to date: [`refresh_changed`]) stay in `from` too.
pub(crate) fn migrate_tracked(from: &Path, to: &Path, what: Existing, keep: &[PathBuf], go: &dyn Fn(usize, usize) -> bool) -> (usize, Vec<String>) {
    let (mut done, mut failed) = (0, Vec::new());
    let (mut previews, aside) = scan(from);
    // previews set aside that can't go back: handled first, as one is in the way of its name's proof
    let mut stuck = Vec::new();
    // previews a crash left renamed aside go back under their name
    for a in aside {
        let Some(name) = a.file_name().and_then(|n| n.to_str()).map(|n| a.with_file_name(without_aside(n).0)) else {
            continue;
        };
        // a file that isn't ours stays, whatever its name, and is reported ([`held`])
        let back = match held(&a) {
            Ok(Held::Free) => continue, // gone meanwhile (another session recovered it)
            Ok(kind) => recover(&a, &name, kind == Held::Complete),
            Err(err) => Err(err),
        };
        match back {
            Ok(()) if !previews.contains(&name) => previews.push(name),
            Ok(()) => {}
            // With Leave it stays aside in the folder no longer used, and nothing tries again (it was
            // counted, so Leave was chosen for it); Move and Delete take it as one more preview here.
            Err(err) if what == Existing::Leave => failed.push(format!("{}: {err}", a.display())),
            Err(_) => stuck.push(a),
        }
    }
    if what == Existing::Leave {
        return (done, failed);
    }
    let total = stuck.len() + previews.len();
    for (at, src) in stuck.into_iter().chain(previews).enumerate() {
        if !go(at, total) {
            break;
        }
        // a preview set aside goes to the destination under its own name
        let Some((name, shard)) = src.file_name().and_then(|n| n.to_str()).and_then(|n| Some((without_aside(n).0, n.get(..2)?))) else { continue };
        let dst = to.join(shard).join(name);
        // where `to` would show this very file if it were `from` by another name
        let mirror = src.strip_prefix(from).map_or_else(|_| dst.clone(), |rel| to.join(rel));
        // a file that isn't ours is never moved or deleted: it stays and is reported ([`held`])
        if let Err(err) = held(&src) {
            failed.push(format!("{}: {err}", src.display()));
            continue;
        }
        if keep.contains(&src) {
            continue;
        }
        let r = match what {
            Existing::Discard => remove_if_second_copy(&src, &[&mirror, &dst]),
            _ => {
                let parent = dst.parent().unwrap_or(to);
                // Create only the shard, never missing parent directories on an unplugged drive.
                let prepare = if parent.is_dir() { Ok(()) } else { std::fs::create_dir(parent) };
                // whatever is at `dst` and not ours is an error from [`held`]: kept and reported
                prepare.and_then(|()| held(&dst)).and_then(|there| match there {
                    // named by content: a complete second copy already there is the same preview
                    Held::Complete => remove_if_second_copy(&src, &[&dst]),
                    // nothing there, or a damaged preview of ours read to the end: replaced
                    // across drives: copied atomically (never a partial proxy at the new place)
                    // a rename onto the same file (reached through a link) succeeds and leaves `src`
                    Held::Free | Held::Damaged => match std::fs::rename(&src, &dst) {
                        Ok(()) => occupied(std::fs::symlink_metadata(&src)).map(|left| !left),
                        Err(_) => std::fs::read(&src)
                            .and_then(|b| lightcraft_catalog::safe_file::write_atomic(&dst, &b))
                            .and_then(|()| remove_if_second_copy(&src, &[&dst])),
                    },
                })
            }
        };
        match r {
            Ok(true) => done += 1,
            Ok(false) => {} // the destination is this preview: it stays in use, not counted
            Err(err) => failed.push(format!("{}: {err}", src.display())),
        }
    }
    (done, failed)
}

/// Size, modification time and (on Unix) file identity: whether a file was replaced since it was looked at.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    file: (u64, u64),
}

#[cfg(not(target_arch = "wasm32"))]
fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some(Stamp {
        len: m.len(),
        modified: m.modified().ok(),
        #[cfg(unix)]
        file: {
            use std::os::unix::fs::MetadataExt;
            (m.dev(), m.ino())
        },
    })
}

/// A preview's second copy in the new folder, as [`place_copies`] found or made it, with both files as they were then.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(crate) struct Placed {
    src: PathBuf,
    dst: PathBuf,
    src_stamp: Option<Stamp>,
    dst_stamp: Option<Stamp>,
    /// [`place_copies`] made it (else a complete preview was there already, which a stop leaves).
    made: bool,
}

/// What [`place_copies`] did: the second copies (made, or there already), and the previews that have none in `to`
/// (why not).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
pub(crate) struct Placement {
    pub(crate) copies: Vec<Placed>,
    pub(crate) unplaced: Vec<String>,
}

/// Before a move to `to` on a worker: put a second copy of each complete smart preview in `from` at its name in `to`
/// (a hard link on the same volume, else a copy written atomically) and leave `from` as it is, so photos keep reading
/// their previews there until the folder setting changes; [`migrate`] then removes the first copies. A complete
/// preview already at the name (`from` itself under another name included) is that preview. A damaged one of ours is
/// replaced. A complete preview that gets no copy (a write that fails on a full or unplugged drive, a file at its name
/// that isn't ours) is listed in `unplaced`, and so is a file in `from` that can't be read to tell (it may be a
/// complete preview): the folder must not change while there is one. Damaged previews in `from`, files there that
/// aren't ours and previews a crash set aside are left for [`migrate`], which moves or reports them. `go(done, total)` is called before each preview and stops it when it returns false.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn place_copies(from: &Path, to: &Path, go: &dyn Fn(usize, usize) -> bool) -> Placement {
    let (previews, _) = scan(from);
    let total = previews.len();
    let mut out = Placement::default();
    for (at, src) in previews.iter().enumerate() {
        if !go(at, total) {
            break;
        }
        let Some((name, shard)) = src.file_name().and_then(|n| n.to_str()).and_then(|n| Some((n, n.get(..2)?))) else { continue };
        match held(src) {
            Ok(Held::Complete) => {}
            // never usable, or not ours ([`held`]): [`migrate`] moves or reports it
            Ok(Held::Damaged | Held::Free) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                out.unplaced.push(format!("{}: {e}", src.display()));
                continue;
            }
        }
        let dst = to.join(shard).join(name);
        let src_stamp = stamp(src);
        match place_one(src, &dst, to) {
            Ok(made) => out.copies.push(Placed { src: src.clone(), dst_stamp: stamp(&dst), dst, src_stamp, made }),
            Err(e) => out.unplaced.push(format!("{}: {e}", src.display())),
        }
    }
    out
}

/// A second copy of `src` at `dst` → whether one was made (false: a complete preview is there already).
#[cfg(not(target_arch = "wasm32"))]
fn place_one(src: &Path, dst: &Path, to: &Path) -> std::io::Result<bool> {
    let parent = dst.parent().unwrap_or(to);
    // only the shard, as in [`migrate`]
    if !parent.is_dir() {
        std::fs::create_dir(parent)?;
    }
    match held(dst)? {
        Held::Complete => return Ok(false),
        Held::Free => match std::fs::hard_link(src, dst) {
            Ok(()) => return Ok(true),
            // something took the name meanwhile: it stays
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {}
        },
        Held::Damaged => {}
    }
    let bytes = std::fs::read(src)?;
    // (checked again right before the write: whatever is there now and isn't ours stays)
    if held(dst)? == Held::Complete {
        return Ok(false);
    }
    lightcraft_catalog::safe_file::write_atomic(dst, &bytes).map(|()| true)
}

/// After the setting changed, before [`migrate`] removes the first copies: a preview in the old folder replaced while
/// its copy was being made (a repair, a conversion's proxy) is the newer one, so it replaces its copy, unless the copy
/// changed too (then that one is newer still) → the previews whose copy could not be brought up to date, with why:
/// they stay in the old folder ([`migrate_tracked`]'s `keep`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn refresh_changed(copies: &[Placed]) -> Vec<(PathBuf, String)> {
    let mut stale = Vec::new();
    for c in copies {
        if stamp(&c.src) == c.src_stamp || stamp(&c.dst) != c.dst_stamp || !matches!(held(&c.src), Ok(Held::Complete)) {
            continue;
        }
        if let Err(e) = std::fs::read(&c.src).and_then(|b| lightcraft_catalog::safe_file::write_atomic(&c.dst, &b)) {
            stale.push((c.src.clone(), format!("{}: newer than its copy, which could not be updated, so it is kept: {e}", c.src.display())));
        }
    }
    stale
}

/// Take away the copies [`place_copies`] made for a move that was called off, and the shards left empty. A copy
/// replaced since (another session using that folder wrote it again), or one that can't be checked, stays.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn remove_copies(copies: &[Placed]) {
    let made: Vec<&Placed> = copies.iter().filter(|c| c.made).collect();
    for c in &made {
        let now = stamp(&c.dst);
        if now.is_none() || now != c.dst_stamp {
            continue;
        }
        if let Err(e) = std::fs::remove_file(&c.dst)
            && !missing(&e)
        {
            log::warn!("smart previews: {}: {e}", c.dst.display());
        }
    }
    let shards: std::collections::BTreeSet<&Path> = made.iter().filter_map(|c| c.dst.parent()).collect();
    for shard in shards {
        // (only an empty one goes)
        let _ = std::fs::remove_dir(shard);
    }
}

/// Put the preview set aside at `aside` back under `name`, never over a file that has that name
/// (another session may have published the same preview meanwhile): `AlreadyExists` then, and the
/// preview stays aside. Without hard links the name is first claimed by a reservation that is ours
/// by the rule of [`held`] ([`MAGIC`] alone, a preview not complete), so a crash before the rename
/// leaves a file recovery may replace.
fn restore(aside: &Path, name: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(hook) = tests::BEFORE_RESTORE.with(std::cell::Cell::get) {
        hook(name);
    }
    lightcraft_catalog::safe_file::publish_new_reserved(aside, name, MAGIC)?;
    // after a hard link the aside name is a second name of the restored preview
    match std::fs::remove_file(aside) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Recovery of the preview of ours a crash left set aside at `aside` (complete when
/// `aside_complete`): afterwards `name` holds it, or the error says why not and it stays aside. A
/// free name gets it back ([`restore`]). A name already taken is never replaced by a complete
/// preview: when it is the preview itself (a crash between the hard link and the removal in
/// [`restore`]) or a complete preview (the same content, published again meanwhile), the aside name
/// is a spare and goes. A preview of ours under the name that is not complete (the reservation a
/// crash leaves in [`restore`] on a volume without hard links, or a damaged preview) is replaced by
/// the aside preview only when that one is complete. Anything at the name that isn't ours ([`held`])
/// or can't be read is never replaced: the error is reported and both files stay. The name is
/// checked last, right before the rename, so a file another session puts there while the aside one
/// is checked is kept (no lock spans processes: only the moment between that check and the rename
/// is left).
fn recover(aside: &Path, name: &Path, aside_complete: bool) -> std::io::Result<()> {
    match restore(aside, name) {
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        done => return done,
    }
    let spare = || match std::fs::remove_file(aside) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    if lightcraft_catalog::safe_file::same_file_identity(aside, name) == Some(true) {
        return spare();
    }
    #[cfg(test)]
    if let Some(hook) = tests::BEFORE_NAME_CHECK.with(std::cell::Cell::get) {
        hook(name);
    }
    match held(name)? {
        Held::Complete => spare(),
        Held::Damaged if aside_complete => std::fs::rename(aside, name),
        Held::Damaged => {
            let msg = format!("{} holds a preview that is not complete, and so does the one set aside", name.display());
            Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, msg))
        }
        // the name went meanwhile: put back, never over a file that takes it first
        Held::Free => restore(aside, name),
    }
}

/// Remove `src` unless a file at one of `others` is `src` itself under another name → whether it
/// was removed. Proved without any identity test, which can't recognise every second name of a
/// folder: `src` is renamed aside inside its own folder, and a path whose file then can't be opened
/// was `src`, which is put back and kept. Only a missing file proves that: any other open error puts
/// `src` back and is reported. Putting back never replaces a newer file of that name ([`restore`]). A path with no file needs no proof, so a plain delete costs no
/// extra step. A path that can't be checked, a rename that fails, or an earlier preview set aside under
/// the same name keeps `src` and is reported. `src` is a smart preview of ours ([`held`], checked by
/// [`migrate`]), so recovery finds it if a crash leaves it renamed aside. A put-back that fails is
/// reported with the error before it and names where the preview is. A crash between the rename aside
/// and the put-back leaves the preview at its aside name until the folder is changed ([`ASIDE`]).
fn remove_if_second_copy(src: &Path, others: &[&Path]) -> std::io::Result<bool> {
    let mut present = Vec::new();
    for o in others {
        if occupied(std::fs::metadata(o))? {
            present.push(*o);
        }
    }
    if present.is_empty() {
        return std::fs::remove_file(src).map(|()| true);
    }
    let mut aside = src.as_os_str().to_owned();
    aside.push(ASIDE);
    let aside = PathBuf::from(aside);
    if occupied(std::fs::symlink_metadata(&aside))? {
        let msg = format!("{} (a preview set aside earlier) is in the way", aside.display());
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, msg));
    }
    std::fs::rename(src, &aside)?;
    // an open asks the server, where a cached file status could still show the old name; it never
    // waits on a FIFO, and anything but a regular file is an error, not taken for a missing file
    let mut unreadable = None;
    for o in &present {
        match crate::read_file::open_regular(o) {
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                // a name before this one that couldn't be opened is still said
                return put_back(&aside, src, unreadable).map(|()| false);
            }
            Err(e) => {
                unreadable.get_or_insert(e);
            }
        }
    }
    if let Some(e) = unreadable {
        return put_back(&aside, src, Some(e)).map(|()| false);
    }
    match std::fs::remove_file(&aside) {
        Ok(()) => Ok(true),
        Err(e) => put_back(&aside, src, Some(e)).map(|()| false),
    }
}

/// [`restore`] the preview set aside at `aside` to `src` after `earlier` (the error that stopped the
/// proof, if any) → `earlier`. A put-back that fails is reported together with `earlier`, naming
/// `aside`: the preview is kept there.
fn put_back(aside: &Path, src: &Path, earlier: Option<std::io::Error>) -> std::io::Result<()> {
    match (restore(aside, src), earlier) {
        (Ok(()), None) => Ok(()),
        (Ok(()), Some(e)) => Err(e),
        (Err(r), earlier) => {
            let before = earlier.map_or_else(String::new, |e| format!("{e}; "));
            let msg = format!("{before}the preview is kept at {} and could not be put back: {r}", aside.display());
            Err(std::io::Error::new(r.kind(), msg))
        }
    }
}

/// Whether the status of a path shows something there: only a missing file (or folder on its way)
/// is "nothing there"; any other error stays an error.
fn occupied(status: std::io::Result<std::fs::Metadata>) -> std::io::Result<bool> {
    match status {
        Ok(_) => Ok(true),
        Err(e) if missing(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether an error says the path has nothing there (a missing file, or a folder on its way).
fn missing(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
}

/// A cheap check that the smart preview at `path` is complete: our header, then a JPEG from its
/// start marker to its end marker. A file cut short by a crash, a full drive or an unplugged one
/// fails it (and is then rebuilt by Build Smart Previews, not counted as there).
pub fn is_valid(path: &Path) -> bool {
    complete_header(path).is_some()
}

/// Read the header and JPEG markers through the same handle as the decoder facts.
fn framed_header(file: &mut std::fs::File, len: u64) -> std::io::Result<Option<(serde_json::Value, u64)>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut head = Vec::with_capacity(1024);
    (&mut *file).take(HEADER_MAX).read_to_end(&mut head)?;
    let Some(rest) = head.strip_prefix(MAGIC) else { return Ok(None) };
    let Some(nl) = rest.iter().position(|b| *b == b'\n') else { return Ok(None) };
    let Ok(header) = serde_json::from_slice::<serde_json::Value>(&rest[..nl]) else { return Ok(None) };
    if !["w", "h"].iter().all(|axis| header[*axis].as_u64().is_some_and(|n| n > 0)) || rest.get(nl + 1..nl + 3) != Some(&[0xFF, 0xD8][..]) {
        return Ok(None);
    }
    let tail = match header.get("tail") {
        None => 0,
        Some(value) => match value.as_u64() {
            Some(tail) => tail,
            None => return Ok(None),
        },
    };
    let Some(jpeg_end) = len.checked_sub(tail) else { return Ok(None) };
    if jpeg_end < (MAGIC.len() + nl + 5) as u64 {
        return Ok(None);
    }
    let mut end = [0; 2];
    file.seek(SeekFrom::Start(jpeg_end - 2))?;
    file.read_exact(&mut end)?;
    Ok((end == [0xFF, 0xD9]).then_some((header, tail)))
}

/// The version a header records in `field`: a missing, negative, fractional or otherwise malformed value counts as 0
/// (older than any real version).
fn header_version(head: &serde_json::Value, field: &str) -> u64 {
    head.get(field).and_then(serde_json::Value::as_u64).unwrap_or(0)
}

fn header_look_version(head: &serde_json::Value) -> u64 {
    header_version(head, LOOK_FIELD)
}

fn header_encode_version(head: &serde_json::Value) -> u64 {
    header_version(head, ENC_FIELD)
}

/// The header of the structurally complete proxy at `path` ([`is_valid`]), or `None`.
fn complete_header(path: &Path) -> Option<serde_json::Value> {
    let mut file = crate::read_file::open_regular(path).ok()?;
    let len = file.metadata().ok()?.len();
    framed_header(&mut file, len).ok().flatten().map(|(header, _)| header)
}

/// Whether the complete proxy at `path` is out of date for a photo and must be rebuilt: written by
/// an older encoding of its own pixels ([`ENCODE_VERSION`], i.e. a lower JPEG quality) — this
/// reaches every proxy, except that the latest bump only reaches a photo whose camera has measured looks
/// (`measured`, [`crate::camera_looks::for_photo`]; see [`ENCODE_VERSION_MEASURED`]) — or, when the photo takes the per-file camera look (`look`,
/// [`lightcraft_catalog::Photo::fitted_look`]), by an older camera-look fit than this build's (so
/// its stored curve, and the colour baked into its pixels, are out of date; the fit only reaches
/// those raws, so a JPEG's or DNG's proxy is never stale for it), or a different loaded lens
/// database used to align that fit. A proxy from a newer build is
/// left alone (rebuilding it here would only undo that build's work), as is one that can't be
/// read: those are [`is_valid`]'s business.
pub fn is_stale_for(path: &Path, look: bool, measured: bool) -> bool {
    complete_header(path).is_some_and(|head| header_is_stale(&head, look, measured, crate::lens_profiles::cache_key()))
}

/// Compare only identities from the same fit/encoding generation. Newer proxies remain usable,
/// including offline: staleness is a rebuild hint, never a decoding requirement.
fn header_is_stale(head: &serde_json::Value, look: bool, measured: bool, lens_key: u64) -> bool {
    let enc = header_encode_version(head);
    let fit = header_look_version(head);
    let current_fit = u64::from(crate::camera_preview::LOOK_VERSION);
    enc < required_encode_version(measured)
        || (look
            && (fit < current_fit
                || (fit == current_fit && enc <= ENCODE_VERSION && head.get(LENS_FIELD).and_then(serde_json::Value::as_u64) != Some(lens_key))))
}

/// [`is_stale_for`] for a photo that takes the per-file camera look and whose camera has measured looks: every
/// condition applies.
pub fn is_stale(path: &Path) -> bool {
    is_stale_for(path, true, true)
}

/// The `(LOOK_VERSION, SOURCE_VERSION)` the complete proxy at `path` was written by (a missing or malformed one: 0), or
/// `None` when it is incomplete or unreadable ([`is_valid`]). Read together, so a refresh can tell a proxy that is old in
/// one but from a newer build in the other (which it must leave alone).
pub fn versions(path: &Path) -> Option<(u64, u64)> {
    complete_header(path).map(|h| (header_version(&h, LOOK_FIELD), header_version(&h, SOURCE_FIELD)))
}

/// Whether the complete proxy at `path` was written by a newer build: its camera-look fit or raw decode version, or its
/// encode version, is above this build's. Such a proxy is never rewritten here, for staleness: this build would put its
/// own older look, decode or encoding in it and take that version back.
pub fn from_newer_build(path: &Path) -> bool {
    complete_header(path).is_some_and(|h| {
        header_version(&h, LOOK_FIELD) > u64::from(crate::camera_preview::LOOK_VERSION)
            || header_version(&h, SOURCE_FIELD) > u64::from(SOURCE_VERSION)
            || header_version(&h, ENC_FIELD) > ENCODE_VERSION
    })
}

/// Whether the complete proxy at `path` holds a source decoded by an older raw decode than this build's
/// ([`SOURCE_VERSION`]); only a raw's proxy is out of date for it, which the caller knows. As [`is_stale`]: a proxy
/// from a newer build, or one that is incomplete, is not.
pub fn source_stale(path: &Path) -> bool {
    complete_header(path).is_some_and(|h| header_version(&h, SOURCE_FIELD) < u64::from(SOURCE_VERSION))
}

/// The marker file in a smart previews folder: the camera-look fit version and encode version its
/// proxies were last checked at, plus the loaded lens database identity ([`look_checked`]).
const LOOK_MARKER: &str = "look-version";

/// A proxy was written with another LensDB after the recorded folder scan.
const LOOK_PENDING: &str = "look-scan-pending";

/// The marker file in a smart previews folder: the [`SOURCE_VERSION`] its raws' proxies were last checked at.
const SOURCE_MARKER: &str = "source-version";
/// Folder scan only. New ORF names require another pass even when each
/// individual proxy still carries the latest source encoding.
///
/// 2: rescan facts-less content-only proxies so online originals get a proxy with decoder facts.
const PROXY_LAYOUT: u64 = 2;

/// The versions the marker `name` in `dir` records, in order: none when it is missing or unreadable, and the list
/// stops at the first word that is not a number.
fn marker(dir: &Path, name: &str) -> Vec<u64> {
    use std::io::Read;
    let Ok(f) = crate::read_file::open_regular(dir.join(name)) else { return Vec::new() };
    let mut text = String::new();
    if f.take(64).read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    text.split_whitespace().map_while(|w| w.parse::<u64>().ok()).collect()
}

/// Record `versions` in the marker `name` in `dir`, each kept at the one recorded there if that is newer (a newer
/// build checked the folder: no version in a marker goes back); versions after them that it records stay too.
fn mark(dir: &Path, name: &str, versions: &[u64], lens_key: Option<u64>) -> Result<(), String> {
    let old = marker(dir, name);
    // The lens key identifies the decoder that did the scan; it is not an ordered version.
    // Keep a newer build's identity with its versions, even when our scan advances one of them.
    let lens_key = lens_key.filter(|_| !old.iter().zip(versions).any(|(old, current)| old > current));
    let tail = old.iter().skip(versions.len() + usize::from(lens_key.is_some())).copied();
    let kept = versions.iter().enumerate().map(|(i, &v)| old.get(i).map_or(v, |&o| o.max(v))).chain(lens_key).chain(tail);
    let text = kept.map(|v| v.to_string()).collect::<Vec<_>>().join(" ");
    let path = dir.join(name);
    lightcraft_catalog::safe_file::write_atomic(&path, format!("{text}\n").as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether the smart previews folder `dir` has been checked for out-of-date proxies at this build's
/// camera-look fit version and encode version (or newer ones), and at the loaded lens database
/// identity. A proxy written with a different database after the scan also forces another scan.
pub fn look_checked(dir: &Path) -> bool {
    !dir.join(LOOK_PENDING).try_exists().unwrap_or(true) && marker_is_current(&marker(dir, LOOK_MARKER), crate::lens_profiles::cache_key())
}

fn marker_is_current(versions: &[u64], lens_key: u64) -> bool {
    let [look, enc, ..] = *versions else { return false };
    let current_fit = u64::from(crate::camera_preview::LOOK_VERSION);
    look >= current_fit && enc >= ENCODE_VERSION && versions.get(2) == Some(&lens_key)
}

/// Whether the smart previews folder `dir` has been checked for raws' proxies from an older raw decode at this
/// build's [`SOURCE_VERSION`] (or a newer one). A missing or unreadable marker counts as not.
pub fn source_checked(dir: &Path) -> bool {
    let versions = marker(dir, SOURCE_MARKER);
    let source = u64::from(SOURCE_VERSION);
    versions.first().is_some_and(|&v| v > source || (v == source && versions.get(1).is_some_and(|&layout| layout >= PROXY_LAYOUT)))
}

/// Record that the proxies in `dir` were checked at this build's camera-look fit version and encode
/// version (newer ones recorded stay).
pub fn mark_look_checked(dir: &Path) -> Result<(), String> {
    mark_look_checked_with_lens_key(dir, crate::lens_profiles::cache_key())
}

/// Stamp the identity captured before scanning, so a later database is never marked checked.
pub(crate) fn mark_look_checked_with_lens_key(dir: &Path, lens_key: u64) -> Result<(), String> {
    mark(dir, LOOK_MARKER, &[u64::from(crate::camera_preview::LOOK_VERSION), ENCODE_VERSION], Some(lens_key))?;
    if marker_is_current(&marker(dir, LOOK_MARKER), lens_key) {
        let pending = dir.join(LOOK_PENDING);
        match std::fs::remove_file(&pending) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", pending.display())),
        }
    }
    Ok(())
}

/// Invalidate an earlier LensDB scan before replacing a proxy, under the preview writer's lock.
/// Keep the recorded versions and identity for newer builds. Only a stable scan can clear the flag.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn invalidate_look_check_for_write(dir: &Path, lens_key: u64) -> Result<(), String> {
    let pending = dir.join(LOOK_PENDING);
    if !pending.exists() && marker(dir, LOOK_MARKER).get(2) != Some(&lens_key) {
        lightcraft_catalog::safe_file::write_atomic(&pending, b"").map_err(|e| format!("{}: {e}", pending.display()))?;
    }
    Ok(())
}

/// Record that the raws' proxies in `dir` were checked at this build's [`SOURCE_VERSION`] (a newer one recorded stays).
pub fn mark_source_checked(dir: &Path) -> Result<(), String> {
    if source_checked(dir) {
        return Ok(());
    }
    mark(dir, SOURCE_MARKER, &[u64::from(SOURCE_VERSION), PROXY_LAYOUT], None)
}

/// Load a size-bounded proxy. Bound the actual read too, since a file can grow after metadata.
pub fn load(path: &Path) -> Result<crate::media::DecodedSource, String> {
    load_proxy(path, Compatibility::Rendered)
}

fn load_proxy(path: &Path, compatibility: Compatibility) -> Result<crate::media::DecodedSource, String> {
    use std::io::Read;
    let file = crate::read_file::open_regular(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    if len > FILE_MAX as u64 {
        return Err("smart preview exceeds the file-size budget".into());
    }
    let mut b = Vec::new();
    let reserve = usize::try_from(len + 1).map_err(|_| "smart preview exceeds the file-size budget")?;
    b.try_reserve_exact(reserve).map_err(|e| format!("smart preview cannot be allocated: {e}"))?;
    file.take(len + 1).read_to_end(&mut b).map_err(|e| format!("{}: {e}", path.display()))?;
    if b.len() as u64 != len {
        return Err("smart preview changed while reading".into());
    }
    decode_proxy(&b, compatibility).map(|(image, camera_tone, info)| crate::media::DecodedSource {
        image: Arc::new(image),
        info,
        camera_tone,
        denoised: None,
        camera_profile: None,
        outliers: false,
        infrared: false,
        lens: None,
        from_proxy: true,
        reduced: false,
        profiles: 0,
    })
}

#[cfg(test)]
mod tests;
