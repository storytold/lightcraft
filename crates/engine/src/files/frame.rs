//! Geometry probes for sidecars. They never hash pixels or build import metadata.

use std::io::{Read, Seek, SeekFrom};

use lightcraft_raw::sparse::{HeaderPlan, Ranges};

use super::{Orientation, ProbeInfo};

const MAX_FRAME_BYTES: u64 = 512 * 1024 * 1024;
const PREFIX: u64 = 64 * 1024;

pub fn fs_frame_probe() -> crate::media::FileProbe {
    std::sync::Arc::new(|path| {
        let mut file = crate::read_file::open_regular(path).map_err(|e| format!("{path}: {e}"))?;
        let total = file.metadata().map_err(|e| format!("{path}: {e}"))?.len();
        let _permit = crate::memory::work_gate().acquire(usize::try_from(total).unwrap_or(usize::MAX));
        if total > MAX_FRAME_BYTES {
            // Preserve the existing geometry path for unusually large images. The sparse
            // planner's buffer cap limits its allocation, not which photos can be cropped.
            let bytes = crate::read_file::read_open(file, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
            return frame_bytes(&bytes).map_err(|e| format!("{path}: {e}"));
        }
        read_frame(&mut file, total).map(|(info, _)| info).map_err(|e| format!("{path}: {e}"))
    })
}

/// Leave sample ranges unread where the raw reader can prove that its headers suffice. Some
/// formats need samples to determine their developed frame, so they retain a whole-file fallback.
/// The byte count lets synthetic tests check the actual I/O, rather than elapsed time.
fn read_frame(reader: &mut (impl Read + Seek), total: u64) -> Result<(ProbeInfo, u64), String> {
    if total > MAX_FRAME_BYTES {
        return Err("file too large for a sidecar geometry probe".into());
    }
    let len = usize::try_from(total).map_err(|_| "file too large")?;
    let mut bytes = vec![0u8; len];
    let mut loaded = Ranges::new();
    read_ranges(reader, &mut bytes, &mut loaded, &[(0, total.min(PREFIX))])?;
    let mut preview = lightcraft_raw::probe(&bytes).is_some_and(|f| !f.is_supported());
    if lightcraft_raw::probe(&bytes).is_some() || bytes.starts_with(b"II") || bytes.starts_with(b"MM") {
        for _ in 0..128 {
            let plan =
                if preview { lightcraft_raw::sparse::preview_plan(&bytes, &loaded) } else { lightcraft_raw::sparse::header_plan(&bytes, &loaded) };
            match plan {
                HeaderPlan::Need(ranges) => read_ranges(reader, &mut bytes, &mut loaded, ranges.spans())?,
                HeaderPlan::Ready => match frame_bytes(&bytes) {
                    Ok(info) => return Ok((info, loaded.total())),
                    Err(_) if !preview => preview = true,
                    Err(_) => break,
                },
                HeaderPlan::Whole(_) => break,
            }
        }
    }
    let missing = loaded.gaps(0, total);
    read_ranges(reader, &mut bytes, &mut loaded, missing.spans())?;
    frame_bytes(&bytes).map(|info| (info, loaded.total()))
}

fn read_ranges(reader: &mut (impl Read + Seek), bytes: &mut [u8], loaded: &mut Ranges, spans: &[(u64, u64)]) -> Result<(), String> {
    for &(start, end) in spans {
        let (a, b) = (usize::try_from(start).map_err(|_| "header offset too large")?, usize::try_from(end).map_err(|_| "header offset too large")?);
        let dst = bytes.get_mut(a..b).ok_or("header range outside file")?;
        reader.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
        reader.read_exact(dst).map_err(|e| e.to_string())?;
        loaded.insert(start, end);
    }
    Ok(())
}

fn frame_bytes(bytes: &[u8]) -> Result<ProbeInfo, String> {
    let (mut width, mut height, orientation) = if lightcraft_raw::probe(bytes).is_some() {
        match raw_frame(bytes) {
            Ok(raw) => {
                let (w, h) = raw.developed_size();
                (w.max(1) as u32, h.max(1) as u32, raw.orientation)
            }
            Err(Ok(_)) => {
                let (width, height, orientation) = super::preview::embedded_preview_frame(bytes).ok_or("raw without a usable preview")?;
                return Ok(ProbeInfo { width, height, frame_orientation: Some(orientation), ..Default::default() });
            }
            Err(Err(e)) => return Err(e),
        }
    } else {
        let header = lightcraft_codecs::read_header(bytes).map_err(|e| e.to_string())?;
        (header.width, header.height, Orientation::from_exif(header.orientation))
    };
    if orientation.swaps_axes() {
        std::mem::swap(&mut width, &mut height);
    }
    Ok(ProbeInfo { width, height, frame_orientation: Some(orientation), ..Default::default() })
}

/// What a raw's headers say of its frame. A geometry read takes the layout probe: the white balance a raw that records
/// none would have estimated from its samples is no part of its size or orientation, and the buffer here may hold its
/// headers only.
fn raw_frame(bytes: &[u8]) -> Result<lightcraft_raw::RawInfo, Result<String, String>> {
    lightcraft_raw::probe_layout(bytes).map_err(|e| super::probe::preview_reason(bytes, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_raw_frame_probe_skips_samples_and_hashing() {
        let mut seed = 42u32;
        let pixels = (0..800_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 16) & 0x3fff) as u16
            })
            .collect();
        let file = crate::tests_xmp::synthetic_dng_of(1000, 800, "RGGB", pixels, None, Default::default());
        let whole = crate::files::probe_bytes("frame.dng", &file).unwrap();
        let (frame, read) = read_frame(&mut std::io::Cursor::new(&file), file.len() as u64).unwrap();
        assert_eq!(frame.stored_frame(), whole.stored_frame());
        assert!(frame.content_hash.is_none());
        assert!(read < file.len() as u64 / 4, "read {read} of {} bytes", file.len());
    }

    /// Review of #5558: a raw that records no white and has no colour matrix has its white balance estimated from its
    /// samples by the full header probe. A geometry read has no use for it: its raw probe decodes no samples, and the
    /// sparse read of such a raw (its samples left unread) still gives its size and orientation.
    #[test]
    fn a_raw_eligible_for_a_white_estimate_frames_without_decoding_its_samples() {
        let mut seed = 7u32;
        let (w, h) = (1000usize, 800usize);
        let pixels = (0..w * h)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // a cast the estimate can find: red and blue lower than green
                let gain = [0.45, 1.0, 1.0, 0.6][(i / w) % 2 * 2 + i % 2];
                (256.0 + gain * f64::from((seed >> 16) & 0x1fff)) as u16
            })
            .collect();
        let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", pixels, None, Default::default())).unwrap();
        raw.color = lightcraft_raw::ColorData::default();
        raw.wb_multipliers = None;
        raw.orientation = Orientation::Rotate90;
        let file = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
        let estimated = lightcraft_raw::probe_info(&file).unwrap();
        assert!(estimated.color.wb_estimated && estimated.wb_multipliers.is_some(), "the header probe estimates a white for this raw");

        let frame = raw_frame(&file).unwrap();
        assert!(!frame.color.wb_estimated && frame.wb_multipliers.is_none(), "the geometry read decoded the samples");
        assert_eq!((frame.developed_size(), frame.orientation), (estimated.developed_size(), Orientation::Rotate90));

        let (sparse, read) = read_frame(&mut std::io::Cursor::new(&file), file.len() as u64).unwrap();
        assert!(read < file.len() as u64 / 4, "read {read} of {} bytes", file.len());
        let (dw, dh) = estimated.developed_size();
        assert_eq!((sparse.width, sparse.height), (dh as u32, dw as u32), "turned a quarter, the frame swaps its sides");
        assert_eq!(sparse.frame_orientation, Some(Orientation::Rotate90));
    }

    /// A photo whose path became a FIFO with no writer is an error, not a wait for one. Probed on a thread, so that a
    /// regression fails here instead of hanging the run.
    #[test]
    fn a_photo_that_became_a_fifo_is_refused_without_blocking() {
        let dir = crate::tests_xmp::temp_dir("frame-fifo");
        let fifo = dir.join("photo.jpg");
        // (no unsafe code in this crate: the coreutils tool makes the FIFO)
        if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
            eprintln!("skipped: no mkfifo");
            return;
        }
        let path = fifo.to_string_lossy().into_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(fs_frame_probe()(&path));
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(20)).expect("the probe waited for a writer");
        assert!(result.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
