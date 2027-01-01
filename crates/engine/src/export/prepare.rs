use super::batch::{PublishedBatch, run_batch_with_history};
use super::encoding::{encode_gain_map_with_quality, encode_rendered_with_quality, export_metadata, removes_location};
use super::options::{DestinationMode, ExportFormat};
use super::params::apple_photos_unsupported;
use super::place::Found;
use super::queue::KeptBatch;
use super::record::{KnownExports, MadeFrom};
use super::{ExportOptions, Metadata, OutputDepth};
use crate::sync::FileStamp;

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
    /// A Smart Preview supplied the pixels, or those of the HDR rendition.
    pub from_proxy: bool,
    /// A Smart Preview supplied the pixels for an export that could keep the original's transparency.
    pub transparency_warning: Option<&'static str>,
    /// A DNG of the raw data shows the photo darker than its original does under the same settings.
    pub exposure_warning: Option<&'static str>,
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
    pub(super) history: Option<super::HistoryExport>,
    pub file_name: String,
    /// The folder of the photo's original on disk ([`DestinationMode::SameAsOriginal`]); `None`
    /// for a demo photo or one in the browser's storage.
    pub source_dir: Option<String>,
    /// Relative folder prepared for this photo. Unknown tokens stay as typed.
    pub subfolder: String,
    /// The settings it is exported with, and its original's path: what is kept of it while it waits
    /// ([`super::queue`]). `None` for a photo that isn't in the library any more.
    pub(super) settings: Option<std::sync::Arc<lightcraft_develop::DevelopSettings>>,
    pub(super) original: Option<String>,
    work: Work,
    /// The library's originals, which [`run_batch`] never writes over (shared by a batch).
    pub(super) guard: std::sync::Arc<crate::originals::OriginalGuard>,
    /// Estimated working memory of [`Self::run`] (bytes), held from [`crate::memory::export_gate`]
    /// while it runs beside other photos of a batch.
    pub(super) weight: usize,
    /// What the files depend on, but for the files read when they are made ([`Self::made_from`]).
    recipe: lightcraft_preview::Hasher128,
    /// The library's exports so far (shared by a batch).
    pub(super) known: KnownExports,
    /// What Update found in the photo's place.
    pub(super) found: Option<Found>,
}

/// The extension of an original's sidecar.
pub(super) const XMP: &str = "xmp";

const SMART_PREVIEW_TRANSPARENCY: &str =
    "This export used a Smart Preview and may have lost transparency. Reconnect the original and export again to preserve transparency.";

const DNG_LOSES_OFFSET: &str = "With the imported camera profile this photo gets an exposure offset that a DNG cannot preserve: opened with that profile, the DNG looks darker than the original.";

struct RenderWork {
    job: crate::media::RenderJob,
    /// The HDR rendition of a gain map JPEG (`job` renders its SDR base).
    hdr_job: Option<crate::media::RenderJob>,
    /// How to decode the original, when `job` has its pixels from memory: they may be of an older file.
    original: Option<Box<crate::media::SourceRef>>,
    warn_on_proxy: bool,
    /// The export asks for alpha and the file can carry it (as charged to its weight): if the source
    /// has transparency, the render stays on the CPU (`develop_image` skips the GPU for it).
    keeps_alpha: bool,
    /// Why the export is refused if the decoded source turns out to have transparency that is kept:
    /// with its alpha planes it needs more memory than the computer has.
    alpha_refusal: Option<String>,
    meta: Option<Metadata>,
    opts: ExportOptions,
    /// The location is removed because the saved locations aren't all known: why (as in [`Work::File`]).
    locations_unknown: Option<&'static str>,
}

impl RenderWork {
    /// Decode the original, which is `now` on disk, when the pixels in memory were not read from it as it is. One that
    /// can't be reached is exported from them, or from its Smart Preview's file when they are of a Smart Preview: that
    /// can have been made again since they were read.
    fn follow_original(&mut self, now: Option<&FileStamp>) {
        let old = |job: &crate::media::RenderJob| {
            job.source.in_memory().is_some_and(|s| if now.is_some() { s.read_from.as_ref() != now } else { s.from_proxy })
        };
        if !(old(&self.job) || self.hdr_job.as_ref().is_some_and(old)) || (now.is_none() && !self.smart_previews().iter().any(|p| p.is_file())) {
            return;
        }
        if let Some(original) = self.original.take() {
            if let Some(hdr) = &mut self.hdr_job {
                hdr.source = (*original).clone();
            }
            self.job.source = *original;
        }
    }

