use super::batch::run_batch;
use super::encoding::{encode_gain_map_jpeg, encode_rendered, export_metadata, removes_location};
use super::options::{DestinationMode, ExportFormat};
use super::params::apple_photos_unsupported;
use super::{ExportOptions, Metadata, OutputDepth};

/// One exported file.
pub struct Exported {
    pub file_name: String,
    pub bytes: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// Files written next to it, named like it with another extension: `(extension, bytes)` (the
    /// XMP sidecar of an `Original` export).
    pub sidecars: Vec<(&'static str, Vec<u8>)>,
    /// Set when the render was tried on the GPU and fell back to the CPU: why (see
    /// `docs/gpu-pipeline.md`). The file holds the CPU render either way.
    pub gpu_fallback: Option<String>,
    /// Set when the location was taken out of this export only because the saved locations aren't
    /// all known (which are private can't be told): why. A location removed by the options or by a
    /// private location it is inside is not reported.
    pub location_removed: Option<String>,
}

/// Output size of photo `p` under `o` (its cropped full size when `o.resize` is `None`).
pub fn output_size(p: &lightcraft_catalog::Photo, o: &ExportOptions) -> (usize, usize) {
    let (w, h) = lightcraft_pipeline::native_output_size(p.width.max(1) as usize, p.height.max(1) as usize, &p.develop);
    // whole pixels first: a crop's float noise (5999.999… for 6000) must not decide a half-pixel tie
    let (w, h) = (w.round().max(1.0), h.round().max(1.0));
    match &o.resize {
        Some(r) => r.apply(w, h),
        None => (w as usize, h as usize),
    }
}

/// Render photo `id` at the requested size and encode it (or copy / convert its original for
/// [`ExportFormat::Original`] / [`ExportFormat::Dng`]).
pub fn export_photo(session: &mut crate::Session, id: lightcraft_catalog::PhotoId, o: &ExportOptions, seq: usize) -> Result<Exported, String> {
    let prepared = prepare_export(session, id, o, seq)?;
    let name = prepared.file_name.clone();
    match prepared.run()? {
        Ran::Exported(e) => Ok(e),
        Ran::Skipped(why) => Err(format!("{name}: {why}")),
        Ran::Original { .. } => Err(format!("{name}: a streaming original requires a file destination")),
    }
}

/// One photo's export, set up from the session ([`prepare_export`]). [`PreparedExport::run`] does
/// the heavy part (read, decode, render, encode) without the session, so it can run on another
/// thread.
pub struct PreparedExport {
    pub photo: lightcraft_catalog::PhotoId,
    pub file_name: String,
    /// The folder of the photo's original on disk ([`DestinationMode::SameAsOriginal`]); `None`
    /// for a demo photo or one in the browser's storage.
    pub source_dir: Option<String>,
    /// Relative folder prepared for this photo. Unknown tokens stay as typed.
    pub subfolder: String,
    work: Work,
    /// The library's originals, which [`run_batch`] never writes over (shared by a batch).
    pub(super) guard: std::sync::Arc<crate::originals::OriginalGuard>,
    /// Estimated working memory of [`Self::run`] (bytes), held from [`crate::memory::export_gate`]
    /// while it runs beside other photos of a batch.
    pub(super) weight: usize,
}

/// What running a prepared export produced: the bytes to write, or a photo the batch leaves out
/// with the reason (a video in a rendered format, which has no decoded frame yet).
pub enum Ran {
    /// The photo's encoded file and its sidecars.
    Exported(Exported),
    /// A photo the batch leaves out, and the warning its entry carries.
    Skipped(String),
    /// An unchanged original handed to a host's streaming copier, without buffering its bytes.
    Original { exported: Exported, source: String, remove_location: bool },
}

struct RenderWork {
    job: crate::media::RenderJob,
    /// The HDR rendition of a gain map JPEG (`job` renders its SDR base).
    hdr_job: Option<crate::media::RenderJob>,
    meta: Option<Metadata>,
    opts: ExportOptions,
    /// The location is removed because the saved locations aren't all known: why (as in [`Work::File`]).
    locations_unknown: Option<&'static str>,
}

/// Why the location is removed while locations.json is blocked (it couldn't be read, or a copy of
/// it couldn't be kept) and the list may be missing entries.
const LOCATIONS_UNREADABLE: &str = "the location is removed because locations.json couldn't be read or kept safe when the library opened, so which saved locations are private isn't known; make the file readable and its folder writable, then reopen the library";
/// Why the location is removed while the saved locations lost entries.
const LOCATIONS_INCOMPLETE: &str = "the location is removed because some saved locations couldn't be read, so which are private isn't known; check the saved locations on the Map view, then Keep This List (map.locations.confirm)";

enum Work {
    Render(Box<RenderWork>),
    /// [`ExportFormat::Original`] (the file's bytes + an XMP sidecar) or [`ExportFormat::Dng`] (the
    /// raw data re-encoded as a lossless DNG with the edits in its XMP).
    File {
        path: String,
        read: Option<crate::merge::ByteReader>,
        packet: String,
        dng: Option<DngCompression>,
        /// Lossy DNG: JPEG quality and the long edge to scale to (`None`: full size).
        quality: u8,
        lossy_edge: Option<u32>,
        /// The original must not carry a location ([`removes_location`]).
        remove_location: bool,
        video_size: Option<u64>,
        /// It must because the saved locations aren't all known: why, and what to do (said when
        /// the original is refused, and in the result).
        locations_unknown: Option<&'static str>,
        label: String,
        size: (usize, usize),
    },
    /// A photo this batch leaves out, with the reason for its per-file warning (a video in a
    /// rendered format: there is no frame to render yet, and only Original copies the clip).
    Skip(String),
}

/// What the Export Subfolder template's `{album}` expands to: the name of the album the library
/// is showing, or `None` when it isn't showing one. [`super::clean_album_name`] cleans it before use.
fn export_album_name(session: &crate::Session) -> Option<String> {
    match session.source {
        crate::LibrarySource::Album(aid) => session.catalog.album(aid).map(|a| a.name.clone()),
        _ => None,
    }
}

/// The library isn't showing an album, and the subfolder expands to nothing without `{album}` (`{album}`,
/// `../{album}`, `{album}/{album}`), exported to a chosen folder.
/// Each of these warnings is also the UI's translation key.
pub const SUBFOLDER_NO_ALBUM_TO_FOLDER: &str = "The library isn't showing an album, so {album} in the subfolder is left empty: the files go straight into the export folder. Open the album, then export.";
/// The library isn't showing an album, and the subfolder expands to nothing without `{album}`, exported next to each
/// original.
pub const SUBFOLDER_NO_ALBUM_TO_ORIGINALS: &str = "The library isn't showing an album, so {album} in the subfolder is left empty: each file goes straight into its original photo's folder. Open the album, then export.";
/// The library isn't showing an album, and other parts of the subfolder remain without `{album}`
/// (`deliveries/{album}`).
pub const SUBFOLDER_NO_ALBUM_PART: &str = "The library isn't showing an album, so {album} in the subfolder is left empty: the rest of the subfolder still applies. Open the album, then export.";
/// The shown album's name has nothing usable in a folder name, and the subfolder expands to nothing without `{album}`,
/// exported to a chosen folder.
pub const SUBFOLDER_ALBUM_NAME_EMPTY_TO_FOLDER: &str = "The album's name has nothing that can be used in a folder name, so {album} in the subfolder is left empty: the files go straight into the export folder. Rename the album, then export.";
/// The shown album's name has nothing usable in a folder name, and the subfolder expands to nothing without `{album}`,
/// exported next to each original.
pub const SUBFOLDER_ALBUM_NAME_EMPTY_TO_ORIGINALS: &str = "The album's name has nothing that can be used in a folder name, so {album} in the subfolder is left empty: each file goes straight into its original photo's folder. Rename the album, then export.";
/// The shown album's name has nothing usable in a folder name, and other parts of the subfolder remain.
pub const SUBFOLDER_ALBUM_NAME_EMPTY_PART: &str = "The album's name has nothing that can be used in a folder name, so {album} in the subfolder is left empty: the rest of the subfolder still applies. Rename the album, then export.";
/// Every warning [`subfolder_album_warning`] can give: the UI's translation keys, and what the Export dialog sizes
/// the warning's row for.
pub const SUBFOLDER_ALBUM_WARNINGS: &[&str] = &[
    SUBFOLDER_NO_ALBUM_TO_FOLDER,
    SUBFOLDER_NO_ALBUM_TO_ORIGINALS,
    SUBFOLDER_NO_ALBUM_PART,
    SUBFOLDER_ALBUM_NAME_EMPTY_TO_FOLDER,
    SUBFOLDER_ALBUM_NAME_EMPTY_TO_ORIGINALS,
    SUBFOLDER_ALBUM_NAME_EMPTY_PART,
];

/// Why `{album}` in `o.subfolder` expands to nothing, and where the files go then; `None` when the template has no
/// `{album}` or it expands to a name.
///
/// `{album}` is empty when the library isn't showing an album, or when the shown album's name is cleaned
/// ([`super::place::clean_album_name`], as the export does) to nothing, such as a name of only dots. The warning
/// says whether the whole subfolder is then empty, so the files go straight into the export folder (or, with
/// [`DestinationMode::SameAsOriginal`], each into its original's folder), or other parts of it remain.
///
/// `to` and `photos` (how many photos are exported) say where it goes: one photo to an exact file path ignores the
/// subfolder, so there is nothing to warn about. `None` for `to` means a folder export (the dialog).
pub fn subfolder_album_warning(session: &crate::Session, o: &ExportOptions, to: Option<&Destination>, photos: usize) -> Option<String> {
    let selection = &session.selection;
    let ids = if selection.ids.is_empty() { selection.active.as_slice() } else { &selection.ids };
    album_warning(session, o, to, photos, ids)
}

/// As [`subfolder_album_warning`], using the photos requested by the command, which may
/// differ from the selection shown in the dialog.
pub fn subfolder_album_warning_for(
    session: &crate::Session,
    o: &ExportOptions,
    to: &Destination,
    ids: &[lightcraft_catalog::PhotoId],
) -> Option<String> {
    album_warning(session, o, Some(to), ids.len(), ids)
}

fn album_warning(
    session: &crate::Session,
    o: &ExportOptions,
    to: Option<&Destination>,
    photos: usize,
    ids: &[lightcraft_catalog::PhotoId],
) -> Option<String> {
    use super::params::{FolderPart, subfolder_parts};

    let mut uses_album = false;
    let mut per_photo = false;
    for part in subfolder_parts(&o.subfolder) {
        if let FolderPart::Token(tag) = part {
            match tag[1..tag.len() - 1].trim().to_ascii_lowercase().as_str() {
                "album" => uses_album = true,
                "date" | "hour" => {}
                _ => per_photo = true,
            }
        }
    }
    if !uses_album {
        return None;
    }
    let album = export_album_name(session);
    if album.as_deref().is_some_and(|a| !super::place::clean_album_name(a).is_empty()) {
        return None;
    }
    // the same condition under which `Placer::place` skips the subfolder
    if photos == 1 && to.is_some_and(|d| d.exact.is_some()) {
        return None;
    }
    // Only say that every file goes to the root if no photo has another folder.
    // For a batch-only template, one expansion suffices even on a large selection.
    let now = super::place::local_now();
    let mut targets = ids.iter().filter_map(|id| session.catalog.photo(*id)).enumerate();
    let goes_to_root = match targets.next() {
        None => o.expand_subfolder_for(&craft_naming::NameInput::default(), 1, None, now).is_empty(),
        Some((_, first)) => {
            o.subfolder_for(first, 1, None, now).is_empty() && (!per_photo || targets.all(|(i, p)| o.subfolder_for(p, i + 1, None, now).is_empty()))
        }
    };
    let own_folders = o.destination_mode == DestinationMode::SameAsOriginal;
    let w = match (album.is_some(), goes_to_root, own_folders) {
        (false, true, false) => SUBFOLDER_NO_ALBUM_TO_FOLDER,
        (false, true, true) => SUBFOLDER_NO_ALBUM_TO_ORIGINALS,
        (false, false, _) => SUBFOLDER_NO_ALBUM_PART,
        (true, true, false) => SUBFOLDER_ALBUM_NAME_EMPTY_TO_FOLDER,
        (true, true, true) => SUBFOLDER_ALBUM_NAME_EMPTY_TO_ORIGINALS,
        (true, false, _) => SUBFOLDER_ALBUM_NAME_EMPTY_PART,
    };
    Some(w.to_string())
}

/// Set up the export of photo `id` at 1-based position `seq` of a batch. (For a whole batch use
/// [`prepare_batch`]: it looks at the library's originals once.)
pub fn prepare_export(
    session: &mut crate::Session,
    id: lightcraft_catalog::PhotoId,
    o: &ExportOptions,
    seq: usize,
) -> Result<PreparedExport, String> {
    let guard = std::sync::Arc::new(session.original_guard());
    let album_name = export_album_name(session);
    prepare_guarded(session, id, o, seq, guard, None, album_name.as_deref())
}

/// [`prepare_export`] for each of `ids` in order (`{seq}` = position, from 1).
pub fn prepare_batch(session: &mut crate::Session, ids: &[lightcraft_catalog::PhotoId], o: &ExportOptions) -> Result<Vec<PreparedExport>, String> {
    let guard = std::sync::Arc::new(session.original_guard());
    // the whole batch goes to one dated folder: the time is read once
    let now = super::place::local_now();
    let album_name = export_album_name(session);
    ids.iter().enumerate().map(|(i, id)| prepare_guarded(session, *id, o, i + 1, guard.clone(), now, album_name.as_deref())).collect()
}

/// One photo's export, with the batch's shared guard against overwriting an original. `Err` when
/// the photo can't be exported; a video in a rendered format becomes a [`Work::Skip`] instead.
fn prepare_guarded(
    session: &mut crate::Session,
    id: lightcraft_catalog::PhotoId,
    o: &ExportOptions,
    seq: usize,
    guard: std::sync::Arc<crate::originals::OriginalGuard>,
    now: Option<chrono::NaiveDateTime>,
    album: Option<&str>,
) -> Result<PreparedExport, String> {
    let p = session.catalog.photo(id).ok_or("no such photo")?;
    let file_name = o.file_name_for(p, seq);
    let source_dir = original_folder(&p.source);
    let subfolder = o.subfolder_for(p, seq, album, now);
    // HDR output only for photos edited in HDR; the rest of the batch exports as usual
    let sdr_opts;
    let o = if o.hdr && !p.develop.hdr.enabled {
        sdr_opts = ExportOptions { hdr: false, ..o.clone() };
        &sdr_opts
    } else {
        o
    };
    // a photo inside a private saved location is exported without its location, as if "Remove
    // location info" were on for it (LRC-MAP-LOCATIONS, from PR #906); every photo with a position
    // is, while the saved locations may be missing some (which locations are private isn't known;
    // a photo without a position is inside none of them either way). A locations.json that could be
    // read whole but not set aside is blocked, yet loses no location: only an incomplete list counts.
    let private_opts;
    let unknown = session.map.locations.is_incomplete() && lightcraft_catalog::rules::valid_gps(p.meta.gps).is_some();
    // a blocked file can't be kept as it is (map.locations.confirm refuses it): it is read again on reopening
    let locations_unknown =
        (!o.remove_location && unknown).then_some(if session.locations_writable().is_err() { LOCATIONS_UNREADABLE } else { LOCATIONS_INCOMPLETE });
    let o = if !o.remove_location && (unknown || session.map.locations.private_at(p.meta.gps).is_some()) {
        private_opts = ExportOptions { remove_location: true, ..o.clone() };
        &private_opts
    } else {
        o
    };
    let (full_px, long) = ((p.width as usize).saturating_mul(p.height as usize), p.width.max(p.height) as usize);
    // A video has no frame decoder yet, so only Original can export it (it copies the file). Any
    // other format leaves it out with a warning on its own entry of the batch's result, rather
    // than failing every other photo with "no such photo".
    if p.is_video() && o.format != ExportFormat::Original {
        let work = Work::Skip("a video: not exported (choose Original format to copy the clip)".into());
        // the source's name, not the file the export would have written: nothing is written
        return Ok(PreparedExport { photo: id, file_name: p.file_name.clone(), source_dir, subfolder, work, guard, weight: 0 });
    }
    let (work, weight) = if o.format.is_rendered() {
        let (w, h) = output_size(p, o);
        let (nw, nh) = lightcraft_pipeline::native_output_size(p.width.max(1) as usize, p.height.max(1) as usize, &p.develop);
        let native_px = (nw.round().max(1.0) * nh.round().max(1.0)) as usize;
        let label = p.file_name.clone();
        let meta = export_metadata(p, &session.catalog, o);
        let gain_map = o.hdr_output() && o.format == ExportFormat::Jpeg;
        let mut job = session.export_job(id, w, h, o.effective_space(), o.effective_depth())?;
        job.request.exact_size = true;
        job.key ^= 0x86e2_fadc_0917_b435;
        let spot_copies = session.catalog.photo(id).map_or(0, |p| spot_snapshot_bytes(p, &job.settings, job.request.apply_crop, (w, h)));
        let weight = render_weight(full_px, long, job.level, w.saturating_mul(h)).saturating_add(spot_copies);
        if let Some(why) = too_big_for_memory((w, h), native_px, weight, crate::memory::total_ram()) {
            return Err(format!("{label}: {why}"));
        }
        let hdr_job = if gain_map {
            let mut hdr = session.export_job(id, w, h, o.effective_space(), OutputDepth::F32Hdr)?;
            hdr.request.exact_size = true;
            hdr.key ^= 0x86e2_fadc_0917_b435;
            Some(hdr)
        } else {
            None
        };
        (Work::Render(Box::new(RenderWork { job, hdr_job, meta, opts: o.clone(), locations_unknown })), weight)
    } else {
        let lightcraft_catalog::Source::File { path } = &p.source else {
            return Err(format!("{} is a generated demo photo: it has no original file to export", p.file_name));
        };
        let dng = (o.format == ExportFormat::Dng).then_some(o.dng_compression);
        // the file's bytes; a DNG also decodes the raw data (16-bit samples) and writes it again
        let file_weight = usize::try_from(p.file_size).unwrap_or(usize::MAX);
        // A whole-clip allocation can outgrow its catalog size: serialize it at the export gate.
        let file_weight = if p.is_video() { file_weight.max(crate::memory::budget().saturating_mul(2)) } else { file_weight };
        let weight = file_weight.saturating_add(if dng.is_some() { full_px.saturating_mul(6) } else { 0 });
        let work = Work::File {
            path: path.clone(),
            read: session.media.file_bytes.clone(),
            packet: crate::sidecar::sidecar_packet_with(p, &session.catalog, removes_location(p, &session.catalog, o), o.rights.as_deref()),
            dng,
            quality: o.quality,
            lossy_edge: o.resize.is_some().then(|| {
                let (w, h) = output_size(p, o);
                u32::try_from(w.max(h)).unwrap_or(u32::MAX)
            }),
            remove_location: removes_location(p, &session.catalog, o),
            video_size: p.is_video().then_some(p.file_size),
            locations_unknown,
            label: p.file_name.clone(),
            size: (p.width as usize, p.height as usize),
        };
        (work, weight)
    };
    Ok(PreparedExport { photo: id, file_name, source_dir, subfolder, work, guard, weight })
}

/// The folder a photo's original is in, for [`DestinationMode::SameAsOriginal`]. None for a demo
/// photo, and on the web, where an original lives in the browser's storage, not in a folder.
fn original_folder(source: &lightcraft_catalog::Source) -> Option<String> {
    let lightcraft_catalog::Source::File { path } = source else { return None };
    if cfg!(target_arch = "wasm32") {
        return None;
    }
    let dir = std::path::Path::new(path).parent()?.to_string_lossy().to_string();
    (!dir.is_empty()).then_some(dir)
}

/// Why an export of `out` pixels (`w`, `h`), from a photo of `native_px` pixels at its own size,
/// can't be made on a computer with `ram` bytes, given its working memory `weight`: an export
/// enlarged past the photo's size that needs more memory than the computer has would fail to
/// allocate, which ends the process rather than the export. Full-size and smaller exports, and
/// computers whose memory isn't known, are never refused.
pub(super) fn too_big_for_memory(out: (usize, usize), native_px: usize, weight: usize, ram: Option<usize>) -> Option<String> {
    let ram = ram?;
    if out.0.saturating_mul(out.1) <= native_px || weight <= ram {
        return None;
    }
    let gb = |b: usize| b as f64 / (1u64 << 30) as f64;
    Some(format!(
        "exporting at {} × {} needs about {:.0} GB of memory, more than this computer has ({:.0} GB); choose a smaller size",
        out.0,
        out.1,
        gb(weight).ceil(),
        gb(ram)
    ))
}

/// Working memory of rendering a photo of `full_px` pixels (long edge `long`) from source level
/// `level` into `out_px` output pixels: the decoded source (linear RGB f32, 12 B/px) plus the
/// pipeline's planes and the encoded output (~36 B per output pixel). Measured: a 24 MP export
/// peaks at ~1.2 GB, one at 2048 px from the 2560 px preview at ~150 MB.
pub(super) fn render_weight(full_px: usize, long: usize, level: crate::media::SourceLevel, out_px: usize) -> usize {
    let edge = level.max_edge().min(long.max(1));
    let scale = edge as f64 / long.max(1) as f64;
    let src_px = (full_px as f64 * scale * scale).min(usize::MAX as f64 / 64.0) as usize;
    src_px.saturating_mul(12).saturating_add(out_px.saturating_mul(36))
}

/// Read a video without trusting a possibly stale catalog size or allowing growth to extend the
/// allocation. Byte-returning exports check platform capacity and known physical RAM.
fn read_video_original(path: &str) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let before = file.metadata().map_err(|e| format!("{path}: {e}"))?;
    let size = before.len();
    crate::files::check_buffered_original_size(size).map_err(|e| format!("{path}: {e}"))?;
    let len = usize::try_from(size).map_err(|_| format!("{path}: original is too large for this platform"))?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|e| format!("{path}: can't allocate original: {e}"))?;
    bytes.resize(len, 0);
    file.read_exact(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    let after = file.metadata().map_err(|e| format!("{path}: {e}"))?;
    // Read it again and compare in chunks: the size and mtime can be unchanged while the bytes
    // are not (rewritten in place), and this avoids a second full copy.
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    let mut buf = vec![0u8; 1 << 16];
    let mut at = 0usize;
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("{path}: {e}"))?;
        if n == 0 {
            break;
        }
        let expected = bytes.get(at..at.saturating_add(n));
        if expected != Some(buf.get(..n).unwrap_or(&[])) {
            return Err(format!("{path}: original changed during export; retry when the file is no longer being written"));
        }
        at = at.saturating_add(n);
    }
    if at != len
        || after.len() != size
        || after.modified().map_err(|e| format!("{path}: {e}"))? != before.modified().map_err(|e| format!("{path}: {e}"))?
    {
        return Err(format!("{path}: original changed during export; retry when the file is no longer being written"));
    }
    Ok(bytes)
}

