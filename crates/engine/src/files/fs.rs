use super::load::{load_vec, load_vec_for_look, load_vec_pair, load_vec_reduced};
use super::preview::{fit_box, fs_preview_loader, preview_orientation};
use super::probe::{describe, ext_upper, meta_of, probe_bytes, raw_probe};
use super::{Arc, DenoiseSpec, FileLoader, FileProbe, Filter, MAX_VIDEO_TOP_LEVEL_BOXES, MediaKind, PairLoader, ProbeInfo, ReducedLoader, fit};
use crate::media::RawDecode;

/// The file's first [`lightcraft_raw::PREVIEW_PREFIX`] bytes (or the whole file when it is shorter),
/// which is what every format [`lightcraft_raw::bounded_preview`] covers keeps its pointer in.
pub(super) fn read_prefix(file: &mut std::fs::File, path: &str, total: u64) -> Result<Vec<u8>, String> {
    let len = lightcraft_raw::PREVIEW_PREFIX.min(usize::try_from(total).unwrap_or(usize::MAX));
    read_prefix_at(file, path, len as u64)
}

/// The file's first `len` bytes, read from the start.
pub(super) fn read_prefix_at(file: &mut std::fs::File, path: &str, len: u64) -> Result<Vec<u8>, String> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    crate::read_file::read_exactly(file, len).map_err(|e| format!("{path}: {e}"))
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
        let weight = len * if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 4 } else { 10 };
        let gate = crate::memory::work_gate();
        let _permit = if crate::memory::is_background() { gate.acquire(weight) } else { gate.acquire_urgent(weight) };
        let bytes = crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
        let r = load_vec_pair(bytes, max_edge, spec, with);
        crate::memory::release();
        r
    })
}

/// Identify movie containers from a bounded header, including clips with a non-video extension,
/// without sending HEIF, AVIF or raw containers through the video probe.
/// Reads the already open `file` (left at its start), so the classification and the probe that
/// follows read the same file. `Some` is the container's format (MP4 when only the box layout says
/// it is a movie).
fn video_container_format(file: &mut std::fs::File, path: &str) -> Result<Option<lightcraft_codecs::Format>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut head = Vec::with_capacity(4096);
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    file.by_ref().take(4096).read_to_end(&mut head).map_err(|e| format!("{path}: {e}"))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    Ok(match lightcraft_codecs::sniff(&head) {
        Some(format) => format.is_video().then_some(format),
        None => looks_like_video_container(&head).then_some(lightcraft_codecs::Format::Mp4),
    })
}

/// Recognize a movie header without relying on its filename.
pub fn looks_like_video_container(head: &[u8]) -> bool {
    let Some(header) = head.get(..8) else {
        return false;
    };
    let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if size != 0 && size != 1 && size < 8 {
        return false;
    }
    is_top_level_video_box(&header[4..8])
}

/// A box type a movie's top level is made of. The metadata boxes are included so that one cut short
/// after the `moov` is an error, not a trailer whose metadata would be dropped without a word.
fn is_top_level_video_box(kind: &[u8]) -> bool {
    [
        &b"ftyp"[..],
        b"moov",
        b"mdat",
        b"free",
        b"skip",
        b"wide",
        b"pnot",
        b"uuid",
        b"moof",
        b"mfra",
        b"sidx",
        b"styp",
        b"emsg",
        b"prft",
        b"meta",
        b"udta",
        b"XMP_",
        b"loci",
        b"\xa9xyz",
    ]
    .contains(&kind)
}

/// Whether the bytes at the end of a movie, from `head` (up to 16 bytes, fewer when the file ends
/// sooner), are a trailer rather than a box: fewer than 8 bytes, or a header that is neither a valid
/// box nor a truncated one of a known type (a camera's own trailer, such as Insta360's). Only after a
/// complete `moov` and only for display: the location check reads every byte (`include_fragments`),
/// since a trailer can carry GPS. A known box cut short (an `mdat` truncated mid-write) stays an error.
pub fn is_video_trailer(head: &[u8], at: u64, file_len: u64, saw_moov: bool, include_fragments: bool) -> bool {
    if !saw_moov || include_fragments {
        return false;
    }
    match head.get(4..8) {
        None => true,
        Some(kind) => video_box_info(head, at, file_len).is_err() && !is_top_level_video_box(kind),
    }
}