    /// The Smart Preview files the photo can be read from, when it has its pixels from one.
    fn smart_previews(&self) -> Vec<std::path::PathBuf> {
        use crate::media::SourceRef;
        let preview = match self.original.as_deref().unwrap_or(&self.job.source) {
            SourceRef::Smart { path, .. } => Some(path),
            SourceRef::File { fallback, .. } => fallback.as_ref(),
            _ => None,
        };
        preview.map_or_else(Vec::new, |preview| preview.load_candidates().map(|(path, _)| path).collect())
    }

    /// Return the encoder with its rendered pixels so a batch can release its GPU slot.
    /// `before_develop` runs after the source is loaded and right before the develop step
    /// ([`crate::media::RenderJob::run_staged`]).
    fn render(
        self,
        file_name: String,
        before_develop: &mut dyn FnMut() -> Result<bool, String>,
    ) -> Result<impl FnOnce() -> Result<Exported, String> + use<>, String> {
        let RenderWork { mut job, hdr_job, original: _, warn_on_proxy, keeps_alpha: _, alpha_refusal, meta, opts, locations_unknown } = self;
        job.request.omit_deep_preview = hdr_job.is_none();
        let deep_only = job.request.deep_only();
        // A job with its source already loaded does not return it again in the result.
        let holds_proxy = |job: &crate::media::RenderJob| matches!(&job.source, crate::media::SourceRef::Loaded(s) if s.from_proxy);
        let loaded_proxy = holds_proxy(&job);
        let result = job.run_staged(&mut |transparent| match &alpha_refusal {
            Some(why) if transparent => Err(why.clone()),
            _ => before_develop(),
        });
        let r = result.rendered?;
        let used_proxy = loaded_proxy || result.loaded.as_ref().is_some_and(|s| s.from_proxy);
        let transparency_warning = (warn_on_proxy && used_proxy).then_some(SMART_PREVIEW_TRANSPARENCY);
        let gpu_fallback = result.gpu_fallback;
        let (width, height) = if deep_only {
            let deep = r.deep.as_ref().ok_or("the export render has no high-bit-depth samples")?;
            (deep.width, deep.height)
        } else {
            (r.image.width, r.image.height)
        };
        Ok(move || {
            let mut from_proxy = used_proxy;
            let (bytes, limit_quality) = match hdr_job {
                Some(hj) => {
                    // (it reads the original by itself, which may have become unreadable since)
                    from_proxy |= holds_proxy(&hj);
                    let result = hj.run();
                    from_proxy |= result.loaded.as_ref().is_some_and(|s| s.from_proxy);
                    let hr = result.rendered?;
                    let hdr = hr.deep.ok_or("the HDR render has no float samples")?;
                    encode_gain_map_with_quality(&r.image, &hdr, &opts, meta.as_ref())?
                }
                None => encode_rendered_with_quality(&r, &opts, meta.as_ref())?,
            };
            Ok(Exported {
                file_name,
                bytes,
                width,
                height,
                sidecars: Vec::new(),
                gpu_fallback,
                location_removed: locations_unknown.map(str::to_string),
                limit_quality,
                from_proxy,
                transparency_warning,
                exposure_warning: None,
            })
        })
    }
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
        /// The photo uses the Infrared camera look, which a DNG of the raw data can't hold.
        infrared: bool,
        /// The settings use the exposure offset of a camera that has one.
        offset: bool,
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
    /// The photo is not in the library any more (an undone import, say): nothing to export, and why.
    Missing(String),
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

/// Set up the export of photo `id` at 1-based position `seq` of a batch, as the catalog holds it. An edit in progress
/// on it stays open: files to be published are prepared with [`prepare_batch`], which commits it and looks at the
/// library's originals once.
pub fn prepare_export(
    session: &mut crate::Session,
    id: lightcraft_catalog::PhotoId,
    o: &ExportOptions,
    seq: usize,
) -> Result<PreparedExport, String> {
    let guard = std::sync::Arc::new(session.original_guard());
    let album_name = export_album_name(session);
    let shared = Shared { guard, known: session.known_exports(), now: None, album: album_name.as_deref() };
    prepare_guarded(session, id, o, seq, &shared, None)
}

/// [`prepare_export`] for an export that stays in memory and that nobody asked for: without the list of the library's
/// originals, which only a file written to disk is checked against, and never running a model to keep what it makes
/// in the library (a denoised picture, an AI Defringe correction).
pub(super) fn prepare_in_memory(session: &mut crate::Session, id: lightcraft_catalog::PhotoId, o: &ExportOptions) -> Result<PreparedExport, String> {
    let prepare = |session: &mut crate::Session| prepare_guarded(session, id, o, 1, &Shared::default(), None);
    let mut export = session.denoise_held_only(|session| session.aidefringe_held_only(prepare))?;
    // (nothing is written, so no History step has to be kept for it)
    export.history = None;
    if let Work::Render(r) = &mut export.work {
        std::iter::once(&mut r.job).chain(&mut r.hdr_job).try_for_each(|job| makes_nothing(session, id, job))?;
    }
    Ok(export)
}

/// `job` unable to make its denoised picture: whether it needs one only the file says, so a missing one is refused
/// when it runs. (Its AI Defringe correction was set up that way already.)
fn makes_nothing(session: &crate::Session, id: lightcraft_catalog::PhotoId, job: &mut crate::media::RenderJob) -> Result<(), String> {
    if let crate::media::SourceRef::File { denoise: Some((spec, _)), .. } = &mut job.source
        && spec.make.is_some()
    {
        spec.make = Some(session.denoise_without_making(id, &job.settings).ok_or(super::NOT_DENOISED)?);
    }
    Ok(())
}

/// [`prepare_export`] for each of `ids` in order (`{seq}` = position, from 1), after committing an edit in progress
/// on one of them; a batch that can't be prepared leaves it open. A photo of several that has gone from the library
/// fails on its own when the batch runs, like one that can't be read, and the others are exported.
pub fn prepare_batch(session: &mut crate::Session, ids: &[lightcraft_catalog::PhotoId], o: &ExportOptions) -> Result<Vec<PreparedExport>, String> {
    let album_name = export_album_name(session);
    // the whole batch goes to one dated folder: the time is read once
    let shared = Shared { now: super::place::local_now(), album: album_name.as_deref(), ..Shared::to_publish(session) };
    session.prepare_settled(ids, |session| {
        let some_exist = ids.iter().any(|id| session.catalog.photo(*id).is_some());
        ids.iter()
            .enumerate()
            .map(|(i, id)| {
                if some_exist && session.catalog.photo(*id).is_none() {
                    return Ok(PreparedExport::missing(*id, &shared));
                }
                prepare_guarded(session, *id, o, i + 1, &shared, None)
            })
            .collect()
    })
}

/// The photos of a batch kept in the library's `export-queue.json`, prepared to export them as they were queued: with
/// the settings they had then, whatever was edited since, under the names worked out then. Title, keywords and rating
/// are the catalog's as it is now. A photo that has left the library fails on its own when the batch runs, as in
/// [`prepare_batch`].
pub(super) fn prepare_kept(session: &mut crate::Session, batch: &KeptBatch) -> Result<Vec<PreparedExport>, String> {
    batch.destination().validate_count(batch.photos.len())?;
    let shared = Shared::to_publish(session);
    let ids: Vec<_> = batch.photos.iter().map(|k| k.photo).collect();
    session.prepare_settled(&ids, |session| {
        let prepare = |(i, kept): (usize, &super::queue::KeptPhoto)| {
            let now = session.catalog.photo(kept.photo).filter(|p| !p.deleted).map(|p| p.develop.clone());
            let (Some(now), Some(then)) = (now, &kept.settings) else {
                return Ok(PreparedExport::missing(kept.photo, &shared));
            };
            let queued = (now != *then).then_some(then);
            let mut item = prepare_guarded(session, kept.photo, &batch.options, i + 1, &shared, queued)?;
            item.file_name.clone_from(&kept.file_name);
            item.subfolder.clone_from(&kept.subfolder);
            item.source_dir.clone_from(&kept.source_dir);
            Ok(item)
        };
        batch.photos.iter().enumerate().map(prepare).collect()
    })
}

/// What the photos of a batch have in common: the library's originals and its exports so far, the time and the album's
/// name its folders take.
#[derive(Default)]
struct Shared<'a> {
    guard: std::sync::Arc<crate::originals::OriginalGuard>,
    /// (one for the batch, so that the library's record is read once)
    known: KnownExports,
    now: Option<chrono::NaiveDateTime>,
    album: Option<&'a str>,
}

