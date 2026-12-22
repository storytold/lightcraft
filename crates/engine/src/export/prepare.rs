use super::batch::run_batch;
use super::encoding::{encode_gain_map_with_quality, encode_rendered_with_quality, export_metadata, removes_location};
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
    /// The JPEG quality a file-size limit (`limitKb`) settled on: found by a search up to the requested
    /// quality for the highest whose file fits. The search assumes the size grows with the quality, so
    /// the result can be slightly below the true highest. None without a limit.
    pub limit_quality: Option<u8>,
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
    prepare_export(session, id, o, seq)?.run()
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
    /// Deterministic CPU working memory checked by the hard RAM refusal, kept for tests of the
    /// production preparation path.
    #[cfg(test)]
    pub(super) refusal_weight: usize,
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
        /// It must because the saved locations aren't all known: why, and what to do (said when
        /// the original is refused, and in the result).
        locations_unknown: Option<&'static str>,
        label: String,
        size: (usize, usize),
    },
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
    let photo_dims = (p.width.max(1) as usize, p.height.max(1) as usize);
    let raw_active_dims = p.raw_active_size.map(|(width, height)| (width as usize, height as usize));
    let raw_denoise_supported = p.raw_denoise_supported;
    let photo_file_size = p.file_size;
    #[cfg(test)]
    let refusal_weight;
    let (work, weight) = if o.format.is_rendered() {
        let (w, h) = output_size(p, o);
        let (nw, nh) = lightcraft_pipeline::native_output_size(p.width.max(1) as usize, p.height.max(1) as usize, &p.develop);
        let native_px = (nw.round().max(1.0) * nh.round().max(1.0)) as usize;
        let label = p.file_name.clone();
        let meta = export_metadata(p, &session.catalog, o);
        let mut opts = o.clone();
        if let Some(wm) = &mut opts.watermark {
            wm.expand_text(p, opts.rights.as_deref());
        }
        let gain_map = o.hdr_output() && o.format == ExportFormat::Jpeg;
        let mut job = session.export_job(id, w, h, o.effective_space(), o.effective_depth())?;
        job.request.exact_size = true;
        job.key ^= 0x86e2_fadc_0917_b435;
        let denoise_charge = job.source.denoise_charge_for(raw_active_dims, photo_file_size, raw_denoise_supported);
        let denoise_images = if denoise_charge == crate::media::DenoiseCharge::None {
            0
        } else {
            session.catalog.photo(id).map_or(0, |p| denoise_extra_images(p, true))
        };
        let requested_gpu = charge_gpu_upload(o.effective_depth(), &job.settings.spots);
        let spot_copies = session.catalog.photo(id).map_or(0, |p| spot_snapshot_bytes(p, &job.settings, job.request.apply_crop, (w, h)));
        let out_px = w.saturating_mul(h);
        let src_px = source_px(full_px, long, job.level);
        // A make recipe already carries the source grid it was created from; only a ready
        // correction needs a fresh dimensions check against the prepared source.
        let source_dims = match job.ai_defringe.as_ref() {
            Some(crate::aidefringe::ForRender::Make(..)) => job.ai_defringe.as_ref().map(|render| render.grid_dimensions()),
            Some(crate::aidefringe::ForRender::Ready(..)) => job.source.expected_dimensions(photo_dims, photo_file_size),
            None => None,
        };
        let defringe_bytes = defringe_weight(src_px, out_px, defringe_work(job.ai_defringe.as_ref(), source_dims));
        let extras = export_weight_extras(src_px, out_px, gain_map, o.effective_depth(), denoise_images);
        let denoise_bytes = if denoise_images > 0 { src_px.saturating_mul(12).saturating_mul(denoise_images) } else { 0 };
        let admission_only = if denoise_charge == crate::media::DenoiseCharge::Uncertain { denoise_bytes } else { 0 };
        let gpu_allowance = if requested_gpu {
            let native_long = long.max(1) as f64;
            let px_per_long = w.max(h) as f64;
            gpu_weight(src_px, out_px, &job.settings, o.effective_depth(), px_per_long, native_long)
        } else {
            0
        };
        // The hard RAM check counts the CPU path only: GPU buffers are best-effort and fall back
        // to the CPU on failure, while the export gate reserves the GPU allowance separately.
        // Uncertain denoise bytes (legacy pending make with no cached support or active dims,
        // or header-only product trust) are admission-only because that render can fall back
        // plain; deterministic twin/mix bytes stay in the hard refusal.
        let weights = rendered_export_weights(
            render_weight(full_px, long, job.level, out_px),
            spot_copies,
            extras,
            defringe_bytes,
            gpu_allowance,
            admission_only,
        );
        let ram = crate::memory::total_ram();
        if let Some(why) = too_big_for_memory((w, h), native_px, weights.refusal(), ram) {
            return Err(format!("{label}: {why}"));
        }
        let actual_cpu = weights.refusal();
        let gpu_policy = requested_gpu && gpu_within_ram(actual_cpu, actual_cpu.saturating_add(gpu_allowance), ram);
        job.gpu_policy = Some(gpu_policy);
        let weight = if gpu_policy { weights.reserved() } else { weights.cpu() };
        #[cfg(test)]
        {
            refusal_weight = weights.refusal();
        }
        let hdr_job = if gain_map { Some(session.hdr_export_job(&job)) } else { None };
        (Work::Render(Box::new(RenderWork { job, hdr_job, meta, opts, locations_unknown })), weight)
    } else {
        let lightcraft_catalog::Source::File { path } = &p.source else {
            return Err(format!("{} is a generated demo photo: it has no original file to export", p.file_name));
        };
        let dng = (o.format == ExportFormat::Dng).then_some(o.dng_compression);
        // the file's bytes; a DNG also decodes the raw data (16-bit samples) and writes it again
        let weight = (p.file_size as usize).saturating_add(if dng.is_some() { full_px.saturating_mul(6) } else { 0 });
        let work = Work::File {
            path: path.clone(),
            read: session.media.file_bytes.clone(),
            packet: crate::sidecar::with_look(
                crate::sidecar::sidecar_packet_with(p, &session.catalog, removes_location(p, &session.catalog, o), o.rights.as_deref(), o.metadata),
                crate::profile_refs::sidecar_look(&p.develop, &session.lut_profiles).as_ref(),
            ),
            dng,
            quality: o.quality,
            lossy_edge: o.resize.is_some().then(|| {
                let (w, h) = output_size(p, o);
                u32::try_from(w.max(h)).unwrap_or(u32::MAX)
            }),
            remove_location: removes_location(p, &session.catalog, o),
            locations_unknown,
            label: p.file_name.clone(),
            size: (p.width as usize, p.height as usize),
        };
        #[cfg(test)]
        {
            refusal_weight = weight;
        }
        (work, weight)
    };
    Ok(PreparedExport {
        photo: id,
        file_name,
        source_dir,
        subfolder,
        work,
        guard,
        weight,
        #[cfg(test)]
        refusal_weight,
    })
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
/// can't be made on a computer with `ram` bytes, given its CPU-path working memory `weight`: an
/// export enlarged past the photo's size that needs more memory than the computer has would fail
/// to allocate, which ends the process rather than the export. Full-size and smaller exports, and
/// computers whose memory isn't known, are never refused. The provisional GPU allowance and
/// uncertain denoise twin/mix bytes (which can still render plain) are not part of this check:
/// the hard refusal covers the deterministic CPU path, while GPU buffers are best-effort and
/// fall back to the CPU on failure.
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