/// Validate one top-level video box header, shared by native and asynchronous browser readers.
pub fn video_box_info(header: &[u8], at: u64, file_len: u64) -> Result<([u8; 4], u64), String> {
    let head: [u8; 8] = header.get(..8).and_then(|b| b.try_into().ok()).ok_or("truncated video box header")?;
    let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let kind = [head[4], head[5], head[6], head[7]];
    let (len, minimum) = match size {
        0 => (file_len.saturating_sub(at), 8),
        1 => {
            let large = header.get(8..16).and_then(|b| b.try_into().ok()).ok_or("truncated large video box header")?;
            (u64::from_be_bytes(large), 16)
        }
        n => (u64::from(n), 8),
    };
    if len < minimum || at.checked_add(len).is_none_or(|end| end > file_len) {
        return Err("invalid or truncated video box".into());
    }
    Ok((kind, len))
}

/// Boxes retained for metadata probing and fail-closed location verification. A top-level `uuid`
/// box is kept only when its extended type (`extended_type`, the 16 bytes after the header) is
/// XMP's: the probe and the location check read no other, and a large vendor `uuid` box must not
/// count against the metadata cap.
pub fn is_video_metadata_box(kind: &[u8; 4], extended_type: Option<&[u8]>) -> bool {
    match kind {
        b"uuid" => extended_type == Some(&lightcraft_meta::cr3::XMP_UUID[..]),
        _ => matches!(kind, b"moov" | b"ftyp" | b"meta" | b"udta" | b"\xa9xyz" | b"loci" | b"XMP_"),
    }
}

/// The length of a box header before its payload (or a `uuid` box's extended type): 16 with a
/// 64-bit size, else 8.
pub fn video_box_header_len(header: &[u8]) -> u64 {
    if header.get(..4) == Some(&1u32.to_be_bytes()) { 16 } else { 8 }
}

/// The most metadata a video probe retains per read. The import reads the boxes twice (once to
/// describe the clip, once to confirm nothing changed while hashing), so its working set is at
/// most twice this, whatever the clip's own length.
const MAX_VIDEO_METADATA: usize = 64 * 1024 * 1024;

/// Stage metadata from an already opened original, keeping verification and copy on one handle.
/// Fragmented `moof` boxes are left out: display and probing read the movie header, and an import
/// must not fail because a clip has many fragments.
pub(crate) fn read_video_metadata_from(f: &mut (impl std::io::Read + std::io::Seek), file_len: u64, path: &str) -> Result<Vec<u8>, String> {
    read_video_metadata_from_with_fragments(f, file_len, path, false)
}