impl Shared<'_> {
    /// Of a batch whose files are published, and recorded in the library that is open now.
    fn to_publish(session: &mut crate::Session) -> Self {
        session.open_export_record();
        Shared { guard: std::sync::Arc::new(session.original_guard()), known: session.known_exports(), ..Shared::default() }
    }
}

/// `queued`: the settings to export photo `id` with when they aren't its own now ([`prepare_kept`]).
fn prepare_guarded(
    session: &mut crate::Session,
    id: lightcraft_catalog::PhotoId,
    o: &ExportOptions,
    seq: usize,
    shared: &Shared<'_>,
    queued: Option<&std::sync::Arc<lightcraft_develop::DevelopSettings>>,
) -> Result<PreparedExport, String> {
    let p = session.catalog.photo(id).ok_or("no such photo")?;
    let as_queued = queued.map(|settings| super::queue::as_queued(p, settings));
    let p = as_queued.as_ref().unwrap_or(p);
    let settings = Some(p.develop.clone());
    let original = original_path(&p.source);
    let file_name = o.file_name_for(p, seq);
    let source_dir = original_folder(&p.source);
    let subfolder = o.subfolder_for(p, seq, shared.album, shared.now);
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
        // (HDR files are written without alpha: their transparent areas stay on white)
        let alpha = o.format.keeps_alpha() && !o.hdr_output();
        let alpha_file = can_carry_alpha(&p.format);
        let mut job = session.export_job_as(id, (w, h), o.effective_space(), o.effective_depth(), alpha, queued)?;
        job.request.exact_size = true;
        job.key ^= 0x86e2_fadc_0917_b435;
        let spot_copies = session.catalog.photo(id).map_or(0, |p| spot_snapshot_bytes(p, &job.settings, job.request.apply_crop, (w, h)));
        let weight = render_weight(full_px, long, job.level, w.saturating_mul(h)).saturating_add(spot_copies);
        // Whether the source has transparency is only known once it is decoded. So refuse here only what
        // the opaque render can't hold; the render refuses a source with transparency that needs too much.
        let ram = crate::memory::addressable_ram();
        if let Some(why) = too_big_for_memory((w, h), native_px, weight, ram) {
            return Err(format!("{label}: {why}"));
        }
        let with_alpha = weight.saturating_add(alpha_weight(full_px, long, job.level, w.saturating_mul(h)));
        let alpha_refusal = too_big_for_memory((w, h), native_px, with_alpha, ram).map(|why| format!("{label}: {why}"));
        // a file that can carry transparency, exported to a format that keeps it, is scheduled with its
        // alpha planes
        let weight = if alpha && alpha_file { with_alpha } else { weight };
        let hdr_job = if gain_map {
            let mut hdr = session.export_job_as(id, (w, h), o.effective_space(), OutputDepth::F32Hdr, false, queued)?;
            hdr.request.exact_size = true;
            hdr.key ^= 0x86e2_fadc_0917_b435;
            Some(hdr)
        } else {
            None
        };
        // (a queued look's job never has its pixels from memory: it reads the original as it is when it runs, for those
        // settings. There is nothing to follow, and the photo's own source would be for the settings it has now.)
        let original = match session.catalog.photo(id) {
            Some(p) if queued.is_none() && job.source.in_memory().is_some() => Some(Box::new(session.media.source_ref_uncached(p, job.level))),
            _ => None,
        };
        (
            Work::Render(Box::new(RenderWork {
                job,
                hdr_job,
                original,
                warn_on_proxy: alpha && alpha_file,
                keeps_alpha: alpha && alpha_file,
                alpha_refusal,
                meta,
                opts,
                locations_unknown,
            })),
            weight,
        )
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
            infrared: crate::media::uses_infrared(p, &p.develop),
            offset: crate::cmd::convert::uses_camera_offset(&p.develop, |id| session.media.camera_profile_named(id).map(|(_, dcp)| dcp)),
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
        (work, weight)
    };
    // (a look the photo no longer has is no step of its History to keep)
    let history = if queued.is_none() { session.prepare_history_export(id) } else { None };
    let exported: &lightcraft_catalog::Photo = match &as_queued {
        Some(p) => p,
        None => session.catalog.photo(id).ok_or("no such photo")?,
    };
    let recipe = recipe(session, exported, o, &work);
    Ok(PreparedExport {
        photo: id,
        history,
        file_name,
        source_dir,
        subfolder,
        settings,
        original,
        work,
        guard: shared.guard.clone(),
        weight,
        recipe,
        known: shared.known.clone(),
        found: None,
    })
}