/// Source-level pixels of a photo of `full_px` pixels (long edge `long`) at source level `level`:
/// how many pixels an export reads before it is resized to the output (12 B per pixel as RGB f32).
pub(super) fn source_px(full_px: usize, long: usize, level: crate::media::SourceLevel) -> usize {
    let edge = level.max_edge().min(long.max(1));
    let scale = edge as f64 / long.max(1) as f64;
    (full_px as f64 * scale * scale).min(usize::MAX as f64 / 64.0) as usize
}

/// Working memory of rendering a photo of `full_px` pixels (long edge `long`) from source level
/// `level` into `out_px` output pixels: the decoded source (linear RGB f32, 12 B/px) plus the
/// pipeline's planes and the encoded output (~36 B per output pixel). Measured: a 24 MP export
/// peaks at ~1.2 GB, one at 2048 px output from a preview-level source at ~150 MB.
pub(super) fn render_weight(full_px: usize, long: usize, level: crate::media::SourceLevel, out_px: usize) -> usize {
    source_px(full_px, long, level).saturating_mul(12).saturating_add(out_px.saturating_mul(36))
}

/// Source-sized pictures AI Denoise retains beside the plain source for a prepared export:
/// none when `source_has_denoised` is false; otherwise the denoised twin alone, plus the lazy
/// mix at a partial positive amount (`0 < amount < 1`). The twin is charged whenever the
/// prepared source holds one (a cached in-memory source can keep one with Detail hidden; a File
/// source attaches a plan only at a positive effective amount).
pub(super) fn denoise_extra_images(p: &lightcraft_catalog::Photo, source_has_denoised: bool) -> usize {
    if !source_has_denoised {
        0
    } else {
        let amount = p.develop.denoise_amount();
        if amount > 0.0 && amount < 1.0 { 2 } else { 1 }
    }
}

