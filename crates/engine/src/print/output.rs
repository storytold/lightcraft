//! Writes composed pages as a print-ready PDF, or as JPEG files ([`write_jpegs`]). Either way each
//! page is converted to the job's colour target (a printer / paper profile, or sRGB / Adobe RGB
//! when the printer manages colour) with its intent, black point compensation and print
//! adjustment ([`crate::print_color`]).
//!
//! In the PDF each page is embedded covering the paper as an ICC-tagged, losslessly compressed
//! 16-bit (or 8-bit) image, and a printer profile is also named as the document's output intent
//! ([`crate::print_pdf`]). A JPEG file holds one page as an 8-bit image at the job's JPEG quality,
//! with the target's profile and the page's resolution embedded; JPEG has no output intent.
use super::{MAX_JOB_PAGES, PageRaster, PrintJob};
use crate::originals::OriginalGuard;
use crate::print_color::PrintColorJob;
use crate::print_pdf::ImageData;
use crate::slideshow_export::{FileOps, PartFile, claim_folder_by, commit_all, sequence_digits, sequence_prefix};
use lightcraft_color::transfer::encode_srgb8;
use lightcraft_color::{REC2020, SRGB};
use lightcraft_pipeline::OutputSpace;
use lightcraft_raster::Rgba8;
use std::io::Write as _;
use std::path::Path;

/// Largest PDF produced, bytes.
const MAX_PDF_BYTES: usize = 256 * 1024 * 1024;

/// A Rec. 2020 page as 8-bit sRGB (out-of-gamut colours are clipped).
pub fn page_to_srgb8(page: &PageRaster) -> Result<Rgba8, String> {
    let (w, h) = (page.width as usize, page.height as usize);
    let n = w.checked_mul(h).ok_or("page too large")?;
    if n == 0 || page.rgb.len() != n.checked_mul(3).ok_or("page too large")? {
        return Err("a page's pixel data does not match its size".into());
    }
    let trc = OutputSpace::Rec2020.trc();
    // 16-bit Rec. 2020 code → linear light, once per code value.
    let lut: Vec<f32> = (0..=u16::MAX).map(|v| trc.decode(f32::from(v) / 65535.0)).collect();
    let m = REC2020.to_space(&SRGB).to_f32();
    let mut out = Rgba8::new(w, h);
    for (dst, src) in out.data.iter_mut().zip(page.rgb.as_chunks::<3>().0) {
        let l = src.map(|v| lut.get(usize::from(v)).copied().unwrap_or(0.0));
        let row = |r: usize| m.get(r).map_or(0.0, |m| m[0] * l[0] + m[1] * l[1] + m[2] * l[2]);
        *dst = [encode_srgb8(row(0)), encode_srgb8(row(1)), encode_srgb8(row(2)), 255];
    }
    Ok(out)
}

/// The PDF for `pages` (all the same size): one page per raster, its MediaBox the paper size in
/// points (`pixels / ppi * 72`) with the image covering it. Each page is converted and compressed
/// in turn, so memory holds one page's device samples at a time.
pub fn write(pages: &[PageRaster], job: &PrintJob, title: &str) -> Result<Vec<u8>, String> {
    let first = pages.first().ok_or("nothing to print")?;
    if pages.len() > MAX_JOB_PAGES {
        return Err(format!("a print is limited to {MAX_JOB_PAGES} pages"));
    }
    if !(first.ppi.is_finite() && first.ppi > 0.0) {
        return Err("a page has no resolution".into());
    }
    let points = |px: u32| f64::from(px) / f64::from(first.ppi) * 72.0;
    let size = (points(first.width), points(first.height));
    let color = PrintColorJob::new(&job.color)?;
    let mut out = Vec::with_capacity(pages.len());
    let mut bytes = 0usize;
    for page in pages {
        if (page.width, page.height) != (first.width, first.height) {
            return Err("all pages of a PDF must be the same size".into());
        }
        let image = color.page_image(page.width, page.height, &page.rgb)?.deflated()?;
        if let ImageData::Flate { data, .. } = &image.data {
            bytes = bytes.saturating_add(data.len());
        }
        if bytes > MAX_PDF_BYTES {
            return Err("the PDF would exceed 256 MiB; lower the print resolution, use 8 bits or print fewer pages".into());
        }
        out.push((size, image));
    }
    color.pdf(out, title)
}

/// The name of a print's JPEG files (`<name>-001.jpg`…): `name`, else the folder's own name when it
/// can name files, else "Print". `name` follows the slideshow's rule for its JPEG files.
pub fn jpeg_name(name: Option<&str>, folder: &str) -> Result<String, String> {
    sequence_prefix(name, Path::new(folder), MAX_JOB_PAGES, "Print")
}

/// `quality` for one print to JPEG files: a whole number from 1 to 100, or none (null or absent)
/// to use the job's own. Shared by `print.exportJpeg` and the app's `app.print`.
pub fn jpeg_quality(quality: Option<&serde_json::Value>) -> Result<Option<u8>, String> {
    match quality.filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => {
            v.as_u64().and_then(|q| u8::try_from(q).ok()).filter(|q| super::JPEG_QUALITY.contains(q)).map(Some).ok_or_else(|| {
                format!("quality must be a whole number from {} to {}, not {v}", super::JPEG_QUALITY.start(), super::JPEG_QUALITY.end())
            })
        }
    }
}