/// Working memory the spots of `s` add to rendering photo `p` at `out` pixels: the copies of what
/// they read from the image before any of them ran ([`lightcraft_pipeline::spots::snapshot_bytes`]).
fn spot_snapshot_bytes(p: &lightcraft_catalog::Photo, s: &lightcraft_develop::DevelopSettings, apply_crop: bool, out: (usize, usize)) -> usize {
    if s.spots.is_empty() {
        return 0;
    }
    let frame =
        lightcraft_pipeline::geometry::Frame::with_lens(p.width.max(1) as usize, p.height.max(1) as usize, s, apply_crop, p.embedded_lens.as_deref());
    lightcraft_pipeline::spots::snapshot_bytes(&s.spots, &frame, out.0, out.1, frame.px_per_long(out.0))
}

impl PreparedExport {
    /// Run the prepared export: the encoded bytes to write, or (for a video in a rendered
    /// format) the reason the batch leaves it out.
    pub fn run(self) -> Result<Ran, String> {
        let _held = crate::memory::export_gate().acquire(self.weight);
        self.run_with_copy(false)
    }

    pub(super) fn run_with_copy(self, streaming: bool) -> Result<Ran, String> {
        let file_name = self.file_name;
        match self.work {
            Work::Skip(why) => Ok(Ran::Skipped(why)),
            Work::Render(w) => {
                let RenderWork { job, hdr_job, meta, opts, locations_unknown } = *w;
                let result = job.run();
                let r = result.rendered?;
                let gpu_fallback = result.gpu_fallback;
                let bytes = match hdr_job {
                    Some(hj) => {
                        let hr = hj.run().rendered?;
                        let hdr = hr.deep.ok_or("the HDR render has no float samples")?;
                        encode_gain_map_jpeg(&r.image, &hdr, &opts, meta.as_ref())?
                    }
                    None => encode_rendered(&r, &opts, meta.as_ref())?,
                };
                Ok(Ran::Exported(Exported {
                    file_name,
                    bytes,
                    width: r.image.width,
                    height: r.image.height,
                    sidecars: Vec::new(),
                    gpu_fallback,
                    location_removed: locations_unknown.map(str::to_string),
                }))
            }
            Work::File { path, read, packet, dng, quality, lossy_edge, label, size, remove_location, locations_unknown, video_size } => {
                let video = video_size.is_some();
                if video && streaming {
                    return Ok(Ran::Original {
                        exported: Exported {
                            file_name,
                            bytes: Vec::new(),
                            width: size.0,
                            height: size.1,
                            sidecars: vec![("xmp", packet.into_bytes())],
                            gpu_fallback: None,
                            location_removed: locations_unknown.map(str::to_string),
                        },
                        source: path,
                        remove_location,
                    });
                }
                let bytes = match &read {
                    Some(r) => {
                        if let Some(size) = video_size {
                            crate::files::check_buffered_original_size(size).map_err(|e| format!("{label}: {e}"))?;
                        }
                        let bytes = r(&path)?;
                        if video {
                            crate::files::check_buffered_original_size(bytes.len() as u64).map_err(|e| format!("{label}: {e}"))?;
                        }
                        bytes
                    }
                    None if video => read_video_original(&path)?,
                    None => std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?,
                };
                let Some(dng) = dng else {
                    // the file is copied byte for byte: refuse rather than leak a location it embeds
                    if remove_location {
                        let why = locations_unknown.map(|w| format!(" ({w})")).unwrap_or_default();
                        if video {
                            lightcraft_meta::verify_video_location_absent(&bytes).map_err(|e| format!("{label}: {e}"))?;
                        }
                        let metadata = lightcraft_meta::try_extract(&bytes)
                            .map_err(|e| format!("{label}: can't verify location metadata in this original file{why}: {e}"))?;
                        let unverifiable = |what: &str| format!("{label}: can't verify location metadata in this original file{why}: {what}");
                        let mut xmp_has_location = false;
                        if !bytes.starts_with(b"8BPS") {
                            let embedded = lightcraft_meta::embedded(&bytes);
                            let check_packet = |xmp: &str, what: &str| -> Result<bool, String> {
                                let packet =
                                    lightcraft_meta::parse_xmp_inventory(xmp).map_err(|e| unverifiable(&format!("malformed {what}: {e}")))?;
                                // A packet whose flattened property map a size limit cut short could hide
                                // a location behind unrelated keys, so it cannot prove absence.
                                if packet.properties_truncated {
                                    return Err(unverifiable(&format!("the {what} property inventory exceeds the size limit")));
                                }
                                if packet.extended_xmp_guid().is_some_and(|guid| embedded.xmp_extended_guid.as_deref() != Some(guid)) {
                                    return Err(unverifiable(
                                        "the XMP announces Extended XMP that the file doesn't hold in full under the same GUID",
                                    ));
                                }
                                Ok(packet.has_location_metadata())
                            };
                            if let Some(xmp) = embedded.xmp.as_deref() {
                                xmp_has_location = check_packet(xmp, "embedded XMP")?;
                            }
                            // JPEG Extended XMP continues the main packet in further APP1 segments and can
                            // hold GPS or a place on its own.
                            if let Some(extended) = embedded.xmp_extended.as_deref() {
                                xmp_has_location |= check_packet(extended, "Extended XMP")?;
                            }
                        }
                        let embeds_place_name =
                            [metadata.sublocation.as_deref(), metadata.city.as_deref(), metadata.state.as_deref(), metadata.country.as_deref()]
                                .into_iter()
                                .flatten()
                                .any(|value| !value.trim().is_empty());
                        if metadata.gps.is_some() || embeds_place_name || xmp_has_location || lightcraft_meta::embeds_location(&bytes) {
                            let instead = if lightcraft_raw::probe(&bytes).is_some() { "JPEG, TIFF or DNG" } else { "JPEG or TIFF" };
                            return Err(format!(
                                "{label}: can't remove the location from this original file{why}: it contains GPS, place names, or other XMP location metadata, or its location metadata could not be fully checked; export as {instead} instead"
                            ));
                        }
                    }
                    return Ok(Ran::Exported(Exported {
                        file_name,
                        bytes,
                        width: size.0,
                        height: size.1,
                        sidecars: vec![("xmp", packet.into_bytes())],
                        gpu_fallback: None,
                        location_removed: locations_unknown.map(str::to_string),
                    }));
                };
                if lightcraft_raw::probe(&bytes).is_none() {
                    return Err(format!("{label}: DNG export needs a raw photo"));
                }
                let mut raw = lightcraft_raw::decode(&bytes).map_err(|e| format!("{label}: {e}"))?;
                crate::camera_preview::with_starting_colour(&mut raw, &bytes);
                drop(bytes);
                let compression = match dng {
                    DngCompression::Lossless => lightcraft_raw::DngCompression::Lj92 { tile: 256 },
                    DngCompression::Deflate => lightcraft_raw::DngCompression::Deflate { tile: 256, half: false },
                    DngCompression::Uncompressed => lightcraft_raw::DngCompression::Uncompressed,
                    DngCompression::Lossy => {
                        lightcraft_raw::DngCompression::LossyJpeg { tile: 256, quality: quality.clamp(1, 100), long_edge: lossy_edge }
                    }
                };
                let (bytes, (width, height)) = lightcraft_raw::write_dng_with_size(
                    &raw,
                    &lightcraft_raw::DngWriteOptions { xmp: Some(packet), compression, ..Default::default() },
                )
                .map_err(|e| e.to_string())?;
                Ok(Ran::Exported(Exported {
                    file_name,
                    bytes,
                    width,
                    height,
                    sidecars: Vec::new(),
                    gpu_fallback: None,
                    location_removed: locations_unknown.map(str::to_string),
                }))
            }
        }
    }
}