/// How much work AI Defringe adds to an export: none (including an empty ready correction that
/// changes no pixels), applying a ready correction, or making one from its source picture while
/// rendering. `grid_matches_source` selects the equal-grid clone path or the mismatched-grid path
/// that also accumulates gains in a `HashMap`; `source_pixels` is the export source's actual pixel
/// count when known (a smart preview can be smaller than the photo), and `changed_pixels` bounds
/// the ready map; `grid_pixels` sizes the make from the correction's source grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DefringeWork {
    None,
    Ready { grid_matches_source: bool, changed_pixels: usize, source_pixels: Option<usize> },
    Make { bytes_per_tile: usize, grid_matches_source: bool, source_pixels: Option<usize>, grid_pixels: usize },
}

/// Classify the export's AI Defringe work from the same `RenderJob::ai_defringe` the render uses.
/// A ready correction with no changed pixels or a non-positive/NaN amount makes `Correction::apply`
/// return the source unchanged, so it adds no copy or gain workspace.
pub(super) fn defringe_work(ai_defringe: Option<&crate::aidefringe::ForRender>, source_dims: Option<(usize, usize)>) -> DefringeWork {
    match ai_defringe {
        None => DefringeWork::None,
        Some(render) => {
            let grid = render.grid_dimensions();
            let grid_matches_source = source_dims == Some(grid);
            let source_pixels = source_dims.map(|(w, h)| w.saturating_mul(h));
            match render {
                crate::aidefringe::ForRender::Ready(correction, amount) if correction.changed() == 0 || amount.is_nan() || *amount <= 0.0 => {
                    DefringeWork::None
                }
                crate::aidefringe::ForRender::Ready(correction, _) => {
                    DefringeWork::Ready { grid_matches_source, changed_pixels: correction.changed(), source_pixels }
                }
                crate::aidefringe::ForRender::Make(..) => DefringeWork::Make {
                    bytes_per_tile: render.make_tile_bytes().unwrap_or(0),
                    grid_matches_source,
                    source_pixels,
                    grid_pixels: grid.0.saturating_mul(grid.1),
                },
            }
        }
    }
}

/// Working memory `Correction::apply` adds beside the source for a non-empty correction: it
/// clones the source-level RGB f32 picture (12 B/px), and when its grid differs from the source
/// size it also accumulates gains in a `HashMap` keyed by source pixel (up to about 32 B per
/// changed correction pixel, bounded by the source pixel count). `changed_pixels` is `None` for a
/// correction not made yet, which charges the worst case.
fn defringe_apply_bytes(src_px: usize, grid_matches_source: bool, changed_pixels: Option<usize>) -> usize {
    if src_px == 0 {
        return 0;
    }
    let clone_bytes = src_px.saturating_mul(12);
    if grid_matches_source {
        return clone_bytes;
    }
    let workspace_pixels = match changed_pixels {
        Some(changed_pixels) => changed_pixels.min(src_px),
        None => src_px,
    };
    clone_bytes.saturating_add(workspace_pixels.saturating_mul(32))
}