/// [`read_video_metadata_from`], optionally retaining top-level `moof` fragments for the location
/// check (where fragment metadata can hide). Retained metadata stays under the 64 MiB cap; a clip
/// past it cannot be verified and the check fails closed.
pub(crate) fn read_video_metadata_from_with_fragments(
    f: &mut (impl std::io::Read + std::io::Seek),
    file_len: u64,
    path: &str,
    include_fragments: bool,
) -> Result<Vec<u8>, String> {
    use std::io::SeekFrom;
    let mut out = Vec::new();
    let mut at = 0u64;
    let mut budget = MAX_VIDEO_TOP_LEVEL_BOXES;
    let mut saw_moov = false;
    let max_box_size = MAX_VIDEO_METADATA as u64;

    while at < file_len && budget > 0 {
        budget -= 1;
        f.seek(SeekFrom::Start(at)).map_err(|e| format!("{path}: {e}"))?;
        let mut hdr = [0u8; 16];
        let avail = usize::try_from((file_len - at).min(16)).unwrap_or(16);
        let head = hdr.get_mut(..avail).ok_or("invalid video header buffer")?;
        f.read_exact(head).map_err(|e| format!("{path}: {e}"))?;
        let head = hdr.get(..avail).ok_or("invalid video header buffer")?;
        if is_video_trailer(head, at, file_len, saw_moov, include_fragments) {
            return Ok(out);
        }
        let (kind, total_len) = video_box_info(head, at, file_len).map_err(|e| {
            let after_moov = saw_moov && head.get(4..8).is_none_or(|kind| !is_top_level_video_box(kind));
            if include_fragments && after_moov {
                // The import accepts such a tail; the location check can't, as a trailer can carry GPS.
                format!(
                    "{path}: the clip has a trailer after its movie header (not a video box); a trailer can hold a location, so it can't be verified"
                )
            } else {
                format!("{path}: {e}")
            }
        })?;
        saw_moov |= &kind == b"moov";
        let end = at.checked_add(total_len).ok_or("video box offset overflow")?;
        let header_len = video_box_header_len(&hdr);
        let mut extended = [0u8; 16];
        let extended_type = if &kind == b"uuid" && total_len >= header_len + 16 {
            f.seek(SeekFrom::Start(at.saturating_add(header_len))).map_err(|e| format!("{path}: {e}"))?;
            f.read_exact(&mut extended).map_err(|e| format!("{path}: {e}"))?;
            Some(&extended[..])
        } else {
            None
        };
        // The location check cannot read an unrecognized vendor `uuid` box; refusing beats
        // copying a clip that may carry a place we cannot see or remove.
        if include_fragments && &kind == b"uuid" && !is_video_metadata_box(&kind, extended_type) {
            return Err(format!(
                "{path}: an unrecognized uuid box may hold a location; export without Remove Location only to share the unchanged clip"
            ));
        }
        if is_video_metadata_box(&kind, extended_type) || (include_fragments && &kind == b"moof") {
            let box_len = usize::try_from(total_len).map_err(|_| format!("{path}: video metadata box is too large"))?;
            // Per box and in all: many small boxes must not add up past the working-memory cap.
            if total_len > max_box_size || out.len().saturating_add(box_len) > MAX_VIDEO_METADATA {
                return Err(format!("{path}: video metadata boxes exceed 64MB limit"));
            }
            f.seek(SeekFrom::Start(at)).map_err(|e| format!("{path}: {e}"))?;
            let start = out.len();
            let len = start.checked_add(box_len).ok_or_else(|| format!("{path}: video metadata length overflow"))?;
            out.try_reserve_exact(box_len).map_err(|e| format!("{path}: can't allocate video metadata: {e}"))?;
            out.resize(len, 0);
            let dst = out.get_mut(start..len).ok_or_else(|| format!("{path}: invalid video metadata range"))?;
            f.read_exact(dst).map_err(|e| format!("{path}: {e}"))?;
        }

        at = end;
    }

    if at != file_len {
        return Err(format!("{path}: incomplete video metadata scan (truncated header or box limit exceeded)"));
    }
    Ok(out)
}

/// A video's metadata boxes, read box by box under the memory gate as the import probe reads them:
/// never the whole clip, however large it is.
pub(crate) fn read_video_metadata_file(path: &str) -> Result<Vec<u8>, String> {
    let mut file = crate::read_file::open_regular(path).map_err(|e| format!("{path}: {e}"))?;
    let len = file.metadata().map_err(|e| format!("{path}: {e}"))?.len();
    let weight = usize::try_from(len).unwrap_or(usize::MAX).min(MAX_VIDEO_METADATA);
    let _permit = crate::memory::work_gate().acquire_urgent(weight);
    read_video_metadata_from(&mut file, len, path)
}

/// Compute the content hash incrementally in 64 KB chunks, matching `lightcraft_preview::hash_bytes`,
/// with the number of bytes it hashed.
fn hash_file_stream(f: &mut std::fs::File, path: &str) -> Result<(String, u64), String> {
    use std::io::{Read, Seek, SeekFrom};
    f.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    let mut hasher = lightcraft_preview::Hasher128::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut hashed = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{path}: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(buf.get(..n).unwrap_or(&[]));
        hashed = hashed.saturating_add(n as u64);
    }
    Ok((hasher.finish().to_string(), hashed))
}

/// Whether a file changed while it was being hashed: the byte count, final length, or
/// modification time differ from what the probe started with. Length alone misses an in-place
/// rewrite of the same size.
pub(super) fn changed_while_hashing(before: &std::fs::Metadata, after: &std::fs::Metadata, hashed: u64, file_len: u64) -> bool {
    hashed != file_len || after.len() != file_len || before.modified().ok() != after.modified().ok()
}

