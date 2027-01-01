//! How large an export will be, before anything is written: one photo is exported in memory with the very settings, and a
//! batch is projected from it by pixels.

use std::sync::atomic::AtomicBool;

use lightcraft_catalog::{Photo, PhotoId};

use super::prepare::prepare_in_memory;
use super::{DngCompression, ExportFormat, ExportOptions, PreparedExport, export_metadata, output_size};

/// Where a [`SizeEstimate`] comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeBasis {
    /// The one file, exported in memory: exact.
    Measured,
    /// The first photo's file, by pixels.
    Projected,
    /// The recorded sizes of the originals, which are copied. Their XMP sidecars are left out, and a file that is
    /// missing or that the export would refuse is not noticed.
    Originals,
}

/// The size of an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizeEstimate {
    pub bytes: u64,
    pub photos: usize,
    /// How many of them were rendered.
    pub sampled: usize,
    pub basis: SizeBasis,
}

/// The most photos of a batch that are rendered for its estimate.
const SAMPLES: usize = 8;

/// The photos of `ids` that are rendered: what can change the estimate is theirs, besides every photo's size.
pub fn sampled_photos(session: &crate::Session, ids: &[PhotoId], o: &ExportOptions) -> Vec<PhotoId> {
    let ids = written(session, ids, o);
    sample_indices(ids.len()).filter_map(|i| ids.get(i).copied()).collect()
}

/// The photos of `ids` that the export writes a file for: all, but for the videos, which only Original exports.
fn written(session: &crate::Session, ids: &[PhotoId], o: &ExportOptions) -> Vec<PhotoId> {
    let skipped = |id: &PhotoId| o.format != ExportFormat::Original && session.catalog.photo(*id).is_some_and(|p| p.is_video());
    ids.iter().copied().filter(|id| !skipped(id)).collect()
}

/// Which of `photos` are rendered: up to [`SAMPLES`], spread from the first to the last, since neighbours tend to look
/// alike.
fn sample_indices(photos: usize) -> impl Iterator<Item = usize> {
    let n = photos.min(SAMPLES);
    (0..n).map(move |i| if n < 2 { 0 } else { (i * (photos - 1) + (n - 1) / 2) / (n - 1) })
}

/// What is left of an estimate once it is set up from the session ([`prepare_size_estimate`]): [`SizeJob::run`] renders
/// and encodes, so it belongs on a worker thread.
pub struct SizeJob {
    /// The exports to render, each with its file's pixels, the first photo's first; none when the files' sizes are known
    /// already (copies of the originals).
    samples: Vec<(PreparedExport, f64)>,
    /// The samples the last [`SizeJob::run`] left out, and why, when it is worth another try.
    waiting: Vec<(PreparedExport, f64, &'static str)>,
    /// How many samples are rendered, and the pixels of their files.
    sampled: usize,
    measured: f64,
    /// Bytes known: of the rendered files, or of the originals.
    known: u64,
    /// Pixels of every photo's file.
    pixels: f64,
    photos: usize,
    /// The most one file may take ([`ExportOptions::limit_kb`]).
    limit: Option<u64>,
    /// Whether a file is online only in a cloud folder ([`crate::media::Media::online_only`]).
    online_only: fn(&std::path::Path) -> bool,
    /// Whether a render of so many bytes may start now ([`room`]).
    room: fn(usize) -> Result<(), &'static str>,
    /// How many runs left a photo out for memory.
    short: u32,
}

/// Why there is no estimate, besides the errors the export itself would give.
pub const NO_PHOTOS: &str = "no photos to export";
pub const NO_SUCH_PHOTO: &str = "no such photo";
pub const UNKNOWN_ORIGINAL_SIZE: &str = "the size of an original is not known";
pub const NOT_DENOISED: &str = "AI Denoise has not run on the first photo yet: open that photo to run it";
pub const ONLINE_ONLY: &str = "the first photo's original is online only: download it to see the size";
pub const NOT_DEFRINGED: &str = "AI Defringe has not run on the first photo yet: open that photo to run it";

/// Pixels `photo`'s file holds: the output's, or for a DNG of the raw data the photo's own, scaled down to the resize
/// setting when it is lossy.
fn pixels(photo: &Photo, o: &ExportOptions) -> f64 {
    let area = |w: usize, h: usize| w.max(1) as f64 * h.max(1) as f64;
    if o.format.is_rendered() {
        let (w, h) = output_size(photo, o);
        return area(w, h);
    }
    let (w, h) = (photo.width as usize, photo.height as usize);
    if o.format == ExportFormat::Dng && o.dng_compression == DngCompression::Lossy && o.resize.is_some() {
        let (rw, rh) = output_size(photo, o);
        let scale = (rw.max(rh) as f64 / w.max(h).max(1) as f64).min(1.0);
        return area(w, h) * scale * scale;
    }
    area(w, h)
}

/// What the estimate of `ids` with `o` takes from the catalog, hashed: it changes when the size could, not with every
/// change to the library. The sampled photos are what is rendered; of the others only their pixels and file sizes count.
pub fn size_inputs(session: &crate::Session, ids: &[PhotoId], o: &ExportOptions) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for id in &written(session, ids, o) {
        session.catalog.photo(*id).map(|p| (pixels(p, o).to_bits(), p.file_size)).hash(&mut h);
    }
    for p in sampled_photos(session, ids, o).into_iter().filter_map(|id| session.catalog.photo(id)) {
        serde_json::to_string(&**p).ok().hash(&mut h);
        // (its keywords are written with their parents and synonyms, which the photo doesn't hold)
        format!("{:?}", export_metadata(p, &session.catalog, o)).hash(&mut h);
    }
    h.finish()
}