/// What [`write_jpegs`] wrote.
#[derive(Debug)]
pub struct WrittenJpegs {
    /// The files, in page order.
    pub files: Vec<String>,
    /// Their total size, bytes.
    pub bytes: usize,
    /// Things to tell the user about a print that did finish: a replaced file kept at its
    /// `<file>.prev` name because it couldn't be removed.
    pub warnings: Vec<String>,
}

/// Writes `pages` as JPEG files `<name>-001.jpg`, `<name>-002.jpg`… in `folder` (#4675), each in
/// the job's colour target at its JPEG quality, with the profile and resolution embedded.
///
/// Every file is written under a new `.part` name first ([`PartFile::new`]), and once all are
/// written they take their names together ([`commit_all`]); `cancelled` is checked until then. A file already at a page's name
/// waits at `<file>.prev` meanwhile. A failure, or `cancelled`, removes this print's files and
/// moves each replaced file back. If one of those steps fails as well, the error names each page's
/// file name it couldn't put back as it was (it then holds this print's file, or nothing) and the
/// `.prev` file holding what was there before, if anything was. `guard` keeps an
/// original from being replaced. Another JPEG export writing into `folder` (a slideshow's, or
/// another print) refuses this one until it has finished ([`crate::slideshow_export::claim_folder`]).
pub fn write_jpegs(
    pages: &[PageRaster],
    job: &PrintJob,
    folder: &Path,
    name: &str,
    guard: &OriginalGuard,
    cancelled: &dyn Fn() -> bool,
) -> Result<WrittenJpegs, String> {
    write_jpegs_by(pages, job, folder, name, guard, cancelled, &FileOps::REAL)
}