/// Probe a video file using bounded box reads and incremental hashing, all from one open handle:
/// the catalog cannot combine boxes and a hash from two different versions of the file.
/// `sniffed`: the container format read from its first bytes, used when the name has no video extension.
fn probe_video_file(f: &mut std::fs::File, path: &str, file_len: u64, sniffed: lightcraft_codecs::Format) -> Result<ProbeInfo, String> {
    let meta_bytes = read_video_metadata_from(f, file_len, path)?;
    if meta_bytes.is_empty() {
        return Err("no metadata boxes found".into());
    }
    let v = lightcraft_meta::probe_video(&meta_bytes).ok_or("unreadable video: no movie header or video track")?;
    let (mut w, mut h) = (v.width, v.height);
    if let Some(o) = v.orientation
        && o.swaps_axes()
    {
        std::mem::swap(&mut w, &mut h);
    }
    // Everything the boxes hold: XMP in a top-level uuid box, mdta keys/ilst and the QuickTime
    // atoms, then the movie header as the fallback for what they leave out.
    let mut md = lightcraft_meta::extract(&meta_bytes);
    md.fill_missing(&v.metadata);
    let (meta, v_captured) = meta_of(&md);
    let captured = v_captured.or(v.captured);
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    let format = match ext_upper(&name).as_str() {
        "MP4" | "MOV" | "M4V" => ext_upper(&name),
        _ => sniffed.extension().to_ascii_uppercase(),
    };
    let before_hash = f.metadata().map_err(|e| format!("{path}: {e}"))?;
    let (hash, hashed) = hash_file_stream(f, path)?;
    // A file that grew or shrank since its size was read, or changed while it was being hashed,
    // would catalogue a size and a hash of two versions. Length alone misses an in-place rewrite
    // (same size, new bytes): the modification time covers the hashing interval.
    let after = f.metadata().map_err(|e| format!("{path}: {e}"))?;
    if changed_while_hashing(&before_hash, &after, hashed, file_len) {
        return Err(format!("{path}: original changed while probing; retry when it is no longer being written"));
    }
    let content_hash = Some(hash);
    // Hashing rewinds and reads the whole file: if the boxes changed meanwhile, the hash no
    // longer describes the metadata and neither can be catalogued.
    let after_boxes = read_video_metadata_from(f, file_len, path)?;
    if after_boxes != meta_bytes {
        return Err(format!("{path}: original changed while probing; retry when it is no longer being written"));
    }
    Ok(ProbeInfo {
        width: w,
        height: h,
        format,
        kind: MediaKind::Video,
        file_size: file_len,
        captured,
        file_modified: None,
        meta,
        focal_length_35mm: md.focal_length_35mm,
        as_shot_wb: None,
        content_hash,
        xmp: lightcraft_meta::embedded(&meta_bytes).xmp,
        orientation: v.orientation,
        preview_only: None,
        duration: v.duration,
        embedded_lens: None,
        proraw_local_tone: false,
        stated_orientation: None,
        frame_orientation: v.orientation,
        file_modified_stamp: None,
        locked: false,
        sparse_header: false,
        camera_detail: None,
        generated_dng: false,
        panorama: None,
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
        Arc::new(|path: &str, max_edge: usize, with: RawDecode<'_>| fs_load(path, max_edge, |bytes| load_vec(bytes, max_edge, with)));
    (loader, Arc::new(probe_file))
}

/// Probe a whole file (its bytes are read once, and hashed; a video's are streamed, never held).
pub(super) fn probe_file(path: &str) -> Result<ProbeInfo, String> {
    // one open, then everything from the open file: its size and modification time are not
    // round trips of their own (on a network share each of them is one)
    let mut file = crate::read_file::open_regular(path).map_err(|e| format!("{path}: {e}"))?;
    let meta = file.metadata();
    // A video container is read box by box, never whole: a clip cut off before its moov (or
    // with a moov over the cap) is an error, not a multi-gigabyte read. A file merely named
    // .mp4 whose bytes are another format is probed as what it is.
    let video = video_container_format(&mut file, path)?;
    // The probe takes the file's real length (only the memory weight is a `usize`). A video
    // probe needs it: report why it can't be read rather than a length of 0 that looks like a
    // clip without metadata boxes. A still image is read to its end, so no length is needed.
    let file_len = match &meta {
        Ok(m) => m.len(),
        Err(e) if video.is_some() => return Err(format!("{path}: {e}")),
        Err(_) => 0,
    };
    let len = usize::try_from(file_len).unwrap_or(usize::MAX);
    // A video probe retains its metadata boxes (at most MAX_VIDEO_METADATA), twice: read, then
    // re-read after hashing. Hashing streams the clip through a 64 KiB buffer, so counting its
    // whole length would only make a large clip wait behind itself.
    let weight = if video.is_some() { len.min(MAX_VIDEO_METADATA).saturating_mul(2) } else { len };
    let _permit = crate::memory::work_gate().acquire(weight);
    let mut info = if let Some(format) = video {
        probe_video_file(&mut file, path, file_len, format)?
    } else {
        let bytes = crate::read_file::read_open(file, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
        probe_bytes(path, &bytes)?
    };
    info.file_modified_stamp = meta.as_ref().ok().and_then(modified_stamp);
    info.file_modified = info.file_modified_stamp.and_then(modified_iso);
    info.locked = meta.as_ref().is_ok_and(crate::import::is_locked);
    Ok(info)
}

/// Files smaller than this are probed whole: one read of them costs about what a partial read does.
pub(super) const PARTIAL_MIN: u64 = 4 << 20;
/// Nor are files beyond this read in part (a buffer of the file's length is set aside).
const PARTIAL_MAX: u64 = 4 << 30;
/// The first read of a partial probe: most raw headers fit in it.
const PARTIAL_PREFIX: u64 = 512 << 10;
/// Rounds of further reads before giving up on a partial probe.
const PARTIAL_ROUNDS: usize = 16;
/// Reading more than this many tenths of a file in part is slower than one read of all of it.
const PARTIAL_SHARE: u64 = 6;

/// The probe of an import that adds files where they are (a Lightroom catalog's originals): a raw
/// is described from its headers ([`lightcraft_raw::sparse`]), so its pixel data, nearly all of its
/// bytes, is never read, and it gets no content hash; a raw shown from its embedded preview (a
/// coding not decoded yet) is read with that preview. Anything else — other formats, raws whose
/// description needs their samples (NEF, ORF, PEF), a partial read that fails or would read most of
/// the file — is probed whole, with its hash.
pub fn fs_header_probe() -> FileProbe {
    Arc::new(|path: &str| {
        let info = match probe_partial(path) {
            Ok(Some(info)) => Ok(info),
            Ok(None) | Err(_) => probe_file(path),
        };
        // the file's buffer (and any whole-file copy) is gone: give its pages back, as a load does
        crate::memory::release();
        info
    })
}

/// [`fs_header_probe`]'s partial read: `None` when the file has to be probed whole.
pub(super) fn probe_partial(path: &str) -> std::io::Result<Option<ProbeInfo>> {
    use lightcraft_raw::sparse::{Ranges, header_plan, preview_plan};
    let mut file = crate::read_file::open_regular(path)?;
    // (its size and modification time from the open file: no round trips of their own)
    let meta = file.metadata()?;
    let len = meta.len();
    // (a clip has its own bounded reader; here it would wait for memory of its whole size first)
    if matches!(ext_upper(path).as_str(), "MP4" | "MOV" | "M4V") {
        return Ok(None);
    }
    if !(PARTIAL_MIN..=PARTIAL_MAX).contains(&len) {
        return Ok(None);
    }
    let Ok(size) = usize::try_from(len) else { return Ok(None) };
    // (counted at its full size: some readers copy the whole buffer)
    let _permit = crate::memory::work_gate().acquire(size);
    // zero-filled pages are only allocated once written or read, so the bytes never read cost nothing
    let mut buf = crate::read_file::zeroed(len)?;
    let mut loaded = Ranges::new();
    load_range(&mut file, &mut buf, &mut loaded, 0, PARTIAL_PREFIX.min(len))?;
    if read_planned(&mut file, &mut buf, &mut loaded, PARTIAL_ROUNDS, PARTIAL_SHARE, header_plan)? != Planned::Ready {
        return Ok(None);
    }
    // what the raw reader says; reading the preview below doesn't change it
    let Some(raw) = raw_probe(&buf) else { return Ok(None) };
    // a raw shown from its embedded preview (a coding not decoded yet): read the preview first
    if raw.1.is_err() && read_planned(&mut file, &mut buf, &mut loaded, PARTIAL_ROUNDS, PARTIAL_SHARE, preview_plan)? != Planned::Ready {
        return Ok(None);
    }
    let info = describe(path, &buf, Some(raw), None).ok();
    let stamp = modified_stamp(&meta);
    let locked = crate::import::is_locked(&meta);
    Ok(info.map(|info| ProbeInfo { file_modified: stamp.and_then(modified_iso), file_modified_stamp: stamp, locked, sparse_header: true, ..info }))
}

/// What reading a file in part came to ([`read_planned`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Planned {
    /// Everything the plan's readers look at is loaded.
    Ready,
    /// Read the whole file instead.
    Whole,
}

/// Load into `buf` (the file's full length, its `loaded` ranges read) what `plan` names, round by
/// round, until it is [`HeaderPlan::Ready`](lightcraft_raw::sparse::HeaderPlan::Ready). `Whole`
/// when the plan says so, when more than `share` tenths of the file would be read, or after `rounds`.
pub(super) fn read_planned(
    file: &mut std::fs::File,
    buf: &mut [u8],
    loaded: &mut lightcraft_raw::sparse::Ranges,
    rounds: usize,
    share: u64,
    plan: fn(&[u8], &lightcraft_raw::sparse::Ranges) -> lightcraft_raw::sparse::HeaderPlan,
) -> std::io::Result<Planned> {
    use lightcraft_raw::sparse::HeaderPlan;
    let total = buf.len() as u64;
    for _ in 0..rounds {
        match plan(buf, loaded) {
            HeaderPlan::Need(more) => {
                if loaded.total().saturating_add(more.total()).saturating_mul(10) > total.saturating_mul(share) {
                    return Ok(Planned::Whole);
                }
                for &(start, end) in more.spans() {
                    load_range(file, buf, loaded, start, end)?;
                }
            }
            HeaderPlan::Ready => return Ok(Planned::Ready),
            HeaderPlan::Whole(_) => return Ok(Planned::Whole),
        }
    }
    Ok(Planned::Whole)
}

/// Read the file's bytes `[start, end)` into the same place of `buf`.
fn load_range(file: &mut std::fs::File, buf: &mut [u8], loaded: &mut lightcraft_raw::sparse::Ranges, start: u64, end: u64) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let range = usize::try_from(start).ok().zip(usize::try_from(end).ok()).and_then(|(a, b)| buf.get_mut(a..b));
    let Some(range) = range else { return Err(std::io::ErrorKind::InvalidInput.into()) };
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(range)?;
    loaded.insert(start, end);
    Ok(())
}

/// The filesystem [`ReducedLoader`]: [`load_vec_reduced`] of the file, gated like [`fs_hooks`]' loader.
pub fn fs_reduced_loader() -> ReducedLoader {
    Arc::new(|path: &str, max_edge: usize, with: RawDecode<'_>| fs_load(path, max_edge, |bytes| load_vec_reduced(bytes, max_edge, with)))
}

/// The filesystem loader for a photo whose profile is a measured look: [`load_vec_for_look`] of the file, gated like
/// [`fs_hooks`]' loader.
pub fn fs_look_loader() -> FileLoader {
    Arc::new(|path: &str, max_edge: usize, with: RawDecode<'_>| fs_load(path, max_edge, |bytes| load_vec_for_look(bytes, max_edge, with)))
}

/// Read `path` and `load` it, waiting on [`crate::memory::work_gate`] as [`fs_hooks`] explains.
fn fs_load<T>(path: &str, max_edge: usize, load: impl FnOnce(Vec<u8>) -> Result<T, String>) -> Result<T, String> {
    let len = std::fs::metadata(path).map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX)).unwrap_or(0);
    let weight = len.saturating_mul(if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 3 } else { 6 });
    let gate = crate::memory::work_gate();
    let _permit = if crate::memory::is_background() { gate.acquire(weight) } else { gate.acquire_urgent(weight) };
    let bytes = crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
    let r = load(bytes);
    // the file, the samples and the intermediate images are gone: give their pages back
    crate::memory::release();
    r
}

pub(crate) fn modified_stamp(meta: &std::fs::Metadata) -> Option<std::time::Duration> {
    meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()
}

/// The local capture date for a file that carries none of its own ([`ProbeInfo::file_modified`]).
fn modified_iso(stamp: std::time::Duration) -> Option<String> {
    Some(crate::import::local_civil(i64::try_from(stamp.as_secs()).ok()?))
}

impl crate::Session {
    /// Install the filesystem file hooks (desktop, CLI, MCP headless), and on macOS the Apple Photos
    /// runner ([`crate::apple_photos::osascript`]; installed, not run).
    pub fn with_fs(mut self) -> Self {
        let (l, p) = fs_hooks();
        self.media.file_loader = Some(l);
        self.media.reduced_loader = Some(fs_reduced_loader());
        self.media.look_loader = Some(fs_look_loader());
        self.media.file_probe = Some(p);
        self.media.header_probe = Some(fs_header_probe());
        self.media.frame_probe = Some(super::fs_frame_probe());
        self.media.preview_loader = Some(fs_preview_loader());
        self.media.denoise.loader = Some(fs_pair_loader());
        #[cfg(target_os = "macos")]
        {
            self.apple_photos = Some(crate::apple_photos::osascript());
        }
        self
    }
}
