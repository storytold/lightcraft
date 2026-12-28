//! How large an export will be, before anything is written: one photo is exported in memory with the very settings, and a
//! batch is projected from it by pixels.

use std::sync::atomic::{AtomicBool, Ordering};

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
    pub basis: SizeBasis,
}

/// What is left of an estimate once it is set up from the session ([`prepare_size_estimate`]): [`SizeJob::run`] renders
/// and encodes, so it belongs on a worker thread.
pub struct SizeJob {
    /// The first photo's export; `None` when the files' sizes are known already (copies of the originals).
    sample: Option<Box<PreparedExport>>,
    /// Bytes known without rendering.
    known: u64,
    /// Pixels written for the sample, and for every photo.
    sample_pixels: f64,
    pixels: f64,
    photos: usize,
    /// The most one file may take ([`ExportOptions::limit_kb`]).
    limit: Option<u64>,
    /// Whether a file is online only in a cloud folder ([`crate::media::Media::online_only`]).
    online_only: fn(&std::path::Path) -> bool,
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
/// change to the library. The first photo is what is rendered; of the others only their pixels and file sizes count.
pub fn size_inputs(session: &crate::Session, ids: &[PhotoId], o: &ExportOptions) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for id in ids {
        session.catalog.photo(*id).map(|p| (pixels(p, o).to_bits(), p.file_size)).hash(&mut h);
    }
    if let Some(p) = ids.first().and_then(|id| session.catalog.photo(*id)) {
        serde_json::to_string(&**p).ok().hash(&mut h);
        // (its keywords are written with their parents and synonyms, which the photo doesn't hold)
        format!("{:?}", export_metadata(p, &session.catalog, o)).hash(&mut h);
    }
    h.finish()
}

/// Set up the estimate of exporting `ids` with `o`. An error when there is nothing to export, when a photo is gone, or
/// when the first photo's own export would be refused. [`SizeJob::run`] refuses what only an export the user asked for
/// may do: run AI Denoise or AI Defringe, or download an original.
pub fn prepare_size_estimate(session: &mut crate::Session, ids: &[PhotoId], o: &ExportOptions) -> Result<SizeJob, String> {
    let photos = ids.iter().map(|id| session.catalog.photo(*id).map(|p| &**p)).collect::<Option<Vec<&Photo>>>().ok_or(NO_SUCH_PHOTO)?;
    let first = photos.first().ok_or(NO_PHOTOS)?.id;
    let mut job = SizeJob {
        sample: None,
        known: 0,
        sample_pixels: photos.first().map_or(1.0, |p| pixels(p, o)),
        pixels: photos.iter().map(|p| pixels(p, o)).sum(),
        photos: photos.len(),
        limit: o.limit_kb.filter(|_| o.format == ExportFormat::Jpeg).map(|kb| u64::from(kb) * 1024),
        online_only: session.media.online_only,
    };
    if o.format == ExportFormat::Original {
        if photos.iter().any(|p| p.file_size == 0) {
            return Err(UNKNOWN_ORIGINAL_SIZE.into());
        }
        job.known = photos.iter().map(|p| p.file_size).fold(0, u64::saturating_add);
        return Ok(job);
    }
    job.sample = Some(Box::new(prepare_in_memory(session, first, o)?));
    Ok(job)
}

/// Why [`SizeJob::run`] did not render: memory can be free again a moment later, so it is worth another try then.
pub const NO_MEMORY: &str = "there is not enough free memory to work it out";
/// Why [`SizeJob::run`] did not render, however much memory is free: it is not worth another try.
pub const TOO_LARGE: &str = "the photo is too large to work it out";

/// A render of `weight` bytes fits the memory `available`, and if not, whether it could once more of the `total` is free.
/// Where neither is known (Windows), it has to fit what exports running side by side may take (`shared`).
fn fits(weight: usize, available: Option<u64>, total: Option<usize>, shared: usize) -> Result<(), &'static str> {
    match available {
        Some(a) if weight as u64 <= a => Ok(()),
        Some(_) if total.is_some_and(|t| weight <= t) => Err(NO_MEMORY),
        None if weight <= shared => Ok(()),
        _ => Err(TOO_LARGE),
    }
}