/// How an exported DNG stores its raw data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DngCompression {
    /// Lossless JPEG (the usual DNG compression).
    #[default]
    Lossless,
    /// Deflate (zip) tiles with prediction.
    Deflate,
    Uncompressed,
    /// Lossy DNG: demosaiced linear data as JPEG tiles at the export quality, scaled to the resize
    /// setting when there is one (Lightroom's "Use Lossy Compression").
    Lossy,
}

/// The destination of a batch: a folder (with `ExportOptions::subfolder` and the conflict policy
/// applied to each file together with its sidecars; with [`DestinationMode::SameAsOriginal`] each
/// photo's own folder instead of `dir`), or one exact file path (single photo; an ordinary file
/// already there is replaced). Either way a catalogued original (or its sidecar)
/// is never written over: see [`crate::originals`].
#[derive(Clone, Debug, Default)]
pub struct Destination {
    pub dir: String,
    pub exact: Option<String>,
}

/// What happens after an export has written its files (Lightroom's Post-Processing): nothing, or
/// adding them to Apple Photos ([`ExportOptions::add_to_photos`]). Made by
/// [`crate::Session::after_export`] before the export starts, so an export asking for something
/// this session can't do fails before writing anything; for Photos it holds the import slot
/// (a [`crate::apple_photos::Reservation`]) until the files are handed over, and frees it when
/// dropped unused (the export failed or never ran). `Send`: a background export takes it to its
/// worker.
#[derive(Default)]
pub struct AfterExport {
    #[cfg(not(target_arch = "wasm32"))]
    apple_photos: Option<crate::apple_photos::Reservation>,
}