/// Set up the estimate of exporting `ids` with `o`. An error when there is nothing to export, when a photo is gone, or
/// when a sampled photo's export would be refused. A video is left out where the export skips it. [`SizeJob::run`] refuses what only an export the user asked for may
/// do: run AI Denoise or AI Defringe, or download an original.
pub fn prepare_size_estimate(session: &mut crate::Session, ids: &[PhotoId], o: &ExportOptions) -> Result<SizeJob, String> {
    let ids = written(session, ids, o);
    let photos = ids.iter().map(|id| session.catalog.photo(*id).map(|p| &**p)).collect::<Option<Vec<&Photo>>>().ok_or(NO_SUCH_PHOTO)?;
    if photos.is_empty() {
        return Err(NO_PHOTOS.into());
    }
    let picked: Vec<(PhotoId, f64)> = sample_indices(photos.len()).filter_map(|i| photos.get(i)).map(|p| (p.id, pixels(p, o))).collect();
    let mut job = SizeJob {
        samples: Vec::new(),
        waiting: Vec::new(),
        sampled: 0,
        measured: 0.0,
        known: 0,
        pixels: photos.iter().map(|p| pixels(p, o)).sum(),
        photos: photos.len(),
        limit: o.limit_kb.filter(|_| o.format == ExportFormat::Jpeg).map(|kb| u64::from(kb) * 1024),
        online_only: session.media.online_only,
        room,
        short: 0,
    };
    if o.format == ExportFormat::Original {
        if photos.iter().any(|p| p.file_size == 0) {
            return Err(UNKNOWN_ORIGINAL_SIZE.into());
        }
        job.known = photos.iter().map(|p| p.file_size).fold(0, u64::saturating_add);
        return Ok(job);
    }
    for (i, (id, pixels)) in picked.into_iter().enumerate() {
        match prepare_in_memory(session, id, o) {
            Ok(sample) => job.samples.push((sample, pixels)),
            Err(e) if i == 0 || !unmeasured(&e) => return Err(e),
            Err(_) => {}
        }
    }
    Ok(job)
}

