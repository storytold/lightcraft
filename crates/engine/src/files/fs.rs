use super::load::{load_vec, load_vec_pair, load_vec_reduced};
use super::preview::{fit_box, fs_preview_loader, preview_orientation};
use super::probe::probe_bytes;
use super::{Arc, DenoiseSpec, FileLoader, FileProbe, Filter, PairLoader, ReducedLoader, fit};
use crate::media::RawDecode;

/// The file's first [`lightcraft_raw::PREVIEW_PREFIX`] bytes (or the whole file when it is shorter),
/// which is what every format [`lightcraft_raw::bounded_preview`] covers keeps its pointer in.
pub(super) fn read_prefix(file: &mut std::fs::File, path: &str, total: u64) -> Result<Vec<u8>, String> {
    let len = lightcraft_raw::PREVIEW_PREFIX.min(usize::try_from(total).unwrap_or(usize::MAX));
    read_prefix_at(file, path, len as u64)
}

/// The file's first `len` bytes, read from the start.
pub(super) fn read_prefix_at(file: &mut std::fs::File, path: &str, len: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let len = usize::try_from(len).map_err(|_| format!("{path}: file too large"))?;
    let mut prefix = vec![0u8; len];
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    file.read_exact(&mut prefix).map_err(|e| format!("{path}: {e}"))?;
    Ok(prefix)
}

/// The end of a Fuji RAF's preview block, from the two big-endian u32s every RAF header carries at
/// 84 (offset) and 88 (length) — the same fields `lightcraft_raw`'s RAF reader uses, read here
/// without the rest of the file so the prefix can be made big enough first.
pub(super) fn raf_preview_extent(prefix: &[u8]) -> Option<u64> {
    if !prefix.starts_with(b"FUJIFILMCCD-RAW") {
        return None;
    }
    let u32_at = |at: usize| prefix.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).map(u64::from);
    let (offset, len) = (u32_at(84)?, u32_at(88)?);
    (offset > 0 && len > 0).then(|| offset.checked_add(len)).flatten()
}

/// The display-ready preview of a raw whose embedded JPEG was already located: the counterpart of
/// [`embedded_preview_srgb`] for [`preview_window`], which does not re-read the container.
/// `adobe_rgb`: the container declares the preview Adobe RGB ([`PreviewRead::adobe_rgb`]), applied
/// as [`decode_raw_preview`] applies it. `None` when the bytes are not a decodable image.
pub(super) fn quick_image_srgb(header: &[u8], window: &[u8], adobe_rgb: bool, max_edge: usize) -> Option<lightcraft_raster::Rgba8> {
    // a plain sRGB camera JPEG (nearly all of them) straight to 8-bit (PERF-CULL-3: 45 MP preview
    // of an EOS R5 C fitted to 2560 px, 194 → ~110 ms); anything else takes the general decode
    let edge = u32::try_from(max_edge).unwrap_or(u32::MAX);
    if !adobe_rgb && let Ok(Some((image, orientation))) = lightcraft_codecs::decode_jpeg_srgb8_fit(window, edge, edge) {
        return Some(image.oriented(preview_orientation(header, orientation)));
    }
    let decoded = if adobe_rgb && window.starts_with(&[0xff, 0xd8]) {
        lightcraft_codecs::decode_jpeg_with_fallback(window, fit_box(max_edge), lightcraft_codecs::NamedSpace::AdobeRgb)
    } else {
        lightcraft_codecs::decode(window, fit_box(max_edge))
    };
    let mut d = decoded.ok()?;
    if d.image.width.max(d.image.height) > max_edge {
        d.image = fit(&d.image, max_edge, max_edge, Filter::Box);
        d.alpha = None;
    }
    // The JPEG's own EXIF orientation, else the raw's (from its header), as the whole-file path does
    Some(d.to_srgb8().oriented(preview_orientation(header, d.orientation)))
}