/// Working memory AI Defringe adds to an export beyond [`render_weight`]: a ready correction
/// clones the source-level picture and, only when its grid differs from the export source,
/// accumulates gains by source pixel (up to about 32 B/px more). Making one first decodes its
/// source picture (the full original, or the smart preview used offline/unreadable), holds the
/// Defringe-stage picture and working copies (about 96 B per source pixel) and 32 concurrent model
/// tiles; its buffers are dropped before the corrected source clone is made, and the pipeline's
/// output-sized working set is not allocated during the make, so the return value raises the
/// larger of the make phase and the apply phase to its peak.
pub(super) fn defringe_weight(src_px: usize, out_px: usize, work: DefringeWork) -> usize {
    match work {
        DefringeWork::None => 0,
        DefringeWork::Ready { grid_matches_source, changed_pixels, source_pixels } => {
            defringe_apply_bytes(source_pixels.unwrap_or(src_px), grid_matches_source, Some(changed_pixels))
        }
        DefringeWork::Make { bytes_per_tile, grid_matches_source, source_pixels, grid_pixels } => {
            if grid_pixels == 0 {
                0
            } else {
                let make_bytes = grid_pixels.saturating_mul(96).saturating_add(32usize.saturating_mul(bytes_per_tile));
                let apply_bytes = defringe_apply_bytes(source_pixels.unwrap_or(src_px), grid_matches_source, None);
                let pipeline_out = out_px.saturating_mul(36);
                make_bytes.saturating_sub(pipeline_out).max(apply_bytes)
            }
        }
    }
}

/// Whether this export's weight must reserve GPU working memory. The decision is fixed at
/// preparation and stored on the export's render jobs, so a queued export follows the same GPU
/// policy its reservation counted even if the preference changes before it runs.
/// Same first checks as `lightcraft_gpu::run`: the device is enabled (not merely initialized —
/// `ready()` is true when `LIGHTCRAFT_GPU=0`), the depth is one the kernels write
/// (U8 / F32Hdr, export always uses `proof: None` and `Overlay::None`), and no content-aware
/// Fill spot is present — those return `NotTried` before the upload. wasm32 has no GPU path, so
/// it never charges there. It does not test whether a device is available, so a GPU-less
/// machine can still be conservatively charged.
pub(super) fn charge_gpu_upload(depth: lightcraft_pipeline::OutputDepth, spots: &[lightcraft_develop::Spot]) -> bool {
    !cfg!(target_arch = "wasm32")
        && lightcraft_gpu::enabled()
        && lightcraft_gpu::handles(depth, false, lightcraft_pipeline::Overlay::None)
        && !spots.iter().any(|sp| sp.mode == lightcraft_develop::SpotMode::Fill)
}

/// Working memory a GPU render adds on top of the CPU estimate. The source upload keeps the
/// GPU buffer and the host RGB-word copy (12 B/src each), while the output-sized buffers beyond
/// the base sampler/linear/output set (which `render_weight`'s 36 B/out covers) include the
/// active spatial planes, masks alpha/combine buffers (and chromaticity copied in), blur
/// workspace, the texture+sharpen combined copy, deep-output readback, and the device buffer
/// pool allowance (budget / 8).
pub(super) fn gpu_weight(
    src_px: usize,
    out_px: usize,
    settings: &lightcraft_develop::DevelopSettings,
    depth: lightcraft_pipeline::OutputDepth,
    px_per_long: f64,
    native_long: f64,
) -> usize {
    if src_px == 0 || out_px == 0 {
        return 0;
    }
    let sigmas = lightcraft_pipeline::local::plane_sigmas(settings, px_per_long, native_long, lightcraft_pipeline::Quality::Full, false);
    let mut planes = 1usize; // log_l / base luminance plane
    for active in [sigmas.base.is_some(), sigmas.clarity.is_some(), sigmas.texture.is_some(), sigmas.sharpen.is_some(), sigmas.dark.is_some()] {
        if active {
            planes += 1;
        }
    }
    if sigmas.chroma.is_some() {
        planes += 3; // blurred chromaticity keeps three channels
    }
    let mut bytes = src_px.saturating_mul(24);
    bytes = bytes.saturating_add(out_px.saturating_mul(planes.saturating_mul(4)));
    if sigmas.texture.is_some() && sigmas.sharpen.is_some() {
        bytes = bytes.saturating_add(out_px.saturating_mul(8)); // combined texture+sharpen copy
    }
    let masks = settings.masks.iter().filter(|mask| mask.visible && !mask.components.is_empty()).count();
    if masks > 0 {
        // every visible mask's alpha plane plus the combine plane
        bytes = bytes.saturating_add(out_px.saturating_mul(masks.saturating_add(1).saturating_mul(4)));
        if sigmas.chroma.is_some() {
            bytes = bytes.saturating_add(out_px.saturating_mul(12)); // chromaticity copied into the alpha buffer
        }
    }
    bytes = bytes.saturating_add(out_px.saturating_mul(12)); // Gaussian/guided filter temporaries
    if depth != lightcraft_pipeline::OutputDepth::U8 {
        bytes = bytes.saturating_add(out_px.saturating_mul(16)); // deep output + readback
    }
    bytes.saturating_add(crate::memory::budget() / 8)
}