impl AfterExport {
    /// Add the files to Apple Photos with `runner`, into `album` when it isn't blank, reserving
    /// the import slot of `imports` now. (Front ends get this from
    /// [`crate::Session::after_export`], which checks the platform first.)
    #[cfg(not(target_arch = "wasm32"))]
    pub fn apple_photos(runner: crate::apple_photos::Runner, album: &str, imports: &crate::apple_photos::Imports) -> Result<Self, String> {
        Ok(Self { apple_photos: Some(imports.reserve(runner, album)?) })
    }

    /// Nothing to do.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn is_none(&self) -> bool {
        self.apple_photos.is_none()
    }

    /// Nothing to do.
    #[cfg(target_arch = "wasm32")]
    pub fn is_none(&self) -> bool {
        true
    }

    /// Do it now for an export's per-photo results ([`run_batch`]'s: only the files written
    /// count), waiting for Photos: for a worker thread (the app's background export) or a caller
    /// without a window (MCP, lightcraft-cli). `None` when there was nothing to do, else the
    /// outcome to report as the export's `applePhotos`: the finished job (`{job, running: false,
    /// requested, album}` with `{imported, ids, warning?}`, `{error}`, or `{skipped}` when the
    /// export was cancelled or wrote nothing). Never fails the export: its files are written
    /// either way.
    pub fn run(self, files: &[serde_json::Value], cancelled: bool) -> Option<serde_json::Value> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = self.apple_photos {
            return Some(r.run(files, cancelled));
        }
        let _ = (files, cancelled);
        None
    }

    /// Like [`AfterExport::run`], without waiting: Photos works on a worker thread and the
    /// outcome is the running job (`{job, running: true, requested, album}`; its result comes
    /// from `export.photosImports`, and the desktop app announces it). For a caller on the UI
    /// thread, which must not wait minutes for Photos.
    pub fn start(self, files: &[serde_json::Value]) -> Option<serde_json::Value> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = self.apple_photos {
            return Some(r.start(files));
        }
        let _ = files;
        None
    }

    /// [`AfterExport::start`] where the session answers on a UI thread
    /// ([`crate::Session::apple_photos_background`]), else [`AfterExport::run`].
    pub fn finish(self, s: &crate::Session, files: &[serde_json::Value]) -> Option<serde_json::Value> {
        #[cfg(not(target_arch = "wasm32"))]
        if s.apple_photos_background {
            return self.start(files);
        }
        let _ = s;
        self.run(files, false)
    }
}