/// Everything the files of an export of photo `p` with `o` depend on: when it is the same, an export would write the
/// same again. A new version of LightCraft may write them differently, so it is part of it. `p` holds the settings that are
/// exported, which aren't always the photo's now ([`prepare_kept`]): Update must not take the file for one of the look it
/// has now.
fn recipe(session: &crate::Session, p: &lightcraft_catalog::Photo, o: &ExportOptions, work: &Work) -> lightcraft_preview::Hasher128 {
    let mut k = lightcraft_preview::Hasher128::new();
    k.str(env!("CARGO_PKG_VERSION"));
    // (a watermark's tags are filled in the render's own copy)
    let opts = if let Work::Render(w) = work { &w.opts } else { o };
    // where the files go and what they are called is not what is in them
    let opts = ExportOptions {
        naming: String::new(),
        subfolder: String::new(),
        photos_album: String::new(),
        start_number: 0,
        add_to_photos: false,
        destination_mode: DestinationMode::default(),
        conflict: super::Conflict::default(),
        ..opts.clone()
    };
    k.str(&serde_json::to_string(&opts).unwrap_or_default());
    match work {
        Work::Render(w) => {
            let r = &w.job.request;
            k.u64(r.max_w as u64).u64(r.max_h as u64).str(&format!("{:?} {:?} {}", r.space, r.depth, r.alpha));
            k.str(&format!("{:?}", w.meta));
            k.str(&session.kept_view_key(p).to_string());
        }
        Work::File { packet, remove_location, .. } => {
            k.str(packet).u64((*remove_location).into());
        }
        Work::Missing(_) => {}
    }
    k
}