/// Working-memory figures of a rendered export: the CPU path plus uncertain denoise bytes
/// reserved at the export gate, the full reservation (CPU plus GPU allowance) held from the
/// export gate, and the deterministic CPU figure checked by the hard RAM refusal and GPU policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ExportWeights {
    cpu: usize,
    reserved: usize,
    refusal: usize,
}

impl ExportWeights {
    /// Working memory the CPU path allocates for the export gate, including uncertain denoise
    /// bytes reserved against queued batches.
    pub(super) fn cpu(&self) -> usize {
        self.cpu
    }

    /// Working memory held from the export gate, including the GPU allowance when active.
    pub(super) fn reserved(&self) -> usize {
        self.reserved
    }

    /// Deterministic CPU working memory the hard RAM refusal and GPU-policy check use (excluding
    /// uncertain denoise bytes that may render plain).
    pub(super) fn refusal(&self) -> usize {
        self.refusal
    }
}

/// Combine a rendered export's CPU terms with the GPU allowance (0 when the GPU policy is off).
/// `admission_only` bytes stay in the export gate reservation but are left out of the
/// deterministic CPU figure used by the hard RAM refusal and GPU-policy check, because an
/// uncertain pending/legacy denoise twin can render plain.
pub(super) fn rendered_export_weights(
    render_bytes: usize,
    spot_copies: usize,
    extras_without_gpu: usize,
    defringe_bytes: usize,
    gpu_allowance: usize,
    admission_only: usize,
) -> ExportWeights {
    let cpu = render_bytes.saturating_add(spot_copies).saturating_add(extras_without_gpu).saturating_add(defringe_bytes);
    let reserved = cpu.saturating_add(gpu_allowance);
    let refusal = cpu.saturating_sub(admission_only);
    ExportWeights { cpu, reserved, refusal }
}

/// Whether the GPU may run an export that fits the CPU path but whose GPU allowance pushes the
/// combined reservation over known RAM: such an export stays on the CPU so a shared-memory GPU
/// allocation cannot exhaust RAM before a recoverable fallback. Unknown RAM and the CPU path
/// already exceeding RAM keep the GPU policy unchanged.
pub(super) fn gpu_within_ram(cpu_weight: usize, reserved_weight: usize, ram: Option<usize>) -> bool {
    match ram {
        Some(ram) => cpu_weight > ram || reserved_weight <= ram,
        None => true,
    }
}

/// Working memory [`render_weight`] does not count for this export: a gain-map JPEG runs a
/// second full HDR render after the SDR render released its working planes, keeping the SDR
/// Rgba8 picture (4 B/out), the HDR render's own Rgba8 picture (4 B/out) and its float samples
/// (12 B/out), a high-bit-depth file keeps float/16-bit samples beside the 8-bit image, and AI
/// Denoise holds the denoised picture and, at a partial amount, its mix with the plain one at
/// source size. Gain-map and depth terms are sized by `out_px`; denoise by `src_px` and only
/// when [`denoise_extra_images`] says that path runs. GPU buffers are sized separately by
/// [`gpu_weight`], and AI Defringe by [`defringe_weight`].
pub(super) fn export_weight_extras(
    src_px: usize,
    out_px: usize,
    gain_map: bool,
    depth: lightcraft_pipeline::OutputDepth,
    denoise_images: usize,
) -> usize {
    let mut extra = 0usize;
    if gain_map {
        // The base render estimate covers one render's working set; the second HDR render
        // reuses it, adding the retained SDR Rgba8 image (4 B/out), the HDR render's own
        // Rgba8 image (4 B/out) and its float samples (12 B/out).
        extra = extra.saturating_add(out_px.saturating_mul(20));
    }
    match depth {
        lightcraft_pipeline::OutputDepth::U8 => {}
        lightcraft_pipeline::OutputDepth::U16 => extra = extra.saturating_add(out_px.saturating_mul(6)),
        _ => extra = extra.saturating_add(out_px.saturating_mul(12)), // F32Linear / F32Hdr
    }
    if denoise_images > 0 {
        // the denoised twin and, at partial strength, the lazy mix retained at source size
        extra = extra.saturating_add(src_px.saturating_mul(12).saturating_mul(denoise_images));
    }
    extra
}