/// Why [`SizeJob::run`] did not render: memory can be free again a moment later, so it is worth another try then.
pub const NO_MEMORY: &str = "there is not enough free memory to work it out";
/// Why [`SizeJob::run`] did not render, however much memory is free: it is not worth another try.
pub const TOO_LARGE: &str = "the photo is too large to work it out";

/// How many times an estimate is worth trying again for memory: memory that hasn't come free by then is not about to.
pub const MEMORY_RETRIES: u32 = 6;

/// Whether `e` is only the estimate's refusal: the export itself would write the file, so the rest can stand for it.
/// Any other error is the export's own, and there is no file to count.
fn unmeasured(e: &str) -> bool {
    [NO_MEMORY, TOO_LARGE, ONLINE_ONLY, NOT_DENOISED, NOT_DEFRINGED].contains(&e)
}

/// A render of `weight` bytes fits the memory `available`, and if not, whether it could once more of the `total` is free.
/// Where what is available is not known (Windows), it has to fit what exports running side by side may take (`shared`).
fn fits(weight: usize, available: Option<u64>, total: Option<usize>, shared: usize) -> Result<(), &'static str> {
    match available {
        Some(a) if weight as u64 <= a => Ok(()),
        Some(_) if total.is_some_and(|t| weight <= t) => Err(NO_MEMORY),
        None if weight <= shared => Ok(()),
        _ => Err(TOO_LARGE),
    }
}

/// [`fits`], for the memory there is now.
fn room(weight: usize) -> Result<(), &'static str> {
    fits(weight, crate::memory::available_ram(), crate::memory::addressable_ram(), crate::memory::export_gate().usage().1)
}

impl SizeJob {
    /// Export the samples in memory, one at a time, each holding its share of the export memory limit, and project the
    /// rest from those done so far. `progress` gets each projection but the last, which is the answer. `None` when
    /// `cancel` was set before a render began (one under way finishes). An error when a render fails as the export's
    /// would, or when nothing is measured yet and the estimate may not render (nobody asked for this render); a later
    /// photo it may not render is left out. Where that can change ([`SizeJob::waits_for`]), running the job again renders
    /// the photos left out and no other; those left out for memory only [`MEMORY_RETRIES`] times.
    pub fn run(&mut self, cancel: &AtomicBool, mut progress: impl FnMut(SizeEstimate)) -> Result<Option<SizeEstimate>, String> {
        if self.samples.is_empty() && self.sampled == 0 {
            return Ok(Some(SizeEstimate { bytes: self.known, photos: self.photos, sampled: 0, basis: SizeBasis::Originals }));
        }
        let mut waiting = std::mem::take(&mut self.waiting).into_iter().map(|(sample, of, _)| (sample, of)).collect::<Vec<_>>();
        waiting.append(&mut self.samples);
        let mut told = self.sampled;
        for (sample, of) in waiting {
            if self.sampled > told {
                told = self.sampled;
                progress(self.so_far());
            }
            let _held = match allowed(&sample, cancel, self.online_only, self.room) {
                Ok(Some(held)) => held,
                Ok(None) => return Ok(None),
                Err(why) if self.sampled == 0 => return Err(why.into()),
                Err(why) => {
                    if why != TOO_LARGE {
                        self.waiting.push((sample, of, why));
                    }
                    continue;
                }
            };
            match crate::guard::catch("estimating an export's size", || sample.run()).and_then(|file| file) {
                Ok(file) => {
                    self.known = self.known.saturating_add(file.bytes.len() as u64);
                    self.measured += of;
                    self.sampled += 1;
                }
                Err(e) if self.sampled == 0 || !unmeasured(&e) => return Err(e),
                Err(_) => {}
            }
        }
        if self.waits_for(NO_MEMORY) {
            self.short += 1;
            // (dropped, or a photo that waits for its download would have them tried for as long)
            if self.short > MEMORY_RETRIES {
                self.waiting.retain(|(_, _, why)| *why != NO_MEMORY);
            }
        }
        Ok(Some(self.so_far()))
    }