/// The filesystem-backed [`PairLoader`]: the file is read and decoded once, and developed as usual and from the photo's
/// denoised picture. It holds two pictures at once, so it counts for more at the memory gate than a plain load.
pub fn fs_pair_loader() -> PairLoader {
    Arc::new(|path: &str, max_edge: usize, spec: &DenoiseSpec, with: RawDecode<'_>| {
        let len = std::fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);
        let weight = gate_weight(len, with.dng, if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 4 } else { 10 });
        let gate = crate::memory::work_gate();
        let _permit = if crate::memory::is_background() { gate.acquire(weight) } else { gate.acquire_urgent(weight) };
        let (bytes, file) = read_source(path, with.dng)?;
        let r = load_vec_pair(bytes, max_edge, spec, RawDecode { preview_from: file.as_deref(), ..with });
        crate::memory::release();
        r
    })
}

/// Filesystem-backed hooks (native). On the web the host installs bytes-based hooks instead.
///
/// Their working memory is bounded by [`crate::memory::work_gate`]: background loads (grid
/// thumbnails, neighbour prefetch: [`crate::memory::in_background`]) and import probes wait while
/// too much is in flight, each counting its file's size times the expansion of decoding it;
/// interactive loads (the loupe, exports) never wait — they are counted, so background work
/// yields to them.
pub fn fs_hooks() -> (FileLoader, FileProbe) {
    let loader: FileLoader =
        Arc::new(|path: &str, max_edge: usize, with: RawDecode<'_>| fs_load(path, max_edge, with, |bytes, with| load_vec(bytes, max_edge, with)));
    let probe: FileProbe = Arc::new(|path: &str| {
        // one open, then everything from the open file: its size and modification time are not
        // round trips of their own (on a network share each of them is one)
        let file = crate::read_file::open_for_read(path).map_err(|e| format!("{path}: {e}"))?;
        let meta = file.metadata().ok();
        let len = meta.as_ref().map_or(0, |m| usize::try_from(m.len()).unwrap_or(usize::MAX));
        let _permit = crate::memory::work_gate().acquire(len);
        let bytes = crate::read_file::read_open(file, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
        let mut info = probe_bytes(path, &bytes)?;
        if info.preview_only.is_some() {
            with_converted_dng(path, &mut info);
        }
        info.file_modified = meta.as_ref().and_then(modified_iso);
        Ok(info)
    });
    (loader, probe)
}

/// The filesystem [`ReducedLoader`]: [`load_vec_reduced`] of the file, gated like [`fs_hooks`]' loader.
pub fn fs_reduced_loader() -> ReducedLoader {
    Arc::new(|path: &str, max_edge: usize, with: RawDecode<'_>| fs_load(path, max_edge, with, |bytes, with| load_vec_reduced(bytes, max_edge, with)))
}

/// Read `path` (or the photo's converted DNG, `with.dng`: see [`read_source`]) and `load` it as `with` says, waiting on
/// [`crate::memory::work_gate`] as [`fs_hooks`] explains.
fn fs_load<T>(path: &str, max_edge: usize, with: RawDecode<'_>, load: impl FnOnce(Vec<u8>, RawDecode<'_>) -> Result<T, String>) -> Result<T, String> {
    let len = std::fs::metadata(path).map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX)).unwrap_or(0);
    let weight = gate_weight(len, with.dng, if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 3 } else { 6 });
    let gate = crate::memory::work_gate();
    let _permit = if crate::memory::is_background() { gate.acquire(weight) } else { gate.acquire_urgent(weight) };
    let (bytes, file) = read_source(path, with.dng)?;
    let r = load(bytes, RawDecode { preview_from: file.as_deref(), ..with });
    // the file, the samples and the intermediate images are gone: give their pages back
    crate::memory::release();
    r
}

/// The [`crate::memory::work_gate`] weight of decoding a file of `len` bytes, `factor` times its size: a converted
/// photo (`dng`, see [`read_source`]) develops its DNG, `factor` times the DNG's size, and holds the file beside it.
fn gate_weight(len: usize, dng: Option<&std::path::Path>, factor: usize) -> usize {
    match dng.and_then(|d| std::fs::metadata(d).ok()) {
        Some(m) => usize::try_from(m.len()).unwrap_or(usize::MAX).saturating_mul(factor).saturating_add(len),
        None => len.saturating_mul(factor),
    }
}

