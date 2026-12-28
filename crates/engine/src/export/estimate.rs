//! How large an export will be, before anything is written: one photo is exported in memory with the very settings, and a
//! batch is projected from it by pixels.

use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::{Photo, PhotoId};

use super::prepare::prepare_in_memory;
use super::{ExportFormat, ExportOptions, PreparedExport, output_size};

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
}

/// Pixels `photo`'s file holds: the output's, or for a DNG of the raw data the photo's own.
fn pixels(photo: &Photo, o: &ExportOptions) -> f64 {
    let (w, h) = if o.format.is_rendered() { output_size(photo, o) } else { (photo.width as usize, photo.height as usize) };
    w.max(1) as f64 * h.max(1) as f64
}

/// Set up the estimate of exporting `ids` with `o`. An error when there is nothing to export, when the first photo's own
/// export would be refused, or when it would first run AI Denoise or AI Defringe: that is work for an export the user asked for.
pub fn prepare_size_estimate(session: &mut crate::Session, ids: &[PhotoId], o: &ExportOptions) -> Result<SizeJob, String> {
    let photos: Vec<&Photo> = ids.iter().filter_map(|id| session.catalog.photo(*id)).map(|p| &**p).collect();
    let first = photos.first().ok_or("no photos to export")?.id;
    let mut job = SizeJob {
        sample: None,
        known: 0,
        sample_pixels: photos.first().map_or(1.0, |p| pixels(p, o)),
        pixels: photos.iter().map(|p| pixels(p, o)).sum(),
        photos: photos.len(),
        limit: o.limit_kb.filter(|_| o.format == ExportFormat::Jpeg).map(|kb| u64::from(kb) * 1024),
    };
    if o.format == ExportFormat::Original {
        if photos.iter().any(|p| p.file_size == 0) {
            return Err("the size of an original is not known".into());
        }
        job.known = photos.iter().map(|p| p.file_size).fold(0, u64::saturating_add);
        return Ok(job);
    }
    job.sample = Some(Box::new(prepare_in_memory(session, first, o)?));
    Ok(job)
}

/// Why [`SizeJob::run`] did not render: memory can be free again a moment later, so it is worth another try then.
pub const NO_MEMORY: &str = "there is not enough free memory to work it out";

/// A render of `weight` bytes fits the memory `available`. Where that isn't known (Windows), it has to fit what exports
/// running side by side may take (`shared`).
fn fits(weight: usize, available: Option<u64>, shared: usize) -> bool {
    available.map_or(weight <= shared, |a| weight as u64 <= a)
}

impl SizeJob {
    /// Export the sample in memory, holding its share of the export memory limit, and project the rest. `None` when
    /// `cancel` was set before the render began (one under way finishes). An error when it needs more memory than there is:
    /// nobody asked for this render.
    pub fn run(self, cancel: &AtomicBool) -> Result<Option<SizeEstimate>, String> {
        let SizeJob { sample, known, sample_pixels, pixels, photos, limit } = self;
        let Some(sample) = sample else { return Ok(Some(SizeEstimate { bytes: known, photos, basis: SizeBasis::Originals })) };
        let Some(_held) = crate::memory::export_gate().acquire_unless(sample.weight, cancel) else { return Ok(None) };
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if !fits(sample.weight, crate::memory::available_ram(), crate::memory::export_gate().usage().1) {
            return Err(NO_MEMORY.into());
        }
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

    /// A render nobody asked for never takes more memory than there is, nor, where that isn't known, more than exports share.
    #[test]
    fn a_render_too_large_for_the_memory_is_refused() {
        for (weight, available, shared, ok) in [(5, Some(4), 9, false), (4, Some(4), 1, true), (5, None, 4, false), (4, None, 4, true)] {
            assert_eq!(fits(weight, available, shared), ok, "{weight} {available:?} {shared}");
        }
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