    /// Whether the last [`SizeJob::run`] left a photo out for `why`: [`ONLINE_ONLY`] or [`NO_MEMORY`], which can change
    /// without anything in the library changing.
    pub fn waits_for(&self, why: &str) -> bool {
        self.waiting.iter().any(|(_, _, w)| *w == why)
    }

    /// The estimate from the photos rendered so far, one at least.
    fn so_far(&self) -> SizeEstimate {
        let SizeJob { photos, sampled, .. } = *self;
        let whole = sampled == photos;
        let mut bytes = if whole { self.known } else { (self.known as f64 * self.pixels / self.measured) as u64 };
        if let Some(limit) = self.limit.filter(|_| photos > 1) {
            bytes = bytes.min(limit.saturating_mul(photos as u64));
        }
        SizeEstimate { bytes, photos, sampled, basis: if whole { SizeBasis::Measured } else { SizeBasis::Projected } }
    }
}

/// Room for `sample`'s render, held until it is dropped; `None` when `cancel` was set. An error when the estimate may not
/// render it, now or at all.
fn allowed(
    sample: &PreparedExport,
    cancel: &AtomicBool,
    online_only: fn(&std::path::Path) -> bool,
    room: fn(usize) -> Result<(), &'static str>,
) -> Result<Option<crate::memory::Permit<'static>>, &'static str> {
    // reading it would download it, and nobody asked for that
    if sample.original_read().is_some_and(|path| online_only(std::path::Path::new(path))) {
        return Err(ONLINE_ONLY);
    }
    let Some(held) = crate::memory::export_gate().acquire_unless(sample.weight, cancel) else { return Ok(None) };
    room(sample.weight)?;
    Ok(Some(held))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::export::{Resize, export_photo};

    fn estimate(s: &mut crate::Session, ids: &[PhotoId], o: &ExportOptions) -> SizeEstimate {
        prepare_size_estimate(s, ids, o).unwrap().run(&AtomicBool::new(false), |_| ()).unwrap().unwrap()
    }

    /// One photo's estimate is the size of the file its export writes, in every rendered format.
    #[test]
    fn one_photo_is_measured_exactly() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        for format in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp, ExportFormat::Avif, ExportFormat::Jxl] {
            let o = ExportOptions { format, resize: Some(Resize::long_edge(300)), ..Default::default() };
            let file = export_photo(&mut s, id, &o, 1).unwrap();
            let size = estimate(&mut s, &[id], &o);
            assert_eq!((size.bytes, size.photos, size.basis), (file.bytes.len() as u64, 1, SizeBasis::Measured), "{format:?}");
        }
    }

    /// A batch small enough to be rendered whole is measured, however little its first photo says about the rest.
    #[test]
    fn a_small_batch_is_measured_whole() {
        let mut s = crate::Session::with_demo();
        let ids: Vec<PhotoId> = s.visible().iter().copied().take(3).collect();
        let o = ExportOptions { resize: Some(Resize::long_edge(300)), ..Default::default() };
        let files: u64 = ids.iter().map(|id| export_photo(&mut s, *id, &o, 1).unwrap().bytes.len() as u64).sum();
        let size = estimate(&mut s, &ids, &o);
        assert_eq!((size.bytes, size.sampled, size.basis), (files, 3, SizeBasis::Measured));
    }

    /// A larger batch is projected from photos spread through it, each adding to the answer as it is rendered.
    #[test]
    fn a_large_batch_is_sampled_from_first_to_last() {
        let picked: Vec<usize> = sample_indices(19).collect();
        assert!(picked.len() == SAMPLES && picked.first() == Some(&0) && picked.last() == Some(&18), "{picked:?}");
        assert!(picked.windows(2).all(|w| w[0] < w[1]), "{picked:?}");
        let mut s = crate::Session::with_demo();
        let ids: Vec<PhotoId> = s.visible().iter().copied().take(SAMPLES + 2).collect();
        assert_eq!(ids.len(), SAMPLES + 2);
        let o = ExportOptions { resize: Some(Resize::long_edge(100)), ..Default::default() };
        let mut seen = Vec::new();
        let mut job = prepare_size_estimate(&mut s, &ids, &o).unwrap();
        let last = job.run(&AtomicBool::new(false), |size| seen.push(size.sampled)).unwrap().unwrap();
        assert_eq!((seen, last.sampled, last.basis), ((1..SAMPLES).collect(), SAMPLES, SizeBasis::Projected));
    }

    /// A batch grows with its pixels, says it is a projection, and stays under a size limit's total.
    #[test]
    fn a_batch_is_projected_by_pixels_and_held_to_the_limit() {
        let mut s = crate::Session::with_demo();
        let ids: Vec<PhotoId> = s.visible().iter().copied().take(SAMPLES + 2).collect();
        let o = ExportOptions { resize: Some(Resize::long_edge(300)), ..Default::default() };
        let one = estimate(&mut s, &ids[..1], &o);
        let all = estimate(&mut s, &ids, &o);
        assert_eq!((all.basis, all.photos), (SizeBasis::Projected, ids.len()));
        assert!(all.bytes > 4 * one.bytes && all.bytes < 25 * one.bytes, "{all:?} from {one:?}");
        let limit = u64::from((one.bytes / 2048) as u32) * 1024;
        let limited = estimate(&mut s, &ids, &ExportOptions { limit_kb: Some((limit / 1024) as u32), ..o });
        assert!(limited.bytes <= ids.len() as u64 * limit, "{limited:?}, at most {limit} a file");
    }

    /// Originals are copied, so their recorded sizes add up without a render; one that isn't recorded makes no guess.
    #[test]
    fn originals_add_up_their_recorded_sizes() {
        let mut s = crate::Session::with_demo();
        let ids: Vec<PhotoId> = s.visible().iter().copied().take(2).collect();
        let o = ExportOptions { format: ExportFormat::Original, ..Default::default() };
        let ids: Vec<PhotoId> = [5_000_000, 7_000_000, 0]
            .into_iter()
            .map(|file_size| {
                let id = s.catalog.alloc_photo_id();
                let photo = Photo { id, file_size, ..s.catalog.photo(ids[0]).unwrap().as_ref().clone() };
                s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
                id
            })
            .collect();
        assert!(prepare_size_estimate(&mut s, &ids, &o).is_err());
        assert_eq!(estimate(&mut s, &ids[..2], &o), SizeEstimate { bytes: 12_000_000, photos: 2, sampled: 0, basis: SizeBasis::Originals });
    }

    /// A rendered export writes nothing for a video, so its estimate is that of the photos beside it, and a video alone
    /// has none. Original copies it, so its size counts.
    #[test]
    fn a_video_counts_only_where_it_is_exported() {
        let mut s = crate::Session::with_demo();
        let photo = s.active().unwrap();
        let clip = s.catalog.alloc_photo_id();
        let video =
            Photo { id: clip, kind: lightcraft_catalog::MediaKind::Video, file_size: 9_000_000, ..s.catalog.photo(photo).unwrap().as_ref().clone() };
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(video) }).unwrap();
        let o = ExportOptions { resize: Some(Resize::long_edge(300)), ..Default::default() };
        assert_eq!(estimate(&mut s, &[clip, photo], &o), estimate(&mut s, &[photo], &o));
        assert_eq!(prepare_size_estimate(&mut s, &[clip], &o).err().as_deref(), Some(NO_PHOTOS));
        let original = ExportOptions { format: ExportFormat::Original, ..Default::default() };
        assert_eq!(estimate(&mut s, &[clip], &original).bytes, 9_000_000);
    }

    /// A render nobody asked for never takes more memory than there is, nor, where that isn't known, more than exports
    /// share. It is worth another try only if it could fit once memory is free.
    #[test]
    fn a_render_too_large_for_the_memory_is_refused() {
        for (weight, available, total, result) in [
            (5, Some(4), Some(8), Err(NO_MEMORY)),
            (9, Some(4), Some(8), Err(TOO_LARGE)),
            (4, Some(4), Some(8), Ok(())),
            (5, None, None, Err(TOO_LARGE)),
            (4, None, None, Ok(())),
        ] {
            assert_eq!(fits(weight, available, total, 4), result, "{weight} {available:?} {total:?}");
        }
    }

    /// The export refuses a photo that is gone, so there is no size for the rest either.
    #[test]
    fn a_missing_photo_has_no_estimate() {
        let mut s = crate::Session::with_demo();
        let ids = [s.active().unwrap(), PhotoId(u64::MAX)];
        assert_eq!(prepare_size_estimate(&mut s, &ids, &ExportOptions::default()).err().as_deref(), Some(NO_SUCH_PHOTO));
    }

    /// A lossy DNG is scaled to the resize setting, so a batch's projection counts the scaled pixels.
    #[test]
    fn a_resized_lossy_dng_is_projected_from_scaled_pixels() {
        let s = crate::Session::with_demo();
        let photo = s.catalog.photo(s.active().unwrap()).unwrap();
        let o = ExportOptions { format: ExportFormat::Dng, resize: Some(Resize::long_edge(300)), ..Default::default() };
        let lossless = pixels(photo, &o);
        let lossy = pixels(photo, &ExportOptions { dng_compression: DngCompression::Lossy, ..o });
        assert!(lossy <= 300.0 * 300.0 && lossy < lossless, "{lossy} {lossless}");
    }

    /// An original that is online only is never opened: that would download it.
    #[test]
    fn an_online_only_original_is_not_read() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        s.catalog
            .apply(lightcraft_catalog::Op::Relink {
                id,
                file_name: "cloud.dng".into(),
                source: lightcraft_catalog::Source::File { path: "/cloud/cloud.dng".into() },
                format: None,
                kind: None,
            })
            .unwrap();
        s.media.online_only = |_| true;
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = reads.clone();
        s.media.file_loader = Some(std::sync::Arc::new(move |_, _, _| {
            count.fetch_add(1, Ordering::Relaxed);
            Err("read".into())
        }));
        let count = reads.clone();
        s.media.file_bytes = Some(std::sync::Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Err("read".into())
        }));
        for format in [ExportFormat::Jpeg, ExportFormat::Dng] {
            let mut job = prepare_size_estimate(&mut s, &[id], &ExportOptions { format, ..Default::default() }).unwrap();
            assert_eq!(job.run(&AtomicBool::new(false), |_| ()), Err(ONLINE_ONLY.into()), "{format:?}");
        }
        assert_eq!(reads.load(Ordering::Relaxed), 0);
    }

    /// A photo left out because it is online only is rendered once it is downloaded, without the others again, and the
    /// answer is that of an estimate that had them all.
    #[test]
    fn a_photo_left_out_is_added_when_it_is_downloaded() {
        let dir = std::env::temp_dir().join(format!("lc-estimate-cloud-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = crate::Session::with_demo().with_fs();
        s.media.online_only = |file| file.with_extension("cloud").is_file();
        let ids: Vec<PhotoId> = s.visible().iter().copied().take(3).collect();
        let o = ExportOptions { resize: Some(Resize::long_edge(300)), ..Default::default() };
        let jpeg = export_photo(&mut s, ids[0], &ExportOptions::default(), 1).unwrap().bytes;
        for (id, name) in ids.iter().zip(["one", "two", "three"]) {
            let file = dir.join(name).with_extension("jpg");
            std::fs::write(&file, &jpeg).unwrap();
            let source = lightcraft_catalog::Source::File { path: file.to_string_lossy().into_owned() };
            let relink = lightcraft_catalog::Op::Relink { id: *id, file_name: format!("{name}.jpg"), source, format: None, kind: None };
            s.catalog.apply(relink).unwrap();
        }
        std::fs::write(dir.join("two.cloud"), []).unwrap();
        let mut job = prepare_size_estimate(&mut s, &ids, &o).unwrap();
        let mut run = || {
            let size = job.run(&AtomicBool::new(false), |_| ()).unwrap().unwrap();
            (size, job.waits_for(ONLINE_ONLY))
        };
        let (without, waits) = run();
        assert_eq!((without.sampled, without.basis, waits), (2, SizeBasis::Projected, true));
        assert_eq!(run(), (without, true), "still online only");
        // the rendered originals are not read again
        std::fs::remove_file(dir.join("one.jpg")).unwrap();
        std::fs::remove_file(dir.join("two.cloud")).unwrap();
        let (all, waits) = run();
        std::fs::write(dir.join("one.jpg"), &jpeg).unwrap();
        assert_eq!((all, waits), (estimate(&mut s, &ids, &o), false));
        assert_eq!((all.sampled, all.basis), (3, SizeBasis::Measured));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A photo that waits for its download is looked at for as long as it takes; one left out for memory beside it is
    /// not, and stays out when the download comes.
    #[test]
    fn a_download_waited_for_does_not_keep_trying_for_memory() {
        static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("lc-estimate-both-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = crate::Session::with_demo().with_fs();
        s.media.online_only = |file| file.with_extension("cloud").is_file();
        let ids: Vec<PhotoId> = s.visible().iter().copied().take(3).collect();
        let jpeg = export_photo(&mut s, ids[0], &ExportOptions::default(), 1).unwrap().bytes;
        let file = dir.join("cloud.jpg");
        std::fs::write(&file, &jpeg).unwrap();
        std::fs::write(dir.join("cloud.cloud"), []).unwrap();
        let source = lightcraft_catalog::Source::File { path: file.to_string_lossy().into_owned() };
        s.catalog.apply(lightcraft_catalog::Op::Relink { id: ids[2], file_name: "cloud.jpg".into(), source, format: None, kind: None }).unwrap();
        let o = ExportOptions { resize: Some(Resize::long_edge(300)), ..Default::default() };
        let mut job = prepare_size_estimate(&mut s, &ids, &o).unwrap();
        // no memory for the second photo, told by its weight
        job.samples[1].0.weight = 7;
        job.room = |weight| {
            if weight != 7 {
                return Ok(());
            }
            ASKED.fetch_add(1, Ordering::Relaxed);
            Err(NO_MEMORY)
        };
        let mut run = || {
            let size = job.run(&AtomicBool::new(false), |_| ()).unwrap().unwrap();
            (size.sampled, job.waits_for(NO_MEMORY), job.waits_for(ONLINE_ONLY))
        };
        assert_eq!(run(), (1, true, true));
        for _ in 0..MEMORY_RETRIES + 3 {
            run();
        }
        let asked = ASKED.load(Ordering::Relaxed);
        assert_eq!(run(), (1, false, true));
        std::fs::remove_file(dir.join("cloud.cloud")).unwrap();
        assert_eq!(run(), (2, false, false), "the downloaded one alone");
        assert_eq!(ASKED.load(Ordering::Relaxed), asked, "not asked for again");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An estimate writes no file, so it keeps no History step from being removed, as an export under way does.
    #[test]
    fn an_estimate_reserves_no_history_step() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        s.execute("develop.set", &serde_json::json!({"control": "light.exposure", "value": 0.5})).unwrap();
        let job = prepare_size_estimate(&mut s, &[id], &ExportOptions::default()).unwrap();
        assert_eq!(s.pending_history_export_serials(id).count(), 0);
        drop(job);
        let _export = crate::export::prepare_export(&mut s, id, &ExportOptions::default(), 1).unwrap();
        assert_eq!(s.pending_history_export_serials(id).count(), 1);
    }

    /// Stopped before it begins, an estimate renders nothing.
    #[test]
    fn a_stopped_estimate_has_no_result() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let mut job = prepare_size_estimate(&mut s, &[id], &ExportOptions::default()).unwrap();
        assert_eq!(job.run(&AtomicBool::new(true), |_| ()), Ok(None));
    }
}