#[cfg(test)]
impl PreparedExport {
    /// GPU policies on the main render job and any extra HDR render job, for tests; `None` for
    /// file copies.
    pub(super) fn gpu_policies_for_test(&self) -> Option<(Option<bool>, Vec<Option<bool>>)> {
        match &self.work {
            Work::Render(work) => Some((work.job.gpu_policy, work.hdr_job.iter().map(|job| job.gpu_policy).collect())),
            Work::File { .. } => None,
        }
    }

    /// Estimated working memory, for tests in other engine modules.
    pub(crate) fn weight_for_test(&self) -> usize {
        self.weight
    }

    /// Deterministic CPU working memory the hard refusal checks, for tests in other engine modules.
    pub(crate) fn refusal_weight_for_test(&self) -> usize {
        self.refusal_weight
    }

    /// Why an enlarged export would be refused for `ram`, using the hard-refusal weight this
    /// production preparation computed, for tests in other engine modules.
    pub(crate) fn hard_refusal_for_test(&self, out: (usize, usize), native_px: usize, ram: Option<usize>) -> Option<String> {
        too_big_for_memory(out, native_px, self.refusal_weight, ram)
    }
}

/// Issue #2965: exports that waited their turn are checked, when they start, against `now` (the library as it is
/// then: more photos may have been catalogued while they waited) and still against the library they were
/// prepared in, which a library switch while they waited may have closed. The guard is only ever widened.
pub fn refresh_guards(items: &mut [PreparedExport], mut now: crate::originals::OriginalGuard) {
    let mut before: Vec<&std::sync::Arc<crate::originals::OriginalGuard>> = Vec::new();
    for item in items.iter() {
        if !before.iter().any(|g| std::sync::Arc::ptr_eq(g, &item.guard)) {
            before.push(&item.guard);
        }
    }
    for g in before {
        now.include(g);
    }
    let now = std::sync::Arc::new(now);
    for item in items {
        item.guard = now.clone();
    }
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
    /// The finished pixels for a desktop clipboard. No encoded file, sidecar or metadata
    /// leaves the renderer. Run on a worker under the same memory limit as a file export.
    /// `None` as soon as `cancel` is set, including while waiting for the memory limit. The render
    /// itself has no way to stop, so one that has begun finishes on its own thread, holding its
    /// memory until then, and its pixels are dropped.
    pub fn clipboard_image(self, cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<Option<super::Rgba8>, String> {
        use std::sync::atomic::Ordering;
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let (tx, rx) = channel();
        let flag = cancel.clone();
        std::thread::Builder::new()
            .name("lc-clipboard-render".into())
            .spawn(move || {
                let _ = tx.send(self.render_clipboard(&flag));
            })
            .map_err(|e| format!("could not start the render: {e}"))?;
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(done) => return done,
                Err(RecvTimeoutError::Timeout) if cancel.load(Ordering::Relaxed) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("the clipboard render stopped unexpectedly".into()),
            }
        }
    }

    fn render_clipboard(self, cancel: &std::sync::atomic::AtomicBool) -> Result<Option<super::Rgba8>, String> {
        let Work::Render(work) = self.work else { return Err("only a rendered photo can be copied".into()) };
        let RenderWork { job, opts, .. } = *work;
        if opts.effective_depth() != OutputDepth::U8 || opts.effective_space() != super::OutputSpace::Srgb || opts.hdr_output() {
            return Err("the clipboard needs an 8-bit sRGB photo".into());
        }
        let Some(_held) = crate::memory::export_gate().acquire_unless(self.weight, cancel) else { return Ok(None) };
        crate::guard::catch("preparing a photo for the clipboard", || {
            let logo = opts
                .watermark
                .as_ref()
                .map(|wm| wm.image.trim())
                .filter(|path| !path.is_empty())
                .map(super::watermark::watermark_logo_checked)
                .transpose()?;
            let mut image = job.run().rendered?.image;
            super::encoding::finish_8bit_in_place(&mut image, &opts, logo.as_deref());
            Ok(Some(image))
        })?
    }

    pub fn run(self) -> Result<Exported, String> {
        let file_name = self.file_name;
        match self.work {
            Work::Render(w) => {
                let RenderWork { job, hdr_job, meta, opts, locations_unknown } = *w;
                let result = job.run();
                let crate::media::RenderResult { rendered, gpu_fallback, loaded, .. } = result;
                // The decoded source is not needed for encoding: drop it now so a batch on a
                // small machine does not hold source + pipeline output + encoder copies at once.
                drop(loaded);
                let r = rendered?;
                let (bytes, limit_quality) = match hdr_job {
                    Some(hj) => {
                        let hr = hj.run().rendered?;
                        let hdr = hr.deep.ok_or("the HDR render has no float samples")?;
                        encode_gain_map_with_quality(&r.image, &hdr, &opts, meta.as_ref())?
                    }
                    None => encode_rendered_with_quality(&r, &opts, meta.as_ref())?,
                };
                Ok(Exported {
                    file_name,
                    bytes,
                    width: r.image.width,
                    height: r.image.height,
                    sidecars: Vec::new(),
                    gpu_fallback,
                    location_removed: locations_unknown.map(str::to_string),
                    limit_quality,
                })
            }
            Work::File { path, read, packet, dng, quality, lossy_edge, label, size, remove_location, locations_unknown } => {
                let bytes = match &read {
                    Some(r) => r(&path)?,
                    None => std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?,
                };
                let Some(dng) = dng else {
                    // the file is copied byte for byte: refuse rather than leak a location it embeds
                    if remove_location {
                        let why = locations_unknown.map(|w| format!(" ({w})")).unwrap_or_default();
                        let metadata = lightcraft_meta::try_extract(&bytes)
                            .map_err(|e| format!("{label}: can't verify location metadata in this original file{why}: {e}"))?;
                        if !bytes.starts_with(b"8BPS") {
                            let embedded = lightcraft_meta::embedded(&bytes);
                            if let Some(xmp) = embedded.xmp.as_deref() {
                                lightcraft_meta::parse_xmp(xmp).map_err(|e| {
                                    format!("{label}: can't verify location metadata in this original file{why}: malformed embedded XMP: {e}")
                                })?;
                            }
                        }
                        let embeds_place_name =
                            [metadata.sublocation.as_deref(), metadata.city.as_deref(), metadata.state.as_deref(), metadata.country.as_deref()]
                                .into_iter()
                                .flatten()
                                .any(|value| !value.trim().is_empty());
                        if metadata.gps.is_some() || embeds_place_name || lightcraft_meta::embeds_location(&bytes) {
                            let instead = if lightcraft_raw::probe(&bytes).is_some() { "JPEG, TIFF or DNG" } else { "JPEG or TIFF" };
                            return Err(format!(
                                "{label}: can't remove the location from this original file{why}: it contains GPS or place names, or its location metadata could not be fully checked; export as {instead} instead"
                            ));
                        }
                    }
                    return Ok(Exported {
                        file_name,
                        bytes,
                        width: size.0,
                        height: size.1,
                        sidecars: vec![("xmp", packet.into_bytes())],
                        gpu_fallback: None,
                        location_removed: locations_unknown.map(str::to_string),
                        limit_quality: None,
                    });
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
                Ok(Exported {
                    file_name,
                    bytes,
                    width,
                    height,
                    sidecars: Vec::new(),
                    gpu_fallback: None,
                    location_removed: locations_unknown.map(str::to_string),
                    limit_quality: None,
                })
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
    /// What [`Self::after_export`] refuses other than another import holding Photos, checked without reserving
    /// the import: an export that waits its turn is refused when it is asked for if it could never add to Photos,
    /// and reserves the import only when it starts (issue #2965).
    pub fn check_after_export(&self, o: &ExportOptions) -> Result<(), String> {
        if !o.add_to_photos {
            return Ok(());
        }
        if let Some(why) = apple_photos_unsupported() {
            return Err(why.into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.apple_photos.as_ref().ok_or_else(|| crate::apple_photos::unavailable().to_string())?;
            crate::apple_photos::check_album(o.photos_album.trim())
        }
        #[cfg(target_arch = "wasm32")]
        Err("Apple Photos is only available on macOS".into())
    }

    /// What an export with `o` does after writing its files; an error, before anything is written,
    /// when it asks for Apple Photos and this platform or session has no way to reach it, or
    /// another import is reserved or running. For Photos the import slot is reserved from now on.
    pub fn after_export(&self, o: &ExportOptions) -> Result<AfterExport, String> {
        // one list of refusals for both: an export that waits its turn is refused for the same reasons
        self.check_after_export(o)?;
        if !o.add_to_photos {
            return Ok(AfterExport::default());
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