impl SizeJob {
    /// Export the sample in memory, holding its share of the export memory limit, and project the rest. `None` when
    /// `cancel` was set before the render began (one under way finishes). An error when it needs more memory than there is:
    /// nobody asked for this render.
    pub fn run(self, cancel: &AtomicBool) -> Result<Option<SizeEstimate>, String> {
        let SizeJob { sample, known, sample_pixels, pixels, photos, limit, online_only } = self;
        let Some(sample) = sample else { return Ok(Some(SizeEstimate { bytes: known, photos, basis: SizeBasis::Originals })) };
        // reading it would download it, and nobody asked for that
        if sample.original_read().is_some_and(|path| online_only(std::path::Path::new(path))) {
            return Err(ONLINE_ONLY.into());
        }
        let Some(_held) = crate::memory::export_gate().acquire_unless(sample.weight, cancel) else { return Ok(None) };
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        fits(sample.weight, crate::memory::available_ram(), crate::memory::total_ram(), crate::memory::export_gate().usage().1)?;
        let file = crate::guard::catch("estimating an export's size", || sample.run())??;
        let one = file.bytes.len() as u64;
        let mut bytes = if photos == 1 { one } else { (one as f64 * pixels / sample_pixels) as u64 };
        if let Some(limit) = limit.filter(|_| photos > 1) {
            bytes = bytes.min(limit.saturating_mul(photos as u64));
        }
        let basis = if photos == 1 { SizeBasis::Measured } else { SizeBasis::Projected };
        Ok(Some(SizeEstimate { bytes, photos, basis }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{Resize, export_photo};

    fn estimate(s: &mut crate::Session, ids: &[PhotoId], o: &ExportOptions) -> SizeEstimate {
        prepare_size_estimate(s, ids, o).unwrap().run(&AtomicBool::new(false)).unwrap().unwrap()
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

    /// A batch grows with its pixels, says it is a projection, and stays under a size limit's total.
    #[test]
    fn a_batch_is_projected_by_pixels_and_held_to_the_limit() {
        let mut s = crate::Session::with_demo();
        let ids: Vec<PhotoId> = s.visible().iter().copied().take(4).collect();
        let o = ExportOptions { resize: Some(Resize::long_edge(300)), ..Default::default() };
        let one = estimate(&mut s, &ids[..1], &o);
        let all = estimate(&mut s, &ids, &o);
        assert_eq!((all.basis, all.photos), (SizeBasis::Projected, 4));
        assert!(all.bytes > 2 * one.bytes && all.bytes < 8 * one.bytes, "{all:?} from {one:?}");
        let limit = u64::from((one.bytes / 2048) as u32) * 1024;
        let limited = estimate(&mut s, &ids, &ExportOptions { limit_kb: Some((limit / 1024) as u32), ..o });
        assert!(limited.bytes <= 4 * limit, "{limited:?}, at most {limit} a file");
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
        assert_eq!(estimate(&mut s, &ids[..2], &o), SizeEstimate { bytes: 12_000_000, photos: 2, basis: SizeBasis::Originals });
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
            let job = prepare_size_estimate(&mut s, &[id], &ExportOptions { format, ..Default::default() }).unwrap();
            assert_eq!(job.run(&AtomicBool::new(false)), Err(ONLINE_ONLY.into()), "{format:?}");
        }
        assert_eq!(reads.load(Ordering::Relaxed), 0);
    }

    /// Stopped before it begins, an estimate renders nothing.
    #[test]
    fn a_stopped_estimate_has_no_result() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let job = prepare_size_estimate(&mut s, &[id], &ExportOptions::default()).unwrap();
        assert_eq!(job.run(&AtomicBool::new(true)), Ok(None));
    }
}