/// [`write_jpegs`] through `ops`, which a test can stop half way.
fn write_jpegs_by(
    pages: &[PageRaster],
    job: &PrintJob,
    folder: &Path,
    name: &str,
    guard: &OriginalGuard,
    cancelled: &dyn Fn() -> bool,
    ops: &FileOps,
) -> Result<WrittenJpegs, String> {
    if pages.is_empty() {
        return Err("nothing to print".into());
    }
    if pages.len() > MAX_JOB_PAGES {
        return Err(format!("a print is limited to {MAX_JOB_PAGES} pages"));
    }
    let color = PrintColorJob::new(&job.color)?;
    color.jpeg_ready()?;
    let digits = sequence_digits(pages.len());
    // the folder is this print's until its files have their names (dropped after `parts`)
    let _claim = claim_folder_by(folder, ops.lock)?;
    let mut parts = Vec::with_capacity(pages.len());
    let mut bytes = 0usize;
    for (i, page) in pages.iter().enumerate() {
        if cancelled() {
            return Err("Print cancelled".into());
        }
        let jpg = color.jpeg(page, job.jpeg_quality)?;
        let target = folder.join(format!("{name}-{:0digits$}.jpg", i + 1));
        guard.check(&target)?;
        let (part, mut f) = PartFile::new(&target)?;
        f.write_all(&jpg).map_err(|e| format!("{}: {e}", part.part.display()))?;
        lightcraft_catalog::safe_file::sync_file(&f).map_err(|e| format!("{}: {e}", part.part.display()))?;
        bytes = bytes.saturating_add(jpg.len());
        parts.push(part);
    }
    if cancelled() {
        return Err("Print cancelled".into());
    }
    let files = parts.iter().map(|p| p.target.to_string_lossy().into_owned()).collect();
    let warnings = commit_all(parts, guard, ops)?;
    Ok(WrittenJpegs { files, bytes, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::compose::rec2020_from_srgb8;
    use crate::slideshow_export::claim_folder;

    fn raster(w: u32, h: u32, srgb: [u8; 3]) -> PageRaster {
        let c = rec2020_from_srgb8(srgb);
        PageRaster { width: w, height: h, ppi: 100.0, rgb: (0..w * h).flat_map(|_| c).collect() }
    }

    #[test]
    fn colours_survive_the_round_trip() {
        for c in [[255u8, 255, 255], [0, 0, 0], [128, 128, 128], [200, 30, 30], [10, 200, 90]] {
            let px = page_to_srgb8(&raster(2, 2, c)).unwrap().data[0];
            for k in 0..3 {
                assert!(px[k].abs_diff(c[k]) <= 1, "{c:?} -> {px:?}");
            }
        }
        assert!(page_to_srgb8(&PageRaster { width: 2, height: 2, ppi: 100.0, rgb: vec![0; 5] }).is_err());
        assert!(page_to_srgb8(&PageRaster { width: 0, height: 2, ppi: 100.0, rgb: vec![] }).is_err());
    }

    #[test]
    fn pdf_pages_have_the_paper_size() {
        let pages = [raster(425, 550, [255, 255, 255]), raster(425, 550, [0, 0, 255])];
        let bytes = write(&pages, &PrintJob::default(), "t").unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("%PDF-"));
        assert!(text.contains("/Count 2"));
        let at = text.find("/MediaBox [").unwrap() + "/MediaBox [".len();
        let nums: Vec<f64> = text[at..].split(']').next().unwrap().split_whitespace().map(|v| v.parse().unwrap()).collect();
        assert_eq!((nums[2], nums[3]), (306.0, 396.0), "4.25 x 5.5 in is 306 x 396 pt");
        assert!(text.contains("/Width 425 /Height 550"));
        // managed by the printer: sRGB, 16 bits, tagged, no output intent
        assert!(text.contains("/ICCBased") && text.contains("/BitsPerComponent 16") && !text.contains("/OutputIntents"));
        assert!(write(&[], &PrintJob::default(), "t").is_err());
        let mixed = [raster(10, 10, [0; 3]), raster(10, 12, [0; 3])];
        assert!(write(&mixed, &PrintJob::default(), "t").is_err());
        let bad = PageRaster { ppi: f32::NAN, ..raster(4, 4, [0; 3]) };
        assert!(write(&[bad], &PrintJob::default(), "t").is_err());
        let zero = PageRaster { ppi: 0.0, ..raster(4, 4, [0; 3]) };
        assert!(write(&[zero], &PrintJob::default(), "t").is_err());
    }

    #[test]
    fn a_printer_profile_is_converted_to_and_named_as_the_output_intent() {
        use crate::print_color::{PrintColorSettings, PrintIntent, PrintProfile};
        let dir = std::env::temp_dir().join(format!("lc-print-output-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let icc = dir.join("Lustre Paper.icc");
        std::fs::write(&icc, lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::AdobeRgb)).unwrap();
        let color =
            PrintColorSettings { profile: PrintProfile::Icc { path: icc }, intent: PrintIntent::Relative, sixteen_bit: false, ..Default::default() };
        let job = PrintJob { color, ..Default::default() };
        let bytes = write(&[raster(20, 30, [200, 30, 30])], &job, "Lustre").unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/OutputIntents") && text.contains("/DestOutputProfile"), "{}", &text[..text.len().min(500)]);
        assert!(text.contains("/BitsPerComponent 8") && text.contains("/Title (Lustre)"));
        // a profile that isn't one fails the print and says which file
        std::fs::write(dir.join("Junk.icc"), [7u8; 200]).unwrap();
        let junk = PrintJob {
            color: PrintColorSettings { profile: PrintProfile::Icc { path: dir.join("Junk.icc") }, ..Default::default() },
            ..Default::default()
        };
        let err = write(&[raster(2, 2, [0; 3])], &junk, "t").unwrap_err();
        assert!(err.contains("Junk"), "{err}");
    }

    /// The width and height in a JPEG's frame header, and its JFIF density in dots per inch.
    fn jpeg_size_and_ppi(jpg: &[u8]) -> ((u16, u16), u16) {
        let be = |i: usize| u16::from_be_bytes([jpg[i], jpg[i + 1]]);
        let sof = jpg.windows(2).position(|w| w == [0xFF, 0xC0]).expect("a baseline frame header");
        let jfif = jpg.windows(5).position(|w| w == b"JFIF\0").expect("a JFIF segment");
        assert_eq!(jpg[jfif + 7], 1, "density in dots per inch");
        ((be(sof + 7), be(sof + 5)), be(jfif + 8))
    }

    /// Print to JPEG files (#4675): one file per page, `<name>-001.jpg`…, at the page's pixels and
    /// resolution, with the colour target's profile; nothing is left behind when it's cancelled.
    #[test]
    fn pages_become_numbered_jpeg_files() {
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pages = [raster(425, 550, [255, 255, 255]), raster(425, 550, [200, 30, 30])];
        let job = PrintJob { jpeg_quality: 80, ..PrintJob::default() };
        let guard = OriginalGuard::default();
        let WrittenJpegs { files, bytes, warnings } = write_jpegs(&pages, &job, &dir, "Proofs", &guard, &|| false).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(files, [dir.join("Proofs-001.jpg"), dir.join("Proofs-002.jpg")].map(|p| p.to_string_lossy().into_owned()));
        let mut total = 0;
        for file in &files {
            let jpg = std::fs::read(file).unwrap();
            total += jpg.len();
            assert!(jpg.starts_with(&[0xFF, 0xD8]), "{file}");
            assert_eq!(jpeg_size_and_ppi(&jpg), ((425, 550), 100), "{file}");
            assert!(jpg.windows(12).any(|w| w == b"ICC_PROFILE\0"), "{file}: the sRGB profile is embedded");
        }
        assert_eq!(bytes, total);
        assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part")));
        // cancelled after the first page: no file and no part file stays
        let again = dir.join("again");
        let calls = std::cell::Cell::new(0);
        let cancel = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        assert!(write_jpegs(&pages, &job, &again, "Proofs", &guard, &cancel).is_err());
        assert_eq!(std::fs::read_dir(&again).unwrap().count(), 0, "nothing left behind");
        assert!(write_jpegs(&[], &job, &again, "Proofs", &guard, &|| false).is_err());
        // a name is a plain file name: no path, drive or reserved character; a folder whose name
        // can't name files gives "Print"
        let long = "é".repeat(121);
        for bad in ["a/b", "a\\b", "D:lab", "", "x\u{0}y", long.as_str()] {
            assert!(jpeg_name(Some(bad), "/tmp/out").is_err(), "{bad:?}");
        }
        assert_eq!(jpeg_name(Some(" Lab order "), "/tmp/out").unwrap(), "Lab order");
        // 240 bytes: `<name>-001.jpg.part` still fits (#4676 review), given or from the folder
        let wide = "é".repeat(120);
        assert_eq!(jpeg_name(Some(&wide), "/tmp/out").unwrap(), wide);
        assert_eq!(jpeg_name(None, &format!("/tmp/{wide}")).unwrap(), wide);
        // a prefix only starts file names: ".." gives "..-001.jpg" in the folder, not its parent
        assert_eq!(jpeg_name(Some(".."), "/tmp/out").unwrap(), "..");
        assert_eq!(jpeg_name(None, "/tmp/Proofs").unwrap(), "Proofs");
        assert_eq!(jpeg_name(None, "/tmp/a:b").unwrap(), "Print");
        assert_eq!(jpeg_name(None, "/").unwrap(), "Print");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pages take their names together (#4676 review): a print that fails at any rename, or
    /// that a target refuses, leaves none of its files and every file it would replace as it was.
    #[test]
    fn a_print_that_fails_while_naming_leaves_the_folder_as_it_was() {
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-commit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let guard = OriginalGuard::default();
        let names: Vec<String> = (1..=3).map(|i| format!("Proofs-00{i}.jpg")).collect();
        let listing = || {
            let mut v: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        };
        let reset = || {
            for e in std::fs::read_dir(&dir).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() { std::fs::remove_dir_all(&path).unwrap() } else { std::fs::remove_file(&path).unwrap() }
            }
            std::fs::write(dir.join(&names[0]), b"old 1").unwrap();
            std::fs::write(dir.join(&names[1]), b"old 2").unwrap();
        };
        let staged = || {
            names
                .iter()
                .map(|n| {
                    let (part, mut f) = PartFile::new(&dir.join(n)).unwrap();
                    f.write_all(b"new").unwrap();
                    part
                })
                .collect::<Vec<_>>()
        };
        let as_it_was = |why: &str| {
            assert_eq!(listing(), [names[0].as_str(), names[1].as_str()], "{why}");
            assert_eq!(std::fs::read(dir.join(&names[0])).unwrap(), b"old 1", "{why}");
            assert_eq!(std::fs::read(dir.join(&names[1])).unwrap(), b"old 2", "{why}");
        };
        // a rename that fails once at each step: moving a file aside, or a page taking its name
        for fails_at in ["Proofs-002.jpg.prev", "Proofs-002.jpg", "Proofs-003.jpg"] {
            reset();
            let failed = std::cell::Cell::new(false);
            let rename = |from: &Path, to: &Path| {
                if !failed.get() && to.file_name().is_some_and(|n| n == fails_at) {
                    failed.set(true);
                    return Err(std::io::Error::other("refused"));
                }
                std::fs::rename(from, to)
            };
            let err = commit_all(staged(), &guard, &FileOps { rename: &rename, give: &rename, ..FileOps::REAL }).unwrap_err();
            assert!(err.contains("refused") && !err.contains("put back"), "{fails_at}: {err}");
            as_it_was(fails_at);
        }
        // a name that refuses every rename: the error says which file could not go back, the
        // name is left empty, and what it held waits at its `.prev` name
        reset();
        let rename = |from: &Path, to: &Path| {
            if to.file_name().is_some_and(|n| n == "Proofs-002.jpg") { Err(std::io::Error::other("refused")) } else { std::fs::rename(from, to) }
        };
        let err = commit_all(staged(), &guard, &FileOps { rename: &rename, give: &rename, ..FileOps::REAL }).unwrap_err();
        assert!(err.contains("Proofs-002.jpg could not be put back from") && err.contains("Proofs-002.jpg.prev"), "{err}");
        assert_eq!(std::fs::read(dir.join("Proofs-002.jpg.prev")).unwrap(), b"old 2");
        assert!(!dir.join(&names[1]).exists(), "no file of this print is left at the name");
        assert_eq!(std::fs::read(dir.join(&names[0])).unwrap(), b"old 1");
        // refused before any rename: a folder by a page's name, or something at a `.prev` name
        reset();
        std::fs::create_dir(dir.join(&names[2])).unwrap();
        let err = commit_all(staged(), &guard, &FileOps::REAL).unwrap_err();
        assert!(err.contains("a folder has this name"), "{err}");
        std::fs::remove_dir(dir.join(&names[2])).unwrap();
        as_it_was("a folder");
        // a `.prev` already there (an earlier export may have left it), whether or not its file is
        for prev in ["Proofs-002.jpg.prev", "Proofs-003.jpg.prev"] {
            std::fs::write(dir.join(prev), b"mine").unwrap();
            let err = commit_all(staged(), &guard, &FileOps::REAL).unwrap_err();
            assert!(err.contains(prev) && err.contains("is in the way"), "{err}");
            assert_eq!(std::fs::read(dir.join(prev)).unwrap(), b"mine");
            std::fs::remove_file(dir.join(prev)).unwrap();
            as_it_was(prev);
        }
        // the last page fails and then a page already named can't be removed: the error names
        // that file and the `.prev` that holds what it replaced, and the rest still goes back
        reset();
        let rename = |from: &Path, to: &Path| {
            if to.file_name().is_some_and(|n| n == "Proofs-003.jpg") { Err(std::io::Error::other("refused")) } else { std::fs::rename(from, to) }
        };
        let remove = |path: &Path| {
            if path.file_name().is_some_and(|n| n == "Proofs-002.jpg") { Err(std::io::Error::other("busy")) } else { std::fs::remove_file(path) }
        };
        let err = commit_all(staged(), &guard, &FileOps { rename: &rename, give: &rename, remove: &remove, ..FileOps::REAL }).unwrap_err();
        assert!(err.contains("Proofs-002.jpg from this export could not be removed: busy"), "{err}");
        assert!(err.contains("what this export replaced is at") && err.contains("Proofs-002.jpg.prev"), "{err}");
        assert_eq!(std::fs::read(dir.join(&names[1])).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("Proofs-002.jpg.prev")).unwrap(), b"old 2");
        assert_eq!(std::fs::read(dir.join(&names[0])).unwrap(), b"old 1");
        assert!(!dir.join(&names[2]).exists());
        // a page someone else removed meanwhile counts as removed: what it replaced goes back
        reset();
        let rename = |from: &Path, to: &Path| {
            if to.file_name().is_some_and(|n| n == "Proofs-003.jpg") {
                std::fs::remove_file(dir.join(&names[0])).unwrap();
                return Err(std::io::Error::other("refused"));
            }
            std::fs::rename(from, to)
        };
        let err = commit_all(staged(), &guard, &FileOps { rename: &rename, give: &rename, ..FileOps::REAL }).unwrap_err();
        assert!(err.contains("refused") && !err.contains("could not"), "{err}");
        as_it_was("a page removed meanwhile");
        // done: the replaced files are gone, and only the three pages are left
        reset();
        assert!(commit_all(staged(), &guard, &FileOps::REAL).unwrap().is_empty());
        assert_eq!(listing(), names);
        assert!(names.iter().all(|n| std::fs::read(dir.join(n)).unwrap() == b"new"));
        // done, but a replaced file can't be removed: it's kept at its `.prev` name and the
        // export says so, and the next export there refuses until it's moved
        reset();
        let remove = |path: &Path| {
            if path.extension().is_some_and(|e| e == "prev") { Err(std::io::Error::other("busy")) } else { std::fs::remove_file(path) }
        };
        let warnings = commit_all(staged(), &guard, &FileOps { remove: &remove, ..FileOps::REAL }).unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("Proofs-001.jpg.prev") && warnings[0].contains("busy"), "{warnings:?}");
        assert!(names.iter().all(|n| std::fs::read(dir.join(n)).unwrap() == b"new"));
        assert_eq!(std::fs::read(dir.join("Proofs-001.jpg.prev")).unwrap(), b"old 1");
        assert!(commit_all(staged(), &guard, &FileOps::REAL).unwrap_err().contains("is in the way"));
        // a replaced file someone else already removed is no warning
        reset();
        let remove = |path: &Path| {
            if path.extension().is_some_and(|e| e == "prev") {
                std::fs::remove_file(path).unwrap();
                return Err(std::io::ErrorKind::NotFound.into());
            }
            std::fs::remove_file(path)
        };
        assert_eq!(commit_all(staged(), &guard, &FileOps { remove: &remove, ..FileOps::REAL }).unwrap(), Vec::<String>::new());
        assert_eq!(listing(), names);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Another program, or another kind of export, can save to a page's name while the pages take
    /// theirs (#4676 review): a print that fails then leaves that file, and what it replaced there
    /// itself at the `.prev` name.
    #[test]
    fn a_print_that_fails_leaves_files_saved_there_meanwhile() {
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let guard = OriginalGuard::default();
        let page = |i: usize| dir.join(format!("Proofs-00{i}.jpg"));
        let prev = |i: usize| dir.join(format!("Proofs-00{i}.jpg.prev"));
        let staged = || {
            (1..=3)
                .map(|i| {
                    let (part, mut f) = PartFile::new(&page(i)).unwrap();
                    f.write_all(b"new").unwrap();
                    part
                })
                .collect::<Vec<_>>()
        };
        // the other program's file: as long as this print's, so its length doesn't tell it apart
        let replace = |i: usize| {
            std::fs::write(dir.join("theirs.tmp"), b"own").unwrap();
            std::fs::rename(dir.join("theirs.tmp"), page(i)).unwrap();
        };
        let overwrite = |i: usize| std::fs::write(page(i), b"longer").unwrap();
        let ways: [(&dyn Fn(usize), &[u8]); 2] = [(&replace, b"own"), (&overwrite, b"longer")];
        for (save, bytes) in ways {
            // page 1 was replaced after it got its name, then page 3 fails
            std::fs::write(page(1), b"old 1").unwrap();
            std::fs::write(page(2), b"old 2").unwrap();
            let give = |from: &Path, to: &Path| {
                if to == page(3) {
                    save(1);
                    return Err(std::io::Error::other("refused"));
                }
                crate::slideshow_export::fs_give(from, to)
            };
            let err = commit_all(staged(), &guard, &FileOps { give: &give, ..FileOps::REAL }).unwrap_err();
            assert!(err.contains("refused") && err.contains("Proofs-001.jpg was changed or replaced meanwhile"), "{err}");
            assert!(err.contains("Proofs-001.jpg.prev") && !err.contains("Proofs-002.jpg"), "{err}");
            assert_eq!(std::fs::read(page(1)).unwrap(), bytes);
            assert_eq!(std::fs::read(prev(1)).unwrap(), b"old 1");
            assert_eq!(std::fs::read(page(2)).unwrap(), b"old 2");
            assert!(!page(3).exists() && !prev(2).exists());
            std::fs::remove_file(prev(1)).unwrap();
        }
        // another program writes into page 1 the moment it has its name
        std::fs::write(page(1), b"old 1").unwrap();
        let give = |from: &Path, to: &Path| {
            if to == page(3) {
                return Err(std::io::Error::other("refused"));
            }
            crate::slideshow_export::fs_give(from, to)?;
            if to == page(1) { std::fs::write(to, b"longer") } else { Ok(()) }
        };
        let err = commit_all(staged(), &guard, &FileOps { give: &give, ..FileOps::REAL }).unwrap_err();
        assert!(err.contains("Proofs-001.jpg was changed or replaced meanwhile"), "{err}");
        assert_eq!(std::fs::read(page(1)).unwrap(), b"longer");
        std::fs::remove_file(prev(1)).unwrap();
        // a page that can't be looked at stays, and the error doesn't say that it was changed
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |m: u32| std::fs::set_permissions(page(1), std::fs::Permissions::from_mode(m)).unwrap();
            std::fs::write(page(1), b"old 1").unwrap();
            let readable = std::cell::Cell::new(false);
            let give = |from: &Path, to: &Path| {
                if to == page(3) {
                    mode(0);
                    readable.set(std::fs::File::open(page(1)).is_ok());
                    return Err(std::io::Error::other("refused"));
                }
                crate::slideshow_export::fs_give(from, to)
            };
            let err = commit_all(staged(), &guard, &FileOps { give: &give, ..FileOps::REAL }).unwrap_err();
            // root reads it anyway
            if !readable.get() {
                assert!(err.contains("Proofs-001.jpg could not be checked") && !err.contains("changed or replaced"), "{err}");
                mode(0o644);
                assert_eq!(std::fs::read(page(1)).unwrap(), b"new");
                std::fs::remove_file(prev(1)).unwrap();
            }
        }
        // a file saved at page 2's name just before the page would take it: that page fails, and
        // what page 2 replaced can't go back either
        std::fs::write(page(1), b"old 1").unwrap();
        std::fs::write(page(2), b"old 2").unwrap();
        let give = |from: &Path, to: &Path| {
            if to == page(2) && from.extension().is_some_and(|e| e == "part") {
                replace(2);
            }
            crate::slideshow_export::fs_give(from, to)
        };
        let err = commit_all(staged(), &guard, &FileOps { give: &give, ..FileOps::REAL }).unwrap_err();
        assert!(err.contains("Proofs-002.jpg: another program saved a file there meanwhile"), "{err}");
        assert!(err.contains("Proofs-002.jpg could not be put back from"), "{err}");
        assert_eq!(std::fs::read(page(1)).unwrap(), b"old 1");
        assert_eq!(std::fs::read(page(2)).unwrap(), b"own");
        assert_eq!(std::fs::read(prev(2)).unwrap(), b"old 2");
        // no staged file is left, and nothing else
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        left.sort();
        assert_eq!(left, [page(1), page(2), prev(2)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two JPEG exports never write one folder at once (#4676 review): while one holds it, another
    /// (print's or a slideshow's) is refused before it stages a file, however the folder is spelt,
    /// and the folder is free again once the first has finished, failed or been cancelled.
    #[test]
    fn a_folder_another_export_is_writing_is_refused() {
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pages = [raster(40, 30, [255, 255, 255])];
        let job = PrintJob::default();
        let guard = OriginalGuard::default();
        let held = claim_folder(&dir).unwrap();
        for spelt in [dir.clone(), dir.join(".")] {
            let err = write_jpegs(&pages, &job, &spelt, "Proofs", &guard, &|| false).unwrap_err();
            assert!(err.contains("another export is writing JPEG files"), "{err}");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing staged beside the lock");
        drop(held);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the lock's file goes with it");
        assert_eq!(write_jpegs(&pages, &job, &dir, "Proofs", &guard, &|| false).unwrap().files.len(), 1);
        // a failed or cancelled print lets the folder go too
        assert!(write_jpegs(&pages, &job, &dir, "Proofs", &guard, &|| true).is_err());
        drop(claim_folder(&dir).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same between two processes (#4676 review), the app and `lightcraft-cli` say, both printing
    /// the page `Proofs-001.jpg`: the other one is stopped where the old page waits at `.prev` and the
    /// new one has no name yet. A print here is refused and takes nothing. When that process has
    /// finished, or was killed, the folder is free again.
    #[test]
    fn a_folder_another_process_is_writing_is_refused() {
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let (page, prev, part) = (out.join("Proofs-001.jpg"), out.join("Proofs-001.jpg.prev"), out.join("Proofs-001.jpg.part"));
        std::fs::write(&page, b"the old page").unwrap();
        let pages = [raster(40, 30, [255, 255, 255])];
        let print = || write_jpegs(&pages, &PrintJob::default(), &out, "Proofs", &OriginalGuard::default(), &|| false);
        let names = || {
            let mut n: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            n.sort();
            n
        };
        for killed in [true, false] {
            for signal in ["naming", "go"] {
                let _ = std::fs::remove_file(dir.join(signal));
            }
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "print::output::tests::printing_child", "--ignored", "--test-threads=1"])
                .env("LC_PRINT_JPEG_CHILD_DIR", &dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !dir.join("naming").exists() {
                assert!(child.try_wait().unwrap().is_none(), "the child exited before it named its page");
                assert!(std::time::Instant::now() < deadline, "the child never got to naming its page");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let here = print();
            let meanwhile = names();
            if killed {
                child.kill().unwrap();
            } else {
                std::fs::write(dir.join("go"), b"").unwrap();
            }
            let status = child.wait().unwrap();
            assert!(here.as_ref().is_err_and(|e| e.contains("another export is writing JPEG files")), "{here:?}");
            assert_eq!(meanwhile, [".lightcraft-export.lock", "Proofs-001.jpg.part", "Proofs-001.jpg.prev"], "nothing of the other's is taken");
            assert_eq!(status.success(), !killed);
            if killed {
                // the lock is free, and the old page the crash left at `.prev` is still not written over
                let e = print().unwrap_err();
                assert!(e.contains("is in the way"), "{e}");
                assert_eq!(std::fs::read(&prev).unwrap(), b"the old page");
                std::fs::rename(&prev, &page).unwrap();
                std::fs::remove_file(&part).unwrap();
                assert_eq!(names(), ["Proofs-001.jpg"], "the crashed export's lock file is gone too");
            } else {
                assert!(std::fs::read(&page).unwrap().starts_with(&[0xff, 0xd8]), "the other process's page");
                print().unwrap();
                assert_eq!(names(), ["Proofs-001.jpg"]);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Run by [`a_folder_another_process_is_writing_is_refused`] in a child process: a print that
    /// stops before its page takes its name, says so, and goes on once told to.
    #[test]
    #[ignore = "helper process"]
    fn printing_child() {
        let Some(dir) = std::env::var_os("LC_PRINT_JPEG_CHILD_DIR").map(std::path::PathBuf::from) else { return };
        let rename = |from: &Path, to: &Path| {
            if from.extension().is_some_and(|e| e == "part") {
                std::fs::write(dir.join("naming"), b"")?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while !dir.join("go").exists() {
                    assert!(std::time::Instant::now() < deadline, "never told to go on");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            std::fs::rename(from, to)
        };
        let ops = FileOps { rename: &rename, give: &rename, ..FileOps::REAL };
        let pages = [raster(40, 30, [0, 0, 0])];
        write_jpegs_by(&pages, &PrintJob::default(), &dir.join("out"), "Proofs", &OriginalGuard::default(), &|| false, &ops).unwrap();
    }

    /// A lock file another user's export left in a shared folder can only be read: it is locked all
    /// the same, and while it is held a print is refused as usual.
    #[cfg(unix)]
    #[test]
    fn a_lock_file_that_is_only_readable_still_locks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-readonly-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = dir.join(".lightcraft-export.lock");
        std::fs::write(&lock, b"").unwrap();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o444)).unwrap();
        let print = || write_jpegs(&[raster(40, 30, [255, 255, 255])], &PrintJob::default(), &dir, "Proofs", &OriginalGuard::default(), &|| false);
        let other = std::fs::File::open(&lock).unwrap();
        other.try_lock().unwrap();
        let e = print().unwrap_err();
        assert!(e.contains("another export is writing JPEG files"), "{e}");
        other.unlock().unwrap();
        assert_eq!(print().unwrap().files.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that is somebody else's at the lock's name is never removed (#4676 review): the print is
    /// refused and says so. One a crashed export left is taken over, and goes at the end.
    #[test]
    fn a_file_of_someone_else_at_the_lock_s_name_stays() {
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-foreign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = dir.join(".lightcraft-export.lock");
        let print = || write_jpegs(&[raster(40, 30, [255, 255, 255])], &PrintJob::default(), &dir, "Proofs", &OriginalGuard::default(), &|| false);
        // what an export's lock file holds while it runs
        let held = claim_folder(&dir).unwrap();
        #[cfg(unix)]
        let mark = std::fs::read(&lock).unwrap();
        drop(held);
        #[cfg(unix)]
        let foreign = [b"my notes".to_vec(), [mark.as_slice(), b"and more"].concat(), mark[1..].to_vec()];
        #[cfg(not(unix))]
        let foreign = [b"my notes".to_vec()];
        for theirs in foreign {
            std::fs::write(&lock, &theirs).unwrap();
            let e = print().unwrap_err();
            assert!(e.contains("isn't LightCraft's"), "{e}");
            assert_eq!(std::fs::read(&lock).unwrap(), theirs);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing else was written");
        }
        #[cfg(unix)]
        std::fs::write(&lock, &mark).unwrap();
        #[cfg(not(unix))]
        std::fs::write(&lock, b"").unwrap();
        assert_eq!(print().unwrap().files.len(), 1);
        assert!(!lock.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the lock can't be had, a print stops before it writes anything (#4676 review): the page
    /// that is there and a `.prev` an earlier export left stay as they are. Where the file system has
    /// no locks at all, the file itself keeps a second export out.
    #[test]
    fn a_print_without_its_lock_writes_nothing() {
        use std::fs::TryLockError;
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-nolock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (page, prev, lock) = (dir.join("Proofs-001.jpg"), dir.join("Proofs-001.jpg.prev"), dir.join(".lightcraft-export.lock"));
        let print = |fail: std::io::ErrorKind| {
            let lock = move |_: &std::fs::File| Err(TryLockError::Error(fail.into()));
            let ops = FileOps { lock: &lock, ..FileOps::REAL };
            write_jpegs_by(&[raster(40, 30, [255, 255, 255])], &PrintJob::default(), &dir, "Proofs", &OriginalGuard::default(), &|| false, &ops)
        };
        std::fs::write(&page, b"the old page").unwrap();
        std::fs::write(&prev, b"an older one").unwrap();
        let e = print(std::io::ErrorKind::Other).unwrap_err();
        assert!(e.contains("can't lock it, so nothing was exported"), "{e}");
        assert_eq!((std::fs::read(&page).unwrap(), std::fs::read(&prev).unwrap()), (b"the old page".to_vec(), b"an older one".to_vec()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing staged, no lock file left");

        // no locks: one export at a time goes on
        std::fs::remove_file(&prev).unwrap();
        let none = |_: &std::fs::File| Err(TryLockError::Error(std::io::ErrorKind::Unsupported.into()));
        let first = crate::slideshow_export::FolderLock::take(&dir, &none).unwrap();
        let e = print(std::io::ErrorKind::Unsupported).unwrap_err();
        assert!(e.contains("another export is writing JPEG files") && e.contains("delete"), "{e}");
        assert_eq!(std::fs::read(&page).unwrap(), b"the old page");
        drop(first);
        assert_eq!(print(std::io::ErrorKind::Unsupported).unwrap().files.len(), 1);
        assert!(std::fs::read(&page).unwrap().starts_with(&[0xff, 0xd8]) && !lock.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only the lock of the file at the name counts: threads that take and drop the claim as fast as
    /// they can, past this process's own list, never hold it two at a time, and no file is left.
    #[test]
    fn the_folder_lock_is_never_held_twice() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (holders, taken) = (AtomicU32::new(0), AtomicU32::new(0));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..500 {
                        if let Ok(_lock) = crate::slideshow_export::FolderLock::take(&dir, FileOps::REAL.lock) {
                            assert_eq!(holders.fetch_add(1, Ordering::SeqCst), 0, "held twice");
                            taken.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_micros(50));
                            holders.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                });
            }
        });
        assert!(taken.load(Ordering::SeqCst) > 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A print never opens or removes what is already at its staging name, whether the print
    /// finishes or is cancelled: a file of another program, a catalogued photo, or a link (#4676
    /// review).
    #[test]
    fn a_print_leaves_what_is_at_its_staging_name() {
        let dir = std::env::temp_dir().join(format!("lc-print-jpeg-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pages = [raster(40, 50, [255, 255, 255])];
        let (first, second) = (dir.join("Proofs-001.jpg.part"), dir.join("Proofs-001.jpg.2.part"));
        std::fs::write(&first, b"another export").unwrap();
        std::fs::write(&second, b"a photo").unwrap();
        let mut guard = OriginalGuard::default();
        guard.add(&second, "Proofs-001.jpg.2.part");
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        let before = names();
        // cancelled once its page is staged
        let asked = std::cell::Cell::new(0);
        let cancel = || asked.replace(asked.get() + 1) > 0;
        assert!(write_jpegs(&pages, &PrintJob::default(), &dir, "Proofs", &guard, &cancel).is_err());
        assert_eq!(names(), before, "only the print's own staged file is removed");
        let files = write_jpegs(&pages, &PrintJob::default(), &dir, "Proofs", &guard, &|| false).unwrap().files;
        assert!(std::fs::read(&files[0]).unwrap().starts_with(&[0xFF, 0xD8]));
        assert_eq!(names().len(), before.len() + 1);
        assert_eq!(std::fs::read(&first).unwrap(), b"another export");
        assert_eq!(std::fs::read(&second).unwrap(), b"a photo");
        #[cfg(unix)]
        {
            // a link planted there is not written through
            std::fs::remove_file(&first).unwrap();
            std::os::unix::fs::symlink(&second, &first).unwrap();
            write_jpegs(&pages, &PrintJob::default(), &dir, "Proofs", &guard, &|| false).unwrap();
            assert_eq!(std::fs::read(&second).unwrap(), b"a photo");
            assert!(std::fs::symlink_metadata(&first).unwrap().file_type().is_symlink());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