/// The path of a photo's original; `None` for a demo photo.
fn original_path(source: &lightcraft_catalog::Source) -> Option<String> {
    match source {
        lightcraft_catalog::Source::File { path } => Some(path.clone()),
        lightcraft_catalog::Source::Demo { .. } => None,
    }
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

/// What keeping a transparent source's alpha adds to [`render_weight`] (issue #2976): the source's
/// alpha plane and its oriented or prefiltered copy (8 bytes a source pixel), and at the output the
/// colour and alpha resampled side by side, the alpha plane and the RGBA image encoded (24 bytes
/// a pixel).
fn alpha_weight(full_px: usize, long: usize, level: crate::media::SourceLevel, out_px: usize) -> usize {
    let src_px = render_weight(full_px, long, level, 0) / 12;
    src_px.saturating_mul(8).saturating_add(out_px.saturating_mul(24))
}

/// Whether a photo of catalog format `format` (its upper-case extension, `Photo::format`) is a
/// kind of file whose decoder can give it transparency ([`lightcraft_codecs::Format::can_carry_alpha`]).
pub(super) fn can_carry_alpha(format: &str) -> bool {
    lightcraft_codecs::Format::from_extension(format).is_some_and(lightcraft_codecs::Format::can_carry_alpha)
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
    /// The place in a batch of a photo that isn't in the library any more: it only reports that.
    fn missing(photo: lightcraft_catalog::PhotoId, shared: &Shared<'_>) -> Self {
        let file_name = format!("photo {}", photo.0);
        let work = Work::Missing(format!("{file_name} is no longer in the library"));
        PreparedExport {
            photo,
            history: None,
            file_name,
            source_dir: None,
            subfolder: String::new(),
            settings: None,
            original: None,
            work,
            guard: shared.guard.clone(),
            weight: 0,
            recipe: lightcraft_preview::Hasher128::new(),
            known: shared.known.clone(),
            found: None,
        }
    }

    pub(super) fn is_missing(&self) -> bool {
        matches!(self.work, Work::Missing(_))
    }

    /// The extensions of the sidecars the photo's file comes with.
    pub(super) fn sidecars(&self) -> &'static [&'static str] {
        if matches!(self.work, Work::File { dng: None, .. }) { &[XMP] } else { &[] }
    }

    /// What the files depend on, with the size and date of the files read to make them. Pixels in memory that are of an
    /// older original are not used: the export decodes it as it is now, so that this says what the files are made from.
    pub(super) fn made_from(&mut self) -> MadeFrom {
        let mut k = self.recipe.clone();
        let mut read = |path: &str| {
            let now = FileStamp::read(path);
            k.str(path).str(&format!("{now:?}"));
            now
        };
        let proxy = match &mut self.work {
            Work::Render(w) => {
                let original = if let lightcraft_catalog::Source::File { path } = &w.job.origin { read(path) } else { None };
                w.follow_original(original.as_ref());
                // (the path as the render reads it)
                if let Some(logo) = w.opts.watermark.as_ref().map(|w| w.image.trim()).filter(|image| !image.is_empty()) {
                    read(logo);
                }
                // (an offline original is rendered from its Smart Preview, also when it is back since this was prepared)
                let proxy = match w.job.source.in_memory() {
                    Some(s) => s.from_proxy,
                    None => match &w.job.source {
                        crate::media::SourceRef::Smart { .. } => true,
                        // (not known to be offline when this was prepared)
                        crate::media::SourceRef::File { fallback, .. } => fallback.is_some() && original.is_none(),
                        _ => false,
                    },
                };
                // (one made again since the export has other pixels)
                for preview in if proxy { w.smart_previews() } else { Vec::new() } {
                    read(&preview.to_string_lossy());
                }
                // (an original that can't be reached doesn't say which version of it the pixels in memory are of)
                if original.is_none() {
                    let jobs = std::iter::once(&w.job).chain(&w.hdr_job);
                    for stamp in jobs.filter_map(|job| job.source.in_memory()?.read_from.as_ref()) {
                        k.str(&format!("{stamp:?}"));
                    }
                }
                proxy
            }
            Work::File { path, .. } => {
                read(path);
                false
            }
            Work::Missing(_) => false,
        };
        MadeFrom { hash: k.finish(), proxy }
    }

    /// The original file this export reads; `None` when it renders from what is in memory or from a smart preview.
    pub(super) fn original_read(&self) -> Option<&str> {
        match &self.work {
            Work::Render(r) => std::iter::once(&r.job).chain(&r.hdr_job).find_map(|job| match &job.source {
                crate::media::SourceRef::File { path, .. } => Some(path.as_str()),
                _ => None,
            }),
            Work::File { path, .. } => Some(path),
            Work::Missing(_) => None,
        }
    }

    /// A 16-bit or linear float render the GPU will attempt (not a device-profile soft proof, which
    /// the CPU renders): the photos a batch can stage behind one render slot without serialising
    /// CPU renders. A file that can carry transparency, exported to a format that keeps it, doesn't
    /// count: if it has any, its render stays on the CPU (whether it has is only known once it is
    /// decoded), and holding the slot would serialise it. A photo that is missing renders nothing, so it doesn't keep
    /// the others from being staged.
    pub(super) fn is_deep_render(&self) -> bool {
        match &self.work {
            Work::Render(w) => {
                matches!(w.job.request.depth, OutputDepth::U16 | OutputDepth::F32Linear)
                    && w.hdr_job.is_none()
                    && !w.keeps_alpha
                    && lightcraft_gpu::will_try(&w.job.request)
            }
            Work::File { .. } => false,
            Work::Missing(_) => true,
        }
    }

    pub(super) fn render_for_batch(
        self,
        before_develop: &mut dyn FnMut() -> Result<bool, String>,
    ) -> Result<impl FnOnce() -> Result<Exported, String> + use<>, String> {
        let w = match self.work {
            Work::Render(w) => w,
            Work::File { .. } => return Err("only a rendered export can be staged for encoding".into()),
            Work::Missing(why) => return Err(why),
        };
        w.render(self.file_name, before_develop)
    }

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
        let RenderWork { mut job, opts, .. } = *work;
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
            // the clipboard image is opaque: transparency stays composited onto white
            job.request.alpha = false;
            let mut image = job.run().rendered?.image;
            super::encoding::finish_8bit_in_place(&mut image, &opts, logo.as_deref());
            Ok(Some(image))
        })?
    }

    pub fn run(self) -> Result<Exported, String> {
        let file_name = self.file_name;
        match self.work {
            Work::Missing(why) => Err(why),
            Work::Render(w) => w.render(file_name, &mut || Ok(true))?(),
            Work::File { path, read, packet, dng, infrared, offset, quality, lossy_edge, label, size, remove_location, locations_unknown } => {
                // (as Convert to DNG does; said here, so the rest of a batch is still exported)
                if infrared && dng.is_some() {
                    return Err(format!(
                        "{label}: a DNG of the raw data can't hold the Infrared camera look; export the rendered photo instead, or turn off Infrared camera look first"
                    ));
                }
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
                        sidecars: vec![(XMP, packet.into_bytes())],
                        gpu_fallback: None,
                        location_removed: locations_unknown.map(str::to_string),
                        limit_quality: None,
                        from_proxy: false,
                        transparency_warning: None,
                        exposure_warning: None,
                    });
                };
                if lightcraft_raw::probe(&bytes).is_none() {
                    return Err(format!("{label}: DNG export needs a raw photo"));
                }
                let mut raw = lightcraft_raw::decode(&bytes).map_err(|e| format!("{label}: {e}"))?;
                let exposure_warning = (offset && crate::cmd::convert::camera_has_offset(&raw)).then_some(DNG_LOSES_OFFSET);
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
                    from_proxy: false,
                    transparency_warning: None,
                    exposure_warning,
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