impl crate::Session {
    /// What an export with `o` does after writing its files; an error, before anything is written,
    /// when it asks for Apple Photos and this platform or session has no way to reach it, or
    /// another import is reserved or running. For Photos the import slot is reserved from now on.
    pub fn after_export(&self, o: &ExportOptions) -> Result<AfterExport, String> {
        if !o.add_to_photos {
            return Ok(AfterExport::default());
        }
        if let Some(why) = apple_photos_unsupported() {
            return Err(why.into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let runner = self.apple_photos.clone().ok_or_else(|| crate::apple_photos::unavailable().to_string())?;
            let mut after = AfterExport::apple_photos(runner, &o.photos_album, &self.apple_photos_imports)?;
            after.apple_photos = after.apple_photos.map(|r| r.shown_in(self.activity.clone()));
            Ok(after)
        }
        #[cfg(target_arch = "wasm32")]
        Err("Apple Photos is only available on macOS".into())
    }
}

/// Export `ids` in order ([`prepare_batch`] + [`run_batch`]), stopping at the first error.
pub fn export_batch(
    session: &mut crate::Session,
    ids: &[lightcraft_catalog::PhotoId],
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: super::Disk<'_>,
) -> Result<Vec<serde_json::Value>, String> {
    let items = prepare_batch(session, ids, o)?;
    run_batch(items, o, to, write, disk, true, &mut |_, _| true)
}