/// The bytes to develop the photo at `path` from: the file's, or the DNG it develops from (`dng`: a Nikon High
/// Efficiency NEF converted by Adobe DNG Converter, as the catalog records it: [`crate::dng_converter::photo_dng`];
/// issue #3921). A DNG that is gone or can't be read falls back to the file, which shows its embedded preview. No
/// other file is read: a photo the catalog doesn't mark as converted never looks for a DNG.
///
/// With the DNG comes the file itself: the converter writes no preview into the DNG, so the look is fitted to the
/// file's embedded camera JPEG, as for a NEF it can decode ([`RawDecode::preview_from`]). A file that can't be read
/// (offline) is an error, as for any photo: the DNG alone would develop without its fitted tone, and that render would
/// be cached as the photo's.
pub(super) fn read_source(path: &str, dng: Option<&std::path::Path>) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    if let Some(dng) = dng {
        match crate::read_file::read_regular(dng, crate::read_file::MAX_MEDIA_BYTES) {
            Ok(bytes) => {
                let file = crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| {
                    log::warn!("{path} can't be read beside its converted DNG {}: {e}", dng.display());
                    format!("{path}: {e}")
                })?;
                return Ok((bytes, Some(file)));
            }
            // (a cleared or purged cache: the photo shows its embedded preview until it is converted again)
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("converted DNG {} can't be read, developing {path} instead: {e}", dng.display()),
        }
    }
    crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES).map(|bytes| (bytes, None)).map_err(|e| format!("{path}: {e}"))
}

/// A preview-only NEF whose converted DNG is cached (a High Efficiency NEF, issue #3921) is described from the DNG: its size, orientation,
/// white balance and lens data, no preview-only reason, and [`crate::media::ProbeInfo::converted_dng`] set. Everything
/// else (metadata, XMP, content hash, file size) stays the original file's, which remains the photo's file. The DNG is
/// found from the content hash the probe just computed; one that is missing, unreadable or not decodable changes
/// nothing.
pub(super) fn with_converted_dng(path: &str, info: &mut crate::media::ProbeInfo) {
    // (any preview-only NEF: only a High Efficiency one is ever converted, and looking costs one file-system call)
    if info.preview_only.is_none() {
        return;
    }
    let Some(hash) = info.content_hash.as_deref() else { return };
    let Some(dng) = crate::dng_converter::dng_path(std::path::Path::new(path), hash).filter(|d| d.is_file()) else { return };
    let Ok(bytes) = crate::read_file::read_regular(&dng, crate::read_file::MAX_MEDIA_BYTES) else { return };
    let Ok(d) = probe_bytes(path, &bytes) else { return };
    if d.preview_only.is_some() || d.kind != info.kind {
        return;
    }
    info.width = d.width;
    info.height = d.height;
    info.orientation = d.orientation;
    info.as_shot_wb = d.as_shot_wb;
    // (lens data the DNG lacks stays the NEF's, as the as-shot white balance does in Reload)
    info.embedded_lens = d.embedded_lens.or(info.embedded_lens);
    info.preview_only = None;
    info.converted_dng = true;
}

/// The modification time in `meta` as ISO 8601 (see [`ProbeInfo::file_modified`]); `None` when the
/// filesystem doesn't say or the time is before 1970. In the host's time zone, like every date the
/// catalog stores: this is the capture date of a file that carries none of its own.
fn modified_iso(meta: &std::fs::Metadata) -> Option<String> {
    let t = meta.modified().ok()?;
    let secs = i64::try_from(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    Some(crate::import::local_civil(secs))
}

impl crate::Session {
    /// Install the filesystem file hooks (desktop, CLI, MCP headless), and on macOS the Apple Photos
    /// runner ([`crate::apple_photos::osascript`]; installed, not run).
    pub fn with_fs(mut self) -> Self {
        let (l, p) = fs_hooks();
        self.media.file_loader = Some(l);
        self.media.reduced_loader = Some(fs_reduced_loader());
        self.media.file_probe = Some(p);
        self.media.preview_loader = Some(fs_preview_loader());
        self.media.denoise.loader = Some(fs_pair_loader());
        #[cfg(target_os = "macos")]
        {
            self.apple_photos = Some(crate::apple_photos::osascript());
        }
        self
    }
}