/// The destination of a batch: a folder (with `ExportOptions::subfolder`; with
/// [`DestinationMode::SameAsOriginal`] each photo's own folder instead of `dir`), or one explicit
/// file path (single photo). Both apply the conflict policy to the file and its sidecars;
/// Unique may change the requested basename. A catalogued original or its sidecar is never
/// written over: see [`crate::originals`].
#[derive(Clone, Debug, Default)]
pub struct Destination {
    pub dir: String,
    pub exact: Option<String>,
}

impl Destination {
    /// An explicit path must never silently fall back to a generated name in another folder.
    pub fn validate_count(&self, count: usize) -> Result<(), String> {
        if self.exact.is_some() && count != 1 {
            return Err("an export path requires exactly one photo (use dir for a batch)".into());
        }
        Ok(())
    }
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

/// Export `ids` in order, stopping at the first error and recording the files already written.
/// A boundary that can't be recorded doesn't fail the export: its files are written, so they are
/// reported, and the record is logged (a change that was applied but not written stays queued, and
/// is retried like any other).
pub fn export_batch(
    session: &mut crate::Session,
    ids: &[lightcraft_catalog::PhotoId],
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: super::Disk<'_>,
) -> Result<Vec<serde_json::Value>, String> {
    // (refused here too, before preparing commits an edit in progress)
    to.validate_count(ids.len())?;
    // this export stops at the first error: one that is certain is refused before anything is written
    if ids.iter().any(|id| session.catalog.photo(*id).is_none()) {
        return Err("no such photo".into());
    }
    let items = prepare_batch(session, ids, o)?;
    let PublishedBatch { files, history, .. } = run_batch_with_history(items, o, to, write, disk, true, &mut |_, _| true);
    if let Err(e) = session.record_history_exports(history) {
        log::warn!("export: the History boundaries of the written files were not saved: {e}");
    }
    files
}
