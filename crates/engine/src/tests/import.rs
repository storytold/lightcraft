//! Import: recursive folders, duplicate detection by content, add vs copy into the library.

use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use crate::Session;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-import-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    // Tests that take a folder "offline" rename it to this sibling; a left-over one (from a run
    // whose process id is reused) is non-empty and would make that rename fail.
    let _ = std::fs::remove_dir_all(d.with_extension("offline"));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The clock these tests run on; an undated file is pinned to it too (see `write_png`).
const CLOCK: &str = "2026-01-14T05:58:48";

/// A small procedural PNG (distinct per seed).
fn write_png(path: &Path, seed: u8) {
    write_png_sized(path, seed, 48, 32);
}

/// [`write_png`] of another size: a replaced file is noticed by its size, as probes kept from a scan are.
fn write_png_sized(path: &Path, seed: u8, w: usize, h: usize) {
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    // Undated files take the file's date, read in the host's zone (issue #2284), so the file is
    // pinned to the instant this machine reads as the tests' clock time rather than to a fixed one.
    let secs = crate::import::local_instant(CLOCK).and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

fn exif_clock_block(original: Option<&str>, digitized: Option<&str>) -> Vec<u8> {
    use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value};

    let mut exif = IfdBuilder::new();
    if let Some(value) = original {
        exif.set(0x9003, Value::Ascii(value.into()));
    }
    if let Some(value) = digitized {
        exif.set(0x9004, Value::Ascii(value.into()));
    }
    let mut ifd0 = IfdBuilder::new();
    ifd0.set_child(0x8769, exif);
    TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
}

fn write_png_with_metadata(path: &Path, seed: u8, exif: Option<&[u8]>, xmp: Option<&str>) {
    let (w, h) = (48usize, 32usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let metadata = lightcraft_codecs::EncodeMeta { exif, xmp, ..Default::default() };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &metadata).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    // Keep the same known file-date fallback as write_png, distinct from the regression timestamp.
    let secs = crate::import::local_instant(CLOCK).and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

/// A RW2 for the import tests: the ISO fields it holds are the arguments.
fn rw2_iso_fixture(private_iso: u16, standard_iso: Option<u16>, preview_iso: Option<u16>) -> Vec<u8> {
    use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t};

    // JpgFromRaw (IFD0 tag 0x002e) carrying the full Exif of the camera JPEG, as newer Panasonic bodies write it.
    let jpg_from_raw = preview_iso.map(|iso| {
        let mut exif = IfdBuilder::new();
        exif.set(t::ISO_SPEED, Value::Short(vec![iso]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set_child(t::EXIF_IFD, exif);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap());
        let mut jpg = vec![0xff, 0xd8, 0xff, 0xe1];
        jpg.extend(((app1.len() + 2) as u16).to_be_bytes());
        jpg.extend(app1);
        jpg.extend([0xff, 0xda, 0, 2, 0xff, 0xd9]);
        jpg
    });
    let build = |raw_offset: u32| {
        let mut exif = IfdBuilder::new();
        if let Some(iso) = standard_iso {
            exif.set(t::ISO_SPEED, Value::Short(vec![iso]));
        }
        let mut ifd0 = IfdBuilder::new();
        for (tag, value) in [
            (0x0002, 8),  // sensor width
            (0x0003, 8),  // sensor height
            (0x0009, 1),  // CFA pattern
            (0x000a, 12), // bits per sample
            (0x002d, 2),  // packed 12-bit raw blocks
        ] {
            ifd0.set(tag, Value::Short(vec![value]));
        }
        ifd0.set(0x0017, Value::Short(vec![private_iso]));
        ifd0.set(0x0118, Value::Long(vec![raw_offset]));
        if let Some(jpg) = &jpg_from_raw {
            ifd0.set(0x002e, Value::Undefined(jpg.clone()));
        }
        ifd0.set(t::MAKE, Value::Ascii("Panasonic".into()));
        ifd0.set(t::MODEL, Value::Ascii("DMC-GF6".into()));
        ifd0.set_child(t::EXIF_IFD, exif);
        let mut bytes = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();
        bytes[2] = b'U'; // IIU\0 RW2 signature
        bytes
    };
    let raw_offset = build(0).len().div_ceil(16) * 16;
    let mut bytes = build(raw_offset as u32);
    bytes.resize(raw_offset, 0);
    // 8 x 8 samples in packed 12-bit blocks: ceil(64 / 10) 16-byte blocks.
    bytes.resize(raw_offset + 7 * 16, 0);
    bytes
}

fn ids(v: &Value, key: &str) -> usize {
    v[key].as_array().map(Vec::len).unwrap_or(0)
}

#[test]
fn recursive_discovery_includes_sony_sr2_and_srf_case_insensitively() {
    let src = temp_dir("sony-discovery");
    std::fs::create_dir_all(src.join("trip/day2")).unwrap();
    let names = ["r1.SR2", "f828.srf", "trip/r1.sr2", "trip/f828.SRF", "trip/day2/r1.Sr2", "trip/day2/f828.SrF", "control.JPG"];
    // one component at a time: `join("trip/r1.sr2")` keeps the `/`, discovery yields the platform's separator
    let mut expected: Vec<String> =
        names.iter().map(|name| name.split('/').fold(src.clone(), |p, c| p.join(c)).to_string_lossy().into_owned()).collect();
    for path in &expected {
        std::fs::write(path, b"discovery only, not a decoded photo").unwrap();
    }
    std::fs::write(src.join("trip/notes.txt"), b"not a photo").unwrap();

    let mut found = crate::import::expand(&[src.to_string_lossy().into_owned()], None);
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(crate::import::expand(&expected, None), expected, "folder and direct discovery agree");
    std::fs::remove_dir_all(src).unwrap();
}

/// A file that was only browsed (Local) is not "already in the library": the scan offers it, and
/// importing it brings the browsed record (with its edits) into the library.
#[test]
fn a_browsed_photos_own_file_is_offered_and_joins_the_library_when_imported() {
    let src = temp_dir("browsed-own");
    let f = src.join("a.png");
    write_png(&f, 75);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [f], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 3})).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [f]})).unwrap();
    assert_eq!(scan["duplicates"], 0, "{scan}");
    assert_eq!(scan["candidates"][0]["duplicate"], Value::Null, "{scan}");
    assert_eq!(scan["candidates"][0]["existing"], id, "the candidate still names the browsed record: {scan}");
    assert_eq!(scan["candidates"][0]["local"], true, "and says it was only browsed: {scan}");
    let r = s.execute("library.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"], json!([id]), "{r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.local && p.rating == 3, "the same record, now in the library, edits kept");
    let scan = s.execute("library.importPreview", &json!({"paths": [f]})).unwrap();
    assert_eq!(scan["duplicates"], 1, "now it is in the library: {scan}");
    let _ = std::fs::remove_dir_all(src);
}

/// A browse record in Recently Deleted still counts as the path's: the scan lists the file as it did,
/// not as a new browsed file.
#[test]
fn a_deleted_browse_record_still_counts_as_the_files_own() {
    let src = temp_dir("browsed-deleted");
    let f = src.join("a.png");
    write_png(&f, 76);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [f], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [f]})).unwrap();
    assert_eq!(scan["candidates"][0]["duplicate"], "path", "{scan}");
    assert_eq!(scan["candidates"][0].get("local"), None, "{scan}");
    let _ = std::fs::remove_dir_all(src);
}

/// A browsed file that another application replaced since (it has another size) is not what its record says: the scan
/// reads it again, so the content stored at the browse (the old file's, which the library also has) doesn't make it a
/// duplicate, and importing it brings the record up to date as it joins the library.
#[test]
fn a_browsed_file_replaced_since_is_read_again_before_it_joins_the_library() {
    let src = temp_dir("browsed-replaced");
    let (a, b) = (src.join("a.png"), src.join("b.png"));
    write_png(&a, 75);
    std::fs::copy(&a, &b).unwrap();
    let mut s = Session::new().with_fs();
    // b is in the library; a was only browsed, with the same bytes
    s.execute("library.import", &json!({"paths": [b]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    let old = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().content_hash.clone();
    let scan = s.execute("library.importPreview", &json!({"paths": [a]})).unwrap();
    assert_eq!(scan["candidates"][0]["duplicate"], "content", "the file is what was browsed, and the library has its bytes: {scan}");
    write_png_sized(&a, 9, 64, 40);
    let scan = s.execute("library.importPreview", &json!({"paths": [a]})).unwrap();
    assert!(scan["candidates"][0]["duplicate"].is_null(), "the file that is there now is new to the library: {scan}");
    assert_eq!(scan["candidates"][0]["width"], 64, "{scan}");
    assert_eq!(scan["candidates"][0]["local"], true, "it still says it was only browsed (Copy and Move leave it out): {scan}");
    assert_eq!(scan["candidates"][0]["existing"], id, "and names the record: {scan}");
    let r = s.execute("library.import", &json!({"paths": [a]})).unwrap();
    assert_eq!(r["imported"], json!([id]), "the same record joins the library: {r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.local, "it is in the library now");
    assert_eq!((p.width, p.height, p.file_size), (64, 40, std::fs::metadata(&a).unwrap().len()), "the record describes the file it has now");
    assert_ne!(p.content_hash, old, "and holds its content, not the old file's");
    let _ = std::fs::remove_dir_all(src);
}

/// A browsed file replaced by a copy of a photo the library has is a duplicate of that photo, and its record stays
/// browsed.
#[test]
fn a_browsed_file_replaced_by_a_copy_of_a_library_photo_is_a_duplicate() {
    let src = temp_dir("browsed-replaced-dup");
    let (a, c) = (src.join("a.png"), src.join("c.png"));
    write_png(&a, 75);
    write_png_sized(&c, 9, 64, 40);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [c]})).unwrap();
    let library_id = r["imported"][0].as_u64().unwrap();
    let r = s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    std::fs::copy(&c, &a).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [a]})).unwrap();
    assert_eq!(scan["candidates"][0]["duplicate"], "content", "{scan}");
    assert_eq!(scan["candidates"][0]["existing"], library_id, "of the library's photo: {scan}");
    assert_eq!(scan["candidates"][0]["local"], true, "it is still the browsed record's file (Copy and Move leave it out): {scan}");
    let r = s.execute("library.import", &json!({"paths": [a]})).unwrap();
    assert_eq!(ids(&r, "imported"), 0, "{r}");
    assert_eq!(r["duplicates"][0]["existing"], library_id, "{r}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().local, "the record was not brought in");
    let _ = std::fs::remove_dir_all(src);
}

/// An import's promotion of a browsed photo whose file changed reads the file when the import is prepared; a Reload
/// that gave the photo newer camera names before the import commits keeps them: the older read only fills empty names
/// (#4182).
#[test]
fn promotion_keeps_the_names_of_a_reload_since_the_import_was_prepared() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("browsed-promotion-names");
    let a = src.join("a.dng");
    let dng = |model: &str| {
        let metadata = lightcraft_meta::Metadata { make: Some("Maker".into()), model: Some(model.into()), ..Default::default() };
        crate::tests_xmp::synthetic_dng_with(None, metadata)
    };
    std::fs::write(&a, dng("Body A")).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    let camera = |s: &Session| s.catalog.photo(id).unwrap().meta.camera.clone();
    assert!(camera(&s).contains("Body A"), "{}", camera(&s));
    // the file changes, and an import is prepared from it
    std::fs::write(&a, dng("Body Bee Prepared")).unwrap();
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let prepared = job.prepare(&[a.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
    // the file is corrected again and reloaded before the import commits
    std::fs::write(&a, dng("Body Cee Reloaded Later")).unwrap();
    s.execute("photo.reload", &json!({"ids": [id.0], "wait": true})).unwrap();
    assert!(camera(&s).contains("Body Cee"), "{}", camera(&s));
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    assert_eq!(report.imported, vec![id.0], "{report:?}");
    assert!(!s.catalog.photo(id).unwrap().local, "the photo joins the library");
    assert!(camera(&s).contains("Body Cee"), "the newer names stay: {}", camera(&s));
    let _ = std::fs::remove_dir_all(src);
}

/// ✕ while the sizes of browsed files are checked: a file that wasn't checked is not promoted (it stays a browsed record),
/// where the check used to run for every file whatever the ✕ said.
#[test]
fn a_cancelled_import_does_not_promote_a_browsed_file_it_did_not_check() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("browsed-cancel-import");
    let a = src.join("a.png");
    write_png(&a, 75);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let prepared = job.prepare(&[a.to_string_lossy().to_string()], &cancel);
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    assert!(report.imported.is_empty() && report.duplicates.is_empty(), "nothing was decided about the file: {report:?}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().local, "the record is still only browsed");
    let _ = std::fs::remove_dir_all(src);
}

/// ✕ while a scan checks the sizes of browsed files: a file that wasn't checked is not offered as the record's own (it is
/// one of the files the scan didn't reach, like the ones after it).
#[test]
fn a_cancelled_scan_does_not_vouch_for_a_browsed_file_it_did_not_check() {
    use crate::import::{ScanInput, ScanProgress, scan_with};
    let src = temp_dir("browsed-cancel-scan");
    let a = src.join("a.png");
    write_png(&a, 75);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let (input, paths) = ScanInput::new(&mut s, &[a.to_string_lossy().to_string()]);
    let progress = ScanProgress::default();
    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let out = scan_with(input, &paths, &progress);
    assert_eq!(out.candidates.len(), 1);
    assert!(!out.candidates[0].local && out.candidates[0].error.is_some(), "not vouched for as the browsed record's file: {:?}", out.candidates[0]);
    let _ = std::fs::remove_dir_all(src);
}

/// A file of its own with the new content of a replaced browsed file stands in for it when copying leaves it out.
#[test]
fn a_twin_of_a_replaced_browsed_file_stands_in_for_it_when_copying() {
    let src = temp_dir("browsed-replaced-twin");
    let (a, d) = (src.join("a.png"), src.join("d.png"));
    write_png(&a, 75);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    write_png_sized(&a, 9, 64, 40);
    std::fs::copy(&a, &d).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [a, d]})).unwrap();
    let found = scan["candidates"].as_array().unwrap();
    assert_eq!(found[0]["local"], true, "{scan}");
    assert_eq!(found[1]["duplicate"], "content", "{scan}");
    assert_eq!(found[1]["browsedTwin"], found[0]["path"], "{scan}");
    let _ = std::fs::remove_dir_all(src);
}

/// A browsed file replaced by a copy of another browsed file isn't a stand-in: the first file of its own is.
#[test]
fn a_replaced_browsed_file_does_not_take_the_stand_in_of_another_browsed_file() {
    let src = temp_dir("browsed-replaced-standin");
    let (a, b, d) = (src.join("a.png"), src.join("b.png"), src.join("d.png"));
    write_png(&a, 75);
    write_png_sized(&b, 9, 64, 40);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a, b], "local": true})).unwrap();
    std::fs::copy(&a, &b).unwrap();
    std::fs::copy(&a, &d).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [a, b, d]})).unwrap();
    let found = scan["candidates"].as_array().unwrap();
    assert!(found[1]["browsedTwin"].is_null(), "a browsed file doesn't stand in: {scan}");
    assert_eq!(found[2]["browsedTwin"], found[0]["path"], "the file of its own does: {scan}");
    let _ = std::fs::remove_dir_all(src);
}

/// "Import as new" replaces the trashed library photo with the same content when the browsed twin
/// is promoted, as it does for a new file.
#[test]
fn promoting_a_browsed_twin_as_new_replaces_the_trashed_library_photo() {
    let src = temp_dir("browsed-fresh");
    let original = src.join("original.png");
    let twin = src.join("browsed.png");
    write_png(&original, 77);
    std::fs::copy(&original, &twin).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original]})).unwrap();
    let old = r["imported"][0].as_u64().unwrap();
    let r = s.execute("library.import", &json!({"paths": [twin], "local": true})).unwrap();
    let local = r["imported"][0].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [old]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [twin], "onDeleted": "fresh"})).unwrap();
    assert_eq!(r["imported"], json!([local]), "{r}");
    let trashed = s.catalog.photos().filter(|p| p.deleted).count();
    assert_eq!(trashed, 0, "the trashed twin is gone");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(local)).is_some_and(|p| p.in_library()));
    let _ = std::fs::remove_dir_all(src);
}

/// Restoring a trashed library photo by the content of a browsed file doesn't relink it onto the
/// path the browse record holds: that would leave two records on one file.
#[test]
fn restoring_by_a_browsed_twin_does_not_relink_onto_its_path() {
    let src = temp_dir("browsed-restore");
    let original = src.join("original.png");
    let renamed = src.join("renamed.png");
    write_png(&original, 78);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original]})).unwrap();
    let old = r["imported"][0].as_u64().unwrap();
    std::fs::rename(&original, &renamed).unwrap();
    s.execute("photo.delete", &json!({"ids": [old]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [renamed], "local": true})).unwrap();
    let local = r["imported"][0].as_u64().unwrap();
    let r = s.execute("library.import", &json!({"paths": [renamed]})).unwrap();
    assert_eq!(r["restored"], json!([old]), "{r}");
    let on_path = s.catalog.photos().filter(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if Path::new(path) == renamed)).count();
    assert_eq!(on_path, 1, "one record holds the renamed file");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(local)).is_some_and(|p| p.local), "the browse record is left alone");
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn local_twin_does_not_block_reimport_after_permanent_delete_and_restart() {
    use lightcraft_catalog::PhotoId;
    for mode in ["add", "copy"] {
        let src = temp_dir(&format!("local-twin-src-{mode}"));
        let lib = temp_dir(&format!("local-twin-lib-{mode}"));
        let original = src.join("original.png");
        let twin = src.join("browsed.png");
        write_png(&original, 71);
        std::fs::copy(&original, &twin).unwrap();
        let bytes = std::fs::read(&original).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let r = s.execute("library.import", &json!({"paths": [original], "mode": mode})).unwrap();
        let old = r["imported"][0].as_u64().unwrap();
        let r = s.execute("library.import", &json!({"paths": [twin], "local": true})).unwrap();
        let local = PhotoId(r["imported"][0].as_u64().unwrap());
        let before = s.catalog.photo(local).unwrap().clone();
        s.execute("photo.delete", &json!({"ids": [old]})).unwrap();
        s.execute("library.source", &json!({"kind": "recentlyDeleted"})).unwrap();
        s.execute("library.select", &json!({"ids": [old]})).unwrap();
        s.execute("photo.deletePermanently", &json!({"ids": [old]})).unwrap();
        s.close_library().unwrap();
        s.open_library(&lib, false).unwrap();
        let scan = s.execute("library.importPreview", &json!({"paths": [original]})).unwrap();
        assert_eq!(scan["duplicates"], 0, "a browsed copy is not a library duplicate: {scan}");
        let r = s.execute("library.import", &json!({"paths": [original], "mode": mode})).unwrap();
        assert_eq!(ids(&r, "imported"), 1, "{r}");
        assert_eq!(ids(&r, "restored"), 0);
        assert_eq!(ids(&r, "duplicates"), 0);
        assert_ne!(r["imported"][0], old);
        assert_eq!(s.catalog.photo(local).unwrap(), &before, "leave the other path's browse record alone");
        assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
        let scan = s.execute("library.importPreview", &json!({"paths": [original]})).unwrap();
        assert_eq!(scan["duplicates"], 1, "the actual library photo still counts");
        assert_eq!(std::fs::read(&original).unwrap(), bytes);
        assert_eq!(std::fs::read(&twin).unwrap(), bytes);
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(src);
        let _ = std::fs::remove_dir_all(lib);
    }
}

#[test]
fn local_twin_import_matches_the_library_photo_before_promoting() {
    use lightcraft_catalog::PhotoId;
    let src = temp_dir("local-twin-priority");
    let original = src.join("original.png");
    let twin = src.join("browsed.png");
    write_png(&original, 72);
    std::fs::copy(&original, &twin).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 5})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [twin], "local": true})).unwrap();
    let local = PhotoId(r["imported"][0].as_u64().unwrap());
    let scan = s.execute("library.importPreview", &json!({"paths": [twin]})).unwrap();
    assert_eq!(scan["duplicates"], 1, "{scan}");
    assert_eq!(scan["candidates"][0]["existing"], id);
    let r = s.execute("library.import", &json!({"paths": [twin]})).unwrap();
    assert_eq!(ids(&r, "imported"), 0);
    assert_eq!(r["duplicates"][0]["existing"], id);
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [twin], "onDeleted": "skip"})).unwrap();
    assert_eq!(ids(&r, "imported"), 0, "skip must not promote the local twin: {r}");
    assert_eq!(r["duplicates"][0]["existingDeleted"], true);
    let r = s.execute("library.import", &json!({"paths": [twin]})).unwrap();
    assert_eq!(r["restored"], json!([id]));
    assert!(s.catalog.photo(local).unwrap().local);
    assert_eq!(s.catalog.photo(PhotoId(id)).unwrap().rating, 5);
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn local_twins_are_deduplicated_when_promoted_in_one_import() {
    let src = temp_dir("local-twin-batch");
    let a = src.join("a.png");
    let b = src.join("b.png");
    let c = src.join("c.png");
    write_png(&a, 73);
    std::fs::copy(&a, &b).unwrap();
    std::fs::copy(&a, &c).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [a, b], "local": true})).unwrap();
    assert_eq!(ids(&r, "imported"), 2, "browsing shows both paths: {r}");
    let scan = s.execute("library.importPreview", &json!({"paths": [a, b, c]})).unwrap();
    assert_eq!(scan["duplicates"], 2, "only one candidate per content: {scan}");
    let r = s.execute("library.import", &json!({"paths": [a, b, c]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(ids(&r, "duplicates"), 2);
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
    assert_eq!(s.catalog.photos().filter(|p| p.local).count(), 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 0);
    assert_eq!(s.catalog.photos().filter(|p| p.local).count(), 2);
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn twins_of_a_browsed_photo_are_copies_in_the_source_not_library_duplicates() {
    let src = temp_dir("local-twin-scan");
    let a = src.join("a.png");
    let b = src.join("b.png");
    let c = src.join("c.png");
    let d = src.join("d.png");
    write_png(&a, 75);
    std::fs::copy(&a, &b).unwrap();
    std::fs::copy(&a, &c).unwrap();
    std::fs::copy(&a, &d).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a, b], "local": true})).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [a, b, c, d]})).unwrap();
    let found = scan["candidates"].as_array().unwrap();
    assert_eq!(found.len(), 4, "{scan}");
    assert_eq!(found[0]["local"], true, "{scan}");
    assert!(found[0]["duplicate"].is_null(), "the first browsed copy is offered: {scan}");
    for twin in &found[1..] {
        assert_eq!(twin["duplicate"], "content", "{scan}");
        assert!(twin["existing"].is_null(), "no library photo has these bytes, a browsed record isn't one: {scan}");
    }
    // (copying leaves the browsed photo out: the first file of its own stands in for it, once)
    assert!(found[1]["browsedTwin"].is_null(), "a browsed twin doesn't: {scan}");
    assert_eq!(found[2]["browsedTwin"], found[0]["path"], "{scan}");
    assert!(found[3]["browsedTwin"].is_null(), "{scan}");
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn local_twin_promotion_counts_across_background_import_batches() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("local-twin-worker");
    let a = src.join("a.png");
    let b = src.join("b.png");
    let c = src.join("c.png");
    write_png(&a, 74);
    std::fs::copy(&a, &b).unwrap();
    std::fs::copy(&a, &c).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [a, b], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 4})).unwrap();
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let first = job.prepare(&[a.to_string_lossy().to_string()], &cancel);
    let report = commit_prepared(&mut s, &job.opts, job.now(), first).unwrap();
    assert_eq!(report.imported, [id], "promote the existing record with its edits");
    assert_eq!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().rating, 4);
    let next = job.prepare(&[b.to_string_lossy().to_string(), c.to_string_lossy().to_string()], &cancel);
    let report = commit_prepared(&mut s, &job.opts, job.now(), next).unwrap();
    assert!(report.imported.is_empty());
    assert_eq!(report.duplicates.len(), 2);
    assert!(report.duplicates.iter().all(|d| d.existing == Some(id)));
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn recursive_import_with_duplicates() {
    let src = temp_dir("src");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("trip/b.png"), 2);
    write_png(&src.join("trip/day2/c.PNG"), 3);
    std::fs::copy(src.join("a.png"), src.join("trip/a-copy.png")).unwrap(); // same bytes
    write_png(&src.join(".hidden/x.png"), 9);
    std::fs::write(src.join("notes.txt"), "not a photo").unwrap();
    std::fs::write(src.join("trip/broken.jpg"), "garbage").unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 5, "{r}"); // a, b, c, a-copy, broken (hidden + txt skipped)
    assert_eq!(ids(&r, "imported"), 3, "{r}");
    assert_eq!(ids(&r, "duplicates"), 1, "{r}");
    assert_eq!(r["duplicates"][0]["reason"], "content");
    assert_eq!(ids(&r, "failed"), 1, "{r}");
    assert_eq!(s.catalog.len(), 3);
    assert!(s.catalog.photos().all(|p| p.content_hash.as_ref().is_some_and(|h| h.len() == 32) && p.width == 48));

    // importing again: everything is a duplicate (by path), one undo step for the first import
    let r2 = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r2, "imported"), 0);
    assert_eq!(r2["duplicates"].as_array().unwrap().iter().filter(|d| d["reason"] == "path").count(), 3);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn copy_into_library_and_persist() {
    let src = temp_dir("copysrc");
    let lib = temp_dir("copylib");
    write_png(&src.join("one.png"), 4);
    write_png(&src.join("sub/one.png"), 5); // same name, different content
    let mut s = Session::new().with_fs();
    assert!(s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy"})).is_err(), "copy needs a library");
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy"})).unwrap();
    assert_eq!(ids(&r, "imported"), 2, "{r}");
    let paths: Vec<String> = s
        .catalog
        .photos()
        .map(|p| match &p.source {
            lightcraft_catalog::Source::File { path } => path.clone(),
            _ => panic!(),
        })
        .collect();
    for p in &paths {
        assert!(Path::new(p).starts_with(lib.join("Originals")), "{p}");
        assert!(Path::new(p).exists());
    }
    assert_ne!(paths[0], paths[1], "unique names");
    // originals deleted from the source: the library copies remain usable after a restart
    std::fs::remove_dir_all(&src).unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.catalog.len(), 2);
    let id = s.catalog.photos().next().unwrap().id;
    assert!(s.render_now(id, 32, 32).is_ok());
    // the library folder itself is never re-imported
    let r = s.execute("library.import", &json!({"paths": [lib.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 0, "{r}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn civil_dates() {
    assert_eq!(crate::import::civil(0), "1970-01-01T00:00:00");
    assert_eq!(crate::import::civil(951_782_400), "2000-02-29T00:00:00");
    assert_eq!(crate::import::civil(1_790_000_000), "2026-09-21T14:13:20");
}

#[test]
fn exif_clock_import_uses_valid_fallback_dates_and_keeps_raw_tags() {
    const INVALID: &str = "2026:01:01 12:34:56:99";
    const XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:CreateDate="2026-01-05T10:00:00Z"/></rdf:RDF></x:xmpmeta>"#;
    let dir = temp_dir("exif-clock-fallbacks");
    let digitized_path = dir.join("digitized.png");
    let digitized_exif = exif_clock_block(Some(INVALID), Some("2026:01:02 10:00:00"));
    write_png_with_metadata(&digitized_path, 1, Some(&digitized_exif), None);
    let xmp_path = dir.join("xmp.png");
    let malformed_only_exif = exif_clock_block(Some(INVALID), None);
    write_png_with_metadata(&xmp_path, 2, Some(&malformed_only_exif), Some(XMP));

    let mut s = Session::new().with_fs();
    let imported = s.execute("library.import", &json!({"paths": [digitized_path.to_string_lossy(), xmp_path.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&imported, "imported"), 2, "{imported}");
    let digitized = s.catalog.photos().find(|photo| photo.file_name == "digitized.png").unwrap();
    let digitized_id = digitized.id.0;
    assert_eq!(digitized.captured.as_deref(), Some("2026-01-02T10:00:00"));
    let xmp = s.catalog.photos().find(|photo| photo.file_name == "xmp.png").unwrap();
    let xmp_id = xmp.id.0;
    assert_eq!(xmp.captured.as_deref(), Some("2026-01-05T10:00:00+00:00"));

    let all = s.execute("photo.allMetadata", &json!({"id": digitized_id})).unwrap();
    assert!(all["exif"].as_array().unwrap().iter().any(|row| row["tag"] == json!(0x9003) && row["value"] == INVALID), "{all}");
    let all = s.execute("photo.allMetadata", &json!({"id": xmp_id})).unwrap();
    assert!(all["exif"].as_array().unwrap().iter().any(|row| row["tag"] == json!(0x9003) && row["value"] == INVALID), "{all}");
    assert!(all["xmp"].as_array().unwrap().iter().any(|row| row["name"] == "xmp:CreateDate" && row["value"] == "2026-01-05T10:00:00Z"), "{all}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exif_clock_malformed_capture_cannot_fabricate_tracklog_match() {
    use lightcraft_catalog::PhotoId;

    const INVALID: &str = "2026:01:01 12:34:56:99";
    const GPX: &str = r#"<gpx version="1.1" creator="test" xmlns="http://www.topografix.com/GPX/1/1"><trk><trkseg><trkpt lat="45" lon="7"><time>2026-01-01T12:34:56Z</time></trkpt></trkseg></trk></gpx>"#;
    let dir = temp_dir("exif-clock-tracklog");
    let malformed_path = dir.join("malformed.png");
    let malformed_exif = exif_clock_block(Some(INVALID), None);
    write_png_with_metadata(&malformed_path, 3, Some(&malformed_exif), None);
    let valid_path = dir.join("valid.png");
    let valid_exif = exif_clock_block(Some("2026:01:01 12:34:56"), None);
    write_png_with_metadata(&valid_path, 4, Some(&valid_exif), None);

    let mut s = Session::new().with_fs();
    let imported = s.execute("library.import", &json!({"paths": [malformed_path.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&imported, "imported"), 1, "{imported}");
    let bad_id = imported["imported"][0].as_u64().unwrap();
    assert_eq!(
        s.catalog.photo(PhotoId(bad_id)).unwrap().captured.as_deref(),
        Some("2026-01-14T05:58:48"),
        "malformed EXIF must leave the normal file-date fallback in effect"
    );
    let all = s.execute("photo.allMetadata", &json!({"id": bad_id})).unwrap();
    assert!(
        all["exif"].as_array().unwrap().iter().any(|row| row["tag"] == json!(0x9003) && row["value"] == INVALID),
        "raw EXIF remains available: {all}"
    );

    // Leave both undo and redo populated so a no-match call must preserve the existing history branch.
    s.execute("photo.setMeta", &json!({"ids": [bad_id], "title": "history control"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [bad_id]})).unwrap();
    assert!(!s.undo.is_empty() && !s.redo.is_empty());
    let state = |session: &Session| {
        (
            session.catalog.to_snapshot(),
            session.catalog.revision,
            session.selection.clone(),
            session.commits(),
            session.undo.iter().map(|entry| (entry.label.clone(), entry.op.clone())).collect::<Vec<_>>(),
            session.redo.iter().map(|entry| (entry.label.clone(), entry.op.clone())).collect::<Vec<_>>(),
        )
    };
    let before = state(&s);
    let dry = s.execute("photo.autoTagTracklog", &json!({"gpx": GPX, "ids": [bad_id], "maxGap": 0, "dryRun": true})).unwrap();
    assert_eq!(dry["tagged"], 0, "{dry}");
    assert_eq!(dry["skipped"]["outside"], 1, "the file-date fallback is outside the one-point track: {dry}");
    assert_eq!(state(&s), before, "dry-run changed catalog, selection or history");
    let actual = s.execute("photo.autoTagTracklog", &json!({"gpx": GPX, "ids": [bad_id], "maxGap": 0})).unwrap();
    assert_eq!(actual["tagged"], 0, "{actual}");
    assert_eq!(actual["skipped"]["outside"], 1, "{actual}");
    assert_eq!(state(&s), before, "unmatched tracklog call changed catalog, selection or history");
    assert_eq!(s.catalog.photo(PhotoId(bad_id)).unwrap().meta.gps, None);

    let imported = s.execute("library.import", &json!({"paths": [valid_path.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&imported, "imported"), 1, "{imported}");
    let valid_id = imported["imported"][0].as_u64().unwrap();
    assert_eq!(s.catalog.photo(PhotoId(valid_id)).unwrap().captured.as_deref(), Some("2026-01-01T12:34:56"));
    s.execute("library.select", &json!({"ids": [valid_id]})).unwrap();
    let undo_before = s.undo.len();
    let tagged = s.execute("photo.autoTagTracklog", &json!({"gpx": GPX, "ids": [valid_id], "maxGap": 0})).unwrap();
    assert_eq!(tagged["tagged"], 1, "{tagged}");
    assert_eq!(s.catalog.photo(PhotoId(valid_id)).unwrap().meta.gps, Some((45.0, 7.0)));
    assert_eq!(s.undo.len(), undo_before + 1, "valid tagging is one undo step");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(PhotoId(valid_id)).unwrap().meta.gps, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn browsing_a_folder_lists_its_photos_without_adding_them() {
    use crate::LibrarySource;
    let dir = std::env::temp_dir().join(format!("lc-browse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let png = |p: &std::path::Path, seed: u8| {
        let img = lightcraft_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
        let b = crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() })
            .unwrap();
        std::fs::write(p, b).unwrap();
    };
    png(&dir.join("a.png"), 1);
    png(&dir.join("b.png"), 2);
    png(&dir.join("sub/c.png"), 3);
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.browse", &serde_json::json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!(r["photos"], 2, "{r}");
    assert_eq!(s.source, LibrarySource::Folder);
    assert_eq!(s.visible_cloned().len(), 2);
    // not in the library
    s.execute("library.source", &serde_json::json!({"kind": "all"})).unwrap();
    assert!(s.visible_cloned().is_empty(), "browsed photos stay out of All Photos");
    assert_eq!(s.execute("catalog.stats", &serde_json::json!({})).unwrap()["photos"], 0, "nor in the counts");
    assert!(s.catalog.date_groups().is_empty());
    // subfolders; browsing again reuses the photos
    let r = s.execute("library.browse", &serde_json::json!({"path": dir.to_string_lossy(), "subfolders": true})).unwrap();
    assert_eq!((r["photos"].as_u64(), r["new"].as_u64()), (Some(3), Some(1)));
    // add one to the library
    let first = s.visible_cloned()[0];
    s.execute("photo.addToLibrary", &serde_json::json!({"ids": [first.0]})).unwrap();
    // importing the folder for real brings in the rest (no duplicates of the browsed ones)
    let r = s.execute("library.import", &serde_json::json!({"paths": [dir.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
    s.execute("library.source", &serde_json::json!({"kind": "all"})).unwrap();
    assert_eq!(s.visible_cloned().len(), 3);
    assert_eq!(s.catalog.photos().count(), 3);
    assert!(s.execute("library.browse", &serde_json::json!({"path": dir.join("a.png").to_string_lossy()})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// PERF-CULL-1: the Local view reads only what the library lacks, newest file first for the default
/// (newest capture first) sort, so the first screen is read first; other sorts follow their key.
#[test]
fn browsing_queues_unknown_files_in_the_order_the_view_shows_them() {
    use lightcraft_catalog::{Sort, SortKey};
    let dir = temp_dir("browse-order");
    let set_time = |p: &Path, secs: u64| {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    };
    for (name, seed, secs) in [("a.png", 1u8, 300u64), ("b.png", 2, 100), ("c.png", 3, 200)] {
        write_png(&dir.join(name), seed);
        set_time(&dir.join(name), 1_700_000_000 + secs);
    }
    let mut s = Session::new().with_fs();
    let known = dir.join("b.png").to_string_lossy().to_string();
    s.execute("library.import", &json!({"paths": [known.clone()]})).unwrap();
    let files: Vec<String> = ["a.png", "b.png", "c.png", "gone.png"].iter().map(|n| dir.join(n).to_string_lossy().to_string()).collect();
    let (input, _) = crate::import::ScanInput::new(&mut s, &[]);
    let names = |v: Vec<String>| v.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>();
    // newest first, the file already in the library left out, an unreadable one last
    let q = crate::import::browse_queue(&input, files.clone(), &Sort::default());
    assert_eq!(names(q), ["a.png", "c.png", "gone.png"]);
    let q = crate::import::browse_queue(&input, files.clone(), &Sort { ascending: true, ..Sort::default() });
    assert_eq!(names(q), ["c.png", "a.png", "gone.png"]);
    let q = crate::import::browse_queue(&input, files.clone(), &Sort { key: SortKey::FileName, ascending: false, ..Sort::default() });
    assert_eq!(names(q), ["gone.png", "c.png", "a.png"]);
    // by size an unreadable file is last in both directions (it was sized 0, first when ascending)
    for ascending in [true, false] {
        let q = crate::import::browse_queue(&input, files.clone(), &Sort { key: SortKey::FileSize, ascending, ..Sort::default() });
        assert_eq!(names(q).last().map(String::as_str), Some("gone.png"), "ascending {ascending}");
    }
    let q = crate::import::browse_queue(&input, files, &Sort { key: SortKey::Rating, ..Sort::default() });
    assert_eq!(names(q), ["gone.png", "c.png", "a.png"], "new photos tie on rating: by name, descending as the view");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Choosing another folder while a browse orders its files (`cancel` set) stops the ordering: no queue comes
/// back, and nothing more is read (CodeRabbit on #3055). Browsing hands back the probes of earlier scans it took.
#[test]
fn a_cancelled_browse_stops_ordering_and_keeps_earlier_probes() {
    use lightcraft_catalog::{Sort, SortKey};
    use std::sync::atomic::AtomicBool;
    let dir = temp_dir("browse-cancel");
    write_png(&dir.join("a.png"), 1);
    write_png(&dir.join("b.png"), 2);
    let files: Vec<String> = ["a.png", "b.png"].iter().map(|n| dir.join(n).to_string_lossy().to_string()).collect();
    let mut s = Session::new().with_fs();
    s.import_probes.insert(files[0].clone(), crate::media::ProbeInfo { file_size: 1, ..Default::default() });
    let (mut input, _) = crate::import::ScanInput::new(&mut s, &[]);
    for key in [SortKey::CaptureDate, SortKey::FileSize, SortKey::FileName, SortKey::Random] {
        let sort = Sort { key, ..Sort::default() };
        assert_eq!(crate::import::browse_queue_until(&input, files.clone(), &sort, &AtomicBool::new(true)), None, "{key:?}");
        assert_eq!(crate::import::browse_queue_until(&input, files.clone(), &sort, &AtomicBool::new(false)).map(|q| q.len()), Some(2), "{key:?}");
    }
    let probes = input.take_probes();
    assert!(probes.contains_key(&files[0]), "the earlier scan's probe comes back");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Browsing a folder with its subfolders lists nothing in the library's data folders (the import
/// that follows would read its thumbnail cache as photos), as the import's scan skips them, and
/// nothing of the library reached through a link. Photos kept in the library's folder itself (a
/// library made in a folder of photos) are listed like any other folder's.
#[test]
fn browsing_with_subfolders_skips_the_librarys_data_folders() {
    let dir = temp_dir("browse-skip-lib");
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    write_png(&dir.join("a.png"), 1);
    write_png(&dir.join("lib").join("inside.png"), 2);
    write_png(&dir.join("lib").join("thumbs").join("cached.png"), 4);
    let (input, _) = crate::import::ScanInput::new(&mut s, &[]);
    let root = dir.to_string_lossy().to_string();
    let names = |v: Vec<String>| v.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>();
    assert_eq!(names(crate::import::browse_files(&input, &root, true).unwrap()), ["a.png", "inside.png"]);
    assert_eq!(names(crate::import::browse_files(&input, &root, false).unwrap()), ["a.png"]);
    // the library's folder chosen itself, with or without its subfolders: its photos, not its data
    let lib = dir.join("lib").to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &lib, false).unwrap()), ["inside.png"]);
    assert_eq!(names(crate::import::browse_files(&input, &lib, true).unwrap()), ["inside.png"]);
    // a data folder chosen itself
    let thumbs = dir.join("lib").join("thumbs").to_string_lossy().to_string();
    assert!(crate::import::browse_files(&input, &thumbs, false).unwrap().is_empty(), "{thumbs}");
    assert!(crate::import::browse_files(&input, &thumbs, true).unwrap().is_empty(), "{thumbs}");
    // the library's folder through `..` is the same folder under its one spelling
    std::fs::create_dir_all(dir.join("other")).unwrap();
    let around = dir.join("other").join("..").join("lib").to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &around, false).unwrap()), ["inside.png"], "{around}");
    assert_eq!(names(crate::import::browse_files(&input, &around, true).unwrap()), ["inside.png"], "{around}");
    // the library's folder through a symlink to it: another name for photos it knows by their own
    #[cfg(unix)]
    {
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(dir.join("lib"), &alias).unwrap();
        let alias = alias.to_string_lossy().to_string();
        assert!(crate::import::browse_files(&input, &alias, false).unwrap().is_empty(), "{alias}");
        assert!(crate::import::browse_files(&input, &alias, true).unwrap().is_empty(), "{alias}");
    }
    // a folder next to the library named through it is outside it: browsed (CodeRabbit on #3077)
    std::fs::create_dir_all(dir.join("outside")).unwrap();
    write_png(&dir.join("outside").join("next.png"), 3);
    let next = dir.join("lib").join("..").join("outside").to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &next, false).unwrap()), ["next.png"], "{next}");
    assert_eq!(names(crate::import::browse_files(&input, &next, true).unwrap()), ["next.png"], "{next}");
    // under the folder's one spelling: the paths match the folder's own, so the catalog's records are found
    // (CodeRabbit on #3055)
    let direct = dir.join("outside").to_string_lossy().to_string();
    for sub in [false, true] {
        assert_eq!(crate::import::browse_files(&input, &next, sub).unwrap(), crate::import::browse_files(&input, &direct, sub).unwrap());
    }
    // a folder inside the library that isn't there is an error too, not an empty folder
    let gone = dir.join("lib").join("not-there").to_string_lossy().to_string();
    assert!(crate::import::browse_files(&input, &gone, false).is_err(), "{gone}");
    // a folder that can't be listed is an error, not an empty folder (its photos aren't "gone")
    let missing = dir.join("not-there").to_string_lossy().to_string();
    assert!(crate::import::browse_files(&input, &missing, false).is_err());
    assert!(crate::import::browse_files(&input, &missing, true).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library opened under another spelling than the browsed folder's (through `..`, as a relative
/// library folder is too): browsing with subfolders still lists the photos in the library's folder
/// and still leaves out its data folders.
#[test]
fn browsing_with_subfolders_matches_a_library_named_through_dots() {
    let dir = temp_dir("browse-lib-dots");
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::create_dir_all(dir.join("other")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("other").join("..").join("lib"), false).unwrap();
    write_png(&dir.join("a.png"), 1);
    write_png(&dir.join("lib").join("inside.png"), 2);
    write_png(&dir.join("lib").join("thumbs").join("cached.png"), 4);
    let (input, _) = crate::import::ScanInput::new(&mut s, &[]);
    let names = |v: Vec<String>| v.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>();
    let root = dir.to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &root, true).unwrap()), ["a.png", "inside.png"]);
    let lib = dir.join("lib").to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &lib, true).unwrap()), ["inside.png"]);
    // a folder in a data folder that is not there is an error, not an empty listing
    let gone = dir.join("lib").join("thumbs").join("gone").to_string_lossy().to_string();
    assert!(crate::import::browse_files(&input, &gone, false).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library made in a folder of photos (the Pictures folder itself): each folder of photos inside
/// it lists its photos in Local, with and without subfolders, and its data folders stay empty
/// (issue #4569).
#[test]
fn browsing_a_folder_of_photos_inside_the_library_lists_its_photos() {
    let dir = temp_dir("browse-in-lib");
    let pictures = dir.join("Pictures");
    std::fs::create_dir_all(&pictures).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(pictures.clone(), false).unwrap();
    write_png(&pictures.join("trip").join("a.png"), 1);
    write_png(&pictures.join("trip").join("day 2").join("b.png"), 2);
    write_png(&pictures.join("thumbs").join("cached.png"), 3);
    let (input, _) = crate::import::ScanInput::new(&mut s, &[]);
    let names = |v: Vec<String>| v.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>();
    let trip = pictures.join("trip").to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &trip, false).unwrap()), ["a.png"]);
    assert_eq!(names(crate::import::browse_files(&input, &trip, true).unwrap()), ["a.png", "b.png"]);
    let day = pictures.join("trip").join("day 2").to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &day, false).unwrap()), ["b.png"]);
    let root = pictures.to_string_lossy().to_string();
    assert_eq!(names(crate::import::browse_files(&input, &root, true).unwrap()), ["a.png", "b.png"]);
    let thumbs = pictures.join("thumbs").to_string_lossy().to_string();
    assert!(crate::import::browse_files(&input, &thumbs, false).unwrap().is_empty(), "{thumbs}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Browsing's queue breaks ties the way the catalog does (by name, in the view's direction), and
/// the import- and edit-date sorts, where new photos tie, go by name rather than file time.
#[test]
fn browsing_breaks_ties_by_name_in_the_views_direction() {
    use lightcraft_catalog::{Sort, SortKey};
    let dir = temp_dir("browse-ties");
    // names and file times run in opposite directions; x and y share a time and a size
    for (name, secs) in [("x.png", 100u64), ("y.png", 100), ("z.png", 50)] {
        write_png(&dir.join(name), 7);
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + secs);
        std::fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(t).unwrap();
    }
    let files: Vec<String> = ["y.png", "z.png", "x.png"].iter().map(|n| dir.join(n).to_string_lossy().to_string()).collect();
    let order = |key: SortKey, ascending: bool| {
        let mut f = files.clone();
        crate::import::browse_order(&mut f, &Sort { key, ascending, ..Sort::default() });
        f.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(order(SortKey::CaptureDate, false), ["y.png", "x.png", "z.png"]);
    assert_eq!(order(SortKey::CaptureDate, true), ["z.png", "x.png", "y.png"]);
    for key in [SortKey::ImportDate, SortKey::EditDate, SortKey::Rating, SortKey::Flag] {
        assert_eq!(order(key, true), ["x.png", "y.png", "z.png"], "{key:?}");
        assert_eq!(order(key, false), ["z.png", "y.png", "x.png"], "{key:?}");
    }
    assert_eq!(order(SortKey::FileSize, true), ["x.png", "y.png", "z.png"]);
    assert_eq!(order(SortKey::FileSize, false), ["z.png", "y.png", "x.png"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Photos a.png, b.png, c.png imported from `old`, then: a renamed into `moved`; b renamed, with
/// an impostor (same name and size, other bytes) under its old name; c gone, with two impostors.
fn renamed_and_ambiguous_scene(tag: &str) -> (std::path::PathBuf, Session) {
    let dir = temp_dir(tag);
    std::fs::create_dir_all(dir.join("old")).unwrap();
    std::fs::create_dir_all(dir.join("moved/real")).unwrap();
    for (n, seed) in [("a.png", 1), ("b.png", 2), ("c.png", 3)] {
        write_png(&dir.join("old").join(n), seed);
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("old").to_string_lossy()]})).unwrap();
    let impostor = |src: &Path, dst: &Path| {
        let mut b = std::fs::read(src).unwrap();
        let k = b.len() - 20;
        b[k] ^= 0xff;
        std::fs::write(dst, b).unwrap();
    };
    std::fs::rename(dir.join("old/a.png"), dir.join("moved/Trip-001.png")).unwrap();
    impostor(&dir.join("old/b.png"), &dir.join("moved/b.png"));
    std::fs::rename(dir.join("old/b.png"), dir.join("moved/real/Trip-002.png")).unwrap();
    impostor(&dir.join("old/c.png"), &dir.join("moved/c.png"));
    impostor(&dir.join("old/c.png"), &dir.join("moved/real/c.png"));
    std::fs::remove_file(dir.join("old/c.png")).unwrap();
    (dir, s)
}

/// Issue #105: Find Missing finds renamed files by content, prefers the content match over a
/// same-name same-size impostor, and skips (reports) photos it can't tell apart.
#[test]
fn find_missing_matches_renamed_files_by_content() {
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-content");
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("moved").to_string_lossy()})).unwrap();
    let found = r["found"].as_array().unwrap();
    assert_eq!(found.len(), 2, "{r}");
    let to = |name: &str| {
        found.iter().find(|f| f["from"].as_str().unwrap().ends_with(name)).map(|f| (f["to"].as_str().unwrap().to_string(), f["by"].clone()))
    };
    assert_eq!(to("a.png"), Some((dir.join("moved").join("Trip-001.png").to_string_lossy().to_string(), json!("content"))));
    assert_eq!(
        to("b.png"),
        Some((dir.join("moved").join("real").join("Trip-002.png").to_string_lossy().to_string(), json!("content"))),
        "not the impostor"
    );
    assert_eq!(r["missing"], 1);
    assert_eq!(r["ambiguous"][0]["candidates"].as_array().map(Vec::len), Some(2), "{r}");
    assert!(found.iter().all(|f| f["verified"] == true), "a content match is the same file: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A renamed file with the same bytes keeps its film recipe. A same-name file whose bytes differ
/// does not: that match is only a guess, and the Info panel must not show the previous recipe.
#[test]
fn find_missing_keeps_a_recipe_only_when_the_bytes_match() {
    let dir = temp_dir("fuji-missing");
    let old = dir.join("old");
    let moved = dir.join("moved");
    write_png(&old.join("same.png"), 1);
    write_png(&old.join("guess.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [old.to_string_lossy()]})).unwrap();
    let recipe = lightcraft_meta::FujiRecipe {
        rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Classic Chrome".into() }],
    };
    for name in ["same.png", "guess.png"] {
        let id = s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.fuji_recipe = Some(recipe.clone());
        meta.fuji_recipe_known = true;
        s.catalog.apply(lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    std::fs::create_dir_all(&moved).unwrap();
    std::fs::rename(old.join("same.png"), moved.join("renamed.png")).unwrap();
    let mut other = std::fs::read(old.join("guess.png")).unwrap();
    let n = other.len();
    other[n - 20] ^= 0xff;
    std::fs::write(moved.join("guess.png"), &other).unwrap();
    std::fs::remove_file(old.join("guess.png")).unwrap();

    let r = s.execute("library.findMissing", &json!({"folder": moved.to_string_lossy()})).unwrap();
    let same = s.catalog.photos().find(|p| p.file_name == "renamed.png").unwrap();
    assert_eq!(same.meta.fuji_recipe.as_ref().map(|r| r.rows[0].value.as_str()), Some("Classic Chrome"));
    assert!(same.meta.fuji_recipe_known);
    let guess = s.catalog.photos().find(|p| p.file_name == "guess.png").unwrap();
    assert!(guess.meta.fuji_recipe.is_none() && !guess.meta.fuji_recipe_known, "a guessed file is read again");
    let guessed = r["found"].as_array().unwrap().iter().find(|f| f["to"].as_str().unwrap().ends_with("guess.png")).unwrap();
    assert_eq!(guessed["verified"], false, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn find_missing_redo_invalidates_every_relinked_recipe() {
    use lightcraft_catalog::{Op, Photo, Source};

    let dir = super::TestDir::new("fuji-find-missing-redo");
    let mut s = Session::new();
    let recipe = lightcraft_meta::FujiRecipe {
        rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Classic Chrome".into() }],
    };
    let photos = [("recipe.jpg", Some(recipe)), ("no-recipe.jpg", None)].map(|(name, recipe)| {
        let dest = dir.join(name);
        let bytes = name.as_bytes();
        std::fs::write(&dest, bytes).unwrap();
        let source = Source::File { path: dir.join("old").join(name).to_string_lossy().into_owned() };
        let mut photo = Photo::new(s.catalog.alloc_photo_id(), source, name, "JPEG", 48, 32, CLOCK);
        photo.file_size = bytes.len() as u64;
        photo.content_hash = Some(lightcraft_preview::hash_bytes(bytes).to_string());
        photo.meta.camera = "FUJIFILM X-T5".into();
        photo.meta.title = name.into();
        photo.meta.fuji_recipe = recipe;
        photo.meta.fuji_recipe_known = true;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
        (photo, dest)
    });

    let result = s.execute("library.findMissing", &json!({"folder": dir.to_string_lossy()})).unwrap();
    let found = result["found"].as_array().unwrap();
    assert_eq!(found.len(), photos.len(), "{result}");
    assert!(found.iter().all(|hit| hit["verified"] == true), "{result}");
    for (original, dest) in &photos {
        let photo = s.catalog.photo(original.id).unwrap();
        assert_eq!(photo.library_file(), dest.to_str());
        assert_eq!(photo.meta, original.meta);
    }

    s.execute("edit.undo", &json!({})).unwrap();
    for (original, dest) in &photos {
        assert_eq!(s.catalog.photo(original.id).unwrap().source, original.source);
        std::fs::write(dest, b"replacement bytes").unwrap();
    }
    s.execute("edit.redo", &json!({})).unwrap();
    for (original, dest) in &photos {
        let photo = s.catalog.photo(original.id).unwrap();
        assert_eq!(photo.library_file(), dest.to_str());
        assert!(photo.meta.fuji_recipe.is_none() && !photo.meta.fuji_recipe_known, "{}", original.file_name);
        assert_eq!(photo.meta.title, original.meta.title);
    }

    s.execute("edit.undo", &json!({})).unwrap();
    for (original, _) in &photos {
        let photo = s.catalog.photo(original.id).unwrap();
        assert_eq!(photo.source, original.source);
        assert_eq!(photo.meta, original.meta);
    }
}

/// Submitted plans are only hints: invalidate recipes without blocking the UI on file reads.
#[test]
fn find_missing_submitted_plans_invalidate_recipes_without_io() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};

    for case in ["changed", "missing", "no-hash", "same"] {
        let dir = temp_dir(&format!("fuji-plan-{case}"));
        let old = dir.join("old.png");
        let moved = dir.join("moved");
        write_png(&old, 1);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [old.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.fuji_recipe = Some(lightcraft_meta::FujiRecipe {
            rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Classic Chrome".into() }],
        });
        meta.fuji_recipe_known = true;
        s.catalog.apply(lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta.clone()) }).unwrap();
        std::fs::create_dir_all(&moved).unwrap();
        let dest = moved.join("new.png");
        std::fs::rename(&old, &dest).unwrap();
        let plan = plan_find_missing(&find_candidates(&s), &moved.to_string_lossy()).unwrap().to_json();
        assert_eq!(plan["found"][0]["verified"], true);
        if case == "no-hash" {
            let ph = s.catalog.photo(id).unwrap();
            let op = lightcraft_catalog::Op::SetContent {
                id,
                width: ph.width,
                height: ph.height,
                file_size: ph.file_size,
                content_hash: None,
                preview_only: ph.preview_only.clone(),
                preview_checked: ph.preview_checked.clone(),
            };
            s.catalog.apply(op).unwrap();
            let revision = s.catalog.revision;
            let result = s.execute("library.findMissing", &plan).unwrap();
            assert_eq!(result["found"], json!([]), "the catalog lost the hash the worker verified: {result}");
            assert_eq!(result["missing"], 1, "{result}");
            assert_eq!(s.catalog.revision, revision, "a skipped plan makes no edit");
            let photo = s.catalog.photo(id).unwrap();
            assert_eq!(photo.meta.fuji_recipe, meta.fuji_recipe);
            assert!(photo.meta.fuji_recipe_known);
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        match case {
            "changed" => std::fs::write(&dest, b"replacement bytes").unwrap(),
            "missing" => std::fs::remove_file(&dest).unwrap(),
            _ => {}
        }
        let result = s.execute("library.findMissing", &plan).unwrap();
        let photo = s.catalog.photo(id).unwrap();
        assert!(photo.meta.fuji_recipe.is_none(), "{case}");
        assert!(!photo.meta.fuji_recipe_known, "{case}");
        assert_eq!(result["found"][0]["verified"], true, "the planning hint is not current proof: {case}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().meta.fuji_recipe, meta.fuji_recipe);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A renamed file whose size is unknown (0) but whose content hash is known is still found by
/// content: the hash alone is enough to confirm it is the same photo.
#[test]
fn find_missing_matches_renamed_file_by_content_without_size() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = temp_dir("missing-no-size");
    std::fs::create_dir_all(dir.join("found")).unwrap();
    let content = b"same pixels as the original";
    let renamed = dir.join("found").join("Trip-001.png");
    std::fs::write(&renamed, content).unwrap();
    let hash = lightcraft_preview::hash_bytes(content).to_string();
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(
        id,
        Source::File { path: dir.join("gone").join("orig.png").to_string_lossy().into_owned() },
        "orig.png",
        "PNG",
        48,
        32,
        "2026-01-01T10:00:00",
    );
    p.file_size = 0;
    p.content_hash = Some(hash);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("found").to_string_lossy()})).unwrap();
    let found = r["found"].as_array().map(Vec::len);
    assert_eq!(found, Some(1), "renamed file matched by content without a recorded size: {r}");
    assert_eq!(r["found"][0]["to"], json!(renamed.to_string_lossy().to_string()), "{r}");
    assert_eq!(r["found"][0]["by"], json!("content"), "{r}");
    assert_eq!(r["missing"], 0, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #104: the app plans Find Missing on a worker thread (no session) and relinks the plan
/// afterwards; that gives exactly what the synchronous command gives — renamed files by content,
/// impostors and look-alikes skipped (`ambiguous`).
#[test]
fn find_missing_planned_on_a_worker_matches_the_command() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-worker");
    let folder = dir.join("moved").to_string_lossy().to_string();
    let candidates = find_candidates(&s);
    let f = folder.clone();
    let plan = std::thread::spawn(move || plan_find_missing(&candidates, &f)).join().unwrap().unwrap();
    assert_eq!((plan.found.len(), plan.missing, plan.ambiguous.len()), (2, 1, 1), "{plan:?}");
    let applied = s.execute("library.findMissing", &plan.to_json()).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.execute("library.missing", &json!({})).unwrap().as_array().map(Vec::len), Some(3), "undo restores all three");
    let direct = s.execute("library.findMissing", &json!({"folder": folder})).unwrap();
    assert_eq!(applied, direct);
    assert_eq!(direct["found"].as_array().map(Vec::len), Some(2), "{direct}");
    assert_eq!(direct["ambiguous"].as_array().map(Vec::len), Some(1), "{direct}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder that is there but may not be listed is an error, not a search that found nothing, as in an empty folder.
#[test]
fn find_missing_fails_for_a_folder_it_cannot_list() {
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-unlistable");
    let folder = dir.join("closed");
    std::fs::create_dir_all(&folder).unwrap();
    let p = json!({"folder": folder.to_string_lossy()});
    let empty = s.execute("library.findMissing", &p).unwrap();
    assert_eq!((empty["found"].as_array().map(Vec::len), &empty["missing"]), (Some(0), &json!(3)), "{empty}");
    match Unlistable::new(&folder) {
        Some(_closed) => {
            let e = s.execute("library.findMissing", &p).unwrap_err().to_string();
            assert!(e.contains("couldn't be listed"), "{e}");
        }
        None => lightcraft_testkit::skip!(System, "a folder can't be made unlistable here (running as root)"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What can't be seen may be a photo's file, or a look-alike of the one that was found: a file with only the name and
/// size is then left for the user to check, while one the content confirms is still relinked. So for a subfolder that
/// can't be listed, one whose files' sizes can't be read, and a file whose content can't be read.
#[cfg(unix)]
#[test]
fn find_missing_relinks_only_confirmed_files_when_part_of_the_folder_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    for (closed, closed_mode, usual) in [("moved/real", 0o000, 0o755), ("moved/real", 0o444, 0o755), ("moved/real/Trip-002.png", 0o000, 0o644)] {
        let (dir, mut s) = renamed_and_ambiguous_scene("missing-incomplete");
        let p = json!({"folder": dir.join("moved").to_string_lossy()});
        mode(&dir.join(closed), closed_mode);
        let root = std::fs::File::open(dir.join("moved/real/Trip-002.png")).is_ok();
        let partial = s.execute("library.findMissing", &p);
        // (before anything is asserted: a folder left closed can't be removed)
        mode(&dir.join(closed), usual);
        if root {
            lightcraft_testkit::skip!(System, "permissions don't stop this process (running as root)");
            return;
        }
        let r = partial.unwrap();
        assert_eq!(r["incomplete"], true, "{closed} {closed_mode:o}: {r}");
        assert_eq!(r["found"].as_array().map(Vec::len), Some(1), "{closed} {closed_mode:o}: {r}");
        assert_eq!(r["found"][0]["verified"], true, "{closed} {closed_mode:o}: {r}");
        assert_eq!(r["ambiguous"].as_array().map(Vec::len), Some(2), "the look-alikes that could be seen are offered: {r}");
        // everything can be read again: b's own file is found, and c has two look-alikes
        let r = s.execute("library.findMissing", &p).unwrap();
        assert!(r.get("incomplete").is_none(), "{r}");
        assert_eq!(r["found"][0]["verified"], true, "{r}");
        assert_eq!(r["ambiguous"].as_array().map(Vec::len), Some(1), "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // neither photo has a hash, and only the second one's file can't be read: the first is not relinked either,
    // though it is matched before the second one's size is needed
    let dir = temp_dir("missing-incomplete-later");
    std::fs::create_dir_all(dir.join("found/closed")).unwrap();
    std::fs::write(dir.join("found/a.png"), b"pixels").unwrap();
    std::fs::write(dir.join("found/closed/b.png"), b"pixels").unwrap();
    let mut s = Session::new().with_fs();
    for name in ["a.png", "b.png"] {
        let source = lightcraft_catalog::Source::File { path: dir.join(name).to_string_lossy().into_owned() };
        let mut p = lightcraft_catalog::Photo::new(s.catalog.alloc_photo_id(), source, name, "PNG", 48, 32, CLOCK);
        p.file_size = 6;
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    mode(&dir.join("found/closed"), 0o444);
    let partial = s.execute("library.findMissing", &json!({"folder": dir.join("found").to_string_lossy()}));
    mode(&dir.join("found/closed"), 0o755);
    let r = partial.unwrap();
    assert_eq!(
        (&r["incomplete"], r["found"].as_array().map(Vec::len), r["ambiguous"].as_array().map(Vec::len)),
        (&json!(true), Some(0), Some(1)),
        "{r}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A link to a file that is gone hides nothing: the search is complete, and the one file with the name and size is taken.
#[cfg(unix)]
#[test]
fn find_missing_is_complete_beside_a_link_to_nothing() {
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-dangling");
    std::fs::remove_file(dir.join("moved/real/c.png")).unwrap();
    std::os::unix::fs::symlink(dir.join("nowhere/c.png"), dir.join("moved/real/c.png")).unwrap();
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("moved").to_string_lossy()})).unwrap();
    assert!(r.get("incomplete").is_none(), "{r}");
    assert_eq!((r["found"].as_array().map(Vec::len), &r["missing"]), (Some(3), &json!(0)), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A second copy of A has the name B is missing. With A located elsewhere the
/// worker can only offer it to B. Undo makes A a contender again (#5539).
#[test]
fn find_missing_undo_restores_a_content_claim_before_a_name_only_relink() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    use lightcraft_catalog::{Op, Photo, Source};

    let dir = temp_dir("missing-undo-content");
    let folder = dir.join("found");
    std::fs::create_dir_all(&folder).unwrap();
    let bytes = b"original A";
    let present = dir.join("located.png");
    std::fs::write(&present, bytes).unwrap();
    std::fs::copy(&present, folder.join("b.png")).unwrap();
    let mut s = Session::new();
    let mut add = |name: &str, hash| {
        let id = s.catalog.alloc_photo_id();
        let source = Source::File { path: dir.join(name).to_string_lossy().into_owned() };
        let mut p = Photo::new(id, source, name, "PNG", 48, 32, CLOCK);
        p.content_hash = hash;
        p.file_size = bytes.len() as u64;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let a = add("a.png", Some(lightcraft_preview::hash_bytes(bytes).to_string()));
    let b = add("b.png", None);
    s.execute("photo.relink", &json!({"id": a.0, "path": present})).unwrap();
    let search = |s: &Session| plan_find_missing(&find_candidates(s), &folder.to_string_lossy()).unwrap();
    let plan = search(&s);
    assert_eq!(plan.found.len(), 1);
    assert_eq!(plan.found[0].id, b);
    assert!(!plan.found[0].verified);
    s.execute("edit.undo", &json!({})).unwrap();
    let revision = s.catalog.revision;
    let result = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(result["found"], json!([]), "the stale name match took A's file: {result}");
    assert_eq!(result["missing"], 1);
    assert_eq!(s.catalog.revision, revision, "a skipped plan does not create an undo step");
    let retry = search(&s);
    assert_eq!(retry.found.len(), 1);
    assert_eq!(retry.found[0].id, a);
    assert!(retry.found[0].verified);
    assert_eq!(retry.missing, 1);
    // Skipping an unsafe plan must also leave Redo available.
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().library_file(), present.to_str());
    assert_eq!(s.execute("library.findMissing", &retry.to_json()).unwrap()["found"], json!([]));
    // A redo that restores membership can revive a content claim too.
    s.execute("edit.undo", &json!({})).unwrap();
    s.commit("Delete", Op::SetDeleted { id: a, deleted: true, deleted_at: None }).unwrap();
    s.commit("Restore", Op::SetDeleted { id: a, deleted: false, deleted_at: None }).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let pending = search(&s);
    assert_eq!(pending.found[0].id, b);
    s.execute("edit.redo", &json!({})).unwrap();
    let result = s.execute("library.findMissing", &pending.to_json()).unwrap();
    assert_eq!(result["found"], json!([]));
    let _ = std::fs::remove_dir_all(dir);
}

/// A same-name hit can be content-verified. Keep that distinction across
/// the worker's JSON handoff, and ignore ratings when validating the snapshot.
#[test]
fn find_missing_rechecks_only_unverified_matches_after_file_changes() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    use lightcraft_catalog::Op;

    let (dir, mut s) = renamed_and_ambiguous_scene("missing-revision");
    let moved = dir.join("moved");
    std::fs::rename(moved.join("Trip-001.png"), moved.join("a.png")).unwrap();
    std::fs::remove_file(moved.join("real/c.png")).unwrap();
    let search = |s: &Session| plan_find_missing(&find_candidates(s), &moved.to_string_lossy()).unwrap();
    let plan = search(&s);
    let a = plan.found.iter().find(|f| f.from.ends_with("a.png")).unwrap();
    let b = plan.found.iter().find(|f| f.from.ends_with("b.png")).unwrap();
    let c = plan.found.iter().find(|f| f.from.ends_with("c.png")).unwrap();
    assert!(a.verified && !c.verified);
    s.commit("Rating", Op::SetRating { id: c.id, rating: 3 }).unwrap();
    let r = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(r["found"].as_array().unwrap().len(), 3, "{r}");
    s.execute("edit.undo", &json!({})).unwrap();

    let plan = search(&s);
    s.execute("photo.relink", &json!({"id": b.id.0, "path": b.to})).unwrap();
    let r = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(r["found"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["found"][0]["id"], a.id.0, "{r}");
    assert_eq!(r["missing"], 1, "{r}");
    assert_eq!(s.catalog.photo(c.id).unwrap().library_file(), Some(c.from.as_str()));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(a.id).unwrap().library_file(), Some(a.from.as_str()));
    assert_eq!(s.catalog.photo(b.id).unwrap().library_file(), Some(b.to.as_str()));
    let _ = std::fs::remove_dir_all(dir);
}

/// Album, stack and Local browsing operations can invalidate catalog-wide
/// tallies without changing any of the files in the search.
#[test]
fn find_missing_folder_browsing_keeps_a_name_match() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    use lightcraft_catalog::Op;

    let (dir, mut s) = renamed_and_ambiguous_scene("missing-browse");
    let moved = dir.join("moved");
    std::fs::remove_file(moved.join("real/c.png")).unwrap();
    let mut snapshot = find_candidates(&s);
    snapshot.retain(|c| c.path.ends_with("c.png"));
    let plan = plan_find_missing(&snapshot, &moved.to_string_lossy()).unwrap();
    assert_eq!(plan.found.len(), 1);
    assert!(!plan.found[0].verified);
    s.catalog.apply(Op::SetBrowsed { folder: "elsewhere".into(), at: Some(CLOCK.into()) }).unwrap();
    let result = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(result["found"].as_array().unwrap().len(), 1, "{result}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A plan checked the previous content. Undoing a content change can
/// restore different bytes at the same catalog path during the search.
#[test]
fn find_missing_verified_hit_must_still_match_the_recorded_content() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    use lightcraft_catalog::Op;

    let (dir, mut s) = renamed_and_ambiguous_scene("missing-reload");
    let plan = plan_find_missing(&find_candidates(&s), &dir.join("moved").to_string_lossy()).unwrap();
    let a = plan.found.iter().find(|f| f.from.ends_with("a.png")).unwrap();
    assert!(a.verified);
    let photo = s.catalog.photo(a.id).unwrap();
    let op = Op::SetContent {
        id: a.id,
        width: photo.width,
        height: photo.height,
        file_size: photo.file_size,
        content_hash: Some(lightcraft_preview::hash_bytes(b"different file").to_string()),
        preview_only: None,
        preview_checked: String::new(),
    };
    s.commit("Reload", op).unwrap();
    let result = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(result["found"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(result["missing"], 2);
    assert_eq!(s.catalog.photo(a.id).unwrap().library_file(), Some(a.from.as_str()));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn find_missing_worker_cannot_commit_to_another_library_with_matching_ids() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};

    let (dir, s) = renamed_and_ambiguous_scene("missing-switch");
    let plan = plan_find_missing(&find_candidates(&s), &dir.join("moved").to_string_lossy()).unwrap();
    let mut other = Session::new();
    other.catalog = s.catalog.clone();
    assert!(other.execute("library.findMissing", &plan.to_json()).is_err());
    assert_eq!(other.catalog.revision, s.catalog.revision);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn find_missing_keeps_legacy_lists_and_rejects_damaged_worker_stamps() {
    use crate::cmd::missing::{FindPlan, find_candidates, plan_find_missing};

    let (dir, mut s) = renamed_and_ambiguous_scene("missing-json");
    let plan = plan_find_missing(&find_candidates(&s), &dir.join("moved").to_string_lossy()).unwrap();
    let mut pending = plan.to_json();
    assert_eq!(FindPlan::from_json(&pending), plan);
    for field in ["snapshotLibrary", "snapshotRevision"] {
        let mut partial = pending.clone();
        partial.as_object_mut().unwrap().remove(field);
        let revision = s.catalog.revision;
        assert!(s.execute("library.findMissing", &partial).is_err(), "missing {field}");
        assert_eq!(s.catalog.revision, revision);
    }
    pending["snapshotRevision"] = json!("invalid");
    assert!(s.execute("library.findMissing", &pending).is_err());

    // The explicit relink command predates worker stamps and verification.
    let hit = &plan.found[0];
    let legacy = json!({"found":[{"id":hit.id.0,"from":hit.from,"to":hit.to,"by":"name"}]});
    let result = s.execute("library.findMissing", &legacy).unwrap();
    assert_eq!(result, json!({"found":[{"id":hit.id.0,"from":hit.from,"to":hit.to,"by":"name","verified":false}],"missing":0,"ambiguous":[]}));
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #104: a plan made on a worker is re-checked when it is applied: a photo relinked
/// meanwhile is left alone, and a file that is now another photo's original isn't used.
#[test]
fn find_missing_plan_is_rechecked_when_applied() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-recheck");
    let plan = plan_find_missing(&find_candidates(&s), &dir.join("moved").to_string_lossy()).unwrap();
    let to = |name: &str| plan.found.iter().find(|f| f.from.ends_with(name)).unwrap().clone();
    let (a, b) = (to("a.png"), to("b.png"));
    // meanwhile: a is relinked by hand (elsewhere), and the ambiguous c is pointed at b's file
    std::fs::copy(&a.to, dir.join("a-elsewhere.png")).unwrap();
    s.execute("photo.relink", &json!({"id": a.id.0, "path": dir.join("a-elsewhere.png").to_string_lossy()})).unwrap();
    let c = plan.ambiguous[0].id;
    s.execute("photo.relink", &json!({"id": c.0, "path": b.to})).unwrap();
    let r = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(r["found"].as_array().map(Vec::len), Some(0), "{r}");
    assert_eq!(r["ambiguous"].as_array().map(Vec::len), Some(0), "c isn't missing any more: {r}");
    assert_eq!(r["missing"], 1, "b stays missing: its file is c's now: {r}");
    let path_of = |id: lightcraft_catalog::PhotoId| match &s.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => String::new(),
    };
    assert_eq!(path_of(a.id), dir.join("a-elsewhere.png").to_string_lossy());
    assert_eq!(path_of(b.id), b.from);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library made on Windows names its originals with Windows paths; opened on macOS or Linux
/// they are missing until Find Missing finds them by name, there as everywhere: the name follows
/// the last `/` or `\`, any letter case, the size checked when one is on record, look-alikes
/// reported rather than guessed, and undo puts back the path exactly as spelled.
#[test]
fn find_missing_finds_the_files_of_a_library_made_on_windows() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let dir = temp_dir("missing-windows");
    for (rel, bytes) in [("found/a.jpg", &b"x"[..]), ("found/deep/b.jpg", b"xyz"), ("found/one/twin.jpg", b"x"), ("found/two/twin.jpg", b"x")] {
        std::fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
        std::fs::write(dir.join(rel), bytes).unwrap();
    }
    let mut s = Session::new();
    // as a Windows library may list them: no content hash, and a size only for b
    let mut add = |path: &str, size: u64| {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.into() }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
        p.file_size = size;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let (a, b, twin) = (add(r"C:\Users\me\Photos\a.jpg", 0), add(r"D:\Shoot\2019\B.JPG", 3), add(r"C:\Users\me\Photos\twin.jpg", 0));
    let path_of = |s: &Session, id: PhotoId| match &s.catalog.photo(id).unwrap().source {
        Source::File { path } => path.clone(),
        _ => String::new(),
    };
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("found").to_string_lossy()})).unwrap();
    assert_eq!(path_of(&s, a), dir.join("found").join("a.jpg").to_string_lossy(), "found by its name: {r}");
    assert_eq!(path_of(&s, b), dir.join("found").join("deep").join("b.jpg").to_string_lossy(), "found by its name, any case, and size: {r}");
    assert_eq!(path_of(&s, twin), r"C:\Users\me\Photos\twin.jpg", "two files of its name: not guessed: {r}");
    assert_eq!(r["ambiguous"][0]["candidates"].as_array().map(Vec::len), Some(2), "both look-alikes reported: {r}");
    assert_eq!(r["missing"], 1, "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(
        (path_of(&s, a), path_of(&s, b)),
        (r"C:\Users\me\Photos\a.jpg".to_string(), r"D:\Shoot\2019\B.JPG".to_string()),
        "one undo step puts back the Windows paths as they were spelled"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// On macOS and Linux `\` may be part of a file name. Find Missing names the files it finds by
/// the same rule as the missing photos, so `a\b.jpg` isn't relinked to a `b.jpg` beside it
/// unasked: the two are reported as look-alikes.
#[cfg(unix)]
#[test]
fn find_missing_does_not_take_a_look_alike_for_a_file_name_with_a_backslash() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = temp_dir("missing-backslash");
    std::fs::create_dir_all(dir.join("found")).unwrap();
    for name in [r"a\b.jpg", "b.jpg"] {
        std::fs::write(dir.join("found").join(name), b"x").unwrap();
    }
    let mut s = Session::new();
    let gone = dir.join("gone").join(r"a\b.jpg").to_string_lossy().to_string();
    let id = s.catalog.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: gone.clone() }, "x.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("found").to_string_lossy()})).unwrap();
    assert!(matches!(&s.catalog.photo(id).unwrap().source, Source::File { path } if *path == gone), "not relinked to b.jpg: {r}");
    assert_eq!(r["ambiguous"][0]["candidates"].as_array().map(Vec::len), Some(2), "both reported: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A PNG whose Exif records an exposure, a position and a capture time; `xmp` replaces the capture time.
fn write_png_with_exposure(path: &Path, seed: u8, xmp: Option<&str>) {
    let capture = lightcraft_meta::DateTime { year: 2019, month: 7, day: 4, hour: 6, minute: 30, ..Default::default() };
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
        exposure_time: Some(1.0 / 250.0),
        f_number: Some(2.8),
        iso: Some(400),
        focal_length: Some(35.0),
        gps: Some(lightcraft_meta::Gps { latitude: 43.7904, longitude: -110.6818, altitude: None }),
        capture_time: xmp.is_none().then_some(capture),
        ..Default::default()
    });
    write_png_with_metadata(path, seed, Some(&exif), xmp);
}

/// The exposure a photo's record holds: shutter, aperture, ISO and focal length.
fn exposure(p: &lightcraft_catalog::Photo) -> (&str, Option<f32>, Option<u32>, Option<f32>) {
    (&p.meta.shutter, p.meta.aperture, p.meta.iso, p.meta.focal_mm)
}

/// A library with the one photo of a Lightroom catalog whose file was absent at the import, so never read; the
/// catalog gives it the capture time `captured`, if any. With the folder to remove and the record.
fn never_read_photo(tag: &str, captured: Option<&str>) -> (PathBuf, Session, std::sync::Arc<lightcraft_catalog::Photo>) {
    never_read_photo_with(tag, captured, None)
}

/// [`never_read_photo`] of a catalog that also keeps its own XMP packet for the photo.
fn never_read_photo_with(tag: &str, captured: Option<&str>, packet: Option<&str>) -> (PathBuf, Session, std::sync::Arc<lightcraft_catalog::Photo>) {
    use crate::lightroom_fixture as fixture;
    let dir = fixture::dir(tag);
    let mut tables = fixture::one_photo(&dir.join("originals"), "s = { Exposure2012 = 1.25 }");
    if let Some(packet) = packet {
        tables.push(fixture::Table {
            name: "Adobe_AdditionalMetadata",
            columns: "id_local INTEGER PRIMARY KEY, image, xmp",
            rows: vec![vec![fixture::Field::Integer(1), fixture::Field::Integer(1), fixture::text(packet)]],
        });
    }
    if let Some(captured) = captured {
        let images = tables.iter_mut().find(|t| t.name == "Adobe_images").unwrap();
        images.columns = "id_local INTEGER PRIMARY KEY, id_global UNIQUE NOT NULL, fileFormat NOT NULL DEFAULT 'unset', fileHeight, fileWidth, masterImage INTEGER, pick NOT NULL DEFAULT 0, rating, rootFile INTEGER NOT NULL DEFAULT 0, captureTime";
        images.rows[0].push(fixture::text(captured));
    }
    let catalog = dir.join("test.lrcat");
    fixture::write(&catalog, &tables);
    let mut s = Session::new().with_fs();
    crate::lightroom_catalog::import(&mut s, &catalog, false).unwrap();
    let photo = s.catalog.photos().next().unwrap().clone();
    assert!(photo.content_hash.is_none(), "the record was never read");
    assert_eq!(exposure(&photo), ("", None, None, None));
    (dir, s, photo)
}

/// What a file import reads of `path`.
fn read_at_import(path: &Path) -> std::sync::Arc<lightcraft_catalog::Photo> {
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    s.catalog.photos().next().unwrap().clone()
}

/// Issue #3965: a Lightroom catalog import leaves a photo whose file was absent as a record made from the catalog's
/// row alone. Locating its file is the first read of it, so the exposure and the capture time are filled as a file
/// import reads them.
#[test]
fn locating_a_never_read_photo_fills_its_exposure() {
    let (dir, mut s, before) = never_read_photo("relink-never-read", None);
    assert_eq!(before.captured, None);
    let found = dir.join("found/test.png");
    write_png_with_exposure(&found, 3, None);
    s.execute("photo.relink", &json!({"id": before.id.0, "path": found.to_string_lossy()})).unwrap();
    let read = read_at_import(&found);
    assert!(matches!(exposure(&read), (shutter, Some(_), Some(_), Some(_)) if !shutter.is_empty()), "{:?}", read.meta);
    assert!(read.captured.is_some());
    let after = s.catalog.photo(before.id).unwrap();
    assert_eq!(exposure(after), exposure(&read));
    assert_eq!(after.meta.exposure_time, read.meta.exposure_time);
    assert_eq!(after.captured, read.captured);
    // one undo step: the old path, and the record as the catalog import left it
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(before.id).unwrap(), &before);
    let _ = std::fs::remove_dir_all(dir);
}

/// The fill takes nothing from the record: the capture time the catalog gave and a field set by hand stay, beside
/// the fields the file fills.
#[test]
fn locating_a_never_read_photo_keeps_what_its_record_holds() {
    let (dir, mut s, imported) = never_read_photo("relink-never-read-kept", Some("2001-02-03T04:05:06"));
    assert!(imported.captured.is_some(), "the catalog's capture time was read");
    let found = dir.join("found/test.png");
    write_png_with_exposure(&found, 5, None);
    let read = read_at_import(&found);
    assert_ne!(read.captured, imported.captured);
    let mut meta = imported.meta.clone();
    meta.iso = read.meta.iso.map(|iso| iso * 2);
    s.catalog.apply(lightcraft_catalog::Op::SetMeta { id: imported.id, meta: Box::new(meta.clone()) }).unwrap();
    s.execute("photo.relink", &json!({"id": imported.id.0, "path": found.to_string_lossy()})).unwrap();
    let after = s.catalog.photo(imported.id).unwrap();
    assert_eq!(after.captured, imported.captured);
    assert_eq!(after.meta.iso, meta.iso);
    assert_eq!(after.meta.aperture, read.meta.aperture, "the empty fields are filled");
    let _ = std::fs::remove_dir_all(dir);
}

/// A position removed by hand does not come back from the file: only what nobody touched is filled.
#[test]
fn locating_a_never_read_photo_keeps_its_removed_position() {
    let (dir, mut s, imported) = never_read_photo("relink-never-read-position", None);
    let id = imported.id.0;
    s.execute("photo.setGps", &json!({"ids": [id], "lat": 10.0, "lon": 20.0})).unwrap();
    s.execute("photo.removeGps", &json!({"ids": [id]})).unwrap();
    let found = dir.join("found/test.png");
    write_png_with_exposure(&found, 7, None);
    assert!(read_at_import(&found).meta.gps.is_some());
    s.execute("photo.relink", &json!({"id": id, "path": found.to_string_lossy()})).unwrap();
    let after = s.catalog.photo(imported.id).unwrap();
    assert_eq!(after.meta.gps, None);
    assert!(after.meta.aperture.is_some(), "the empty fields are filled");
    let _ = std::fs::remove_dir_all(dir);
}

/// With automatic XMP writing on, the sidecar beside the located file is left alone, also by undo and redo: it was
/// never read, so a write would take out what the catalog does not know.
#[test]
fn locating_a_never_read_photo_leaves_its_unread_sidecar() {
    let (dir, mut s, imported) = never_read_photo("relink-never-read-sidecar", None);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let found = dir.join("found/test.png");
    write_png_with_exposure(&found, 8, None);
    let sidecar = found.with_extension("xmp");
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title><rdf:Alt><rdf:li xml:lang="x-default">Teton dawn</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(&sidecar, xmp).unwrap();
    s.execute("photo.relink", &json!({"id": imported.id.0, "path": found.to_string_lossy()})).unwrap();
    assert!(s.catalog.photo(imported.id).unwrap().meta.aperture.is_some(), "the empty fields are filled");
    let unread = || std::fs::read_to_string(&sidecar).unwrap() == xmp;
    assert!(unread(), "after the relink");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(unread(), "after undo");
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(s.catalog.photo(imported.id).unwrap().meta.aperture.is_some(), "filled again");
    assert!(unread(), "after redo");
    // located while an import was running, which then folds the steps made since into one, all but this one
    s.execute("album.create", &json!({"name": "Meanwhile"})).unwrap();
    s.merge_undo(2, "Add 1 Photo");
    for command in ["edit.undo", "edit.undo", "edit.redo", "edit.redo"] {
        s.execute(command, &json!({})).unwrap();
        assert!(unread(), "after {command} beside another step");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #6544: a save over a sidecar that was never read took out what the library has no value for (its title,
/// caption and keywords). Saves now leave those, the first and every later one, until the library has a value or reads
/// the sidecar; from then on, clearing the field clears it in the file. The photo is located, or its file is back
/// where the catalog said.
#[test]
fn saves_keep_what_a_never_read_sidecar_says() {
    let packet = |metadata| lightcraft_meta::write_xmp(&metadata, None);
    let cached = packet(lightcraft_meta::Metadata { artist: Some("Ada".into()), ..Default::default() });
    let theirs = packet(lightcraft_meta::Metadata {
        title: Some("Teton dawn".into()),
        caption: Some("First light".into()),
        keywords: vec!["Wyoming".into()],
        hierarchical_keywords: vec!["Places|Wyoming".into()],
        ..Default::default()
    });
    for located in [true, false] {
        let (dir, mut s, imported) = never_read_photo_with(if located { "unread-located" } else { "unread-back" }, None, Some(&cached));
        let id = imported.id.0;
        assert_eq!(imported.meta.creator, "Ada", "the catalog's own packet was read");
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        let file = dir.join(if located { "found/test.png" } else { "originals/Photos/test.ARW" });
        write_png_with_exposure(&file, 8, None);
        let sidecar = file.with_extension("xmp");
        std::fs::write(&sidecar, &theirs).unwrap();
        if located {
            s.execute("photo.relink", &json!({"id": id, "path": file.to_string_lossy()})).unwrap();
        }
        let saved = || lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap().metadata;
        let kept = |m: &lightcraft_meta::Metadata| (m.caption.clone(), m.keywords.clone(), m.hierarchical_keywords.clone());
        let unread = (Some("First light".to_string()), vec!["Wyoming".to_string()], vec!["Places|Wyoming".to_string()]);
        for (command, args, rating) in
            [("photo.rate", json!({"ids": [id], "rating": 3}), 3), ("photo.rate", json!({"ids": [id], "rating": 4}), 4), ("edit.undo", json!({}), 3)]
        {
            s.execute(command, &args).unwrap();
            let now = saved();
            assert_eq!((now.rating, now.artist.as_deref()), (Some(rating), Some("Ada")), "{command}: saved, located: {located}");
            assert_eq!((now.title.as_deref(), kept(&now)), (Some("Teton dawn"), unread.clone()), "{command}, located: {located}");
        }
        // the first read of the file reads no sidecar
        if !located {
            s.execute("photo.reload", &json!({"ids": [id]})).unwrap();
            assert!(s.catalog.photo(imported.id).unwrap().content_hash.is_some());
        }
        // a title of the library's own replaces the file's, and clearing it clears it there; the rest is still unread
        for (title, now) in [("Mine", Some("Mine")), ("", None)] {
            s.execute("photo.setMeta", &json!({"ids": [id], "title": title})).unwrap();
            assert_eq!((saved().title.as_deref(), kept(&saved())), (now, unread.clone()), "located: {located}");
        }
        // names in the file never stand beside other paths
        s.execute("photo.setMeta", &json!({"ids": [id], "keywords": ["dawn"]})).unwrap();
        assert_eq!(kept(&saved()), (unread.0.clone(), vec!["dawn".to_string()], Vec::new()), "located: {located}");
        // once read, what the user clears is cleared in the file
        s.execute("photo.readMetadataFromFile", &json!({"ids": [id]})).unwrap();
        assert_eq!(s.catalog.photo(imported.id).unwrap().meta.caption, "First light");
        s.execute("photo.setMeta", &json!({"ids": [id], "caption": ""})).unwrap();
        assert_eq!(saved().caption, None, "located: {located}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// LightCraft's settings in a sidecar don't say that this library knows its values: another library can have written it. The
/// title there stays, whether the photo was located, its file is back, or it was imported before the sidecar came. Once
/// this library has saved it, a title cleared is cleared there (review of #6787).
#[test]
fn saves_keep_what_the_sidecar_of_another_lightcraft_library_says() {
    let demo = Session::with_demo();
    let mut other = (**demo.catalog.photos().next().unwrap()).clone();
    other.meta.title = "Teton dawn".into();
    let theirs = crate::sidecar::sidecar_packet(&other, &demo.catalog);
    assert!(lightcraft_meta::parse_xmp(&theirs).unwrap().lc_settings.is_some());
    for (case, file) in [
        ("located", "found/test.png"),
        ("located, from an earlier version", "found/test.png"),
        ("back", "originals/Photos/test.ARW"),
        ("imported", "found/new.png"),
    ] {
        let (dir, mut s, imported) = never_read_photo(&format!("unread-other-library-{}", case.len()), None);
        let file = dir.join(file);
        write_png_with_exposure(&file, 8, None);
        let id = if case == "imported" {
            s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
            s.catalog.photos().find(|p| p.file_name == "new.png").unwrap().id
        } else {
            imported.id
        };
        if case.ends_with("earlier version") {
            s.catalog.apply(lightcraft_catalog::Op::SetSidecarReadProfile { id, profile: None }).unwrap();
        }
        let sidecar = file.with_extension("xmp");
        std::fs::write(&sidecar, &theirs).unwrap();
        if case.starts_with("located") {
            s.execute("photo.relink", &json!({"id": id.0, "path": file.to_string_lossy()})).unwrap();
        }
        let saved = || lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap().metadata;
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": [id.0], "rating": 4})).unwrap();
        assert_eq!((saved().rating, saved().title.as_deref()), (Some(4), Some("Teton dawn")), "{case}");
        for (title, now) in [("Mine", Some("Mine")), ("", None)] {
            s.execute("photo.setMeta", &json!({"ids": [id.0], "title": title})).unwrap();
            assert_eq!(saved().title.as_deref(), now, "{case}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A packet inside the photo's file is not the sidecar beside it: one that another app adds after the import keeps its
/// title when the photo is saved, until LightCraft reads it.
#[test]
fn saves_keep_what_a_sidecar_added_after_an_embedded_packet_says() {
    let dir = super::TestDir::new("unread-after-embedded");
    let file = dir.join("photo.jpg");
    let packet = |metadata| lightcraft_meta::write_xmp(&metadata, None);
    super::xmp::write_jpeg_xmp(&file, &packet(lightcraft_meta::Metadata { rating: Some(2), ..Default::default() }));
    let mut s = Session::new().with_fs();
    let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
    let photo = s.catalog.photos().next().unwrap().clone();
    assert!(photo.rating == 2 && photo.content_hash.is_some(), "the file and its own packet were read");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let sidecar = file.with_extension("xmp");
    std::fs::write(&sidecar, packet(lightcraft_meta::Metadata { title: Some("Teton dawn".into()), ..Default::default() })).unwrap();
    let saved = || lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap().metadata;
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    assert_eq!((saved().rating, saved().title.as_deref()), (Some(4), Some("Teton dawn")));
    s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
    assert_eq!(s.catalog.photo(photo.id).unwrap().meta.title, "Teton dawn");
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    assert_eq!(saved().title, None, "cleared by the user");
}

/// Rereading LightCraft's settings from inside a DNG leaves a later sidecar from another library unread.
#[test]
fn rereading_embedded_lightcraft_settings_leaves_a_later_sidecar_unread() {
    let demo = Session::with_demo();
    let mut other = (**demo.catalog.photos().next().unwrap()).clone();
    other.meta.title.clear();
    other.rating = 2;
    let embedded = crate::sidecar::sidecar_packet(&other, &demo.catalog);
    other.meta.title = "Teton dawn".into();
    let theirs = crate::sidecar::sidecar_packet(&other, &demo.catalog);
    assert!(lightcraft_meta::parse_xmp(&theirs).unwrap().lc_settings.is_some());
    for command in ["photo.readMetadataFromFile", "folder.readMetadata"] {
        let dir = super::TestDir::new(command);
        let file = dir.join("photo.dng");
        std::fs::write(&file, super::xmp::synthetic_dng_with(Some(&embedded), Default::default())).unwrap();
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
        let photo = s.catalog.photos().next().unwrap();
        assert_eq!(photo.kind, lightcraft_catalog::MediaKind::Raw);
        let expected = json!([{"id": photo.id.0, "from": file.to_string_lossy()}]);
        let read = s.execute(command, &json!({"ids": ids, "path": file.parent().unwrap()})).unwrap();
        assert_eq!(read["failed"], json!([]), "{command}: {read}");
        assert_eq!(read["read"], expected, "{command}: {read}");
        let sidecar = file.with_extension("xmp");
        assert!(!sidecar.exists());
        std::fs::write(&sidecar, &theirs).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), Some("Teton dawn")), "{command}");
    }
}

/// A photo pointed at another file, by hand or by Find Missing, has a sidecar nobody read: a save there keeps the title
/// it states. Undo takes the photo back to the sidecar that was read, where an empty title is one the user cleared.
#[test]
fn a_photo_pointed_at_another_file_has_not_read_the_sidecar_there() {
    for find in [false, true] {
        let dir = super::TestDir::new(&format!("unread-after-relink-{find}"));
        let (old, new) = (dir.join("old").join("photo.jpg"), dir.join("new").join("photo.jpg"));
        let packet =
            |title: Option<&str>| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: title.map(Into::into), ..Default::default() }, None);
        for (file, title) in [(&old, "Read"), (&new, "Teton dawn")] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            super::xmp::write_jpeg_xmp(file, &packet(None));
            std::fs::write(file.with_extension("xmp"), packet(Some(title))).unwrap();
        }
        let saved = |file: &std::path::Path| {
            let sidecar = std::fs::read_to_string(file.with_extension("xmp")).unwrap();
            let metadata = lightcraft_meta::parse_xmp(&sidecar).unwrap().metadata;
            (metadata.rating, metadata.title)
        };
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [old.to_string_lossy()]})).unwrap()["imported"].clone();
        let id = s.catalog.photos().next().unwrap().id;
        assert_eq!(s.catalog.photo(id).unwrap().meta.title, "Read");
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        if find {
            std::fs::rename(&old, dir.join("away.jpg")).unwrap();
            s.execute("library.findMissing", &json!({"folder": dir.join("new").to_string_lossy()})).unwrap();
        } else {
            s.execute("photo.relink", &json!({"id": id.0, "path": new.to_string_lossy()})).unwrap();
        }
        let at = |s: &Session, file: &std::path::Path| s.catalog.photo(id).unwrap().library_file() == Some(&*file.to_string_lossy());
        assert!(at(&s, &new));
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(at(&s, &old));
        s.execute("edit.redo", &json!({})).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        assert_eq!(saved(&new), (Some(4), Some("Teton dawn".into())));
        if !find {
            for _ in 0..2 {
                s.execute("edit.undo", &json!({})).unwrap();
            }
            assert!(at(&s, &old));
            s.execute("photo.rate", &json!({"ids": ids, "rating": 3})).unwrap();
            assert_eq!(saved(&old), (Some(3), None), "cleared by the user");
        }
    }
}

fn link_folder(real: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(real, link).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).args([link, real]).output().unwrap().status.success());
}

/// A photo pointed at its own file through a link to its folder still has the sidecar that was read: a title cleared
/// since is cleared there.
#[test]
fn a_photo_pointed_at_its_file_through_a_linked_folder_has_read_its_sidecar() {
    let dir = super::TestDir::new("read-through-link");
    let (real, link) = (dir.join("real"), dir.join("link"));
    std::fs::create_dir_all(&real).unwrap();
    link_folder(&real, &link);
    let packet = |title: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None);
    super::xmp::write_jpeg_xmp(&real.join("photo.jpg"), &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
    std::fs::write(real.join("photo.xmp"), packet("Read")).unwrap();
    let mut s = Session::new().with_fs();
    let ids = s.execute("library.import", &json!({"paths": [real.join("photo.jpg").to_string_lossy()]})).unwrap()["imported"].clone();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    s.execute("photo.relink", &json!({"id": ids[0], "path": link.join("photo.jpg").to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photos().next().unwrap().library_file(), Some(&*link.join("photo.jpg").to_string_lossy()));
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(real.join("photo.xmp")).unwrap()).unwrap().metadata;
    assert_eq!((saved.rating, saved.title), (Some(4), None), "cleared by the user");
}

/// Two missing photos whose titles were cleared after their sidecars (`Read`) were read, and the plan of a search on a
/// worker that found both in `link`, a link to `real`. `one` was renamed in `real` and is found beside the sidecar it had
/// read; `two` is found beside another one (`Teton dawn`).
fn two_photos_found_through_a_link(name: &str) -> (super::TestDir, Session, crate::cmd::missing::FindPlan) {
    let dir = super::TestDir::new(name);
    let mut s = Session::new().with_fs();
    let plan = find_two_photos_through_a_link(&dir, &mut s);
    (dir, s, plan)
}

/// [`two_photos_found_through_a_link`] in the library that `s` has open.
fn find_two_photos_through_a_link(dir: &Path, s: &mut Session) -> crate::cmd::missing::FindPlan {
    use crate::cmd::missing::{find_candidates, plan_find_missing};

    let (real, link, away) = (dir.join("real"), dir.join("link"), dir.join("away"));
    for d in [&real, &away] {
        std::fs::create_dir_all(d).unwrap();
    }
    link_folder(&real, &link);
    let photos = [real.join("one.jpg"), away.join("two.jpg")];
    for (photo, title) in photos.iter().zip(["One", "Two"]) {
        super::xmp::write_jpeg_xmp(photo, &titled(title));
        std::fs::write(photo.with_extension("xmp"), titled("Read")).unwrap();
    }
    let ids = s.execute("library.import", &json!({"paths": photos})).unwrap()["imported"].clone();
    assert!(s.catalog.photos().count() == 2 && s.catalog.photos().all(|p| p.meta.title == "Read"));
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    std::fs::rename(&photos[0], real.join("one.jpeg")).unwrap();
    std::fs::rename(&photos[1], real.join("two.jpg")).unwrap();
    std::fs::write(real.join("two.xmp"), titled("Teton dawn")).unwrap();

    let (snapshot, folder) = (find_candidates(s), link.to_string_lossy().into_owned());
    std::thread::spawn(move || plan_find_missing(&snapshot, &folder)).join().unwrap().unwrap()
}

fn titled(title: &str) -> String {
    lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None)
}

/// [`titled`] as LightCraft saves it: with its settings.
fn saved_titled(title: &str) -> String {
    let settings = serde_json::to_string(&lightcraft_develop::DevelopSettings::default()).unwrap();
    lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, Some(&settings))
}

/// Rate every photo with automatic XMP writing on; the rating and title that the sidecars of
/// [`two_photos_found_through_a_link`] then hold.
fn rated_sidecars(s: &mut Session, dir: &Path) -> [(Option<i8>, Option<String>); 2] {
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    ["one.xmp", "two.xmp"].map(|name| {
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join("real").join(name)).unwrap()).unwrap().metadata;
        (saved.rating, saved.title)
    })
}

/// Find Missing Photos relinks on the app's drawing thread, and a photo's old folder can be on a drive that doesn't answer:
/// whether the sidecar that was read is beside the file it found is the search's to ask.
#[test]
fn find_missing_compares_sidecars_in_the_search_and_not_when_it_relinks() {
    use crate::sidecar::ENTRIES_COMPARED;

    let (dir, mut s, plan) = two_photos_found_through_a_link("find-compares-sidecars");
    let asked = ENTRIES_COMPARED.get();
    let result = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(result["found"].as_array().unwrap().len(), 2, "{result}");
    assert_eq!(ENTRIES_COMPARED.get(), asked, "relinking asks the disk nothing about the sidecars, old or new");
    let [one, two] = rated_sidecars(&mut s, &dir);
    assert_eq!(one, (Some(4), None), "cleared by the user");
    assert_eq!(two, (Some(4), Some("Teton dawn".into())));
}

/// Pointed at the file it has already, a photo keeps the record of the sidecar that this library saved after the search, so
/// a title cleared then is cleared there. Pointed at another file, it has not saved the sidecar there.
#[test]
fn a_photo_pointed_at_its_own_file_keeps_the_sidecar_it_saved() {
    for other in [false, true] {
        let (dir, mut s, plan) = two_photos_found_through_a_link(&format!("relink-keeps-saved-{other}"));
        let (saved, elsewhere) = (dir.join("real").join("one.jpeg.xmp"), dir.join("away").join("one.jpeg"));
        // (both sidecars are others than the search saw, so the photo has read neither)
        std::fs::write(&saved, titled("First light")).unwrap();
        std::fs::write(dir.join("real").join("one.xmp"), titled("Teton dawn")).unwrap();
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        let (id, file) =
            s.catalog.photos().find_map(|p| Some((p.id, p.library_file().filter(|file| file.ends_with("one.jpeg"))?.to_owned()))).unwrap();
        let ids = json!([id.0]);
        s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "full"})).unwrap();
        s.execute("photo.setMeta", &json!({"ids": ids, "title": "Mine"})).unwrap();
        let title = |sidecar: &Path| lightcraft_meta::parse_xmp(&std::fs::read_to_string(sidecar).unwrap()).unwrap().metadata.title;
        assert_eq!(title(&saved).as_deref(), Some("Mine"));
        s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
        std::fs::copy(&file, &elsewhere).unwrap();
        std::fs::copy(&saved, elsewhere.with_extension("jpeg.xmp")).unwrap();
        let to = if other { elsewhere.to_string_lossy().into_owned() } else { file };
        s.execute("photo.relink", &json!({"id": id.0, "path": to})).unwrap();
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let kept = other.then(|| "Mine".to_string());
        assert_eq!(title(&Path::new(&to).with_extension("jpeg.xmp")), kept, "another file: {other}");
    }
}

/// What the search saw of a sidecar is about the one beside the file it found. Pointed at another file afterwards, the photo
/// has not read that file's sidecar, though it holds the very same (review of #6787).
#[test]
fn a_photo_found_and_then_pointed_elsewhere_has_not_read_the_sidecar_there() {
    for other in [false, true] {
        let (dir, mut s, plan) = two_photos_found_through_a_link(&format!("find-then-relink-{other}"));
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        let (found, elsewhere) = (dir.join("real").join("one.jpeg"), dir.join("away").join("one.jpeg"));
        for file in [&found, &found.with_extension("xmp")] {
            std::fs::copy(file, elsewhere.with_file_name(file.file_name().unwrap())).unwrap();
        }
        let id = s.catalog.photos().find(|p| p.library_file().is_some_and(|file| file.ends_with("one.jpeg"))).unwrap().id;
        // (the file it was found at through a link is the same one in its folder)
        let to = if other { elsewhere } else { found };
        s.execute("photo.relink", &json!({"id": id.0, "path": to})).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": [id.0], "rating": 4})).unwrap();
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(to.with_extension("xmp")).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title), (Some(4), other.then(|| "Read".to_string())), "another file: {other}");
    }
}

/// The library in `dir` with the photo `one` of [`find_two_photos_through_a_link`] after this library saved its `sidecar`, as
/// the read record `record` says, and the plan of a search that found it in `folder`.
fn saved_photo_found(dir: &Path, record: Option<&str>, sidecar: &str, folder: &str) -> (Session, PhotoId, crate::cmd::missing::FindPlan) {
    use crate::cmd::missing::{find_candidates, plan_find_missing};

    let mut s = Session::new().with_fs();
    s.open_library(dir.join("library"), false).unwrap();
    find_two_photos_through_a_link(dir, &mut s);
    std::fs::write(dir.join("real").join(sidecar), saved_titled("Saved")).unwrap();
    let one = s.catalog.photos().find(|p| p.file_name == "one.jpg").unwrap().clone();
    let profile = record.map(|record| format!("{record}{}", one.develop.profile.id));
    s.apply_system(lightcraft_catalog::Op::SetSidecarReadProfile { id: one.id, profile }).unwrap();
    let plan = plan_find_missing(&find_candidates(&s), &dir.join(folder).to_string_lossy()).unwrap();
    (s, one.id, plan)
}

/// How a photo's record says that this library saved a sidecar: it names no other one, or one that was read beside it, or
/// there is no record, as after the first save of a photo. The photo is found through a link to its folder, or in it, where
/// the sidecar's path stays.
const SAVED_AND_FOUND: [(Option<&str>, &str, &str, &str); 6] = [
    (Some("/.xmp/"), "one.xmp", "stem", "link"),
    (Some(".xmp/.jpeg.xmp/"), "one.jpeg.xmp", "full", "link"),
    (None, "one.xmp", "stem", "link"),
    (Some("/.xmp/"), "one.xmp", "stem", "real"),
    (Some(".xmp/.jpeg.xmp/"), "one.jpeg.xmp", "full", "real"),
    (None, "one.xmp", "stem", "real"),
];

/// The sidecar that this library saved is one the photo knows too: a title cleared since is cleared there once the photo is
/// found, and so is one that is given and cleared after that save.
#[test]
fn a_photo_found_through_a_link_keeps_the_sidecar_it_saved() {
    for (record, sidecar, naming, folder) in SAVED_AND_FOUND {
        let case = format!("{record:?}, {folder}");
        let dir = super::TestDir::new("find-keeps-saved");
        let (mut s, one, plan) = saved_photo_found(&dir, record, sidecar, folder);
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        assert!(s.catalog.photo(one).unwrap().library_file().is_some_and(|file| file.ends_with("one.jpeg")), "{case}");
        let ids = json!([one.0]);
        let saved = || lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join("real").join(sidecar)).unwrap()).unwrap().metadata;
        s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": naming})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        assert_eq!((saved().rating, saved().title), (Some(4), None), "{case}");
        for title in ["Mine", ""] {
            s.execute("photo.setMeta", &json!({"ids": ids, "title": title})).unwrap();
        }
        assert_eq!(saved().title, None, "{case}: cleared again");
    }
}

/// Not when another library replaced it after the search, with its settings and a title that this one never read: the title
/// stays at every save, also when the library was closed before the first. The settings are the photo's own, as after a save
/// over any sidecar that was never read (review of #6787).
#[test]
fn a_saved_sidecar_replaced_before_the_relink_counts_as_unread() {
    for (record, sidecar, naming, folder) in SAVED_AND_FOUND {
        for restarted in [false, true] {
            let case = format!("{record:?}, {folder}, restarted {restarted}");
            let dir = super::TestDir::new("find-saved-replaced");
            let (mut s, one, plan) = saved_photo_found(&dir, record, sidecar, folder);
            let saved = dir.join("real").join(sidecar);
            let mut theirs = lightcraft_develop::DevelopSettings::default();
            theirs.light.exposure = 1.5;
            let title = lightcraft_meta::Metadata { title: Some("Teton dawn".into()), ..Default::default() };
            std::fs::write(&saved, lightcraft_meta::write_xmp(&title, Some(&serde_json::to_string(&theirs).unwrap()))).unwrap();
            s.execute("library.findMissing", &plan.to_json()).unwrap();
            if restarted {
                s.close_library().unwrap();
                s.open_library(dir.join("library"), false).unwrap();
            }
            let own = s.catalog.photo(one).unwrap().develop.clone();
            assert_ne!(own.light.exposure, theirs.light.exposure, "{case}");
            s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": naming})).unwrap();
            for rating in [4, 5] {
                s.execute("photo.rate", &json!({"ids": [one.0], "rating": rating})).unwrap();
                let packet = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&saved).unwrap()).unwrap();
                assert_eq!((packet.metadata.rating, packet.metadata.title.as_deref()), (Some(rating), Some("Teton dawn")), "{case}");
                assert_eq!(packet.properties.get("lc:unread"), Some(&vec!["dc:title".to_string()]), "{case}");
                let settings: lightcraft_develop::DevelopSettings = serde_json::from_str(&packet.lc_settings.unwrap()).unwrap();
                assert_eq!(settings.light.exposure, own.light.exposure, "{case}: the photo's own settings");
            }
            assert_eq!(s.catalog.photo(one).unwrap().develop, own, "{case}");
        }
    }
}

/// Nor when it was changed in place to a packet of the same length, with its date put back (review of #6787).
#[test]
fn a_saved_sidecar_changed_with_its_date_and_size_kept_counts_as_unread() {
    for (record, sidecar, naming, folder) in SAVED_AND_FOUND {
        let case = format!("{record:?}, {folder}");
        let dir = super::TestDir::new("find-saved-changed-in-place");
        let (mut s, one, plan) = saved_photo_found(&dir, record, sidecar, folder);
        let saved = dir.join("real").join(sidecar);
        let before = std::fs::metadata(&saved).unwrap();
        std::fs::write(&saved, saved_titled("Other")).unwrap();
        std::fs::File::options().write(true).open(&saved).unwrap().set_modified(before.modified().unwrap()).unwrap();
        let after = std::fs::metadata(&saved).unwrap();
        assert_eq!((after.len(), after.modified().unwrap()), (before.len(), before.modified().unwrap()), "{case}");
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": naming})).unwrap();
        for rating in [4, 5] {
            s.execute("photo.rate", &json!({"ids": [one.0], "rating": rating})).unwrap();
            let packet = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&saved).unwrap()).unwrap().metadata;
            assert_eq!((packet.rating, packet.title.as_deref()), (Some(rating), Some("Other")), "{case}");
        }
    }
}

/// Only what the search itself saw counts: neither a plan that says a sidecar was read, nor a sidecar that was replaced
/// after the search, makes the next save remove a title LightCraft never read (review of #6787).
#[test]
fn a_submitted_plan_cannot_make_an_unread_sidecar_count_as_read() {
    let kept = (Some(4), Some("Teton dawn".to_string()));
    for stamped in [true, false] {
        let (dir, mut s, plan) = two_photos_found_through_a_link(&format!("find-forged-sidecar-{stamped}"));
        let mut plan = plan.to_json();
        for hit in plan["found"].as_array_mut().unwrap() {
            hit["sameSidecar"] = json!(".xmp");
        }
        if !stamped {
            // (a list made by hand: not even the search's own find is known to be beside the sidecar that was read)
            plan.as_object_mut().unwrap().retain(|key, _| !key.starts_with("snapshot"));
        }
        std::fs::write(dir.join("real").join("one.xmp"), titled("Teton dawn")).unwrap();
        let result = s.execute("library.findMissing", &plan).unwrap();
        assert_eq!(result["found"].as_array().unwrap().len(), 2, "{result}");
        assert_eq!(rated_sidecars(&mut s, &dir), [kept.clone(), kept.clone()], "stamped {stamped}");
    }
}

/// Nor does a sidecar that was replaced after the photo was relinked, until it is read: a title cleared in LightCraft
/// after that is cleared in it.
#[test]
fn a_sidecar_replaced_after_the_relink_counts_as_unread_until_it_is_read() {
    for read_again in [false, true] {
        let (dir, mut s, plan) = two_photos_found_through_a_link(&format!("find-replaced-later-{read_again}"));
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        std::fs::write(dir.join("real").join("one.xmp"), titled("Teton dawn")).unwrap();
        if read_again {
            let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
            s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
            assert!(s.catalog.photos().all(|p| p.meta.title == "Teton dawn"));
            s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        }
        let title = (!read_again).then(|| "Teton dawn".to_string());
        assert_eq!(rated_sidecars(&mut s, &dir)[0], (Some(4), title), "read again: {read_again}");
    }
}

/// What the search saw is gone once the library is closed: a sidecar that was replaced before the relink isn't taken for
/// read after that either, nor when a save found it replaced and the relink was undone (review of #6787).
#[test]
fn a_sidecar_replaced_before_the_relink_stays_unread_after_a_restart() {
    for undone in [false, true] {
        let dir = super::TestDir::new(&format!("find-replaced-restart-{undone}"));
        let (library, real) = (dir.join("library"), dir.join("real"));
        let kept = (Some(4), Some("Teton dawn".to_string()));
        let mut s = Session::new().with_fs();
        s.open_library(&library, false).unwrap();
        let plan = find_two_photos_through_a_link(&dir, &mut s);
        std::fs::write(real.join("one.xmp"), titled("Teton dawn")).unwrap();
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        if undone {
            assert_eq!(rated_sidecars(&mut s, &dir)[0], kept);
            s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
            // the rating, then the relink
            for _ in 0..2 {
                s.execute("edit.undo", &json!({})).unwrap();
            }
            std::fs::rename(real.join("one.jpeg"), real.join("one.jpg")).unwrap();
            std::fs::rename(real.join("two.jpg"), dir.join("away").join("two.jpg")).unwrap();
        }
        s.close_library().unwrap();
        s.open_library(&library, false).unwrap();
        assert!(s.catalog.photos().count() == 2 && s.catalog.photos().all(|p| p.meta.title.is_empty()));
        assert_eq!(rated_sidecars(&mut s, &dir)[0], kept, "undone {undone}");
    }
}

/// Nor once the photo's other sidecar, this library's own, was read or saved: that says nothing about the replaced one,
/// whose settings are another library's (review of #6787).
#[test]
fn a_replaced_sidecar_stays_unread_after_a_restart_when_the_other_one_was_read_or_saved() {
    for (read, saved_again) in [(true, false), (true, true), (false, true)] {
        let case = format!("read {read}, saved again {saved_again}");
        let dir = super::TestDir::new("find-replaced-other");
        let (library, real) = (dir.join("library"), dir.join("real"));
        let mut s = Session::new().with_fs();
        s.open_library(&library, false).unwrap();
        let plan = find_two_photos_through_a_link(&dir, &mut s);
        std::fs::write(real.join("one.xmp"), saved_titled("Teton dawn")).unwrap();
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        let ids = json!([s.catalog.photos().find(|p| p.file_name == "one.jpeg").unwrap().id.0]);
        let settings = serde_json::to_string(&lightcraft_develop::DevelopSettings::default()).unwrap();
        std::fs::write(real.join("one.jpeg.xmp"), lightcraft_meta::write_xmp(&Default::default(), Some(&settings))).unwrap();
        let rate = |s: &mut Session, naming: &str, rating: i8| {
            s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": naming})).unwrap();
            s.execute("photo.rate", &json!({"ids": ids, "rating": rating})).unwrap();
        };
        if read {
            s.execute("library.xmpPreferences", &json!({"naming": "full"})).unwrap();
            s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
        } else {
            rate(&mut s, "full", 1);
        }
        s.close_library().unwrap();
        s.open_library(&library, false).unwrap();
        if saved_again {
            rate(&mut s, "full", 2);
        }
        rate(&mut s, "stem", 4);
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(real.join("one.xmp")).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), Some("Teton dawn")), "{case}");
    }
}

/// Nor once an import read LightCraft's own sidecar of a photo: the other one, beside the photo where the import puts it,
/// was not read, and its settings can be another library's (review of #6787).
#[test]
fn an_import_leaves_the_sidecar_it_did_not_read_unread() {
    for mode in ["add", "move"] {
        let dir = super::TestDir::new(&format!("import-other-sidecar-{mode}"));
        let (card, library) = (dir.join("card"), dir.join("library"));
        for d in [&card, &library] {
            std::fs::create_dir_all(d).unwrap();
        }
        let from = card.join("photo.jpg");
        super::xmp::write_jpeg_xmp(&from, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
        std::fs::write(card.join("photo.xmp"), saved_titled("")).unwrap();
        let place = if mode == "add" { &card } else { &library };
        std::fs::write(place.join("photo.jpg.xmp"), saved_titled("Teton dawn")).unwrap();
        let mut s = Session::new().with_fs();
        let params = json!({"paths": [from.to_string_lossy()], "mode": mode, "destination": library.to_string_lossy(), "organize": "flat"});
        let ids = s.execute("library.import", &params).unwrap()["imported"].clone();
        assert_eq!(s.catalog.photos().next().unwrap().meta.title, "", "{mode}: photo.xmp was read");
        s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "full"})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(place.join("photo.jpg.xmp")).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), Some("Teton dawn")), "{mode}");
    }
}

/// A photo's only sidecar was saved here, or read as LightCraft's own, and then another library puts one beside the photo
/// under the other name: its title was never read, so it stays at every save there, also after a restart. Both are this
/// library's from then on, so a title that is given and cleared goes from each (review of #6787).
#[test]
fn a_sidecar_put_beside_the_only_one_a_photo_saved_is_unread() {
    // (what the import finds, whether the photo is from before the read record, and whether this library saves first)
    let cases = [
        (None, false, true),
        (None, true, true),
        (Some(titled("")), false, true),
        (Some(saved_titled("")), false, true),
        (Some(saved_titled("")), false, false),
    ];
    for (n, (found, no_record, save_first)) in cases.into_iter().enumerate() {
        for restarted in [false, true] {
            let case = format!("case {n}, restarted {restarted}");
            let dir = super::TestDir::new(&format!("sidecar-beside-saved-{n}-{restarted}"));
            let title = |name: &str| lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap().metadata.title;
            let file = dir.join("photo.jpg");
            super::xmp::write_jpeg_xmp(&file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
            if let Some(found) = &found {
                std::fs::write(dir.join("photo.xmp"), found).unwrap();
            }
            let mut s = Session::new().with_fs();
            s.open_library(dir.join("library"), false).unwrap();
            let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
            if no_record {
                let id = PhotoId(ids[0].as_u64().unwrap());
                s.apply_system(lightcraft_catalog::Op::SetSidecarReadProfile { id, profile: None }).unwrap();
            }
            if save_first {
                s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "stem"})).unwrap();
                s.execute("photo.rate", &json!({"ids": ids, "rating": 3})).unwrap();
            }
            std::fs::write(dir.join("photo.jpg.xmp"), saved_titled("Teton dawn")).unwrap();
            if restarted {
                s.close_library().unwrap();
                s.open_library(dir.join("library"), false).unwrap();
            }
            s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "full"})).unwrap();
            for rating in [4, 5] {
                s.execute("photo.rate", &json!({"ids": ids, "rating": rating})).unwrap();
                assert_eq!(title("photo.jpg.xmp").as_deref(), Some("Teton dawn"), "{case}: rated {rating}");
            }
            for (naming, name) in [("full", "photo.jpg.xmp"), ("stem", "photo.xmp")] {
                s.execute("library.xmpPreferences", &json!({"naming": naming})).unwrap();
                s.execute("photo.setMeta", &json!({"ids": ids, "title": "Mine"})).unwrap();
                assert_eq!(title(name).as_deref(), Some("Mine"), "{case}: {name}");
                s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
                assert_eq!(title(name), None, "{case}: {name} cleared");
            }
        }
    }
}

/// A photo has read another app's sidecar and then saved each of its two, one after the other: both are this library's, so a
/// title cleared afterwards is cleared in each (review of #6787).
#[test]
fn a_save_to_the_sidecar_that_was_read_leaves_the_other_saved_one_ours() {
    let dir = super::TestDir::new("both-sidecars-saved");
    let title = |name: &str| lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap().metadata.title;
    let file = dir.join("photo.jpg");
    super::xmp::write_jpeg_xmp(&file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
    std::fs::write(dir.join("photo.xmp"), titled("Teton dawn")).unwrap();
    std::fs::write(dir.join("photo.jpg.xmp"), titled("Teton dawn")).unwrap();
    let mut s = Session::new().with_fs();
    let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
    for (naming, rating) in [("full", 4), ("stem", 5)] {
        s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": naming})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": rating})).unwrap();
    }
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    s.execute("library.xmpPreferences", &json!({"naming": "full"})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 3})).unwrap();
    assert_eq!((title("photo.xmp"), title("photo.jpg.xmp")), (None, None));
}

/// A replaced sidecar is read when the read of its folder is committed: not by one that is dropped, as the photo was edited
/// meanwhile, but by Read Metadata from Files and Synchronize Folder alike (review of #6787).
#[test]
fn a_sidecar_replaced_after_the_relink_is_read_once_a_folder_read_commits() {
    use crate::cmd::folder_metadata::{Direction, FolderMetadataJob};

    for case in ["dropped", "read", "synchronized"] {
        let (dir, mut s, plan) = two_photos_found_through_a_link(&format!("find-folder-{case}"));
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        std::fs::write(dir.join("real").join("one.xmp"), titled("Teton dawn")).unwrap();
        let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
        let folder = dir.join("link").to_string_lossy().into_owned();
        if case == "synchronized" {
            s.execute("folder.synchronize", &json!({"path": folder, "importNew": false, "readMetadata": true})).unwrap();
        } else {
            let mut job = FolderMetadataJob::plan(&s, Direction::Read, &folder).unwrap();
            while job.step(&mut s) {}
            if case == "dropped" {
                s.execute("photo.rate", &json!({"ids": ids, "rating": 2})).unwrap();
            }
            s.execute_fn("test.finish", |s| job.finish(s)).unwrap();
        }
        let read = case != "dropped";
        assert!(s.catalog.photos().all(|p| (p.meta.title == "Teton dawn") == read), "{case}");
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        let title = (!read).then(|| "Teton dawn".to_string());
        assert_eq!(rated_sidecars(&mut s, &dir)[0], (Some(4), title), "{case}");
    }
}

/// A rename takes along what the search saw of the sidecar, also under a full name (where a raw owns `first.xmp`) and back
/// again: one that was replaced before it is still unread, and one that wasn't is still read (review of #6787).
#[test]
fn renaming_a_found_photo_does_not_make_its_replaced_sidecar_count_as_read() {
    for (replaced, raw, undone, sidecar) in
        [(true, false, false, "first.xmp"), (true, true, false, "first.jpeg.xmp"), (true, true, true, "one.xmp"), (false, false, false, "first.xmp")]
    {
        let case = format!("replaced {replaced}, raw {raw}, undone {undone}");
        let (dir, mut s, plan) = two_photos_found_through_a_link(&format!("find-renamed-{replaced}-{raw}-{undone}"));
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        if replaced {
            std::fs::write(dir.join("real").join("one.xmp"), titled("Teton dawn")).unwrap();
        }
        if raw {
            let raw = dir.join("link").join("first.dng");
            std::fs::write(&raw, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
            s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
        }
        let ids = json!([s.catalog.photos().find(|p| p.file_name == "one.jpeg").unwrap().id.0]);
        s.execute("photo.rename", &json!({"ids": ids, "template": "first"})).unwrap();
        if undone {
            s.execute("edit.undo", &json!({})).unwrap();
        }
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let saved = std::fs::read_to_string(dir.join("real").join(sidecar)).unwrap();
        let saved = lightcraft_meta::parse_xmp(&saved).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), replaced.then_some("Teton dawn")), "{case}");
    }
}

/// A found photo has both `one.jpeg.xmp` and `one.xmp`, and the second was replaced after the search. Saving or reading the
/// first says nothing of the second: a later save there keeps the title LightCraft never read (review of #6787).
#[test]
fn using_one_sidecar_of_a_found_photo_leaves_its_replaced_other_one_unread() {
    for read in [false, true] {
        let (dir, mut s, plan) = two_photos_found_through_a_link(&format!("find-both-sidecars-{read}"));
        let full = dir.join("real").join("one.jpeg.xmp");
        std::fs::write(&full, titled("First light")).unwrap();
        std::fs::write(dir.join("real").join("one.xmp"), titled("Teton dawn")).unwrap();
        s.execute("library.findMissing", &plan.to_json()).unwrap();
        let one = s.catalog.photos().find(|p| p.file_name == "one.jpeg").unwrap().id;
        let ids = json!([one.0]);
        let saved = || lightcraft_meta::parse_xmp(&std::fs::read_to_string(&full).unwrap()).unwrap().metadata;
        s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "full"})).unwrap();
        if read {
            s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
            assert_eq!(s.catalog.photo(one).unwrap().meta.title, "First light");
            s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
            assert_eq!(saved().title, None, "cleared in the one that was read");
            // back to when `one.xmp` was the last one read
            for _ in 0..2 {
                s.execute("edit.undo", &json!({})).unwrap();
            }
            assert_eq!(s.catalog.photo(one).unwrap().meta.title, "");
        } else {
            s.execute("photo.rate", &json!({"ids": ids, "rating": 3})).unwrap();
            assert_eq!((saved().rating, saved().title.as_deref()), (Some(3), Some("First light")));
        }
        s.execute("library.xmpPreferences", &json!({"naming": "stem"})).unwrap();
        assert_eq!(rated_sidecars(&mut s, &dir)[0], (Some(4), Some("Teton dawn".into())), "read: {read}");
    }
}

/// The same with the `one.xmp` that was read still there: reading `one.jpeg.xmp` too leaves it one that was read, so a title
/// cleared since is cleared there.
#[test]
fn reading_one_sidecar_of_a_found_photo_leaves_its_other_one_read() {
    let (dir, mut s, plan) = two_photos_found_through_a_link("find-reads-other-sidecar");
    std::fs::write(dir.join("real").join("one.jpeg.xmp"), titled("First light")).unwrap();
    s.execute("library.findMissing", &plan.to_json()).unwrap();
    let one = s.catalog.photos().find(|p| p.file_name == "one.jpeg").unwrap().id;
    s.execute("library.xmpPreferences", &json!({"naming": "full"})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [one.0]})).unwrap();
    assert_eq!(s.catalog.photo(one).unwrap().meta.title, "First light");
    s.execute("photo.setMeta", &json!({"ids": [one.0], "title": ""})).unwrap();
    s.execute("library.xmpPreferences", &json!({"naming": "stem"})).unwrap();
    assert_eq!(rated_sidecars(&mut s, &dir)[0], (Some(4), None));
}

/// Locate Folder and Synchronize Folder relink on the app's drawing thread too: the part that reads the disk compares the
/// sidecars. The photo's file turns up in its own folder under another name, beside the sidecar that was read, or in
/// another folder beside another one. The same for a sidecar that this library saved and never read. One that is replaced
/// after that part looked was never read either (review of #6787).
#[test]
fn locating_and_synchronizing_a_folder_compare_sidecars_before_they_relink() {
    use crate::sidecar::ENTRIES_COMPARED;

    let packet = |text: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(text.into()), ..Default::default() }, None);
    let runs = [(true, true), (true, false), (false, true), (false, false)];
    let cases = runs.into_iter().flat_map(|(a, b)| [(false, false), (true, false), (true, true)].map(|(linked, replaced)| (a, b, linked, replaced)));
    for (locate, only_saved, linked, replaced) in cases {
        let case = format!("locate {locate}, linked {linked}, only saved {only_saved}, replaced {replaced}");
        let dir = super::TestDir::new("folder-compares-sidecars");
        // (a synchronize finds the file in the folder that sorts first)
        let (shoot, there) = (dir.join("shoot"), dir.join("another"));
        let text = |path: &Path| path.to_string_lossy().into_owned();
        std::fs::create_dir_all(&shoot).unwrap();
        let old = shoot.join("photo.jpg");
        super::xmp::write_jpeg_xmp(&old, &packet("In the file"));
        std::fs::write(shoot.join("photo.xmp"), packet("Read")).unwrap();
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [old]})).unwrap()["imported"].clone();
        assert_eq!(s.catalog.photos().next().unwrap().meta.title, "Read");
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        if only_saved {
            let p = s.catalog.photos().next().unwrap();
            let op = lightcraft_catalog::Op::SetSidecarReadProfile { id: p.id, profile: Some(format!("/.xmp/{}", p.develop.profile.id)) };
            s.apply_system(op).unwrap();
            std::fs::write(shoot.join("photo.xmp"), saved_titled("Read")).unwrap();
        }
        // (LightCraft's own packet there can be another library's)
        let theirs = if only_saved { saved_titled("Teton dawn") } else { packet("Teton dawn") };
        if linked {
            link_folder(&shoot, &there);
        } else {
            std::fs::create_dir_all(&there).unwrap();
            std::fs::write(there.join("photo.xmp"), &theirs).unwrap();
        }
        let replace = || {
            if replaced {
                std::fs::write(shoot.join("photo.xmp"), &theirs).unwrap();
            }
        };

        let (new, asked) = if locate {
            if !linked {
                std::fs::copy(&old, there.join("photo.jpg")).unwrap();
            }
            let located = crate::relocate::Relocation::new(&s, &text(&shoot), &text(&there), false).unwrap().look(&Default::default()).unwrap();
            replace();
            let asked = ENTRIES_COMPARED.get();
            located.commit(&mut s, false).unwrap();
            (there.join("photo.jpg"), asked)
        } else {
            std::fs::rename(&old, there.join("photo.jpeg")).unwrap();
            let changes = crate::sync::scan(&mut s, &text(&dir), false).unwrap();
            let choice = crate::sync::SyncChoice { import_new: false, ..Default::default() };
            let (work, mut commit) = crate::sync::SyncJob::start(&mut s, changes, choice).unwrap();
            let mut steps = Vec::new();
            work.run(&Default::default(), |step| {
                steps.push(step);
                true
            });
            replace();
            let asked = ENTRIES_COMPARED.get();
            for step in steps {
                commit.apply(&mut s, step);
            }
            assert_eq!(commit.finish(&mut s).relinked, 1, "{case}");
            (there.join("photo.jpeg"), asked)
        };
        assert_eq!(ENTRIES_COMPARED.get(), asked, "{case}: relinking asks the disk nothing about the old folder");
        assert_eq!(s.catalog.photos().next().unwrap().library_file(), Some(&*text(&new)), "{case}");
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(there.join("photo.xmp")).unwrap()).unwrap().metadata;
        let title = (!linked || replaced).then_some("Teton dawn");
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), title), "{case}");
    }
}

/// A copy leaves the sidecar that was read at the source: one already at the destination keeps what the library has no
/// value for. A move brings the sidecar along, so there a cleared title is cleared in the file, unless the save goes to
/// another sidecar that was at the destination.
#[test]
fn a_copied_photo_has_not_read_a_sidecar_at_the_destination() {
    for (mode, read, theirs) in [("copy", "photo.xmp", true), ("move", "photo.xmp", false), ("move", "photo.jpg.xmp", true)] {
        let dir = super::TestDir::new(&format!("unread-after-{mode}-{theirs}"));
        let (card, library) = (dir.join("card"), dir.join("library"));
        let packet = |title: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None);
        for d in [&card, &library] {
            std::fs::create_dir_all(d).unwrap();
        }
        let plain = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None);
        super::xmp::write_jpeg_xmp(&card.join("photo.jpg"), &plain);
        std::fs::write(card.join(read), packet("Read")).unwrap();
        if theirs {
            std::fs::write(library.join("photo.xmp"), packet("Teton dawn")).unwrap();
        }
        let mut s = Session::new().with_fs();
        let from = card.join("photo.jpg");
        let params = json!({"paths": [from.to_string_lossy()], "mode": mode, "destination": library.to_string_lossy(), "organize": "flat"});
        let ids = s.execute("library.import", &params).unwrap()["imported"].clone();
        let photo = s.catalog.photos().next().unwrap();
        assert_eq!(photo.library_file(), Some(&*library.join("photo.jpg").to_string_lossy()));
        assert_eq!(photo.meta.title, "Read");
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(library.join("photo.xmp")).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), theirs.then_some("Teton dawn")), "{mode} {read}");
    }
}

/// A JPEG moved with its raw has read its own sidecar, although the raw's `photo.xmp` is beside it at the destination: a
/// save never goes to that one. Moved without the raw it is alone there, and a `photo.xmp` found there has not been read,
/// also when it is beside a raw the library doesn't have.
#[test]
fn a_jpeg_moved_from_beside_its_raw_has_read_only_its_own_sidecar() {
    for (raw_moves, other_raw) in [(true, false), (false, false), (false, true)] {
        let dir = super::TestDir::new(&format!("unread-pair-{raw_moves}-{other_raw}"));
        let (card, library) = (dir.join("card"), dir.join("library"));
        let packet = |title: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None);
        for d in [&card, &library] {
            std::fs::create_dir_all(d).unwrap();
        }
        let (raw, jpeg) = (card.join("photo.dng"), card.join("photo.jpg"));
        std::fs::write(&raw, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
        std::fs::write(card.join("photo.xmp"), packet("Raw")).unwrap();
        super::xmp::write_jpeg_xmp(&jpeg, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
        std::fs::write(card.join("photo.jpg.xmp"), packet("Read")).unwrap();
        let mut s = Session::new().with_fs();
        let mut moved = vec![jpeg.to_string_lossy()];
        if raw_moves {
            moved.insert(0, raw.to_string_lossy());
        } else {
            std::fs::write(library.join("photo.xmp"), packet("Teton dawn")).unwrap();
            s.execute("library.import", &json!({"paths": [raw.to_string_lossy()], "mode": "add"})).unwrap();
        }
        if other_raw {
            std::fs::copy(&raw, library.join("photo.dng")).unwrap();
        }
        let params = json!({"paths": moved, "mode": "move", "destination": library.to_string_lossy(), "organize": "flat"});
        s.execute("library.import", &params).unwrap();
        let photo = s.catalog.photos().find(|p| p.library_file() == Some(&*library.join("photo.jpg").to_string_lossy())).unwrap();
        assert_eq!(photo.meta.title, "Read", "raw moves: {raw_moves}");
        let ids = json!([photo.id.0]);
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let (saved, title) = if raw_moves { ("photo.jpg.xmp", None) } else { ("photo.xmp", Some("Teton dawn")) };
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(library.join(saved)).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), title), "raw moves: {raw_moves}, another there: {other_raw}");
    }
}

/// The disk, except that another app adds the sidecar `stray` (its path and packet) as soon as a photo was moved, and that
/// the photo can't be moved back from `stuck`.
struct StrayDuringMove {
    stray: (PathBuf, String),
    stuck: PathBuf,
}

impl crate::rename::MoveFs for StrayDuringMove {
    fn exists(&self, p: &Path) -> bool {
        crate::rename::RealFs.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        crate::rename::RealFs.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        crate::rename::RealFs.same_file(a, b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if a == self.stuck {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "injected failure"));
        }
        crate::rename::RealFs.rename_no_replace(a, b)?;
        if b == self.stuck { std::fs::write(&self.stray.0, &self.stray.1) } else { Ok(()) }
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        crate::rename::RealFs.respell(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        crate::rename::RealFs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        crate::rename::RealFs.remove_file(p)
    }
    fn stem_sibling(&self, p: &Path) -> Option<String> {
        crate::rename::RealFs.stem_sibling(p)
    }
}

/// A rename to an occupied sidecar name is refused, but the photo's sidecar can still stay behind: another app's appears
/// at the new name during the rename and the photo can't go back, or a redo finds one that a file there shares.
#[test]
fn a_rename_that_leaves_its_sidecar_behind_preserves_the_destination_title() {
    for redo in [false, true] {
        let dir = super::TestDir::new(&format!("rename-occupied-sidecar-{redo}"));
        let original = dir.join("a.jpg");
        let source = dir.join("a.xmp");
        let destination = dir.join("b.xmp");
        let packet =
            |title: Option<&str>| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: title.map(Into::into), ..Default::default() }, None);
        super::xmp::write_jpeg_xmp(&original, &packet(None));
        std::fs::write(&source, packet(Some("Read"))).unwrap();
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap()["imported"].clone();
        assert_eq!(s.catalog.photos().next().unwrap().meta.title, "Read");
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        if redo {
            s.execute("photo.rename", &json!({"ids": ids, "template": "b"})).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
            std::fs::write(&destination, packet(Some("First light"))).unwrap();
            std::fs::write(dir.join("b.dng"), b"another app's photo").unwrap();
            s.execute("edit.redo", &json!({})).unwrap();
        } else {
            let fs = StrayDuringMove { stray: (destination.clone(), packet(Some("First light"))), stuck: dir.join("b.jpg") };
            let id = s.catalog.photos().next().unwrap().id;
            let plans = s.plan_rename_with(&fs, &[id], "b", 1);
            assert!(s.apply_rename_with(&fs, &plans).is_err());
        }
        assert!(dir.join("b.jpg").is_file());
        assert!(source.is_file(), "the photo moved, but its sidecar stayed");
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&destination).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), Some("First light")));
    }
}

/// A JPEG whose `a.xmp` was read is renamed to the name of a raw, which owns `b.xmp`: its sidecar goes along as `b.jpg.xmp`
/// and is still the one that was read, so a title cleared then is cleared in it. The same after an undo and a redo of the
/// rename, and after an undo alone, where it is `a.xmp` again.
#[test]
fn a_sidecar_that_a_rename_gives_the_full_name_is_still_the_one_that_was_read() {
    for (history, saved) in [(&[][..], "b.jpg.xmp"), (&["edit.undo", "edit.redo"][..], "b.jpg.xmp"), (&["edit.undo"][..], "a.xmp")] {
        let dir = super::TestDir::new(&format!("read-then-renamed-{}", history.len()));
        let packet = |title: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None);
        let (raw, jpeg) = (dir.join("b.dng"), dir.join("a.jpg"));
        std::fs::write(&raw, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
        super::xmp::write_jpeg_xmp(&jpeg, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
        std::fs::write(dir.join("a.xmp"), packet("Read")).unwrap();
        std::fs::write(dir.join("b.xmp"), packet("Raw")).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [raw.to_string_lossy(), jpeg.to_string_lossy()]})).unwrap();
        let photo = s.catalog.photos().find(|p| p.file_name == "a.jpg").unwrap().clone();
        assert_eq!(photo.meta.title, "Read");
        let ids = json!([photo.id.0]);
        s.execute("photo.rename", &json!({"ids": ids, "template": "b"})).unwrap();
        for command in history {
            s.execute(command, &json!({})).unwrap();
        }
        let title = |name: &str| lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap().metadata.title;
        assert_eq!(title(saved).as_deref(), Some("Read"), "{history:?}");
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        assert_eq!((title(saved), title("b.xmp").as_deref()), (None, Some("Raw")), "{history:?}");
        s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
        assert_eq!(s.catalog.photo(photo.id).unwrap().meta.title, "", "{history:?}");
    }
}

/// A raw has read both of its sidecars, in either order. Converted beside it, the DNG has one of them left, `photo.xmp`, which
/// still counts as read: a title cleared then is cleared in it and doesn't come back with a read (review of #6787).
#[test]
fn a_converted_raw_that_read_both_sidecars_has_read_the_one_it_keeps() {
    for order in [["stem", "full"], ["full", "stem"]] {
        let dir = super::TestDir::new(&format!("read-both-then-converted-{}", order[0]));
        let raw = dir.join("photo.nef");
        std::fs::write(&raw, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
        for name in ["photo.xmp", "photo.nef.xmp"] {
            std::fs::write(dir.join(name), titled("Read")).unwrap();
        }
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap()["imported"].clone();
        for naming in order {
            s.execute("library.xmpPreferences", &json!({"naming": naming})).unwrap();
            s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
        }
        let r = s.execute("photo.convertToDng", &json!({"ids": ids})).unwrap();
        assert!(r["converted"][0]["path"].as_str().is_some_and(|path| path.ends_with("photo.dng")), "{order:?}: {r}");
        s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "stem"})).unwrap();
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        let title = |name: &str| lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap().metadata.title;
        assert_eq!((title("photo.xmp"), title("photo.nef.xmp").as_deref()), (None, Some("Read")), "{order:?}");
        s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
        assert_eq!(s.catalog.photos().next().unwrap().meta.title, "", "{order:?}");
    }
}

/// `photo.jpg.xmp` beside `photo.JPG` arrives as `photo.JPG.xmp` when both are moved: the one that was read, by the name it
/// has there, so a title cleared later is cleared in it.
#[test]
fn a_move_that_respells_the_sidecar_has_still_read_it() {
    let dir = super::TestDir::new("read-then-respelled");
    let (card, library) = (dir.join("card"), dir.join("library"));
    let packet = |title: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None);
    for d in [&card, &library] {
        std::fs::create_dir_all(d).unwrap();
    }
    super::xmp::write_jpeg_xmp(&card.join("photo.JPG"), &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
    std::fs::write(card.join("photo.jpg.xmp"), packet("Read")).unwrap();
    let mut s = Session::new().with_fs();
    let from = card.join("photo.JPG");
    let params = json!({"paths": [from.to_string_lossy()], "mode": "move", "destination": library.to_string_lossy(), "organize": "flat"});
    let ids = s.execute("library.import", &params).unwrap()["imported"].clone();
    let photo = s.catalog.photos().next().unwrap().clone();
    assert_eq!(photo.meta.title, "Read");
    let (_, read) = crate::sidecar::sidecar_read(&photo).unwrap();
    let listed: Vec<_> = std::fs::read_dir(&library).unwrap().map(|e| e.unwrap().path()).collect();
    let there = read.unwrap().beside(photo.library_file().unwrap()).unwrap();
    assert!(listed.contains(&there), "recorded as it is spelled there: {there:?} of {listed:?}");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    assert_eq!(lightcraft_meta::parse_xmp(&std::fs::read_to_string(&there).unwrap()).unwrap().metadata.title, None);
}

#[test]
fn a_move_remembers_its_packet_beside_a_differently_cased_sidecar() {
    let dir = super::TestDir::new("move-two-stem-sidecars");
    let (card, library) = (dir.join("card"), dir.join("library"));
    for d in [&card, &library] {
        std::fs::create_dir_all(d).unwrap();
    }
    let packet =
        |title: Option<&str>| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: title.map(Into::into), ..Default::default() }, None);
    let from = card.join("photo.jpg");
    super::xmp::write_jpeg_xmp(&from, &packet(None));
    std::fs::write(card.join("photo.XMP"), packet(Some("Read"))).unwrap();
    if card.join("photo.xmp").exists() {
        lightcraft_testkit::skip!(System, "this folder can't hold photo.XMP and photo.xmp");
        return;
    }
    let other = library.join("photo.xmp");
    std::fs::write(&other, packet(Some("First light"))).unwrap();
    let mut s = Session::new().with_fs();
    let params = json!({"paths": [from.to_string_lossy()], "mode": "move", "destination": library.to_string_lossy(), "organize": "flat"});
    let ids = s.execute("library.import", &params).unwrap()["imported"].clone();
    assert_eq!(s.catalog.photos().next().unwrap().meta.title, "Read");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    let title = |path: &std::path::Path| lightcraft_meta::parse_xmp(&std::fs::read_to_string(path).unwrap()).unwrap().metadata.title;
    assert_eq!(title(&other).as_deref(), Some("First light"));
    std::fs::remove_file(&other).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    assert_eq!(title(&library.join("photo.XMP")), None);
}

/// LightCraft's own file commands can put a photo beside a sidecar that was never read, and the next save goes to that
/// one: what it says and the library has no value for stays.
#[test]
fn a_photo_moved_duplicated_or_converted_has_not_read_another_sidecar_there() {
    for (command, name, read, theirs) in [
        ("photo.moveToFolder", "photo.jpg", "photo.jpg.xmp", "out/photo.xmp"),
        ("photo.duplicate", "photo.jpg", "photo.xmp", "photo-copy.xmp"),
        ("photo.convertToDng", "photo.nef", "photo.nef.xmp", "photo.dng.xmp"),
        // (the DNG's name is taken, by a file that isn't the photo's)
        ("photo.convertToDng", "photo.nef", "photo.xmp", "photo-2.xmp"),
    ] {
        let dir = super::TestDir::new(&format!("unread-after-{command}-{theirs}").replace('/', "-"));
        let packet = |title: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None);
        std::fs::create_dir_all(dir.join("out")).unwrap();
        let file = dir.join(name);
        if name.ends_with(".nef") {
            std::fs::write(&file, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
        } else {
            super::xmp::write_jpeg_xmp(&file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
        }
        std::fs::write(dir.join(read), packet("Read")).unwrap();
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
        assert_eq!(s.catalog.photos().next().unwrap().meta.title, "Read", "{command}");
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        if theirs == "photo-2.xmp" {
            std::fs::write(dir.join("photo.dng"), b"another file").unwrap();
        }
        let theirs = dir.join(theirs);
        // (a move to a folder where the other one would hide the photo's own is refused: it comes there afterwards)
        let late = command == "photo.moveToFolder";
        if !late {
            std::fs::write(&theirs, packet("Teton dawn")).unwrap();
        }
        let done = s.execute(command, &json!({"ids": ids, "folder": dir.join("out").to_string_lossy()})).unwrap();
        if late {
            std::fs::write(&theirs, packet("Teton dawn")).unwrap();
        }
        let ids = if command == "photo.duplicate" { done["ids"].clone() } else { ids };
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&theirs).unwrap()).unwrap().metadata;
        assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), Some("Teton dawn")), "{command}");
    }
}

/// `photo.XMP` and `photo.xmp` are two sidecars where letter case counts, and one where it doesn't. `photo.XMP` is read
/// and its title cleared. A `photo.xmp` added beside it was never read, so a save there keeps its caption; with no other
/// one there, the save clears the title in the file that was read, whichever way its name is spelled. One folder listing
/// supplies the exact names for both target selection and provenance checks.
#[test]
fn a_sidecar_that_differs_in_letter_case_is_read_when_it_is_the_same_file() {
    let packet = |metadata| lightcraft_meta::write_xmp(&metadata, None);
    for added in [false, true] {
        let dir = super::TestDir::new(&format!("sidecar-case-{added}"));
        let file = dir.join("photo.jpg");
        super::xmp::write_jpeg_xmp(&file, &packet(Default::default()));
        std::fs::write(dir.join("photo.XMP"), packet(lightcraft_meta::Metadata { title: Some("Read".into()), ..Default::default() })).unwrap();
        if added && dir.join("photo.xmp").exists() {
            lightcraft_testkit::skip!(System, "this folder can't hold photo.XMP and photo.xmp");
            return;
        }
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
        assert_eq!(s.catalog.photos().next().unwrap().meta.title, "Read");
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        if added {
            let theirs = lightcraft_meta::Metadata { caption: Some("First light".into()), ..Default::default() };
            std::fs::write(dir.join("photo.xmp"), packet(theirs)).unwrap();
        }
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        let listings = crate::rename::LISTINGS.get();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
        assert_eq!(crate::rename::LISTINGS.get() - listings, 1, "the save shares one listing for both spellings");
        let saved = std::fs::read_to_string(dir.join(if added { "photo.xmp" } else { "photo.XMP" })).unwrap();
        let saved = lightcraft_meta::parse_xmp(&saved).unwrap().metadata;
        assert_eq!((saved.rating, saved.title, saved.caption.as_deref()), (Some(4), None, added.then_some("First light")));
    }
}

/// A photo whose name changed only in letter case, along with its sidecar's, still has the sidecar that was read where
/// letter case makes no difference: a title cleared since is cleared there.
#[test]
fn a_photo_relinked_to_its_name_in_other_letters_has_read_its_sidecar() {
    let dir = super::TestDir::new("relink-case");
    let (old, new) = (dir.join("img_1.jpg"), dir.join("IMG_1.jpg"));
    let packet =
        |title: Option<&str>| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: title.map(Into::into), ..Default::default() }, None);
    super::xmp::write_jpeg_xmp(&old, &packet(None));
    std::fs::write(old.with_extension("xmp"), packet(Some("Read"))).unwrap();
    if !new.exists() {
        lightcraft_testkit::skip!(System, "letter case makes a difference in this folder");
        return;
    }
    let mut s = Session::new().with_fs();
    let ids = s.execute("library.import", &json!({"paths": [old.to_string_lossy()]})).unwrap()["imported"].clone();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    for ext in ["jpg", "xmp"] {
        std::fs::rename(old.with_extension(ext), new.with_extension(ext)).unwrap();
    }
    s.execute("photo.relink", &json!({"id": ids[0], "path": new.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photos().next().unwrap().library_file(), Some(&*new.to_string_lossy()));
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(new.with_extension("xmp")).unwrap()).unwrap().metadata;
    assert_eq!((saved.rating, saved.title), (Some(4), None), "cleared by the user");
}

/// A photo with both sidecars: `photo.xmp` was read, and a save under the other naming goes to `photo.jpg.xmp`. Back
/// under the first naming, `photo.xmp` is still the one that was read: a title cleared since is cleared there. Read again,
/// it leaves `photo.jpg.xmp` the one that was saved: a title cleared since is cleared there too.
#[test]
fn a_save_to_the_other_sidecar_leaves_the_one_that_was_read_read() {
    let dir = super::TestDir::new("both-sidecars");
    let packet = |title: &str| lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some(title.into()), ..Default::default() }, None);
    let title = |name: &str| lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap().metadata.title;
    let file = dir.join("photo.jpg");
    super::xmp::write_jpeg_xmp(&file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
    std::fs::write(dir.join("photo.xmp"), packet("Read")).unwrap();
    let mut s = Session::new().with_fs();
    let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
    std::fs::write(dir.join("photo.jpg.xmp"), packet("Another app's")).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "full"})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    assert_eq!((title("photo.xmp").as_deref(), title("photo.jpg.xmp").as_deref()), (Some("Read"), Some("Read")), "saved to the other one");
    s.execute("library.xmpPreferences", &json!({"naming": "stem"})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    assert_eq!(title("photo.xmp"), None, "cleared in the one that was read");

    std::fs::write(dir.join("photo.xmp"), packet("Read again")).unwrap();
    let read = |s: &mut Session| {
        s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
        s.catalog.photos().next().unwrap().meta.title.clone()
    };
    assert_eq!(read(&mut s), "Read again");
    s.execute("library.xmpPreferences", &json!({"naming": "full"})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 5})).unwrap();
    assert_eq!(title("photo.jpg.xmp").as_deref(), Some("Read again"), "saved to the other one");
    s.execute("library.xmpPreferences", &json!({"naming": "stem"})).unwrap();
    assert_eq!(read(&mut s), "Read again");
    s.execute("library.xmpPreferences", &json!({"naming": "full"})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    assert_eq!((title("photo.xmp").as_deref(), title("photo.jpg.xmp")), (Some("Read again"), None), "cleared in the one that was saved");
    assert_eq!(read(&mut s), "", "the title stays cleared");
}

/// A photo whose two sidecars were both read, in either order: a title cleared since is cleared in each, and reading them
/// again doesn't bring it back. Also when the first was read again, was saved before the second was read, or both went along
/// with a rename (review of #6787).
#[test]
fn a_title_cleared_after_reading_both_sidecars_is_cleared_in_each() {
    for (first, second, then) in [
        ("stem", "full", ""),
        ("full", "stem", ""),
        ("stem", "full", "again"),
        ("stem", "full", "saved"),
        ("full", "stem", "saved"),
        ("stem", "full", "renamed"),
    ] {
        let case = format!("{first}, {second}, {then}");
        let dir = super::TestDir::new("both-sidecars-read");
        let packet = |rating| {
            let theirs = lightcraft_meta::Metadata { title: Some("Teton dawn".into()), rating: Some(rating), ..Default::default() };
            lightcraft_meta::write_xmp(&theirs, None)
        };
        let sidecar = |name: &str, naming: &str| dir.join(if naming == "stem" { format!("{name}.xmp") } else { format!("{name}.jpg.xmp") });
        let file = dir.join("photo.jpg");
        super::xmp::write_jpeg_xmp(&file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
        std::fs::write(sidecar("photo", first), packet(2)).unwrap();
        std::fs::write(sidecar("photo", second), packet(3)).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.xmpPreferences", &json!({"naming": first})).unwrap();
        let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
        let photo = |s: &Session| s.catalog.photos().next().map(|p| (p.rating, p.meta.title.clone())).unwrap();
        assert_eq!(photo(&s), (2, "Teton dawn".into()), "{case}");
        let read = |s: &mut Session| {
            s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
            photo(s)
        };
        if then == "saved" {
            s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
            s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
            s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
        }
        s.execute("library.xmpPreferences", &json!({"naming": second})).unwrap();
        assert_eq!(read(&mut s), (3, "Teton dawn".into()), "{case}");
        s.execute("library.xmpPreferences", &json!({"naming": first})).unwrap();
        if then == "again" {
            assert_eq!(read(&mut s), (2, "Teton dawn".into()), "{case}");
        }
        let name = if then == "renamed" { "trip" } else { "photo" };
        if then == "renamed" {
            s.execute("photo.rename", &json!({"ids": ids, "template": name})).unwrap();
        }

        let saved = |naming: &str| {
            let text = std::fs::read_to_string(sidecar(name, naming)).unwrap();
            assert!(!text.contains("lc:unread"), "{case}: {text}");
            let metadata = lightcraft_meta::parse_xmp(&text).unwrap().metadata;
            (metadata.rating, metadata.title)
        };
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
        assert_eq!(saved(first).1, None, "{case}");
        assert_eq!(read(&mut s).1, "", "{case}: the title stays cleared");
        s.execute("library.xmpPreferences", &json!({"naming": second})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids, "rating": 5})).unwrap();
        assert_eq!(saved(second), (Some(5), None), "{case}");
        assert_eq!(read(&mut s), (5, String::new()), "{case}: the title stays cleared");
    }
}

/// A save keeps the name `photo.XMP`. Where letter case tells files apart, a search sees that one too, so a title cleared
/// before the photo was found under another name is cleared there (review of #6787).
#[test]
fn a_photo_found_beside_an_upper_case_sidecar_that_it_saved_keeps_it() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};

    let dir = super::TestDir::new("find-upper-case-sidecar");
    #[cfg(windows)]
    let _ = std::process::Command::new("fsutil").args(["file", "setCaseSensitiveInfo"]).arg(dir.join(".")).arg("enable").output();
    let file = dir.join("photo.jpg");
    super::xmp::write_jpeg_xmp(&file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
    let (lower, upper) = (dir.join("photo.xmp"), dir.join("photo.XMP"));
    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"naming": "stem", "autoWrite": true})).unwrap();
    let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
    std::fs::write(&upper, lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None)).unwrap();
    if lower.is_file() {
        lightcraft_testkit::skip!(System, "this disk takes photo.xmp and photo.XMP for one file");
        return;
    }
    s.execute("photo.setMeta", &json!({"ids": ids, "title": "Mine"})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    std::fs::rename(&file, dir.join("photo.jpeg")).unwrap();
    let plan = plan_find_missing(&find_candidates(&s), &dir.to_string_lossy()).unwrap();
    let result = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(result["found"].as_array().unwrap().len(), 1, "{result}");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&upper).unwrap()).unwrap().metadata;
    assert_eq!((saved.rating, saved.title), (Some(4), None));
    assert!(!lower.exists(), "the save keeps the name");
}

/// `photo.XMP` and `photo.xmp` are two sidecars where letter case tells files apart: reading the second leaves the first one
/// that this library saved, so a title cleared since is cleared there (review of #6787).
#[test]
fn reading_a_sidecar_leaves_the_saved_one_that_differs_in_letter_case_ours() {
    let dir = super::TestDir::new("sidecars-by-letter-case");
    #[cfg(windows)]
    let _ = std::process::Command::new("fsutil").args(["file", "setCaseSensitiveInfo"]).arg(dir.join(".")).arg("enable").output();
    let file = dir.join("photo.jpg");
    super::xmp::write_jpeg_xmp(&file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
    let (lower, upper) = (dir.join("photo.xmp"), dir.join("photo.XMP"));
    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"naming": "stem", "autoWrite": true})).unwrap();
    let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
    std::fs::write(&upper, lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None)).unwrap();
    if lower.is_file() {
        lightcraft_testkit::skip!(System, "this disk takes photo.xmp and photo.XMP for one file");
        return;
    }
    s.execute("photo.setMeta", &json!({"ids": ids, "title": "Mine"})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    std::fs::write(&lower, titled("Theirs")).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
    assert_eq!(s.catalog.photos().next().unwrap().meta.title, "Theirs");
    std::fs::remove_file(&lower).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    let text = std::fs::read_to_string(&upper).unwrap();
    assert!(!text.contains("lc:unread"), "{text}");
    assert_eq!(lightcraft_meta::parse_xmp(&text).unwrap().metadata.title, None);
}

/// A JPEG beside its raw never saved `photo.xmp`, which is the raw's: once another app's `photo.jpg.xmp` was read over the
/// one that this library saved, its record doesn't say so either.
#[test]
fn reading_a_jpegs_own_sidecar_does_not_claim_the_one_of_its_raw() {
    let dir = super::TestDir::new("read-beside-raw");
    let (raw, jpeg) = (dir.join("photo.dng"), dir.join("photo.jpg"));
    std::fs::write(&raw, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
    super::xmp::write_jpeg_xmp(&jpeg, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy(), jpeg.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    let id = s.catalog.photos().find(|p| p.file_name == "photo.jpg").unwrap().id;
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    assert!(dir.join("photo.xmp").is_file() && dir.join("photo.jpg.xmp").is_file());
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    std::fs::write(dir.join("photo.jpg.xmp"), titled("Read")).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!(photo.meta.title, "Read");
    assert_eq!(crate::sidecar::sidecar_saved(photo), None, "{:?}", photo.sidecar_read_profile);
}

/// The same photo, but another library saved `photo.jpg.xmp`: the first save there keeps the title that this library never
/// read. From then on the sidecar is this library's too, so a title it gave is cleared there.
#[test]
fn another_librarys_sidecar_under_the_other_name_is_unread_until_it_is_saved() {
    let dir = super::TestDir::new("other-librarys-other-sidecar");
    let theirs = dir.join("theirs");
    std::fs::create_dir_all(&theirs).unwrap();
    let import = |file: &Path| {
        super::xmp::write_jpeg_xmp(file, &lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None));
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
        (s, ids)
    };
    let full = json!({"autoWrite": true, "naming": "full"});
    std::fs::write(dir.join("photo.xmp"), lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(2), ..Default::default() }, None))
        .unwrap();
    let (mut s, ids) = import(&dir.join("photo.jpg"));
    let (mut other, other_ids) = import(&theirs.join("photo.jpg"));
    other.execute("library.xmpPreferences", &full).unwrap();
    other.execute("photo.setMeta", &json!({"ids": other_ids, "title": "Teton dawn"})).unwrap();
    let saved = dir.join("photo.jpg.xmp");
    std::fs::copy(theirs.join("photo.jpg.xmp"), &saved).unwrap();
    let title = || lightcraft_meta::parse_xmp(&std::fs::read_to_string(&saved).unwrap()).unwrap().metadata.title;
    s.execute("library.xmpPreferences", &full).unwrap();
    for rating in [4, 5] {
        s.execute("photo.rate", &json!({"ids": ids, "rating": rating})).unwrap();
        assert_eq!(title().as_deref(), Some("Teton dawn"), "never read");
    }
    s.execute("photo.setMeta", &json!({"ids": ids, "title": "Mine"})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    assert_eq!(title(), None, "cleared in the one this library saved");
}

/// `photo.jpg.xmp` was read and `photo.xmp` saved, then `photo.dng` turns up, whose sidecar `photo.xmp` is from then on. It
/// stays there when the JPEG is renamed, so the `trip.xmp` of another library beside the new name was never saved here.
#[test]
fn a_saved_sidecar_that_stays_behind_is_not_the_one_at_the_new_name() {
    let dir = super::TestDir::new("saved-sidecar-stays");
    let file = dir.join("photo.jpg");
    let packet = |meta: lightcraft_meta::Metadata| lightcraft_meta::write_xmp(&meta, None);
    super::xmp::write_jpeg_xmp(&file, &packet(Default::default()));
    std::fs::write(dir.join("photo.jpg.xmp"), packet(lightcraft_meta::Metadata { rating: Some(2), ..Default::default() })).unwrap();
    let mut s = Session::new().with_fs();
    let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
    std::fs::write(dir.join("photo.xmp"), packet(Default::default())).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "stem"})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": "Teton dawn"})).unwrap();
    // (what this library saved, as another one's)
    let foreign = std::fs::read(dir.join("photo.xmp")).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": false, "naming": "full"})).unwrap();
    let raw = dir.join("photo.dng");
    std::fs::write(&raw, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    s.execute("photo.rename", &json!({"ids": ids, "template": "trip"})).unwrap();
    assert!(dir.join("photo.xmp").is_file() && dir.join("trip.jpg.xmp").is_file() && !dir.join("trip.xmp").exists());
    std::fs::remove_file(dir.join("trip.jpg.xmp")).unwrap();
    std::fs::write(dir.join("trip.xmp"), foreign).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "stem"})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids, "rating": 4})).unwrap();
    let saved = lightcraft_meta::parse_xmp(&std::fs::read_to_string(dir.join("trip.xmp")).unwrap()).unwrap().metadata;
    assert_eq!((saved.rating, saved.title.as_deref()), (Some(4), Some("Teton dawn")));
}

/// A sidecar read at import over LightCraft's own settings in the file counts as read: clearing the title it gave clears
/// it there.
#[test]
fn a_title_read_from_a_sidecar_over_embedded_settings_can_be_cleared() {
    let dir = super::TestDir::new("read-over-embedded-settings");
    let file = dir.join("photo.dng");
    let demo = Session::with_demo();
    let packet = demo.sidecar_packet_of(demo.catalog.photos().next().unwrap());
    std::fs::write(&file, super::xmp::synthetic_dng_with(Some(&packet), Default::default())).unwrap();
    let sidecar = file.with_extension("xmp");
    let theirs = lightcraft_meta::Metadata { title: Some("Teton dawn".into()), ..Default::default() };
    std::fs::write(&sidecar, lightcraft_meta::write_xmp(&theirs, None)).unwrap();
    let mut s = Session::new().with_fs();
    let ids = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()["imported"].clone();
    assert_eq!(s.catalog.photos().next().unwrap().meta.title, "Teton dawn");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": ids, "title": ""})).unwrap();
    assert_eq!(lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap().metadata.title, None);
}

/// Read Metadata from File counts as the read of a sidecar also when the photo's file itself was never read, and still
/// does once that is: what the user clears then is cleared in the file.
#[test]
fn a_field_cleared_after_reading_the_sidecar_of_a_never_read_photo_is_cleared_in_the_file() {
    for reloaded in [false, true] {
        let (dir, mut s, imported) = never_read_photo(if reloaded { "read-reloaded" } else { "read-only" }, None);
        let ids = json!({"ids": [imported.id.0]});
        let file = dir.join("originals/Photos/test.ARW");
        // (the command reads a file that can be read along with its sidecar)
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "half a copy").unwrap();
        let sidecar = file.with_extension("xmp");
        let theirs = lightcraft_meta::Metadata { title: Some("Teton dawn".into()), caption: Some("First light".into()), ..Default::default() };
        std::fs::write(&sidecar, lightcraft_meta::write_xmp(&theirs, None)).unwrap();
        s.execute("photo.readMetadataFromFile", &ids).unwrap();
        if reloaded {
            write_png_with_exposure(&file, 8, None);
            s.execute("photo.reload", &ids).unwrap();
        }
        assert_eq!(s.catalog.photo(imported.id).unwrap().content_hash.is_some(), reloaded);
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("photo.setMeta", &json!({"ids": [imported.id.0], "title": ""})).unwrap();
        let now = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap().metadata;
        assert_eq!((now.title.as_deref(), now.caption.as_deref()), (None, Some("First light")), "reloaded: {reloaded}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// An import that ran while the photo was located still folds its own steps into one: one Undo takes them all
/// back and leaves the photo located. A photo edited before it was located keeps that order.
#[test]
fn locating_a_never_read_photo_leaves_the_steps_around_it_one_step() {
    for rated in [false, true] {
        let (dir, mut s, imported) = never_read_photo(if rated { "relink-merge-rated" } else { "relink-merge" }, None);
        let found = dir.join("found/test.png");
        write_png_with_exposure(&found, 9, None);
        let (undo0, albums) = (s.undo.len(), s.catalog.albums().count());
        s.execute("album.create", &json!({"name": "Before"})).unwrap();
        if rated {
            s.execute("photo.rate", &json!({"ids": [imported.id.0], "rating": 4})).unwrap();
        }
        s.execute("photo.relink", &json!({"id": imported.id.0, "path": found.to_string_lossy()})).unwrap();
        let located = s.catalog.photo(imported.id).unwrap().clone();
        s.execute("album.create", &json!({"name": "After"})).unwrap();
        s.merge_undo(s.undo.len() - undo0, "Add 1 Photo");
        assert_eq!(s.undo.len(), undo0 + 2, "rated: {rated}");
        // the folded step is on top, unless it holds the rating the relink came after
        let (first, second) = if rated { ("Relink Photo", "Add 1 Photo") } else { ("Add 1 Photo", "Relink Photo") };
        assert_eq!(s.undo.last().unwrap().label, first);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.albums().count(), if rated { albums + 2 } else { albums }, "rated: {rated}");
        assert_eq!(s.undo.last().unwrap().label, second);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.albums().count(), albums);
        assert_eq!(s.catalog.photo(imported.id).unwrap(), &imported);
        s.execute("edit.redo", &json!({})).unwrap();
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(s.catalog.albums().count(), albums + 2);
        assert_eq!(s.catalog.photo(imported.id).unwrap(), &located);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A scan dated by its year alone: the catalog takes no such capture time, so the photo is located without one
/// instead of the relink being refused.
#[test]
fn locating_a_never_read_photo_dated_by_a_year_alone_still_relinks() {
    const XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/" photoshop:DateCreated="1983"/></rdf:RDF></x:xmpmeta>"#;
    let (dir, mut s, before) = never_read_photo("relink-never-read-year", None);
    let found = dir.join("found/test.png");
    write_png_with_exposure(&found, 6, Some(XMP));
    s.execute("photo.relink", &json!({"id": before.id.0, "path": found.to_string_lossy()})).unwrap();
    let after = s.catalog.photo(before.id).unwrap();
    assert_ne!(after.source, before.source);
    assert_eq!(after.captured, None);
    assert!(after.meta.aperture.is_some(), "the rest of the file's details are filled");
    let _ = std::fs::remove_dir_all(dir);
}

/// Locating the moved file of a photo that was read at import fills nothing in: a field cleared by hand stays empty.
#[test]
fn locating_a_read_photo_keeps_a_cleared_field() {
    let dir = super::TestDir::new("relink-read");
    let (old, new) = (dir.join("old/a.png"), dir.join("moved/a.png"));
    write_png_with_exposure(&old, 4, None);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [old.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    assert!(s.catalog.photo(id).unwrap().content_hash.is_some(), "the record was read");
    assert!(s.catalog.photo(id).unwrap().meta.gps.is_some());
    s.execute("photo.removeGps", &json!({"ids": [id.0]})).unwrap();
    let before = s.catalog.photo(id).unwrap().meta.clone();
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::rename(&old, &new).unwrap();
    s.execute("photo.relink", &json!({"id": id.0, "path": new.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta, before);
}

#[test]
fn missing_files_are_found_and_relinked() {
    let dir = std::env::temp_dir().join(format!("lc-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("old")).unwrap();
    std::fs::create_dir_all(dir.join("moved/deeper")).unwrap();
    let png = |p: &std::path::Path, seed: u8| {
        let img = lightcraft_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
        let b = crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() })
            .unwrap();
        std::fs::write(p, b).unwrap();
    };
    png(&dir.join("old/a.png"), 1);
    png(&dir.join("old/b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &serde_json::json!({"paths": [dir.join("old").to_string_lossy()]})).unwrap();
    assert_eq!(s.execute("library.missing", &serde_json::json!({})).unwrap().as_array().map(Vec::len), Some(0));
    // the files move away
    std::fs::rename(dir.join("old/a.png"), dir.join("moved/a.png")).unwrap();
    std::fs::rename(dir.join("old/b.png"), dir.join("moved/deeper/b.png")).unwrap();
    let m = s.execute("library.missing", &serde_json::json!({})).unwrap();
    assert_eq!(m.as_array().map(Vec::len), Some(2));
    s.execute("library.source", &serde_json::json!({"kind": "missing"})).unwrap();
    assert_eq!(s.visible_cloned().len(), 2, "the Missing Photos source lists them");
    s.execute("library.source", &serde_json::json!({"kind": "all"})).unwrap();
    // one by hand
    let id = m[0]["id"].as_u64().unwrap();
    let name = std::path::Path::new(m[0]["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().to_string();
    let new = if name == "a.png" { dir.join("moved/a.png") } else { dir.join("moved/deeper/b.png") };
    s.execute("photo.relink", &serde_json::json!({"id": id, "path": new.to_string_lossy()})).unwrap();
    assert_eq!(s.execute("library.missing", &serde_json::json!({})).unwrap().as_array().map(Vec::len), Some(1));
    assert!(s.execute("photo.relink", &serde_json::json!({"id": id, "path": dir.join("nope.png").to_string_lossy()})).is_err());
    // the rest by searching a folder
    let r = s.execute("library.findMissing", &serde_json::json!({"folder": dir.join("moved").to_string_lossy()})).unwrap();
    assert_eq!((r["found"].as_array().map(Vec::len), r["missing"].as_u64()), (Some(1), Some(0)), "{r}");
    // undo points the photo back at the old path but doesn't move any file
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(s.execute("library.missing", &serde_json::json!({})).unwrap().as_array().map(Vec::len), Some(1));
    assert!(dir.join("moved/a.png").exists() && dir.join("moved/deeper/b.png").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recently_added_covers_recent_imports_newest_first() {
    let dir = std::env::temp_dir().join(format!("lc-recent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = |name: &str, seed: u8| {
        let img = lightcraft_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
        let b = crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() })
            .unwrap();
        std::fs::write(dir.join(name), b).unwrap();
        dir.join(name).to_string_lossy().to_string()
    };
    let mut s = Session::new().with_fs();
    // three imports: 60 days ago, 10 days ago, today
    for (when, name, seed) in [("2026-08-01T09:00:00", "old.png", 1), ("2026-09-20T09:00:00", "mid.png", 2), ("2026-09-30T09:00:00", "new.png", 3)] {
        let path = png(name, seed);
        let w = when.to_string();
        s.clock = Box::new(move || w.clone());
        s.execute("library.import", &serde_json::json!({"paths": [path]})).unwrap();
    }
    s.execute("library.source", &serde_json::json!({"kind": "recentlyAdded"})).unwrap();
    let names: Vec<String> = s.visible_cloned().iter().map(|id| s.catalog.photo(*id).unwrap().file_name.clone()).collect();
    assert_eq!(names, ["new.png", "mid.png"], "the last 30 days, newest import first");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recently_added_keeps_an_import_batch_in_file_order() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    // one import batch: one `imported` string, ids running opposite to the names
    let mut by_name = Vec::new();
    for (n, name) in ["IMG_0001.png", "IMG_0002.png", "IMG_0003.png", "IMG_0004.png"].iter().enumerate() {
        let id = PhotoId(5000 - n as u64);
        let p = Photo::new(id, Source::File { path: name.to_string() }, name, "PNG", 16, 12, "2026-09-30T09:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        by_name.push(name.to_string());
    }
    s.clock = Box::new(|| "2026-10-01T09:00:00".to_string());
    for ascending in [true, false] {
        s.execute("library.sort", &serde_json::json!({"key": "captureDate", "ascending": ascending})).unwrap();
        s.execute("library.source", &serde_json::json!({"kind": "recentlyAdded"})).unwrap();
        let names: Vec<String> = s.visible_cloned().iter().map(|id| s.catalog.photo(*id).unwrap().file_name.clone()).collect();
        assert_eq!(names, by_name, "ascending: {ascending}");
    }
}

/// Copy imports: a destination folder, flat / by-month folders, renamed copies (numbered in
/// import order), and a metadata preset on every photo.
#[test]
fn copy_with_destination_organize_rename_and_metadata_preset() {
    let src = temp_dir("orgsrc");
    let dest = temp_dir("orgdest");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("metadata.savePreset", &json!({"name": "Studio", "fields": {"copyright": "© Studio", "creator": "Sam"}})).unwrap();
    assert!(s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "metadataPreset": "Nope"})).is_err());
    assert!(s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy", "organize": "weekly"})).is_err());
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat",
                    "rename": "Shoot-{seq:3}", "renameStart": 7, "metadataPreset": "Studio"}),
        )
        .unwrap();
    assert_eq!(ids(&r, "imported"), 2, "{r}");
    let mut names: Vec<String> = s.catalog.photos().map(|p| p.file_name.clone()).collect();
    names.sort();
    assert_eq!(names, ["Shoot-007.png", "Shoot-008.png"], "catalogued under the new names");
    assert!(dest.join("Shoot-007.png").exists() && dest.join("Shoot-008.png").exists(), "flat: straight into the destination");
    assert!(s.catalog.photos().all(|p| p.meta.copyright == "© Studio" && p.meta.creator == "Sam"));
    // by month, no library needed when a destination is given
    let dest2 = temp_dir("orgdest2");
    write_png(&src.join("c.png"), 3);
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [src.join("c.png").to_string_lossy()], "mode": "copy", "destination": dest2.to_string_lossy(), "organize": "month"}),
        )
        .unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    let p = s.catalog.photos().find(|p| p.file_name == "c.png").unwrap();
    let lightcraft_catalog::Source::File { path } = &p.source else { panic!() };
    let rel = Path::new(path).strip_prefix(&dest2).unwrap();
    assert_eq!(rel.components().count(), 3, "YYYY/YYYY-MM/c.png: {rel:?}");
    assert_eq!(rel.parent().unwrap().file_name().unwrap().len(), 7);
    for d in [&src, &dest, &dest2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn import_rename_sequence_uses_the_last_value_once() {
    let base = temp_dir("rename-sequence-last");
    let (src, dest, lib) = (base.join("source"), base.join("destination"), base.join("library"));
    write_png(&src.join("one.png"), 1);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();

    let last = usize::MAX;
    let r = s
        .execute(
            "library.import",
            &json!({
                "paths": [src.join("one.png").to_string_lossy()],
                "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat",
                "rename": "Shot-{seq}", "renameStart": last as u64
            }),
        )
        .unwrap();

    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(0), "{r}");
    assert!(dest.join(format!("Shot-{last}.png")).is_file());
    assert_eq!(s.catalog.len(), 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0, "the import remains one undo step");
    assert!(dest.join(format!("Shot-{last}.png")).is_file(), "undo leaves a successful copy on disk");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn import_rename_sequence_reports_exhaustion_and_keeps_prior_successes() {
    let base = temp_dir("rename-sequence-exhausted");
    let (src, dest, lib) = (base.join("source"), base.join("destination"), base.join("library"));
    let paths: Vec<_> = (1..=3)
        .map(|i| {
            let path = src.join(format!("{i:02}.png"));
            write_png(&path, i as u8);
            path
        })
        .collect();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();

    let start = usize::MAX - 1;
    let r = s
        .execute(
            "library.import",
            &json!({
                "paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
                "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat",
                "rename": "Shot-{seq}", "renameStart": start as u64
            }),
        )
        .unwrap();

    assert_eq!(ids(&r, "imported"), 2, "the final two representable values are used: {r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
    let failure = r["failed"][0][1].as_str().unwrap_or_default();
    assert!(failure.contains("sequence") && failure.contains("renameStart"), "actionable failure: {failure}");
    assert_eq!(s.catalog.len(), 2);
    assert!(dest.join(format!("Shot-{start}.png")).is_file());
    assert!(dest.join(format!("Shot-{}.png", usize::MAX)).is_file());
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 2, "the exhausted file gets no destination entry");
    assert!(!paths[2].file_name().is_some_and(|name| dest.join(name).exists()), "the exhausted source gets no copy");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn import_rename_sequence_keeps_flushed_copy_and_move_results() {
    for mode in ["copy", "move"] {
        let base = temp_dir(&format!("rename-sequence-flush-{mode}"));
        let (src, dest, lib) = (base.join("source"), base.join("destination"), base.join("library"));
        let paths: Vec<_> = (1..=4)
            .map(|i| {
                let path = src.join(format!("{i:02}.png"));
                write_png(&path, i as u8);
                path
            })
            .collect();
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();

        let start = usize::MAX - 2;
        let r = s
            .execute(
                "library.import",
                &json!({
                    "paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
                    "mode": mode, "destination": dest.to_string_lossy(), "organize": "flat",
                    "rename": "Holiday", "renameStart": start as u64
                }),
            )
            .unwrap();

        assert_eq!(ids(&r, "imported"), 3, "{mode}: earlier transfers survive sequence exhaustion: {r}");
        assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{mode}: {r}");
        assert_eq!(s.catalog.len(), 3, "{mode}: all successful transfers are catalogued");
        let mut output_names: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        output_names.sort();
        assert_eq!(output_names, ["Holiday-1.png", "Holiday-2.png", "Holiday.png"], "{mode}");
        match mode {
            "copy" => assert!(paths.iter().all(|path| path.is_file()), "copy leaves every source in place"),
            "move" => {
                assert!(paths.iter().take(3).all(|path| !path.exists()), "successful moves remove sources after cataloguing");
                assert!(paths[3].is_file(), "the failed source remains in place");
                assert_eq!(r["moved"].as_array().map(Vec::len), Some(3), "{r}");
            }
            other => panic!("no such mode: {other}"),
        }
        let _ = std::fs::remove_dir_all(base);
    }
}

#[test]
fn import_rename_sequence_exhaustion_persists_across_batches() {
    let base = temp_dir("rename-sequence-batches");
    let (src, dest, lib) = (base.join("source"), base.join("destination"), base.join("library"));
    let first = src.join("one.png");
    let second = src.join("two.png");
    write_png(&first, 1);
    write_png(&second, 2);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let opts = crate::import::ImportOptions {
        mode: crate::import::ImportMode::Copy,
        destination: Some(dest.to_string_lossy().into_owned()),
        organize: crate::import::Organize::Flat,
        rename: Some("Shot-{seq}".into()),
        rename_start: usize::MAX,
        ..Default::default()
    };
    let mut job = crate::import::ImportJob::new(&mut s, opts).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);

    let prepared = job.prepare(std::slice::from_ref(&first.to_string_lossy().to_string()), &cancel);
    let first_result = crate::import::commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    assert_eq!(ids(&serde_json::to_value(first_result).unwrap(), "imported"), 1);
    let prepared = job.prepare(std::slice::from_ref(&second.to_string_lossy().to_string()), &cancel);
    let second_result = crate::import::commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let second_result = serde_json::to_value(second_result).unwrap();

    assert_eq!(ids(&second_result, "imported"), 0, "the exhausted job does not restart its sequence");
    assert_eq!(second_result["failed"].as_array().map(Vec::len), Some(1), "{second_result}");
    assert_eq!(s.catalog.len(), 1);
    assert!(dest.join(format!("Shot-{}.png", usize::MAX)).is_file());
    assert!(!dest.join("Shot-1.png").exists(), "no wraparound or reuse");
    assert_eq!(
        (job.done.load(std::sync::atomic::Ordering::Relaxed), job.total.load(std::sync::atomic::Ordering::Relaxed)),
        (2, 2),
        "both the copied and exhausted files advance import progress"
    );
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn import_rename_sequence_controls_ignore_the_counter_when_not_renaming() {
    let base = temp_dir("rename-sequence-controls");
    let (src, dest, lib) = (base.join("source"), base.join("destination"), base.join("library"));
    let added = src.join("add.png");
    let copied = src.join("copy.png");
    write_png(&added, 1);
    write_png(&copied, 2);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();

    let added_report = s
        .execute(
            "library.import",
            &json!({
                "paths": [added.to_string_lossy()], "mode": "add", "rename": "Ignored-{seq}", "renameStart": usize::MAX as u64
            }),
        )
        .unwrap();
    let copied_report = s
        .execute(
            "library.import",
            &json!({
                "paths": [copied.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat",
                "renameStart": usize::MAX as u64
            }),
        )
        .unwrap();

    assert_eq!(ids(&added_report, "imported"), 1, "Add does not use rename numbering: {added_report}");
    assert_eq!(ids(&copied_report, "imported"), 1, "an empty rename template does not use the counter: {copied_report}");
    assert!(dest.join("copy.png").is_file());
    assert_eq!(s.catalog.len(), 2);
    let _ = std::fs::remove_dir_all(base);
}

#[cfg(target_pointer_width = "32")]
#[test]
fn import_rename_sequence_rejects_a_start_outside_usize() {
    let s = Session::new();
    let too_large = u64::from(u32::MAX) + 1;
    let parsed = crate::cmd::library::import_params(&s, &json!({"paths": ["unused.png"], "renameStart": too_large}));
    assert!(parsed.is_err(), "32-bit import parameters must not truncate renameStart");
}

/// Copy with a custom folder template: `{date:%Y}/{date:%Y%m%d}` files a photo under
/// `2026/20260114/` (an undated file by the import time); templates that would leave the
/// destination are refused.
#[test]
fn copy_with_a_folder_template() {
    let src = temp_dir("tplsrc");
    let dest = temp_dir("tpldest");
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    s.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    for bad in ["../{date}", "/tmp/{date}", "{date:%Y}/../x", "C:/x"] {
        let r = s.execute(
            "library.import",
            &json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": bad}),
        );
        assert!(r.is_err(), "{bad} should be refused");
    }
    assert_eq!(s.catalog.len(), 0);
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "{date:%Y}/{date:%Y%m%d}"}),
        )
        .unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert!(dest.join("2026").join("20260114").join("a.png").is_file());
    for d in [&src, &dest] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn import_detects_an_event_after_an_unclosed_tag_in_the_parent_folder() {
    let root = temp_dir("event-folder-levels");
    let src = root.join("Card/a.png");
    let dest = root.join("Archive");
    write_png(&src, 7);
    for template in ["{unfinished/{event}", "{unfinished\\{EVENT}"] {
        let mut s = Session::new().with_fs();
        let args = json!({"paths":[src], "mode":"copy", "destination":dest, "organize":template});
        let err = s.execute("library.import", &args).unwrap_err();
        assert!(err.to_string().contains("event"), "{err}");
        assert!(!dest.exists(), "must not create a literal event folder");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_old_import_template_can_keep_the_event_tag_as_text() {
    let root = temp_dir("literal-event");
    let file = root.join("Card/a.png");
    let dest = root.join("Archive");
    write_png(&file, 1);
    let report = Session::new()
        .with_fs()
        .execute(
            "library.import",
            &json!({
                "paths":[file], "mode":"copy", "destination":dest,
                "organize":"{event}", "rename":"{event}-{name}", "event":"{event}"
            }),
        )
        .unwrap();
    assert!(dest.join("{event}/{event}-a.png").is_file(), "{report}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn import_event_is_not_required_when_the_library_adds_in_place() {
    use lightcraft_catalog::MemStore;
    let root = temp_dir("import-event-add");
    let mut s = Session::new().with_fs();
    let stores = crate::library::LibraryStores {
        dir: root.join("Library"),
        catalog: Box::new(MemStore::new()),
        files: Box::new(MemStore::new()),
        on_disk: false,
    };
    s.open_library_in(stores, false).unwrap();
    for (mode, seed) in [("copy", 1), ("move", 2)] {
        let src = root.join(format!("{mode}.png"));
        write_png(&src, seed);
        let args = json!({"paths":[src], "mode":mode, "organize":"{event}", "rename":"{event}-{name}"});
        let report = s.execute("library.import", &args).unwrap();
        assert_eq!(ids(&report, "imported"), 1, "{report}");
        assert!(src.is_file());
        assert!(s.catalog.photos().any(|photo| matches!(&photo.source,lightcraft_catalog::Source::File {path} if Path::new(path)==src)));
    }
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn import_templates_read_each_cameras_serial_and_preserve_the_original_digits() {
    let root = temp_dir("camera-tags");
    let src = root.join("Card");
    let dest = root.join("Photos");
    for (i, body) in ["A", "B"].into_iter().enumerate() {
        let meta = lightcraft_meta::Metadata {
            make: Some("Studio".into()),
            serial_number: Some(format!("007{body}")),
            lens_make: Some("Optics".into()),
            lens_serial_number: Some("Other".into()),
            capture_time: lightcraft_meta::DateTime::parse_iso("2025-08-09T12:34:56"),
            ..Default::default()
        };
        let xmp = lightcraft_meta::write_xmp(&meta, None);
        write_png_with_metadata(&src.join(body).join("IMG_0031.png"), i as u8, None, Some(&xmp));
    }
    let mut s = Session::new().with_fs();
    let report = s
        .execute(
            "library.import",
            &json!({
                "paths": [src], "mode": "copy", "destination": dest,
                "organize": "{camera_make}/{lens_make}/{event}", "event": "Concert",
                "rename": "{camera_serial_number}_{date:%Y%m%d%H%M%S}_{num}"
            }),
        )
        .unwrap();
    assert_eq!(ids(&report, "imported"), 2, "{report}");
    for serial in ["007A", "007B"] {
        let name = format!("{serial}_20250809123456_0031.png");
        assert!(dest.join("Studio/Optics/Concert").join(name).is_file(), "{report}");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn import_expands_camera_tags_with_and_without_an_event() {
    let root = temp_dir("event-camera-templates");
    let src = root.join("Card/frame.png");
    let meta = lightcraft_meta::Metadata {
        make: Some("Studio".into()),
        serial_number: Some("007A".into()),
        lens_make: Some("Optics".into()),
        ..Default::default()
    };
    let xmp = lightcraft_meta::write_xmp(&meta, None);
    write_png_with_metadata(&src, 1, None, Some(&xmp));
    for (organize, event, folder) in [("{event}/{camera_make}", "Concert", "Concert/Studio"), ("{camera_make}/{lens_make}", "", "Studio/Optics")] {
        let dest = root.join("Photos");
        let report = Session::new()
            .with_fs()
            .execute(
                "library.import",
                &json!({
                    "paths":[src], "mode":"copy", "destination": dest, "organize":organize, "event":event,
                    "rename":"{camera_serial_number}-{seq}", "renameStart":1234
                }),
            )
            .unwrap();
        assert!(dest.join(folder).join("007A-1234.png").is_file(), "{report}");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn import_camera_tags_are_literal_and_missing_metadata_uses_the_normal_fallbacks() {
    use crate::import::{Organize, file_name};
    let mut q = crate::rename::sample_photo();
    q.meta.serial_number = "A/{seq}".into();
    let org = Organize::Template("{camera_serial_number}".into());
    assert_eq!(org.folders(&q), ["A-{seq}"]);
    assert_eq!(file_name("{CAMERA_SERIAL_NUMBER}-{name}", &q, 7, ""), "A-{seq}-IMG_0042.CR3");
    q.meta.serial_number.clear();
    assert_eq!(org.folders(&q), ["unknown"]);
    assert_eq!(file_name("{camera_serial_number}", &q, 7, ""), q.file_name);
}

#[test]
fn import_event_is_literal_in_folder_and_file_names_and_lasts_one_import() {
    let root = temp_dir("import-event");
    let src = root.join("Card");
    let dest = root.join("Archive");
    let backup = root.join("Backup");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.clock = Box::new(|| CLOCK.to_string());
    let mut args = json!({
        "paths": [src.join("a.png")], "mode": "copy", "destination": dest, "backup": backup,
        "organize": "{date:%Y}/[Music] {event} ({date:%m}_'{date:%y})", "rename": "{EVENT}-{seq:2}-{name}",
        "event": "Spring show"
    });
    let report = s.execute("library.import", &args).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    for folder in [&dest, &backup] {
        assert!(folder.join("2026/[Music] Spring show (01_'26)/Spring show-01-a.png").is_file(), "{report}");
    }

    args["paths"] = json!([src.join("b.png")]);
    args["organize"] = json!("{event}");
    args.as_object_mut().unwrap().remove("event");
    assert!(s.execute("library.import", &args).is_err(), "a fresh import needs its own event");
    assert_eq!(s.catalog.len(), 1);
    args["event"] = json!("Set/..\\{name}");
    let report = s.execute("library.import", &args).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    let photo = s.catalog.photos().find(|p| p.file_name.ends_with("-b.png")).unwrap();
    let lightcraft_catalog::Source::File { path } = &photo.source else { panic!("expected a copied file") };
    let file = Path::new(path);
    assert_eq!(file.parent().and_then(Path::parent), Some(dest.as_path()), "the event cannot add path levels");
    assert!(file.is_file() && photo.file_name.contains("{name}"), "braces in the event are literal");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_failed_auto_import_save_keeps_the_previous_layout_for_the_next_arrival() {
    let root = temp_dir("auto-layout-save");
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    write_png(&watch.join("arrival.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let saved = s.execute("library.autoImport", &json!({"folder":watch, "copy":true, "organize":"yearMonth", "missingDate":"unknown"})).unwrap();
    let blocked = lib.join("prefs.json.tmp");
    std::fs::create_dir(&blocked).unwrap();
    let update = json!({"organize":"flat","missingDate":"zero","album":"Trips"});
    assert!(s.execute("library.autoImport", &update).is_err());
    std::fs::remove_dir(&blocked).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let report = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    assert!(lib.join("Originals/Unknown Date/arrival.png").is_file());
    assert_eq!(s.execute("library.autoImport", &json!({})).unwrap(), saved);
    assert_eq!(s.execute("library.autoImport", &update).unwrap()["organize"], "flat");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_reserves_a_copy_until_the_worker_finishes() {
    let root = temp_dir("auto-reserve");
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    write_png(&watch.join("arrival.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.autoImport", &json!({"folder":watch,"copy":true,"organize":"flat"})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let work = s.execute("library.autoImportScan", &json!({"start":false})).unwrap();
    assert!(work["import"].is_object());
    let overlap = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&overlap, "imported"), 0, "{overlap}");
    assert!(!lib.join("Originals/arrival.png").exists());
    // Cancelling before the first prepared batch releases the reservation.
    s.finish_auto_import(work["import"]["watchBatch"].as_u64());
    let retry = s.execute("library.autoImportScan", &json!({"start":false})).unwrap();
    assert!(s.execute("library.import", &work["import"]).is_err(), "a late handoff must not consume the new batch");
    let result = s.execute("library.import", &retry["import"]).unwrap();
    assert_eq!(ids(&result, "imported"), 1, "{result}");
    assert!(lib.join("Originals/arrival.png").is_file());
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_releases_a_deferred_copy_when_the_album_disappears() {
    let root = temp_dir("auto-expired-album");
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    write_png(&watch.join("arrival.png"), 5);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let album = s.execute("album.create", &json!({"name":"Incoming"})).unwrap()["id"].clone();
    s.execute("library.autoImport", &json!({"folder":watch,"copy":true,"album":"Incoming"})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let work = s.execute("library.autoImportScan", &json!({"start":false})).unwrap();
    assert_eq!(work["import"]["album"], album);
    s.execute("album.delete", &json!({"ids":[album]})).unwrap();
    assert!(s.execute("library.import", &work["import"]).is_err());
    let retry = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&retry, "imported"), 1, "{retry}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_failed_manual_copy_does_not_finish_a_watched_arrival() {
    let root = temp_dir("auto-manual-skip");
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    let file = watch.join("arrival.png");
    write_png(&file, 4);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.autoImport", &json!({"folder":watch,"copy":true,"organize":"flat"})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, vec![0; bytes.len()]).unwrap();
    let failed = s.execute("library.import", &json!({"paths":[file],"mode":"copy","onDeleted":"skip"})).unwrap();
    assert_eq!(ids(&failed, "failed"), 1, "{failed}");
    std::fs::write(&file, bytes).unwrap();
    let retry = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&retry, "imported"), 1, "{retry}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

fn rejected_watched_copy(root: &Path) -> (Session, PhotoId) {
    use lightcraft_catalog::{Op, Photo, Source};
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    write_png(&watch.join("arrival.png"), 4);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.autoImport", &json!({"folder":watch,"copy":true,"organize":"flat"})).unwrap();
    // Occupy the last allocatable ID so AddPhoto rejects the prepared batch.
    let id = PhotoId(u64::MAX);
    let blocker = Photo::new(id, Source::File { path: "occupied.png".into() }, "occupied.png", "PNG", 1, 1, CLOCK);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(blocker) }).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    assert!(s.execute("library.autoImportScan", &json!({})).is_err());
    assert!(lib.join("Originals/arrival.png").is_file());
    (s, id)
}

#[test]
fn auto_import_seen_files_and_reservations_are_local_to_each_library() {
    let root = temp_dir("auto-copy-library");
    let watch = root.join("Watch");
    let mut s = Session::new().with_fs();
    let configure = |s: &mut Session, name: &str| {
        s.open_library(root.join(name), false).unwrap();
        s.execute("library.autoImport", &json!({"folder":watch,"copy":true,"organize":"flat"})).unwrap();
    };
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({})).unwrap();
    write_png(&watch.join("finished.png"), 1);
    configure(&mut s, "First");
    scan(&mut s);
    assert_eq!(ids(&scan(&mut s), "imported"), 1);
    write_png(&watch.join("pending.png"), 2);
    scan(&mut s);
    let held = s.execute("library.autoImportScan", &json!({"start":false})).unwrap();
    let old_batch = held["import"]["watchBatch"].as_u64().unwrap();
    s.close_library().unwrap();
    configure(&mut s, "Second");
    assert_eq!(ids(&scan(&mut s), "imported"), 0);
    let next = s.execute("library.autoImportScan", &json!({"start":false})).unwrap();
    assert_eq!(ids(&next["import"], "paths"), 2);
    assert_ne!(next["import"]["watchBatch"], old_batch);
    s.finish_auto_import(Some(old_batch));
    let report = s.execute("library.import", &next["import"]).unwrap();
    assert_eq!(ids(&report, "imported"), 2, "{report}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_retries_keep_a_rejected_copy_when_the_watched_file_is_replaced() {
    let root = temp_dir("auto-new-arrival");
    let (mut s, id) = rejected_watched_copy(&root);
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    let source = root.join("Watch/arrival.png");
    let out = root.join("Library/Originals");
    let copy = out.join("arrival.png");
    let earlier = std::fs::read(&copy).unwrap();
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({})).unwrap();
    for seed in [7, 9] {
        write_png(&source, seed);
        scan(&mut s);
        let report = scan(&mut s);
        assert_eq!(ids(&report, "failed"), 1, "{report}");
        assert!(report["failed"].to_string().contains("arrival.png"));
        assert!(s.catalog.photo(id).is_none());
        assert_eq!(out.read_dir().unwrap().count(), 1);
        assert_eq!(std::fs::read(&copy).unwrap(), earlier);
    }
    // The operator can recover the earlier photo separately.
    std::fs::rename(&copy, root.join("recovered.png")).unwrap();
    assert_eq!(ids(&scan(&mut s), "imported"), 1);
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&source).unwrap());
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_retries_the_original_placement_across_a_layout_change() {
    use lightcraft_catalog::{Op, Source};
    let root = temp_dir("auto-layout-retry");
    let (mut s, id) = rejected_watched_copy(&root);
    s.catalog.apply(Op::RemovePhoto { id }).unwrap();
    s.execute("library.autoImport", &json!({"organize":"month"})).unwrap();
    let retry = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&retry, "imported"), 1, "{retry}");
    let Source::File { path } = &s.catalog.photo(id).unwrap().source else { panic!("expected a copy") };
    let originals = root.join("Library/Originals");
    assert_eq!(Path::new(path), originals.join("arrival.png"));
    assert_eq!(originals.read_dir().unwrap().count(), 1);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_retries_never_adopt_a_hard_link_to_the_arrival() {
    use lightcraft_catalog::{Op, Source};
    let root = temp_dir("auto-linked-retry");
    let (mut s, id) = rejected_watched_copy(&root);
    let source = root.join("Watch/arrival.png");
    let previous = root.join("Library/Originals/arrival.png");
    std::fs::remove_file(&previous).unwrap();
    std::fs::hard_link(&source, &previous).unwrap();
    s.catalog.apply(Op::RemovePhoto { id }).unwrap();
    let retry = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&retry, "imported"), 1, "{retry}");
    let Source::File { path } = &s.catalog.photo(id).unwrap().source else { panic!("expected a copy") };
    let original = std::fs::read(&source).unwrap();
    std::fs::write(&source, b"changed after import").unwrap();
    assert_eq!(std::fs::read(path).unwrap(), original);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_retries_verify_the_placement_against_the_current_probe() {
    let root = temp_dir("auto-probe-retry");
    let (mut s, id) = rejected_watched_copy(&root);
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    let probe = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let mut info = probe(path)?;
        // The probe saw different bytes from the arrival now on disk.
        info.content_hash = Some(lightcraft_preview::hash_bytes(b"different at probe time").to_string());
        Ok(info)
    }));
    let retry = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&retry, "failed"), 1, "{retry}");
    assert!(s.catalog.photo(id).is_none());
    assert_eq!(root.join("Library/Originals").read_dir().unwrap().count(), 1);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_reuses_the_copy_after_a_rejected_catalog_batch() {
    use lightcraft_catalog::{Op, Source};
    let root = temp_dir("auto-rejected");
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    let (mut s, id) = rejected_watched_copy(&root);
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({}));
    let out = lib.join("Originals");
    let copy = out.join("arrival.png");
    assert!(copy.is_file());
    assert!(scan(&mut s).is_err());
    assert_eq!(out.read_dir().unwrap().count(), 1, "a retry left an extra copy");
    // Someone has replaced that placement since the error. Leave it intact
    // and remember the new, numbered copy across the next failed commit.
    write_png(&copy, 9);
    let replacement = std::fs::read(&copy).unwrap();
    assert!(scan(&mut s).is_err());
    s.catalog.apply(Op::RemovePhoto { id }).unwrap();
    let report = scan(&mut s).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    assert_eq!(out.read_dir().unwrap().count(), 2, "one replacement and one copy");
    assert_eq!(std::fs::read(&copy).unwrap(), replacement);
    let Source::File { path } = &s.catalog.photo(id).unwrap().source else { panic!("expected a copy") };
    assert_ne!(Path::new(path), copy);
    assert_eq!(std::fs::read(path).unwrap(), std::fs::read(watch.join("arrival.png")).unwrap());
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn manual_imports_keep_linked_destination_and_backup_folders() {
    let root = temp_dir("manual-linked-folders");
    let (dest, backup) = (root.join("Photos"), root.join("Backup"));
    let (album, mirror) = (root.join("Volume"), root.join("Mirror"));
    for (folder, target) in [(&dest, &album), (&backup, &mirror)] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::create_dir_all(target).unwrap();
        std::os::unix::fs::symlink(target, folder.join("Trips")).unwrap();
    }
    let mut s = Session::new().with_fs();
    for (seed, mode) in [(1, "copy"), (2, "move")] {
        let name = format!("{mode}.png");
        let file = root.join("Card").join(&name);
        write_png(&file, seed);
        let r = s
            .execute("library.import", &json!({"paths":[file],"mode":mode,"destination":dest,"backup":backup,"organize":"Trips/{date:%Y}"}))
            .unwrap();
        assert_eq!(ids(&r, "imported"), 1, "{r}");
        assert_eq!(ids(&r, "backups"), 1, "{r}");
        assert_eq!(file.exists(), mode == "copy");
        for folder in [&album, &mirror] {
            assert!(folder.read_dir().unwrap().flatten().any(|d| d.path().join(&name).is_file()), "{r}");
        }
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_reports_and_retries_only_the_files_it_could_not_place() {
    for worker in [false, true] {
        let root = temp_dir(if worker { "auto-placement-task" } else { "auto-placement" });
        let (lib, watch) = (root.join("Library"), root.join("Watch"));
        let file = watch.join("arrival.png");
        write_png(&file, 3);
        std::fs::write(watch.join("unreadable.png"), "not an image").unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.execute("library.autoImport", &json!({"folder":watch, "copy":true, "organize":"yearMonth", "missingDate":"unknown"})).unwrap();
        let blocked = lib.join("Originals/Unknown Date");
        std::fs::create_dir_all(lib.join("Originals")).unwrap();
        std::fs::write(&blocked, "occupied").unwrap();
        let scan = |s: &mut Session| {
            let r = s.execute("library.autoImportScan", &json!({"start":!worker})).unwrap();
            if let Some(params) = r.get("import") { s.execute("library.import", params).unwrap() } else { r }
        };
        assert_eq!(ids(&scan(&mut s), "imported"), 0);
        let first = scan(&mut s);
        let failed = first["failed"].as_array().unwrap();
        assert!(failed.iter().any(|entry| entry[0] == json!(file)), "{first}");
        assert!(failed.iter().any(|entry| entry[0] == json!(watch.join("unreadable.png"))), "{first}");
        assert!(file.is_file());
        std::fs::remove_file(&blocked).unwrap();
        let again = scan(&mut s);
        assert_eq!(ids(&again, "imported"), 1, "{again}");
        assert!(again["failed"].as_array().is_none_or(Vec::is_empty), "{again}");
        assert!(blocked.join("arrival.png").is_file());
        assert!(s.execute("library.autoImportScan", &json!({"start":false})).unwrap().get("import").is_none());
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(unix)]
#[test]
fn auto_import_reuses_a_copy_in_a_linked_calendar_folder_after_catalog_rejection() {
    use lightcraft_catalog::{Op, Photo, Source};
    let root = temp_dir("auto-linked-calendar");
    let (lib, watch, archive) = (root.join("Library"), root.join("Watch"), root.join("Archive"));
    let meta = lightcraft_meta::Metadata { capture_time: lightcraft_meta::DateTime::parse_iso("2025-11-07T12:34:56"), ..Default::default() };
    write_png_with_metadata(&watch.join("arrival.png"), 1, None, Some(&lightcraft_meta::write_xmp(&meta, None)));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    std::fs::create_dir_all(lib.join("Originals")).unwrap();
    std::fs::create_dir_all(&archive).unwrap();
    std::os::unix::fs::symlink(&archive, lib.join("Originals/2025")).unwrap();
    // A watch saved before layouts were configurable still uses the date preset.
    s.execute("library.autoImport", &json!({"folder":watch, "copy": true})).unwrap();
    let id = PhotoId(u64::MAX);
    let blocker = Photo::new(id, Source::File { path: "occupied.png".into() }, "occupied.png", "PNG", 1, 1, CLOCK);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(blocker) }).unwrap();
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({}));
    scan(&mut s).unwrap();
    assert!(scan(&mut s).is_err());
    let day = archive.join("2025-11-07");
    assert_eq!(std::fs::read(day.join("arrival.png")).unwrap(), std::fs::read(watch.join("arrival.png")).unwrap());
    s.catalog.apply(Op::RemovePhoto { id }).unwrap();
    s.execute("library.autoImport", &json!({"organize":"flat"})).unwrap();
    let report = scan(&mut s).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    assert_eq!(day.read_dir().unwrap().count(), 1);
    assert!(!lib.join("Originals/arrival.png").exists());
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn auto_import_keeps_the_chosen_layout_inside_originals() {
    let root = temp_dir("auto-layout-root");
    let (lib, watch, other) = (root.join("Library"), root.join("Watch"), root.join("Other"));
    write_png(&watch.join("arrival.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.autoImport", &json!({"folder":watch, "copy":true, "organize":"Trips/{date:%Y}"})).unwrap();
    std::fs::create_dir_all(lib.join("Originals")).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::os::unix::fs::symlink(&other, lib.join("Originals/Trips")).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let report = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert!(other.read_dir().unwrap().next().is_none(), "{report}");
    assert_eq!(ids(&report, "failed"), 1, "{report}");
    s.execute("library.autoImport", &json!({"organize":"flat"})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    assert!(lib.join("Originals/arrival.png").is_file());
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_import_folders_keep_the_layout_and_separate_files_without_a_capture_date() {
    let root = temp_dir("auto-layout");
    let lib = root.join("Library");
    let watch = root.join("Watch");
    let originals = lib.join("Originals");
    let meta = lightcraft_meta::Metadata { capture_time: lightcraft_meta::DateTime::parse_iso("2025-11-07T12:34:56"), ..Default::default() };
    let xmp = lightcraft_meta::write_xmp(&meta, None);
    write_png_with_metadata(&watch.join("dated.png"), 1, None, Some(&xmp));
    write_png(&watch.join("undated.png"), 2);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.autoImport", &json!({"folder":watch, "copy":true, "organize":"yearMonth", "missingDate":"unknown"})).unwrap();
    // A bad template must not turn copying off or replace the previous layout.
    for template in ["../{date}", "{event}", "{unfinished/{event}"] {
        assert!(s.execute("library.autoImport", &json!({"copy":false, "organize":template})).is_err());
    }
    s.close_library().unwrap();
    s.open_library(&lib, false).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let report = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&report, "imported"), 2, "{report}");
    assert!(originals.join("2025-11/dated.png").is_file());
    assert!(originals.join("Unknown Date/undated.png").is_file());
    let folders = s.execute("library.folders", &json!({})).unwrap().to_string();
    assert!(folders.contains("2025-11") && folders.contains("Unknown Date"), "{folders}");

    // The app takes the worker route. A sidecar's capture time still outranks the fallback.
    s.execute("library.autoImport", &json!({"organize":"Trips/{date:%Y-%m}", "missingDate":"zero"})).unwrap();
    write_png(&watch.join("arrival.png"), 3);
    std::fs::write(watch.join("arrival.xmp"), xmp).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let ready = s.execute("library.autoImportScan", &json!({"start":false})).unwrap();
    let report = s.execute("library.import", &ready["import"]).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    assert!(originals.join("Trips/2025-11/arrival.png").is_file());
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

/// Auto import lists the watched folder's visible files: a dot name or (on Windows and macOS) the
/// hidden attribute leaves a file out, as Local and import do (#3045), from the metadata it reads
/// anyway.
#[test]
fn auto_import_lists_no_hidden_files() {
    let dir = temp_dir("watch-hidden");
    // shown.jpg's size is its own, so a link listed with the link's size (the length of the path it
    // holds) rather than the file's shows
    std::fs::write(dir.join("shown.jpg"), b"shown").unwrap();
    for name in [".dot.jpg", "hidden.jpg"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("attrib").arg("+h").arg(dir.join("hidden.jpg")).status().unwrap().success());
    #[cfg(target_os = "macos")]
    assert!(std::process::Command::new("chflags").arg("hidden").arg(dir.join("hidden.jpg")).status().unwrap().success());
    // a link to a file is listed as that file, with its size; a link to a folder is not a file; an entry whose
    // metadata can't be read (a dangling link) is left out without failing the listing
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(dir.join("shown.jpg"), dir.join("link.jpg")).unwrap();
        symlink(dir.join("folder"), dir.join("folder-link")).unwrap();
        symlink(dir.join("missing.jpg"), dir.join("dangling.jpg")).unwrap();
    }
    let mut listed = crate::cmd::library::list_auto_import_folder(&dir.to_string_lossy()).unwrap();
    listed.sort();
    let entry = |name: &str, size: u64| (dir.join(name).to_string_lossy().to_string(), size);
    let mut expected = vec![entry("shown.jpg", 5)];
    if !cfg!(any(windows, target_os = "macos")) {
        expected.push(entry("hidden.jpg", 1));
    }
    if cfg!(unix) {
        expected.push(entry("link.jpg", 5));
    }
    expected.sort();
    assert_eq!(listed, expected);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Auto import judges a link by its own hidden attribute, as a folder walk does, not its target's
/// (which `fs::metadata` reads through the link): a hidden link to a visible photo is left out, a
/// visible link to a hidden photo is listed (with its target's size). Only Windows and macOS have
/// the attribute; on Windows, making the links needs a privilege or Developer Mode.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn auto_import_judges_a_link_by_its_own_hidden_attribute() {
    let dir = temp_dir("watch-hidden-links");
    std::fs::write(dir.join("shown.jpg"), b"shown").unwrap();
    std::fs::write(dir.join("hidden.jpg"), b"hidden!").unwrap();
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(dir.join("shown.jpg"), dir.join("hidden-link.jpg"))
        .and_then(|()| std::os::windows::fs::symlink_file(dir.join("hidden.jpg"), dir.join("shown-link.jpg")));
    #[cfg(target_os = "macos")]
    let made = std::os::unix::fs::symlink(dir.join("shown.jpg"), dir.join("hidden-link.jpg"))
        .and_then(|()| std::os::unix::fs::symlink(dir.join("hidden.jpg"), dir.join("shown-link.jpg")));
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&dir);
        lightcraft_testkit::skip!(System, "can't make a file link here: {e}");
        return;
    }
    // the hidden attribute on the link itself, not its target (`/L`, `-h`), and on hidden.jpg
    #[cfg(windows)]
    let hide = |path: &std::path::Path, link: bool| {
        let mut c = std::process::Command::new("attrib");
        c.arg("+h");
        if link {
            c.arg("/L");
        }
        assert!(c.arg(path).status().unwrap().success());
    };
    #[cfg(target_os = "macos")]
    let hide = |path: &std::path::Path, link: bool| {
        let mut c = std::process::Command::new("chflags");
        if link {
            c.arg("-h");
        }
        assert!(c.arg("hidden").arg(path).status().unwrap().success());
    };
    hide(&dir.join("hidden-link.jpg"), true);
    hide(&dir.join("hidden.jpg"), false);
    assert!(crate::walk::is_hidden_path(&dir.join("hidden-link.jpg")), "the link itself is hidden");
    assert!(!crate::walk::is_hidden_path(&dir.join("shown.jpg")), "its target isn't");
    let mut listed = crate::cmd::library::list_auto_import_folder(&dir.to_string_lossy()).unwrap();
    listed.sort();
    let entry = |name: &str, size: u64| (dir.join(name).to_string_lossy().to_string(), size);
    assert_eq!(listed, vec![entry("shown-link.jpg", 7), entry("shown.jpg", 5)]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Auto import: files in the watched folder are added once their size held between two scans,
/// into the named album; non-photos are tried once; the selection stays put.
#[test]
fn auto_import_watched_folder() {
    let dir = temp_dir("watch");
    let mut s = Session::new().with_fs();
    assert!(s.execute("library.autoImport", &json!({"folder": dir.join("nope").to_string_lossy()})).is_err());
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy(), "album": "Tethered"})).unwrap();
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    write_png(&dir.join("one.png"), 1);
    std::fs::write(
        dir.join("one.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:CameraProfile="Color" crs:Exposure2012="0.5"/></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    std::fs::write(dir.join("notes.txt"), "not a photo").unwrap();
    // first sight: wait (it may still be copying)
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    let r = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 1, "{r}");
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "cameraProfile" && w["profile"] == "Color"), "{r}");
    let album = s.catalog.albums().find(|a| a.name == "Tethered").expect("album").id;
    assert_eq!(s.catalog.album_count(album), 1);
    assert!(s.selection.ids.is_empty(), "arrivals don't take the selection");
    // nothing new: nothing happens, and the text file isn't retried
    for _ in 0..2 {
        assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    }
    write_png(&dir.join("two.png"), 2);
    s.execute("library.autoImportScan", &json!({})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(s.catalog.album_count(album), 2);
    s.execute("library.autoImport", &json!({"folder": null})).unwrap();
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["folder"], json!(null));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Smart previews: with the original offline the photo still renders (and edits apply) from
/// its proxy; without the proxy it can't be opened.
#[test]
fn smart_previews_stand_in_for_offline_originals() {
    let src = temp_dir("smartsrc");
    let lib = temp_dir("smartlib");
    write_png(&src.join("a.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["built"], 1, "{r}");
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap(), json!({"smartPreview": true, "originalOnline": true}));
    let online = s.render_now(id, 48, 32).unwrap().image;
    // the drive goes away
    std::fs::rename(&src, src.with_extension("offline")).unwrap();
    s.media.forget(id);
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["originalOnline"], false);
    let offline = s.render_now(id, 48, 32).expect("renders from the smart preview").image;
    let diff: f64 = online.data.iter().zip(&offline.data).map(|(a, b)| (a[0] as f64 - b[0] as f64).abs()).sum::<f64>() / online.data.len() as f64;
    assert!(diff < 6.0, "the proxy looks like the original: {diff}");
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.media.forget(id);
    assert_ne!(s.render_now(id, 48, 32).unwrap().image.data, offline.data, "edits apply offline");
    // without the proxy it can't be opened
    s.execute("library.smartPreviews", &json!({"discard": true})).unwrap();
    s.media.forget(id);
    assert!(s.render_now(id, 48, 32).is_err());
    let _ = std::fs::remove_dir_all(src.with_extension("offline"));
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #1534: the decoder facts a render interprets its settings against (a camera colour model,
/// the file's local tone map, its semantic mattes) must be stored with the smart preview, so an
/// edit made while the original is offline renders the same picture as the online source instead
/// of the header-facts fallback.
#[test]
fn smart_previews_keep_the_decoder_facts_offline_edits_need() {
    use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, WbMode};
    use lightcraft_pipeline::SourceInfo;
    use lightcraft_pipeline::masks::{MatteKind, Mattes};
    use lightcraft_raster::Rgb32f;

    // A smooth scene: the proxy's 8-bit sRGB round trip stays within a code step, so a mismatch
    // left between the offline and the online render is metadata the proxy failed to keep.
    let pixels = Rgb32f::from_fn(96, 64, |x, y| {
        let t = ((x * 7 + y * 3) % 96) as f32 / 96.0;
        [0.02 + t * 1.2, 0.02 + t * 0.6, 0.02 + t * 0.25]
    });
    let camera_color = lightcraft_pipeline::CameraColor {
        tags: lightcraft_raw::ColorData {
            illuminant: [21, 17],
            color_matrix: [Some(lightcraft_color::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])), None],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            baseline_exposure: 0.3,
            ..Default::default()
        },
        developed_for: lightcraft_color::Xy { x: 0.32, y: 0.35 },
    };
    let mut mattes = Mattes::default();
    mattes.push(
        MatteKind::Sky,
        lightcraft_raster::Image { width: 96, height: 64, data: (0..96 * 64usize).map(|i| if (i % 96) / 24 == 1 { 255 } else { 0 }).collect() },
    );
    let local_tone = lightcraft_pipeline::local_tone::LocalTone {
        map: lightcraft_raw::gaintable::GainTableMap {
            points_v: 1,
            points_h: 2,
            points_n: 1,
            spacing_v: 1.0,
            spacing_h: 1.0,
            origin_v: 0.0,
            origin_h: 0.0,
            weights: [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0, 0.0],
            gamma: 1.0,
            gains: vec![1.0, 4.0],
        },
        placement: lightcraft_raw::gaintable::SourcePlacement { rect: [0.0, 0.0, 1.0, 1.0], orientation: lightcraft_geom::Orientation::Normal },
    };
    // the facts differ per case; the rest is the raw source's usual shape
    let info = |camera_color: Option<lightcraft_pipeline::CameraColor>,
                local_tone: Option<lightcraft_pipeline::local_tone::LocalTone>,
                mattes: Option<Mattes>| SourceInfo {
        raw: true,
        as_shot_temp: 5200.0,
        as_shot_tint: 8.0,
        camera_color: camera_color.map(std::sync::Arc::new),
        local_tone: local_tone.map(std::sync::Arc::new),
        mattes: mattes.map(std::sync::Arc::new),
        ..Default::default()
    };

    /// Build the proxy of `pixels`+`info`, apply `edit`, then render the proxy's own pixels and
    /// stored facts online, and the same proxy offline (the original renamed away): how many
    /// pixels differ. Identical stored pixels and identical edits must render identically; what
    /// the proxy failed to keep shows up as a difference.
    fn offline_diff(tag: &str, pixels: &Rgb32f, info: &SourceInfo, edit: DevelopSettings) -> usize {
        let src = temp_dir(&format!("smartmeta-src-{tag}"));
        let lib = temp_dir(&format!("smartmeta-lib-{tag}"));
        write_png(&src.join("a.png"), 3);
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let (p, i) = (pixels.clone(), info.clone());
        s.media.file_loader = Some(std::sync::Arc::new(move |_path, _max_edge, _| Ok((p.clone(), i.clone()))));
        s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let r = s.execute("library.smartPreviews", &json!({})).unwrap();
        assert_eq!(r["built"], 1, "{r}");
        s.set_develop(id, edit, "reproduction").unwrap();
        let dir = s.media.smart_dir.clone().unwrap();
        let stored = crate::smart::load(&crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap())).unwrap();
        let mut online = s.render_job(id, 96, 96, false, true).unwrap();
        // the proxy's own (post-JPEG) pixels, with the facts the original source had: the offline
        // render must reach the same picture through the facts the proxy stored
        online.source = crate::media::SourceRef::Loaded(Box::new(crate::media::DecodedSource::new(stored.image, Some(info.clone()))));
        let online = online.run().rendered.unwrap().image;
        // the drive goes away
        std::fs::rename(&src, src.with_extension("offline")).unwrap();
        s.media.rendered.clear();
        s.media.clear_sources();
        s.media.forget(id);
        let offline = s.render_now(id, 96, 96).expect("renders from the smart preview").image;
        assert_eq!(online.data.len(), offline.data.len(), "{tag}: same grid");
        let differing = online.data.iter().zip(&offline.data).filter(|(a, b)| a != b).count();
        let _ = std::fs::remove_dir_all(src.with_extension("offline"));
        let _ = std::fs::remove_dir_all(&lib);
        differing
    }

    // a Kelvin white balance is evaluated through the camera's colour model
    let mut wb = DevelopSettings::default();
    wb.wb.mode = WbMode::Custom;
    wb.wb.temp = 3000.0;
    wb.wb.tint = 20.0;
    let differing = offline_diff("wb", &pixels, &info(Some(camera_color), None, None), wb);
    assert_eq!(differing, 0, "the camera colour model is kept offline");

    // an AI mask uses the mattes that came with the file
    let mut sky = DevelopSettings::default();
    sky.masks.push(Mask {
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Sky }],
        adjust: LocalAdjustments { exposure: 2.0, ..Default::default() },
        ..Default::default()
    });
    let differing = offline_diff("sky", &pixels, &info(None, None, Some(mattes)), sky);
    assert_eq!(differing, 0, "the file's mattes are kept offline");

    // Camera local tone mapping reads the file's gain table map
    let mut tone = DevelopSettings::default();
    tone.profile.camera_local_tone = true;
    tone.light.exposure = -3.0;
    let differing = offline_diff("tone", &pixels, &info(None, Some(local_tone), None), tone);
    assert_eq!(differing, 0, "the local tone map is kept offline");
}

/// Issue #106: a smart preview cut short (crash, full drive) counted as built forever and failed
/// exactly when the original went offline. Writes are atomic now, and a damaged proxy is not
/// reported as present and is rebuilt.
#[test]
fn damaged_smart_previews_are_rebuilt_and_failed_writes_leave_none() {
    let src = temp_dir("smartdmg-src");
    let lib = temp_dir("smartdmg-lib");
    write_png(&src.join("a.png"), 5);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let dir = s.media.smart_dir.clone().unwrap();
    let file = crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap());
    {
        let _fault = lightcraft_catalog::safe_file::fail_writes_after(64);
        let r = s.execute("library.smartPreviews", &json!({})).unwrap();
        assert_eq!((r["built"].as_u64(), r["failed"].as_array().map(Vec::len)), (Some(0), Some(1)), "{r}");
    }
    assert!(!file.exists(), "no partial proxy");
    assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 0, "no temp file left in shard");
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"], false);

    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["repaired"].as_u64()), (Some(1), Some(0)), "{r}");
    assert!(crate::smart::is_valid(&file));
    // cut short, as by a crash before the fix
    let full = std::fs::read(&file).unwrap();
    std::fs::write(&file, &full[..full.len() / 2]).unwrap();
    assert!(!crate::smart::is_valid(&file));
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"], false, "not counted as there");
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["repaired"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), full, "rebuilt whole");
    // the app's background build (issue #104) checks and repairs the same way, on a worker thread
    std::fs::write(&file, &full[..full.len() / 2]).unwrap();
    let r = s.execute("library.smartPreviews", &json!({"background": true})).unwrap();
    assert_eq!(r["what"], "smart previews", "{r}");
    let t0 = std::time::Instant::now();
    let r = loop {
        let r = s.execute("library.previewProgress", &json!({})).unwrap();
        if r["running"] == false || t0.elapsed() > std::time::Duration::from_secs(60) {
            break r;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!((r["done"].as_u64(), r["failed"].as_u64(), r["repaired"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), full, "rebuilt whole in the background");
    // its row in the activity stack (issue #345) goes with it
    let t0 = std::time::Instant::now();
    while !s.activity.list().is_empty() && t0.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(s.activity.list().is_empty(), "{:?}", s.activity.list());
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// LUT profiles: a .cube imports as a creative profile (into the library), renders differently
/// (Amount 0 = no change), is listed in the profile browser and comes back with the library.
#[test]
fn cube_luts_become_profiles() {
    let src = temp_dir("cubesrc");
    let lib = temp_dir("cubelib");
    // a warm look: red up, blue down
    let n = 9;
    let mut cube = String::from("TITLE \"Warm Test\"\nLUT_3D_SIZE 9\n");
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let f = |v: usize| v as f32 / (n - 1) as f32;
                cube.push_str(&format!("{} {} {}\n", (f(r) * 1.15).min(1.0), f(g), f(b) * 0.8));
            }
        }
    }
    std::fs::create_dir_all(src.join("Film Looks")).unwrap();
    std::fs::write(src.join("Film Looks/warm.cube"), &cube).unwrap();
    std::fs::write(src.join("Film Looks/broken.cube"), "LUT_3D_SIZE 4\n0 0 0\n").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((r["imported"].as_array().unwrap().len(), r["failed"].as_array().unwrap().len()), (1, 1), "{r}");
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    assert_eq!((r["imported"][0]["name"].as_str(), r["imported"][0]["group"].as_str()), (Some("Warm Test"), Some("Film Looks")));
    let menu = s.profile_menu();
    assert!(menu["groups"].as_array().unwrap().iter().any(|g| g["name"] == "Film Looks"), "{menu}");
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let base = s.render_now(photo, 48, 32).unwrap().image;
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    let warm = s.render_now(photo, 48, 32).unwrap().image;
    let mean = |img: &lightcraft_raster::Rgba8, k: usize| img.data.iter().map(|p| p[k] as f64).sum::<f64>() / img.data.len() as f64;
    assert!(
        mean(&warm, 0) > mean(&base, 0) && mean(&warm, 2) < mean(&base, 2),
        "warmer: R {} → {}, B {} → {}",
        mean(&base, 0),
        mean(&warm, 0),
        mean(&base, 2),
        mean(&warm, 2)
    );
    s.execute("develop.profile", &json!({"id": id, "amount": 0})).unwrap();
    assert_eq!(s.render_now(photo, 48, 32).unwrap().image.data, base.data, "Amount 0 = the photo as it was");
    assert_eq!(s.profile_info(&id), Some(("Warm Test", "Film Looks")));
    s.execute("profile.favorite", &json!({"id": id})).unwrap();
    assert!(s.profile_favorites.contains(&id));
    // `profiles.list` lists it next to the built-in profiles (#618)
    let listed = |s: &mut Session| {
        let list = s.execute("profiles.list", &json!({})).unwrap();
        let list = list.as_array().unwrap();
        assert!(list.iter().any(|p| p["id"] == "lc.color"), "built-in profiles stay listed");
        list.iter().find(|p| p["id"] == id.as_str()).cloned()
    };
    assert_eq!(listed(&mut s), Some(json!({"id": id, "name": "Warm Test", "group": "Film Looks", "favorite": true, "imported": true})));
    // the library keeps it
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.lut_profiles.iter().any(|p| p.id == id));
    assert!(s.profile_favorites.contains(&id), "imported LUT favorite survives reopen");
    assert_eq!(s.profile_info(&id), Some(("Warm Test", "Film Looks")));
    assert!(s.media.imported_profiles.lut(&id).is_some(), "registered again on open");
    assert!(listed(&mut s).is_some_and(|p| p["favorite"] == true), "listed after reopen");
    // renamed: same id (photos keep it), new name, kept across a reopen; a blank name is refused
    assert!(s.execute("profile.renameImported", &json!({"id": id, "name": "  "})).is_err());
    assert!(s.execute("profile.renameImported", &json!({"id": "lc.color", "name": "x"})).is_err(), "built-in profiles can't be renamed");
    s.execute("profile.renameImported", &json!({"id": id, "name": " Cooler Test "})).unwrap();
    assert_eq!(s.profile_info(&id), Some(("Cooler Test", "Film Looks")));
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.profile_info(&id), Some(("Cooler Test", "Film Looks")), "the new name is saved");
    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    assert!(s.media.imported_profiles.lut(&id).is_none());
    assert_eq!(listed(&mut s), None, "a deleted profile is no longer listed");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A library moved to another folder keeps its imported LUTs: they are found in its own Profiles
/// folder and still render (#4902). A LUT whose file is gone is kept in the list but refused by
/// `develop.profile`, instead of rendering as no profile.
#[test]
fn cube_profiles_follow_a_moved_library() {
    let src = temp_dir("cubemovesrc");
    let old = temp_dir("cubemovelib");
    let new = old.with_extension("moved");
    let _ = std::fs::remove_dir_all(&new);
    let mut cube = String::from("TITLE \"Move Test\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                // red up, blue down
                cube.push_str(&format!("{} {g} {}\n", (r as f32 * 0.6 + 0.4), b as f32 * 0.25));
            }
        }
    }
    std::fs::create_dir_all(src.join("Move Looks")).unwrap();
    std::fs::write(src.join("Move Looks/move.cube"), &cube).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&old, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    // a new process
    std::fs::rename(&old, &new).unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&new, false).unwrap();
    assert!(s.media.imported_profiles.lut(&id).is_some(), "the LUT is found in the moved library");
    let file = s.lut_profiles.iter().find(|p| p.id == id).map(|p| PathBuf::from(&p.file)).unwrap();
    assert!(file.starts_with(&new), "the saved path follows the library: {}", file.display());
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let looked = s.render_now(photo, 48, 32).unwrap().image;
    s.execute("develop.profile", &json!({"id": id, "amount": 0})).unwrap();
    let plain = s.render_now(photo, 48, 32).unwrap().image;
    assert_ne!(looked.data, plain.data, "the photo still renders with its LUT");
    // a path saved on Windows or on macOS / Linux: the copy is found under its name on either
    let name = file.file_name().unwrap().to_string_lossy().to_string();
    for saved in [format!(r"C:\Old\Lib\Profiles\{name}"), format!("/old/lib/Profiles/{name}")] {
        s.lut_profiles.iter_mut().find(|p| p.id == id).unwrap().file = saved.clone();
        s.save_prefs().unwrap();
        s.close_library().unwrap();
        s.open_library(&new, false).unwrap();
        assert!(s.media.imported_profiles.lut(&id).is_some(), "the LUT saved as {saved} is found");
    }
    s.close_library().unwrap();
    drop(s);

    // the copy is gone, and the library is opened again in the same process (the LUT loaded above is still in the
    // registry): the entry stays, but choosing it is refused rather than rendering with what was loaded before
    std::fs::remove_file(&file).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&new, false).unwrap();
    assert!(s.lut_profiles.iter().any(|p| p.id == id), "the entry is kept");
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let err = s.execute("develop.profile", &json!({"id": id})).unwrap_err();
    assert!(err.to_string().contains("missing or damaged"), "{err}");
    let reported = s.execute("develop.get", &json!({"id": photo.0})).unwrap()["profile"].clone();
    assert!(reported["id"] == id.as_str() && reported["missing"] == true, "the photo that uses it reports it missing: {reported}");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&new);
}

/// Without a library on disk an imported LUT lives only in this session: no copy of it is
/// left in the temp folder (#1952).
#[test]
fn cube_import_without_a_library_leaves_no_temp_copy() {
    let src = temp_dir("cubemem");
    let mut cube = String::from("TITLE \"Temp Copy Check\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{r} {g} {b}\n"));
            }
        }
    }
    std::fs::write(src.join("mem.cube"), &cube).unwrap();
    let leak = std::env::temp_dir().join("lightcraft-imported-temp-copy-check.cube");
    let _ = std::fs::remove_file(&leak);
    let mut s = Session::new().with_fs();
    let r = s.execute("profile.import", &json!({"paths": [src.join("mem.cube").to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    assert!(s.media.imported_profiles.lut(&id).is_some(), "usable in this session");
    let file = s.lut_profiles.iter().find(|p| p.id == id).unwrap().file.clone();
    assert!(file.is_empty(), "no file kept without a library: {file}");
    drop(s);
    assert!(!leak.exists(), "{} left behind", leak.display());
    let _ = std::fs::remove_dir_all(&src);
}

/// A profile pack's zip that can't be opened (an interrupted download) is reported in `failed`
/// with the reason, not passed over as an empty pack (#5649).
#[test]
fn a_truncated_profile_zip_is_reported_as_failed() {
    let src = temp_dir("cubetruncated");
    let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
    let whole = crate::preset_import::tests::zip(&[("Pack/look.cube", cube.as_bytes())], true);
    let zip = src.join("pack.zip");
    std::fs::write(&zip, &whole[..whole.len() / 2]).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("profile.import", &json!({"paths": [zip.to_string_lossy()]})).unwrap();
    assert!(r["imported"].as_array().unwrap().is_empty(), "{r}");
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{r}");
    assert_eq!(failed[0][0], "pack", "{r}");
    assert!(!failed[0][1].as_str().unwrap().is_empty(), "a reason is given: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Importing a LUT that is already imported (same name, group and table) returns the profile
/// there is, with no second entry or copy (#4901), also from a file without a TITLE line named
/// like the title, and after the profile or its group was renamed; a changed table under the
/// same title is a new profile.
#[test]
fn cube_imported_twice_is_one_profile() {
    let src = temp_dir("cubetwice");
    let lib = temp_dir("cubetwicelib");
    let untitled = |red: f32| {
        let mut c = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    c.push_str(&format!("{} {g} {b}\n", r as f32 * red));
                }
            }
        }
        c
    };
    let cube = |red: f32| format!("TITLE \"Twice Test\"\n{}", untitled(red));
    std::fs::create_dir_all(src.join("Twice Looks")).unwrap();
    std::fs::write(src.join("Twice Looks/look.cube"), cube(1.0)).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [src.join("Twice Looks").to_string_lossy()]})).unwrap();
    let copies = || {
        std::fs::read_dir(lib.join("Profiles"))
            .unwrap()
            .filter(|e| e.as_ref().is_ok_and(|e| e.path().extension().is_some_and(|x| x == "cube")))
            .count()
    };
    let first = import(&mut s);
    let id = first["imported"][0]["id"].as_str().unwrap().to_string();
    let again = import(&mut s);
    assert_eq!(again["imported"][0]["id"], id.as_str(), "the profile there is: {again}");
    assert_eq!(again["imported"][0]["existing"], true, "{again}");
    // the same table in a file without a TITLE line, named like the title, in a folder of the same name
    let bare = src.join("bare/Twice Looks");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::write(bare.join("Twice Test.cube"), untitled(1.0)).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [bare.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id.as_str(), "the profile there is: {r}");
    assert_eq!(s.lut_profiles.len(), 1, "one entry: {:?}", s.lut_profiles);
    assert_eq!(copies(), 1, "one copy in Profiles/");
    // renamed since, then its group renamed: still the profile there is, with the names the user gave it
    let group = s.lut_profiles[0].group.clone();
    s.execute("profile.renameImported", &json!({"id": id, "name": "My Twice"})).unwrap();
    let renamed = import(&mut s);
    assert_eq!(renamed["imported"][0]["id"], id.as_str(), "the profile there is: {renamed}");
    assert_eq!(renamed["imported"][0]["existing"], true, "{renamed}");
    s.execute("profile.renameImported", &json!({"id": id, "name": "Twice Test"})).unwrap();
    s.execute("profile.renameGroup", &json!({"group": group, "name": "Mine"})).unwrap();
    let regrouped = import(&mut s);
    assert_eq!(regrouped["imported"][0]["id"], id.as_str(), "the profile there is: {regrouped}");
    assert_eq!(s.profile_info(&id), Some(("Twice Test", "Mine")));
    assert_eq!((s.lut_profiles.len(), copies()), (1, 1));
    // a different table under the same title and group is another profile
    std::fs::write(src.join("Twice Looks/look.cube"), cube(0.5)).unwrap();
    let changed = import(&mut s);
    let other = changed["imported"][0]["id"].as_str().unwrap().to_string();
    assert_ne!(other, id, "{changed}");
    assert_eq!((s.lut_profiles.len(), copies()), (2, 2));
    // the library's copy deleted: importing again writes it back instead of reporting the profile as there
    let gone = s.lut_profiles.iter().find(|p| p.id == other).map(|p| p.file.clone()).unwrap();
    std::fs::remove_file(&gone).unwrap();
    let before = copies();
    let redone = import(&mut s);
    assert_ne!(redone["imported"][0]["existing"], true, "{redone}");
    assert!(copies() > before, "a copy in Profiles/ again");
    // the same LUT twice in one batch is one entry
    let batch = s
        .execute("profile.import", &json!({"paths": [src.join("Twice Looks").to_string_lossy(), src.join("Twice Looks").to_string_lossy()]}))
        .unwrap();
    assert_eq!(batch["imported"].as_array().map(Vec::len), Some(1), "{batch}");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The table of LUTs that differ in their title or folder only.
const SAME_TABLE: &str = "LUT_3D_SIZE 2\n0 0 0\n0.8 0 0\n0 1 0\n0.8 1 0\n0 0 1\n0.8 0 1\n0 1 1\n0.8 1 1\n";

/// A LUT renamed or moved since is found again by the name and group it came with, while a LUT of another pack that only
/// shares the table (another name in another group) is a profile of its own, so that pack's presets find it.
#[test]
fn cube_of_another_pack_with_the_same_table_is_its_own_profile() {
    let src = temp_dir("cubepacks");
    for (pack, title) in [("Pack A", "Warm"), ("Pack B", "Sunny")] {
        std::fs::create_dir_all(src.join(pack)).unwrap();
        std::fs::write(src.join(pack).join("look.cube"), format!("TITLE \"{title}\"\n{SAME_TABLE}")).unwrap();
    }
    let import = |s: &mut Session, pack: &str| s.execute("profile.import", &json!({"paths": [src.join(pack).to_string_lossy()]})).unwrap();
    // no library on disk: the catalogue's table counts
    let mut s = Session::new();
    let id = import(&mut s, "Pack A")["imported"][0]["id"].as_str().unwrap().to_string();
    s.execute("profile.moveImported", &json!({"id": id, "group": "Mine"})).unwrap();
    let moved = import(&mut s, "Pack A");
    assert_eq!(moved["imported"][0]["id"], id.as_str(), "moved since: the profile there is: {moved}");
    let other = import(&mut s, "Pack B");
    assert_ne!(other["imported"][0]["existing"], true, "{other}");
    assert_eq!(s.lut_profiles.len(), 2, "{:?}", s.lut_profiles);
    let _ = std::fs::remove_dir_all(&src);
}

/// Two LUTs of one pack with the same table, one renamed since: importing the pack again finds each its own profile,
/// whichever of them was renamed.
#[test]
fn renamed_twin_of_a_pack_imported_again_keeps_both_profiles() {
    let src = temp_dir("cubetwins");
    for title in ["A", "B"] {
        std::fs::write(src.join(format!("{title}.cube")), format!("TITLE \"{title}\"\n{SAME_TABLE}")).unwrap();
    }
    for renamed in [0, 1] {
        let mut s = Session::new();
        let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        let first = import(&mut s);
        let ids: Vec<String> = first["imported"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids.len(), 2, "{first}");
        s.execute("profile.renameImported", &json!({"id": ids[renamed], "name": "C"})).unwrap();
        let again = import(&mut s);
        let found: std::collections::BTreeSet<&str> = again["imported"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(found, ids.iter().map(String::as_str).collect(), "renamed {renamed}: {again}");
        assert_eq!(s.lut_profiles.len(), 2, "{:?}", s.lut_profiles);
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// LUTs that share a table but not a title, imported one by one into the same group, are a profile each; one renamed since
/// is still found by its own file, also after a restart, and never taken by the other's.
#[test]
fn cubes_with_the_same_table_imported_one_by_one_keep_their_own_profiles() {
    let dir = temp_dir("cubesingle");
    // (titles without a Latin letter leave nothing of themselves in the profile's id)
    for (n, titles) in [["Warm", "Sunny"], ["暖色", "晴天"]].into_iter().enumerate() {
        let lib = dir.join(format!("lib{n}"));
        let files = [0, 1].map(|i| dir.join(format!("{n}-{i}.cube")));
        for (file, title) in files.iter().zip(titles) {
            std::fs::write(file, format!("TITLE \"{title}\"\n{SAME_TABLE}")).unwrap();
        }
        let import = |s: &mut Session, i: usize| {
            let r = s.execute("profile.import", &json!({"paths": [files[i].to_string_lossy()]})).unwrap();
            r["imported"][0]["id"].as_str().unwrap().to_string()
        };
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let first = import(&mut s, 0);
        s.execute("profile.renameImported", &json!({"id": first, "name": "Mine"})).unwrap();
        let second = import(&mut s, 1);
        assert_ne!(second, first, "{titles:?}: another title is another profile");
        assert_eq!(s.profile_info(&second), Some((titles[1], "Imported")));
        s.close_library().unwrap();
        drop(s);
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        assert_eq!([import(&mut s, 1), import(&mut s, 0)], [second, first.clone()], "{titles:?}");
        assert_eq!(s.lut_profiles.len(), 2, "{:?}", s.lut_profiles);
        assert_eq!(s.profile_info(&first), Some(("Mine", "Imported")), "the name the user gave it stays");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two packs' LUTs with the same table, one moved to the other's group and the other renamed: importing both again finds
/// each file its own profile, in either order.
#[test]
fn moved_and_renamed_cubes_imported_again_find_their_own_profiles_in_either_order() {
    let src = temp_dir("cubeswapped");
    let packs = [("Pack One", "A"), ("Pack Two", "B")].map(|(pack, title)| {
        std::fs::create_dir_all(src.join(pack)).unwrap();
        std::fs::write(src.join(pack).join("look.cube"), format!("TITLE \"{title}\"\n{SAME_TABLE}")).unwrap();
        src.join(pack).to_string_lossy().to_string()
    });
    let ids = |r: Value| -> Vec<String> { r["imported"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()).collect() };
    for order in [[0, 1], [1, 0]] {
        let mut s = Session::new();
        let own = ids(s.execute("profile.import", &json!({"paths": packs})).unwrap());
        s.execute("profile.renameImported", &json!({"id": own[1], "name": "C"})).unwrap();
        s.execute("profile.moveImported", &json!({"id": own[0], "group": "Pack Two"})).unwrap();
        let again = ids(s.execute("profile.import", &json!({"paths": order.map(|i| packs[i].clone())})).unwrap());
        assert_eq!(again, order.map(|i| own[i].clone()), "order {order:?}");
        assert_eq!(s.lut_profiles.len(), 2, "{:?}", s.lut_profiles);
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A renamed LUT whose copy was missing when the library opened (nothing registered for it), restored since:
/// importing it again is the profile there is, not a second one.
#[test]
fn renamed_cube_missing_at_open_and_restored_imported_again_is_the_profile_there_is() {
    let dir = temp_dir("cuberestored");
    let (lib, file) = (dir.join("lib"), dir.join("Warm.cube"));
    std::fs::write(&file, "TITLE \"Warm\"\nLUT_3D_SIZE 2\n0 0 0\n0.8 0 0\n0 1 0\n0.8 1 0\n0 0 1\n0.8 0 1\n0 1 1\n0.8 1 1\n").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = import(&mut s)["imported"][0]["id"].as_str().unwrap().to_string();
    s.execute("profile.renameImported", &json!({"id": id, "name": "Mine"})).unwrap();
    let copy = std::path::PathBuf::from(&s.lut_profiles[0].file);
    s.close_library().unwrap();
    drop(s);
    let aside = dir.join("aside.cube");
    std::fs::rename(&copy, &aside).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.media.imported_profiles.lut(&id).is_none(), "missing at open: nothing registered");
    std::fs::rename(&aside, &copy).unwrap();
    let again = import(&mut s);
    assert_eq!(again["imported"][0]["id"], id.as_str(), "the profile there is: {again}");
    assert_eq!(s.lut_profiles.len(), 1, "{:?}", s.lut_profiles);
    assert!(s.media.imported_profiles.lut(&id).is_some(), "renders again without reopening the library");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A LUT whose copy holds another table than the one loaded from it: importing that table's file finds the profile
/// there is, which renders with it from then on.
#[test]
fn cube_whose_copy_changed_since_it_was_loaded_imported_again_renders_the_new_table() {
    let dir = temp_dir("cubechanged");
    let (lib, file) = (dir.join("lib"), dir.join("Warm.cube"));
    std::fs::write(&file, format!("TITLE \"Warm\"\n{SAME_TABLE}")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = import(&mut s)["imported"][0]["id"].as_str().unwrap().to_string();
    let changed = format!("TITLE \"Warm\"\n{}", SAME_TABLE.replace("0.8", "0.4"));
    std::fs::write(&file, &changed).unwrap();
    std::fs::write(&s.lut_profiles[0].file, &changed).unwrap();
    let again = import(&mut s);
    assert_eq!(again["imported"][0]["id"], id.as_str(), "the profile there is: {again}");
    assert_eq!(s.lut_profiles.len(), 1, "{:?}", s.lut_profiles);
    let table = lightcraft_pipeline::lut::Lut3d::parse_cube(&changed).unwrap().data;
    assert_eq!(s.media.imported_profiles.lut(&id).unwrap().data, table, "renders with what its copy holds now");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Folder rename / move on disk: files and sidecars go along, the photos are relinked and
/// still render; clashes and moving into itself are refused.
#[test]
fn folders_rename_and_move_with_their_photos() {
    let root = temp_dir("folders");
    let a = root.join("Trip");
    write_png(&a.join("one.png"), 3);
    std::fs::write(a.join("one.xmp"), "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>").unwrap();
    std::fs::create_dir_all(root.join("Taken")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    assert!(s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "Taken"})).is_err(), "name taken");
    assert!(s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "a/b"})).is_err());
    let r = s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "Italy 2026"})).unwrap();
    assert_eq!(r["relinked"], 1);
    let b = root.join("Italy 2026");
    assert!(b.join("one.png").exists() && b.join("one.xmp").exists() && !a.exists());
    let path = |s: &Session| match &s.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => panic!(),
    };
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());
    s.media.forget(id);
    assert!(s.render_now(id, 16, 16).is_ok());
    assert!(s.execute("folder.move", &json!({"path": b.to_string_lossy(), "into": b.join("deeper").to_string_lossy()})).is_err(), "not into itself");
    let r = s.execute("folder.move", &json!({"path": b.to_string_lossy(), "into": root.join("Archive").to_string_lossy()})).unwrap();
    assert_eq!(r["relinked"], 1);
    assert_eq!(path(&s), root.join("Archive").join("Italy 2026").join("one.png").to_string_lossy());
    let _ = std::fs::remove_dir_all(&root);
}

/// Rename / Move Folder are undo steps (issue #97): undo renames the folder back on disk (files and
/// sidecars along) and restores the photos' paths, redo repeats it; a destination taken in the
/// meantime is never overwritten — the step is refused, reported and stays on the stack.
#[test]
fn folder_rename_and_move_undo_and_redo_on_disk() {
    let root = temp_dir("folders-undo");
    let a = root.join("Trip");
    write_png(&a.join("one.png"), 3);
    std::fs::write(a.join("one.xmp"), "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>").unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let path = |s: &Session| match &s.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => panic!(),
    };
    let undo0 = s.undo.len();
    let b = root.join("Italy");
    s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "Italy"})).unwrap();
    assert_eq!(s.undo.len(), undo0 + 1, "one undo step");
    assert!(s.undo.last().unwrap().label.contains("Rename Folder"));
    assert!(b.join("one.png").exists() && !a.exists());

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(a.join("one.png").exists() && a.join("one.xmp").exists() && !b.exists(), "renamed back on disk");
    assert_eq!(path(&s), a.join("one.png").to_string_lossy());
    s.media.forget(id);
    assert!(s.render_now(id, 16, 16).is_ok());

    s.execute("edit.redo", &json!({})).unwrap();
    assert!(b.join("one.png").exists() && b.join("one.xmp").exists() && !a.exists());
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());

    // the old name is taken now: undo is refused, nothing is overwritten, the step stays
    std::fs::create_dir_all(&a).unwrap();
    std::fs::write(a.join("keep.txt"), "mine").unwrap();
    let undo_n = s.undo.len();
    let e = s.execute("edit.undo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("already exists"), "{e}");
    assert_eq!(s.undo.len(), undo_n, "the step stays on the stack");
    assert_eq!(std::fs::read_to_string(a.join("keep.txt")).unwrap(), "mine");
    assert!(b.join("one.png").exists());
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());
    std::fs::remove_dir_all(&a).unwrap();

    // move into another folder, undo, redo
    let into = root.join("Archive");
    s.execute("folder.move", &json!({"path": b.to_string_lossy(), "into": into.to_string_lossy()})).unwrap();
    let moved = into.join("Italy");
    assert_eq!(path(&s), moved.join("one.png").to_string_lossy());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(b.join("one.png").exists() && !moved.exists());
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());
    // the redo target is taken (even by an empty folder): refused, nothing replaced
    std::fs::create_dir_all(&moved).unwrap();
    assert!(s.execute("edit.redo", &json!({})).is_err());
    assert!(b.join("one.png").exists());
    std::fs::remove_dir(&moved).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(moved.join("one.png").exists() && moved.join("one.xmp").exists() && !b.exists());
    assert_eq!(path(&s), moved.join("one.png").to_string_lossy());
    let _ = std::fs::remove_dir_all(&root);
}

/// Assisted culling: a burst (same scene, seconds apart) of a sharp and two soft shots, plus an
/// unrelated photo: the burst is grouped, the sharp one is its best, blurry shots can be rejected.
#[test]
fn assisted_culling_groups_bursts_and_scores_focus() {
    let dir = temp_dir("cull");
    let scene = lightcraft_scenes::demo_library()[0].render(480, 320);
    let soften = |img: &lightcraft_raster::Rgb32f, r: usize| {
        let (w, h) = (img.width, img.height);
        let mut out = img.clone();
        for y in 0..h {
            for x in 0..w {
                let (mut acc, mut n) = ([0f32; 3], 0.0);
                for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                    for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                        let c = img.data[yy * w + xx];
                        acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
                        n += 1.0;
                    }
                }
                out.data[y * w + x] = acc.map(|v| v / n);
            }
        }
        out
    };
    let save = |img: &lightcraft_raster::Rgb32f, name: &str| {
        let data: Vec<[u8; 4]> = img
            .data
            .iter()
            .map(|c| {
                let e = |v: f32| (lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
                [e(c[0]), e(c[1]), e(c[2]), 255]
            })
            .collect();
        let png = lightcraft_codecs::encode_png(
            &lightcraft_codecs::EncodeImage::rgba8(&lightcraft_raster::Rgba8 { width: img.width, height: img.height, data }),
            &Default::default(),
        )
        .unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    };
    save(&soften(&scene, 3), "a_soft.png");
    save(&scene, "b_sharp.png");
    save(&soften(&scene, 6), "c_softer.png");
    save(&lightcraft_scenes::demo_library()[7].render(480, 320), "d_other.png");
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    for (i, n) in ["a_soft.png", "b_sharp.png", "c_softer.png"].iter().enumerate() {
        let id = by_name(&s, n);
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id, captured: Some(format!("2026-05-01T10:00:0{i}")) }).unwrap();
    }
    let other = by_name(&s, "d_other.png");
    s.commit("t", lightcraft_catalog::Op::SetCaptured { id: other, captured: Some("2026-05-01T10:00:04".into()) }).unwrap();
    let r = s.execute("photo.analyze", &json!({"ids": ids, "rejectBelow": 0.0, "pickBest": true})).unwrap();
    assert_eq!(r["groups"], 1, "{r}");
    let a = |s: &Session, n: &str| s.catalog.photo(by_name(s, n)).unwrap().analysis.unwrap();
    let (soft, sharp, softer, odd) = (a(&s, "a_soft.png"), a(&s, "b_sharp.png"), a(&s, "c_softer.png"), a(&s, "d_other.png"));
    eprintln!("sharpness: sharp {} soft {} softer {} other {}", sharp.sharpness, soft.sharpness, softer.sharpness, odd.sharpness);
    assert!(sharp.sharpness > soft.sharpness && soft.sharpness > softer.sharpness);
    assert!(sharp.best && !soft.best && sharp.group.is_some() && sharp.group == softer.group);
    assert!(odd.group.is_none(), "an unrelated photo isn't in the burst");
    assert_eq!(s.catalog.photo(by_name(&s, "b_sharp.png")).unwrap().flag, lightcraft_catalog::Flag::Pick);
    // reject the blurry ones (by score), as a rule too
    let cut = (soft.sharpness + sharp.sharpness) / 2.0;
    s.execute("photo.analyze", &json!({"ids": ids, "rejectBelow": cut})).unwrap();
    assert_eq!(s.catalog.photo(by_name(&s, "c_softer.png")).unwrap().flag, lightcraft_catalog::Flag::Reject);
    s.execute("library.filter", &json!({"ruleSet": {"rules": [{"field": "bestOfGroup", "op": "is", "value": true}]}})).unwrap();
    let vis = s.visible_cloned();
    assert!(vis.contains(&by_name(&s, "b_sharp.png")) && !vis.contains(&by_name(&s, "a_soft.png")) && vis.contains(&other));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Assisted culling: a photo listed twice is analysed once and is not a burst with itself.
#[test]
fn assisted_culling_ignores_repeated_ids() {
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    let r = s.execute("photo.analyze", &json!({"ids": [id.0, id.0]})).unwrap();
    assert_eq!(r["groups"], 0, "a photo listed twice is not a burst of two: {r}");
    assert_eq!(r["photos"].as_array().map(Vec::len), Some(1), "{r}");
    let an = s.catalog.photo(id).unwrap().analysis.unwrap();
    assert!(an.group.is_none() && !an.best, "{an:?}");
}

/// Assisted culling: two look-alike shots one second apart across midnight form a burst at the end of
/// every month, including those with fewer than 31 days.
#[test]
fn assisted_culling_groups_bursts_across_month_end() {
    let dir = temp_dir("cull-month-end");
    for (name, (w, h)) in [("a.png", (480, 320)), ("b.png", (482, 321))] {
        let img = lightcraft_scenes::demo_library()[0].render(w, h);
        let data: Vec<[u8; 4]> = img
            .data
            .iter()
            .map(|c| {
                let e = |v: f32| (lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
                [e(c[0]), e(c[1]), e(c[2]), 255]
            })
            .collect();
        let png = lightcraft_codecs::encode_png(
            &lightcraft_codecs::EncodeImage::rgba8(&lightcraft_raster::Rgba8 { width: img.width, height: img.height, data }),
            &Default::default(),
        )
        .unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    }
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    let (a, b) = (by_name(&s, "a.png"), by_name(&s, "b.png"));
    for (before, after) in [
        ("2026-01-31T23:59:59", "2026-02-01T00:00:00"),
        ("2026-02-28T23:59:59", "2026-03-01T00:00:00"),
        ("2026-04-30T23:59:59", "2026-05-01T00:00:00"),
        ("2026-06-30T23:59:59", "2026-07-01T00:00:00"),
        ("2026-09-30T23:59:59", "2026-10-01T00:00:00"),
        ("2026-11-30T23:59:59", "2026-12-01T00:00:00"),
        ("2026-12-31T23:59:59", "2027-01-01T00:00:00"),
    ] {
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id: a, captured: Some(before.into()) }).unwrap();
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id: b, captured: Some(after.into()) }).unwrap();
        let r = s.execute("photo.analyze", &json!({"ids": ids})).unwrap();
        assert_eq!(r["groups"], 1, "shots 1 s apart ({before} / {after}) must form a burst: {r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Assisted culling: `burstGap` and `similarity` move the burst limits (#2275), and values out of
/// range are refused before anything is measured or stored.
#[test]
fn assisted_culling_burst_limits_are_adjustable() {
    let dir = temp_dir("cull-limits");
    for (name, (w, h)) in [("a.png", (480, 320)), ("b.png", (482, 321))] {
        let img = lightcraft_scenes::demo_library()[0].render(w, h);
        let data: Vec<[u8; 4]> = img
            .data
            .iter()
            .map(|c| {
                let e = |v: f32| (lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
                [e(c[0]), e(c[1]), e(c[2]), 255]
            })
            .collect();
        let png = lightcraft_codecs::encode_png(
            &lightcraft_codecs::EncodeImage::rgba8(&lightcraft_raster::Rgba8 { width: img.width, height: img.height, data }),
            &Default::default(),
        )
        .unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    }
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    let (a, b) = (by_name(&s, "a.png"), by_name(&s, "b.png"));
    s.commit("t", lightcraft_catalog::Op::SetCaptured { id: a, captured: Some("2026-05-01T10:00:00".into()) }).unwrap();
    s.commit("t", lightcraft_catalog::Op::SetCaptured { id: b, captured: Some("2026-05-01T10:00:15".into()) }).unwrap();
    // 15 s apart: past the default 10 s, inside a 20 s gap
    assert_eq!(s.execute("photo.analyze", &json!({"ids": ids})).unwrap()["groups"], 0);
    assert_eq!(s.execute("photo.analyze", &json!({"ids": ids, "burstGap": 20})).unwrap()["groups"], 1);
    // the look-alike pair is a burst at the default similarity, not when it must be identical
    let strict = s.execute("photo.analyze", &json!({"ids": ids, "burstGap": 20, "similarity": 1.0})).unwrap();
    assert_eq!(strict["groups"], 0, "{strict}");
    // bad values change nothing
    let undo_before = s.commits();
    for bad in
        [json!({"burstGap": -1}), json!({"burstGap": 86401}), json!({"burstGap": "10"}), json!({"similarity": 1.5}), json!({"similarity": -0.1})]
    {
        let mut p = bad.clone();
        p["ids"] = json!(ids);
        assert!(s.execute("photo.analyze", &p).is_err(), "{bad} must be refused");
    }
    assert_eq!(s.commits(), undo_before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A box blur of radius `r`: the larger `r`, the lower the focus score.
fn soften(img: &lightcraft_raster::Rgb32f, r: usize) -> lightcraft_raster::Rgb32f {
    let (w, h) = (img.width, img.height);
    let mut out = img.clone();
    for y in 0..h {
        for x in 0..w {
            let (mut acc, mut n) = ([0f32; 3], 0.0);
            for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                    let c = img.data[yy * w + xx];
                    acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
                    n += 1.0;
                }
            }
            out.data[y * w + x] = acc.map(|v| v / n);
        }
    }
    out
}

/// Write a linear image as an sRGB PNG.
fn save_png(img: &lightcraft_raster::Rgb32f, path: &std::path::Path) {
    let data: Vec<[u8; 4]> = img
        .data
        .iter()
        .map(|c| {
            let e = |v: f32| (lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
            [e(c[0]), e(c[1]), e(c[2]), 255]
        })
        .collect();
    let png = lightcraft_codecs::encode_png(
        &lightcraft_codecs::EncodeImage::rgba8(&lightcraft_raster::Rgba8 { width: img.width, height: img.height, data }),
        &Default::default(),
    )
    .unwrap();
    std::fs::write(path, png).unwrap();
}

/// Assisted culling with `stackGroups` (#2277): each burst becomes one collapsed stack with its
/// sharpest photo on top, an unrelated photo stays loose, analysis and stack are one undo step,
/// and a second run neither makes another stack nor splits the existing one.
#[test]
fn assisted_culling_stacks_each_burst_best_on_top() {
    let dir = temp_dir("cull-stack");
    let scene = lightcraft_scenes::demo_library()[0].render(480, 320);
    let save = |img: &lightcraft_raster::Rgb32f, name: &str| save_png(img, &dir.join(name));
    save(&soften(&scene, 3), "a_soft.png");
    save(&scene, "b_sharp.png");
    save(&soften(&scene, 6), "c_softer.png");
    save(&lightcraft_scenes::demo_library()[7].render(480, 320), "d_other.png");
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    for (i, n) in ["a_soft.png", "b_sharp.png", "c_softer.png", "d_other.png"].iter().enumerate() {
        let id = by_name(&s, n);
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id, captured: Some(format!("2026-05-01T10:00:0{i}")) }).unwrap();
    }
    let (soft, sharp, softer, other) =
        (by_name(&s, "a_soft.png"), by_name(&s, "b_sharp.png"), by_name(&s, "c_softer.png"), by_name(&s, "d_other.png"));
    // a photo named twice is measured and stacked once
    let mut twice = ids.clone();
    twice.push(sharp.0);
    s.selection = crate::Selection { ids: vec![soft, sharp, softer, other], active: Some(soft) };
    let r = s.execute("photo.analyze", &json!({"ids": twice, "stackGroups": true})).unwrap();
    assert_eq!((r["stacks"].clone(), r["groups"].clone()), (json!(1), json!(1)), "{r}");
    // the active photo went into the collapsed stack: its top takes over, the loose photo stays selected
    assert_eq!(s.selection.active, Some(sharp));
    assert!(s.selection.ids.contains(&other) && s.selection.ids.contains(&sharp) && !s.selection.ids.contains(&soft), "{:?}", s.selection.ids);
    let st = s.catalog.stack_of(sharp).unwrap().clone();
    assert!(st.collapsed && st.top() == sharp, "the sharpest photo tops the stack");
    let mut members = st.photos.clone();
    members.sort();
    let mut want = vec![soft, sharp, softer];
    want.sort();
    assert_eq!(members, want);
    assert!(s.catalog.stack_of(other).is_none(), "the unrelated photo stays loose");
    assert!(s.catalog.photo(sharp).unwrap().analysis.is_some_and(|a| a.best));
    // one undo step removes the stack and the analysis together
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.stacks().next().is_none());
    assert!(s.catalog.photo(sharp).unwrap().analysis.is_none());
    // without `stackGroups` nothing is stacked
    let r = s.execute("photo.analyze", &json!({"ids": ids})).unwrap();
    assert_eq!(r["stacks"], 0, "{r}");
    assert!(s.catalog.stacks().next().is_none());
    s.execute("photo.analyze", &json!({"ids": ids, "stackGroups": true})).unwrap();
    assert_eq!(s.catalog.stacks().count(), 1);
    // a second run leaves the stack as it is
    let before = s.catalog.stack_of(sharp).unwrap().clone();
    let commits = s.commits();
    let r = s.execute("photo.analyze", &json!({"ids": ids, "stackGroups": true})).unwrap();
    assert_eq!(r["stacks"], 0, "{r}");
    assert_eq!(s.catalog.stacks().count(), 1);
    assert_eq!(s.catalog.stack_of(sharp).unwrap(), &before);
    assert!(s.commits() > commits);
    // a burst partly stacked already: the loose photos are stacked among themselves when two remain
    let mut s2 = Session::new().with_fs();
    s2.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    for (i, n) in ["a_soft.png", "b_sharp.png", "c_softer.png", "d_other.png"].iter().enumerate() {
        let id = by_name(&s2, n);
        s2.commit("t", lightcraft_catalog::Op::SetCaptured { id, captured: Some(format!("2026-05-01T10:00:0{i}")) }).unwrap();
    }
    let (soft, sharp, softer, other) =
        (by_name(&s2, "a_soft.png"), by_name(&s2, "b_sharp.png"), by_name(&s2, "c_softer.png"), by_name(&s2, "d_other.png"));
    let ids: Vec<u64> = [soft, sharp, softer, other].iter().map(|p| p.0).collect();
    s2.execute("stack.group", &json!({"ids": [soft.0, other.0]})).unwrap();
    let r = s2.execute("photo.analyze", &json!({"ids": ids, "stackGroups": true})).unwrap();
    assert_eq!(r["stacks"], 1, "{r}");
    assert!(s2.catalog.stack_of(soft).unwrap().photos.contains(&other), "the existing stack is untouched");
    let st = s2.catalog.stack_of(sharp).unwrap();
    assert!(st.top() == sharp && st.photos.len() == 2 && st.photos.contains(&softer));
    // a non-boolean value is refused before anything changes
    let n = s2.commits();
    assert!(s2.execute("photo.analyze", &json!({"ids": ids, "stackGroups": "yes"})).is_err());
    assert_eq!(s2.commits(), n);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Assisted culling with `stackGroups` (#2277): two bursts make two stacks in one undo step, and a
/// deleted photo is measured but left out of its burst's stack, even when it is the sharpest.
#[test]
fn assisted_culling_stacks_two_bursts_and_leaves_deleted_photos_out() {
    let dir = temp_dir("cull-stack-two");
    let (one, two) = (lightcraft_scenes::demo_library()[0].render(480, 320), lightcraft_scenes::demo_library()[7].render(480, 320));
    let files = [
        ("a_soft.png", soften(&one, 3), "10:00:00"),
        ("b_sharp.png", one.clone(), "10:00:01"),
        ("c_softer.png", soften(&one, 6), "10:00:02"),
        ("d_sharp.png", two.clone(), "10:05:00"),
        ("e_soft.png", soften(&two, 4), "10:05:01"),
    ];
    for (name, img, _) in &files {
        save_png(img, &dir.join(name));
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    for (name, _, at) in &files {
        let id = by_name(&s, name);
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id, captured: Some(format!("2026-05-01T{at}")) }).unwrap();
    }
    let [soft, sharp, softer, d, e] = files.map(|f| by_name(&s, f.0));
    let ids: Vec<u64> = [soft, sharp, softer, d, e].iter().map(|p| p.0).collect();
    s.commit("t", lightcraft_catalog::Op::SetDeleted { id: sharp, deleted: true, deleted_at: None }).unwrap();
    let n = s.commits();
    let r = s.execute("photo.analyze", &json!({"ids": ids, "stackGroups": true})).unwrap();
    assert_eq!((r["groups"].clone(), r["stacks"].clone()), (json!(2), json!(2)), "{r}");
    assert_eq!(s.commits(), n + 1, "analysis and both stacks are one undo step");
    // the deleted photo is measured, but its burst is stacked from the other two
    assert!(s.catalog.photo(sharp).unwrap().analysis.is_some());
    assert!(s.catalog.stack_of(sharp).is_none(), "a deleted photo is never stacked");
    let st = s.catalog.stack_of(soft).unwrap();
    assert!(st.collapsed && st.top() == soft && st.photos.len() == 2 && st.photos.contains(&softer), "{st:?}");
    let st = s.catalog.stack_of(d).unwrap();
    assert!(st.collapsed && st.top() == d && st.photos.len() == 2 && st.photos.contains(&e), "{st:?}");
    // one undo removes both stacks
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.stacks().next().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Find Dust Spots: soft dark spots on a smooth sky are found and healed (one undo step).
#[test]
fn dust_spots_are_found_and_healed() {
    let dir = temp_dir("dust");
    let (w, h) = (900usize, 600usize);
    let spots = [(180.0f32, 140.0f32), (600.0, 300.0)];
    let data: Vec<[u8; 4]> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let mut v = 0.5 + 0.3 * (y / h as f32);
            for (cx, cy) in spots {
                v -= 0.07 * (-((x - cx).powi(2) + (y - cy).powi(2)) / (2.0 * 25.0)).exp();
            }
            let b = (v * 255.0) as u8;
            [b, b, (b as f32 * 1.15).min(255.0) as u8, 255]
        })
        .collect();
    let png = lightcraft_codecs::encode_png(
        &lightcraft_codecs::EncodeImage::rgba8(&lightcraft_raster::Rgba8 { width: w, height: h, data }),
        &Default::default(),
    )
    .unwrap();
    std::fs::write(dir.join("sky.png"), png).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("sky.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let before = s.render_now(id, 900, 600).unwrap().image;
    let r = s.execute("spot.findDust", &json!({})).unwrap();
    assert_eq!(r["added"], 2, "{r}");
    let after = s.render_now(id, 900, 600).unwrap().image;
    let at = |img: &lightcraft_raster::Rgba8, x: usize, y: usize| img.data[y * 900 + x][0] as i32;
    for (cx, cy) in spots {
        assert!(at(&after, cx as usize, cy as usize) > at(&before, cx as usize, cy as usize) + 6, "the spot at {cx},{cy} is lifted");
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.develop_of(id).unwrap().spots.is_empty(), "one undo step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Smart previews can live outside the library: the folder is saved per library, used for
/// building, status and offline rendering, changing it needs an explicit choice for the
/// previews already built, and an unavailable folder is an error (never a silent fallback).
#[test]
fn smart_previews_folder_is_chosen_per_library() {
    let src = temp_dir("smartloc-src");
    let lib = temp_dir("smartloc-lib");
    let away = temp_dir("smartloc-away");
    write_png(&src.join("a.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let loc = s.execute("library.smartPreviewsLocation", &json!({})).unwrap();
    assert_eq!(loc["custom"], false);
    assert_eq!(loc["path"], lib.join("Smart Previews").to_string_lossy().as_ref());
    s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(crate::smart::stats(&lib.join("Smart Previews")).0, 1);
    // A flat proxy from older builds remains discoverable and migrates to the new sharded layout.
    let dir = lib.join("Smart Previews");
    let photo = s.catalog.photo(id).unwrap();
    let shard = crate::smart::sharded_file_path(&dir, photo);
    let flat = dir.join(crate::smart::file_name(photo));
    std::fs::rename(&shard, &flat).unwrap();
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"], true);

    // relative paths and missing drives are refused, and nothing is created on this drive
    assert!(s.execute("library.smartPreviewsLocation", &json!({"path": "rel/dir"})).is_err());
    let gone = away.join("unplugged/previews");
    let err = s.execute("library.smartPreviewsLocation", &json!({"path": gone.to_string_lossy()})).unwrap_err().to_string();
    assert!(err.contains("not available"), "{err}");
    assert!(!away.join("unplugged").exists());
    // the previews already built need an explicit choice
    let to = away.join("proxies");
    let err = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy()})).unwrap_err().to_string();
    assert!(err.contains("existing"), "{err}");
    assert_eq!(s.execute("library.smartPreviewsLocation", &json!({})).unwrap()["custom"], false);

    let r = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": "move"})).unwrap();
    assert_eq!((r["custom"].clone(), r["handled"].clone(), r["count"].clone()), (json!(true), json!(1), json!(1)), "{r}");
    assert_eq!(crate::smart::stats(&lib.join("Smart Previews")).0, 0);
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"], true);

    // The fixture is current. Reopening can test the setting without starting a refresh.
    crate::smart::mark_look_checked(&to).unwrap();
    crate::smart::mark_source_checked(&to).unwrap();
    drop(s); // one session per library (issue #99)
    let mut again = Session::new().with_fs();
    again.open_library(&lib, false).unwrap();
    assert_eq!(again.execute("library.smartPreviewsLocation", &json!({})).unwrap()["path"], to.to_string_lossy().as_ref());

    // offline original: the render comes from the proxy in the chosen folder
    std::fs::rename(&src, src.with_extension("offline")).unwrap();
    again.media.forget(id);
    again.render_now(id, 48, 32).expect("renders from the smart preview in the chosen folder");

    // the chosen drive goes away: building says so and creates nothing on this drive
    let drive = away.join("drive");
    std::fs::create_dir_all(&drive).unwrap();
    let on_drive = drive.join("proxies");
    again.execute("library.smartPreviewsLocation", &json!({"path": on_drive.to_string_lossy(), "existing": "leave"})).unwrap();
    std::fs::remove_dir_all(&drive).unwrap();
    let loc = again.execute("library.smartPreviewsLocation", &json!({})).unwrap();
    assert_eq!(loc["available"], false, "{loc}");
    let err = again.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap_err().to_string();
    assert!(err.contains("not available"), "{err}");
    assert!(!drive.exists());

    // back to the library's own folder, discarding the proxies left in the first chosen folder
    let r = again.execute("library.smartPreviewsLocation", &json!({"reset": true})).unwrap();
    assert_eq!(r["custom"], false, "{r}");
    assert_eq!(r["path"], lib.join("Smart Previews").to_string_lossy().as_ref());
    // (the open library's files are removed below: on Windows an open file cannot be)
    drop(again);
    for d in [&lib, &away, &src.with_extension("offline")] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A library with two smart previews built in its own folder: (session, library, sources, the
/// previews' bytes by photo).
fn library_with_smart_previews(tag: &str) -> (Session, PathBuf, PathBuf, Vec<(PhotoId, Vec<u8>)>) {
    let src = temp_dir(&format!("{tag}-src"));
    let lib = temp_dir(&format!("{tag}-lib"));
    write_png(&src.join("a.png"), 3);
    write_png(&src.join("b.png"), 4);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.smartPreviews", &json!({"ids": s.catalog.photos().map(|p| p.id.0).collect::<Vec<_>>()})).unwrap();
    let held = smart_bytes(&s);
    assert_eq!(held.len(), 2, "two smart previews built");
    (s, lib, src, held)
}

/// The bytes of each photo's smart preview in the folder in use (missing ones left out).
fn smart_bytes(s: &Session) -> Vec<(PhotoId, Vec<u8>)> {
    let dir = s.media.smart_dir.clone().unwrap();
    s.catalog.photos().filter_map(|p| std::fs::read(crate::smart::sharded_file_path(&dir, p)).ok().map(|b| (p.id, b))).collect()
}

/// Choose `path` with `existing` and check that every smart preview is still there unchanged, in the
/// folder now in use, and nothing was counted as moved or deleted.
fn choose_again(s: &mut Session, path: &Path, existing: &str, held: &[(PhotoId, Vec<u8>)]) -> Value {
    let r = s.execute("library.smartPreviewsLocation", &json!({"path": path.to_string_lossy(), "existing": existing})).unwrap();
    assert_eq!(smart_bytes(s), held, "{existing}: every smart preview is kept byte for byte");
    assert_eq!(r["count"], json!(held.len()), "{r}");
    assert_eq!(r["handled"].as_u64().unwrap_or(0), 0, "{existing}: nothing moved or deleted: {r}");
    r
}

/// The smart previews folder in use, chosen again under another name, keeps its previews whatever
/// is chosen for them: the name is saved, nothing is moved or deleted (issue #6896). A `..` spelling
/// works on every system.
#[test]
fn smart_previews_folder_chosen_again_by_another_name_keeps_its_previews() {
    let (mut s, lib, src, held) = library_with_smart_previews("smart-same");
    // the library's own folder by another spelling: that name is saved
    let spelled = lib.join("Smart Previews").join("..").join("Smart Previews");
    for existing in ["move", "discard", "leave"] {
        let r = choose_again(&mut s, &spelled, existing, &held);
        assert_eq!((r["custom"].clone(), r["path"].clone()), (json!(true), json!(spelled.to_string_lossy())), "{r}");
    }
    // a chosen folder, then the same one spelled with `..`: the new name is saved
    let away = temp_dir("smart-same-away");
    let chosen = away.join("proxies");
    s.execute("library.smartPreviewsLocation", &json!({"path": chosen.to_string_lossy(), "existing": "move"})).unwrap();
    assert_eq!(smart_bytes(&s), held);
    std::fs::create_dir_all(away.join("x")).unwrap();
    let other = away.join("x").join("..").join("proxies");
    for existing in ["move", "discard", "leave"] {
        let r = choose_again(&mut s, &other, existing, &held);
        assert_eq!((r["custom"].clone(), r["path"].clone()), (json!(true), json!(other.to_string_lossy())), "{r}");
    }
    drop(s);
    let mut again = Session::new().with_fs();
    again.open_library(&lib, false).unwrap();
    assert_eq!(
        again.execute("library.smartPreviewsLocation", &json!({})).unwrap()["path"],
        other.to_string_lossy().as_ref(),
        "the new name is saved"
    );
    assert_eq!(smart_bytes(&again), held);
    drop(again);
    for d in [&lib, &away, &src] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A smart preview a crash left set aside is one of the folder's previews: changing the folder asks
/// what to do with it even when it is the only one, and Move or Delete leave nothing of it behind,
/// also when a file that is not ours holds its name (review of #6896).
#[test]
fn smart_previews_left_aside_are_counted_and_follow_the_choice() {
    for existing in ["move", "discard"] {
        for taken in [false, true] {
            let tag = format!("smart-aside-{existing}-{taken}");
            let (mut s, lib, src, held) = library_with_smart_previews(&tag);
            let from = s.media.smart_dir.clone().unwrap();
            let (id, bytes) = held[0].clone();
            let name = crate::smart::sharded_file_path(&from, s.catalog.photo(id).unwrap());
            let mut aside = name.clone().into_os_string();
            aside.push(".aside");
            let aside = PathBuf::from(aside);
            std::fs::rename(&name, &aside).unwrap();
            let other = crate::smart::sharded_file_path(&from, s.catalog.photo(held[1].0).unwrap());
            std::fs::remove_file(&other).unwrap();
            if taken {
                std::fs::write(&name, b"theirs").unwrap();
            }
            let away = temp_dir(&format!("{tag}-away"));
            let to = away.join("proxies");
            let err = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy()})).unwrap_err().to_string();
            assert!(err.contains("existing"), "{existing} {taken}: the user is asked: {err}");
            let r = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": existing})).unwrap();
            assert_eq!(r["handled"], json!(1), "{existing} {taken}: {r}");
            assert!(!aside.exists(), "{existing} {taken}: nothing of ours stays set aside in the old folder");
            let moved = std::fs::read(crate::smart::sharded_file_path(&to, s.catalog.photo(id).unwrap())).ok();
            assert_eq!(moved, (existing == "move").then_some(bytes), "{existing} {taken}");
            if taken {
                assert_eq!(std::fs::read(&name).unwrap(), b"theirs", "{existing}: a file that is not ours is kept");
                assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{existing}: and reported: {r}");
            } else {
                assert!(!name.exists(), "{existing}");
            }
            drop(s);
            for d in [&lib, &away, &src] {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }
}

/// A link to the folder in use, a link to the library, and a shard of the new folder linked to one of
/// the folder in use: no smart preview is ever removed as "already at its destination" (issue #6896).
#[cfg(unix)]
#[test]
fn smart_previews_reached_through_a_link_are_never_removed() {
    let (mut s, lib, src, held) = library_with_smart_previews("smart-link");
    let in_use = lib.join("Smart Previews");
    let links = temp_dir("smart-link-links");
    // a link to the library: its `Smart Previews` is the default folder
    let to_lib = links.join("library");
    std::os::unix::fs::symlink(&lib, &to_lib).unwrap();
    for existing in ["move", "discard", "leave"] {
        let via = to_lib.join("Smart Previews");
        let r = choose_again(&mut s, &via, existing, &held);
        assert_eq!((r["custom"].clone(), r["path"].clone()), (json!(true), json!(via.to_string_lossy())), "{r}");
    }
    // a link to a chosen folder in use: chosen by that name
    let real = links.join("real");
    s.execute("library.smartPreviewsLocation", &json!({"path": real.to_string_lossy(), "existing": "move"})).unwrap();
    assert_eq!(smart_bytes(&s), held);
    let to_folder = links.join("previews");
    std::os::unix::fs::symlink(&real, &to_folder).unwrap();
    for existing in ["move", "discard", "leave"] {
        let r = choose_again(&mut s, &to_folder, existing, &held);
        assert_eq!((r["custom"].clone(), r["path"].clone()), (json!(true), json!(to_folder.to_string_lossy())), "{r}");
    }
    s.execute("library.smartPreviewsLocation", &json!({"reset": true, "existing": "move"})).unwrap();
    assert_eq!(smart_bytes(&s), held);

    // a new folder whose shards are links to the shards in use: each preview is its own destination
    for existing in ["discard", "move"] {
        let shared = links.join(format!("shared-{existing}"));
        std::fs::create_dir_all(&shared).unwrap();
        for shard in std::fs::read_dir(&in_use).unwrap().flatten().filter(|e| e.file_type().unwrap().is_dir()) {
            std::os::unix::fs::symlink(shard.path(), shared.join(shard.file_name())).unwrap();
        }
        let r = s.execute("library.smartPreviewsLocation", &json!({"path": shared.to_string_lossy(), "existing": existing})).unwrap();
        assert_eq!(smart_bytes(&s), held, "{existing}: the previews behind the linked shards are kept: {r}");
        assert_eq!(r["handled"], json!(0), "{existing}: a preview that is its own destination is not counted as moved: {r}");
        s.execute("library.smartPreviewsLocation", &json!({"reset": true, "existing": "leave"})).unwrap();
        assert_eq!(smart_bytes(&s), held, "{existing}: still in the library's folder");
    }
    drop(s);
    for d in [&lib, &links, &src] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The library folder itself as the smart previews folder, then Use Library Folder, and a subfolder
/// of the folder in use (also one named like a shard): each change works, and every preview survives.
#[test]
fn smart_previews_folder_nested_with_the_one_in_use_keeps_its_previews() {
    let (mut s, lib, src, held) = library_with_smart_previews("smart-nest");
    let in_use = lib.join("Smart Previews");
    let r = s.execute("library.smartPreviewsLocation", &json!({"path": lib.to_string_lossy(), "existing": "move"})).unwrap();
    assert_eq!(r["custom"], true, "{r}");
    assert_eq!(smart_bytes(&s), held, "the previews moved up to the library folder");
    let r = s.execute("library.smartPreviewsLocation", &json!({"reset": true, "existing": "move"})).unwrap();
    assert_eq!((r["custom"].clone(), r["path"].clone()), (json!(false), json!(in_use.to_string_lossy())), "Use Library Folder works: {r}");
    assert_eq!(smart_bytes(&s), held, "the previews are back in the library's own folder");
    for inner in [in_use.join("sub"), in_use.join("ab")] {
        let r = s.execute("library.smartPreviewsLocation", &json!({"path": inner.to_string_lossy(), "existing": "move"})).unwrap();
        assert_eq!(r["path"], inner.to_string_lossy().as_ref(), "{r}");
        assert_eq!(smart_bytes(&s), held, "{}: the previews moved into the subfolder", inner.display());
        s.execute("library.smartPreviewsLocation", &json!({"reset": true, "existing": "move"})).unwrap();
        assert_eq!(smart_bytes(&s), held, "{}: and back", inner.display());
    }
    drop(s);
    for d in [&lib, &src] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Missing Photos covers library photos only: a small library next to many Local browse
/// records (and a deleted photo) checks — and lists, and counts — the library files alone.
#[test]
fn missing_photos_skip_local_browse_records() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let gone = std::env::temp_dir().join(format!("lc-missing-scope-{}", std::process::id()));
    let mut s = Session::new();
    let mut ops = Vec::new();
    for i in 0..205u64 {
        let path = gone.join(format!("IMG_{i:04}.jpg")).to_string_lossy().to_string();
        let mut p = Photo::new(PhotoId(i + 1), Source::File { path }, &format!("IMG_{i:04}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.local = i >= 5; // 5 library photos, 200 seen while browsing
        p.deleted = i == 4;
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    s.commit("Add", Op::Batch { ops }).unwrap();
    let mut checked = 0;
    let lost = crate::cmd::missing::missing_with(&s.catalog, |_| {
        checked += 1;
        false
    });
    assert_eq!((checked, lost.len()), (4, 4), "only the non-deleted library files are checked");
    assert_eq!(crate::cmd::missing::candidates(&s.catalog).len(), 4, "the sidebar count checks the same files");
    assert_eq!(s.execute("library.missing", &json!({})).unwrap().as_array().map(Vec::len), Some(4));
    s.execute("library.source", &json!({"kind": "missing"})).unwrap();
    assert_eq!(s.visible_cloned().len(), 4, "the view lists what the count counts");
}

/// `library.missing` asks the session's existence check (the one the availability cache and
/// the tests replace), and a sweep on another thread answers what the command does: the same
/// files in the same order, progress on the way, and a stop that leaves the rest unchecked.
#[test]
fn missing_sweep_answers_what_the_command_does_and_can_stop() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut s = Session::new();
    let mut ops = Vec::new();
    for i in 0..200u64 {
        let path = format!("/share/IMG_{i:04}.jpg");
        let p = Photo::new(PhotoId(i + 1), Source::File { path }, &format!("IMG_{i:04}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    s.commit("Add", Op::Batch { ops }).unwrap();
    // the first hundred files are gone
    s.media.availability.set_probe(std::sync::Arc::new(|f| !f.contains("_00")));
    let asked = s.execute("library.missing", &json!({})).unwrap();
    assert_eq!(asked.as_array().map(Vec::len), Some(100), "the command used the session's check: {asked}");

    let files = crate::cmd::missing::checked(&s.catalog);
    assert_eq!(files.len(), 200);
    let reports = AtomicUsize::new(0);
    let probe = s.media.availability.probe();
    let swept = crate::cmd::missing::sweep(
        files.clone(),
        |f| probe(f),
        || false,
        |_| {
            reports.fetch_add(1, Ordering::Relaxed);
        },
    );
    assert_eq!(crate::cmd::missing::missing_json(swept.unwrap()), asked);
    assert!(reports.load(Ordering::Relaxed) >= 2, "progress is reported on the way");

    // stopped after 10 files: nothing is answered, and the rest is not looked at
    let looked = AtomicUsize::new(0);
    let stopped = crate::cmd::missing::sweep(
        files,
        |_| {
            looked.fetch_add(1, Ordering::Relaxed);
            true
        },
        || looked.load(Ordering::Relaxed) >= 10,
        |_| {},
    );
    assert_eq!((stopped, looked.load(Ordering::Relaxed)), (None, 10));
}

/// A stop that arrives while the last file is being checked is honoured: no answer.
#[test]
fn missing_sweep_honours_a_stop_during_the_last_check() {
    use lightcraft_catalog::PhotoId;
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = AtomicBool::new(false);
    let files = vec![(PhotoId(1), "/a".to_string()), (PhotoId(2), "/b".to_string())];
    let swept = crate::cmd::missing::sweep(
        files,
        |f| {
            if f == "/b" {
                stop.store(true, Ordering::Relaxed);
            }
            false
        },
        || stop.load(Ordering::Relaxed),
        |_| {},
    );
    assert_eq!(swept, None);
}

/// `library.browse` follows `library.source`'s rule for the active photo (issue #1447): a library
/// photo the folder doesn't show gives way to the folder's first photo; one it shows stays.
#[test]
fn browsing_a_folder_keeps_or_picks_the_active_photo() {
    let dir = temp_dir("browse-active");
    write_png(&dir.join("a.png"), 1);
    write_png(&dir.join("b.png"), 2);
    let mut s = Session::with_demo().with_fs();
    let library = s.visible_cloned()[0];
    s.execute("library.select", &json!({"ids": [library.0]})).unwrap();
    s.execute("library.browse", &json!({"path": dir.to_string_lossy()})).unwrap();
    let vis = s.visible_cloned();
    assert_eq!(vis.len(), 2);
    assert_eq!(s.selection.active, Some(vis[0]), "the folder's first photo, not {library:?}");
    s.execute("library.select", &json!({"ids": [vis[1].0]})).unwrap();
    s.execute("library.browse", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!(s.selection.active, Some(vis[1]), "a photo the folder shows stays active");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Import a file that is in Recently Deleted (issues #298, #706): by default the photo comes
/// back with its edits; `onDeleted: skip` leaves it there but the report says it is in the trash;
/// `onDeleted: fresh` replaces the trashed record with a new one.
fn trashed_photo(tag: &str) -> (Session, std::path::PathBuf, u64) {
    let src = temp_dir(tag);
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 4})).unwrap();
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    (s, src, id)
}

/// Issue #706: import a photo, delete it, import the same file again. Before, the import skipped
/// it as "already in the library" (a duplicate by path) while the grid showed it deleted, and the
/// user was stuck. Now the photo is restored: it is back in All Photos, with its edits.
#[test]
fn importing_a_deleted_photo_again_brings_it_back() {
    let (mut s, src, id) = trashed_photo("trash-reimport");
    assert_eq!(s.visible_cloned().len(), 0, "deleted: not in All Photos");
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    assert_eq!(ids(&r, "duplicates"), 0, "not reported as a duplicate: {r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.deleted && p.rating == 4, "back with its edits");
    assert_eq!(s.catalog.len(), 1, "no second record");
    assert_eq!(s.visible_cloned(), vec![lightcraft_catalog::PhotoId(id)], "shown again in All Photos");
    // undo puts it back in Recently Deleted
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&src);
}

/// The same sequence with the library on disk and a restart between the delete and the import:
/// the trashed record is read back from the catalog and restored, not refused.
#[test]
fn importing_a_deleted_photo_again_after_reopening_the_library_brings_it_back() {
    let src = temp_dir("trash-reimport-reopen");
    write_png(&src.join("a.png"), 1);
    let lib = src.join("library");
    let id = {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()], "albumName": "Trip"})).unwrap();
        let id = r["imported"][0].as_u64().unwrap();
        s.execute("photo.rate", &json!({"ids": [id], "rating": 2})).unwrap();
        s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
        s.close_library().unwrap();
        id
    };
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted, "deleted state persisted");
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    assert_eq!(ids(&r, "duplicates"), 0, "{r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.deleted && p.rating == 2, "restored with its edits");
    let album = s.catalog.albums().find(|a| a.name == "Trip").unwrap();
    assert_eq!(album.photos, vec![lightcraft_catalog::PhotoId(id)], "still in its album");
    assert_eq!(s.visible_cloned().len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// A deleted photo whose file was moved meanwhile: importing the file from its new place restores
/// the photo and points it at the file (matched by content), instead of bringing back a record
/// whose file is missing.
#[test]
fn importing_a_deleted_photo_from_its_new_place_restores_and_relinks_it() {
    let (mut s, src, id) = trashed_photo("trash-reimport-moved");
    std::fs::create_dir_all(src.join("moved")).unwrap();
    std::fs::rename(src.join("a.png"), src.join("moved/b.png")).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("moved/b.png").to_string_lossy()]})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.deleted && p.rating == 4);
    assert_eq!(p.source, lightcraft_catalog::Source::File { path: src.join("moved/b.png").to_string_lossy().to_string() });
    assert_eq!(p.file_name, "b.png");
    assert_eq!(s.catalog.len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// The new name is a hard link to a different photo. Keep the browsed photo's
/// file to itself even though its pathname differs from the import candidate.
#[cfg(any(unix, windows))]
#[test]
fn restore_does_not_claim_a_hard_link_to_a_browsed_photo() {
    let (mut s, src, id) = trashed_photo("trash-reimport-alias");
    let moved = src.join("moved.png");
    let alias = src.join("alias.png");
    std::fs::rename(src.join("a.png"), &moved).unwrap();
    std::fs::hard_link(&moved, &alias).unwrap();
    let local = crate::import::ImportOptions { local: true, ..Default::default() };
    let browsed = crate::import::import_with(&mut s, &[moved.to_string_lossy().into()], &local).unwrap();
    assert_eq!(browsed.imported.len(), 1);
    let r = s.execute("library.import", &json!({"paths": [alias.to_string_lossy()]})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    assert_eq!(s.catalog.photo(PhotoId(id)).unwrap().file_name, "a.png");
    let _ = std::fs::remove_dir_all(&src);
}

/// Only an import brings a deleted photo back. Looking at its folder in Local, and Auto Import
/// seeing its file again in the watched folder (a copy: the source is not a path the library
/// knows), leave it in Recently Deleted.
#[test]
fn browsing_and_auto_import_never_restore_a_deleted_photo() {
    let (mut s, src, id) = trashed_photo("trash-no-silent-restore");
    let r = s.execute("library.browse", &json!({"path": src.to_string_lossy()})).unwrap();
    assert_eq!(r["new"], 0, "{r}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted, "browsing only looks");
    assert_eq!(s.catalog.len(), 1);
    // auto import in copy mode: the trashed photo's copy is in the library's folder, so the watched
    // folder's file is new by path and a duplicate by content
    let lib = src.join("library");
    let watched = src.join("watched");
    write_png(&watched.join("w.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [watched.join("w.png").to_string_lossy()], "mode": "copy"})).unwrap();
    let copied = r["imported"][0].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [copied]})).unwrap();
    s.execute("library.autoImport", &json!({"folder": watched.to_string_lossy(), "copy": true})).unwrap();
    for _ in 0..3 {
        let r = s.execute("library.autoImportScan", &json!({})).unwrap();
        assert_eq!(r["imported"], json!([]), "{r}");
    }
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(copied)).unwrap().deleted, "still deleted");
    assert_eq!(s.catalog.len(), 1, "no second copy");
    let _ = std::fs::remove_dir_all(&src);
}

/// A photo in the library with a virtual copy: the session, the photo's file, the photo and the copy.
fn photo_with_virtual_copy(dir: &super::TestDir) -> (Session, std::path::PathBuf, PhotoId, PhotoId) {
    let file = dir.join("a.png");
    write_png(&file, 1);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let original = r["imported"][0].as_u64().unwrap();
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original]})).unwrap();
    (s, file, PhotoId(original), PhotoId(r["ids"][0].as_u64().unwrap()))
}

/// While a photo is in the library, a file with its content (or its own file again) is a duplicate of that photo, not of
/// a virtual copy of it, and doesn't bring a deleted virtual copy back (issue #6863).
#[test]
fn a_file_of_a_library_photo_is_its_duplicate_and_not_its_virtual_copys() {
    // (each answer that isn't the photo, so a failure shows all of them)
    let mut wrong = Vec::new();
    for own_file in [true, false] {
        let dir = super::TestDir::new("duplicate-of-original");
        let (mut s, file, original, copy) = photo_with_virtual_copy(&dir);
        let again = if own_file { file.clone() } else { dir.join("b.png") };
        if !own_file {
            std::fs::copy(&file, &again).unwrap();
        }
        let paths = [again.to_string_lossy().into_owned()];
        for deleted in [false, true] {
            if deleted {
                s.execute("photo.delete", &json!({"ids": [copy.0]})).unwrap();
            }
            let case = format!("own file: {own_file}, copy deleted: {deleted}");
            let reviewed = crate::import::scan(&mut s, &paths)[0].existing;
            if reviewed != Some(original.0) {
                wrong.push(format!("review, {case}: {reviewed:?}"));
            }
            for on_deleted in ["skip", "restore"] {
                let r = s.execute("library.import", &json!({"paths": paths, "onDeleted": on_deleted})).unwrap();
                let duplicate = &r["duplicates"][0];
                if duplicate["existing"] != original.0 || !duplicate["existingDeleted"].is_null() || s.catalog.photo(copy).unwrap().deleted != deleted
                {
                    wrong.push(format!("import ({on_deleted}), {case}: duplicates {}, restored {}", r["duplicates"], r["restored"]));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "the photo is 1, its virtual copy 2: {wrong:#?}");
}

/// A separate photo with the same content in Recently Deleted does not win over a virtual copy's original: the file is
/// a duplicate of the library photo, and the deleted one stays deleted.
#[test]
fn a_virtual_copy_stands_in_for_its_original_ahead_of_an_older_deleted_photo_with_the_same_content() {
    let dir = super::TestDir::new("copy-stands-in-for-original");
    let (a, b, c) = (dir.join("a.png"), dir.join("b.png"), dir.join("c.png"));
    write_png(&a, 1);
    std::fs::copy(&a, &b).unwrap();
    std::fs::copy(&a, &c).unwrap();
    let mut s = Session::new().with_fs();
    // (browsing keeps both, as does Add to My Photos)
    let r = s.execute("library.import", &json!({"paths": [a.to_string_lossy(), b.to_string_lossy()], "local": true})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|id| id.as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 2, "{r}");
    s.execute("photo.addToLibrary", &json!({"ids": ids})).unwrap();
    let (original, separate) = (PhotoId(ids[0]), PhotoId(ids[1]));
    s.execute("photo.delete", &json!({"ids": [separate.0]})).unwrap();
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    let paths = [c.to_string_lossy().into_owned()];
    let reviewed = crate::import::scan(&mut s, &paths)[0].existing;
    assert_eq!(reviewed, Some(original.0), "review: the copy is {}, the other photo {}", copy.0, separate.0);
    for on_deleted in ["skip", "restore"] {
        let r = s.execute("library.import", &json!({"paths": paths, "onDeleted": on_deleted})).unwrap();
        assert_eq!(r["duplicates"][0]["existing"], original.0, "{on_deleted}: {r}");
        assert!(r["restored"].as_array().is_none_or(|a| a.is_empty()), "{on_deleted}: {r}");
        assert!(s.catalog.photo(separate).unwrap().deleted, "{on_deleted}: stays in Recently Deleted");
    }
}

/// A virtual copy that is itself still only browsed doesn't take the file of its original, which was added to the
/// library: the file is the original's duplicate, and the copy stays browsed.
#[test]
fn a_browsed_virtual_copy_doesnt_take_the_file_of_its_library_original() {
    let dir = super::TestDir::new("browsed-copy-of-library-photo");
    let file = dir.join("a.png");
    write_png(&file, 1);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()], "local": true})).unwrap();
    let original = PhotoId(r["imported"][0].as_u64().unwrap());
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    assert!(s.catalog.photo(copy).unwrap().local, "the copy is a clone, so it is browsed too");
    s.execute("photo.addToLibrary", &json!({"ids": [original.0]})).unwrap();
    assert!(s.catalog.photo(copy).unwrap().local);
    let paths = [file.to_string_lossy().into_owned()];
    let reviewed = &crate::import::scan(&mut s, &paths)[0];
    assert_eq!((reviewed.existing, reviewed.local), (Some(original.0), false), "review: {reviewed:?}");
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    assert_eq!(r["imported"], json!([]), "{r}");
    assert_eq!(r["duplicates"][0]["existing"], original.0, "{r}");
    assert!(s.catalog.photo(copy).unwrap().local, "the copy is still only browsed");
}

/// The other way round, the photo in Recently Deleted and its virtual copy in the library: a file with its content
/// brings the photo back, and an import that leaves deleted photos alone names the copy, which the library still has.
#[test]
fn a_deleted_original_comes_back_ahead_of_its_live_virtual_copy() {
    let dir = super::TestDir::new("restore-original-of-copy");
    let (mut s, file, original, copy) = photo_with_virtual_copy(&dir);
    s.execute("photo.delete", &json!({"ids": [original.0]})).unwrap();
    let again = dir.join("b.png");
    std::fs::copy(&file, &again).unwrap();
    let r = s.execute("library.import", &json!({"paths": [again.to_string_lossy()], "onDeleted": "skip"})).unwrap();
    assert_eq!(r["duplicates"][0]["existing"], copy.0, "{r}");
    assert!(s.catalog.photo(original).unwrap().deleted, "skip: left in Recently Deleted");
    let r = s.execute("library.import", &json!({"paths": [again.to_string_lossy()], "onDeleted": "restore"})).unwrap();
    assert_eq!(r["restored"], json!([original.0]), "{r}");
    assert!([original, copy].iter().all(|id| !s.catalog.photo(*id).unwrap().deleted));
}

/// `onDeleted: skip` keeps the old behaviour for callers that want it: nothing imported, the
/// duplicate reported with `existingDeleted`.
#[test]
fn duplicate_in_recently_deleted_is_reported_as_such() {
    let (mut s, src, id) = trashed_photo("trash-report");
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "onDeleted": "skip"})).unwrap();
    assert_eq!(ids(&r, "imported"), 0, "{r}");
    assert_eq!(r["duplicates"][0]["existing"], id, "{r}");
    assert_eq!(r["duplicates"][0]["existingDeleted"], true, "{r}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted, "skip: left in the trash");
    let _ = std::fs::remove_dir_all(&src);
}

/// A deleted Duplicate (a photo made by `photo.duplicate`, whose stored hash is its original's plus
/// `:dup<id>`) comes back when its own file is imported, for a DNG as for any other format.
#[test]
fn import_restores_a_deleted_photo_duplicate_from_its_own_file() {
    for dng in [false, true] {
        let dir = super::TestDir::new(&format!("restore-deleted-photo-duplicate-{dng}"));
        let file = dir.join(if dng { "a.dng" } else { "a.png" });
        if dng {
            std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        } else {
            write_png(&file, 3);
        }
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let original = r["imported"][0].as_u64().unwrap();
        let made = s.execute("photo.duplicate", &json!({"ids": [original]})).unwrap();
        let copy = made["ids"][0].as_u64().unwrap();
        s.execute("photo.delete", &json!({"ids": [copy]})).unwrap();
        let copy_path = file_source_path(s.catalog.photo(lightcraft_catalog::PhotoId(copy)).unwrap());
        let r = s.execute("library.import", &json!({"paths": [copy_path], "onDeleted": "restore"})).unwrap();
        assert_eq!(r["restored"], json!([copy]), "{r}");
        assert_eq!((ids(&r, "duplicates"), ids(&r, "failed")), (0, 0), "{r}");
        assert!(!s.catalog.photo(lightcraft_catalog::PhotoId(copy)).unwrap().deleted);

        // A replaced file cannot be taken as evidence for the deleted Duplicate's identity.
        #[cfg(unix)]
        {
            use crate::import::{ImportJob, ImportOptions, commit_prepared};
            s.execute("photo.delete", &json!({"ids": [copy]})).unwrap();
            let opts = ImportOptions::default();
            let mut job = ImportJob::new(&mut s, opts.clone()).unwrap();
            let batch = job.prepare(std::slice::from_ref(&copy_path), &std::sync::atomic::AtomicBool::new(false));
            write_png(Path::new(&copy_path), 8);
            let result = commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
            assert!(result.restored.is_empty() && result.failed.len() == 1, "{result:?}");
            assert!(s.catalog.photo(PhotoId(copy)).unwrap().deleted);
        }
    }
}

/// Reload from Disk of a Duplicate whose file is as it was made: another file with that content is still the original's
/// duplicate. Once the Duplicate's file has another content, a file with that one is the Duplicate's.
#[test]
fn a_reloaded_photo_duplicate_does_not_pass_for_its_original() {
    let dir = super::TestDir::new("reload-photo-duplicate");
    let (file, elsewhere) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&file, 3);
    write_png(&elsewhere, 3);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let original = r["imported"][0].as_u64().unwrap();
    let made = s.execute("photo.duplicate", &json!({"ids": [original]})).unwrap();
    let copy = made["ids"][0].as_u64().unwrap();
    let existing = |s: &mut Session| {
        s.execute("photo.reload", &json!({"ids": [copy]})).unwrap();
        let r = s.execute("library.import", &json!({"paths": [elsewhere.to_string_lossy()]})).unwrap();
        r["duplicates"][0]["existing"].as_u64()
    };
    assert_eq!(existing(&mut s), Some(original));

    write_png(Path::new(&file_source_path(s.catalog.photo(PhotoId(copy)).unwrap())), 8);
    write_png(&elsewhere, 8);
    assert_eq!(existing(&mut s), Some(copy));
}

#[test]
fn restore_refuses_an_unrelated_file_at_the_deleted_path() {
    let (mut s, src, id) = trashed_photo("trash-different-pixels");
    write_png(&src.join("a.png"), 29);
    let scanned = crate::import::scan(&mut s, &[src.join("a.png").to_string_lossy().to_string()]);
    assert!(scanned[0].duplicate.is_none(), "not offered as a restore by path: {scanned:?}");
    assert!(scanned[0].restore_refused.as_deref().is_some_and(|e| e.contains("deleted photo")), "the review says why it is refused: {scanned:?}");
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "restored"), ids(&r, "imported"), ids(&r, "failed")), (0, 0, 1), "{r}");
    assert!(s.catalog.photo(PhotoId(id)).unwrap().deleted);
    assert_eq!(s.catalog.len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_can_restore_a_duplicate_from_recently_deleted() {
    let (mut s, src, id) = trashed_photo("trash-restore");
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "onDeleted": "restore"})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    assert_eq!(ids(&r, "duplicates"), 0, "{r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.deleted && p.rating == 4, "restored with its edits");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_can_replace_a_duplicate_from_recently_deleted() {
    let (mut s, src, id) = trashed_photo("trash-fresh");
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "onDeleted": "fresh"})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    let new = r["imported"][0].as_u64().unwrap();
    assert_ne!(new, id);
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).is_none(), "the trashed record is gone");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(new)).unwrap();
    assert!(!p.deleted && p.rating == 0, "a new photo without the old edits");
    assert_eq!(s.catalog.len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// A trashed photo imported again as a new one owns its stem sidecar: its own old record is not a
/// rival for `a.xmp` (issue #1905's ranking), so the fresh photo reads it.
#[test]
fn a_fresh_reimport_reads_its_own_stem_sidecar() {
    let (mut s, src, id) = trashed_photo("trash-fresh-sidecar");
    std::fs::write(
        src.join("a.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="3"/></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "onDeleted": "fresh"})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    let new = r["imported"][0].as_u64().unwrap();
    assert_ne!(new, id);
    assert_eq!(s.catalog.photo(lightcraft_catalog::PhotoId(new)).unwrap().rating, 3, "the fresh photo reads a.xmp: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn unknown_on_deleted_is_an_error() {
    let mut s = Session::new().with_fs();
    let e = s.execute("library.import", &json!({"paths": [], "onDeleted": "bogus"})).unwrap_err().to_string();
    assert!(e.contains("onDeleted"), "{e}");
}

#[test]
fn empty_recently_deleted_removes_only_trashed_photos() {
    let (mut s, src, id) = trashed_photo("trash-empty");
    write_png(&src.join("b.png"), 2);
    let r = s.execute("library.import", &json!({"paths": [src.join("b.png").to_string_lossy()]})).unwrap();
    let keep = r["imported"][0].as_u64().unwrap();
    let r = s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap();
    assert_eq!(r["deleted"], 1, "{r}");
    assert_eq!(r["filesKept"], 1, "the result says how many files stay on disk: {r}");
    assert!(src.join("a.png").exists(), "the file stays on disk");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).is_none());
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(keep)).is_some());
    // nothing to empty is not an error
    assert_eq!(s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap()["deleted"], 0);
    s.execute("edit.undo", &json!({})).unwrap();
    let _ = std::fs::remove_dir_all(&src);
}

/// Emptying the trash must never offer a surviving photo's source for cleanup (#5525).
#[test]
fn empty_recently_deleted_excludes_files_still_in_use() {
    let src = temp_dir("trash-empty-live-copy");
    write_png(&src.join("a.png"), 1);
    for (delete_original, mixed) in [(true, false), (false, false), (true, true)] {
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [src.join("a.png")]})).unwrap();
        let original = r["imported"][0].as_u64().unwrap();
        s.execute("library.select", &json!({"ids": [original]})).unwrap();
        let r = s.execute("photo.virtualCopy", &json!({"ids": [original]})).unwrap();
        let copy = r["ids"][0].as_u64().unwrap();
        let (trash, keep) = if delete_original { (original, copy) } else { (copy, original) };
        s.execute("photo.delete", &json!({"ids": [trash]})).unwrap();
        let preview = crate::cmd::library::recently_deleted_files(&s.catalog);
        assert_eq!(preview, (vec![lightcraft_catalog::PhotoId(trash)], Vec::<String>::new()));

        // Also exercise a mixed trash where only the second file becomes unused.
        if mixed {
            write_png(&src.join("b.png"), 2);
            let r = s.execute("library.import", &json!({"paths": [src.join("b.png")]})).unwrap();
            s.execute("photo.delete", &json!({"ids": r["imported"]})).unwrap();
        }
        let r = s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap();
        let unused = usize::from(mixed);
        assert_eq!(r, json!({"deleted": 1 + unused, "filesKept": unused, "keptPaths": if mixed { vec![src.join("b.png")] } else { vec![] }}));
        assert!(s.catalog.photo(lightcraft_catalog::PhotoId(keep)).is_some_and(|p| !p.deleted));
    }
    assert!(src.join("a.png").exists());
    let _ = std::fs::remove_dir_all(&src);
}

/// Independent records can refer to the same offline source with different spellings.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn empty_recently_deleted_compares_source_paths() {
    use lightcraft_catalog::{Catalog, Op, Photo, Source};
    let mut catalog = Catalog::new();
    let absolute = std::env::current_dir().unwrap().join("offline/a.nef");
    let paths = [
        ("./offline/a.nef", true),
        (absolute.to_str().unwrap(), false),
        ("offline/b.nef", true),
        ("offline/./b.nef", true),
        ("other/b.nef", false),
        ("offline/c.nef", true),
        ("offline/sub/../c.nef", false),
    ];
    for (i, (path, deleted)) in paths.into_iter().enumerate() {
        let mut p = Photo::new(PhotoId(i as u64 + 1), Source::File { path: path.into() }, "offline", "NEF", 16, 12, "2026-01-01T00:00:00");
        p.deleted = deleted;
        catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let (ids, unused) = crate::cmd::library::recently_deleted_files(&catalog);
    assert_eq!(ids.len(), 4);
    assert_eq!(unused, ["offline/b.nef"], "only offline/b.nef loses its last reference, under its first trashed spelling");
}

/// A virtual copy shares its original's file: trashed together they keep one file, not two.
#[test]
fn empty_recently_deleted_counts_a_shared_file_once() {
    let src = temp_dir("trash-empty-vc");
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("library.select", &json!({"ids": [id]})).unwrap();
    s.execute("photo.virtualCopy", &json!({"ids": [id]})).unwrap();
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    assert_eq!(ids.len(), 2, "the photo and its virtual copy");
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    s.execute("photo.delete", &json!({"ids": ids})).unwrap();
    let r = s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap();
    assert_eq!(r, json!({"deleted": 2, "filesKept": 1, "keptPaths": [src.join("a.png")]}));
    let _ = std::fs::remove_dir_all(&src);
}

/// Two trashed photos that share an album and a two-photo stack: emptying (or permanently
/// deleting) them together must not fail or leave dangling references.
fn two_trashed_in_album_and_stack(tag: &str) -> (Session, std::path::PathBuf, [u64; 2], u64) {
    let src = temp_dir(tag);
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let ids = [r["imported"][0].as_u64().unwrap(), r["imported"][1].as_u64().unwrap()];
    let al = s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": al, "ids": ids})).unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    s.execute("stack.group", &json!({"ids": ids})).unwrap();
    s.execute("photo.delete", &json!({"ids": ids})).unwrap();
    (s, src, ids, al)
}

#[test]
fn emptying_trashed_photos_of_one_album_and_stack_leaves_nothing_dangling() {
    let (mut s, src, ids, al) = two_trashed_in_album_and_stack("trash-empty-refs");
    let r = s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap();
    assert_eq!(r["deleted"], 2, "{r}");
    assert_eq!(s.catalog.len(), 0);
    assert!(s.catalog.album(lightcraft_catalog::AlbumId(al)).unwrap().photos.is_empty(), "album still lists a removed photo");
    assert!(ids.iter().all(|i| s.catalog.stack_of(lightcraft_catalog::PhotoId(*i)).is_none()));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 2, "one undo step brings both back");
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(al)).unwrap().photos.len(), 2);
    assert!(s.catalog.stack_of(lightcraft_catalog::PhotoId(ids[0])).is_none(), "soft-delete already left the stack");
    assert!(s.catalog.photos().all(|p| p.deleted), "back in Recently Deleted");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn deleting_several_photos_permanently_leaves_nothing_dangling() {
    let (mut s, src, ids, al) = two_trashed_in_album_and_stack("trash-perm-refs");
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let files = [src.join("a.png"), src.join("b.png")].map(|path| {
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    });
    let snapshot = s.catalog.to_snapshot();
    s.drain_log();
    s.execute("photo.deletePermanently", &json!({"ids": ids})).unwrap();
    assert!(s.catalog.album(lightcraft_catalog::AlbumId(al)).unwrap().photos.is_empty());
    assert!(ids.iter().all(|i| s.catalog.photo(lightcraft_catalog::PhotoId(*i)).is_none()));
    let removed = s.catalog.to_snapshot();
    let log: String = s.drain_log().iter().map(lightcraft_catalog::Catalog::op_to_log_line).collect();
    let (reopened, _) = lightcraft_catalog::Catalog::from_snapshot_and_log(&snapshot, &log).unwrap();
    assert_eq!(reopened.to_snapshot(), removed);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), snapshot, "one undo restores photos, album and stack");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), removed);
    for (path, bytes) in files {
        assert_eq!(std::fs::read(path).unwrap(), bytes, "permanent deletion only removes catalog records");
    }
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn fresh_import_of_two_trashed_photos_in_one_album_and_stack_works() {
    let (mut s, src, ids, al) = two_trashed_in_album_and_stack("trash-fresh-refs");
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "onDeleted": "fresh"})).unwrap();
    assert_eq!(ids_len(&r), 2, "{r}");
    assert!(s.catalog.album(lightcraft_catalog::AlbumId(al)).unwrap().photos.is_empty());
    assert!(ids.iter().all(|i| s.catalog.photo(lightcraft_catalog::PhotoId(*i)).is_none()));
    let _ = std::fs::remove_dir_all(&src);
}

fn ids_len(r: &Value) -> usize {
    ids(r, "imported")
}

#[test]
fn restore_import_applies_the_album_to_restored_photos() {
    let (mut s, src, ids, _) = trashed_photo_ids("trash-restore-album");
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "onDeleted": "restore", "albumName": "Back"})).unwrap();
    assert_eq!(r["restored"], json!(ids), "{r}");
    let album = r["album"].as_u64().expect("album created for the restored photos");
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

fn trashed_photo_ids(tag: &str) -> (Session, std::path::PathBuf, [u64; 1], u64) {
    let (s, src, id) = trashed_photo(tag);
    (s, src, [id], 0)
}

/// Issue #374: launch arguments never turn into a walk of a whole drive or home folder. An empty
/// argument is ignored; `.`, `..` and (on Windows) `/` are resolved against the working folder a
/// launcher picked, which is often a drive root; a root is replaced by its memory card's DCIM
/// folder or refused, and so is the home folder.
#[test]
fn launch_paths_never_become_a_drive_root_or_the_home_folder() {
    use crate::import::{LaunchPath, launch_path};
    let root = if cfg!(windows) { Path::new("C:\\") } else { Path::new("/") };
    let home = if cfg!(windows) { Path::new("C:\\Users\\me") } else { Path::new("/home/me") };
    let none = |_: &Path| None;
    let refused = |r: Option<LaunchPath>| matches!(r, Some(LaunchPath::Refused { .. }));
    for empty in ["", "  "] {
        assert_eq!(launch_path(empty, Some(root), Some(home), none), None, "{empty:?}");
    }
    // the working folder is the drive root: `.` (and `..`) name the whole drive
    for arg in [".", "..", "./", ".\\..", "/"] {
        let arg = if cfg!(windows) { arg.to_string() } else { arg.replace('\\', "/") };
        assert!(refused(launch_path(&arg, Some(root), Some(home), none)), "{arg:?}");
    }
    assert!(refused(launch_path("..", Some(&home.join("Pictures")), Some(home), none)), "up to the home folder");
    assert!(refused(launch_path(&home.to_string_lossy(), None, Some(home), none)));
    assert!(refused(launch_path(".", None, Some(home), none)), "relative, no working folder");
    // a memory card's root: its camera folder
    let dcim = |r: &Path| Some(r.join("DCIM"));
    assert_eq!(launch_path(".", Some(root), Some(home), dcim), Some(LaunchPath::Import(root.join("DCIM").to_string_lossy().to_string())));
    // ordinary folders and files resolve to absolute paths
    let pics = home.join("Pictures");
    assert_eq!(launch_path("Pictures", Some(home), Some(home), none), Some(LaunchPath::Import(pics.to_string_lossy().to_string())));
    assert_eq!(
        launch_path(&pics.join("a.jpg").to_string_lossy(), None, Some(home), none),
        Some(LaunchPath::Import(pics.join("a.jpg").to_string_lossy().to_string()))
    );
}

/// Issue #374: a folder import is bounded — a tree deeper or larger than the limits is not walked
/// to the end (it stops and says so), and what it found is still returned.
#[test]
fn expand_stops_at_the_walk_limits() {
    let d = temp_dir("bounded");
    let mut deep = d.clone();
    for i in 0..8 {
        deep = deep.join(format!("d{i}"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(format!("p{i}.jpg")), b"x").unwrap();
    }
    let top = [d.to_string_lossy().to_string()];
    let (all, cut) = crate::import::expand_within(&top, None, crate::walk::Limits::default());
    assert_eq!((all.len(), cut), (8, false));
    let (some, cut) = crate::import::expand_within(&top, None, crate::walk::Limits { max_depth: 3, max_entries: 1000 });
    assert_eq!((some.len(), cut), (2, true), "{some:?}");
    let (few, cut) = crate::import::expand_within(&top, None, crate::walk::Limits { max_depth: 32, max_entries: 5 });
    assert!(cut && few.len() < 8, "{few:?}");
    let _ = std::fs::remove_dir_all(&d);
}

/// `levels` folders named `d` nested below `root` (created); the innermost one's path.
fn nested(root: &Path, levels: usize) -> std::path::PathBuf {
    let mut dir = root.to_path_buf();
    for _ in 0..levels {
        dir = dir.join("d");
    }
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Expanding folders reports what the walks left out — files of an unsupported type, a walk that
/// stopped at a bound — and returns the same files as `expand_within`; a file named on its own is
/// attempted whatever its extension and is not counted as unsupported.
#[test]
fn expand_report_counts_what_the_walks_left_out() {
    use crate::import::{expand_report, expand_within};
    let d = temp_dir("expand-report");
    write_png(&d.join("a.png"), 1);
    write_png(&d.join("sub/b.png"), 2);
    std::fs::write(d.join("notes.txt"), "x").unwrap();
    std::fs::write(d.join("sub/readme.md"), "x").unwrap();
    std::fs::write(d.join("sub/.hidden.txt"), "x").unwrap();
    let named = temp_dir("expand-report-named");
    std::fs::write(named.join("odd.dat"), "x").unwrap();
    let paths = [d.to_string_lossy().to_string(), named.join("odd.dat").to_string_lossy().to_string()];
    let limits = crate::walk::Limits::default();

    let e = expand_report(&paths, None, limits);
    assert_eq!(e.files.len(), 3, "both photos and the named file: {:?}", e.files);
    assert_eq!((e.unsupported, e.unreadable, e.truncated), (2, 0, false), "notes.txt and readme.md; the hidden file is not counted: {e:?}");
    assert_eq!(expand_within(&paths, None, limits), (e.files.clone(), false), "expand_within is the same walk");

    // stopping one level down: the second folder is never listed, so its files are not counted
    let e = expand_report(&paths[..1], None, crate::walk::Limits { max_depth: 1, max_entries: 1000 });
    assert_eq!((e.files.len(), e.unsupported, e.truncated), (1, 1, true), "{e:?}");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&named);
}

/// A scan says that its folder walk stopped at the depth limit (there may be more photos), and
/// does not when the tree ends within it.
#[test]
fn scan_with_reports_a_walk_that_stopped_at_a_bound() {
    use crate::import::{ScanInput, ScanProgress, scan_with};
    let scan = |dir: &Path| {
        let mut s = Session::new().with_fs();
        let (input, paths) = ScanInput::new(&mut s, &[dir.to_string_lossy().to_string()]);
        scan_with(input, &paths, &ScanProgress::default())
    };
    // the deepest folder a walk lists is one level above the limit; one more folder is never entered
    let cut = temp_dir("scan-cut");
    write_png(&cut.join("top.png"), 1);
    write_png(&nested(&cut, crate::walk::MAX_DEPTH - 1).join("last.png"), 2);
    nested(&cut, crate::walk::MAX_DEPTH);
    let out = scan(&cut);
    assert_eq!(out.candidates.len(), 2, "what was reached is still returned");
    assert_eq!((out.truncated, out.unreadable, out.unsupported), (true, 0, 0));

    let whole = temp_dir("scan-whole");
    write_png(&whole.join("top.png"), 1);
    write_png(&nested(&whole, crate::walk::MAX_DEPTH - 1).join("last.png"), 2);
    let out = scan(&whole);
    assert_eq!(out.candidates.len(), 2);
    assert_eq!((out.truncated, out.unreadable, out.unsupported), (false, 0, 0));
    let _ = std::fs::remove_dir_all(&cut);
    let _ = std::fs::remove_dir_all(&whole);
}

/// A folder this process is not allowed to list, until it is dropped (Unix: no permissions;
/// Windows: a deny entry for Everyone on listing it).
pub(super) struct Unlistable(std::path::PathBuf);

impl Unlistable {
    /// `None` when the folder can still be listed (the super-user ignores permissions) or the
    /// means to deny it is missing: the test then has nothing to check.
    pub(super) fn new(dir: &Path) -> Option<Unlistable> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o000)).ok()?;
        }
        #[cfg(windows)]
        {
            let denied = std::process::Command::new("icacls").arg(dir).args(["/deny", "*S-1-1-0:(RD)"]).output();
            if !denied.is_ok_and(|o| o.status.success()) {
                return None;
            }
        }
        // from here the folder is restored on drop, whatever the test does
        let guard = Unlistable(dir.to_path_buf());
        std::fs::read_dir(dir).is_err().then_some(guard)
    }
}

impl Drop for Unlistable {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("icacls").arg(&self.0).args(["/remove:d", "*S-1-1-0"]).output();
        }
    }
}

/// A folder the scan can't list is counted — by the scan and by `library.importPreview` — and the
/// photos around it are still found.
#[test]
fn an_unlistable_folder_is_reported_by_the_scan() {
    use crate::import::{ScanInput, ScanProgress, scan_with};
    let src = temp_dir("unlistable");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("locked").join("b.png"), 2);
    let Some(locked) = Unlistable::new(&src.join("locked")) else {
        eprintln!("skipped: this process can still list a folder it was denied");
        let _ = std::fs::remove_dir_all(&src);
        return;
    };
    let mut s = Session::new().with_fs();
    let (input, paths) = ScanInput::new(&mut s, &[src.to_string_lossy().to_string()]);
    let out = scan_with(input, &paths, &ScanProgress::default());
    assert_eq!(out.candidates.len(), 1, "only the photo outside the folder");
    assert_eq!((out.unreadable, out.unsupported, out.truncated), (1, 0, false));
    let r = s.execute("library.importPreview", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((r["scanned"].clone(), r["skipped"].clone()), (json!(1), json!({"unreadable": 1, "unsupported": 0})), "{r}");
    drop(locked);
    let _ = std::fs::remove_dir_all(&src);
}

/// `library.importPreview` reports the walk's diagnostics next to the keys it always returned, and
/// still leaves its probes for the import that follows.
#[test]
fn import_preview_reports_what_the_scan_skipped() {
    let src = temp_dir("preview-diag");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("sub/b.png"), 2);
    std::fs::write(src.join("notes.txt"), b"not a photo").unwrap();
    std::fs::write(src.join("sub/readme.md"), b"x").unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.importPreview", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((r["scanned"].clone(), r["duplicates"].clone()), (json!(2), json!(0)), "{r}");
    assert_eq!(ids(&r, "candidates"), 2, "{r}");
    assert_eq!(r["scanLimited"], false, "{r}");
    assert_eq!(r["skipped"], json!({"unreadable": 0, "unsupported": 2}), "notes.txt and readme.md are reported: {r}");
    for f in [src.join("a.png"), src.join("sub").join("b.png")] {
        let key = f.to_string_lossy().to_string();
        assert!(s.import_probes.contains_key(&key), "the probe of {key} is kept for the import: {:?}", s.import_probes.keys());
    }
    // a second preview reuses them: a file that has not changed is not read again
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (counted, probe) = (reads.clone(), s.media.file_probe.clone().unwrap());
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        probe(path)
    }));
    let again = s.execute("library.importPreview", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(again["scanned"], 2, "{again}");
    assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 0, "the first preview's probes are reused");

    // a file named on its own is tried, not reported as skipped
    let r = s.execute("library.importPreview", &json!({"paths": [src.join("notes.txt").to_string_lossy()]})).unwrap();
    assert_eq!((r["scanned"].clone(), r["skipped"]["unsupported"].clone()), (json!(1), json!(0)), "{r}");

    // a walk that stopped at the depth limit says so
    let deep = temp_dir("preview-deep");
    write_png(&deep.join("top.png"), 3);
    nested(&deep, crate::walk::MAX_DEPTH);
    let r = s.execute("library.importPreview", &json!({"paths": [deep.to_string_lossy()]})).unwrap();
    assert_eq!((r["scanned"].clone(), r["scanLimited"].clone()), (json!(1), json!(true)), "{r}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&deep);
}

/// Issue #4319: `library.import` says what its folder walk left out, as `library.importPreview` does, so a script that
/// imports a folder directly can tell a file that was skipped from one that is missing. A file named on its own is
/// tried (and fails), never counted as skipped; XMP sidecars aren't counted.
#[test]
fn import_reports_what_the_folder_walk_skipped() {
    let src = temp_dir("import-skipped");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("sub/b.png"), 2);
    std::fs::write(src.join("a.xmp"), b"x").unwrap();
    std::fs::write(src.join("notes.txt"), b"not a photo").unwrap();
    std::fs::write(src.join("sub/readme.md"), b"x").unwrap();
    let mut s = Session::new().with_fs();
    let preview = s.execute("library.importPreview", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "add"})).unwrap();
    assert_eq!(ids(&r, "imported"), 2, "{r}");
    assert_eq!(r["skipped"], json!({"unreadable": 0, "unsupported": 2}), "notes.txt and readme.md are reported: {r}");
    assert_eq!(r["skipped"], preview["skipped"], "the import and its preview agree");

    let r = s.execute("library.import", &json!({"paths": [src.join("notes.txt").to_string_lossy()], "mode": "add"})).unwrap();
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "a file named on its own is tried: {r}");
    assert_eq!(r["skipped"], json!({"unreadable": 0, "unsupported": 0}), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

#[cfg(unix)]
#[test]
fn import_and_preview_report_inaccessible_symlink_targets() {
    let src = temp_dir("inaccessible-link");
    write_png(&src.join("a.png"), 1);
    std::os::unix::fs::symlink("loop.png", src.join("loop.png")).unwrap();

    let mut s = Session::new().with_fs();
    let paths = json!({"paths": [src]});
    let preview = s.execute("library.importPreview", &paths).unwrap();
    assert_eq!(preview["scanned"], 2, "the link stays a candidate: {preview}");
    assert_eq!(preview["skipped"], json!({"unreadable": 0, "unsupported": 0, "inaccessible": 1}), "{preview}");
    let report = s.execute("library.import", &paths).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    assert_eq!(report["failed"].as_array().map(Vec::len), Some(1), "the link is reported as failed: {report}");
    assert_eq!(report["skipped"], preview["skipped"], "{report}");
    let _ = std::fs::remove_dir_all(&src);
}

/// XMP sidecars are read with their photos, so they are not "skipped": the expansion, the scan and
/// `library.importPreview` count them (in any letter case, in subfolders too) as nothing, and still
/// count every other file that is not a photo.
#[test]
fn xmp_sidecars_are_not_counted_as_unsupported() {
    use crate::import::{ScanInput, ScanProgress, expand_report, scan_with};
    let mut s = Session::new().with_fs();
    // sidecars beside a photo, a sidecar without one, in any case, one deeper; plus a text file
    let mixed = temp_dir("sidecars-mixed");
    write_png(&mixed.join("a.png"), 1);
    std::fs::write(mixed.join("a.xmp"), b"x").unwrap();
    std::fs::write(mixed.join("b.XMP"), b"x").unwrap();
    std::fs::create_dir_all(mixed.join("sub")).unwrap();
    std::fs::write(mixed.join("sub").join("c.Xmp"), b"x").unwrap();
    std::fs::write(mixed.join("c.txt"), b"x").unwrap();
    // only photos and sidecars
    let tidy = temp_dir("sidecars-only");
    write_png(&tidy.join("a.png"), 2);
    std::fs::write(tidy.join("a.xmp"), b"x").unwrap();
    std::fs::write(tidy.join("b.XMP"), b"x").unwrap();
    for (dir, unsupported) in [(&mixed, 1usize), (&tidy, 0)] {
        let path = dir.to_string_lossy().to_string();
        let e = expand_report(std::slice::from_ref(&path), None, crate::walk::Limits::default());
        assert_eq!((e.files.len(), e.unsupported), (1, unsupported), "expand_report {e:?}");
        let (input, paths) = ScanInput::new(&mut s, std::slice::from_ref(&path));
        let out = scan_with(input, &paths, &ScanProgress::default());
        assert_eq!((out.candidates.len(), out.unsupported), (1, unsupported), "scan_with");
        let r = s.execute("library.importPreview", &json!({"paths": [path]})).unwrap();
        assert_eq!((r["scanned"].clone(), r["skipped"]["unsupported"].clone()), (json!(1), json!(unsupported)), "{r}");
    }
    let _ = std::fs::remove_dir_all(&mixed);
    let _ = std::fs::remove_dir_all(&tidy);
}

/// Raw containers LightCraft cannot decode but shows by their embedded JPEG are picked up from a folder
/// (the extensions are in `import::EXTENSIONS`; the files differ so none is a duplicate) and import as preview only.
#[test]
fn folder_import_picks_up_undecodable_raw_containers_as_preview_only() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("preview-only-exts");
    let px: Vec<u8> = (0..40 * 30).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
    let jpeg = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    // CRW / MRW / X3F: their magic, then the JPEG. IIQ / KDC / MOS / ERF: a TIFF whose IFD0 only points at the JPEG.
    let tiff = {
        let off = 8 + 2 + 24 + 4;
        let mut f = b"II*\0\x08\0\0\0\x02\0".to_vec();
        for (tag, v) in [(513u16, off as u32), (514, jpeg.len() as u32)] {
            f.extend_from_slice(&tag.to_le_bytes());
            f.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(&[0, 0, 0, 0]);
        f.extend_from_slice(&jpeg);
        f
    };
    let with_magic = |magic: &[u8]| [magic, &[0x11u8; 64][..], &jpeg].concat();
    let files: [(&str, Vec<u8>); 7] = [
        ("a.CRW", with_magic(b"II\x1a\0\0\0HEAPCCDR")),
        ("b.mrw", with_magic(b"\0MRM\0\x01\0\0")),
        ("c.x3f", with_magic(b"FOVb\x02\0\x02\0")),
        ("d.iiq", [&tiff[..], b"d"].concat()),
        ("e.kdc", [&tiff[..], b"e"].concat()),
        ("f.mos", [&tiff[..], b"f"].concat()),
        ("g.erf", [&tiff[..], b"g"].concat()),
    ];
    for (name, bytes) in &files {
        std::fs::write(src.join(name), bytes).unwrap();
    }
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 7, "{r}");
    assert_eq!(ids(&r, "imported"), 7, "{r}");
    assert_eq!(ids(&r, "failed"), 0, "{r}");
    assert!(s.catalog.photos().all(|p| p.preview_only.is_some() && p.kind == lightcraft_catalog::MediaKind::Raw && (p.width, p.height) == (40, 30)));
    let _ = std::fs::remove_dir_all(&src);
}

/// RW2 ISO that the raw's short Exif lacks reaches the catalog through import: from the Panasonic IFD0 tag, or
/// from the Exif of its JpgFromRaw, while the raw's own standard Exif keeps precedence. Source bytes stay untouched.
#[test]
fn rw2_iso_imports_from_private_tag_and_embedded_jpeg_exif() {
    let src = temp_dir("rw2-iso");
    let cases = [
        ("private.RW2", rw2_iso_fixture(160, None, None), 160),
        ("preview.RW2", rw2_iso_fixture(160, None, Some(320)), 320),
        ("standard.rw2", rw2_iso_fixture(160, Some(400), Some(320)), 400),
    ];
    for (name, bytes, _) in &cases {
        std::fs::write(src.join(name), bytes).unwrap();
    }

    let mut session = Session::new().with_fs();
    let result = session.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((ids(&result, "imported"), ids(&result, "failed")), (3, 0), "{result}");
    for (name, bytes, iso) in &cases {
        let imported = session.catalog.photos().find(|photo| photo.file_name == *name).and_then(|photo| photo.meta.iso);
        assert_eq!(imported, Some(*iso), "{name}");
        assert_eq!(&std::fs::read(src.join(name)).unwrap(), bytes, "{name} source bytes changed");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Rewrite the JSON header line of the smart preview at `file`.
fn edit_smart_header(file: &Path, edit: impl FnOnce(&mut Value)) {
    let bytes = std::fs::read(file).unwrap();
    let start = b"LCSP1\n".len();
    let nl = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
    let mut head: Value = serde_json::from_slice(&bytes[start..nl]).unwrap();
    edit(&mut head);
    let mut out = bytes[..start].to_vec();
    out.extend_from_slice(head.to_string().as_bytes());
    out.extend_from_slice(&bytes[nl..]);
    std::fs::write(file, out).unwrap();
}

fn smart_header(file: &Path) -> Value {
    let bytes = std::fs::read(file).unwrap();
    let start = b"LCSP1\n".len();
    let nl = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
    serde_json::from_slice(&bytes[start..nl]).unwrap()
}

/// A camera tone curve with a recognisable shape (`k` changes it).
fn test_tone(k: f32) -> lightcraft_pipeline::tone::CameraTone {
    lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.17f32.powi(i as i32);
        [x, 0.95 * (1.0 - (-k * x).exp())]
    }))
    .unwrap()
}

/// `plain`, but reporting `tone` as the camera look the (current) fit gives the file; counts its calls.
fn look_loader(
    plain: crate::media::FileLoader,
    tone: lightcraft_pipeline::tone::CameraTone,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> crate::media::FileLoader {
    std::sync::Arc::new(move |path, max_edge, dcp| {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (img, mut info) = plain(path, max_edge, dcp)?;
        info.camera_tone = Some(tone);
        Ok((img, info))
    })
}

/// The follow-up to the camera tone curve change (#499): a smart preview keeps the look the fit
/// gave it, so one written by an older fit is rebuilt when its original is online, kept while the
/// original is offline, and not rebuilt again once current. Only raws that take the per-file
/// camera look go stale (a PNG's proxy never does), and the opening scan runs once per fit version.
#[test]
fn smart_previews_from_an_older_look_fit_are_refreshed() {
    for format in ["ARW", "DNG"] {
        smart_look_refresh_for(format);
    }
}

fn smart_look_refresh_for(format: &str) {
    let mut case = SmartLookCase::new("refresh", format);
    assert_current_smart_look_is_not_rebuilt(&mut case);
    let (old_bytes, png_bytes) = keep_offline_previews(&mut case);
    refresh_online_previews(&mut case, &old_bytes, &png_bytes);
    let _ = std::fs::remove_dir_all(&case.src);
    let _ = std::fs::remove_dir_all(&case.lib);
}

struct SmartLookCase {
    src: PathBuf,
    lib: PathBuf,
    session: Session,
    id: PhotoId,
    dir: PathBuf,
    file: PathBuf,
    png_file: PathBuf,
    old: lightcraft_pipeline::tone::CameraTone,
    new: lightcraft_pipeline::tone::CameraTone,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    plain_loader: crate::media::FileLoader,
}

impl SmartLookCase {
    /// (`tag` keeps the folders of tests that run at the same time apart)
    fn new(tag: &str, format: &str) -> Self {
        let src = temp_dir(&format!("smartlook-src-{tag}-{format}"));
        let lib = temp_dir(&format!("smartlook-lib-{tag}-{format}"));
        std::fs::write(src.join("a.dng"), crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        write_png(&src.join("b.png"), 9);
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        session.execute("library.import", &json!({"paths": [src.join("a.dng").to_string_lossy(), src.join("b.png").to_string_lossy()]})).unwrap();
        let find = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
        let (id, png_id) = (find(&session, "a.dng"), find(&session, "b.png"));
        // `a` stands for a raw that takes the per-file camera look (the test loader decodes its pixels)
        let mut raw = (**session.catalog.photo(id).unwrap()).clone();
        raw.format = format.into();
        raw.kind = lightcraft_catalog::MediaKind::Raw;
        session.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
        session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        assert_eq!(session.catalog.photo(id).unwrap().relative_wb(), format == "ARW");
        assert!(!session.catalog.photo(png_id).unwrap().relative_wb());
        session.execute("library.select", &json!({"ids": [id.0, png_id.0], "active": id.0})).unwrap();
        let dir = session.media.smart_dir.clone().unwrap();
        let file = crate::smart::sharded_file_path(&dir, session.catalog.photo(id).unwrap());
        let png_file = crate::smart::sharded_file_path(&dir, session.catalog.photo(png_id).unwrap());
        let (old, new) = (test_tone(1.5), test_tone(3.5));
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let plain_loader = session.media.file_loader.clone().unwrap();
        session.media.file_loader = Some(look_loader(plain_loader.clone(), old, calls.clone()));
        Self { src, lib, session, id, dir, file, png_file, old, new, calls, plain_loader }
    }
}

fn assert_current_smart_look_is_not_rebuilt(case: &mut SmartLookCase) {
    let r = case.session.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64()), (Some(2), Some(0)), "{r}");
    assert_eq!(smart_header(&case.file)["look_version"], json!(crate::camera_preview::LOOK_VERSION), "the writer stamps the fit version");
    assert!(!crate::smart::is_stale(&case.file));

    // current header: kept as it is, the original is not even read
    let before = std::fs::read(&case.file).unwrap();
    case.calls.store(0, std::sync::atomic::Ordering::SeqCst);
    case.session.media.file_loader = Some(look_loader(case.plain_loader.clone(), case.new, case.calls.clone()));
    let r = case.session.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64()), (Some(2), Some(0)), "{r}");
    assert_eq!(std::fs::read(&case.file).unwrap(), before, "a current proxy is not rebuilt");
    assert_eq!(case.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

fn keep_offline_previews(case: &mut SmartLookCase) -> (Vec<u8>, Vec<u8>) {
    // old headers (no field), originals offline: kept unchanged, and still marked stale
    for f in [&case.file, &case.png_file] {
        edit_smart_header(f, |h| {
            h.as_object_mut().unwrap().remove("look_version");
        });
    }
    assert!(crate::smart::is_stale(&case.file), "no field = version 0");
    let old_bytes = std::fs::read(&case.file).unwrap();
    let png_bytes = std::fs::read(&case.png_file).unwrap();
    std::fs::rename(&case.src, case.src.with_extension("offline")).unwrap();
    case.session.media.forget(case.id);
    let r = case.session.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64(), r["staleKept"].as_u64()), (Some(2), Some(0), Some(1)), "{r}");
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(std::fs::read(&case.file).unwrap(), old_bytes, "offline: the stored preview and curve are untouched");
    assert!(crate::smart::is_stale(&case.file), "and it stays marked for the next time");
    assert_eq!(crate::smart::decode(&old_bytes).unwrap().1, Some(case.old), "the old look is still there");
    // ... and the opening refresh keeps it too, then marks the folder checked
    assert!(!crate::smart::look_checked(&case.dir));
    crate::cmd::previews::refresh_stale_smart_previews(&mut case.session).unwrap().join().unwrap();
    assert_eq!(std::fs::read(&case.file).unwrap(), old_bytes);
    assert!(crate::smart::look_checked(&case.dir));
    (old_bytes, png_bytes)
}

fn refresh_online_previews(case: &mut SmartLookCase, old_bytes: &[u8], png_bytes: &[u8]) {
    // the original comes back: the scan has run at this version, so the next opening leaves it;
    // Build Smart Previews rebuilds it with the current look
    std::fs::rename(case.src.with_extension("offline"), &case.src).unwrap();
    case.calls.store(0, std::sync::atomic::Ordering::SeqCst);
    assert!(crate::cmd::previews::refresh_stale_smart_previews(&mut case.session).is_none(), "checked once per version");
    assert_eq!(std::fs::read(&case.file).unwrap(), old_bytes);
    let r = case.session.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["refreshed"].as_u64(), case.calls.load(std::sync::atomic::Ordering::SeqCst)), (Some(1), 1), "{r}");
    assert_eq!(smart_header(&case.file)["look_version"], json!(crate::camera_preview::LOOK_VERSION));
    assert_eq!(crate::smart::decode(&std::fs::read(&case.file).unwrap()).unwrap().1, Some(case.new), "rebuilt with the current look");
    assert!(!crate::smart::is_stale(&case.file));
    assert_eq!(std::fs::read(&case.png_file).unwrap(), png_bytes, "a PNG's proxy is never rebuilt for the look");

    // a folder checked at an older version (or not at all) is scanned once at the next opening
    edit_smart_header(&case.file, |h| h["look_version"] = json!(0));
    std::fs::write(case.dir.join("look-version"), b"0\n").unwrap();
    assert!(!crate::smart::look_checked(&case.dir));
    case.session.media.forget(case.id);
    case.calls.store(0, std::sync::atomic::Ordering::SeqCst);
    crate::cmd::previews::refresh_stale_smart_previews(&mut case.session).unwrap().join().unwrap();
    assert_eq!(case.calls.load(std::sync::atomic::Ordering::SeqCst), 1, "only the raw's original is read");
    assert!(!crate::smart::is_stale(&case.file));
    assert_eq!(std::fs::read(&case.png_file).unwrap(), png_bytes);
    assert!(crate::smart::look_checked(&case.dir));
    // once only
    let rebuilt = std::fs::read(&case.file).unwrap();
    assert!(crate::cmd::previews::refresh_stale_smart_previews(&mut case.session).is_none());
    let r = case.session.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["refreshed"].as_u64(), case.calls.load(std::sync::atomic::Ordering::SeqCst)), (Some(0), 1), "{r}");
    assert_eq!(std::fs::read(&case.file).unwrap(), rebuilt);

    // Build Smart Previews refreshes a stale one the same way
    edit_smart_header(&case.file, |h| h["look_version"] = json!(0));
    case.session.media.file_loader = Some(case.plain_loader.clone());
    let r = case.session.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["refreshed"], 1, "{r}");
    assert_eq!(crate::smart::decode(&std::fs::read(&case.file).unwrap()).unwrap().1, None, "this fit gives no curve: none is kept");
}

/// Issue #7148: the refresh when a library opens leaves an original that is only in the cloud alone, since reading it
/// downloads it. Build Smart Previews, which the user asks for, reads it.
#[test]
fn the_opening_refresh_does_not_read_an_online_only_original() {
    use std::sync::atomic::Ordering;
    let mut case = SmartLookCase::new("online-only", "ARW");
    case.session.execute("library.smartPreviews", &json!({})).unwrap();
    // (a damaged preview is rebuilt by the refresh too, when its original is here)
    for damaged in [false, true] {
        if damaged {
            std::fs::write(&case.file, b"cut short").unwrap();
        } else {
            edit_smart_header(&case.file, |h| h["look_version"] = json!(0));
        }
        std::fs::write(case.dir.join("look-version"), b"0\n").unwrap();
        let kept = std::fs::read(&case.file).unwrap();
        for online_only in [true, false] {
            case.session.media.online_only = if online_only { |p| p.ends_with("a.dng") } else { |_| false };
            case.session.media.forget(case.id);
            case.calls.store(0, Ordering::SeqCst);
            std::fs::write(case.dir.join("look-version"), b"0\n").unwrap();
            crate::cmd::previews::refresh_stale_smart_previews(&mut case.session).unwrap().join().unwrap();
            assert_eq!(case.calls.load(Ordering::SeqCst), usize::from(!online_only), "damaged: {damaged}");
            assert_eq!(std::fs::read(&case.file).unwrap() == kept, online_only, "damaged: {damaged}");
        }
    }
    edit_smart_header(&case.file, |h| h["look_version"] = json!(0));
    case.session.media.online_only = |_| true;
    case.session.media.forget(case.id);
    case.calls.store(0, Ordering::SeqCst);
    let r = case.session.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["refreshed"].as_u64(), case.calls.load(Ordering::SeqCst)), (Some(1), 1), "{r}");
    let _ = std::fs::remove_dir_all(&case.src);
    let _ = std::fs::remove_dir_all(&case.lib);
}

/// Issue #1534 (review): a proxy's encoding version is migrated independently of the per-file
/// camera look. A DNG keeps an absolute white balance, so it never takes that look; at head its
/// existing proxy was kept at an older encoding even with its original online, so the decoder
/// facts the newer encoding carries never reached it through a normal rebuild.
#[test]
fn a_proxy_with_an_older_encoding_is_refreshed_without_the_camera_look() {
    let src = temp_dir("smartenc-src");
    let lib = temp_dir("smartenc-lib");
    write_png(&src.join("a.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // the test loader decodes the catalogue photo's "DNG" pixels
    let pixels = lightcraft_raster::Rgb32f::from_fn(48, 32, |x, y| [0.02 + (x % 9) as f32 * 0.05, 0.03 + (y % 7) as f32 * 0.04, 0.06]);
    let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 6.0, ..Default::default() };
    let (p, i) = (pixels.clone(), info.clone());
    s.media.file_loader = Some(std::sync::Arc::new(move |_path, _max_edge, _| Ok((p.clone(), i.clone()))));
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let mut raw = (**s.catalog.photo(id).unwrap()).clone();
    raw.format = "DNG".into();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    assert!(s.catalog.photo(id).unwrap().develops_raw() && !s.catalog.photo(id).unwrap().fitted_look(), "a DNG does not take the camera look");
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let dir = s.media.smart_dir.clone().unwrap();
    let file = crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap());
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!(smart_header(&file)["enc"], json!(crate::smart::ENCODE_VERSION));

    // the latest encoding only adds facts for a camera with measured looks, which a DNG never has: its proxy from the
    // encoding before that is still current and is kept
    edit_smart_header(&file, |h| h["enc"] = json!(crate::smart::ENCODE_VERSION_PLAIN));
    let kept_bytes = std::fs::read(&file).unwrap();
    assert!(!crate::smart::is_stale_for(&file, false, false), "the previous encoding is current for a photo without measured looks");
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), kept_bytes, "the proxy was kept");

    // an existing proxy from an encoding older than every photo needs, its original online: the migration must reach
    // it through a normal rebuild even though the photo never takes the camera look
    edit_smart_header(&file, |h| h["enc"] = json!(crate::smart::ENCODE_VERSION_PLAIN - 1));
    let stale_bytes = std::fs::read(&file).unwrap();
    assert!(crate::smart::is_stale_for(&file, false, false), "the older encoding is stale even without the camera look");
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64(), r["staleKept"].as_u64()), (Some(1), Some(1), Some(0)), "{r}");
    assert_eq!(smart_header(&file)["enc"], json!(crate::smart::ENCODE_VERSION), "migrated to the current encoding");
    assert!(!crate::smart::is_stale_for(&file, false, false));
    assert_ne!(std::fs::read(&file).unwrap(), stale_bytes, "the proxy was rebuilt");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #1534 (review): a cached proxy source is not the original. After an offline edit rendered
/// from a stale proxy, Build Smart Previews read that cached source back and refreshed the proxy
/// from itself, stamping its older look as current. A stale refresh reads the original only, so an
/// offline original leaves the stored look — and the bytes — as they are.
#[test]
fn a_stale_refresh_never_rebuilds_a_proxy_from_itself() {
    let src = temp_dir("smartself-src");
    let lib = temp_dir("smartself-lib");
    write_png(&src.join("a.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let pixels = lightcraft_raster::Rgb32f::from_fn(48, 32, |x, y| [0.02 + (x % 9) as f32 * 0.05, 0.03 + (y % 7) as f32 * 0.04, 0.06]);
    let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 6.0, ..Default::default() };
    let (p, i) = (pixels.clone(), info.clone());
    s.media.file_loader = Some(std::sync::Arc::new(move |path, _max_edge, _| {
        // Like the production loader, this fixture cannot decode an offline original.
        if !std::path::Path::new(path).is_file() {
            return Err("original is offline".into());
        }
        Ok((p.clone(), i.clone()))
    }));
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    // a raw that takes the per-file camera look, so an older fit makes its proxy stale
    let mut raw = (**s.catalog.photo(id).unwrap()).clone();
    raw.format = "ARW".into();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    assert!(s.catalog.photo(id).unwrap().fitted_look());
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let dir = s.media.smart_dir.clone().unwrap();
    let file = crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap());
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["built"], 1, "{r}");
    edit_smart_header(&file, |h| h["look_version"] = json!(0));
    let stale_bytes = std::fs::read(&file).unwrap();
    assert!(crate::smart::is_stale(&file), "the stored look is behind this build's fit");

    // the original goes offline, then a preview-size render loads the proxy into the source cache
    std::fs::rename(&src, src.with_extension("offline")).unwrap();
    s.media.forget(id);
    let _ = s.render_now(id, 600, 600).expect("renders from the smart preview");

    // Build Smart Previews must not take that cached proxy for the original: it can't refresh a
    // stale proxy from itself
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["refreshed"].as_u64(), r["staleKept"].as_u64()), (Some(0), Some(1)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), stale_bytes, "the offline proxy is preserved");
    assert!(crate::smart::is_stale(&file), "still stale: the original was not read");
    let _ = std::fs::remove_dir_all(src.with_extension("offline"));
    let _ = std::fs::remove_dir_all(&lib);
}

/// Review of #1328: a raw's smart preview holds the source its decode made, and a raw too small to bin at preview size
/// is demosaiced for it, so a change to the raw decode (`smart::SOURCE_VERSION`) puts it out of date like a change to
/// the camera-look fit does. Every raw developed from its sensor data goes stale for it, with or without a fitted
/// look (a DNG has its own colour matrices); a PNG's proxy never does; the opening scan runs once per version.
#[test]
fn smart_previews_of_raws_from_an_older_decode_are_refreshed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut fixture = SmartFixture::new("smartsource");
    let s = &mut fixture.s;
    let dir = &fixture.dir;
    let [arw, dng, png] = fixture.ids;
    let [arw_file, dng_file, png_file] = &fixture.files;
    let photo = |id| s.catalog.photo(id).unwrap();
    assert!(photo(arw).fitted_look() && !photo(dng).fitted_look() && photo(dng).develops_raw() && !photo(png).develops_raw());
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let plain = s.media.file_loader.clone().unwrap();
    s.media.file_loader = Some(look_loader(plain, test_tone(1.5), calls.clone()));
    for f in [arw_file, dng_file, png_file] {
        assert_eq!(smart_header(f)["source_version"], json!(crate::smart::SOURCE_VERSION), "the writer stamps the decode version");
        assert!(!crate::smart::source_stale(f));
    }

    // proxies from before the field: the raws' are rebuilt from their originals, the PNG's is left as it is
    for f in [arw_file, dng_file, png_file] {
        edit_smart_header(f, |h| {
            h.as_object_mut().unwrap().remove("source_version");
        });
        assert!(crate::smart::source_stale(f), "no field = version 0");
        assert!(!crate::smart::is_stale(f), "the look is current");
    }
    let png_bytes = std::fs::read(png_file).unwrap();
    for id in [arw, dng, png] {
        s.media.forget(id);
    }
    calls.store(0, Ordering::SeqCst);
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64()), (Some(3), Some(2)), "{r}");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "only the raws' originals are read");
    assert!(!crate::smart::source_stale(arw_file) && !crate::smart::source_stale(dng_file));
    assert!(std::fs::read(png_file).unwrap() == png_bytes, "a PNG's proxy is never rebuilt for the raw decode");

    // the opening scan: a folder not checked at this decode version looks at the raws once, whatever their look
    for f in [arw_file, dng_file] {
        edit_smart_header(f, |h| h["source_version"] = json!(0));
    }
    crate::smart::mark_look_checked(dir).unwrap();
    std::fs::write(dir.join("source-version"), format!("{}\n", crate::smart::SOURCE_VERSION)).unwrap();
    assert!(!crate::smart::source_checked(dir), "a pre-migration folder still needs the ORF layout check");
    std::fs::write(dir.join("source-version"), b"0\n").unwrap();
    assert!(crate::smart::look_checked(dir) && !crate::smart::source_checked(dir));
    for id in [arw, dng, png] {
        s.media.forget(id);
    }
    calls.store(0, Ordering::SeqCst);
    crate::cmd::previews::refresh_stale_smart_previews(s).unwrap().join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the two raws");
    assert!(!crate::smart::source_stale(arw_file) && !crate::smart::source_stale(dng_file));
    assert!(std::fs::read(png_file).unwrap() == png_bytes);
    assert!(crate::smart::source_checked(dir) && crate::smart::look_checked(dir));
    assert!(crate::cmd::previews::refresh_stale_smart_previews(s).is_none(), "once per version");
}

/// Opening refresh used `origin_ref`, which hard-codes `outliers: false`. A raw with Remove Hot
/// Pixels on would then get a proxy without the correction, stamped current. The refresh now
/// carries the photo's setting.
#[test]
fn refresh_of_a_raw_with_remove_hot_pixels_on_keeps_the_correction() {
    use std::sync::{Arc, Mutex};
    let storage = super::TestDir::new("smarthot");
    let raw_path = storage.join("a.dng");
    std::fs::write(&raw_path, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(storage.join("lib"), false).unwrap();
    s.execute("library.import", &json!({"paths": [raw_path.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let mut raw = (**s.catalog.photo(id).unwrap()).clone();
    let mut develop = (*raw.develop).clone();
    develop.detail.nr_outliers = true;
    raw.develop = std::sync::Arc::new(develop);
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    assert!(s.catalog.photo(id).unwrap().develop.removes_hot_pixels());
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let dir = s.media.smart_dir.clone().unwrap();
    let file = crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap());
    let log = Arc::new(Mutex::new(Vec::<bool>::new()));
    let inner = s.media.file_loader.clone().unwrap();
    let recorded = log.clone();
    s.media.file_loader = Some(Arc::new(move |path, max_edge, with| {
        recorded.lock().unwrap().push(with.outliers);
        inner(path, max_edge, with)
    }));
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["built"], 1, "{r}");
    edit_smart_header(&file, |h| h["source_version"] = json!(0));
    crate::smart::mark_look_checked(&dir).unwrap();
    std::fs::write(dir.join("source-version"), b"0\n").unwrap();
    log.lock().unwrap().clear();
    crate::cmd::previews::refresh_stale_smart_previews(&mut s).unwrap().join().unwrap();
    let seen = log.lock().unwrap().clone();
    assert!(!seen.is_empty(), "the original was read");
    assert!(seen.iter().all(|&o| o), "refresh decoded with Remove Hot Pixels on: {seen:?}");
    assert!(!crate::smart::source_stale(&file));
}

/// Build Smart Previews used to take a cached proxy source (no camera profile) as a profile match
/// even after the original's drive came back, then drop it in `original_only` and keep the stale
/// proxy. The cached proxy only stands in while the original is offline.
#[test]
fn build_smart_previews_refreshes_a_stale_proxy_once_the_original_is_back() {
    let src = temp_dir("smartdrive-src");
    let lib = temp_dir("smartdrive-lib");
    write_png(&src.join("a.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let pixels = lightcraft_raster::Rgb32f::from_fn(48, 32, |x, y| [0.02 + (x % 9) as f32 * 0.05, 0.03 + (y % 7) as f32 * 0.04, 0.06]);
    let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 6.0, ..Default::default() };
    let (p, i) = (pixels.clone(), info.clone());
    s.media.file_loader = Some(std::sync::Arc::new(move |_path, _max_edge, _| Ok((p.clone(), i.clone()))));
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let mut raw = (**s.catalog.photo(id).unwrap()).clone();
    raw.format = "ARW".into();
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let dir = s.media.smart_dir.clone().unwrap();
    let file = crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap());
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["built"], 1, "{r}");
    edit_smart_header(&file, |h| h["look_version"] = json!(0));
    let stale_bytes = std::fs::read(&file).unwrap();
    assert!(crate::smart::is_stale(&file));

    // view while the original is offline, so the proxy is decoded into the source cache
    std::fs::rename(&src, src.with_extension("offline")).unwrap();
    s.media.forget(id);
    let _ = s.render_now(id, 600, 600).expect("renders from the smart preview");

    // the drive comes back in the same session; do not forget the cached proxy source
    std::fs::rename(src.with_extension("offline"), &src).unwrap();
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["refreshed"].as_u64(), r["staleKept"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_ne!(std::fs::read(&file).unwrap(), stale_bytes, "the proxy was rebuilt from the original");
    assert!(!crate::smart::is_stale(&file));
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Two synthetic raws (one with a fitted look) and a PNG with current smart previews.
struct SmartFixture {
    s: Session,
    _storage: super::TestDir,
    dir: PathBuf,
    files: [PathBuf; 3],
    ids: [PhotoId; 3],
}

impl SmartFixture {
    fn new(tag: &str) -> SmartFixture {
        let storage = super::TestDir::new(tag);
        let src = storage.join("src");
        std::fs::create_dir(&src).unwrap();
        for name in ["a.dng", "b.dng"] {
            let metadata = lightcraft_meta::Metadata { model: Some(name.into()), ..Default::default() };
            std::fs::write(src.join(name), crate::tests_xmp::synthetic_dng_with(None, metadata)).unwrap();
        }
        write_png(&src.join("c.png"), 5);
        let mut s = Session::new().with_fs();
        s.open_library(storage.join("lib"), false).unwrap();
        let names = ["a.dng", "b.dng", "c.png"];
        let paths = names.map(|name| src.join(name).to_string_lossy().into_owned());
        s.execute("library.import", &json!({ "paths": paths })).unwrap();
        let ids = names.map(|name| s.catalog.photos().find(|p| p.file_name == name).unwrap().id);
        // Treat the first raw as a fitted-look format while decoding real sensor pixels from its DNG.
        let id = ids[0];
        let mut raw = (**s.catalog.photo(id).unwrap()).clone();
        raw.format = "ARW".into();
        s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0, ids[2].0], "active": ids[0].0})).unwrap();
        let dir = s.media.smart_dir.clone().unwrap();
        let files = ids.map(|id| crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap()));
        let r = s.execute("library.smartPreviews", &json!({})).unwrap();
        assert_eq!((r["built"].as_u64(), r["refreshed"].as_u64()), (Some(3), Some(0)), "{r}");
        SmartFixture { s, _storage: storage, dir, files, ids }
    }
}

/// Round 2 review of #1328: a proxy written by a newer build in either version (the camera-look fit or the raw decode)
/// is never rewritten here, even when the other version is older, by Build Smart Previews or by the opening scan;
/// and the folder's markers never go back.
#[test]
fn smart_previews_from_a_newer_build_are_never_downgraded() {
    let mut f = SmartFixture::new("smartnewer");
    let (look, source) = (u64::from(crate::camera_preview::LOOK_VERSION), u64::from(crate::smart::SOURCE_VERSION));
    for (l, s) in [(look + 1, 0), (look.saturating_sub(1), source + 1), (look + 1, source + 1)] {
        for file in &f.files[..2] {
            edit_smart_header(file, |h| {
                h["look_version"] = json!(l);
                h["source_version"] = json!(s);
            });
        }
        let before: Vec<Vec<u8>> = f.files[..2].iter().map(|file| std::fs::read(file).unwrap()).collect();
        let r = f.s.execute("library.smartPreviews", &json!({})).unwrap();
        assert_eq!(r["refreshed"], 0, "({l}, {s}): {r}");
        std::fs::write(f.dir.join("look-version"), b"0\n").unwrap();
        std::fs::write(f.dir.join("source-version"), b"0\n").unwrap();
        crate::cmd::previews::refresh_stale_smart_previews(&mut f.s).unwrap().join().unwrap();
        let after: Vec<Vec<u8>> = f.files[..2].iter().map(|file| std::fs::read(file).unwrap()).collect();
        assert!(before == after, "({l}, {s}) rewritten");
    }
    // a Compact proxy from a newer encoding (#850's `enc`), its look and decode current, stays too
    let enc = crate::smart::ENCODE_VERSION;
    for file in &f.files[..2] {
        edit_smart_header(file, |h| {
            h["look_version"] = json!(look);
            h["source_version"] = json!(source);
            h["enc"] = json!(enc + 1);
        });
    }
    let before: Vec<Vec<u8>> = f.files[..2].iter().map(|file| std::fs::read(file).unwrap()).collect();
    let r = f.s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["refreshed"], 0, "enc {}: {r}", enc + 1);
    std::fs::write(f.dir.join("look-version"), b"0 0\n").unwrap();
    crate::cmd::previews::refresh_stale_smart_previews(&mut f.s).unwrap().join().unwrap();
    let after: Vec<Vec<u8>> = f.files[..2].iter().map(|file| std::fs::read(file).unwrap()).collect();
    assert!(before == after, "enc {} rewritten", enc + 1);
    // markers from a newer build stay as they are, version by version
    std::fs::write(f.dir.join("look-version"), b"99 97\n").unwrap();
    std::fs::write(f.dir.join("source-version"), b"98\n").unwrap();
    crate::smart::mark_look_checked(&f.dir).unwrap();
    crate::smart::mark_source_checked(&f.dir).unwrap();
    assert_eq!(std::fs::read_to_string(f.dir.join("look-version")).unwrap().trim(), "99 97");
    assert_eq!(std::fs::read_to_string(f.dir.join("source-version")).unwrap().trim(), "98");
    std::fs::write(f.dir.join("look-version"), b"99\n").unwrap();
    crate::smart::mark_look_checked(&f.dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(f.dir.join("look-version")).unwrap().trim(),
        format!("99 {enc}"),
        "a newer look kept, the encode version added"
    );
}

/// The look marker: missing, damaged or older than this build's fit version counts as unchecked.
#[test]
fn smart_preview_look_marker_is_read_safely() {
    let dir = temp_dir("smartlook-marker");
    assert!(!crate::smart::look_checked(&dir), "no marker");
    let cur = crate::camera_preview::LOOK_VERSION;
    let enc = crate::smart::ENCODE_VERSION;
    let lens = crate::lens_profiles::cache_key();
    for (text, checked) in [
        (String::new(), false),
        ("banana".into(), false),
        ("-1".into(), false),
        (format!("{}", cur.saturating_sub(1)), false),
        ("9".repeat(200), false),
        // Written before the encode version was recorded: only says the look was checked, so the
        // folder is scanned once more and the old-encoding proxies are rebuilt.
        (format!("{cur}\n"), false),
        (format!("{cur} {}\n", enc.saturating_sub(1)), false),
        (format!("{cur} banana\n"), false),
        (format!("{cur} {enc}\n"), false),
        (format!("{cur} {enc} {lens}\n"), true),
        (format!("{cur} {enc} {}\n", lens.wrapping_add(1)), false),
        (format!(" {} {}\n", cur + 1, enc + 1), false),
        (format!(" {} {} {lens}\n", cur + 1, enc + 1), true),
    ] {
        std::fs::write(dir.join("look-version"), &text).unwrap();
        assert_eq!(crate::smart::look_checked(&dir), checked, "{text:?}");
    }
    std::fs::remove_file(dir.join("look-version")).unwrap();
    crate::smart::mark_look_checked(&dir).unwrap();
    assert!(crate::smart::look_checked(&dir));
    assert!(crate::smart::mark_look_checked(&dir.join("missing")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A hostile or damaged `look_version` never panics: anything that is not a non-negative integer
/// counts as 0 (rebuilt when the original is online); a version from a newer build is left alone.
#[test]
fn malformed_smart_preview_look_versions_are_handled() {
    let dir = temp_dir("smartlook-bad");
    let img = lightcraft_scenes::demo_library()[0].render(32, 20);
    let file = dir.join("a.lcsp");
    std::fs::write(&file, crate::smart::encode(&img, None).unwrap()).unwrap();
    let cur = u64::from(crate::camera_preview::LOOK_VERSION);
    for bad in [json!("1"), json!(-1), json!(1.5), json!(null), json!([]), json!({}), json!(true), json!(1e30), json!(-0.0)] {
        let shown = bad.to_string();
        edit_smart_header(&file, |h| h["look_version"] = bad);
        assert!(crate::smart::is_valid(&file), "{shown}");
        assert!(crate::smart::is_stale(&file), "{shown} counts as version 0");
        assert!(crate::smart::decode(&std::fs::read(&file).unwrap()).is_ok(), "{shown}");
    }
    for fine in [json!(cur), json!(cur + 1), json!(u64::MAX)] {
        let shown = fine.to_string();
        edit_smart_header(&file, |h| h["look_version"] = fine);
        assert!(!crate::smart::is_stale(&file), "{shown}");
    }
    // not a header at all, or missing
    assert!(!crate::smart::is_stale(&dir.join("missing.lcsp")));
    std::fs::write(&file, b"LCSP1\n{not json\n\xFF\xD8").unwrap();
    assert!(!crate::smart::is_stale(&file));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_gone_since_the_import_review_is_not_imported() {
    let src = temp_dir("gone-since-review");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.importPreview", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    std::fs::remove_file(src.join("b.png")).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy(), src.join("b.png").to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (1, 1), "{r}");
    assert_eq!(s.catalog.len(), 1, "no photo for a file that isn't there");
    let _ = std::fs::remove_dir_all(&src);
}

/// A HEIC laid out like an iPhone's (a grid of HEVC pictures, a Display P3 profile, a quarter turn
/// in the container, a thumbnail) imports as a normal photo that develops and exports upright like
/// a JPEG. In a build without the codecs' `heif` feature it is reported as failed, saying why.
#[test]
fn heic_imports_as_a_normal_photo_or_says_why_not() {
    use craft_heif::testdata::{Prop, Spec, build};
    let src = temp_dir("heic");
    let photo = |x: u32, y: u32| [((x * 7 + y * 13) % 200 + 30) as u16, 110, 150];
    let p3 = lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::DisplayP3);
    let bytes = build(&Spec { props: vec![Prop::Icc(p3), Prop::Irot(1)], thumbnail: Some(&photo), ..Spec::new(96, 64, &photo) });
    std::fs::write(src.join("IMG_0001.HEIC"), &bytes).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    if !lightcraft_codecs::Format::Heif.can_decode() {
        assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (0, 1), "{r}");
        assert!(r["failed"].to_string().contains("isn't included in this build"), "{r}");
        let _ = std::fs::remove_dir_all(&src);
        return;
    }
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (1, 0), "{r}");
    let p = s.catalog.photos().next().unwrap();
    let id = p.id;
    // Upright (the container's turn applied) and not preview-only.
    assert_eq!((p.kind, p.preview_only.clone(), p.width, p.height), (lightcraft_catalog::MediaKind::Image, None, 64, 96));
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let plain = crate::export::export_photo(&mut s, id, &crate::export::ExportOptions::from_json(&json!({"format": "png"})), 1).unwrap();
    assert_eq!((plain.width, plain.height), (64, 96));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let brighter = crate::export::export_photo(&mut s, id, &crate::export::ExportOptions::from_json(&json!({"format": "png"})), 1).unwrap();
    let mean = |png: &[u8]| {
        let d = lightcraft_codecs::decode(png, Default::default()).unwrap();
        d.image.data.iter().map(|p| p[1]).sum::<f32>() / d.image.data.len() as f32
    };
    assert!(mean(&brighter.bytes) > mean(&plain.bytes) * 1.3, "exposure +1 brightens the HEIC");
    let _ = std::fs::remove_dir_all(&src);
}

/// Issue #2284: a photo taken at 13:00 in UTC-5 must be catalogued as 13:00. HEICs carried no Exif
/// (issue #1233), so every one of them fell back to the file's modification time, which the import
/// writes as UTC: an iPhone photo landed five hours late and after 19:00 on the wrong day.
#[test]
fn a_heic_is_dated_by_its_exif_and_not_by_the_file() {
    use craft_heif::testdata::{Spec, build};
    use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t};
    let src = temp_dir("heic-capture-time");
    let photo = |x: u32, y: u32| [((x * 7 + y * 13) % 200 + 30) as u16, 110, 150];
    let mut exif = IfdBuilder::new();
    exif.set(t::DATE_TIME_ORIGINAL, Value::Ascii("2026:10:18 13:00:00".into()));
    exif.set(t::OFFSET_TIME_ORIGINAL, Value::Ascii("-05:00".into()));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("Apple".into()));
    ifd0.set(t::MODEL, Value::Ascii("iPhone 15 Pro".into()));
    // HEIF turns the picture in the container; its Exif Orientation only mirrors that, so reading
    // the Exif must not turn it a second time.
    ifd0.set(t::ORIENTATION, Value::Short(vec![6]));
    ifd0.set_child(t::EXIF_IFD, exif);
    let exif = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();
    let bytes = build(&Spec { exif: Some(exif), ..Spec::new(96, 64, &photo) });
    let path = src.join("IMG_0002.HEIC");
    std::fs::write(&path, &bytes).unwrap();
    // The probe reads the metadata in every build; only decoding the picture needs the feature.
    let info = crate::files::probe_bytes("IMG_0002.HEIC", &bytes);
    if lightcraft_codecs::Format::Heif.can_decode() {
        let info = info.unwrap();
        assert_eq!(info.captured.as_deref(), Some("2026-10-18T13:00:00-05:00"));
        assert_eq!(info.meta.camera, "Apple iPhone 15 Pro");
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (1, 0), "{r}");
        let p = s.catalog.photos().next().unwrap();
        assert_eq!(p.captured.as_deref(), Some("2026-10-18T13:00:00-05:00"), "the time the camera wrote, not the file's");
        assert_eq!((p.width, p.height), (96, 64), "upright: the container's own transforms, not the Exif tag as well");
        assert_eq!(lightcraft_catalog::dates::display_time(p.date()), "October 18, 2026 at 1:00:00 PM");
    } else {
        assert!(info.is_err(), "without the feature a HEIC cannot be opened at all");
        assert_eq!(lightcraft_meta::extract(&bytes).capture_time.map(|d| d.to_iso()).as_deref(), Some("2026-10-18T13:00:00-05:00"));
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Issue #705: Nikon (and most cameras) write `.JPG` and `.NEF`, and a user may rename to `.Jpg`.
/// The folder scan, `library.browse` and the sidecar lookup match extensions in any letter
/// case. (The file dialog's filters, the one place that was case-sensitive on Linux before
/// #342, are checked in `apps/lightcraft/src/dialog_filter.rs`.)
#[test]
fn upper_and_mixed_case_extensions_are_found_by_import_browse_and_sidecar_lookup() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("upper-exts");
    let jpeg = |seed: u8| {
        let px: Vec<u8> = (0..40 * 30).flat_map(|i| [(i % 251) as u8, seed, 200]).collect();
        encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap()
    };
    std::fs::write(src.join("a.JPG"), jpeg(1)).unwrap();
    std::fs::write(src.join("b.Jpg"), jpeg(2)).unwrap();
    std::fs::write(src.join("c.JPEG"), jpeg(3)).unwrap();
    write_png(&src.join("d.PNG"), 4);
    // a raw container LightCraft shows by its embedded JPEG (a TIFF whose IFD0 points at one)
    let nef = {
        let j = jpeg(5);
        let off = 8 + 2 + 24 + 4;
        let mut f = b"II*\0\x08\0\0\0\x02\0".to_vec();
        for (tag, v) in [(513u16, off as u32), (514, j.len() as u32)] {
            f.extend_from_slice(&tag.to_le_bytes());
            f.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(&[0, 0, 0, 0]);
        f.extend_from_slice(&j);
        f
    };
    std::fs::write(src.join("e.NEF"), nef).unwrap();
    std::fs::write(src.join("notes.TXT"), "not a photo").unwrap();
    // sidecars: stem-named with an upper-case extension, and full-named beside a mixed-case photo
    let sidecar = |rating: u8| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
        )
    };
    std::fs::write(src.join("a.XMP"), sidecar(4)).unwrap();
    std::fs::write(src.join("b.Jpg.xmp"), sidecar(2)).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 5, "{r}"); // the five photos; notes.TXT is not one
    assert_eq!(ids(&r, "imported"), 5, "{r}");
    assert_eq!(ids(&r, "failed"), 0, "{r}");
    assert_eq!(r["sidecars"], 2, "{r}");
    let names: Vec<(String, String, u8)> = s.catalog.photos().map(|p| (p.file_name.clone(), p.format.clone(), p.rating)).collect();
    let by_name = |n: &str| names.iter().find(|(f, _, _)| f == n).cloned().unwrap_or_else(|| panic!("{n} missing from {names:?}"));
    assert_eq!(by_name("a.JPG").2, 4, "a.XMP read");
    assert_eq!(by_name("b.Jpg").2, 2, "b.Jpg.xmp read");
    assert_eq!(by_name("c.JPEG").1, "JPEG");
    assert_eq!(by_name("d.PNG").1, "PNG");
    let nef = s.catalog.photos().find(|p| p.file_name == "e.NEF").unwrap();
    assert!(nef.kind == lightcraft_catalog::MediaKind::Raw && nef.preview_only.is_some(), "{nef:?}");

    // Browse Folder (the Local section) lists the same five, without adding them to the library
    let mut b = Session::new().with_fs();
    let r = b.execute("library.browse", &json!({"path": src.to_string_lossy()})).unwrap();
    assert_eq!(r["photos"], 5, "{r}");
    assert_eq!(r["new"], 5, "{r}");
    assert_eq!(r["failed"], 0, "{r}");
    let visible = b.visible_cloned();
    let shown: Vec<String> = visible.iter().filter_map(|id| b.catalog.photo(*id).map(|p| p.file_name.clone())).collect();
    for n in ["a.JPG", "b.Jpg", "c.JPEG", "d.PNG", "e.NEF"] {
        assert!(shown.iter().any(|f| f == n), "{n} not shown: {shown:?}");
    }
    let _ = std::fs::remove_dir_all(&src);
}
/// Sidecars are found and read whatever their name's case, header or byte-order mark, so a
/// raw's rating and crop never silently stay behind while the file's own IPTC comes in (fork #43).
#[test]
fn raw_sidecar_rating_and_crop_survive_naming_and_encoding_variants() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let px: Vec<u8> = (0..60 * 40).flat_map(|i| [(i % 251) as u8, 90, 200]).collect();
    let j = encode_jpeg(&EncodeImage::new(60, 40, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    let mut nef = b"II*\0\x08\0\0\0\x02\0".to_vec();
    for (tag, v) in [(513u16, 38u32), (514, j.len() as u32)] {
        nef.extend_from_slice(&tag.to_le_bytes());
        nef.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
        nef.extend_from_slice(&v.to_le_bytes());
    }
    nef.extend_from_slice(&[0, 0, 0, 0]);
    nef.extend_from_slice(&j);
    let body = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="3" crs:HasCrop="True" crs:CropLeft="0.2" crs:CropTop="0.1" crs:CropRight="0.8" crs:CropBottom="0.9" crs:CropAngle="1.5"/></rdf:RDF></x:xmpmeta>"#;
    let cases = [
        ("darktable-full", "DSC_0001.NEF.xmp", body.to_string()),
        ("lower-full", "DSC_0001.nef.xmp", body.to_string()),
        ("upper-full", "DSC_0001.NEF.XMP", body.to_string()),
        ("mixed-stem", "DSC_0001.Xmp", body.to_string()),
        ("bom-and-decl", "DSC_0001.xmp", format!("\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- written by another app -->\n{body}")),
    ];
    for (name, file, text) in cases {
        let src = temp_dir(&format!("sc-variant-{name}"));
        std::fs::write(src.join("DSC_0001.NEF"), &nef).unwrap();
        std::fs::write(src.join(file), text).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        assert_eq!((ids(&r, "imported"), r["sidecars"].as_u64()), (1, Some(1)), "{name}: {r}");
        let p = s.catalog.photos().next().unwrap();
        assert_eq!(p.rating, 3, "{name}");
        let c = p.develop.crop.geometry;
        // The stored 60 by 40 frame turns by -1.5 degrees about its centre. Check the
        // converted corners, rather than the unconverted CropLeft written in the packet.
        let expected = [0.1931222829585667, 0.11191669674832003, 0.8068777170414335, 0.8880833032516801];
        let edges = [c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1];
        assert!(edges.into_iter().zip(expected).all(|(got, want)| (got - want).abs() < 1e-9), "{name}: {c:?}");
        assert_eq!(c.angle, -1.5, "{name}: {c:?}");
        if name == "lower-full" {
            // a move takes that sidecar along
            let dest = temp_dir("sc-variant-dest");
            let mut s = Session::new().with_fs();
            let args = json!({"paths": [src.to_string_lossy()], "mode": "move", "destination": dest.to_string_lossy(), "organize": "flat"});
            let r = s.execute("library.import", &args).unwrap();
            assert_eq!(s.catalog.photos().next().unwrap().rating, 3, "{r}");
            assert_eq!(s.catalog.photos().next().unwrap().develop.crop.geometry, c, "{r}");
            assert!(std::fs::read_dir(&dest).unwrap().flatten().any(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".xmp")), "{r}");
            assert!(!src.join(file).exists(), "no sidecar left behind: {r}");
            let _ = std::fs::remove_dir_all(&dest);
        }
        let _ = std::fs::remove_dir_all(&src);
    }
}

/// Issue #1001: a Lightroom preset that names a profile applies it once the user has imported a
/// profile of that name (before or after the preset), maps the basic Adobe profiles to ours, and
/// reports the ones it can't use.
#[test]
fn presets_apply_the_imported_profile_they_name() {
    let src = temp_dir("lookref");
    let preset = |file: &str, name: &str, look: &str| {
        let x = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
             <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
               crs:PresetType="Normal" crs:Name="{name}" crs:UUID="{file}" crs:Exposure2012="0" crs:GrainAmount="20">
              <crs:Look><rdf:Description crs:Name="{look}" crs:Amount="0.6" crs:UUID="1234ABCD">
               <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Film Pack</rdf:li></rdf:Alt></crs:Group>
              </rdf:Description></crs:Look>
             </rdf:Description></rdf:RDF></x:xmpmeta>"#
        );
        std::fs::write(src.join(format!("{file}.xmp")), x).unwrap();
    };
    preset("a1", "Portra Soft", "Portra 400");
    preset("a2", "Mono", "Adobe Monochrome");
    preset("a3", "Artsy", "Artistic 01");
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let by_name = |r: &serde_json::Value, n: &str| r["imported"].as_array().unwrap().iter().find(|i| i["name"] == n).cloned().unwrap();
    assert_eq!(by_name(&r, "Portra Soft")["unmapped"], json!(["Profile “Portra 400” (not imported yet)"]), "{r}");
    assert_eq!(by_name(&r, "Mono")["profile"], json!({"name": "Adobe Monochrome", "id": "lc.mono"}));
    assert_eq!(by_name(&r, "Artsy")["unmapped"], json!(["Profile “Artistic 01” (Lightroom's own)"]));
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let pid = |s: &Session, n: &str| s.presets.iter().find(|p| p.name == n).unwrap().id.clone();
    let apply = |s: &mut Session, n: &str| {
        let id = pid(s, n);
        s.execute("preset.apply", &json!({"id": id})).unwrap();
        s.develop_of(photo).unwrap()
    };
    // not imported yet: only grain comes across, the photo keeps its profile
    let d = apply(&mut s, "Portra Soft");
    assert_eq!((d.profile.id.as_str(), d.grain.amount), ("lc.color", 20.0));
    // the basic Adobe profiles are ours
    assert_eq!(apply(&mut s, "Mono").profile.id, "lc.mono");
    s.execute("develop.profile", &json!({"id": "lc.color", "amount": 100})).unwrap();
    assert_eq!(apply(&mut s, "Artsy").profile.id, "lc.color", "Lightroom's own creative profiles aren't ours");
    // importing the profile afterwards makes the preset use it, at the preset's amount
    let mut cube = String::from("TITLE \"Portra 400\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{r} {g} {b}\n"));
            }
        }
    }
    std::fs::create_dir_all(src.join("profiles/Film Pack")).unwrap();
    std::fs::write(src.join("profiles/Film Pack/portra.cube"), &cube).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [src.join("profiles").to_string_lossy()]})).unwrap();
    let lut = r["imported"][0]["id"].as_str().unwrap().to_string();
    let d = apply(&mut s, "Portra Soft");
    assert_eq!((d.profile.id.as_str(), d.profile.amount, d.grain.amount), (lut.as_str(), 60.0, 20.0));
    // a preset imported after the profile resolves straight away
    preset("a4", "Portra Hard", "portra  400");
    let r = s.execute("preset.import", &json!({"paths": [src.join("a4.xmp").to_string_lossy()]})).unwrap();
    assert_eq!((r["imported"][0]["profile"]["id"].as_str(), r["imported"][0]["unmapped"].clone()), (Some(lut.as_str()), json!([])), "{r}");
    // deleting the profile leaves the photo's own profile alone again
    s.execute("profile.deleteImported", &json!({"id": lut})).unwrap();
    s.execute("develop.profile", &json!({"id": "lc.vivid", "amount": 100})).unwrap();
    assert_eq!(apply(&mut s, "Portra Soft").profile.id, "lc.vivid");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_xmp_rating_and_label() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-xmp-rating-test");
    let px = [128u8; 40 * 30 * 3];
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("photo.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 5);
    assert_eq!(p.flag, lightcraft_catalog::Flag::None);
    assert_eq!(p.label, Some(lightcraft_catalog::ColorLabel::Blue));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_exif_rating() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-exif-rating-test");
    let px = [128u8; 40 * 30 * 3];
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() });
    let meta = EncodeMeta { exif: Some(&exif), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("exif_rating.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("exif_rating.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 3);
    assert_eq!(p.flag, lightcraft_catalog::Flag::None);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_rejected_rating() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-rejected-rating-test");
    let px = [128u8; 40 * 30 * 3];

    // Case 1: EXIF rating -1
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(-1), ..Default::default() });
    let meta = EncodeMeta { exif: Some(&exif), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("exif_rejected.jpg"), &bytes).unwrap();

    // Case 2: XMP rating -1
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="-1"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("xmp_rejected.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 2);
    let exif_p = s.catalog.photos().find(|p| p.file_name == "exif_rejected.jpg").unwrap();
    assert_eq!(exif_p.rating, 0);
    assert_eq!(exif_p.flag, lightcraft_catalog::Flag::Reject);

    let xmp_p = s.catalog.photos().find(|p| p.file_name == "xmp_rejected.jpg").unwrap();
    assert_eq!(xmp_p.rating, 0);
    assert_eq!(xmp_p.flag, lightcraft_catalog::Flag::Reject);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_xmp_png_and_webp() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{EncodeImage, EncodeMeta, Samples, encode_png, encode_webp_lossless};
    let src = temp_dir("embedded-xmp-png-webp-test");
    let px = [128u8; 40 * 30 * 3];

    // PNG with embedded XMP rating and label
    let png_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    let png_meta = EncodeMeta { xmp: Some(png_xmp), ..Default::default() };
    let png_bytes = encode_png(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), &png_meta).unwrap();
    std::fs::write(src.join("embedded.png"), &png_bytes).unwrap();

    // WebP with embedded XMP rating and label
    let webp_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let webp_meta = EncodeMeta { xmp: Some(webp_xmp), ..Default::default() };
    let webp_bytes = encode_webp_lossless(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), &webp_meta).unwrap();
    std::fs::write(src.join("embedded.webp"), &webp_bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 2);

    let png_photo = s.catalog.photos().find(|p| p.file_name == "embedded.png").unwrap();
    assert_eq!(png_photo.rating, 4);
    assert_eq!(png_photo.label, Some(ColorLabel::Red));

    let webp_photo = s.catalog.photos().find(|p| p.file_name == "embedded.webp").unwrap();
    assert_eq!(webp_photo.rating, 2);
    assert_eq!(webp_photo.label, Some(ColorLabel::Blue));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_exif_rating_when_xmp_has_unrelated_rating_text() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("exif-rating-unrelated-xmp-test");
    let px = [128u8; 40 * 30 * 3];

    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(5), ..Default::default() });
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/"><exif:ISOSpeedRatings><rdf:Seq><rdf:li>100</rdf:li></rdf:Seq></exif:ISOSpeedRatings><dc:description><rdf:Alt><rdf:li xml:lang="x-default">Rating guide mentioning xmp:Rating</rdf:li></rdf:Alt></dc:description></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { exif: Some(&exif), xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("iso_and_desc_rating.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("iso_and_desc_rating.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 5);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_rendered_file_ignores_embedded_develop_settings() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-rendered-develop-test");
    let px = [128u8; 40 * 30 * 3];

    // A JPEG with embedded XMP containing rating and crs:Exposure2012="+1.00"
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="3" crs:Exposure2012="+1.00"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("rendered_with_crs.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("rendered_with_crs.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    // Rating is imported from embedded XMP
    assert_eq!(p.rating, 3);
    // Develop settings from embedded XMP are ignored for rendered files (already baked into pixels)
    assert_eq!(p.develop.light.exposure, 0.0);
    assert_eq!(p.develop, std::sync::Arc::new(p.camera_defaults()));

    let _ = std::fs::remove_dir_all(&src);
}

/// With `jpegDevelop` on, a JPEG's own `crs:` settings are applied on import and by Read Metadata from File alike
/// (#2993), a tone curve included. Never settings marked as already applied, a packet with `lc:settings` (even ones
/// that can't be read, or that aren't text), one that goes on in an Extended XMP, or another rendered format's: a file
/// is a JPEG by its content, whatever its name says. Off, the default, none are.
#[test]
fn a_jpegs_embedded_edits_are_applied_only_when_the_library_asks() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg, encode_png};
    let src = temp_dir("embedded-jpeg-develop-test");
    // `rest`: attributes, then maybe `|` and child elements
    let packet = |rest: &str| {
        let (rest, children) = rest.split_once('|').unwrap_or((rest, ""));
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:lc="{}" xmp:Rating="3" crs:HasSettings="True" {rest}><crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>128, 160</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurvePV2012>{children}</rdf:Description></rdf:RDF></x:xmpmeta>"#,
            lightcraft_meta::LC_NS
        )
    };
    let edit = r#"crs:Exposure2012="+1.00" crs:AlreadyApplied="False""#;
    let applied = r#"crs:Exposure2012="+1.00" crs:AlreadyApplied="True""#;
    let mut own = lightcraft_develop::DevelopSettings::default();
    own.light.exposure = 1.0;
    let own = format!("lc:settings='{}' crs:Exposure2012=\"+1.00\"", serde_json::to_string(&own).unwrap());
    let unreadable = r#"lc:settings="{not json" crs:Exposure2012="+1.00""#;
    let structured = r#"crs:Exposure2012="+1.00"|<lc:settings rdf:parseType="Resource"><lc:light>1</lc:light></lc:settings>"#;
    // the extension says what the packet doesn't: the pixels have the edit already
    let guid = "0123456789ABCDEF0123456789ABCDEF";
    let linked = format!(r#"xmlns:xmpNote="http://ns.adobe.com/xmp/note/" xmpNote:HasExtendedXMP="{guid}" crs:Exposure2012="+1.00""#);
    let extension = {
        let rest = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:AlreadyApplied="True"/></rdf:RDF></x:xmpmeta>"#;
        let size = (rest.len() as u32).to_be_bytes();
        let body = [b"http://ns.adobe.com/xmp/extension/\0".as_slice(), guid.as_bytes(), &size, &[0; 4], rest].concat();
        [&[0xff, 0xe1], ((body.len() + 2) as u16).to_be_bytes().as_slice(), &body].concat()
    };
    // name, whether it is a PNG inside, its packet, and the exposure it gives with the preference on
    let files = [
        ("edit.jpg", false, edit, 1.0),
        ("applied.jpg", false, applied, 0.0),
        ("own.jpg", false, own.as_str(), 0.0),
        ("edit.png", true, edit, 0.0),
        ("unreadable.jpg", false, unreadable, 0.0),
        ("structured.jpg", false, structured, 0.0),
        ("linked.jpg", false, linked.as_str(), 0.0),
        ("png-inside.jpg", true, edit, 0.0),
        ("jpeg-inside.png", false, edit, 1.0),
    ];
    let (on, off) = (files.map(|f| f.3), files.map(|_| 0.0));
    // (a pixel value each: files with the same content would be duplicates)
    for (v, (name, png, rest, _)) in (10u8..).step_by(10).zip(files) {
        let (px, xmp) = ([v; 40 * 30 * 3], packet(rest));
        let (image, meta) = (EncodeImage::new(40, 30, 3, Samples::U8(&px)), EncodeMeta { xmp: Some(&xmp), ..Default::default() });
        let mut bytes = if png { encode_png(&image, &meta).unwrap() } else { encode_jpeg(&image, 90, ChromaSubsampling::S444, &meta).unwrap() };
        if name == "linked.jpg" {
            bytes.splice(2..2, extension.iter().copied());
            assert!(lightcraft_meta::embedded(&bytes).xmp_extended.is_some_and(|x| x.contains("AlreadyApplied")));
        }
        std::fs::write(src.join(name), bytes).unwrap();
    }
    let exposures = |s: &Session| {
        files.map(|(n, ..)| {
            let p = s.catalog.photos().find(|p| p.file_name == n).unwrap();
            assert_eq!(p.rating, 3, "{n}: the rest of the packet is read either way");
            assert_eq!(
                p.develop.curve.master != p.camera_defaults().curve.master,
                p.develop.light.exposure != 0.0,
                "{n}: the curve goes with the rest"
            );
            p.develop.light.exposure
        })
    };
    let session = |on: bool| {
        let mut s = Session::new().with_fs();
        s.execute("library.xmpPreferences", &json!({"jpegDevelop": on})).unwrap();
        let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        assert_eq!(ids(&r, "imported"), files.len());
        s
    };
    assert_eq!(exposures(&session(true)), on);

    // imported with it off, then read from the files: off gives nothing, on gives what an import would have
    let mut s = session(false);
    assert_eq!(exposures(&s), off);
    let all: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.execute("photo.readMetadataFromFile", &json!({"ids": all})).unwrap();
    assert_eq!(exposures(&s), off);
    s.execute("library.xmpPreferences", &json!({"jpegDevelop": true})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": all})).unwrap();
    assert_eq!(exposures(&s), on);

    // a folder's read follows the same option
    let mut s = session(false);
    s.execute("folder.readMetadata", &json!({"path": src.to_string_lossy()})).unwrap();
    assert_eq!(exposures(&s), off);
    s.execute("library.xmpPreferences", &json!({"jpegDevelop": true})).unwrap();
    s.execute("folder.readMetadata", &json!({"path": src.to_string_lossy()})).unwrap();
    assert_eq!(exposures(&s), on);

    let _ = std::fs::remove_dir_all(&src);
}

/// A JPEG whose embedded edits change between the import preview and Add gets the new ones, though its size is the same
/// (#3607 review): what the preview read is used only while the file is known not to have been written since.
#[test]
fn an_embedded_edit_changed_after_the_preview_is_the_one_imported() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-jpeg-develop-stale-test");
    let file = src.join("edit.jpg");
    let write = |exposure: &str| {
        let xmp = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HasSettings="True" crs:Exposure2012="{exposure}" crs:AlreadyApplied="False"/></rdf:RDF></x:xmpmeta>"#
        );
        let px = [90; 40 * 30 * 3];
        let meta = EncodeMeta { xmp: Some(&xmp), ..Default::default() };
        let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
        std::fs::write(&file, &bytes).unwrap();
        bytes.len()
    };
    let session = || {
        let mut s = Session::new().with_fs();
        s.execute("library.xmpPreferences", &json!({"jpegDevelop": true})).unwrap();
        s
    };
    let paths = json!({"paths": [file.to_string_lossy()]});
    let exposure = |s: &mut Session| {
        assert_eq!(ids(&s.execute("library.import", &paths).unwrap(), "imported"), 1);
        s.catalog.photos().next().unwrap().develop.light.exposure
    };
    let was = write("+1.00");
    let old = std::fs::metadata(&file).unwrap().modified().unwrap();
    let mut s = session();
    s.execute("library.importPreview", &paths).unwrap();
    assert_eq!(write("-1.00"), was, "the same size");
    // (a later time than the preview saw, whatever the file system's steps are)
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(old + std::time::Duration::from_secs(5)).unwrap();
    let added = exposure(&mut s);
    assert_eq!(added, -1.0);
    assert_eq!(added, exposure(&mut session()), "as a fresh read gives it");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_embedded_metadata_and_field_specific_sidecar_precedence() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-sidecar-precedence-test");
    let px = [128u8; 40 * 30 * 3];

    // Case 1: JPEG with embedded Rating 4 and Label Blue, external sidecar with only Label Red
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes1 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("partial.jpg"), &bytes1).unwrap();
    let partial_sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("partial.xmp"), partial_sidecar).unwrap();

    // Case 2: JPEG with embedded Rating 4 and Label Blue, without sidecar
    let px2 = [129u8; 40 * 30 * 3];
    let bytes2 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px2)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("no_sidecar.jpg"), &bytes2).unwrap();

    // Case 3: JPEG with embedded Rating 4 and Label Blue, complete sidecar override with Rating 1 and Label Red
    let px3 = [130u8; 40 * 30 * 3];
    let bytes3 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px3)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("complete.jpg"), &bytes3).unwrap();
    let complete_sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="1" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("complete.xmp"), complete_sidecar).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 3);

    let partial_p = s.catalog.photos().find(|p| p.file_name == "partial.jpg").unwrap();
    assert_eq!(partial_p.rating, 4);
    assert_eq!(partial_p.label, Some(ColorLabel::Red));

    let no_sidecar_p = s.catalog.photos().find(|p| p.file_name == "no_sidecar.jpg").unwrap();
    assert_eq!(no_sidecar_p.rating, 4);
    assert_eq!(no_sidecar_p.label, Some(ColorLabel::Blue));

    let complete_p = s.catalog.photos().find(|p| p.file_name == "complete.jpg").unwrap();
    assert_eq!(complete_p.rating, 1);
    assert_eq!(complete_p.label, Some(ColorLabel::Red));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_partial_sidecar_override_with_rendered_develop() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-sidecar-rendered-develop-test");
    let px = [128u8; 40 * 30 * 3];

    // JPEG with embedded Rating 4, Label Blue, and crs:Exposure2012="+2.00"
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="4" xmp:Label="Blue" crs:Exposure2012="+2.00"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("photo.jpg"), &bytes).unwrap();

    // Sidecar overriding Label to Red and explicitly setting Exposure to +1.00 (no rating tag)
    let sidecar_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Label="Red" crs:Exposure2012="+1.00"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("photo.xmp"), sidecar_xmp).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    // Rating 4 from embedded is kept
    assert_eq!(p.rating, 4);
    // Label Red from sidecar overrides Blue
    assert_eq!(p.label, Some(ColorLabel::Red));
    // External sidecar's develop settings apply; embedded exposure +2 stays suppressed
    assert_eq!(p.develop.light.exposure, 1.0);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_raw_with_embedded_develop_and_partial_sidecar() {
    use lightcraft_catalog::ColorLabel;
    let src = temp_dir("raw-embedded-develop-sidecar-test");
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="2" xmp:Label="Blue" crs:Exposure2012="+1.50"/></rdf:RDF></x:xmpmeta>"#;

    // Case 1: Raw with embedded develop + rating + label, external sidecar has only Label Red
    write_raw_with_xmp(&src.join("raw1.NEF"), xmp, 1);
    let sidecar1 = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("raw1.xmp"), sidecar1).unwrap();

    // Case 2: Raw with embedded develop, external sidecar overrides develop settings to Exposure +0.50 and Rating 5
    write_raw_with_xmp(&src.join("raw2.NEF"), xmp, 2);
    let sidecar2 = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="5" crs:Exposure2012="+0.50"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("raw2.xmp"), sidecar2).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 2);

    let p1 = s.catalog.photos().find(|p| p.file_name == "raw1.NEF").unwrap();
    assert_eq!(p1.rating, 2, "rating from embedded XMP is preserved");
    assert_eq!(p1.label, Some(ColorLabel::Red), "label is overridden by external sidecar");
    assert_eq!(p1.develop.light.exposure, 1.5, "raw keeps embedded develop when sidecar provides none");

    let p2 = s.catalog.photos().find(|p| p.file_name == "raw2.NEF").unwrap();
    assert_eq!(p2.rating, 5, "rating is overridden by external sidecar");
    assert_eq!(p2.label, Some(ColorLabel::Blue), "label from embedded XMP is preserved");
    assert_eq!(p2.develop.light.exposure, 0.5, "external sidecar develop overrides embedded develop");

    let _ = std::fs::remove_dir_all(&src);
}

/// A raw container LightCraft shows by its embedded JPEG: a TIFF whose IFD0 points at one,
/// optionally with an embedded XMP packet in tag 700.
fn write_raw_with_xmp(path: &Path, xmp: &str, seed: u8) {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let px: Vec<u8> = (0..48 * 32).flat_map(|i| [(i % 251) as u8, 91, seed]).collect();
    let j = encode_jpeg(&EncodeImage::new(48, 32, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    let xmp_bytes = xmp.as_bytes();
    let xmp_off = 8 + 2 + 36 + 4;
    let jpeg_off = xmp_off + xmp_bytes.len();
    let mut f = b"II*\0\x08\0\0\0\x03\0".to_vec();
    for (tag, v) in [(513u16, jpeg_off as u32), (514, j.len() as u32)] {
        f.extend_from_slice(&tag.to_le_bytes());
        f.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
        f.extend_from_slice(&v.to_le_bytes());
    }
    f.extend_from_slice(&700u16.to_le_bytes());
    f.extend_from_slice(&[1, 0]);
    f.extend_from_slice(&(xmp_bytes.len() as u32).to_le_bytes());
    f.extend_from_slice(&(xmp_off as u32).to_le_bytes());
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.extend_from_slice(xmp_bytes);
    f.extend_from_slice(&j);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, f).unwrap();
}

/// A raw container LightCraft shows by its embedded JPEG: a TIFF whose IFD0 points at one.
fn write_raw(path: &Path) {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let px: Vec<u8> = (0..48 * 32).flat_map(|i| [(i % 251) as u8, 91, 201]).collect();
    let j = encode_jpeg(&EncodeImage::new(48, 32, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    let off = 8 + 2 + 24 + 4;
    let mut f = b"II*\0\x08\0\0\0\x02\0".to_vec();
    for (tag, v) in [(513u16, off as u32), (514, j.len() as u32)] {
        f.extend_from_slice(&tag.to_le_bytes());
        f.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
        f.extend_from_slice(&v.to_le_bytes());
    }
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.extend_from_slice(&j);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, f).unwrap();
}

/// An edited TIFF of a raw: the same name, a TIFF (not a raw) to LightCraft.
fn write_tiff(path: &Path, seed: u8) {
    use lightcraft_codecs::{EncodeImage, EncodeMeta, Samples, TiffCompression, encode_tiff};
    let (w, h) = (48usize, 32usize);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed]).collect();
    let bytes = encode_tiff(&EncodeImage::new(w as u32, h as u32, 3, Samples::U8(&px)), TiffCompression::Deflate, &EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Issue #1905 (the import side of #1523): the stem sidecar `IMG_1.xmp` belongs to the raw first,
/// so a TIFF or JPEG arriving beside a raw of the same name reads its own `IMG_1.TIF.xmp`, never
/// the raw's packet, with or without the raw. Before, the arriving file took the raw's rating,
/// label, metadata and develop settings.
#[test]
fn a_file_arriving_beside_its_raws_stem_reads_its_own_sidecar() {
    let sidecar = |rating: u8| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
        )
    };
    let read = |s: &Session, name: &str| -> u8 { s.catalog.photos().find(|p| p.file_name == name).map(|p| p.rating).unwrap_or_default() };

    // the raw and the edited TIFF of it, same name, in one import
    let src = temp_dir("stem-pair");
    write_raw(&src.join("IMG_1.NEF"));
    write_tiff(&src.join("IMG_1.TIF"), 7);
    std::fs::write(src.join("IMG_1.xmp"), sidecar(5)).unwrap();
    std::fs::write(src.join("IMG_1.TIF.xmp"), sidecar(2)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (2, 0), "{r}");
    assert_eq!(r["sidecars"], 2, "{r}");
    assert_eq!(read(&s, "IMG_1.NEF"), 5, "the raw reads the stem sidecar, which is its own");
    assert_eq!(read(&s, "IMG_1.TIF"), 2, "the TIFF reads its own sidecar, never the raw's");
    let _ = std::fs::remove_dir_all(&src);

    // the TIFF with no sidecar of its own: nothing of the raw's packet comes across
    let src = temp_dir("stem-none");
    write_raw(&src.join("IMG_2.NEF"));
    write_tiff(&src.join("IMG_2.TIF"), 8);
    std::fs::write(src.join("IMG_2.xmp"), sidecar(4)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (2, 0), "{r}");
    assert_eq!(r["sidecars"], 1, "{r}");
    assert_eq!(read(&s, "IMG_2.NEF"), 4);
    assert_eq!(read(&s, "IMG_2.TIF"), 0, "the raw's packet is not the TIFF's");
    let _ = std::fs::remove_dir_all(&src);

    // the raw already in the library, the edited TIFF arriving later
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    let src = temp_dir("stem-after");
    write_raw(&src.join("IMG_3.NEF"));
    write_tiff(&src.join("IMG_3.TIF"), 9);
    std::fs::write(src.join("IMG_3.xmp"), sidecar(3)).unwrap();
    let mut s = Session::new().with_fs();
    let raw = {
        let id = s.catalog.alloc_photo_id();
        let path = src.join("IMG_3.NEF").to_string_lossy().into_owned();
        let mut p = Photo::new(id, Source::File { path }, "IMG_3.NEF", "NEF", 48, 32, "2026-01-14T05:58:48");
        p.kind = MediaKind::Raw;
        p
    };
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("IMG_3.TIF").to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (1, 0), "{r}");
    assert_eq!(r["sidecars"], 0, "{r}");
    assert_eq!(read(&s, "IMG_3.TIF"), 0, "the catalogued raw owns IMG_3.xmp");
    let _ = std::fs::remove_dir_all(&src);
}

/// Issue #1905 across batches: a background import prepares its files a few at a time. The raw
/// that arrived in an earlier batch, or one already in the library, still owns the stem sidecar
/// when the JPEG or TIFF beside it arrives in a later batch.
#[test]
fn a_file_arriving_in_a_later_batch_beside_its_raw_reads_its_own_sidecar() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    let sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#;
    let read = |s: &Session, name: &str| -> u8 { s.catalog.photos().find(|p| p.file_name == name).map(|p| p.rating).unwrap_or_default() };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let path = |p: std::path::PathBuf| p.to_string_lossy().into_owned();

    // one import: the raw in the first batch, the TIFF beside it in the second
    let src = temp_dir("stem-batches");
    write_raw(&src.join("IMG_1.NEF"));
    write_tiff(&src.join("IMG_1.TIF"), 7);
    std::fs::write(src.join("IMG_1.xmp"), sidecar).unwrap();
    let mut s = Session::new().with_fs();
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    for batch in ["IMG_1.NEF", "IMG_1.TIF"] {
        let prepared = job.prepare(&[path(src.join(batch))], &cancel);
        commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    }
    assert_eq!(read(&s, "IMG_1.NEF"), 5, "the raw reads the stem sidecar");
    assert_eq!(read(&s, "IMG_1.TIF"), 0, "the TIFF of a later batch never reads the raw's packet");
    let _ = std::fs::remove_dir_all(&src);

    // the raw already in the library; the TIFF beside it arrives in the second batch
    let src = temp_dir("stem-library-batches");
    write_raw(&src.join("IMG_2.NEF"));
    write_tiff(&src.join("IMG_2.TIF"), 8);
    write_tiff(&src.join("other.TIF"), 9);
    std::fs::write(src.join("IMG_2.xmp"), sidecar).unwrap();
    let mut s = Session::new().with_fs();
    let id = s.catalog.alloc_photo_id();
    let mut raw = Photo::new(id, Source::File { path: path(src.join("IMG_2.NEF")) }, "IMG_2.NEF", "NEF", 48, 32, "2026-01-14T05:58:48");
    raw.kind = MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    for batch in ["other.TIF", "IMG_2.TIF"] {
        let prepared = job.prepare(&[path(src.join(batch))], &cancel);
        commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    }
    assert_eq!(read(&s, "IMG_2.TIF"), 0, "the catalogued raw owns IMG_2.xmp in every batch");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn heic_exif_reaches_the_catalog_and_all_metadata() {
    use craft_heif::testdata::{Spec, build};
    let photo = |x: u32, y: u32| [((x * 7 + y * 13) % 200 + 30) as u16, 110, 150];
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
        make: Some("Synthetic".into()),
        model: Some("Issue sweep camera".into()),
        capture_time: lightcraft_meta::DateTime::parse_iso("2026-10-12T12:34:56"),
        ..Default::default()
    });
    let bytes = build(&Spec { exif: Some(exif), ..Spec::new(96, 64, &photo) });
    let m = lightcraft_meta::extract(&bytes);
    assert_eq!(m.model.as_deref(), Some("Issue sweep camera"));
    assert_eq!(m.capture_time.map(|d| d.to_iso()).as_deref(), Some("2026-10-12T12:34:56"));
    if !lightcraft_codecs::Format::Heif.can_decode() {
        lightcraft_testkit::skip!(Feature, "HEIF decoding is off in this build");
        return; // importing needs the decoder; `heic_imports_as_a_normal_photo_or_says_why_not` checks the error
    }
    let src = temp_dir("heic-exif");
    std::fs::write(src.join("IMG_0002.HEIC"), &bytes).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    let p = s.catalog.photos().next().unwrap().clone();
    assert_eq!((p.meta.camera.as_str(), p.captured.as_deref()), ("Synthetic Issue sweep camera", Some("2026-10-12T12:34:56")));
    let all = s.execute("photo.allMetadata", &json!({"id": p.id.0})).unwrap();
    assert!(all["exif"].as_array().unwrap().iter().any(|r| r["name"] == "Model" && r["value"] == "Issue sweep camera"), "{all}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A rating set on the camera comes through a HEIF's import as a JPEG's does (#5075). The file's metadata reaches
/// the import as one XMP packet (`ProbeInfo::xmp`: the XMP item, or one made from an Exif rating), which the import
/// used to read only for raws and a fixed list of rendered formats; this HEIF carries its rating as Exif `Rating`.
#[test]
fn heic_import_preserves_embedded_rating() {
    use craft_heif::testdata::{Spec, build};
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(4), ..Default::default() });
    let bytes = build(&Spec { exif: Some(exif), ..Spec::new(96, 64, &|x, y| [(x * 3 % 200) as u16, (y * 5 % 200) as u16, 90]) });
    assert_eq!(lightcraft_meta::extract(&bytes).rating, Some(4), "the reader finds it");
    if !lightcraft_codecs::Format::Heif.can_decode() {
        lightcraft_testkit::skip!(Feature, "HEIF decoding is off in this build");
        return; // importing needs the decoder; `heic_imports_as_a_normal_photo_or_says_why_not` checks the error
    }
    let src = temp_dir("heic-embedded-rating");
    std::fs::write(src.join("DSC00001.HEIC"), &bytes).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(s.catalog.photos().next().unwrap().rating, 4);
    let _ = std::fs::remove_dir_all(&src);
}

fn heic_camera_exif(date: &str) -> Vec<u8> {
    use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t};
    let mut exif = IfdBuilder::new();
    exif.set(t::DATE_TIME_ORIGINAL, Value::Ascii(date.into()));
    exif.set(t::OFFSET_TIME_ORIGINAL, Value::Ascii("-05:00".into()));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("Apple".into()));
    ifd0.set(t::MODEL, Value::Ascii("iPhone 15 Pro".into()));
    ifd0.set(t::ORIENTATION, Value::Short(vec![6]));
    ifd0.set_child(t::EXIF_IFD, exif);
    TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
}

#[test]
fn heic_exif_orientation_does_not_rotate_the_picture_twice() {
    use craft_heif::testdata::{Prop, Spec, build};
    let photo = |x: u32, y: u32| [((x * 7 + y * 13) % 200 + 30) as u16, 110, 150];
    for (props, size) in [(vec![], (96, 64)), (vec![Prop::Irot(3)], (64, 96))] {
        let plain = build(&Spec { props: props.clone(), ..Spec::new(96, 64, &photo) });
        let bytes = build(&Spec { props, exif: Some(heic_camera_exif("2026:10:18 13:00:00")), ..Spec::new(96, 64, &photo) });
        assert_eq!(lightcraft_meta::extract(&bytes).orientation, Some(lightcraft_geom::Orientation::Rotate90));
        if lightcraft_codecs::Format::Heif.can_decode() {
            let header = lightcraft_codecs::read_header(&bytes).unwrap();
            assert_eq!((header.width, header.height, header.orientation), (size.0, size.1, 1));
            let info = crate::files::probe_bytes("rotated.HEIC", &bytes).unwrap();
            assert_eq!((info.width, info.height), size);
            let (image, _) = crate::files::load_bytes(&bytes, 96).unwrap();
            let (without_exif, _) = crate::files::load_bytes(&plain, 96).unwrap();
            assert_eq!((image.width, image.height), (size.0 as usize, size.1 as usize));
            assert_eq!(image.data, without_exif.data, "Exif must not turn the decoded pixels again");
        } else {
            assert!(crate::files::probe_bytes("rotated.HEIC", &bytes).unwrap_err().contains("isn't included in this build"));
            assert!(crate::files::load_bytes(&bytes, 96).unwrap_err().contains("isn't included in this build"));
        }
    }
}

/// A batch-edit recipe changes the imported photos' actual develop settings (not just an option
/// label), renders, is one undo step, and can be saved as a preset that stores only what it names.
#[test]
fn a_batch_edit_recipe_changes_imported_photos() {
    let src = temp_dir("recipe");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    let r = s
        .execute(
            "library.import",
            &json!({
                "paths": [src.to_string_lossy()],
                "recipe": [{"id": "light.exposure", "value": 0.5}, {"id": "color.vibrance", "value": 20}],
            }),
        )
        .unwrap();
    assert_eq!(ids(&r, "imported"), 2, "{r}");
    for p in s.catalog.photos() {
        assert_eq!(p.develop.light.exposure, 0.5, "{}", p.file_name);
        assert_eq!(p.develop.color.vibrance, 20.0, "{}", p.file_name);
        assert!(p.history.iter().any(|h| h.label == "Import adjustments"), "{}", p.file_name);
    }
    // the edit really renders (the recipe is applied to the settings, not only recorded)
    let id = s.catalog.photos().next().unwrap().id;
    assert!(s.render_now(id, 32, 32).is_ok());
    // saving the recipe as a preset keeps only the settings it names
    let p = s.execute("preset.saveRecipe", &json!({"name": "Warm Trip", "recipe": [{"id": "light.exposure", "value": 0.5}]})).unwrap();
    let saved = s.presets.iter().find(|x| x.id == p["id"].as_str().unwrap()).unwrap();
    assert_eq!(saved.settings.pointer("/light/exposure"), Some(&json!(0.5)), "{}", saved.settings);
    assert!(saved.settings.get("color").is_none(), "an unnamed group is not stored: {}", saved.settings);
    // one undo step for the whole import
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0);
    let _ = std::fs::remove_dir_all(&src);
}

/// A malformed recipe, or one naming a control a recipe may not name, is refused before anything
/// is imported, and by the command that saves one: unknown ids, controls that belong to one photo,
/// geometry and crop controls (the slider refits the crop around them), white balance (a
/// temperature means something else on each kind of file), and lists longer than the control list.
#[test]
fn a_bad_recipe_is_refused() {
    let mut s = Session::new().with_fs();
    let err = s.execute("library.import", &json!({"paths": ["/nonexistent-lc"], "recipe": [{"id": "nope.nope", "value": 1}]})).unwrap_err();
    assert!(format!("{err}").contains("unknown recipe control"), "{err}");
    let err = s.execute("library.import", &json!({"paths": ["/nonexistent-lc"], "recipe": "x"})).unwrap_err();
    assert!(format!("{err}").contains("recipe"), "{err}");
    assert_eq!(s.catalog.len(), 0);
    let too_many: Vec<Value> = (0..lightcraft_develop::controls::CONTROLS.len() + 1).map(|_| json!({"id": "light.exposure", "value": 1})).collect();
    for (bad, why) in [
        (json!([{"value": 1}]), "needs an `id`"),
        (json!([{"id": "light.exposure"}]), "numeric"),
        (json!([{"id": "light.exposure", "value": "high"}]), "numeric"),
        (json!([7]), "needs an `id`"),
        (json!([{"id": "pointColor.0.hueShift", "value": 5}]), "unknown recipe control"),
        (json!([{"id": "redEye.0.pupilSize", "value": 5}]), "unknown recipe control"),
        (json!([{"id": "crop.angle", "value": 5}]), "geometry"),
        (json!([{"id": "geometry.rotate", "value": 5}]), "geometry"),
        (json!([{"id": "wb.temp", "value": 5200}]), "white balance"),
        (json!([{"id": "wb.tint", "value": 5}]), "white balance"),
        (json!([{"id": "light.exposure", "value": 1}, {"id": "crop.angle", "value": 5}]), "geometry"),
        (json!(too_many), "at most"),
    ] {
        let err = s.execute("library.import", &json!({"paths": ["/nonexistent-lc"], "recipe": bad})).unwrap_err().to_string();
        assert!(err.contains(why), "{why}: {err}");
        let before = s.presets.len();
        let err = s.execute("preset.saveRecipe", &json!({"name": "Bad", "recipe": bad})).unwrap_err().to_string();
        assert!(err.contains(why), "{why}: {err}");
        assert_eq!(s.presets.len(), before, "nothing saved for {why}");
    }
    // the job itself refuses what the command would (a recipe built in code, not from JSON)
    let opts = crate::import::ImportOptions { recipe: vec![("crop.angle".into(), 5.0)], ..Default::default() };
    assert!(crate::import::ImportJob::new(&mut s, opts).is_err());
    // no name, a name that is too long, or nothing in the recipe: no preset
    let one = json!([{"id": "light.exposure", "value": 1}]);
    for params in [json!({"recipe": one}), json!({"name": "  ", "recipe": one}), json!({"name": "x".repeat(101), "recipe": one})] {
        assert!(s.execute("preset.saveRecipe", &params).is_err(), "{params}");
    }
    assert!(s.execute("preset.saveRecipe", &json!({"name": "x".repeat(100), "recipe": one})).is_ok(), "a name of 100 characters is fine");
    assert!(s.execute("preset.saveRecipe", &json!({"name": "Empty", "recipe": []})).is_err());
    assert!(s.execute("preset.saveRecipe", &json!({"name": "Empty"})).is_err());
    assert!(!s.presets.iter().any(|p| p.name == "Empty"));
}

/// The recipe's values go through the control specs like a slider's: past the range they stop at
/// it, for the photo and for the preset. A control named twice counts once, the last value wins.
#[test]
fn recipe_values_are_clamped_like_a_slider() {
    let src = temp_dir("recipe-clamp");
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    let recipe = json!([{"id": "light.exposure", "value": 1}, {"id": "light.exposure", "value": 99}, {"id": "light.contrast", "value": -1000}]);
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "recipe": recipe})).unwrap();
    let p = s.catalog.photos().next().unwrap();
    assert_eq!((p.develop.light.exposure, p.develop.light.contrast), (5.0, -100.0));
    let saved = s.execute("preset.saveRecipe", &json!({"name": "Clamped", "recipe": recipe})).unwrap();
    let saved = s.presets.iter().find(|x| x.id == saved["id"].as_str().unwrap()).unwrap();
    assert_eq!(saved.settings.pointer("/light/exposure"), Some(&json!(5.0)), "{}", saved.settings);
    assert_eq!(saved.settings.pointer("/light/contrast"), Some(&json!(-100.0)), "{}", saved.settings);
    let _ = std::fs::remove_dir_all(&src);
}

/// A session whose files probe as DNG raws shot at 4800 K, tint +12 (the pixels stay the PNG's;
/// nothing here renders them), to see what an import does to a raw's as-shot white balance.
fn session_with_raw_probe() -> Session {
    let mut s = Session::new().with_fs();
    let real = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let mut info = real(path)?;
        info.kind = lightcraft_catalog::MediaKind::Raw;
        info.format = "DNG".into();
        info.as_shot_wb = Some((4800.0, 12.0));
        Ok(info)
    }));
    s
}

#[test]
fn importing_denoise_settings_pins_the_default_and_keeps_an_explicit_sidecar_model() {
    use lightcraft_catalog::{Photo, Source};
    use lightcraft_develop::DenoiseModelPin;

    let src = temp_dir("denoise-import-pins");
    let mut s = session_with_raw_probe();
    let default = s.denoise_assignment_pin();
    let custom = DenoiseModelPin { id: "sidecar-model".into(), version: "2".into(), sha256: Some("a".repeat(64)) };
    let preset = s.execute("preset.saveRecipe", &json!({"name":"RAW denoise","recipe":[{"id":"enhance.denoise","value":25}]})).unwrap();
    s.import_defaults.raw_preset = Some(preset["id"].as_str().unwrap().to_string());

    for (seed, saved) in [(1, None), (2, Some(custom.clone()))] {
        let name = format!("raw-{seed}.png");
        let path = src.join(&name);
        write_png(&path, seed);
        let mut source = Photo::new(PhotoId(1), Source::File { path: name.clone() }, &name, "DNG", 48, 32, CLOCK);
        let edit = std::sync::Arc::make_mut(&mut source.develop);
        edit.enhance.denoise = 65.0;
        edit.enhance.denoise_on = Some(false);
        edit.enhance.denoise_model = saved.clone();
        std::fs::write(path.with_extension("xmp"), crate::sidecar::sidecar_packet(&source, &s.catalog)).unwrap();

        let result = s.execute("library.import", &json!({"paths":[path],"local":true,"recipe":[{"id":"light.exposure","value":0.5}]})).unwrap();
        assert_eq!(result["sidecars"], 1);
        let p = s.catalog.photo(PhotoId(result["imported"][0].as_u64().unwrap())).unwrap();
        let expected = saved.as_ref().unwrap_or(&default);
        assert_eq!(p.develop.enhance.denoise_model.as_ref(), Some(expected));
        assert_eq!(p.develop.enhance.denoise_on, Some(false));
        assert_eq!(p.history.last().unwrap().settings.enhance.denoise_model.as_ref(), Some(expected));
        assert_eq!(p.import_look.as_ref().unwrap().enhance.denoise_model.as_ref(), Some(&default));
        assert!(p.untouched_local(), "the browse baseline must include the imported selections");
    }
    let _ = std::fs::remove_dir_all(src);
}

fn import_one(s: &mut Session, path: &Path, recipe: Value) -> lightcraft_catalog::PhotoId {
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()], "recipe": recipe})).unwrap();
    lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap_or_else(|| panic!("{path:?} not imported: {r}")))
}

fn white_balance(s: &Session, id: lightcraft_catalog::PhotoId) -> lightcraft_develop::WhiteBalance {
    s.catalog.photo(id).unwrap().develop.wb
}

/// A recipe never touches white balance: a raw keeps the as-shot temperature, tint and scale it was
/// imported with, whatever else the recipe sets, and a recipe cannot name a temperature or tint.
#[test]
fn a_recipe_leaves_a_raws_as_shot_white_balance_alone() {
    use lightcraft_develop::{WbMode, WbScale};
    let src = temp_dir("recipe-wb");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = session_with_raw_probe();
    let plain = import_one(&mut s, &src.join("a.png"), json!([]));
    let w = white_balance(&s, plain);
    assert_eq!((w.mode, w.temp, w.tint, w.scale), (WbMode::AsShot, 4800.0, 12.0, WbScale::Kelvin), "{w:?}");
    let with = import_one(&mut s, &src.join("b.png"), json!([{"id": "light.exposure", "value": 0.5}, {"id": "color.vibrance", "value": 30}]));
    assert_eq!(white_balance(&s, with), w, "the as-shot white balance is as the import left it");
    assert_eq!(s.catalog.photo(with).unwrap().develop.light.exposure, 0.5);
    for id in ["wb.temp", "wb.tint"] {
        let err = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "recipe": [{"id": id, "value": 5200}]})).unwrap_err();
        assert!(err.to_string().contains("white balance"), "{err}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Saved as a preset and applied to a photo as it was imported, a recipe gives the settings
/// importing with it gives (for a raw too), and the preset holds a control the recipe sets to its
/// default: that is a reset, not "nothing named".
#[test]
fn a_recipe_saved_as_a_preset_gives_what_the_recipe_gives() {
    let src = temp_dir("recipe-preset");
    let recipes = [
        json!([{"id": "light.exposure", "value": 0.5}, {"id": "color.vibrance", "value": 20}]),
        json!([{"id": "light.exposure", "value": 99}]),
        json!([{"id": "detail.sharpenAmount", "value": 0}, {"id": "grain.amount", "value": 30}]),
        json!([{"id": "vignette.amount", "value": -25}, {"id": "effects.clarity", "value": 15}, {"id": "mixer.red.hue", "value": 10}]),
    ];
    let mut s = session_with_raw_probe();
    for (i, recipe) in recipes.iter().enumerate() {
        write_png(&src.join(format!("with{i}.png")), 2 * i as u8);
        write_png(&src.join(format!("plain{i}.png")), 2 * i as u8 + 1);
        let with = import_one(&mut s, &src.join(format!("with{i}.png")), recipe.clone());
        let plain = import_one(&mut s, &src.join(format!("plain{i}.png")), json!([]));
        let saved = s.execute("preset.saveRecipe", &json!({"name": format!("Recipe {i}"), "recipe": recipe})).unwrap();
        s.selection = crate::Selection::single(plain);
        s.execute("preset.apply", &json!({"id": saved["id"], "ids": [plain.0]})).unwrap();
        let (with, plain) = (s.catalog.photo(with).unwrap(), s.catalog.photo(plain).unwrap());
        assert_eq!(with.develop, plain.develop, "recipe {recipe}");
    }
    // the sharpening reset (a raw's default is 40) is in the preset although 0 is the control's default
    let reset = s.presets.iter().find(|p| p.name == "Recipe 2").unwrap();
    assert_eq!(reset.settings.pointer("/detail/sharpen_amount"), Some(&json!(0.0)), "{}", reset.settings);
    assert_eq!(s.catalog.photos().find(|p| p.file_name == "with2.png").unwrap().develop.detail.sharpen_amount, 0.0);
    let _ = std::fs::remove_dir_all(&src);
}

/// The recipe applies to the photos an import adds. A file the library has (by path or by
/// content), a trashed one that comes back, and a browsed one that joins keep their own
/// settings; a trashed one imported afresh is a new photo and gets the recipe.
#[test]
fn a_recipe_only_touches_the_photos_an_import_adds() {
    let src = temp_dir("recipe-skipped");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    write_png(&src.join("c.png"), 3);
    std::fs::copy(src.join("a.png"), src.join("a-copy.png")).unwrap(); // same bytes as a
    let recipe = json!([{"id": "color.vibrance", "value": 20}]);
    let adjusted = |s: &Session, name: &str| {
        let p = s.catalog.photos().find(|p| p.file_name == name && !p.deleted).unwrap_or_else(|| panic!("no {name}"));
        (p.develop.color.vibrance, p.history.iter().any(|h| h.label == "Import adjustments"))
    };

    let mut s = Session::new().with_fs();
    let first = import_one(&mut s, &src.join("a.png"), json!([]));
    s.selection = crate::Selection::single(first);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
    let a_before = s.catalog.photo(first).unwrap().develop.clone();

    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "recipe": recipe})).unwrap();
    assert_eq!(ids(&r, "imported"), 2, "{r}"); // b and c
    assert_eq!(ids(&r, "duplicates"), 2, "{r}"); // a (same path) and a-copy (same content)
    assert_eq!(adjusted(&s, "b.png"), (20.0, true));
    assert_eq!(adjusted(&s, "c.png"), (20.0, true));
    assert_eq!(adjusted(&s, "a.png"), (0.0, false), "a duplicate is not edited");
    assert_eq!(s.catalog.photo(first).unwrap().develop, a_before, "nor is the photo it duplicates");
    assert_eq!(s.catalog.len(), 3);

    // in Recently Deleted: restored with its own settings, no recipe
    s.execute("photo.delete", &json!({"ids": [first.0]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()], "recipe": recipe})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "restored")), (0, 1), "{r}");
    assert_eq!(s.catalog.photo(first).unwrap().develop, a_before, "a restored photo keeps its edits");
    assert!(!s.catalog.photo(first).unwrap().history.iter().any(|h| h.label == "Import adjustments"));

    // …imported afresh, it is a new photo and gets the recipe
    s.execute("photo.delete", &json!({"ids": [first.0]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()], "recipe": recipe, "onDeleted": "fresh"})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(adjusted(&s, "a.png"), (20.0, true));

    // browsed first (Local), then imported: the record joins the library as it is, as it does for
    // a preset or keywords
    let other = temp_dir("recipe-browsed");
    write_png(&other.join("d.png"), 4);
    s.execute("library.browse", &json!({"path": other.to_string_lossy()})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [other.join("d.png").to_string_lossy()], "recipe": recipe})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(adjusted(&s, "d.png"), (0.0, false), "a browsed photo that joins keeps its own settings");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&other);
}

/// A saved recipe never takes another preset's id: with presets A and B, A deleted, a recipe saved
/// as "B" is its own preset and applying it applies the recipe, not the older B. Saving the same
/// recipe under the same name again is that preset, and the presets are in presets.json.
#[test]
fn saved_recipe_presets_get_distinct_ids_and_survive_reopening() {
    let lib = temp_dir("recipe-presets-lib");
    let src = temp_dir("recipe-presets-src");
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let photo = import_one(&mut s, &src.join("a.png"), json!([]));
    s.selection = crate::Selection::single(photo);
    let create = |s: &mut Session, name: &str| s.execute("preset.create", &json!({"name": name})).unwrap()["id"].as_str().unwrap().to_string();
    let (a, old_b) = (create(&mut s, "A"), create(&mut s, "B"));
    s.execute("preset.delete", &json!({"id": a})).unwrap();
    let recipe = json!([{"id": "light.exposure", "value": 0.7}]);
    let saved = s.execute("preset.saveRecipe", &json!({"name": "B", "group": "User Presets", "recipe": recipe})).unwrap();
    let new_b = saved["id"].as_str().unwrap().to_string();
    assert_ne!(new_b, old_b);
    let mut all: Vec<&str> = s.presets.iter().map(|p| p.id.as_str()).collect();
    let n = all.len();
    all.sort();
    all.dedup();
    assert_eq!(all.len(), n, "every preset has its own id");
    s.execute("preset.apply", &json!({"id": new_b})).unwrap();
    assert_eq!(s.catalog.photo(photo).unwrap().develop.light.exposure, 0.7, "the saved recipe is what gets applied");
    // the same recipe, name and group: the preset it already is
    let again = s.execute("preset.saveRecipe", &json!({"name": "B", "group": "User Presets", "recipe": recipe})).unwrap();
    assert_eq!(again["id"], saved["id"]);
    assert_eq!(s.presets.iter().filter(|p| p.name == "B").count(), 2);
    drop(s);

    let mut t = Session::new().with_fs();
    t.open_library(&lib, false).unwrap();
    let mut bs: Vec<&str> = t.presets.iter().filter(|p| p.name == "B").map(|p| p.id.as_str()).collect();
    bs.sort();
    let mut expected = [old_b.as_str(), new_b.as_str()];
    expected.sort();
    assert_eq!(bs, expected, "both are still there after reopening");
    assert!(!t.presets.iter().any(|p| p.name == "A"), "the deleted one stays deleted");
    drop(t);
    let _ = std::fs::remove_dir_all(&lib);
    let _ = std::fs::remove_dir_all(&src);
}

/// Both commands are in the command list with their parameters documented, which is where the
/// control channel, the CLI and MCP's `command_list` read them.
#[test]
fn the_recipe_commands_are_listed_with_their_parameters() {
    let s = Session::new();
    let commands = s.commands();
    let import = commands.iter().find(|c| c.id == "library.import").unwrap();
    assert!(import.params.contains("recipe?: [{id:") && import.params.contains("Import adjustments"), "{}", import.params);
    assert!(import.params.contains("no white balance, geometry or crop") && import.params.contains("is not changed"), "{}", import.params);
    let save = commands.iter().find(|c| c.id == "preset.saveRecipe").expect("preset.saveRecipe is a command");
    assert!(save.enabled && save.params.contains("recipe: [{id:") && save.params.contains("name"), "{}", save.params);
}

/// A saved recipe that resets an HDR control to its default is applied as the recipe would apply it:
/// alone, and next to another adjustment, on a photo whose HDR settings are not the default.
#[test]
fn a_saved_hdr_reset_applies_to_existing_hdr_settings() {
    let mut s = Session::new();
    for recipe in [json!([{"id": "hdr.maxEv", "value": 3}]), json!([{"id": "hdr.maxEv", "value": 3}, {"id": "light.exposure", "value": 0.5}])] {
        let p = s.execute("preset.saveRecipe", &json!({"name": format!("Reset {recipe}"), "recipe": recipe})).unwrap();
        let saved = s.presets.iter().find(|x| x.id == p["id"].as_str().unwrap()).unwrap().settings.clone();
        let mut base = lightcraft_develop::DevelopSettings::default();
        base.hdr.enabled = true;
        base.hdr.max_ev = 1.5;
        let out = lightcraft_develop::apply_partial(&base, &saved, 1.0);
        assert_eq!(out.hdr.max_ev, 3.0, "{saved}");
        assert!(out.hdr.enabled, "the reset leaves the other HDR settings alone: {saved}");
        let want_exposure = if recipe.as_array().unwrap().len() > 1 { 0.5 } else { base.light.exposure };
        assert_eq!(out.light.exposure, want_exposure, "{saved}");
    }
}

/// A folder's one spelling: `.` is the current folder, `.` and `..` are taken out, never above the
/// root (CodeRabbit on #3055 / #3080).
#[test]
fn a_browsed_folder_has_one_spelling() {
    use crate::import::browse_path;
    let root = std::env::temp_dir();
    assert_eq!(browse_path(&root.join("lib").join("..").join("outside")).unwrap(), root.join("outside"));
    assert_eq!(browse_path(&root.join(".").join("a").join(".").join("b")).unwrap(), root.join("a").join("b"));
    let top: PathBuf = root.ancestors().last().map(Path::to_path_buf).unwrap_or_default();
    assert_eq!(browse_path(&top.join("..").join("x")).unwrap(), top.join("x"), "never above the root");
    assert_eq!(browse_path(Path::new(".")).unwrap(), std::env::current_dir().unwrap(), "`.` is the current folder");
    assert_eq!(browse_path(Path::new("a/..")).unwrap(), std::env::current_dir().unwrap());
    // the UI's spelling, without the disk: the same where no link comes before a `..`
    let by_name = crate::import::browse_spelling(&root.join("lib").join("..").join("outside")).unwrap();
    assert_eq!(by_name, root.join("outside"));
    assert_eq!(crate::import::browse_spelling(Path::new(".")).unwrap(), std::env::current_dir().unwrap());
}

/// `link/..` is the folder the system reads (POSIX: above where the link points; Windows: the
/// folder holding the link): browsing it lists what the system lists there (CodeRabbit on #3055 /
/// #3077 / #3080).
#[test]
fn a_link_before_dotdot_names_the_folder_the_system_reads() {
    let dir = temp_dir("browse-link-dotdot");
    std::fs::create_dir_all(dir.join("real").join("sub")).unwrap();
    write_png(&dir.join("real").join("in-real.png"), 1);
    write_png(&dir.join("beside-link.png"), 2);
    let link = dir.join("link");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(dir.join("real").join("sub"), &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(dir.join("real").join("sub"), &link);
    if let Err(e) = made {
        lightcraft_testkit::skip!(System, "can't make a folder link here: {e}");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let mut s = Session::new().with_fs();
    let (input, _) = crate::import::ScanInput::new(&mut s, &[]);
    let through = link.join("..");
    let names = |v: Vec<String>| v.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>();
    let listed = names(crate::import::browse_files(&input, &through.to_string_lossy(), false).unwrap());
    let mut system: Vec<String> =
        std::fs::read_dir(&through).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".png")).collect();
    system.sort();
    assert_eq!(listed, system, "{}", through.display());
    #[cfg(unix)]
    assert_eq!(listed, ["in-real.png"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A broken link before `..` is an error, not the link's own folder by name: the system can't read
/// `broken/..` either (CodeRabbit on #3577).
#[cfg(unix)]
#[test]
fn a_broken_link_before_dotdot_is_an_error() {
    let dir = temp_dir("browse-broken-link-dotdot");
    std::fs::create_dir_all(&dir).unwrap();
    let link = dir.join("broken");
    std::os::unix::fs::symlink(dir.join("nowhere"), &link).unwrap();
    assert!(crate::import::browse_path(&link.join("..")).is_err());
    // without reading the disk the spelling is still the folder by name
    assert_eq!(crate::import::browse_spelling(&link.join("..")).unwrap(), dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reload_relinked_virtual_copy_reads_its_own_file() {
    reload_relinked_virtual_copy(true);
}

#[test]
fn reload_original_leaves_relinked_virtual_copy_unchanged() {
    reload_relinked_virtual_copy(false);
}

#[test]
fn reload_copy_refreshes_family_and_keeps_the_metadata_target() {
    reload_copy_family_metadata(false);
}

#[test]
fn reload_selected_copies_fill_metadata_after_deduplication() {
    reload_copy_family_metadata(true);
}

/// An older Reload that finishes after a newer one only fills what the photos lack: a Reload of a virtual copy (with a
/// name of its own) started first and finished after a Reload of only the original read the same bytes, and the copy
/// keeps its name in either completion order (#4182).
#[test]
fn an_older_reload_does_not_replace_a_copys_own_names() {
    use crate::cmd::reload;
    for newer_first in [true, false] {
        let dir = super::TestDir::new(&format!("reload-older-copy-names-{newer_first}"));
        let path = dir.join("original.png");
        write_png(&path, 10);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let original = s.active().unwrap();
        let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap()["ids"][0].as_u64().unwrap());
        for (id, camera) in [(original, "Old Body"), (copy, "My Body")] {
            let mut meta = s.catalog.photo(id).unwrap().meta.clone();
            meta.camera = camera.into();
            s.catalog.apply(lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        }
        let read = |s: &mut Session, id: PhotoId| {
            let items = reload::plan(s, &json!({"ids": [id.0]})).unwrap();
            let mut info = reload::file_probe(s).unwrap()(&path.to_string_lossy()).unwrap();
            info.meta.camera = "New Body".into();
            (items, info)
        };
        let (older, older_info) = read(&mut s, copy);
        let (newer, newer_info) = read(&mut s, original);
        if newer_first {
            reload::apply(&mut s, newer, vec![Ok(newer_info)]).unwrap();
            reload::apply(&mut s, older, vec![Ok(older_info)]).unwrap();
        } else {
            reload::apply(&mut s, older, vec![Ok(older_info)]).unwrap();
            reload::apply(&mut s, newer, vec![Ok(newer_info)]).unwrap();
        }
        let camera = |id| s.catalog.photo(id).unwrap().meta.camera.clone();
        assert_eq!(camera(original), "New Body", "newer first: {newer_first}");
        // the copy's own Reload, applied while it was current, takes the file's name; applied after the newer one it
        // only fills gaps
        assert_eq!(camera(copy), if newer_first { "My Body" } else { "New Body" }, "newer first: {newer_first}");
    }
}

fn reload_copy_family_metadata(select_sibling: bool) {
    use crate::cmd::reload;
    let dir = super::TestDir::new(&format!("reload-copy-family-{select_sibling}"));
    let path = dir.join("original.png");
    write_png(&path, 10);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let original = s.active().unwrap();
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap();
    let sibling = PhotoId(r["ids"][0].as_u64().unwrap());
    s.execute("develop.set", &json!({"ids": [copy.0], "control": "light.exposure", "value": 0.7})).unwrap();
    let before: Vec<_> = [original, copy, sibling].map(|id| s.catalog.photo(id).unwrap().clone()).into();
    let old_items = reload::plan(&mut s, &json!({"ids": [original.0]})).unwrap();
    let old_info = reload::file_probe(&s).unwrap()(&path.to_string_lossy()).unwrap();
    write_png(&path, 200);
    let targets = if select_sibling { vec![copy.0, sibling.0, copy.0, sibling.0] } else { vec![copy.0, copy.0] };
    let items = reload::plan(&mut s, &json!({"ids": targets})).unwrap();
    assert_eq!(items.len(), 1, "one probe per shared file");
    assert_eq!(items[0].id, copy, "keep the explicit metadata target");
    assert_eq!(items[0].metadata_targets.len(), if select_sibling { 2 } else { 1 }, "each selected photo counts once");
    let mut info = reload::file_probe(&s).unwrap()(&path.to_string_lossy()).unwrap();
    info.meta.camera = "new camera metadata".into();
    let changed = reload::apply(&mut s, items, vec![Ok(info)]).unwrap().reloaded;
    assert_eq!(changed.len(), 3);
    for old in &before {
        let new = s.catalog.photo(old.id).unwrap();
        assert_ne!(new.content_hash, old.content_hash);
        assert_eq!(new.develop, old.develop);
        assert_eq!(new.meta.camera, if old.id == copy || (select_sibling && old.id == sibling) { "new camera metadata" } else { "" });
    }
    assert!(
        reload::apply(&mut s, old_items, vec![Ok(old_info)]).unwrap().reloaded.is_empty(),
        "the newer copy reload supersedes its original's old result"
    );
    s.execute("edit.undo", &json!({})).unwrap();
    for old in &before {
        assert_eq!(s.catalog.photo(old.id).unwrap(), old);
    }
    s.execute("edit.redo", &json!({})).unwrap();
    for old in &before {
        assert_ne!(s.catalog.photo(old.id).unwrap().content_hash, old.content_hash);
    }
}

/// The camera and lens names the files state now (a Make or lens name fixed with a metadata editor) reach the photos Reload reads and their virtual copies, in one undo step (#4182): the camera filter then
/// lists one body where the old Make and the new one listed it twice, and a lens profile missed under the old names is
/// looked up again. A second reload changes nothing.
#[test]
fn reload_gives_photos_and_copies_the_names_their_files_state() {
    use crate::cmd::reload;
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("reload-file-names");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 10);
    write_png(&b, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    let id_of = |s: &Session, path: &Path| s.catalog.photos().find(|p| p.library_file() == Some(path.to_string_lossy().as_ref())).unwrap().id;
    let (pa, pb) = (id_of(&s, &a), id_of(&s, &b));
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [pa.0]})).unwrap()["ids"][0].as_u64().unwrap());
    for id in [pa, pb, copy] {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        (meta.make, meta.camera) = ("OLYMPUS".into(), "OLYMPUS E-M5".into());
        (meta.lens_make, meta.lens) = ("Old Lens Maker".into(), "Old Zoom".into());
        s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    // a photo imported since, from a fixed file
    let mut fixed = s.catalog.photo(pb).unwrap().as_ref().clone();
    fixed.id = PhotoId(9_000);
    fixed.source = lightcraft_catalog::Source::File { path: dir.join("new.png").to_string_lossy().into() };
    (fixed.meta.make, fixed.meta.camera) = ("OLYMPUS IMAGING CORP.".into(), "OLYMPUS IMAGING CORP. E-M5".into());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(fixed) }).unwrap();
    let cameras =
        |s: &Session| s.catalog.photos().filter(|p| p.in_library()).map(|p| p.meta.camera.clone()).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(cameras(&s).len(), 2, "the old Make and the new one name the body twice");
    let before: Vec<_> = [pa, pb, copy].into_iter().map(|id| s.catalog.photo(id).unwrap().clone()).collect();
    // a.png states a new Make and lens name and no lens make; b.png states only a new lens make
    let read = |s: &mut Session| {
        let items = reload::plan(s, &json!({"ids": [pa.0, pb.0]})).unwrap();
        let infos = items
            .iter()
            .map(|item| {
                let mut info = reload::file_probe(s).unwrap()(&item.path).unwrap();
                if item.path == a.to_string_lossy() {
                    (info.meta.make, info.meta.camera) = ("OLYMPUS IMAGING CORP.".into(), "OLYMPUS IMAGING CORP. E-M5".into());
                    info.meta.lens = "New Zoom".into();
                } else {
                    (info.meta.make, info.meta.camera) = ("OLYMPUS".into(), "OLYMPUS E-M5".into());
                    info.meta.lens_make = "New Lens Maker".into();
                }
                Ok(info)
            })
            .collect();
        reload::apply(s, items, infos).unwrap().reloaded
    };
    let reloaded = read(&mut s);
    assert_eq!(reloaded.len(), 3, "{reloaded:?}");
    for id in [pa, copy] {
        let m = &s.catalog.photo(id).unwrap().meta;
        assert_eq!((m.make.as_str(), m.camera.as_str(), m.lens.as_str()), ("OLYMPUS IMAGING CORP.", "OLYMPUS IMAGING CORP. E-M5", "New Zoom"));
        assert_eq!(m.lens_make, "Old Lens Maker", "a name the file does not state is kept");
    }
    let m = &s.catalog.photo(pb).unwrap().meta;
    assert_eq!((m.camera.as_str(), m.lens_make.as_str(), m.lens.as_str()), ("OLYMPUS E-M5", "New Lens Maker", "Old Zoom"));
    for id in [pa, pb, copy] {
        let checked = &s.catalog.photo(id).unwrap().lens_checked;
        assert!(!checked.contains("old"), "the miss under the old names is forgotten: {id:?} {checked}");
    }
    let mut after = cameras(&s);
    after.remove("OLYMPUS E-M5");
    assert_eq!(after.len(), 1, "a.png's body is named once: {after:?}");
    assert!(read(&mut s).is_empty(), "a second reload changes nothing");
    s.execute("edit.undo", &json!({})).unwrap();
    for old in &before {
        assert_eq!(s.catalog.photo(old.id).unwrap(), old, "one undo step gives every photo its names back");
    }
}

/// Reload leaves the names of a photo whose original is offline, and of its virtual copy, as they are (#4182).
#[test]
fn reload_keeps_the_names_of_offline_originals() {
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("reload-offline-names");
    let a = dir.join("a.png");
    write_png(&a, 10);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    for id in [id, copy] {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        (meta.camera, meta.lens) = ("Body".into(), "Zoom".into());
        s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let before: Vec<_> = [id, copy].into_iter().map(|id| s.catalog.photo(id).unwrap().clone()).collect();
    std::fs::remove_file(&a).unwrap();
    let r = s.execute("photo.reload", &json!({"ids": [id.0, copy.0], "wait": true})).unwrap();
    assert!(r["reloaded"].as_array().is_some_and(|ids| ids.is_empty()), "nothing was read: {r}");
    assert!(r["failed"].as_array().is_some_and(|failed| !failed.is_empty()), "the offline file is reported: {r}");
    for old in &before {
        assert_eq!(s.catalog.photo(old.id).unwrap().meta, old.meta);
    }
}

/// Reloading only a virtual copy moves the whole family to the names the file states, measured against the names its
/// original had stored, not against the copy that was read: a copy with an empty camera read first left its original
/// with the old name, so the camera filter listed the body twice (#4182). A copy with a name of its own keeps it.
#[test]
fn reloading_only_a_copy_gives_its_original_the_files_names() {
    use crate::cmd::reload;
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("reload-copy-names");
    let a = dir.join("a.png");
    write_png(&a, 10);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let original = s.active().unwrap();
    let copy = |s: &mut Session| PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let (empty, shared, own) = (copy(&mut s), copy(&mut s), copy(&mut s));
    for (id, camera) in [(original, "Old Body"), (empty, ""), (shared, "Old Body"), (own, "Own Body")] {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.camera = camera.into();
        s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let items = reload::plan(&mut s, &json!({"ids": [empty.0]})).unwrap();
    let infos = items
        .iter()
        .map(|item| {
            let mut info = reload::file_probe(&s).unwrap()(&item.path).unwrap();
            info.meta.camera = "New Body".into();
            Ok(info)
        })
        .collect();
    reload::apply(&mut s, items, infos).unwrap();
    let camera = |id: PhotoId| s.catalog.photo(id).unwrap().meta.camera.clone();
    for id in [original, empty, shared] {
        assert_eq!(camera(id), "New Body", "{id:?} follows the file");
    }
    assert_eq!(camera(own), "Own Body", "a copy's own name stays");
    assert!(s.catalog.photos().all(|p| p.meta.camera != "Old Body"), "the old name is gone from the family");
}

/// Reloading one of two copies whose original was relinked to another file moves the other copy too: a copy is measured
/// against the names of the family members that share its file, not against its original's other file (#4182).
#[test]
fn reloading_one_copy_of_a_relinked_original_moves_the_other_copy() {
    use crate::cmd::reload;
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("reload-copies-of-relinked");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 10);
    write_png(&b, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let original = s.active().unwrap();
    let copy = |s: &mut Session| PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let (read, other) = (copy(&mut s), copy(&mut s));
    s.execute("photo.relink", &json!({"id": original.0, "path": b.to_string_lossy()})).unwrap();
    for (id, camera) in [(original, "Other Body"), (read, "Old Body"), (other, "Old Body")] {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.camera = camera.into();
        s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let on_a = |s: &Session, id: PhotoId| s.catalog.photo(id).unwrap().library_file() == Some(a.to_string_lossy().as_ref());
    assert!(!on_a(&s, original) && on_a(&s, read) && on_a(&s, other), "only the original moved to b.png");
    let items = reload::plan(&mut s, &json!({"ids": [read.0]})).unwrap();
    let infos = items
        .iter()
        .map(|item| {
            let mut info = reload::file_probe(&s).unwrap()(&item.path).unwrap();
            info.meta.camera = "New Body".into();
            Ok(info)
        })
        .collect();
    reload::apply(&mut s, items, infos).unwrap();
    let camera = |id: PhotoId| s.catalog.photo(id).unwrap().meta.camera.clone();
    assert_eq!(camera(read), "New Body", "the copy read takes the file's name");
    assert_eq!(camera(other), camera(read), "both copies of a.png list one body");
    assert_eq!(camera(original), "Other Body", "the original on another file keeps its name");
}

/// A selected copy removed while its file is read leaves no name to measure the other copy against, when the original
/// is on another file: the other copy keeps every name, its own too (#4182).
#[test]
fn a_reload_whose_selected_copy_is_gone_keeps_the_other_copys_names() {
    use crate::cmd::reload;
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("reload-selected-copy-gone");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 10);
    write_png(&b, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let original = s.active().unwrap();
    let copy = |s: &mut Session| PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let (selected, other) = (copy(&mut s), copy(&mut s));
    s.execute("photo.relink", &json!({"id": original.0, "path": b.to_string_lossy()})).unwrap();
    let mut meta = s.catalog.photo(other).unwrap().meta.clone();
    meta.camera = "Own Body".into();
    s.catalog.apply(Op::SetMeta { id: other, meta: Box::new(meta) }).unwrap();
    let items = reload::plan(&mut s, &json!({"ids": [selected.0]})).unwrap();
    let mut info = reload::file_probe(&s).unwrap()(&a.to_string_lossy()).unwrap();
    info.meta.camera = "New Body".into();
    s.catalog.apply(Op::RemovePhoto { id: selected }).unwrap();
    reload::apply(&mut s, items, vec![Ok(info)]).unwrap();
    assert_eq!(s.catalog.photo(other).unwrap().meta.camera, "Own Body");
}

/// Relink to a replacement file (other content) takes its names, except a lens name a lens profile chosen by hand gave
/// the photo (its lens make follows the file) and a device the file names only as the photo's film camera or lens (#4182).
#[test]
fn relink_to_a_replacement_keeps_a_chosen_lens_name_and_the_device_of_film_gear() {
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("relink-names");
    let (a, b, replacement) = (dir.join("a.png"), dir.join("b.png"), dir.join("replacement.png"));
    write_png(&a, 10);
    write_png(&b, 20);
    write_png(&replacement, 30);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    let id_of = |s: &Session, path: &Path| s.catalog.photos().find(|p| p.library_file() == Some(path.to_string_lossy().as_ref())).unwrap().id;
    let (chosen, film) = (id_of(&s, &a), id_of(&s, &b));
    for id in [chosen, film] {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        (meta.camera, meta.make) = ("Device Body".into(), "Device Maker".into());
        (meta.lens, meta.lens_make) = ("Old Zoom".into(), "Old Lens Maker".into());
        if id == film {
            (meta.film_camera, meta.film_lens) = ("Film Body".into(), "Film Lens".into());
        }
        s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    // a virtual copy of the scan without its original's film notes
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [film.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let mut meta = s.catalog.photo(copy).unwrap().meta.clone();
    (meta.film_camera, meta.film_lens) = Default::default();
    s.catalog.apply(Op::SetMeta { id: copy, meta: Box::new(meta) }).unwrap();
    let lens = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Chosen, ..Default::default() };
    s.catalog.apply(Op::SetEmbeddedLens { id: chosen, lens: Some(Box::new(lens)) }).unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(|_| {
        let mut info = crate::media::ProbeInfo { content_hash: Some("replacement".into()), ..Default::default() };
        (info.meta.camera, info.meta.make) = ("Film Body".into(), "File Maker".into());
        (info.meta.lens, info.meta.lens_make) = ("Film Lens".into(), "File Lens Maker".into());
        Ok(info)
    }));
    s.execute("photo.relink", &json!({"id": film.0, "path": replacement.to_string_lossy()})).unwrap();
    let m = &s.catalog.photo(film).unwrap().meta;
    assert_eq!((m.camera.as_str(), m.make.as_str()), ("Device Body", "Device Maker"), "the film camera is not the device");
    assert_eq!((m.lens.as_str(), m.lens_make.as_str()), ("Old Zoom", "Old Lens Maker"), "the film lens is not the device's");
    s.execute("photo.relink", &json!({"id": copy.0, "path": replacement.to_string_lossy()})).unwrap();
    let m = &s.catalog.photo(copy).unwrap().meta;
    assert_eq!((m.camera.as_str(), m.lens.as_str()), ("Device Body", "Old Zoom"), "nor for its virtual copy");
    s.media.file_probe = Some(std::sync::Arc::new(|_| {
        let mut info = crate::media::ProbeInfo { content_hash: Some("replacement".into()), ..Default::default() };
        (info.meta.camera, info.meta.make) = ("File Body".into(), "File Maker".into());
        (info.meta.lens, info.meta.lens_make) = ("File Zoom".into(), "File Lens Maker".into());
        Ok(info)
    }));
    s.execute("photo.relink", &json!({"id": chosen.0, "path": replacement.to_string_lossy()})).unwrap();
    let m = &s.catalog.photo(chosen).unwrap().meta;
    assert_eq!(m.lens, "Old Zoom", "the chosen profile's lens name stays");
    assert_eq!((m.camera.as_str(), m.make.as_str(), m.lens_make.as_str()), ("File Body", "File Maker", "File Lens Maker"));
}

fn reload_relinked_virtual_copy(from_copy: bool) {
    let dir = super::TestDir::new(&format!("reload-relinked-copy-{from_copy}"));
    let original_path = dir.join("original.png");
    let copy_path = dir.join("other.png");
    write_png(&original_path, 10);
    write_png(&copy_path, 20);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original_path.to_string_lossy()]})).unwrap();
    let original = PhotoId(r["imported"][0].as_u64().unwrap());
    let mut copies = Vec::new();
    for _ in 0..2 {
        let r = s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap();
        copies.push(PhotoId(r["ids"][0].as_u64().unwrap()));
    }
    let (copy, sibling) = (copies[0], copies[1]);
    s.execute("photo.relink", &json!({"id": copy.0, "path": copy_path.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap().copy_of, Some(original));
    let before: Vec<_> = [original, sibling, copy].into_iter().map(|id| s.catalog.photo(id).unwrap().clone()).collect();
    write_png(&original_path, 100);
    write_png(&copy_path, 200);

    if from_copy {
        // A relinked copy keeps its own probe; same-file siblings still share one original probe.
        let items = crate::cmd::reload::plan(&mut s, &json!({"ids": [copy.0, original.0, sibling.0]})).unwrap();
        assert_eq!(items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![copy, original]);
        assert_eq!(items[0].path, copy_path.to_string_lossy());
        assert_eq!(items[1].path, original_path.to_string_lossy());
    }
    let target = if from_copy { copy } else { original };
    let changed = if from_copy { vec![copy] } else { vec![original, sibling] };
    let r = s.execute("photo.reload", &json!({"ids": [target.0]})).unwrap();
    assert_eq!(r["reloaded"], json!(changed.iter().map(|id| id.0).collect::<Vec<_>>()));
    for old in &before {
        let new = s.catalog.photo(old.id).unwrap();
        if changed.contains(&old.id) {
            assert_ne!(new.content_hash, old.content_hash);
            assert_eq!(new.develop, old.develop);
        } else {
            assert_eq!(new, old, "a photo using another file stays unchanged");
        }
    }
    s.execute("edit.undo", &json!({})).unwrap();
    for old in &before {
        assert_eq!(s.catalog.photo(old.id).unwrap(), old, "reload remains one undo step");
    }
}

#[test]
fn reload_ticket_stays_with_its_file_after_a_copy_is_relinked() {
    use crate::cmd::reload;
    let dir = super::TestDir::new("reload-relinked-ticket");
    let original_path = dir.join("original.png");
    let other_path = dir.join("other.png");
    write_png(&original_path, 10);
    write_png(&other_path, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [original_path.to_string_lossy()]})).unwrap();
    let original = s.active().unwrap();
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    s.execute("photo.relink", &json!({"id": copy.0, "path": other_path.to_string_lossy()})).unwrap();
    write_png(&original_path, 100);
    let original_items = reload::plan(&mut s, &json!({"ids": [original.0]})).unwrap();
    let original_info = reload::file_probe(&s).unwrap()(&original_path.to_string_lossy()).unwrap();
    let expected = original_info.content_hash.clone();
    let copy_items = reload::plan(&mut s, &json!({"ids": [copy.0]})).unwrap();
    let copy_info = reload::file_probe(&s).unwrap()(&other_path.to_string_lossy()).unwrap();
    reload::apply(&mut s, copy_items, vec![Ok(copy_info)]).unwrap();
    s.execute("photo.relink", &json!({"id": copy.0, "path": original_path.to_string_lossy()})).unwrap();

    let changed = reload::apply(&mut s, original_items, vec![Ok(original_info)]).unwrap().reloaded;
    assert!(changed.contains(&original), "a newer read of another file must not supersede this result");
    assert_eq!(s.catalog.photo(original).unwrap().content_hash, expected);
    assert_eq!(s.catalog.photo(copy).unwrap().content_hash, expected);
}

#[test]
fn reload_keeps_selected_targets_when_the_probe_representative_relinks() {
    use crate::cmd::reload;
    let dir = super::TestDir::new("reload-relinked-representative");
    let original_path = dir.join("original.png");
    let other_path = dir.join("other.png");
    write_png(&original_path, 10);
    write_png(&other_path, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [original_path.to_string_lossy()]})).unwrap();
    let original = s.active().unwrap();
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    let items = reload::plan(&mut s, &json!({"ids": [copy.0, original.0]})).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, copy);
    write_png(&original_path, 100);
    let mut info = reload::file_probe(&s).unwrap()(&original_path.to_string_lossy()).unwrap();
    let expected = info.content_hash.clone();
    info.meta.camera = "fresh metadata".into();
    s.execute("photo.relink", &json!({"id": copy.0, "path": other_path.to_string_lossy()})).unwrap();
    let relinked = s.catalog.photo(copy).unwrap().clone();

    assert_eq!(reload::apply(&mut s, items, vec![Ok(info)]).unwrap().reloaded, vec![original]);
    let parent = s.catalog.photo(original).unwrap();
    assert_eq!(parent.content_hash, expected);
    assert_eq!(parent.meta.camera, "fresh metadata");
    assert_eq!(s.catalog.photo(copy).unwrap(), &relinked);
}

#[test]
fn review_relink_rejects_old_reload_facts_only_for_the_changed_photo() {
    use crate::cmd::reload;
    let dir = super::TestDir::new("reload-relink-aba");
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    write_png(&a, 10);
    write_png(&b, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("photo.relink", &json!({"id": copy.0, "path": a.to_string_lossy()})).unwrap();
    let items = reload::plan(&mut s, &json!({"ids": [id.0, copy.0]})).unwrap();
    let mut old = reload::file_probe(&s).unwrap()(&a.to_string_lossy()).unwrap();
    old.meta.camera = "old probe metadata".into();
    s.execute("photo.relink", &json!({"id": id.0, "path": b.to_string_lossy()})).unwrap();
    write_png(&a, 200);
    s.execute("photo.relink", &json!({"id": id.0, "path": a.to_string_lossy()})).unwrap();
    let current = s.catalog.photo(id).unwrap().clone();
    let changed = reload::apply(&mut s, items, vec![Ok(old)]).unwrap().reloaded;
    assert!(!changed.contains(&id));
    assert_eq!(s.catalog.photo(id).unwrap(), &current, "the replaced A keeps its current facts");
    assert_eq!(s.catalog.photo(copy).unwrap().meta.camera, "old probe metadata", "the untouched sibling keeps its pending reload");
    write_png(&a, 201);
    let fresh = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    assert!(fresh["reloaded"].as_array().unwrap().contains(&json!(id.0)), "a newly planned reload is accepted");
}

#[test]
fn source_history_rejects_pending_reload_without_cancelling_untouched_siblings() {
    use crate::cmd::reload;
    for redo in [false, true] {
        let dir = super::TestDir::new(&format!("reload-history-{redo}"));
        let path = dir.join("original.png");
        write_png(&path, 10);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"id": id.0})).unwrap()["ids"][0].as_u64().unwrap());
        write_png(&path, 20);
        s.execute("photo.relink", &json!({"id": id.0, "path": path.to_string_lossy()})).unwrap();
        if redo {
            s.execute("edit.undo", &json!({})).unwrap();
        }
        let items = reload::plan(&mut s, &json!({"ids": [id.0, copy.0]})).unwrap();
        write_png(&path, 30);
        let old = reload::file_probe(&s).unwrap()(&path.to_string_lossy()).unwrap();
        s.execute(if redo { "edit.redo" } else { "edit.undo" }, &json!({})).unwrap();
        let current = s.catalog.photo(id).unwrap().clone();
        let changed = reload::apply(&mut s, items, vec![Ok(old)]).unwrap().reloaded;
        assert_eq!(s.catalog.photo(id).unwrap(), &current, "history protects the restored source facts");
        assert_eq!(changed, [copy], "history leaves an untouched sibling's pending read usable");
        assert_eq!(s.execute("photo.reload", &json!({"id": id.0})).unwrap()["reloaded"], json!([id.0]));
    }
}

#[test]
fn review_relinked_reload_keeps_an_implicit_same_file_copy() {
    use crate::cmd::reload;
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("reload-relink-implicit-copy");
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    write_png(&a, 10);
    write_png(&b, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let p = s.catalog.photo(copy).unwrap().clone();
    let mut metadata = p.meta.clone();
    metadata.shutter = "1/2".into();
    s.catalog.apply(Op::SetMeta { id: copy, meta: Box::new(metadata) }).unwrap();
    s.catalog
        .apply(Op::SetContent {
            id: copy,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("old unsupported source".into()),
            preview_checked: "old".into(),
        })
        .unwrap();
    let items = reload::plan(&mut s, &json!({"ids": [id.0]})).unwrap();
    let mut old = reload::file_probe(&s).unwrap()(&a.to_string_lossy()).unwrap();
    old.meta.camera = "must not fill the unselected copy".into();
    old.meta.lens = "must not fill the unselected copy".into();
    old.meta.shutter = "0.4".into();
    old.meta.exposure_time = Some(0.4);
    s.execute("photo.relink", &json!({"id": id.0, "path": b.to_string_lossy()})).unwrap();
    write_png(&a, 200);
    s.execute("photo.relink", &json!({"id": id.0, "path": a.to_string_lossy()})).unwrap();
    let current = s.catalog.photo(id).unwrap().clone();
    let changed = reload::apply(&mut s, items, vec![Ok(old)]).unwrap().reloaded;
    assert!(!changed.contains(&id) && changed.contains(&copy));
    assert_eq!(s.catalog.photo(id).unwrap(), &current);
    let sibling = s.catalog.photo(copy).unwrap();
    assert!(sibling.preview_only.is_none());
    assert!(sibling.meta.camera.is_empty() && sibling.meta.lens.is_empty());
    assert_eq!((sibling.meta.shutter.as_str(), sibling.meta.exposure_time), ("0.4", Some(0.4)));
}

#[test]
fn review_reload_keeps_an_implicit_copy_when_its_selected_parent_moves() {
    use crate::cmd::reload;
    let dir = super::TestDir::new("reload-parent-moves");
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    write_png(&a, 10);
    write_png(&b, 20);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let items = reload::plan(&mut s, &json!({"ids": [id.0]})).unwrap();
    write_png(&a, 200);
    let mut info = reload::file_probe(&s).unwrap()(&a.to_string_lossy()).unwrap();
    let hash = info.content_hash.clone();
    info.meta.camera = "must not fill implicit metadata".into();
    s.execute("photo.relink", &json!({"id": id.0, "path": b.to_string_lossy()})).unwrap();
    let parent = s.catalog.photo(id).unwrap().clone();
    let before = s.catalog.photo(copy).unwrap().clone();
    assert_eq!(reload::apply(&mut s, items, vec![Ok(info)]).unwrap().reloaded, vec![copy]);
    let photo = s.catalog.photo(copy).unwrap();
    assert_eq!(photo.content_hash, hash);
    assert_ne!(photo.content_hash, before.content_hash);
    assert_eq!(photo.meta.camera, before.meta.camera);
    assert_eq!(s.catalog.photo(id).unwrap(), &parent);
}

#[test]
fn review_relink_recognizes_an_extensionless_dng() {
    use lightcraft_catalog::MediaKind;
    let dir = super::TestDir::new("relink-extensionless-raw");
    let image = dir.join("old.png");
    let raw = dir.join("new-source");
    write_png(&image, 10);
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [image.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"id": id.0, "control": "light.exposure", "value": 0.4})).unwrap();
    let develop = s.catalog.photo(id).unwrap().develop.clone();
    let wb = crate::cmd::reload::file_probe(&s).unwrap()(&raw.to_string_lossy()).unwrap().as_shot_wb;
    assert!(wb.is_some());
    s.execute("photo.relink", &json!({"id": id.0, "path": raw.to_string_lossy()})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.kind, p.format.as_str()), (MediaKind::Raw, "DNG"));
    assert_eq!(p.as_shot_wb, wb, "the replacement raw supplies its verified As Shot value");
    assert_eq!(p.develop, develop, "the relink preserves the user's Develop settings");
}

#[test]
fn followup_relink_replaces_database_lens_without_changing_develop_settings() {
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("relink-database-lens");
    let raw = dir.join("sensor.dng");
    let rendered = dir.join("rendered.png");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    write_png(&rendered, 30);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let lens = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Database, ..Default::default() };
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(lens)) }).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    assert!(!before.develop.optics.lens_profile);
    s.execute("photo.relink", &json!({"id": id.0, "path": rendered.to_string_lossy()})).unwrap();
    let after = s.catalog.photo(id).unwrap().clone();
    assert!(after.embedded_lens.is_none(), "the old database profile does not belong to the replacement image");
    assert_eq!(after.develop, before.develop, "reading lens facts does not enable a correction");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap(), &before);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap(), &after);
}

#[test]
fn relink_uses_the_replacement_cameras_white_balance_scale() {
    use lightcraft_catalog::MediaKind;
    let dir = super::TestDir::new("relink-camera-wb");
    let original = dir.join("original.png");
    let replacement = dir.join("replacement.arw");
    write_png(&original, 10);
    std::fs::write(&replacement, []).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(|path| {
        let mut info = crate::media::ProbeInfo { kind: MediaKind::Raw, format: "ARW".into(), as_shot_wb: Some((4300.0, 7.0)), ..Default::default() };
        info.meta.camera = "SONY ILCA-99M2".into();
        if path.ends_with("replacement.arw") {
            info.meta.lens = "Replacement lens".into();
            info.meta.lens_make = "Replacement maker".into();
        }
        Ok(info)
    }));
    s.execute("photo.relink", &json!({"id": id.0, "path": replacement.to_string_lossy()})).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    assert!(photo.develops_raw() && !photo.relative_wb());
    assert_eq!(photo.as_shot_wb, Some((4300.0, 7.0)));
    assert_eq!(photo.meta.lens, "Replacement lens");
    assert_eq!(photo.meta.lens_make, "Replacement maker");
    s.execute("photo.relink", &json!({"id": id.0, "path": original.to_string_lossy()})).unwrap();
    let meta = &s.catalog.photo(id).unwrap().meta;
    assert_eq!((meta.lens.as_str(), meta.lens_make.as_str()), ("Replacement lens", "Replacement maker"));
}

#[test]
fn relink_keeps_a_missing_white_balance_measurement_only_for_the_same_content() {
    use lightcraft_catalog::{MediaKind, Op};
    let dir = super::TestDir::new("relink-missing-wb");
    let original = dir.join("original.dng");
    let moved = dir.join("moved.dng");
    let other = dir.join("other.dng");
    let raw = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    for path in [&original, &moved, &other] {
        std::fs::write(path, &raw).unwrap();
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let measured = Some((4300.0, 7.0));
    s.commit("Set as shot", Op::SetAsShotWb { id, wb: measured }).unwrap();
    let old = s.catalog.photo(id).unwrap().clone();
    s.media.file_probe = Some(std::sync::Arc::new(move |path| {
        let changed = path.ends_with("other.dng");
        Ok(crate::media::ProbeInfo {
            kind: MediaKind::Raw,
            format: "DNG".into(),
            width: old.width,
            height: old.height,
            file_size: old.file_size,
            content_hash: if changed { Some("replacement-content".into()) } else { old.content_hash.clone() },
            ..Default::default()
        })
    }));
    s.execute("photo.relink", &json!({"path": moved.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, measured, "identical contents retain their measured fallback");
    s.execute("photo.relink", &json!({"path": other.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, None);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, measured);
}

#[test]
fn reload_refreshes_a_copy_created_during_the_probe() {
    use crate::cmd::reload;
    let dir = super::TestDir::new("reload-late-copy");
    let file = dir.join("a.png");
    write_png(&file, 10);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let items = reload::plan(&mut s, &json!({"id": id.0})).unwrap();
    write_png(&file, 200);
    let info = reload::file_probe(&s).unwrap()(&file.to_string_lossy()).unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"id": id.0})).unwrap()["ids"][0].as_u64().unwrap());
    assert_ne!(s.catalog.photo(copy).unwrap().content_hash, info.content_hash);
    let hash = info.content_hash.clone();
    let out = reload::apply(&mut s, items, vec![Ok(info)]).unwrap();
    assert!(out.reloaded.contains(&copy));
    assert_eq!(s.catalog.photo(copy).unwrap().content_hash, hash);
}

#[test]
fn imported_lut_profiles_change_group_and_groups_rename_and_delete() {
    use crate::cmd::lut_profiles::LutProfile;
    let mut s = Session::new();
    let lut = |id: &str, group: &str| LutProfile {
        id: format!("lut:{id}"),
        name: id.into(),
        group: group.into(),
        file: String::new(),
        look: None,
        imported_as: None,
    };
    s.lut_profiles = vec![lut("a", "Films"), lut("b", "Films"), lut("c", "Imported")];
    let group_of = |s: &Session, id: &str| s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.group.clone());

    // a new name makes the group; the others stay
    s.execute("profile.moveImported", &json!({"id": "lut:c", "group": " Mine "})).unwrap();
    assert_eq!(group_of(&s, "lut:c").as_deref(), Some("Mine"));
    assert_eq!(group_of(&s, "lut:a").as_deref(), Some("Films"));
    // nothing else can move: not blank, not the camera group, not built-in or camera profiles, not unknown ones
    assert!(s.execute("profile.moveImported", &json!({"id": "lut:c", "group": "  "})).is_err());
    assert!(s.execute("profile.moveImported", &json!({"id": "lut:c", "group": "Camera Profiles"})).is_err());
    assert!(s.execute("profile.moveImported", &json!({"id": "lut:c", "group": "camera profiles"})).is_err());
    assert!(s.execute("profile.renameGroup", &json!({"group": "Films", "name": "CAMERA PROFILES"})).is_err());
    assert!(s.execute("profile.moveImported", &json!({"id": "lc.color", "group": "Mine"})).is_err());
    assert!(s.execute("profile.moveImported", &json!({"id": "dcp:x", "group": "Mine"})).is_err());
    assert!(s.execute("profile.moveImported", &json!({"id": "lut:zzz", "group": "Mine"})).is_err());

    // renaming a group renames every profile in it, and may join another group
    s.execute("profile.renameGroup", &json!({"group": "Films", "name": "Negatives"})).unwrap();
    assert_eq!((group_of(&s, "lut:a").as_deref(), group_of(&s, "lut:b").as_deref()), (Some("Negatives"), Some("Negatives")));
    s.execute("profile.renameGroup", &json!({"group": "Mine", "name": "Negatives"})).unwrap();
    assert_eq!(group_of(&s, "lut:c").as_deref(), Some("Negatives"));
    assert!(s.execute("profile.renameGroup", &json!({"group": "Nope", "name": "X"})).is_err());
    assert!(s.execute("profile.renameGroup", &json!({"group": "Negatives", "name": ""})).is_err());

    // group names match ignoring case; the spelling already there wins, and a lone profile may change its own
    s.lut_profiles.push(lut("e", "Solo"));
    s.execute("profile.moveImported", &json!({"id": "lut:e", "group": "negatives"})).unwrap();
    assert_eq!(group_of(&s, "lut:e").as_deref(), Some("Negatives"));
    s.lut_profiles.retain(|p| p.id != "lut:e");
    s.lut_profiles.push(lut("f", "Solo"));
    s.execute("profile.moveImported", &json!({"id": "lut:f", "group": "SOLO"})).unwrap();
    assert_eq!(group_of(&s, "lut:f").as_deref(), Some("SOLO"));
    s.lut_profiles.retain(|p| p.id != "lut:f");

    // a profile can't take the name another profile of its group has; another group may
    s.lut_profiles.push(lut("g", "Negatives"));
    s.lut_profiles.push(lut("h", "Other"));
    assert!(s.execute("profile.renameImported", &json!({"id": "lut:g", "name": " A "})).is_err());
    s.execute("profile.renameImported", &json!({"id": "lut:h", "name": "a"})).unwrap();
    s.lut_profiles.retain(|p| p.id != "lut:g" && p.id != "lut:h");
    // names the presets' resolver can't tell apart collide too (case, spaces between words)
    s.lut_profiles.push(LutProfile { name: "Warm Film".into(), ..lut("w1", "Negatives") });
    s.lut_profiles.push(lut("w2", "Negatives"));
    assert!(s.execute("profile.renameImported", &json!({"id": "lut:w2", "name": "warm  film"})).is_err());
    s.lut_profiles.retain(|p| !p.id.starts_with("lut:w"));

    // moving or joining a group must not put two profiles of one name in it
    s.lut_profiles.push(LutProfile { name: "Warm Film".into(), ..lut("m1", "Negatives") });
    s.lut_profiles.push(LutProfile { name: "warm film".into(), ..lut("m2", "Clash") });
    assert!(s.execute("profile.moveImported", &json!({"id": "lut:m2", "group": "Negatives"})).is_err());
    assert!(s.execute("profile.renameGroup", &json!({"group": "Clash", "name": "negatives"})).is_err());
    assert_eq!(group_of(&s, "lut:m2").as_deref(), Some("Clash"));
    s.lut_profiles.retain(|p| !p.id.starts_with("lut:m"));

    // a group is found by its name as it is stored, spaces at the edges and all
    s.lut_profiles.push(lut("p1", " Padded "));
    s.lut_profiles.push(lut("p2", "Padded"));
    // moving into a group whose stored name has spaces at its edges joins it, not a trimmed twin
    s.lut_profiles.push(lut("p3", "Other"));
    s.execute("profile.moveImported", &json!({"id": "lut:p3", "group": " Padded "})).unwrap();
    assert_eq!(group_of(&s, "lut:p3").as_deref(), Some(" Padded "));
    s.lut_profiles.retain(|p| p.id != "lut:p3");
    s.execute("profile.renameGroup", &json!({"group": " Padded ", "name": "Spaced"})).unwrap();
    assert_eq!((group_of(&s, "lut:p1").as_deref(), group_of(&s, "lut:p2").as_deref()), (Some("Spaced"), Some("Padded")));
    s.execute("profile.deleteGroup", &json!({"group": "Padded"})).unwrap();
    assert!(group_of(&s, "lut:p2").is_none() && group_of(&s, "lut:p1").is_some());
    s.lut_profiles.retain(|p| !p.id.starts_with("lut:p"));

    // deleting a group deletes its profiles and nothing else, and drops them from favourites and recents
    s.profile_favorites = vec!["lut:a".into(), "lut:d".into()];
    s.profile_recent = vec!["lut:b".into()];
    s.lut_profiles.push(lut("d", "Keep"));
    s.execute("profile.deleteGroup", &json!({"group": "Negatives"})).unwrap();
    assert_eq!(s.lut_profiles.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["lut:d"]);
    assert!(s.execute("profile.deleteGroup", &json!({"group": "Negatives"})).is_err(), "already gone");
    assert_eq!((s.profile_favorites.clone(), s.profile_recent.clone()), (vec!["lut:d".to_string()], Vec::<String>::new()));
}

#[test]
fn reload_repairs_old_source_classification_without_replacing_edits() {
    use lightcraft_catalog::{MediaKind, Op};
    for raw in [false, true] {
        let dir = super::TestDir::new(&format!("reload-kind-{raw}"));
        let file = dir.join(if raw { "sensor.dng" } else { "rendered.png" });
        if raw {
            std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        } else {
            write_png(&file, 50);
        }
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.75})).unwrap();
        let correct = s.catalog.photo(id).unwrap().clone();
        assert!(correct.is_edited());
        let mut old = (*correct).clone();
        old.kind = if raw { MediaKind::Image } else { MediaKind::Raw };
        old.format = if raw { "JPEG" } else { "ORF" }.into();
        old.preview_checked = old.preview_stamp(&old.preview_only);
        old.as_shot_wb = Some((4300.0, 7.0));
        s.catalog.apply(Op::RemovePhoto { id }).unwrap();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(old) }).unwrap();
        let before = s.catalog.photo(id).unwrap().clone();
        assert_eq!(s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap()["reloaded"], json!([id.0]));
        let repaired = s.catalog.photo(id).unwrap().clone();
        assert_eq!((repaired.kind, &repaired.format, &repaired.preview_checked), (correct.kind, &correct.format, &correct.preview_checked));
        assert_eq!((repaired.develop.clone(), repaired.meta.clone()), (before.develop.clone(), before.meta.clone()));
        assert_eq!(repaired.as_shot_wb, correct.as_shot_wb);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap(), &before);
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap(), &repaired);
    }
}

#[test]
fn followup_copy_as_dng_does_not_discard_an_output_matching_only_local() {
    copy_as_dng_with_local_match(false);
}

#[test]
fn followup_copy_as_dng_deduplicates_against_a_pending_local_promotion() {
    copy_as_dng_with_local_match(true);
}

#[test]
fn copy_as_dng_compares_a_replaced_browsed_file_using_its_fresh_hash() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    for (updated_matches, same_size) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = super::TestDir::new(&format!("copy-dng-fresh-browse-{updated_matches}-{same_size}"));
        let raw = dir.join("source.orf");
        let sensor = crate::files::tests::sensor_orf();
        std::fs::write(&raw, &sensor).unwrap();
        let (encoded, _, _) = crate::cmd::convert::write_dng_with(None, &raw.to_string_lossy(), None, false).unwrap();
        let dng = std::fs::read(encoded).unwrap();
        let mut changed = lightcraft_raw::decode(&sensor).unwrap();
        crate::camera_preview::with_starting_colour(&mut changed, &sensor);
        changed.orientation = lightcraft_geom::Orientation::Rotate90;
        let mut different = lightcraft_raw::write_dng(&changed, &Default::default()).unwrap();
        if same_size {
            assert_eq!(different.len(), dng.len());
        } else {
            different.resize(different.len().max(dng.len()) + 16, 0);
        }
        assert_ne!(different, dng);
        let (before, after) = if updated_matches { (&different, &dng) } else { (&dng, &different) };
        let local_path = dir.join("browsed.dng").to_string_lossy().into_owned();
        std::fs::write(&local_path, before).unwrap();
        let mut s = Session::new().with_fs();
        let browsed =
            crate::import::import_with(&mut s, std::slice::from_ref(&local_path), &ImportOptions { local: true, ..Default::default() }).unwrap();
        let local = PhotoId(browsed.imported[0]);
        if updated_matches && !same_size {
            // The scan saw a changed file of the final size, but from another sensor.
            std::fs::write(&local_path, &different[..dng.len()]).unwrap();
            let scanned = crate::import::scan(&mut s, std::slice::from_ref(&local_path));
            assert!(scanned[0].error.is_none());
            assert_ne!(s.import_probes[&local_path].content_hash, Some(lightcraft_preview::hash_bytes(after).to_string()));
        }
        std::fs::write(&local_path, after).unwrap();
        let destination = dir.join("copies");
        let opts = ImportOptions {
            mode: ImportMode::Copy,
            destination: Some(destination.to_string_lossy().into()),
            organize: Organize::Flat,
            convert_dng: true,
            ..Default::default()
        };
        let report = crate::import::import_with(&mut s, &[raw.to_string_lossy().into_owned(), local_path], &opts).unwrap();
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!((report.imported.len(), report.duplicates.len()), (if updated_matches { 1 } else { 2 }, usize::from(updated_matches)));
        let promoted = s.catalog.photo(local).unwrap();
        assert!(promoted.in_library());
        assert_eq!(promoted.content_hash, Some(lightcraft_preview::hash_bytes(after).to_string()));
        assert_eq!(copy_dng_output_names(&destination).len(), usize::from(!updated_matches));
    }
}

fn copy_as_dng_with_local_match(promote: bool) {
    use crate::import::{ImportMode, ImportOptions, Organize};
    use lightcraft_catalog::Source;
    let dir = super::TestDir::new(&format!("copy-dng-local-output-{promote}"));
    let input = dir.join("sensor.nef");
    std::fs::write(&input, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let (generated, _, _) = crate::cmd::convert::write_dng_with(None, &input.to_string_lossy(), None, false).unwrap();
    let browsed = dir.join("browsed.dng");
    std::fs::rename(generated, &browsed).unwrap();
    let expected = std::fs::read(&browsed).unwrap();
    let mut s = Session::new().with_fs();
    let local =
        crate::import::import_with(&mut s, &[browsed.to_string_lossy().into()], &ImportOptions { local: true, ..Default::default() }).unwrap();
    let local_id = PhotoId(local.imported[0]);
    let destination = dir.join("copies");
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(destination.to_string_lossy().into()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let input_path = input.to_string_lossy().to_string();
    let paths = if promote { vec![browsed.to_string_lossy().into(), input_path.clone()] } else { vec![input_path.clone()] };
    let added = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    assert_eq!(added.imported.len(), 1, "a Local match is not yet a library duplicate: {added:?}");
    assert!(added.failed.is_empty(), "{added:?}");
    assert_eq!(added.duplicates.len(), usize::from(promote), "{added:?}");
    let id = PhotoId(added.imported[0]);
    assert_eq!(s.catalog.photo(local_id).unwrap().local, !promote);
    assert_eq!(id == local_id, promote);
    let photo = s.catalog.photo(id).unwrap();
    assert!(!photo.local);
    let Source::File { path } = &photo.source else { panic!("file photo") };
    assert_eq!(std::fs::read(path).unwrap(), expected);
    let again = crate::import::import_with(&mut s, &[input_path], &opts).unwrap();
    assert!(again.imported.is_empty() && again.failed.is_empty(), "{again:?}");
    assert_eq!(again.duplicates.len(), 1);
    assert_eq!(again.duplicates[0].existing, Some(id.0), "real library duplicates keep their policy");
    assert_eq!(copy_dng_output_names(&destination).len(), usize::from(!promote));
    assert_eq!(std::fs::read(&browsed).unwrap(), expected);
}

#[test]
fn convert_to_dng_refreshes_copy_classification_and_undo_redo() {
    use lightcraft_catalog::{MediaKind, Op, Source};
    let dir = super::TestDir::new("convert-copy-kind");
    let raw = dir.join("sensor.dng");
    let png = dir.join("rendered.png");
    std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    write_png(&png, 30);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let parent = s.active().unwrap();
    // The existing conversion fixture uses a tiny DNG catalogued as NEF to exercise the command.
    let photo = s.catalog.photo(parent).unwrap();
    s.catalog
        .apply(Op::Relink { id: parent, file_name: photo.file_name.clone(), source: photo.source.clone(), format: Some("NEF".into()), kind: None })
        .unwrap();
    let copy = s.execute("photo.virtualCopy", &json!({"ids": [parent.0]})).unwrap();
    let copy = PhotoId(copy["ids"][0].as_u64().unwrap());
    let independent = s.execute("photo.virtualCopy", &json!({"ids": [parent.0]})).unwrap();
    let independent = PhotoId(independent["ids"][0].as_u64().unwrap());
    s.execute("photo.relink", &json!({"id": independent.0, "path": png.to_string_lossy()})).unwrap();
    let independent_before = s.catalog.photo(independent).unwrap().clone();
    let shared = s.catalog.photo(copy).unwrap();
    s.catalog
        .apply(Op::Relink {
            id: copy,
            file_name: shared.file_name.clone(),
            source: shared.source.clone(),
            format: Some("PNG".into()),
            kind: Some(MediaKind::Image),
        })
        .unwrap();
    s.catalog.apply(Op::SetAsShotWb { id: copy, wb: None }).unwrap();
    s.catalog.apply(Op::SetEmbeddedLens { id: copy, lens: Some(Box::default()) }).unwrap();
    let database_lens = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Database, ..Default::default() };
    s.catalog.apply(Op::SetEmbeddedLens { id: parent, lens: Some(Box::new(database_lens)) }).unwrap();
    s.execute("develop.set", &json!({"ids": [copy.0], "control": "light.exposure", "value": 0.4})).unwrap();
    let before = s.catalog.photo(copy).unwrap().clone();
    let parent_before = s.catalog.photo(parent).unwrap().clone();
    assert_eq!((before.kind, before.format.as_str()), (MediaKind::Image, "PNG"));
    let converted = s.execute("photo.convertToDng", &json!({"ids": [parent.0]})).unwrap();
    assert_eq!(converted["converted"].as_array().unwrap().len(), 1, "{converted}");
    let output = Source::File { path: converted["converted"][0]["path"].as_str().unwrap().into() };
    let output_info =
        crate::files::probe_bytes("converted.dng", &std::fs::read(converted["converted"][0]["path"].as_str().unwrap()).unwrap()).unwrap();
    assert!(output_info.as_shot_wb.is_some());
    for id in [parent, copy] {
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!((photo.kind, photo.format.as_str()), (MediaKind::Raw, "DNG"), "known DNG output is always raw");
        assert_eq!(photo.source, output);
        assert_eq!(photo.as_shot_wb, output_info.as_shot_wb, "every relinked record uses the generated DNG's As Shot facts");
        let lens = output_info.embedded_lens.as_ref().or((id == parent).then_some(&database_lens));
        assert_eq!(photo.embedded_lens.as_deref(), lens);
    }
    assert_eq!(s.catalog.photo(independent).unwrap(), &independent_before);
    let parent_after = s.catalog.photo(parent).unwrap().clone();
    let after = s.catalog.photo(copy).unwrap().clone();
    assert_eq!(after.develop, before.develop);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap(), &before);
    assert_eq!(s.catalog.photo(parent).unwrap(), &parent_before);
    assert_eq!(s.catalog.photo(independent).unwrap(), &independent_before);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(parent).unwrap(), &parent_after);
    assert_eq!(s.catalog.photo(copy).unwrap(), &after);
    assert_eq!(s.catalog.photo(independent).unwrap(), &independent_before);
}

#[test]
fn copy_as_dng_keeps_input_metadata_and_deduplicates_across_jobs_and_reopen() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    use lightcraft_catalog::{MediaKind, Source};
    let dir = super::TestDir::new("copy-dng-output-facts");
    let library = dir.join("library");
    let destination = dir.join("destination");
    let backup = dir.join("backup");
    let paths: Vec<_> = ["first.orf", "second.orf"].map(|name| dir.join(name).to_string_lossy().to_string()).into();
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="2" crs:Exposure2012="+0.7"/></rdf:RDF></x:xmpmeta>"#;
    let input = crate::tests_xmp::synthetic_dng_with(Some(xmp), Default::default());
    for path in &paths {
        std::fs::write(path, &input).unwrap();
    }
    // Describe a formerly preview-only vendor raw with distinct input metadata; the tiny DNG supplies its pixels.
    let mut info = crate::files::probe_bytes("sensor.orf", &input).unwrap();
    info.format = "ORF".into();
    info.preview_only = Some("old unsupported compression".into());
    info.meta.camera = "input camera".into();
    info.captured = Some("2020-02-03T04:05:06".into());
    info.file_modified = Some("2021-03-04T05:06:07".into());
    info.as_shot_wb = Some((4300.0, 7.0));
    let probe: crate::media::FileProbe = std::sync::Arc::new(move |path| {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        Ok(crate::media::ProbeInfo {
            content_hash: Some(lightcraft_preview::hash_bytes(&bytes).to_string()),
            file_size: bytes.len() as u64,
            ..info.clone()
        })
    });
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(destination.to_string_lossy().into()),
        backup: Some(backup.to_string_lossy().into()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let mut s = Session::new().with_fs();
    s.open_library(&library, false).unwrap();
    s.media.file_probe = Some(probe.clone());
    let report = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.imported.len(), 1, "{report:?}");
    let id = PhotoId(report.imported[0]);
    assert_eq!(report.duplicates.len(), 1, "{report:?}");
    assert_eq!(report.duplicates[0].existing, Some(id.0));
    let photo = s.catalog.photo(id).unwrap().clone();
    let Source::File { path: output } = &photo.source else { panic!("file photo") };
    let bytes = std::fs::read(output).unwrap();
    assert!(report.backup_failed.is_empty(), "{report:?}");
    assert_eq!(report.backups.len(), 1, "{report:?}");
    assert_eq!(report.backups[0].path, *output);
    assert_eq!(std::fs::read(backup.join(Path::new(output).file_name().unwrap())).unwrap(), bytes);
    assert_eq!((photo.kind, photo.format.as_str(), &photo.preview_only), (MediaKind::Raw, "DNG", &None));
    assert_eq!(photo.content_hash, Some(lightcraft_preview::hash_bytes(&bytes).to_string()));
    assert_ne!(photo.content_hash, Some(lightcraft_preview::hash_bytes(&input).to_string()));
    assert_eq!(photo.file_size, bytes.len() as u64);
    assert_eq!(photo.meta.camera, "input camera");
    assert_eq!(photo.captured.as_deref(), Some("2020-02-03T04:05:06"));
    assert_eq!(photo.as_shot_wb, Some((4300.0, 7.0)));
    assert_eq!(photo.rating, 2);
    assert_eq!(photo.develop.light.exposure, 0.7);
    let inventory = || copy_dng_output_names(&destination);
    let kept = inventory();
    assert_eq!(kept.len(), 1, "only the generated DNG remains");
    for reopen in [false, true] {
        if reopen {
            assert!(!s.media.smart_dir.as_ref().unwrap().exists(), "this fixture builds no proxies or opening-refresh writers");
            s.persist().unwrap();
            drop(s);
            s = Session::new().with_fs();
            s.open_library(&library, false).unwrap();
            s.media.file_probe = Some(probe.clone());
        }
        assert_raw_duplicates(&mut s, &paths, &opts, id);
        assert_eq!(inventory(), kept, "a repeated conversion leaves no orphan DNG");
        assert_eq!(s.catalog.photo(id).unwrap(), &photo);
    }
    assert_plain_dng_restore(&mut s, id, &paths, output, &bytes);
    assert_copy_as_dng_restores(&mut s, id, &paths, &opts, &bytes);
    assert!(paths.iter().all(|path| std::fs::read(path).unwrap() == input));
}

fn assert_plain_dng_restore(s: &mut Session, id: PhotoId, paths: &[String], output: &str, bytes: &[u8]) {
    use crate::import::ImportOptions;
    // Deleting the selected photo leaves its imported edits and records an automatic version.
    s.auto_version(id);
    let before_delete = s.catalog.photo(id).unwrap().clone();
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    let plain = crate::import::import_with(s, paths, &ImportOptions::default()).unwrap();
    assert_eq!(plain.restored, [id.0], "{plain:?}");
    assert!(plain.failed.is_empty() && plain.imported.is_empty(), "{plain:?}");
    assert_eq!(s.catalog.photo(id).unwrap(), &before_delete);

    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    std::fs::write(output, changed_dng_sample(bytes)).unwrap();
    let scanned = crate::import::scan(s, &[output.to_string()]);
    assert!(scanned[0].duplicate.is_none(), "not offered as a restore by path: {scanned:?}");
    assert!(scanned[0].error.is_none() && scanned[0].existing.is_some(), "not unreadable, and still the deleted photo's: {scanned:?}");
    assert!(scanned[0].restore_refused.as_deref().is_some_and(|e| e.contains("deleted photo")), "the review says why: {scanned:?}");
    let stale = crate::import::import_with(s, &paths[..1], &ImportOptions::default()).unwrap();
    assert!(stale.failed.len() == 1 && stale.imported.is_empty() && stale.restored.is_empty(), "{stale:?}");
    assert!(s.catalog.photo(id).unwrap().deleted);
    std::fs::write(output, bytes).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
}

fn assert_raw_duplicates(s: &mut Session, paths: &[String], opts: &crate::import::ImportOptions, id: PhotoId) {
    let candidates = crate::import::scan(s, paths);
    assert_eq!(candidates.iter().map(|candidate| &candidate.path).collect::<Vec<_>>(), paths.iter().collect::<Vec<_>>());
    assert!(candidates.iter().all(|candidate| candidate.existing == Some(id.0)));
    let plain = crate::import::import_with(s, paths, &crate::import::ImportOptions { convert_dng: false, ..opts.clone() }).unwrap();
    assert!(plain.imported.is_empty() && plain.failed.is_empty(), "{plain:?}");
    assert_eq!(plain.duplicates.len(), 2);
    assert!(plain.duplicates.iter().all(|d| d.existing == Some(id.0)));
    let again = crate::import::import_with(s, paths, opts).unwrap();
    assert!(again.imported.is_empty() && again.failed.is_empty(), "{again:?}");
    assert_eq!(again.duplicates.len(), 2, "{again:?}");
    assert!(again.duplicates.iter().all(|duplicate| duplicate.existing == Some(id.0)), "{again:?}");
}

fn assert_copy_as_dng_restores(s: &mut Session, id: PhotoId, paths: &[String], opts: &crate::import::ImportOptions, bytes: &[u8]) {
    use lightcraft_catalog::{MediaKind, Source};
    let dir = Path::new(&paths[0]).parent().unwrap();
    let destination = Path::new(opts.destination.as_deref().unwrap());
    let input = std::fs::read(&paths[0]).unwrap();
    let inventory = || copy_dng_output_names(destination);
    // Recreate the same destination (also through a directory alias), then a differently named
    // DNG. None may be deleted as disposable or relinked to the input raw with stale DNG facts.
    for (i, path) in [&paths[0], &paths[0], &paths[1]].into_iter().enumerate() {
        #[cfg(unix)]
        if i == 1 {
            let alias = dir.join("destination-alias");
            std::os::unix::fs::symlink(destination, &alias).unwrap();
            let photo = s.catalog.photo(id).unwrap();
            let source = Source::File { path: alias.join(&photo.file_name).to_string_lossy().into() };
            s.catalog.apply(lightcraft_catalog::Op::Relink { id, file_name: photo.file_name.clone(), source, format: None, kind: None }).unwrap();
        }
        #[cfg(not(unix))]
        if i == 1 {
            continue;
        }
        let Source::File { path: old } = &s.catalog.photo(id).unwrap().source else { panic!("file photo") };
        std::fs::remove_file(old).unwrap();
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
        let restored = crate::import::import_with(s, std::slice::from_ref(path), opts).unwrap();
        assert_eq!(restored.restored, [id.0], "{restored:?}");
        assert!(restored.failed.is_empty() && restored.imported.is_empty(), "{restored:?}");
        let restored = s.catalog.photo(id).unwrap();
        let Source::File { path: restored_path } = &restored.source else { panic!("file photo") };
        assert_eq!(Path::new(restored_path).extension().unwrap(), "dng", "Restore keeps the newly written DNG, not the input raw");
        assert_eq!(std::fs::read(restored_path).unwrap(), bytes);
        assert_eq!(restored.content_hash, Some(lightcraft_preview::hash_bytes(bytes).to_string()));
        assert_eq!((restored.kind, restored.format.as_str(), &restored.preview_only), (MediaKind::Raw, "DNG", &None));
        assert_eq!(inventory(), [Path::new(restored_path).file_name().unwrap()], "only the restored DNG remains");
    }
    // Different input identities can encode to identical DNGs. Both transfers reach commit;
    // only the first replacement may survive a Restore planned against the still-missing path.
    let padded_path = dir.join("padded.orf").to_string_lossy().to_string();
    let mut padded = input.clone();
    padded.extend_from_slice(&[0; 16]);
    assert_ne!(lightcraft_preview::hash_bytes(&padded), lightcraft_preview::hash_bytes(&input));
    std::fs::write(&padded_path, &padded).unwrap();
    for incoming in [[paths[0].clone(), padded_path.clone()], [padded_path.clone(), paths[0].clone()]] {
        let Source::File { path: old } = &s.catalog.photo(id).unwrap().source else { panic!("file photo") };
        std::fs::remove_file(old).unwrap();
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
        let restored = crate::import::import_with(s, &incoming, opts).unwrap();
        assert_eq!(restored.restored, [id.0], "{restored:?}");
        assert!(restored.failed.is_empty() && restored.imported.is_empty(), "{restored:?}");
        let Source::File { path: restored_path } = &s.catalog.photo(id).unwrap().source else { panic!("file photo") };
        assert_eq!(std::fs::read(restored_path).unwrap(), bytes);
        assert_eq!(inventory(), [Path::new(restored_path).file_name().unwrap()], "a pending Restore keeps only its live replacement");
        assert_eq!(std::fs::read(&padded_path).unwrap(), padded);
    }
    // Another transfer may fill the missing name with different pixels before commit.
    let Source::File { path: old } = s.catalog.photo(id).unwrap().source.clone() else { panic!("file photo") };
    std::fs::remove_file(&old).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    let different = dir.join("different").join(Path::new(&old).file_name().unwrap()).with_extension("orf");
    let mut raw = lightcraft_raw::decode(&input).unwrap();
    let lightcraft_raw::RawData::U16(samples) = &mut raw.data else { panic!("integer fixture") };
    samples[0] ^= 1;
    std::fs::create_dir_all(different.parent().unwrap()).unwrap();
    std::fs::write(&different, lightcraft_raw::write_dng(&raw, &Default::default()).unwrap()).unwrap();
    let restored = crate::import::import_with(s, &[different.to_string_lossy().into(), paths[1].clone()], opts).unwrap();
    assert_eq!(restored.restored, [id.0], "{restored:?}");
    assert_eq!(restored.imported.len(), 1, "the different image remains an independent import: {restored:?}");
    let Source::File { path } = &s.catalog.photo(id).unwrap().source else { panic!("file photo") };
    assert_ne!(path, &old, "Restore follows the matching content, not a reused name");
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert_ne!(std::fs::read(old).unwrap(), bytes);
}

/// The verification handle prevents changes that Unix has to detect at commit,
/// including opening the file to change just its modification time.
#[cfg(windows)]
fn assert_verified_dng_locked(dir: &Path, old: &Path, output: &[u8]) {
    let incoming = dir.join("incoming.dng");
    std::fs::write(&incoming, changed_dng_sample(output)).unwrap();
    assert!(std::fs::remove_file(old).is_err());
    assert!(std::fs::File::create(old).is_err());
    assert!(std::fs::File::options().write(true).open(old).is_err());
    assert!(std::fs::rename(incoming, old).is_err());
}

#[test]
fn copy_as_dng_restore_uses_the_verified_output_across_batches() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    use lightcraft_catalog::{Op, Source};
    for case in if cfg!(unix) { &[0, 1, 2, 3, 4, 5][..] } else { &[0, 5][..] } {
        let dir = super::TestDir::new(&format!("copy-dng-restore-batch-{case}"));
        let destination = dir.join("copies");
        let source = ["first.nef", "second.nef"].map(|name| dir.join(name).to_string_lossy().into_owned());
        let raw = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        for path in &source {
            std::fs::write(path, &raw).unwrap();
        }
        let mut session = Session::new().with_fs();
        let opts = ImportOptions {
            mode: ImportMode::Copy,
            destination: Some(destination.to_string_lossy().into()),
            organize: Organize::Flat,
            convert_dng: true,
            ..Default::default()
        };
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut job = ImportJob::new(&mut session, opts.clone()).unwrap();
        let first = job.prepare(&source[..1], &cancel);
        let r = commit_prepared(&mut session, &opts, job.now(), first).unwrap();
        let id = PhotoId(r.imported[0]);
        let Source::File { path: old } = session.catalog.photo(id).unwrap().source.clone() else { panic!("file photo") };
        let output = std::fs::read(&old).unwrap();
        assert_ne!(output, raw);
        session.catalog.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();

        if *case != 0 {
            // A new job sees the deleted record and verifies that its old DNG is still intact.
            job = ImportJob::new(&mut session, opts.clone()).unwrap();
        } else {
            // The original job must not mistake a previous batch's input alias for a catalog hash.
            std::fs::remove_file(&old).unwrap();
        }
        let second = job.prepare(&source[1..], &cancel);
        #[cfg(windows)]
        if *case == 5 {
            assert_verified_dng_locked(&dir, Path::new(&old), &output);
        }
        let replacement = matches!(*case, 2 | 4).then(|| {
            let mut image = lightcraft_raw::decode(&raw).unwrap();
            crate::camera_preview::with_starting_colour(&mut image, &raw);
            image.orientation = lightcraft_geom::Orientation::Rotate90;
            let changed = lightcraft_raw::write_dng(&image, &Default::default()).unwrap();
            assert_ne!(changed, output);
            assert_eq!(changed.len(), output.len());
            assert_eq!(lightcraft_raw::decode(&changed).unwrap().orientation, image.orientation);
            changed
        });
        if *case == 1 {
            std::fs::remove_file(&old).unwrap();
        } else if *case == 2 {
            use std::io::Write;
            let mtime = std::fs::metadata(&old).unwrap().modified().unwrap();
            let mut f = std::fs::File::create(&old).unwrap();
            f.write_all(replacement.as_ref().unwrap()).unwrap();
            f.set_modified(mtime).unwrap();
            assert_eq!(std::fs::metadata(&old).unwrap().modified().unwrap(), mtime);
        } else if *case == 3 {
            let mtime = std::fs::metadata(&old).unwrap().modified().unwrap();
            std::fs::File::options().write(true).open(&old).unwrap().set_modified(mtime - std::time::Duration::from_secs(60)).unwrap();
            assert_ne!(std::fs::metadata(&old).unwrap().modified().unwrap(), mtime);
        } else if *case == 4 {
            let mtime = std::fs::metadata(&old).unwrap().modified().unwrap();
            let incoming = dir.join("incoming.dng");
            std::fs::write(&incoming, replacement.as_ref().unwrap()).unwrap();
            std::fs::File::options().write(true).open(&incoming).unwrap().set_modified(mtime).unwrap();
            std::fs::rename(&incoming, &old).unwrap();
            assert_eq!(std::fs::metadata(&old).unwrap().modified().unwrap(), mtime);
        }
        let r = commit_prepared(&mut session, &opts, job.now(), second).unwrap();
        assert_eq!(r.restored, [id.0], "{r:?}");
        assert!(r.failed.is_empty() && r.imported.is_empty(), "{r:?}");
        let photo = session.catalog.photo(id).unwrap();
        let Source::File { path } = &photo.source else { panic!("file photo") };
        assert_eq!(Path::new(path).extension().unwrap(), "dng");
        assert_eq!(std::fs::read(path).unwrap(), output);
        assert_eq!(photo.content_hash, Some(lightcraft_preview::hash_bytes(&output).to_string()));
        #[cfg(windows)]
        if *case == 5 {
            assert_eq!(path, &old);
            std::fs::File::options().write(true).open(path).unwrap();
        }
        if *case == 3 {
            assert_eq!(path, &old, "a new modification time alone does not move the restored photo");
            assert_eq!(copy_dng_output_names(&destination).len(), 1);
        } else if let Some(replacement) = replacement {
            assert_ne!(path, &old, "a different file with the same mtime is not the original");
            assert_eq!(std::fs::read(old).unwrap(), replacement);
        }
    }
}

#[test]
fn legacy_copy_as_dng_restores_only_the_matching_converted_sensor() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    use lightcraft_catalog::Op;
    for (replaced, raw_first) in [(false, false), (false, true), (true, false), (true, true)] {
        let dir = super::TestDir::new(&format!("legacy-copy-as-dng-restore-{replaced}-{raw_first}"));
        let raw_path = dir.join("source.orf").to_string_lossy().into_owned();
        let raw_bytes = crate::files::tests::sensor_orf();
        std::fs::write(&raw_path, &raw_bytes).unwrap();
        let mut s = Session::new().with_fs();
        let opts = ImportOptions {
            mode: ImportMode::Copy,
            destination: Some(dir.join("copies").to_string_lossy().into()),
            organize: Organize::Flat,
            convert_dng: true,
            ..Default::default()
        };
        let report = crate::import::import_with(&mut s, std::slice::from_ref(&raw_path), &opts).unwrap();
        let id = PhotoId(report.imported[0]);
        let photo = s.catalog.photo(id).unwrap();
        let original = file_source_path(photo);
        let expected = photo.content_hash.clone();
        assert_eq!(photo.format, "DNG");
        let raw_hash = Some(lightcraft_preview::hash_bytes(&raw_bytes).to_string());
        assert_ne!(expected, raw_hash);
        s.catalog
            .apply(Op::SetContent {
                id,
                width: photo.width,
                height: photo.height,
                file_size: raw_bytes.len() as u64,
                content_hash: raw_hash,
                preview_only: None,
                preview_checked: String::new(),
            })
            .unwrap();
        s.catalog.apply(Op::SetDngOrigin { id, origin: None }).unwrap();
        s.catalog.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
        let before = s.catalog.photo(id).unwrap().clone();
        if replaced {
            let mut other = lightcraft_raw::decode(&std::fs::read(&original).unwrap()).unwrap();
            let lightcraft_raw::RawData::U16(samples) = &mut other.data else { panic!("integer fixture") };
            if raw_first {
                other.orientation = lightcraft_geom::Orientation::Rotate90;
            } else {
                samples[0] ^= 1;
            }
            std::fs::write(&original, lightcraft_raw::write_dng(&other, &Default::default()).unwrap()).unwrap();
        }
        let solo = crate::import::import_with(&mut s, std::slice::from_ref(&original), &ImportOptions::default()).unwrap();
        assert!(solo.imported.is_empty() && solo.restored.is_empty() && solo.failed.len() == 1, "{solo:?}");
        assert!(solo.failed[0].1.contains("could not be verified as the deleted photo's original"), "{solo:?}");
        assert_eq!(s.catalog.photo(id).unwrap(), &before);
        let paths = if raw_first { [raw_path.clone(), original.clone()] } else { [original.clone(), raw_path.clone()] };
        let report = crate::import::import_with(&mut s, &paths, &ImportOptions::default()).unwrap();
        assert!(report.imported.is_empty());
        assert_eq!(s.catalog.photos().count(), 1);
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!(file_source_path(photo), original);
        if replaced {
            assert_eq!(photo, &before);
            assert!(report.restored.is_empty() && report.failed.len() == 2, "{report:?}");
            let reasons: Vec<&str> = report.failed.iter().map(|(_, why)| why.as_str()).collect();
            assert!(reasons.iter().any(|why| why.contains("could not be verified as the deleted photo's original")), "{report:?}");
            assert!(reasons.iter().any(|why| why.contains("could not be verified against this raw")), "{report:?}");
        } else {
            assert_eq!(report.restored, [id.0], "{report:?}");
            assert!(report.failed.is_empty(), "{report:?}");
            assert_eq!(photo.content_hash, expected);
            assert_eq!(photo.file_size, std::fs::metadata(&original).unwrap().len());
            let again = crate::import::import_with(&mut s, std::slice::from_ref(&raw_path), &ImportOptions::default()).unwrap();
            assert_eq!(again.duplicates[0].existing, Some(id.0));
            s.execute("edit.undo", &json!({})).unwrap();
            assert_eq!(s.catalog.photo(id).unwrap(), &before);
            std::fs::remove_file(&original).unwrap();
            let in_place = ImportOptions { destination: Some(dir.to_string_lossy().into()), ..opts.clone() };
            let refused = crate::import::import_with(&mut s, std::slice::from_ref(&raw_path), &in_place).unwrap();
            assert!(refused.failed.len() == 1 && refused.imported.is_empty() && refused.restored.is_empty(), "{refused:?}");
            assert_eq!(s.catalog.photo(id).unwrap(), &before);

            assert_regenerated_dng_copies(&mut s, id, raw_path, opts, expected);
        }
    }
}

fn assert_regenerated_dng_copies(s: &mut Session, id: PhotoId, raw_path: String, opts: crate::import::ImportOptions, expected: Option<String>) {
    use crate::import::ImportOptions;
    use lightcraft_catalog::Op;
    let dir = Path::new(&raw_path).parent().unwrap();
    let before = s.catalog.photo(id).unwrap();
    let original = file_source_path(before);
    let mut copy = (**before).clone();
    copy.id = s.catalog.alloc_photo_id();
    copy.copy_of = Some(id);
    copy.deleted = false;
    let copy_id = copy.id;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    let elsewhere = ImportOptions { destination: Some(dir.join("elsewhere").to_string_lossy().into()), ..opts.clone() };
    let recovered = crate::import::import_with(s, std::slice::from_ref(&raw_path), &elsewhere).unwrap();
    assert_eq!(recovered.restored, [id.0], "{recovered:?}");
    let master = s.catalog.photo(id).unwrap();
    assert_eq!(master.content_hash, expected);
    assert_ne!(file_source_path(master), original);
    let copy = s.catalog.photo(copy_id).unwrap();
    assert_eq!(copy.source, master.source);
    assert_eq!(copy.content_hash, expected);
    let repaired_path = file_source_path(master);
    let again = crate::import::import_with(s, std::slice::from_ref(&raw_path), &ImportOptions::default()).unwrap();
    assert_eq!(again.duplicates[0].existing, Some(id.0));

    // A second recovery matches the repaired DNG by output hash. Its virtual
    // copy has that same hash and must still follow the deleted master.
    // The infrared look this import would give a new photo is not the restored one's: the DNG is made again.
    let preset = serde_json::from_value(json!({"id": "ir", "name": "IR", "group": "Mine", "settings": {"infrared": true}})).unwrap();
    let opts = ImportOptions { preset: Some(preset), ..opts };
    // Both read the sidecar beside the old file, not one beside the new.
    std::fs::remove_file(&repaired_path).unwrap();
    s.catalog.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    for id in [id, copy_id] {
        let read = crate::sidecar::SidecarEnding::of(&Path::new(&repaired_path).with_extension("xmp"), &repaired_path);
        let profile = Some(crate::sidecar::read_record(s.catalog.photo(id).unwrap(), read.as_ref()));
        s.catalog.apply(Op::SetSidecarReadProfile { id, profile }).unwrap();
    }
    let recovered = crate::import::import_with(s, &[raw_path], &opts).unwrap();
    assert_eq!(recovered.restored, [id.0], "{recovered:?}");
    let master = s.catalog.photo(id).unwrap();
    assert_ne!(file_source_path(master), repaired_path);
    let copy = s.catalog.photo(copy_id).unwrap();
    assert_eq!(copy.source, master.source);
    for p in [master, copy] {
        assert!(matches!(crate::sidecar::sidecar_read(p), Some((_, None))), "{:?}", p.sidecar_read_profile);
    }
}

#[test]
fn copy_as_dng_restores_the_original_conversion_with_its_embedded_edits() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    let dir = super::TestDir::new("restore-converted-dng");
    let source = dir.join("source.orf");
    std::fs::write(&source, crate::files::tests::sensor_orf()).unwrap();
    let paths = [source.to_string_lossy().into_owned()];
    let mut s = Session::new().with_fs();
    let added = crate::import::import_with(&mut s, &paths, &ImportOptions::default()).unwrap();
    let id = PhotoId(added.imported[0]);
    s.execute("library.select", &json!({"ids":[id.0]})).unwrap();
    s.execute("photo.rate", &json!({"ids":[id.0], "rating":4})).unwrap();
    let converted = s.execute("photo.convertToDng", &json!({"ids":[id.0]})).unwrap();
    assert_eq!(converted["converted"][0]["id"], id.0, "{converted}");
    s.auto_version(id);
    let original = s.catalog.photo(id).unwrap().clone();
    let output = file_source_path(&original);
    let bytes = std::fs::read(&output).unwrap();
    s.execute("photo.delete", &json!({"ids":[id.0]})).unwrap();
    let destination = dir.join("copies");
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(destination.to_string_lossy().into_owned()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let report = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    assert_eq!(report.restored, [id.0], "{report:?}");
    assert!(report.imported.is_empty() && report.failed.is_empty(), "{report:?}");
    assert_eq!(s.catalog.photo(id).unwrap(), &original);
    assert_eq!(std::fs::read(output).unwrap(), bytes);
    assert!(copy_dng_output_names(&destination).is_empty());
}

/// A raw converted while importing turns out to be a DNG the library has: the duplicate is of that photo, and its
/// deleted virtual copy stays deleted (issue #6863).
#[test]
fn copy_as_dng_leaves_a_deleted_virtual_copy_of_a_library_dng_deleted() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    let dir = super::TestDir::new("convert-to-copied-dng");
    let source = dir.join("source.orf");
    std::fs::write(&source, crate::files::tests::sensor_orf()).unwrap();
    let raw = [source.to_string_lossy().into_owned()];
    let convert_into = |folder: &str| ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dir.join(folder).to_string_lossy().into_owned()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let mut other = Session::new().with_fs();
    let made = crate::import::import_with(&mut other, &raw, &convert_into("other")).unwrap();
    let dng = file_source_path(other.catalog.photo(PhotoId(made.imported[0])).unwrap());

    // (this library took the DNG as a file: it doesn't know which raw it was made from)
    let mut s = Session::new().with_fs();
    let original = crate::import::import_with(&mut s, &[dng], &ImportOptions::default()).unwrap().imported[0];
    s.execute("library.select", &json!({"ids": [original]})).unwrap();
    let r = s.execute("photo.virtualCopy", &json!({"ids": [original]})).unwrap();
    s.execute("photo.delete", &json!({"ids": r["ids"]})).unwrap();
    let report = crate::import::import_with(&mut s, &raw, &convert_into("copies")).unwrap();
    assert!(report.imported.is_empty() && report.restored.is_empty() && report.failed.is_empty(), "{report:?}");
    assert_eq!(report.duplicates[0].existing, Some(original), "{report:?}");
}

#[test]
fn an_unusable_copy_destination_does_not_prevent_restoring_an_intact_dng() {
    use crate::import::{ImportMode, ImportOptions};
    let dir = super::TestDir::new("restore-without-write");
    let source = dir.join("source.orf");
    std::fs::write(&source, crate::files::tests::sensor_orf()).unwrap();
    let paths = [source.to_string_lossy().into_owned()];
    let mut s = Session::new().with_fs();
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dir.join("copies").to_string_lossy().into()),
        convert_dng: true,
        ..Default::default()
    };
    let report = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    let id = report.imported[0];
    let path = file_source_path(s.catalog.photo(PhotoId(id)).unwrap());
    s.execute("photo.delete", &json!({"ids":[id]})).unwrap();
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, b"not a directory").unwrap();
    let retry = ImportOptions { destination: Some(blocked.to_string_lossy().into()), ..opts };
    let report = crate::import::import_with(&mut s, &paths, &retry).unwrap();
    assert_eq!(report.restored, [id], "{report:?}");
    assert!(report.failed.is_empty() && report.imported.is_empty());
    assert_eq!(file_source_path(s.catalog.photo(PhotoId(id)).unwrap()), path);
}

#[test]
fn a_replaced_raw_cannot_restore_an_intact_dng_from_a_stale_scan() {
    use crate::import::{ImportMode, ImportOptions};
    let dir = super::TestDir::new("changed-before-restore");
    let source = dir.join("source.orf");
    let mut raw = crate::files::tests::sensor_orf();
    std::fs::write(&source, &raw).unwrap();
    let paths = [source.to_string_lossy().into_owned()];
    let mut s = Session::new().with_fs();
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dir.join("copies").to_string_lossy().into()),
        convert_dng: true,
        ..Default::default()
    };
    let report = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    let id = report.imported[0];
    s.execute("photo.delete", &json!({"ids":[id]})).unwrap();
    s.execute("library.importPreview", &json!({"paths": paths})).unwrap();
    *raw.last_mut().unwrap() ^= 1;
    std::fs::write(&source, raw).unwrap();
    let report = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    assert!(report.restored.is_empty() && !report.failed.is_empty(), "{report:?}");
    assert!(s.catalog.photo(PhotoId(id)).unwrap().deleted);
}

#[test]
fn failed_dng_regeneration_keeps_the_deleted_photo_without_importing_the_raw() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    let dir = super::TestDir::new("failed-dng-restore");
    let source = dir.join("source.orf");
    std::fs::write(&source, crate::files::tests::sensor_orf()).unwrap();
    let paths = [source.to_string_lossy().into_owned()];
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dir.join("copies").to_string_lossy().into_owned()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let mut s = Session::new().with_fs();
    let first = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    let id = PhotoId(first.imported[0]);
    std::fs::remove_file(file_source_path(s.catalog.photo(id).unwrap())).unwrap();
    s.execute("photo.delete", &json!({"ids":[id.0]})).unwrap();
    s.media.file_bytes = Some(std::sync::Arc::new(|_| Err("could not read conversion input".into())));
    let report = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    assert!(report.imported.is_empty() && report.restored.is_empty() && report.failed.len() == 1, "{report:?}");
    assert!(report.failed[0].1.contains("could not be restored"));
    assert!(s.catalog.photo(id).unwrap().deleted);
}

#[test]
fn missing_first_conversion_does_not_make_an_ownerless_duplicate() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let dir = super::TestDir::new("missing-conversion-duplicate");
    let destination = dir.join("copies");
    let paths = ["first.orf", "second.orf"].map(|name| dir.join(name).to_string_lossy().into_owned());
    let bytes = crate::files::tests::sensor_orf();
    for path in &paths {
        std::fs::write(path, &bytes).unwrap();
    }
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(destination.to_string_lossy().into()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let mut session = Session::new().with_fs();
    let mut job = ImportJob::new(&mut session, opts.clone()).unwrap();
    let batch = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
    std::fs::remove_file(destination.join("first.dng")).unwrap();
    let result = commit_prepared(&mut session, &opts, job.now(), batch).unwrap();
    assert!(result.duplicates.is_empty() && result.imported.is_empty(), "{result:?}");
    assert_eq!(result.failed.len(), 2);
}

#[test]
fn copy_as_dng_preserves_a_replaced_duplicate_output_and_refuses_it_for_restore() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    use lightcraft_catalog::Op;
    for deleted in [false, true] {
        let dir = super::TestDir::new(&format!("copy-dng-replaced-output-{deleted}"));
        let destination = dir.join("copies");
        let first = dir.join("first.nef").to_string_lossy().into_owned();
        let second = dir.join("second.nef").to_string_lossy().into_owned();
        let raw = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        for path in [&first, &second] {
            std::fs::write(path, &raw).unwrap();
        }
        let mut session = Session::new().with_fs();
        let opts = ImportOptions {
            mode: ImportMode::Copy,
            destination: Some(destination.to_string_lossy().into()),
            organize: Organize::Flat,
            convert_dng: true,
            ..Default::default()
        };
        // A distinct input that produces the same DNG reaches the output ownership check
        // even when a previous job has recorded the first raw as an alias.
        let mut padded = raw.clone();
        padded.extend_from_slice(&[0; 16]);
        std::fs::write(&second, padded).unwrap();
        let report = crate::import::import_with(&mut session, &[first], &opts).unwrap();
        let id = PhotoId(report.imported[0]);
        let original = file_source_path(session.catalog.photo(id).unwrap());
        if deleted {
            session.catalog.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
            std::fs::remove_file(&original).unwrap();
        }
        let mut job = ImportJob::new(&mut session, opts.clone()).unwrap();
        let batch = job.prepare(&[second], &std::sync::atomic::AtomicBool::new(false));
        let generated = destination.join("second.dng");
        let displaced = dir.join("displaced.dng");
        std::fs::rename(&generated, &displaced).unwrap();
        // A byte-identical replacement is still somebody else's file.
        let bytes = std::fs::read(&displaced).unwrap();
        std::fs::write(&generated, &bytes).unwrap();
        let report = commit_prepared(&mut session, &opts, job.now(), batch).unwrap();
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert!(report.failed[0].1.contains("changed before import"), "{report:?}");
        assert!(report.restored.is_empty() && report.imported.is_empty(), "{report:?}");
        assert_eq!(std::fs::read(&generated).unwrap(), bytes);
        let photo = session.catalog.photo(id).unwrap();
        assert_eq!((photo.deleted, file_source_path(photo)), (deleted, original));
    }
}

fn changed_dng_sample(original: &[u8]) -> Vec<u8> {
    let mut changed = lightcraft_raw::decode(original).unwrap();
    let lightcraft_raw::RawData::U16(samples) = &mut changed.data else { panic!("integer fixture") };
    samples[0] ^= 1;
    let bytes = lightcraft_raw::write_dng(&changed, &Default::default()).unwrap();
    lightcraft_raw::decode(&bytes).unwrap();
    assert_ne!(lightcraft_preview::hash_bytes(&bytes), lightcraft_preview::hash_bytes(original));
    bytes
}

#[test]
fn a_reused_deleted_path_does_not_claim_a_dng_restore() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new("dng-restore-reused");
    let input = dir.join("incoming.nef");
    let raw = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    std::fs::write(&input, raw).unwrap();
    let destination = dir.join("copies");
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(destination.to_string_lossy().into()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let input = input.to_string_lossy().into_owned();
    let mut s = Session::new().with_fs();
    let report = crate::import::import_with(&mut s, std::slice::from_ref(&input), &opts).unwrap();
    let id = PhotoId(report.imported[0]);
    let old = file_source_path(s.catalog.photo(id).unwrap());
    let wanted = std::fs::read(&old).unwrap();
    s.catalog.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    let other = changed_dng_sample(&wanted);
    std::fs::write(&old, &other).unwrap();
    let report = crate::import::import_with(&mut s, &[old.clone(), input], &opts).unwrap();
    assert_eq!(report.restored, [id.0], "{report:?}");
    assert!(report.imported.is_empty() && report.failed.len() == 1, "{report:?}");
    assert!(report.failed[0].1.contains("could not be verified as the deleted photo's original"), "{report:?}");
    let path = file_source_path(s.catalog.photo(id).unwrap());
    assert_ne!(path, old);
    assert_eq!(std::fs::read(path).unwrap(), wanted);
    assert_eq!(std::fs::read(old).unwrap(), other);
}

#[test]
fn a_changed_generated_dng_never_gets_a_new_catalog_record() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let dir = super::TestDir::new("dng-changed-before-add");
    let source = dir.join("source.orf");
    let destination = dir.join("copies");
    std::fs::write(&source, crate::files::tests::sensor_orf()).unwrap();
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(destination.to_string_lossy().into()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let mut s = Session::new().with_fs();
    let mut job = ImportJob::new(&mut s, opts.clone()).unwrap();
    let batch = job.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    let output = destination.join("source.dng");
    let bytes = changed_dng_sample(&std::fs::read(&output).unwrap());
    #[cfg(windows)]
    {
        // Worker verification denies in-place writes until commit. A name can still change.
        assert!(std::fs::write(&output, &bytes).is_err());
        std::fs::rename(&output, dir.join("displaced.dng")).unwrap();
    }
    std::fs::write(&output, &bytes).unwrap();
    let report = commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
    assert!(report.imported.is_empty() && report.failed.len() == 1, "{report:?}");
    assert!(report.failed[0].1.contains("the converted output at") && report.failed[0].1.contains("changed before import"), "{report:?}");
    assert!(s.catalog.is_empty());
    assert_eq!(std::fs::read(&output).unwrap(), bytes);
    assert!(source.is_file());
}

/// A change that leaves the verified bytes alone (here the permissions, which move the change
/// time) does not make the generated DNG someone else's file.
#[test]
fn a_generated_dng_with_changed_permissions_is_still_imported() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let dir = super::TestDir::new("dng-permissions-before-add");
    let source = dir.join("source.orf");
    let destination = dir.join("copies");
    std::fs::write(&source, crate::files::tests::sensor_orf()).unwrap();
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(destination.to_string_lossy().into()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let mut s = Session::new().with_fs();
    let mut job = ImportJob::new(&mut s, opts.clone()).unwrap();
    let batch = job.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    let output = destination.join("source.dng");
    let bytes = std::fs::read(&output).unwrap();
    let mut permissions = std::fs::metadata(&output).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&output, permissions).unwrap();
    let report = commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
    assert_eq!(report.imported.len(), 1, "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(std::fs::read(&output).unwrap(), bytes);
}

fn file_source_path(p: &lightcraft_catalog::Photo) -> String {
    match &p.source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => panic!("file photo"),
    }
}

fn copy_dng_output_names(destination: &Path) -> Vec<std::ffi::OsString> {
    let mut files: Vec<_> = std::fs::read_dir(destination).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    files.sort();
    files
}

#[test]
fn relink_updates_source_classification_and_keeps_offline_undo_redo() {
    use crate::media::SourceLevel;
    use lightcraft_catalog::MediaKind;
    for raw_first in [false, true] {
        let dir = super::TestDir::new(&format!("relink-kind-{raw_first}"));
        let png = dir.join("rendered.png");
        let dng = dir.join("sensor.dng");
        write_png(&png, 30);
        std::fs::write(&dng, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        let (original, target) = if raw_first { (&dng, &png) } else { (&png, &dng) };
        let library = dir.join("library");
        let mut s = Session::new().with_fs();
        s.open_library(&library, false).unwrap();
        s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": 0.4})).unwrap();
        let before = s.catalog.photo(id).unwrap().clone();
        assert_eq!(s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap()["built"], 1);
        s.execute("photo.relink", &json!({"id": id.0, "path": target.to_string_lossy()})).unwrap();
        let after = s.catalog.photo(id).unwrap().clone();
        assert_eq!(after.kind, if raw_first { MediaKind::Image } else { MediaKind::Raw });
        assert_eq!(after.format, if raw_first { "PNG" } else { "DNG" });
        assert_eq!(after.develop, before.develop, "relink preserves edits");
        assert_eq!(s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap()["built"], 1);
        std::fs::rename(original, original.with_extension("offline")).unwrap();
        std::fs::rename(target, target.with_extension("offline")).unwrap();
        s.media.forget(id);
        let p = s.catalog.photo(id).unwrap();
        let source = s.media.source_ref(p, SourceLevel::Preview).load_source().unwrap();
        assert!(source.from_proxy);
        assert_eq!(source.info_or(crate::media::source_info(p)).raw, !raw_first);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap(), &before);
        let p = s.catalog.photo(id).unwrap();
        let source = s.media.source_ref(p, SourceLevel::Preview).load_source().unwrap();
        assert_eq!(source.info_or(crate::media::source_info(p)).raw, raw_first);
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap(), &after);
        let p = s.catalog.photo(id).unwrap();
        let source = s.media.source_ref(p, SourceLevel::Preview).load_source().unwrap();
        assert_eq!(source.info_or(crate::media::source_info(p)).raw, !raw_first);
        // Finish the opening refresh before reopening can start an unowned marker writer.
        if let Some(refresh) = crate::cmd::previews::refresh_stale_smart_previews(&mut s) {
            refresh.join().unwrap();
        }
        assert!(crate::smart::look_checked(s.media.smart_dir.as_ref().unwrap()));
        s.persist().unwrap();
        drop(s);
        let mut reopened = Session::new().with_fs();
        reopened.open_library(&library, false).unwrap();
        assert_eq!(reopened.catalog.photo(id).unwrap(), &after);
    }
}

/// An Auto white balance stores the numbers worked out on the photo's own pixels. A preset on Auto
/// carries the temperature and tint of the photo it was saved from; importing with it, or through the
/// import defaults, gives the photo its own Auto, as `develop.wb` does, not the preset's numbers.
#[test]
fn import_with_an_auto_white_balance_preset_works_out_the_photos_own_auto() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    use lightcraft_develop::{Preset, WbMode};
    let src = temp_dir("auto-wb-preset");
    write_png(&src.join("one.png"), 40);
    write_png(&src.join("two.png"), 200);
    let preset = Preset {
        id: "user.0.auto-foreign".into(),
        name: "Auto foreign".into(),
        group: "User Presets".into(),
        settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
        favorite: false,
        builtin: false,
    };
    let foreign = (3000.0, 40.0);
    let stored = |s: &Session, name: &str| {
        let p = s.catalog.photos().find(|p| p.file_name == name).unwrap();
        (p.id, p.develop.wb)
    };
    let mut s = Session::new().with_fs();
    s.presets.push(preset.clone());

    // import with the preset
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let opts = ImportOptions { preset: Some(preset.clone()), ..Default::default() };
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let prepared = job.prepare(&[src.join("one.png").to_string_lossy().into_owned()], &cancel);
    commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let (one, imported) = stored(&s, "one.png");
    assert_eq!(imported.mode, WbMode::Auto);

    // the same photo given its Auto by develop.wb
    s.execute("library.select", &json!({"ids": [one.0], "active": one.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let own = stored(&s, "one.png").1;
    assert!((own.temp, own.tint) != foreign, "the test photo's own Auto must differ from the preset's numbers");
    assert_eq!((imported.temp, imported.tint), (own.temp, own.tint), "import with the preset keeps the preset's numbers instead of the photo's Auto");

    // import defaults
    s.presets.push(Preset { id: "user.1.default".into(), ..preset.clone() });
    s.import_defaults.other_preset = Some("user.1.default".into());
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let prepared = job.prepare(&[src.join("two.png").to_string_lossy().into_owned()], &cancel);
    commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let (two, by_default) = stored(&s, "two.png");
    s.execute("library.select", &json!({"ids": [two.0], "active": two.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let own = stored(&s, "two.png").1;
    assert_eq!((by_default.temp, by_default.tint), (own.temp, own.tint), "import defaults keep the preset's numbers instead of the photo's Auto");
    let _ = std::fs::remove_dir_all(src);
}

/// `preset.apply` of an Auto preset on a photo (the reference for what an import should give).
#[test]
fn preset_apply_of_an_auto_white_balance_preset_on_an_imported_photo() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("auto-wb-apply");
    write_png(&src.join("one.png"), 40);
    let mut s = Session::new().with_fs();
    s.presets.push(lightcraft_develop::Preset {
        id: "user.0.auto-foreign".into(),
        name: "Auto foreign".into(),
        group: "User Presets".into(),
        settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
        favorite: false,
        builtin: false,
    });
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let prepared = job.prepare(&[src.join("one.png").to_string_lossy().into_owned()], &cancel);
    commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    s.execute("preset.apply", &json!({"id": "user.0.auto-foreign"})).unwrap();
    let wb = s.develop_of(id).unwrap().wb;
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let own = s.develop_of(id).unwrap().wb;
    assert_eq!((wb.temp, wb.tint), (own.temp, own.tint), "preset.apply: {:?}, develop.wb auto: {:?}", (wb.temp, wb.tint), (own.temp, own.tint));
    let _ = std::fs::remove_dir_all(src);
}

/// Two imported photos whose own Auto white balances differ from each other and from (3000 K, +40), with an Auto preset
/// carrying those numbers, both imported with no preset (neither is on Auto).
fn two_photos_for_auto_wb(tag: &str) -> (Session, std::path::PathBuf, [lightcraft_catalog::PhotoId; 2], lightcraft_develop::Preset) {
    let dir = temp_dir(tag);
    write_png(&dir.join("one.png"), 40);
    write_png(&dir.join("two.png"), 200);
    let preset = lightcraft_develop::Preset {
        id: "user.0.auto-foreign".into(),
        name: "Auto foreign".into(),
        group: "User Presets".into(),
        settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
        favorite: false,
        builtin: false,
    };
    let mut s = Session::new().with_fs();
    s.presets.push(preset.clone());
    let paths: Vec<String> = ["one.png", "two.png"].iter().map(|n| dir.join(n).to_string_lossy().into_owned()).collect();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let id_of = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let ids = [id_of(&s, "one.png"), id_of(&s, "two.png")];
    (s, dir, ids, preset)
}

/// The photo's own Auto, as `develop.wb` stores it (the photo is left on Auto).
fn own_auto_of(s: &mut Session, id: lightcraft_catalog::PhotoId) -> lightcraft_develop::WhiteBalance {
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    s.develop_of(id).unwrap().wb
}

/// The hover preview of a preset on Auto shows what `preset.apply` stores: the photo's own Auto, not the preset's numbers.
#[test]
fn preset_preview_of_an_auto_white_balance_preset_shows_the_photos_own_auto() {
    let (mut s, dir, [one, _], preset) = two_photos_for_auto_wb("auto-wb-preview");
    let previewed = s.preset_applied(one, &preset, 1.0).unwrap().wb;
    let own = own_auto_of(&mut s, one);
    assert_ne!((own.temp, own.tint), (3000.0, 40.0), "the photo's own Auto must differ from the preset's numbers");
    assert_eq!((previewed.temp, previewed.tint), (own.temp, own.tint));
    let _ = std::fs::remove_dir_all(dir);
}

/// Pasting or syncing White Balance from a photo on Auto gives each target its own Auto, not the numbers of the photo
/// copied from.
#[test]
fn paste_and_sync_of_an_auto_white_balance_give_the_target_its_own_auto() {
    let (mut s, dir, [one, two], _) = two_photos_for_auto_wb("auto-wb-paste");
    let from = own_auto_of(&mut s, two);
    let own = {
        // the target's own Auto (and back to the state it started in)
        let own = own_auto_of(&mut s, one);
        s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
        own
    };
    assert_ne!((own.temp, own.tint), (from.temp, from.tint), "the two photos must differ in their own Auto");
    s.execute("library.select", &json!({"ids": [two.0], "active": two.0})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["whiteBalance"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [one.0]})).unwrap();
    let pasted = s.develop_of(one).unwrap().wb;
    assert_eq!((pasted.mode, pasted.temp, pasted.tint), (lightcraft_develop::WbMode::Auto, own.temp, own.tint), "paste");
    s.execute("library.select", &json!({"ids": [one.0], "active": one.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    s.execute("library.select", &json!({"ids": [one.0, two.0], "active": two.0})).unwrap();
    s.execute("develop.sync", &json!({"groups": ["whiteBalance"]})).unwrap();
    let synced = s.develop_of(one).unwrap().wb;
    assert_eq!((synced.mode, synced.temp, synced.tint), (lightcraft_develop::WbMode::Auto, own.temp, own.tint), "sync");
    let _ = std::fs::remove_dir_all(dir);
}

/// `develop.merge` of an Auto white balance, with or without numbers, gives the photo its own Auto.
#[test]
fn merge_of_an_auto_white_balance_gives_the_photo_its_own_auto() {
    let (mut s, dir, [one, _], _) = two_photos_for_auto_wb("auto-wb-merge");
    let own = own_auto_of(&mut s, one);
    for wb in [json!({"mode": "auto"}), json!({"mode": "auto", "temp": 3000.0, "tint": 40.0})] {
        s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"wb": wb}})).unwrap();
        let got = s.develop_of(one).unwrap().wb;
        assert_eq!((got.mode, got.temp, got.tint), (lightcraft_develop::WbMode::Auto, own.temp, own.tint), "{wb}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The Auto white balance of a preset is worked out from pixels the import's worker read, so the commit decodes
/// nothing: the file may be gone by then. Without a read (a file that did not decode) the preset's numbers stay.
#[test]
fn the_import_commit_reads_no_pixels_for_an_auto_white_balance() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("auto-wb-commit-reads-nothing");
    for (name, v) in [("gone.png", 40), ("unread.png", 200)] {
        write_png(&src.join(name), v);
    }
    let preset = auto_foreign_preset();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let prepare = |s: &mut Session, name: &str| {
        let mut job = ImportJob::new(s, ImportOptions { preset: Some(preset.clone()), ..Default::default() }).unwrap();
        let prepared = job.prepare(&[src.join(name).to_string_lossy().into_owned()], &cancel);
        (job, prepared)
    };
    let mut s = Session::new().with_fs();
    let (job, prepared) = prepare(&mut s, "gone.png");
    std::fs::remove_file(src.join("gone.png")).unwrap();
    commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let wb = s.catalog.photos().next().unwrap().develop.wb;
    assert_eq!(wb.mode, lightcraft_develop::WbMode::Auto);
    assert_ne!((wb.temp, wb.tint), (3000.0, 40.0), "the photo's own Auto, from the pixels read before the commit");

    let mut s = Session::new().with_fs();
    let (job, mut prepared) = prepare(&mut s, "unread.png");
    prepared.forget_auto_reads();
    commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let wb = s.catalog.photos().next().unwrap().develop.wb;
    assert_eq!((wb.mode, wb.temp, wb.tint), (lightcraft_develop::WbMode::Auto, 3000.0, 40.0));
    let _ = std::fs::remove_dir_all(src);
}

/// The reads an import makes for a preset on Auto, whether or not it converts a negative too, and the parallel work inside
/// each decode, run on a pool of their own that leaves part of the machine to the interactive work of the global pool.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_auto_reads_of_an_import_stay_on_their_bounded_pool() {
    use rayon::prelude::*;
    use std::{
        collections::HashSet,
        sync::{Arc, Mutex},
        thread::{ThreadId, current},
    };
    let src = temp_dir("auto-wb-pool");
    let paths: Vec<String> = (0..4u8)
        .map(|i| {
            let path = src.join(format!("{i}.png"));
            write_png(&path, 40 + i * 40);
            path.to_string_lossy().into_owned()
        })
        .collect();
    let pool = crate::import::auto_read_pool().expect("the pool starts");
    let own: HashSet<ThreadId> = pool.broadcast(|_| current().id()).into_iter().collect();
    let auto = auto_foreign_preset();
    let converting = converting_preset("user.0.auto-converting", json!({"wb": auto.settings["wb"]}));
    for preset in [auto, converting] {
        let name = preset.name.clone();
        let mut s = Session::new().with_fs();
        let decode = s.media.file_loader.clone().unwrap();
        let ran_on = Arc::new(Mutex::new(HashSet::<ThreadId>::new()));
        let seen = ran_on.clone();
        s.media.file_loader = Some(Arc::new(move |path, edge, with| {
            let nested: Vec<ThreadId> = (0..256).into_par_iter().map(|_| current().id()).collect();
            seen.lock().unwrap().extend(nested.into_iter().chain([current().id()]));
            decode(path, edge, with)
        }));
        let opts = crate::import::ImportOptions { preset: Some(preset), ..Default::default() };
        crate::import::ImportJob::new(&mut s, opts).unwrap().prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
        let ran_on = ran_on.lock().unwrap();
        assert!(!ran_on.is_empty() && ran_on.is_subset(&own), "{name}: a read ran outside the import's pool");
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    assert!(cores <= 2 || own.len() < cores, "the pool leaves no core free");
    let _ = std::fs::remove_dir_all(src);
}

fn auto_foreign_preset() -> lightcraft_develop::Preset {
    lightcraft_develop::Preset {
        id: "user.0.auto-foreign".into(),
        name: "Auto foreign".into(),
        group: "User Presets".into(),
        settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
        favorite: false,
        builtin: false,
    }
}

/// Import `name` from `dir` with `opts` (in a session that has the Auto preset), and the photo it made.
fn import_with_opts(
    s: &mut Session,
    dir: &std::path::Path,
    name: &str,
    opts: crate::import::ImportOptions,
) -> std::sync::Arc<lightcraft_catalog::Photo> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut job = crate::import::ImportJob::new(s, opts).unwrap();
    let prepared = job.prepare(&[dir.join(name).to_string_lossy().into_owned()], &cancel);
    crate::import::commit_prepared(s, &job.opts, job.now(), prepared).unwrap();
    s.catalog.photos().find(|p| p.file_name == name).unwrap().clone()
}

/// A sidecar's own Auto white balance (its numbers are the photo's) is not replaced by a computed one, whether the
/// Auto before it came from a default preset or the import's preset names no white balance.
#[test]
fn a_sidecars_own_auto_white_balance_survives_an_import_with_presets() {
    use crate::import::ImportOptions;
    use lightcraft_develop::{DevelopSettings, WbMode, WbScale, WhiteBalance};
    let src = temp_dir("auto-wb-sidecar-own");
    let sidecar = DevelopSettings { wb: WhiteBalance { mode: WbMode::Auto, temp: 4800.0, tint: 12.0, scale: WbScale::Kelvin }, ..Default::default() };
    let xmp = lightcraft_meta::write_xmp_lc(
        &lightcraft_meta::Metadata { rating: Some(3), ..Default::default() },
        &[("settings", serde_json::to_string(&sidecar).unwrap().as_str())],
    );
    let neutral = lightcraft_develop::Preset {
        id: "user.1.warm".into(),
        name: "Warm".into(),
        settings: json!({"light": {"exposure": 0.5}}),
        ..auto_foreign_preset()
    };
    for (name, by_default) in [("default.png", true), ("explicit.png", false)] {
        write_png(&src.join(name), 40);
        std::fs::write(src.join(name.replace(".png", ".xmp")), &xmp).unwrap();
        let mut s = Session::new().with_fs();
        s.presets.extend([auto_foreign_preset(), neutral.clone()]);
        let opts = if by_default {
            s.import_defaults.other_preset = Some("user.0.auto-foreign".into());
            ImportOptions::default()
        } else {
            ImportOptions { preset: Some(neutral.clone()), ..Default::default() }
        };
        let p = import_with_opts(&mut s, &src, name, opts);
        assert_eq!((p.develop.wb.mode, p.develop.wb.temp, p.develop.wb.tint), (WbMode::Auto, 4800.0, 12.0), "{name}: the sidecar's numbers");
    }
    let _ = std::fs::remove_dir_all(src);
}

/// Each Auto look a preset brought is worked out on its own settings: the import look of a default preset on Auto is
/// not left on the preset's numbers when the import's own preset gives another Auto.
#[test]
fn the_import_look_of_a_default_auto_preset_gets_the_photos_own_auto() {
    use crate::import::ImportOptions;
    let src = temp_dir("auto-wb-import-look");
    write_png(&src.join("one.png"), 40);
    let other = lightcraft_develop::Preset {
        id: "user.1.auto-other".into(),
        name: "Auto other".into(),
        settings: json!({"wb": {"mode": "auto", "temp": 2500.0, "tint": -10.0, "scale": "kelvin"}}),
        ..auto_foreign_preset()
    };
    let mut s = Session::new().with_fs();
    s.presets.extend([auto_foreign_preset(), other.clone()]);
    s.import_defaults.other_preset = Some("user.0.auto-foreign".into());
    let p = import_with_opts(&mut s, &src, "one.png", ImportOptions { preset: Some(other), ..Default::default() });
    let look = p.import_look.as_ref().expect("the default preset's look").wb;
    assert_eq!(look.mode, lightcraft_develop::WbMode::Auto);
    assert_ne!((look.temp, look.tint), (3000.0, 40.0), "the default preset's numbers");
    assert_eq!((look.temp, look.tint), (p.develop.wb.temp, p.develop.wb.tint), "the photo's own Auto, as its settings have it");
    let _ = std::fs::remove_dir_all(src);
}

/// A photo browsed in Local with an Auto preset is untouched: the browse baseline is taken after its Auto is worked out.
#[test]
fn a_local_import_with_an_auto_white_balance_preset_leaves_the_photo_untouched() {
    use crate::import::ImportOptions;
    let src = temp_dir("auto-wb-local");
    write_png(&src.join("one.png"), 40);
    let mut s = Session::new().with_fs();
    let p = import_with_opts(&mut s, &src, "one.png", ImportOptions { preset: Some(auto_foreign_preset()), local: true, ..Default::default() });
    assert_ne!((p.develop.wb.temp, p.develop.wb.tint), (3000.0, 40.0), "the Auto was worked out");
    assert!(p.untouched_local());
    let _ = std::fs::remove_dir_all(src);
}

/// A History step the preset was recorded as has the photo's own Auto even when the settings left the preset's Auto
/// since (a recipe that names white balance: `ImportJob::new` refuses one, the commit must not rely on that).
#[test]
fn a_history_step_of_an_auto_preset_has_the_photos_own_auto_after_a_recipe_names_white_balance() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("auto-wb-step");
    write_png(&src.join("one.png"), 40);
    let mut s = Session::new().with_fs();
    let preset = auto_foreign_preset();
    let mut job = ImportJob::new(&mut s, ImportOptions { preset: Some(preset.clone()), ..Default::default() }).unwrap();
    let prepared = job.prepare(&[src.join("one.png").to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    let opts = ImportOptions { recipe: vec![("wb.temp".into(), 6000.0)], ..job.opts.clone() };
    commit_prepared(&mut s, &opts, job.now(), prepared).unwrap();
    let p = s.catalog.photos().find(|p| p.file_name == "one.png").unwrap();
    assert_eq!(p.develop.wb.temp, 6000.0, "the recipe's own white balance");
    let step = p.history.iter().find(|h| h.label.starts_with("Preset")).expect("the preset's step");
    assert_eq!(step.settings.wb.mode, lightcraft_develop::WbMode::Auto);
    assert_ne!((step.settings.wb.temp, step.settings.wb.tint), (3000.0, 40.0), "the preset's numbers are not this photo's");
    assert_eq!(p.develop.wb.tint, step.settings.wb.tint, "the tint the recipe leaves out is the photo's own");
    let _ = std::fs::remove_dir_all(src);
}

/// The import look (the default preset's, which the Before view shows) is worked out on the photo's pixels also when a
/// sidecar gives the settings a white balance of their own: the sidecar's numbers stay in the settings.
#[test]
fn the_import_look_gets_its_own_auto_when_a_sidecar_names_white_balance() {
    use crate::import::ImportOptions;
    use lightcraft_develop::{DevelopSettings, WbMode, WbScale, WhiteBalance};
    let src = temp_dir("auto-wb-look-sidecar");
    write_png(&src.join("one.png"), 40);
    let sidecar =
        DevelopSettings { wb: WhiteBalance { mode: WbMode::Custom, temp: 4800.0, tint: 12.0, scale: WbScale::Kelvin }, ..Default::default() };
    let xmp = lightcraft_meta::write_xmp_lc(
        &lightcraft_meta::Metadata { rating: Some(3), ..Default::default() },
        &[("settings", serde_json::to_string(&sidecar).unwrap().as_str())],
    );
    std::fs::write(src.join("one.xmp"), &xmp).unwrap();
    let mut s = Session::new().with_fs();
    s.presets.push(auto_foreign_preset());
    s.import_defaults.other_preset = Some("user.0.auto-foreign".into());
    let p = import_with_opts(&mut s, &src, "one.png", ImportOptions::default());
    assert_eq!((p.develop.wb.mode, p.develop.wb.temp, p.develop.wb.tint), (WbMode::Custom, 4800.0, 12.0), "the sidecar's own");
    let look = p.import_look.as_ref().expect("the default preset's look").wb;
    assert_eq!(look.mode, WbMode::Auto);
    assert_ne!((look.temp, look.tint), (3000.0, 40.0), "the photo's own Auto, not the preset's numbers");
    let _ = std::fs::remove_dir_all(src);
}

/// A sidecar that switches the negative conversion on needs the whole thumbnail (a conversion is not linear), though no
/// preset converts a negative: the photo still gets its own Auto, not the Auto-only preset's numbers.
#[test]
fn a_sidecar_with_a_negative_conversion_keeps_its_read_whole_for_auto() {
    use crate::import::ImportOptions;
    use lightcraft_develop::{DevelopSettings, WbMode};
    let src = temp_dir("auto-wb-sidecar-negative");
    write_png_sized(&src.join("one.png"), 40, 512, 341);
    let mut sidecar = DevelopSettings::default();
    sidecar.negative.enabled = true;
    let xmp = lightcraft_meta::write_xmp_lc(
        &lightcraft_meta::Metadata { rating: Some(3), ..Default::default() },
        &[("settings", serde_json::to_string(&sidecar).unwrap().as_str())],
    );
    std::fs::write(src.join("one.xmp"), &xmp).unwrap();
    let mut s = Session::new().with_fs();
    let p = import_with_opts(&mut s, &src, "one.png", ImportOptions { preset: Some(auto_foreign_preset()), ..Default::default() });
    assert!(p.develop.negative.enabled, "the sidecar's conversion");
    assert_eq!(p.develop.wb.mode, WbMode::Auto);
    assert_ne!((p.develop.wb.temp, p.develop.wb.tint), (3000.0, 40.0), "the photo's own Auto, not the preset's numbers");
    let _ = std::fs::remove_dir_all(src);
}

/// A default preset that converts a negative gives the files it applies to an Auto worked out on the positive, not every
/// file: a rendered image takes the other default preset, which does not. No file keeps its pixels.
#[test]
fn only_files_a_negative_default_applies_to_keep_their_read_whole() {
    use crate::import::{ImportJob, ImportOptions};
    let src = temp_dir("auto-wb-negative-default");
    write_png_sized(&src.join("one.png"), 40, 512, 341);
    let negative = lightcraft_develop::Preset {
        id: "user.1.negative".into(),
        settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}, "negative": {"enabled": true}}),
        ..auto_foreign_preset()
    };
    let kept_with = |raw: &str, other: &str| {
        let mut s = Session::new().with_fs();
        s.presets.extend([auto_foreign_preset(), negative.clone()]);
        s.import_defaults.raw_preset = Some(raw.into());
        s.import_defaults.other_preset = Some(other.into());
        let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
        let path = src.join("one.png").to_string_lossy().into_owned();
        let prepared = job.prepare(&[path], &std::sync::atomic::AtomicBool::new(false));
        assert_eq!(prepared.auto_reads_with_pixels(), [false], "no read keeps its pixels");
        prepared.auto_reads_converting()
    };
    assert_eq!(kept_with("user.1.negative", "user.0.auto-foreign"), [false], "the raw default's negative is not this file's");
    assert_eq!(kept_with("user.0.auto-foreign", "user.1.negative"), [true], "this file's default converts a negative");
    let _ = std::fs::remove_dir_all(src);
}

/// A file is read for an Auto white balance only when its own settings may end on one: an Auto default preset for raws
/// makes no read of a rendered file, and one for rendered files none of a raw.
#[test]
fn a_file_is_read_for_auto_only_when_the_default_preset_that_applies_to_it_names_auto() {
    use crate::import::{ImportJob, ImportOptions};
    let src = temp_dir("auto-wb-default-for-kind");
    write_png_sized(&src.join("one.png"), 40, 512, 341);
    let reads = |raw: Option<&str>, other: Option<&str>| {
        let mut s = Session::new().with_fs();
        s.presets.push(auto_foreign_preset());
        s.import_defaults.raw_preset = raw.map(Into::into);
        s.import_defaults.other_preset = other.map(Into::into);
        let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
        let path = src.join("one.png").to_string_lossy().into_owned();
        job.prepare(&[path], &std::sync::atomic::AtomicBool::new(false)).auto_reads_with_pixels().len()
    };
    assert_eq!(reads(Some("user.0.auto-foreign"), None), 0, "only the raw default names Auto: a PNG is not read");
    assert_eq!(reads(None, Some("user.0.auto-foreign")), 1, "the default for this file names Auto");
    let _ = std::fs::remove_dir_all(src);
}

/// A synchronous import is one prepare and one commit: one Undo step however many files it lists, and a TIFF listed
/// before the raw of its name does not take the raw's stem sidecar, however far apart they are in the list.
#[test]
fn a_long_import_is_one_undo_step_and_the_raw_keeps_its_stem_sidecar() {
    use crate::import::ImportOptions;
    let src = temp_dir("auto-wb-one-commit");
    write_raw(&src.join("IMG_1.NEF"));
    write_tiff(&src.join("IMG_1.TIF"), 7);
    std::fs::write(
        src.join("IMG_1.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let names: Vec<String> = (0..130).map(|i| format!("p{i:03}.png")).collect();
    for (i, n) in names.iter().enumerate() {
        write_png(&src.join(n), 20 + i as u8);
    }
    // (the TIFF first, the raw last, 130 files between)
    let paths: Vec<String> = std::iter::once("IMG_1.TIF".to_string())
        .chain(names.iter().cloned())
        .chain(std::iter::once("IMG_1.NEF".to_string()))
        .map(|n| src.join(n).to_string_lossy().into_owned())
        .collect();
    let mut s = Session::new().with_fs();
    let undo0 = s.undo.len();
    let report = crate::import::import_with(&mut s, &paths, &ImportOptions { preset: Some(auto_foreign_preset()), ..Default::default() }).unwrap();
    assert_eq!((report.scanned, report.imported.len(), report.failed.len()), (132, 132, 0), "{:?}", report.failed);
    assert_eq!(s.undo.len(), undo0 + 1, "one Undo step");
    let rating = |name: &str| s.catalog.photos().find(|p| p.file_name == name).map(|p| p.rating).unwrap_or_default();
    assert_eq!((rating("IMG_1.NEF"), rating("IMG_1.TIF")), (5, 0), "the raw owns the stem sidecar");
    assert!(s.catalog.photos().filter(|p| p.file_name.starts_with('p')).all(|p| p.develop.wb.temp != 3000.0));
    let _ = std::fs::remove_dir_all(src);
}

/// After a Cancel, a file that was to be read for its Auto is not imported with the preset's numbers: it is left out
/// of the import and not reported as a failure, and the batch says it was cut short. Without the Cancel the same file is imported on its own Auto.
#[test]
fn a_cancel_before_the_auto_reads_imports_no_photo_on_the_presets_numbers() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("auto-wb-cancel-reads");
    write_png(&src.join("one.png"), 40);
    write_png(&src.join("two.png"), 200);
    let mut s = Session::new().with_fs();
    let mut job = ImportJob::new(&mut s, ImportOptions { preset: Some(auto_foreign_preset()), ..Default::default() }).unwrap();
    let paths: Vec<String> = ["one.png", "two.png"].iter().map(|n| src.join(n).to_string_lossy().into_owned()).collect();
    let mut prepared = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
    prepared.forget_auto_reads();
    prepared.forget_auto_reads();
    assert!(!prepared.read_autos(&job, &std::sync::atomic::AtomicBool::new(false)), "read as ever with no Cancel");
    prepared.forget_auto_reads();
    let cut = prepared.read_autos(&job, &std::sync::atomic::AtomicBool::new(true));
    assert!(cut, "the reads were not made");
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    assert!(report.imported.is_empty(), "{:?}", report.imported);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(s.catalog.photos().all(|p| p.develop.wb.temp != 3000.0), "no photo keeps the preset's numbers");
    let _ = std::fs::remove_dir_all(src);
}

/// A file skipped as a copy of another one of the same import is not reported as a duplicate when a Cancel leaves that
/// one out before its Auto or its scan was read: no photo matches it.
#[test]
fn a_cancel_before_the_reads_reports_no_duplicate_of_a_file_left_out() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    for scan in [false, true] {
        let src = temp_dir(if scan { "negative-cancel-twin" } else { "auto-wb-cancel-twin" });
        std::fs::create_dir_all(&src).unwrap();
        let preset = if scan {
            write_scan_png(&src.join("one.png"), 40, 200, 140);
            converting_preset("user.2.convert", json!({}))
        } else {
            write_png(&src.join("one.png"), 40);
            auto_foreign_preset()
        };
        std::fs::copy(src.join("one.png"), src.join("two.png")).unwrap();
        let mut s = Session::new().with_fs();
        let mut job = ImportJob::new(&mut s, ImportOptions { preset: Some(preset), ..Default::default() }).unwrap();
        let paths: Vec<String> = ["one.png", "two.png"].iter().map(|n| src.join(n).to_string_lossy().into_owned()).collect();
        let mut prepared = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        let cut = if scan { prepared.read_scans(&job, &cancelled) } else { prepared.read_autos(&job, &cancelled) };
        assert!(cut, "the read was not made");
        let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        assert!(report.imported.is_empty() && report.failed.is_empty(), "{:?}", report.failed);
        assert!(report.duplicates.is_empty(), "{:?}", report.duplicates);
        let _ = std::fs::remove_dir_all(src);
    }
}

// ---- measuring the negatives an import converts

/// A preset that switches Convert Negative on, with the settings the measurement reads: a crop and a measurement border.
fn converting_preset(id: &str, extra: serde_json::Value) -> lightcraft_develop::Preset {
    let mut settings = json!({
        "negative": {"enabled": true, "measure_border": 0.2},
        "crop": {"geometry": {"rect": {"x0": 0.1, "y0": 0.05, "x1": 0.9, "y1": 0.75}}},
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        // (null: the preset leaves it out)
        match v.is_null() {
            true => drop(settings.as_object_mut().and_then(|o| o.remove(k))),
            false => settings[k] = v.clone(),
        }
    }
    lightcraft_develop::Preset { id: id.into(), name: id.into(), group: "User Presets".into(), settings, favorite: false, builtin: false }
}

/// A PNG with a tonal range in every channel (a scan can be measured); its blue channel's offset is `seed % 40`.
fn write_scan_png(path: &Path, seed: u8, w: usize, h: usize) {
    let data: Vec<[u8; 4]> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            [(x * 220 / w) as u8 + 20, (y * 200 / h) as u8 + 30, ((x + y) * 180 / (w + h)) as u8 + seed % 40, 255]
        })
        .collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
    // (undated files take the clock's time, as `write_png` pins them)
    let secs = crate::import::local_instant(CLOCK).and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
}

/// A PNG of one color: a frame with no tonal range.
fn write_flat_png(path: &Path) {
    let img = lightcraft_raster::Rgba8 { width: 48, height: 32, data: vec![[120, 90, 60, 255]; 48 * 32] };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn import_report(s: &mut Session, dir: &Path, names: &[&str], opts: crate::import::ImportOptions) -> crate::import::ImportReport {
    let paths: Vec<String> = names.iter().map(|n| dir.join(n).to_string_lossy().into_owned()).collect();
    crate::import::import_with(s, &paths, &opts).unwrap()
}

fn photo_named(s: &Session, name: &str) -> std::sync::Arc<lightcraft_catalog::Photo> {
    s.catalog.photos().find(|p| p.file_name == name).unwrap().clone()
}

/// A scan imported with the conversion on is measured as `develop.negative` measures a photo it switches on: inside the
/// photo's own crop and with its own border.
#[test]
fn an_import_that_converts_a_negative_measures_the_scan() {
    use crate::import::ImportOptions;
    let src = temp_dir("negative-import-measured");
    write_scan_png(&src.join("one.png"), 40, 200, 140);
    let mut s = Session::new().with_fs();
    let preset = converting_preset("user.2.convert", json!({}));
    let report = import_report(&mut s, &src, &["one.png"], ImportOptions { preset: Some(preset), ..Default::default() });
    assert!(report.not_measured.is_empty(), "{:?}", report.not_measured);
    let p = photo_named(&s, "one.png");
    assert!(p.develop.negative.enabled);
    assert_eq!(p.develop.negative.measure_border, 0.2, "the preset's border");
    let imported = p.develop.negative.measured.expect("measured by the import");
    // measured again by the command on the photo as imported
    s.execute("library.select", &json!({"ids": [p.id.0]})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    let again = s.develop_of(p.id).unwrap().negative.measured.expect("measured");
    assert_eq!(imported, again, "the same measurement");
    // the border matters: the same crop at another one reads other numbers
    s.execute("develop.negative", &json!({"border": 8.0})).unwrap();
    assert_ne!(s.develop_of(p.id).unwrap().negative.measured, Some(imported));
    let _ = std::fs::remove_dir_all(src);
}

/// Settings that state their own measurement keep it, from a preset or from a sidecar.
#[test]
fn settings_that_state_a_measurement_keep_it() {
    use crate::import::ImportOptions;
    use lightcraft_develop::{DevelopSettings, NegativeMeasurement};
    let src = temp_dir("negative-import-stated");
    write_scan_png(&src.join("preset.png"), 40, 200, 140);
    write_scan_png(&src.join("sidecar.png"), 60, 200, 140);
    let stated = NegativeMeasurement { base: [0.9, 0.6, 0.4], black: [0.8, 0.5, 0.3], white: [0.1, 0.05, 0.02], balance: [1.0, 1.1, 0.9] };
    let mut from_sidecar = DevelopSettings::default();
    from_sidecar.negative.enabled = true;
    from_sidecar.negative.measured = Some(stated);
    let xmp = lightcraft_meta::write_xmp_lc(
        &lightcraft_meta::Metadata { rating: Some(3), ..Default::default() },
        &[("settings", serde_json::to_string(&from_sidecar).unwrap().as_str())],
    );
    std::fs::write(src.join("sidecar.xmp"), &xmp).unwrap();
    let mut s = Session::new().with_fs();
    let preset = converting_preset("user.2.stated", json!({"negative": {"enabled": true, "measured": stated}}));
    let report = import_report(&mut s, &src, &["preset.png"], ImportOptions { preset: Some(preset), ..Default::default() });
    assert!(report.not_measured.is_empty(), "{:?}", report.not_measured);
    assert_eq!(photo_named(&s, "preset.png").develop.negative.measured, Some(stated), "the preset's measurement");
    let report = import_report(
        &mut s,
        &src,
        &["sidecar.png"],
        ImportOptions { preset: Some(converting_preset("user.2.plain", json!({}))), ..Default::default() },
    );
    assert!(report.not_measured.is_empty(), "{:?}", report.not_measured);
    // (the sidecar's settings come first and the preset's conversion on top: the sidecar's measurement stays)
    assert_eq!(photo_named(&s, "sidecar.png").develop.negative.measured, Some(stated), "the sidecar's measurement");
    let _ = std::fs::remove_dir_all(src);
}

/// A frame with no tonal range imports converted, with no measurement, and the report says why; the frame next to it is
/// measured.
#[test]
fn a_flat_frame_imports_converted_unmeasured_and_is_reported() {
    use crate::import::ImportOptions;
    let src = temp_dir("negative-import-flat");
    write_flat_png(&src.join("flat.png"));
    write_scan_png(&src.join("scan.png"), 40, 200, 140);
    let mut s = Session::new().with_fs();
    let preset = converting_preset("user.2.convert", json!({"crop": null}));
    let report = import_report(&mut s, &src, &["flat.png", "scan.png"], ImportOptions { preset: Some(preset), ..Default::default() });
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), 2);
    let (flat, scan) = (photo_named(&s, "flat.png"), photo_named(&s, "scan.png"));
    assert!(flat.develop.negative.enabled && flat.develop.negative.measured.is_none(), "converted, not measured");
    assert!(scan.develop.negative.measured.is_some());
    assert_eq!(report.not_measured.len(), 1, "{:?}", report.not_measured);
    assert_eq!(report.not_measured[0].id, flat.id.0);
    assert!(!report.not_measured[0].reason.is_empty());
    let _ = std::fs::remove_dir_all(src);
}

/// A converted import with Auto white balance gets the Auto of the measured positive.
#[test]
fn a_converted_import_works_its_auto_white_balance_out_on_the_measured_positive() {
    use crate::import::ImportOptions;
    use lightcraft_develop::WbMode;
    let src = temp_dir("negative-import-auto");
    write_scan_png(&src.join("one.png"), 40, 512, 341);
    let mut s = Session::new().with_fs();
    let preset =
        converting_preset("user.2.auto-convert", json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}, "crop": null}));
    import_report(&mut s, &src, &["one.png"], ImportOptions { preset: Some(preset), ..Default::default() });
    let p = photo_named(&s, "one.png");
    assert!(p.develop.negative.measured.is_some(), "measured first");
    assert_eq!(p.develop.wb.mode, WbMode::Auto);
    // the Auto of the positive that measurement gives, and not the one of the film preset's typical base
    let src_image = s.source_now(p.id, crate::media::SourceLevel::Thumb).unwrap();
    let info = s.source_info(p.id);
    let auto = |d: &lightcraft_develop::DevelopSettings| {
        let mut d = d.clone();
        crate::work_out_auto_wb(&src_image, &info, &mut d);
        (d.wb.temp, d.wb.tint)
    };
    assert_eq!((p.develop.wb.temp, p.develop.wb.tint), auto(&p.develop));
    let mut unmeasured = (*p.develop).clone();
    unmeasured.negative.measured = None;
    assert_ne!(auto(&unmeasured), auto(&p.develop), "the measurement changes the positive");
    let _ = std::fs::remove_dir_all(src);
}

/// Auto Import converts with its default preset: the frame that arrives in the watched folder is measured.
#[test]
fn auto_import_measures_the_frames_a_default_preset_converts() {
    let dir = temp_dir("negative-import-auto-folder");
    let mut s = Session::new().with_fs();
    s.presets.push(converting_preset("user.2.convert", json!({})));
    s.import_defaults.other_preset = Some("user.2.convert".into());
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy()})).unwrap();
    write_scan_png(&dir.join("arrived.png"), 40, 200, 140);
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let r = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let p = photo_named(&s, "arrived.png");
    assert!(p.develop.negative.enabled && p.develop.negative.measured.is_some(), "{:?}", p.develop.negative);
    let _ = std::fs::remove_dir_all(dir);
}

/// A photo whose settings are not those the worker read its scan for (a default changed while the import ran) is not
/// given the measurement: it imports converted and the report says so.
#[test]
fn a_measurement_made_for_other_settings_is_not_stored() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("negative-import-changed");
    write_scan_png(&src.join("one.png"), 40, 200, 140);
    let mut s = Session::new().with_fs();
    s.presets.extend([
        converting_preset("user.2.first", json!({})),
        converting_preset("user.2.second", json!({"negative": {"enabled": true, "measure_border": 0.3}})),
    ]);
    s.import_defaults.other_preset = Some("user.2.first".into());
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let prepared = job.prepare(&[src.join("one.png").to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    // the default preset changes between the worker's read and the commit
    s.import_defaults.other_preset = Some("user.2.second".into());
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let p = photo_named(&s, "one.png");
    assert!(p.develop.negative.enabled && p.develop.negative.measured.is_none());
    assert_eq!(report.not_measured.len(), 1, "{:?}", report.not_measured);
    assert_eq!(report.imported, [p.id.0]);
    let _ = std::fs::remove_dir_all(src);
}

/// A file whose settings convert a negative holds no thumbnail between the prepare and the commit: its Auto white
/// balance is worked out on the worker, on the positive its measurement gives.
#[test]
fn a_converting_import_keeps_no_pixels_for_its_auto_white_balance() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("negative-import-auto-pixels");
    let names = ["a.png", "b.png", "c.png"];
    for (i, n) in names.iter().enumerate() {
        write_scan_png(&src.join(n), 40 + 7 * i as u8, 200, 140 + 10 * i);
    }
    let mut s = Session::new().with_fs();
    let preset =
        converting_preset("user.2.auto-convert", json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}, "crop": null}));
    let mut job = ImportJob::new(&mut s, ImportOptions { preset: Some(preset), ..Default::default() }).unwrap();
    let paths: Vec<String> = names.iter().map(|n| src.join(n).to_string_lossy().into_owned()).collect();
    let prepared = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
    assert_eq!(prepared.auto_reads_with_pixels(), [false; 3], "no file holds a thumbnail while the others are prepared");
    assert_eq!(prepared.auto_reads_converting(), [true; 3]);
    commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    for n in names {
        let p = photo_named(&s, n);
        assert!(p.develop.negative.measured.is_some(), "{n} is measured");
        let thumb = s.source_now(p.id, crate::media::SourceLevel::Thumb).unwrap();
        let mut d = (*p.develop).clone();
        crate::work_out_auto_wb(&thumb, &s.source_info(p.id), &mut d);
        assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (d.wb.temp, d.wb.tint), "{n}: the Auto of its measured positive");
    }
    let _ = std::fs::remove_dir_all(src);
}

/// A camera profile deleted between the worker's read and the commit: the scan was measured with it, so the photo is
/// unmeasured and reported.
#[test]
fn a_measurement_made_with_a_deleted_camera_profile_is_not_stored() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("negative-import-profile-deleted");
    write_scan_png(&src.join("one.png"), 40, 200, 140);
    let mut s = Session::new().with_fs();
    let id = "dcp:test-profile";
    let profile = lightcraft_raw::dcp::DcpProfile {
        name: "Test".into(),
        camera_model: "Test Camera".into(),
        color: Default::default(),
        default_black_render: 0,
    };
    s.media.camera_profiles.insert(id.into(), crate::media::LoadedCameraProfile { profile: std::sync::Arc::new(profile), fingerprint: 1 });
    let preset = converting_preset("user.2.convert-profile", json!({"profile": {"id": id}}));
    let mut job = ImportJob::new(&mut s, ImportOptions { preset: Some(preset), ..Default::default() }).unwrap();
    let prepared = job.prepare(&[src.join("one.png").to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    s.media.camera_profiles.remove(id);
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let p = photo_named(&s, "one.png");
    assert!(p.develop.negative.enabled && p.develop.negative.measured.is_none());
    assert_eq!(report.not_measured.len(), 1, "{:?}", report.not_measured);
    assert_eq!(report.imported, [p.id.0]);
    let _ = std::fs::remove_dir_all(src);
}

/// A Copy import cancelled during the Auto reads leaves no copy, and no backup copy it made, for the files whose read was
/// skipped: they are not imported, and not reported as failures. A backup that was already there before the import stays.
#[test]
fn a_cancel_during_the_auto_reads_of_a_copy_removes_its_copies_and_backups() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let base = temp_dir("auto-wb-cancel-copy");
    let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
    write_png(&card.join("one.png"), 40);
    write_png(&card.join("two.png"), 200);
    write_png(&backup.join("two.png"), 200);
    let mut s = Session::new().with_fs();
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dest.to_string_lossy().to_string()),
        backup: Some(backup.to_string_lossy().to_string()),
        organize: Organize::Flat,
        preset: Some(auto_foreign_preset()),
        ..Default::default()
    };
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let paths: Vec<String> = ["one.png", "two.png"].iter().map(|n| card.join(n).to_string_lossy().into_owned()).collect();
    let mut prepared = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
    prepared.forget_auto_reads();
    assert!(dest.join("one.png").is_file() && backup.join("one.png").is_file(), "the copies were made by the prepare");
    assert!(prepared.read_autos(&job, &std::sync::atomic::AtomicBool::new(true)), "the reads were not made");
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    assert!(report.failed.is_empty() && report.imported.is_empty(), "{:?}", report.failed);
    let left: Vec<_> = std::fs::read_dir(&dest).unwrap().flatten().collect();
    assert!(left.is_empty(), "no copy stays in the destination: {left:?}");
    assert!(!backup.join("one.png").exists(), "the backup this import made is removed");
    assert!(backup.join("two.png").is_file(), "a backup that was there before the import stays");
    let _ = std::fs::remove_dir_all(base);
}

/// A Copy import cancelled during the scan reads leaves no copy, and no backup copy it made, for the files whose scan was
/// not measured: they are not imported, and not reported as failures. A backup that was already there before the import stays.
#[test]
fn a_cancel_during_the_scan_reads_of_a_copy_removes_its_copies_and_backups() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let base = temp_dir("negative-import-cancel-copy");
    let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
    std::fs::create_dir_all(&card).unwrap();
    write_scan_png(&card.join("one.png"), 40, 200, 140);
    write_scan_png(&card.join("two.png"), 47, 200, 150);
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::copy(card.join("two.png"), backup.join("two.png")).unwrap();
    let mut s = Session::new().with_fs();
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dest.to_string_lossy().to_string()),
        backup: Some(backup.to_string_lossy().to_string()),
        organize: Organize::Flat,
        preset: Some(converting_preset("user.2.convert", json!({}))),
        ..Default::default()
    };
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let paths: Vec<String> = ["one.png", "two.png"].iter().map(|n| card.join(n).to_string_lossy().into_owned()).collect();
    let mut prepared = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
    assert!(dest.join("one.png").is_file() && backup.join("one.png").is_file(), "the copies were made by the prepare");
    assert!(prepared.read_scans(&job, &std::sync::atomic::AtomicBool::new(true)), "the scans were not read");
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    assert!(report.failed.is_empty() && report.imported.is_empty(), "{:?}", report.failed);
    let left: Vec<_> = std::fs::read_dir(&dest).unwrap().flatten().collect();
    assert!(left.is_empty(), "no copy stays in the destination: {left:?}");
    assert!(!backup.join("one.png").exists(), "the backup this import made is removed");
    assert!(backup.join("two.png").is_file(), "a backup that was there before the import stays");
    let _ = std::fs::remove_dir_all(base);
}

/// The import look of a default preset that brings Auto without converting gets the Auto of its own (unconverted)
/// positive when the import's own preset converts a negative: Reset Edits restores the photo's Auto, not the preset's numbers.
#[test]
fn the_import_look_of_a_converted_import_gets_the_auto_of_its_own_unconverted_positive() {
    use crate::import::ImportOptions;
    use lightcraft_develop::WbMode;
    let src = temp_dir("negative-import-look-auto");
    write_scan_png(&src.join("one.png"), 40, 512, 341);
    let mut s = Session::new().with_fs();
    let convert =
        converting_preset("user.2.auto-convert", json!({"wb": {"mode": "auto", "temp": 2500.0, "tint": -10.0, "scale": "kelvin"}, "crop": null}));
    s.presets.push(auto_foreign_preset());
    s.import_defaults.other_preset = Some("user.0.auto-foreign".into());
    import_report(&mut s, &src, &["one.png"], ImportOptions { preset: Some(convert), ..Default::default() });
    let p = photo_named(&s, "one.png");
    assert!(p.develop.negative.enabled && p.develop.negative.measured.is_some());
    let look = p.import_look.as_ref().expect("the default preset's look");
    assert!(!look.negative.enabled && look.wb.mode == WbMode::Auto);
    let (src_image, info) = (s.source_now(p.id, crate::media::SourceLevel::Thumb).unwrap(), s.source_info(p.id));
    let mut own = (**look).clone();
    crate::work_out_auto_wb(&src_image, &info, &mut own);
    assert_eq!((look.wb.temp, look.wb.tint), (own.wb.temp, own.wb.tint), "the Auto of the unconverted positive");
    assert_ne!((look.wb.temp, look.wb.tint), (3000.0, 40.0), "not the preset's numbers");
    assert_ne!((look.wb.temp, look.wb.tint), (p.develop.wb.temp, p.develop.wb.tint), "not the converted positive's Auto");
    let _ = std::fs::remove_dir_all(src);
}

/// An infrared negative and its stock Before look each get the Auto of their own decode and conversion.
#[test]
fn an_infrared_negative_import_measures_auto_for_its_stock_before_look() {
    use crate::import::ImportOptions;
    use lightcraft_develop::DevelopSettings;
    use std::sync::Arc;

    let dir = super::TestDir::new("negative-import-infrared-before");
    std::fs::write(dir.join("one.arw"), b"mock raw").unwrap();
    let sidecar = DevelopSettings { infrared: true, ..Default::default() };
    let settings = serde_json::to_string(&sidecar).unwrap();
    let packet = lightcraft_meta::write_xmp_lc(&Default::default(), &[("settings", &settings)]);
    std::fs::write(dir.join("one.xmp"), packet).unwrap();

    let stock = lightcraft_raster::Rgb32f::from_fn(96, 64, |x, y| {
        [0.1 + 0.3 * x as f32 / 96.0, 0.08 + 0.25 * y as f32 / 64.0, 0.05 + 0.2 * (x + y) as f32 / 160.0]
    });
    let infrared = lightcraft_raster::Rgb32f::from_fn(96, 64, |x, y| {
        let [r, g, b] = stock.get(x, y);
        [b, g, r]
    });
    let info = lightcraft_pipeline::SourceInfo { raw: true, relative_wb: true, ..Default::default() };
    for before_converts in [false, true] {
        let mut s = Session::new().with_fs();
        s.media.file_probe = Some(Arc::new(|_| {
            Ok(crate::media::ProbeInfo {
                kind: lightcraft_catalog::MediaKind::Raw,
                format: "ARW".into(),
                width: 96,
                height: 64,
                ..Default::default()
            })
        }));
        let (stock_read, infrared_read, info_read) = (stock.clone(), infrared.clone(), info.clone());
        s.media.file_loader =
            Some(Arc::new(move |_, _, with| Ok((if with.infrared { infrared_read.clone() } else { stock_read.clone() }, info_read.clone()))));
        let mut default = auto_foreign_preset();
        if before_converts {
            default.settings["negative"] = json!({"enabled": true});
        }
        s.import_defaults.raw_preset = Some(default.id.clone());
        s.presets.push(default);
        let convert = converting_preset("user.2.auto-convert", json!({"wb": {"mode": "auto", "temp": 2500.0, "tint": -10.0, "scale": "kelvin"}}));
        let p = import_with_opts(&mut s, &dir, "one.arw", ImportOptions { preset: Some(convert), ..Default::default() });
        let look = p.import_look.as_ref().expect("the default preset's look");
        assert!(p.develop.infrared && p.develop.negative.measured.is_some());
        assert!(!look.infrared);
        assert_eq!(look.negative.enabled, before_converts);
        assert_eq!(look.negative.measured.is_some(), before_converts, "the look is measured on its own scan");
        for (d, pixels) in [(&p.develop, &infrared), (look, &stock)] {
            let mut expected = (**d).clone();
            crate::work_out_auto_wb(pixels, &info, &mut expected);
            assert_eq!(d.wb, expected.wb, "infrared: {}, converts: {}", d.infrared, d.negative.enabled);
        }
    }
}

/// A sidecar that selects Auto white balance without numbers (`crs:WhiteBalance="Auto"`) is given the photo's own Auto
/// at import, also when no preset and no default asks for Auto.
#[test]
fn a_sidecar_that_selects_auto_without_numbers_gets_the_photos_own_auto() {
    use crate::import::ImportOptions;
    let src = temp_dir("auto-wb-sidecar-bare-auto");
    write_png(&src.join("one.png"), 40);
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:WhiteBalance="Auto" crs:Contrast2012="+5"/>
      </rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("one.xmp"), xmp).unwrap();
    let mut s = Session::new().with_fs();
    let p = import_with_opts(&mut s, &src, "one.png", ImportOptions::default());
    assert_eq!(p.develop.wb.mode, lightcraft_develop::WbMode::Auto);
    assert_eq!(p.develop.light.contrast, 5.0, "the sidecar was read");
    let own = own_auto_of(&mut s, p.id);
    assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (own.temp, own.tint), "stored {:?}, own {:?}", p.develop.wb, own);
    let _ = std::fs::remove_dir_all(src);
}

/// The import look of a default Auto preset and the settings an import's own Auto preset gives may develop with different
/// camera profiles: neither is left on its preset's numbers, each is given the Auto of its own read (a PNG
/// looks the same under both fake profiles; that the look is read on its own profile is `tests::dcp`'s to show). Also when the
/// import's preset converts a negative, whose file another part of the worker reads.
#[test]
fn the_look_and_the_settings_on_different_camera_profiles_neither_keep_their_presets_numbers() {
    use crate::import::ImportOptions;
    for converts in [false, true] {
        let src = temp_dir("auto-wb-two-profiles");
        write_scan_png(&src.join("one.png"), 40, 200, 140);
        let with_profile = |id: &str, profile: &str, temp: f64| lightcraft_develop::Preset {
            id: id.into(),
            name: id.into(),
            settings: json!({"wb": {"mode": "auto", "temp": temp, "tint": 40.0, "scale": "kelvin"}, "profile": {"id": profile}}),
            ..auto_foreign_preset()
        };
        let (default, mut own) = (with_profile("user.1.default", "dcp:a", 3000.0), with_profile("user.2.own", "dcp:b", 2500.0));
        if converts {
            own.settings["negative"] = json!({"enabled": true});
        }
        let mut s = Session::new().with_fs();
        for (id, fingerprint) in [("dcp:a", 1), ("dcp:b", 2)] {
            let profile = std::sync::Arc::new(lightcraft_raw::dcp::DcpProfile {
                name: String::new(),
                camera_model: String::new(),
                color: Default::default(),
                default_black_render: 0,
            });
            s.media.camera_profiles.insert(id.into(), crate::media::LoadedCameraProfile { profile, fingerprint });
        }
        s.presets.extend([default.clone(), own.clone()]);
        s.import_defaults.other_preset = Some(default.id.clone());
        let p = import_with_opts(&mut s, &src, "one.png", ImportOptions { preset: Some(own), ..Default::default() });
        assert_eq!((p.develop.profile.id.as_str(), p.import_look.as_ref().map(|l| l.profile.id.as_str())), ("dcp:b", Some("dcp:a")));
        assert_eq!((p.develop.negative.enabled, p.import_look.as_ref().unwrap().negative.enabled), (converts, false));
        let look = p.import_look.as_ref().unwrap().wb;
        // (a PNG does not change with a camera profile and the two fake profiles have the same colour, so the two Autos are
        // equal: this checks that each is the Auto of its own read and neither is left on a preset's numbers; that the look
        // is read on its own profile is `tests::dcp`'s)
        let (own_look, own_settings) = (
            crate::tests::dcp::own_auto_with(&mut s, p.id, p.import_look.as_ref().unwrap()),
            crate::tests::dcp::own_auto_with(&mut s, p.id, &p.develop),
        );
        assert_eq!((look.temp, look.tint), (own_look.temp, own_look.tint), "the Auto on the look's profile");
        assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (own_settings.temp, own_settings.tint), "the Auto on the settings' profile");
        assert_ne!((look.temp, look.tint), (3000.0, 40.0), "the look keeps the default preset's numbers");
        assert_ne!((p.develop.wb.temp, p.develop.wb.tint), (2500.0, 40.0), "the settings keep the import preset's numbers");
        let _ = std::fs::remove_dir_all(src);
    }
}

/// An import preset on Auto that names a LUT profile made for another camera: the photo keeps the default preset's camera
/// profile, and its Auto is the one read with that, not the numbers of the photo the preset was saved from.
#[test]
fn a_profile_that_does_not_fit_the_camera_does_not_leave_the_presets_numbers() {
    use crate::cmd::lut_profiles::{LookInfo, LutProfile};
    use crate::import::ImportOptions;
    let src = temp_dir("auto-wb-unfit-lut");
    // (a file that names no camera takes any profile)
    let metadata = lightcraft_meta::Metadata { make: Some("Testmaker".into()), model: Some("T1".into()), ..Default::default() };
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("one.dng"), crate::tests_xmp::synthetic_dng_with(None, metadata)).unwrap();
    let default = lightcraft_develop::Preset {
        id: "user.1.profile-only".into(),
        name: "Profile only".into(),
        settings: json!({"profile": {"id": "dcp:a"}}),
        ..auto_foreign_preset()
    };
    let mut own = auto_foreign_preset();
    own.settings["profile"] = json!({"id": "lut:x"});
    let mut s = Session::new().with_fs();
    let profile = std::sync::Arc::new(lightcraft_raw::dcp::DcpProfile {
        name: String::new(),
        camera_model: String::new(),
        color: lightcraft_raw::ColorData { baseline_exposure: 1.0, ..Default::default() },
        default_black_render: 0,
    });
    s.media.camera_profiles.insert("dcp:a".into(), crate::media::LoadedCameraProfile { profile, fingerprint: 1 });
    let look = Some(LookInfo { camera_model: "Another Camera".into(), ..Default::default() });
    s.lut_profiles.push(LutProfile {
        id: "lut:x".into(),
        name: "X".into(),
        group: "Films".into(),
        file: String::new(),
        look,
        imported_as: Default::default(),
    });
    s.presets.extend([default.clone(), own.clone()]);
    s.import_defaults.raw_preset = Some(default.id.clone());
    let p = import_with_opts(&mut s, &src, "one.dng", ImportOptions { preset: Some(own), ..Default::default() });
    assert_eq!((p.develop.profile.id.as_str(), p.develop.wb.mode), ("dcp:a", lightcraft_develop::WbMode::Auto));
    let auto = crate::tests::dcp::own_auto_with(&mut s, p.id, &p.develop);
    assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (auto.temp, auto.tint));
    let _ = std::fs::remove_dir_all(src);
}

/// A sidecar that selects Auto without numbers, imported with a preset that names an imported camera profile but no white
/// balance (the import's own, or a default one): the Auto is the one read with that profile.
#[test]
fn a_bare_auto_sidecar_is_read_on_the_profile_of_a_preset_without_white_balance() {
    use crate::import::ImportOptions;
    for by_default in [false, true] {
        let src = temp_dir("auto-wb-bare-sidecar-profile");
        write_png(&src.join("one.png"), 40);
        let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:WhiteBalance="Auto"/>
          </rdf:RDF></x:xmpmeta>"#;
        std::fs::write(src.join("one.xmp"), xmp).unwrap();
        let preset = lightcraft_develop::Preset {
            id: "user.1.profile-only".into(),
            name: "Profile only".into(),
            settings: json!({"profile": {"id": "dcp:a"}}),
            ..auto_foreign_preset()
        };
        let mut s = Session::new().with_fs();
        let profile = std::sync::Arc::new(lightcraft_raw::dcp::DcpProfile {
            name: String::new(),
            camera_model: String::new(),
            color: lightcraft_raw::ColorData { baseline_exposure: 1.0, ..Default::default() },
            default_black_render: 0,
        });
        s.media.camera_profiles.insert("dcp:a".into(), crate::media::LoadedCameraProfile { profile, fingerprint: 1 });
        s.presets.push(preset.clone());
        let opts = if by_default {
            s.import_defaults.other_preset = Some(preset.id.clone());
            ImportOptions::default()
        } else {
            ImportOptions { preset: Some(preset), ..Default::default() }
        };
        let p = import_with_opts(&mut s, &src, "one.png", opts);
        assert_eq!((p.develop.profile.id.as_str(), p.develop.wb.mode), ("dcp:a", lightcraft_develop::WbMode::Auto), "default: {by_default}");
        let own = crate::tests::dcp::own_auto_with(&mut s, p.id, &p.develop);
        assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (own.temp, own.tint), "default: {by_default}");
        let _ = std::fs::remove_dir_all(src);
    }
}

/// `develop.wb` returns the temperature and tint it stored: values out of range are clamped before both.
#[test]
fn develop_wb_returns_the_clamped_values_it_stored() {
    let (mut s, dir, [one, _], _) = two_photos_for_auto_wb("auto-wb-clamped");
    s.execute("library.select", &json!({"ids": [one.0], "active": one.0})).unwrap();
    let r = s.execute("develop.wb", &json!({"mode": "custom", "temp": 60000.0, "tint": -400.0})).unwrap();
    let wb = s.develop_of(one).unwrap().wb;
    assert_eq!((r["temp"].as_f64(), r["tint"].as_f64()), (Some(wb.temp), Some(wb.tint)), "{r}");
    assert_eq!((wb.temp, wb.tint), (50000.0, -150.0));
    let _ = std::fs::remove_dir_all(dir);
}

/// An import preset that names a tint only, on top of a default preset on Auto, gives the photo its own Auto with that
/// tint over it, not the temperature of the photo the default preset was saved from.
#[test]
fn an_import_preset_naming_a_tint_goes_over_the_photos_own_auto() {
    use crate::import::ImportOptions;
    let src = temp_dir("auto-wb-tint-over-auto");
    write_png(&src.join("one.png"), 40);
    let tint_only = lightcraft_develop::Preset {
        id: "user.1.tint".into(),
        name: "Tint".into(),
        settings: json!({"wb": {"tint": 10.0}}),
        ..auto_foreign_preset()
    };
    let mut s = Session::new().with_fs();
    s.presets.extend([auto_foreign_preset(), tint_only.clone()]);
    s.import_defaults.other_preset = Some("user.0.auto-foreign".into());
    let p = import_with_opts(&mut s, &src, "one.png", ImportOptions { preset: Some(tint_only), ..Default::default() });
    let (stored, look, id) = (p.develop.wb, p.import_look.as_ref().expect("the default preset's look").wb, p.id);
    let own = own_auto_of(&mut s, id);
    assert_ne!(own.temp, 3000.0, "the photo's own Auto must differ from the default preset's temperature");
    assert_eq!((stored.mode, stored.temp, stored.tint), (lightcraft_develop::WbMode::Auto, own.temp, 10.0));
    assert_eq!((look.temp, look.tint), (own.temp, own.tint), "the look has the photo's own Auto");
    let _ = std::fs::remove_dir_all(src);
}

/// An import preset that names one white balance number (a temperature with Custom, or a tint alone) on top of a default
/// preset on Auto takes the other number from the photo's own Auto: the same raw imports alike whichever photo the
/// default preset was saved from.
#[test]
fn an_import_preset_naming_one_number_does_not_keep_the_other_from_the_default_presets_photo() {
    use crate::import::ImportOptions;
    let src = temp_dir("auto-wb-one-number-over-default");
    std::fs::write(src.join("one.dng"), crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    for named in [json!({"mode": "custom", "temp": 5000.0, "scale": "kelvin"}), json!({"tint": 10.0})] {
        let imported = |temp: f64, tint: f64| {
            let default = lightcraft_develop::Preset {
                settings: json!({"wb": {"mode": "auto", "temp": temp, "tint": tint, "scale": "kelvin"}}),
                ..auto_foreign_preset()
            };
            let preset =
                lightcraft_develop::Preset { id: "user.1.one".into(), name: "One".into(), settings: json!({"wb": named}), ..auto_foreign_preset() };
            let mut s = Session::new().with_fs();
            s.import_defaults.raw_preset = Some(default.id.clone());
            s.presets.push(default);
            let p = import_with_opts(&mut s, &src, "one.dng", ImportOptions { preset: Some(preset), ..Default::default() });
            assert!(p.develops_raw() && p.import_look.is_some(), "a raw with the default preset's look");
            p.develop.wb
        };
        assert_eq!(imported(3000.0, 40.0), imported(9000.0, -60.0), "{named}");
    }
    let _ = std::fs::remove_dir_all(src);
}

/// Whatever stages build a new photo's settings (a default preset on Auto, a sidecar, the import's preset, its recipe), no
/// white balance number of the photo a preset was saved from is left in the settings, the import look or a History step:
/// the same file imports alike whichever photo that was. A number a stage names is kept.
#[test]
fn no_import_leaves_a_white_balance_number_of_the_photo_a_preset_was_saved_from() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    use lightcraft_develop::WhiteBalance;
    let src = temp_dir("auto-wb-every-stage");
    let crs = |attrs: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {attrs}/></rdf:RDF></x:xmpmeta>"#
        )
    };
    let sidecars = [
        None,
        Some(crs(r#"crs:Contrast2012="+5""#)),
        Some(crs(r#"crs:WhiteBalance="Auto""#)),
        Some(crs(r#"crs:WhiteBalance="Custom" crs:Temperature="4800" crs:IncrementalTemperature="12""#)),
        Some(crs(r#"crs:WhiteBalance="Daylight""#)),
    ];
    let files: Vec<(String, bool)> = (0..sidecars.len()).flat_map(|i| [(format!("raw{i}.dng"), true), (format!("scan{i}.png"), false)]).collect();
    for (i, xmp) in sidecars.iter().enumerate() {
        // (a byte past the end of each raw: files with the same content are imported once)
        let dng = [crate::tests_xmp::synthetic_dng_with(None, Default::default()), vec![i as u8]].concat();
        std::fs::write(src.join(format!("raw{i}.dng")), dng).unwrap();
        write_scan_png(&src.join(format!("scan{i}.png")), 40 + i as u8, 120, 80);
        for stem in xmp.iter().flat_map(|_| ["raw", "scan"]) {
            std::fs::write(src.join(format!("{stem}{i}.xmp")), xmp.as_ref().unwrap()).unwrap();
        }
    }
    let foreign = |t: f64, tint: f64, more: serde_json::Value| {
        let mut v = json!({"wb": {"mode": "auto", "temp": t, "tint": tint, "scale": "kelvin"}});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    let convert = |border: f64| json!({"negative": {"enabled": true, "measure_border": border}});
    let one = json!({"wb": {"mode": "custom", "temp": 5000.0, "scale": "kelvin"}});
    let with = |mut a: serde_json::Value, b: serde_json::Value| {
        a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
        a
    };
    // (`None`: the preset on Auto itself, with the foreign numbers)
    let presets = [
        Some(json!({})),
        None,
        Some(one.clone()),
        Some(json!({"wb": {"tint": 10.0}})),
        Some(json!({"wb": {"mode": "custom", "tint": 10.0}})),
        Some(convert(0.3)),
        Some(with(one, convert(0.3))),
        Some(with(json!({"wb": {"tint": 10.0}}), convert(0.3))),
        Some(json!({"negative": {"enabled": false}})),
    ];
    let recipes: [&[(&str, f64)]; 5] =
        [&[], &[("light.exposure", 0.5)], &[("negative.temp", 30.0)], &[("wb.temp", 6000.0)], &[("wb.tint", 7.0), ("negative.temp", 30.0)]];
    let mut s = Session::new().with_fs();
    let mut import = |(t, tint): (f64, f64), converts: bool, preset: &Option<serde_json::Value>, recipe: &[(&str, f64)]| {
        let of = |id: &str, settings| lightcraft_develop::Preset { id: id.into(), name: id.into(), settings, ..auto_foreign_preset() };
        s.presets.retain(|p| p.id != "user.0.default");
        s.presets.push(of("user.0.default", foreign(t, tint, if converts { convert(0.2) } else { json!({}) })));
        s.import_defaults.raw_preset = Some("user.0.default".into());
        s.import_defaults.other_preset = Some("user.0.default".into());
        let own = of("user.1.own", preset.clone().unwrap_or_else(|| foreign(t, tint, json!({}))));
        // (a recipe that names white balance is refused by the job, and the commit must not rely on that)
        let recipe: Vec<(String, f64)> = recipe.iter().map(|(id, v)| (id.to_string(), *v)).collect();
        let allowed = recipe.iter().filter(|(id, _)| !id.starts_with("wb.")).cloned().collect();
        let mut job = ImportJob::new(&mut s, ImportOptions { preset: Some(own), recipe: allowed, ..Default::default() }).unwrap();
        let paths: Vec<String> = files.iter().map(|(n, _)| src.join(n).to_string_lossy().into_owned()).collect();
        let prepared = job.prepare(&paths, &std::sync::atomic::AtomicBool::new(false));
        commit_prepared(&mut s, &ImportOptions { recipe, ..job.opts.clone() }, job.now(), prepared).unwrap();
        let of = |n: &str| -> Vec<(String, WhiteBalance)> {
            let p = photo_named(&s, n);
            let steps = p.history.iter().map(|h| (h.label.clone(), h.settings.wb));
            [("settings".to_string(), p.develop.wb), ("look".to_string(), p.import_look.as_ref().expect("a look").wb)]
                .into_iter()
                .chain(steps)
                .collect()
        };
        let wbs: Vec<_> = files.iter().map(|(n, _)| of(n)).collect();
        s.execute("edit.undo", &json!({})).unwrap();
        wbs
    };
    let mut wrong = Vec::new();
    for converts in [false, true] {
        for preset in &presets {
            for recipe in recipes {
                let a = import((3000.0, 40.0), converts, preset, recipe);
                let b = import((9000.0, -60.0), converts, preset, recipe);
                for (((name, _), a), b) in files.iter().zip(a).zip(b) {
                    let case = format!("{name}, default converts {converts}, preset {preset:?}, recipe {recipe:?}");
                    let kept = recipe.iter().all(|(id, v)| match *id {
                        "wb.temp" => a[0].1.temp == *v,
                        "wb.tint" => a[0].1.tint == *v,
                        _ => true,
                    });
                    if a != b || !kept {
                        wrong.push(format!("{case}:\n  {a:?}\n  {b:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} imports:\n{}", wrong.len(), wrong.join("\n"));
    let _ = std::fs::remove_dir_all(src);
}

/// A Move of a file that is already in its place notes that it is added where it is. A Cancel before the file's Auto white
/// balance or its scan is read drops the note with the file.
#[test]
fn a_cancel_before_a_moved_files_reads_drops_the_note_that_it_is_added() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, commit_prepared};
    for (tag, preset) in [("auto", auto_foreign_preset()), ("scan", converting_preset("user.2.convert", json!({})))] {
        let base = temp_dir(&format!("import-cancel-kept-{tag}"));
        let dest = base.join("out");
        std::fs::create_dir_all(&dest).unwrap();
        write_scan_png(&dest.join("one.png"), 40, 200, 140);
        let mut s = Session::new().with_fs();
        let destination = Some(dest.to_string_lossy().to_string());
        let mut job =
            ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Move, destination, preset: Some(preset), ..Default::default() }).unwrap();
        let mut prepared = job.prepare(&[dest.join("one.png").to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        let cut = if tag == "scan" { prepared.read_scans(&job, &cancelled) } else { prepared.read_autos(&job, &cancelled) };
        assert!(cut, "{tag}: the read was not made");
        let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        assert!(report.imported.is_empty() && report.failed.is_empty(), "{tag}: {:?}", report.failed);
        assert!(report.kept.is_empty(), "{tag}: no file is reported as added where it is: {:?}", report.kept);
        assert!(dest.join("one.png").is_file(), "{tag}: the file itself was never touched");
        let _ = std::fs::remove_dir_all(base);
    }
}

/// A lossless conversion changes the photo's content identity but not its raw data: a raw whose decoding did not change
/// keeps the Smart Preview it was edited from, so it still edits with its original offline.
#[test]
fn convert_to_dng_keeps_the_offline_smart_preview_of_a_non_orf_raw() {
    check_dng_proxy(false);
}

#[test]
fn convert_to_dng_warns_if_the_preview_cannot_be_copied() {
    check_dng_proxy(true);
}

fn check_dng_proxy(block_copy: bool) {
    use lightcraft_catalog::Op;
    let dir = super::TestDir::new(if block_copy { "convert-preview-warning" } else { "convert-keeps-smart-preview" });
    let raw = dir.join("sensor.nef");
    let input = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    std::fs::write(&raw, &input).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let mut original = (**s.catalog.photo(id).unwrap()).clone();
    original.format = "NEF".into();
    original.set_preview_only(None);
    s.catalog.apply(Op::RemovePhoto { id }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(original) }).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    let previews = dir.join("previews");
    std::fs::create_dir_all(&previews).unwrap();
    s.media.smart_dir = Some(previews.clone());
    let pixels = lightcraft_raster::Rgb32f { width: 2, height: 2, data: vec![[0.2; 3]; 4] };
    let proxy = crate::smart::encode(&pixels, Some(&lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() })).unwrap();
    let old = crate::smart::PreviewPath::new(&previews, &before);
    std::fs::create_dir_all(old.write_path().parent().unwrap()).unwrap();
    std::fs::write(old.write_path(), &proxy).unwrap();

    let converted = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
    let output = converted["converted"][0]["path"].as_str().unwrap().to_string();
    let after = s.catalog.photo(id).unwrap().clone();
    assert_ne!(after.content_hash, before.content_hash, "the generated file has its own identity");
    let carried = crate::smart::PreviewPath::new(&previews, &after);
    assert_ne!(carried.write_path(), old.write_path());
    assert_eq!(std::fs::read(carried.write_path()).unwrap(), proxy, "the converted photo has the proxy under its own identity");
    assert_eq!(std::fs::read(old.write_path()).unwrap(), proxy, "the old name stays for Undo");

    if block_copy {
        s.execute("edit.undo", &json!({})).unwrap();
        std::fs::remove_file(carried.write_path()).unwrap();
        std::fs::create_dir(carried.write_path()).unwrap();
        let retry = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(retry["converted"][0]["id"], id.0, "{retry}");
        assert_eq!(retry["warnings"][0][0], id.0, "{retry}");
        assert!(retry["warnings"][0][1].as_str().unwrap().contains("Build Smart Previews"));
        assert_eq!(std::fs::read(old.write_path()).unwrap(), proxy);
        return;
    }
    std::fs::remove_file(&output).unwrap();
    s.media.forget(id);
    let source = s.media.source_ref(&after, crate::media::SourceLevel::Preview).load_source().unwrap();
    assert!(source.from_proxy, "with the DNG offline the photo edits from its Smart Preview");
    assert_eq!(s.execute("photo.smartPreview", &json!({"id": id.0})).unwrap()["smartPreview"], true);
}

#[test]
fn convert_to_dng_replaces_source_facts_without_reusing_old_sensor_proxies() {
    use lightcraft_catalog::{MediaKind, Op, Source};
    for preview_only in [None, Some("old unsupported compression".to_string())] {
        let dir = super::TestDir::new(&format!("convert-output-facts-{}", preview_only.is_some()));
        let raw = dir.join("sensor.orf");
        let input = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        std::fs::write(&raw, &input).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let mut original = (**s.catalog.photo(id).unwrap()).clone();
        original.format = "ORF".into();
        original.set_preview_only(preview_only);
        original.meta.title = "kept title".into();
        s.catalog.apply(Op::RemovePhoto { id }).unwrap();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(original) }).unwrap();
        s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": 0.4})).unwrap();
        let before = s.catalog.photo(id).unwrap().clone();
        let previews = dir.join("previews");
        std::fs::create_dir_all(&previews).unwrap();
        s.media.smart_dir = Some(previews.clone());
        let name = format!("{:032x}.lcsp", lightcraft_preview::Hasher128::new().str(&crate::media::content_key(&before)).finish().0);
        let legacy = previews.join(name);
        let pixels = lightcraft_raster::Rgb32f { width: 2, height: 2, data: vec![[0.2; 3]; 4] };
        let proxy = crate::smart::encode(&pixels, Some(&lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() })).unwrap();
        std::fs::write(&legacy, &proxy).unwrap();
        let current = crate::smart::PreviewPath::new(&previews, &before);
        let matching =
            crate::smart::encode(&pixels, Some(&lightcraft_pipeline::SourceInfo { raw: before.develops_raw(), ..Default::default() })).unwrap();
        std::fs::create_dir_all(current.write_path().parent().unwrap()).unwrap();
        std::fs::write(current.write_path(), matching).unwrap();
        let offline = dir.join("offline-source");
        std::fs::rename(&raw, &offline).unwrap();
        s.media.forget(id);
        let source = s.media.source_ref(&before, crate::media::SourceLevel::Preview).load_source().unwrap();
        assert!(source.from_proxy, "the original proxy works before conversion, with the original offline");
        assert_eq!(source.info.unwrap().raw, before.develops_raw());
        std::fs::rename(&offline, &raw).unwrap();
        s.media.forget(id);
        let converted = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
        let output = converted["converted"][0]["path"].as_str().unwrap();
        let bytes = std::fs::read(output).unwrap();
        let after = s.catalog.photo(id).unwrap().clone();
        assert_eq!((after.kind, after.format.as_str(), &after.preview_only), (MediaKind::Raw, "DNG", &None));
        assert_eq!(after.content_hash, Some(lightcraft_preview::hash_bytes(&bytes).to_string()));
        assert_ne!(after.content_hash, before.content_hash, "the generated file has its own identity");
        assert_eq!(after.file_size, bytes.len() as u64);
        assert_eq!((&after.meta, &after.develop), (&before.meta, &before.develop));
        std::fs::remove_file(output).unwrap();
        s.media.forget(id);
        // a proxy this decoder wrote carries over to the DNG; one of unknown provenance or another interpretation does not
        let carried = before.preview_only.is_none();
        assert_eq!(
            s.media.source_ref(&after, crate::media::SourceLevel::Preview).load_source().is_ok(),
            carried,
            "only a proxy of the same interpretation supplies a missing DNG"
        );
        assert_eq!(s.execute("photo.smartPreview", &json!({"id": id.0})).unwrap()["smartPreview"], carried);
        assert_eq!(std::fs::read(&legacy).unwrap(), proxy, "old proxies remain available for recovery");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap(), &before);
        std::fs::rename(&raw, &offline).unwrap();
        s.media.forget(id);
        let source = s.media.source_ref(&before, crate::media::SourceLevel::Preview).load_source().unwrap();
        assert!(source.from_proxy, "Undo restores usable pixels while the original is offline");
        assert_eq!(source.info.unwrap().raw, before.develops_raw());
        std::fs::rename(&offline, &raw).unwrap();
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap(), &after);
        assert_eq!(after.source, Source::File { path: output.into() });
        assert_eq!(std::fs::read(&raw).unwrap(), input);
    }
}

/// Issue #7337: the review reads each file's lock and the label an import of it would give, and its filter leaves out the
/// rest. The files are locked, unlocked and labelled between two reviews, which a kept probe must not hide.
#[test]
fn an_import_review_filters_by_type_label_and_lock() {
    let src = temp_dir("review-filter");
    let label = |name: &str| {
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description \
             xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Label=\"{name}\"/></rdf:RDF></x:xmpmeta>"
        )
    };
    let lock = |name: &str, on: bool| {
        let mut p = std::fs::metadata(src.join(name)).unwrap().permissions();
        p.set_readonly(on);
        std::fs::set_permissions(src.join(name), p).unwrap();
    };
    write_png(&src.join("plain.png"), 1);
    write_png(&src.join("locked.png"), 2);
    write_png_with_metadata(&src.join("embedded.png"), 3, None, Some(&label("Red")));
    write_png_with_metadata(&src.join("both.png"), 4, None, Some(&label("Red")));
    std::fs::write(src.join("both.xmp"), label("To Do")).unwrap();
    lock("locked.png", true);
    let mut s = Session::new().with_fs();
    s.execute("label.setNames", &json!({"names": {"blue": "To Do"}})).unwrap();
    let review = |s: &mut Session, paths: Value, filter: Value| -> Vec<String> {
        let r = s.execute("library.importPreview", &json!({"paths": paths, "filter": filter})).unwrap();
        let names: Vec<String> = r["candidates"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(r["scanned"], 4, "{r}");
        assert_eq!(r["filteredOut"], json!(4 - names.len()), "{r}");
        names
    };
    // the folder, and its files picked one by one
    let picked = ["plain.png", "locked.png", "embedded.png", "both.png"].map(|n| src.join(n).to_string_lossy().into_owned());
    for paths in [json!([src.to_string_lossy()]), json!(picked)] {
        assert_eq!(review(&mut s, paths.clone(), json!({"locked": true})), ["locked.png"]);
        assert_eq!(review(&mut s, paths.clone(), json!({"labels": ["red"]})), ["embedded.png"]);
        assert_eq!(review(&mut s, paths.clone(), json!({"labels": ["blue"]})), ["both.png"], "the sidecar's label wins, by its own name");
        assert_eq!(review(&mut s, paths.clone(), json!({"labels": ["red", "blue"], "locked": true})), [""; 0]);
        assert_eq!(review(&mut s, paths, json!({"types": ["NEF"]})), [""; 0]);
    }
    lock("locked.png", false);
    lock("plain.png", true);
    std::fs::write(src.join("plain.xmp"), label("Red")).unwrap();
    let folder = json!([src.to_string_lossy()]);
    assert_eq!(review(&mut s, folder.clone(), json!({"locked": true})), ["plain.png"]);
    assert_eq!(review(&mut s, folder.clone(), json!({"labels": ["red"]})), ["embedded.png", "plain.png"]);
    assert!(s.execute("library.importPreview", &json!({"paths": folder, "filter": {"lock": true}})).is_err());
    // the label in the file itself changed after the review read it, and the file kept its size
    let embedded = src.join("embedded.png");
    let was = std::fs::metadata(&embedded).unwrap();
    let date = |at| std::fs::File::options().write(true).open(&embedded).unwrap().set_modified(at).unwrap();
    write_png_with_metadata(&embedded, 3, None, Some(&label("Tan")));
    s.execute("label.setNames", &json!({"names": {"blue": "To Do", "yellow": "Tan"}})).unwrap();
    date(was.modified().unwrap() + std::time::Duration::from_secs(60));
    assert_eq!(std::fs::metadata(&embedded).unwrap().len(), was.len());
    assert_eq!(review(&mut s, folder.clone(), json!({"labels": ["yellow"]})), ["embedded.png"]);
    assert_eq!(review(&mut s, folder.clone(), json!({"labels": ["red"]})), ["plain.png"]);
    // and in a file dated before 1970, whose date can't tell
    let old = std::time::UNIX_EPOCH - std::time::Duration::from_secs(86_400);
    date(old);
    assert_eq!(review(&mut s, folder.clone(), json!({"labels": ["yellow"]})), ["embedded.png"]);
    write_png_with_metadata(&embedded, 3, None, Some(&label("Red")));
    date(old);
    assert_eq!(review(&mut s, folder.clone(), json!({"labels": ["red"]})), ["embedded.png", "plain.png"]);
    // the label shown is the one the import gives
    let all = s.execute("library.importPreview", &json!({"paths": folder})).unwrap();
    assert!(all.get("filteredOut").is_none(), "{all}");
    s.execute("library.import", &json!({"paths": folder})).unwrap();
    for c in all["candidates"].as_array().unwrap() {
        let p = s.catalog.photos().find(|p| p.file_name == c["name"].as_str().unwrap()).unwrap();
        assert_eq!(c.get("label").cloned().unwrap_or(Value::Null), json!(p.label), "{c}");
    }
    // a deleted photo is restored with the label it has in the library, not the file's
    let id = s.catalog.photos().find(|p| p.file_name == "embedded.png").unwrap().id;
    s.execute("photo.label", &json!({"ids": [id.0], "label": "green"})).unwrap();
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(review(&mut s, folder.clone(), json!({"labels": ["green"]})), ["embedded.png"]);
    assert_eq!(review(&mut s, folder.clone(), json!({"labels": ["red"]})), ["plain.png"]);
    // and, like the photos the library shows, doesn't count as locked
    lock("embedded.png", true);
    assert_eq!(review(&mut s, folder.clone(), json!({"locked": true})), [""; 0]);
    // unless it is imported as new: then it goes by its own marks
    let listed = |s: &mut Session, paths: &Value, filter: Value, on_deleted: &str| -> Vec<String> {
        let r = s.execute("library.importPreview", &json!({"paths": paths, "filter": filter, "onDeleted": on_deleted})).unwrap();
        r["candidates"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(listed(&mut s, &folder, json!({"locked": true}), "fresh"), ["embedded.png"]);
    assert_eq!(listed(&mut s, &folder, json!({"labels": ["green"]}), "fresh"), [""; 0]);
    assert_eq!(listed(&mut s, &folder, json!({"labels": ["red"]}), "fresh"), ["embedded.png", "plain.png"]);
    assert!(s.execute("library.importPreview", &json!({"paths": folder, "onDeleted": "new"})).is_err());
    lock("embedded.png", false);
    lock("plain.png", false);
    let _ = std::fs::remove_dir_all(src);
}

/// Issue #7337: a file the library has under another path (a copied photo) is filtered by that photo's marks, by its own
/// when the deleted photo is imported as new; a browsed file, by its record's label.
#[test]
fn an_import_review_filters_a_library_file_by_its_photos_marks() {
    let card = temp_dir("review-filter-card");
    let lib = temp_dir("review-filter-lib");
    let label = |name: &str| {
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description \
             xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Label=\"{name}\"/></rdf:RDF></x:xmpmeta>"
        )
    };
    let listed = |s: &mut Session, paths: &Value, filter: Value, on_deleted: &str| -> Vec<String> {
        let r = s.execute("library.importPreview", &json!({"paths": paths, "filter": filter, "onDeleted": on_deleted})).unwrap();
        r["candidates"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_owned()).collect()
    };
    // a photo copied into the library is found by its content: the card's file goes by that photo's marks
    let file = card.join("card.png");
    write_png_with_metadata(&file, 5, None, Some(&label("Red")));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [file], "mode": "copy"})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.label", &json!({"ids": [id], "label": "green"})).unwrap();
    let unlocked = std::fs::metadata(&file).unwrap().permissions();
    let mut locked = unlocked.clone();
    locked.set_readonly(true);
    std::fs::set_permissions(&file, locked).unwrap();
    let paths = json!([file]);
    for deleted in [false, true] {
        if deleted {
            s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
        }
        assert_eq!(listed(&mut s, &paths, json!({"labels": ["green"], "locked": false}), "restore"), ["card.png"], "deleted: {deleted}");
        assert_eq!(listed(&mut s, &paths, json!({"labels": ["red"]}), "restore"), [""; 0], "deleted: {deleted}");
        assert_eq!(listed(&mut s, &paths, json!({"locked": true}), "restore"), [""; 0], "deleted: {deleted}");
    }
    assert_eq!(listed(&mut s, &paths, json!({"labels": ["red"], "locked": true}), "fresh"), ["card.png"]);
    assert_eq!(listed(&mut s, &paths, json!({"labels": ["green"]}), "fresh"), [""; 0]);
    std::fs::set_permissions(&file, unlocked).unwrap();

    // a browsed file changed since keeps its record's label when imported, and is filtered by it
    let browsed = card.join("browsed.png");
    write_png(&browsed, 6);
    let r = s.execute("library.import", &json!({"paths": [browsed], "local": true})).unwrap();
    s.execute("photo.label", &json!({"ids": [r["imported"][0]], "label": "purple"})).unwrap();
    write_png_with_metadata(&browsed, 7, None, Some(&label("Red")));
    assert_eq!(listed(&mut s, &json!([browsed]), json!({"labels": ["purple"]}), "restore"), ["browsed.png"]);
    for dir in [card, lib] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A one-photo Lightroom catalog naming `dir/Photos/<file>`, that Lightroom never developed: the import gives it the import defaults.
fn one_photo_catalog(dir: &Path, file: &str) -> std::path::PathBuf {
    catalog_of_one_file(dir, file, false)
}

/// [`one_photo_catalog`], with an untouched virtual copy of the photo too (`copy`).
fn catalog_of_one_file(dir: &Path, file: &str, copy: bool) -> std::path::PathBuf {
    catalog_with_packet(dir, file, copy, None)
}

fn catalog_with_packet(dir: &Path, file: &str, copy: bool, packet: Option<(usize, String)>) -> std::path::PathBuf {
    use crate::lightroom_catalog::tests::{native_catalog_rows, photo_tables};
    use crate::lightroom_sqlite::Value as V;
    let root = format!("{}/", dir.to_string_lossy());
    let mut tables: Vec<(&str, &str, Vec<Vec<V>>)> = photo_tables((root.as_str(), "")).into_iter().map(|(n, c, r)| (n, c, vec![r])).collect();
    tables[2].2[0][2] = V::Text(file.into());
    let untouched = |image| vec![V::Null, V::Integer(image), V::Text("s = { Exposure2012 = 0 }".into()), V::Integer(-1)];
    let mut settings = vec![untouched(1)];
    if copy {
        let images = &mut tables[3];
        images.1 = "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick, masterImage, copyName";
        images.2[0].extend([V::Null, V::Null]);
        let mut row = images.2[0].clone();
        row[1] = V::Text("fixture-copy".into());
        row[8] = V::Integer(1);
        row[9] = V::Text("Copy".into());
        images.2.push(row);
        settings.push(untouched(2));
    }
    if let Some((image, packet)) = packet {
        settings[image - 1][2] = V::Text(String::new());
        settings[image - 1][3] = V::Integer(1);
        // Keep the full generated packet in the fixture's single SQLite leaf page.
        let mut bytes = (packet.len() as u32).to_be_bytes().to_vec();
        bytes.extend(miniz_oxide::deflate::compress_to_vec_zlib(packet.as_bytes(), 9));
        tables.push((
            "Adobe_AdditionalMetadata",
            "id_local INTEGER PRIMARY KEY, image, xmp",
            vec![vec![V::Null, V::Integer(image as i64), V::Blob(bytes)]],
        ));
    }
    tables.push(("Adobe_imageDevelopSettings", "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx", settings));
    let path = dir.join("source.lrcat");
    std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
    path
}

/// A catalog photo whose bytes the library already has, at another path, gets a record of its own: the default preset
/// converts it, and it is measured as a file import measures it.
#[test]
fn a_catalog_import_measures_a_content_duplicate() {
    let dir = temp_dir("negative-catalog-duplicate");
    for folder in ["Other", "Photos"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    write_scan_png(&dir.join("Other/first.png"), 40, 200, 140);
    std::fs::copy(dir.join("Other/first.png"), dir.join("Photos/one.png")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("Other").to_string_lossy()]})).unwrap();
    s.presets.push(converting_preset("user.2.convert", json!({})));
    s.import_defaults.other_preset = Some("user.2.convert".into());

    let report = s.execute("library.importLightroom", &json!({"path": one_photo_catalog(&dir, "one.png").to_string_lossy()})).unwrap();
    assert!(report.get("notMeasured").is_none(), "{report}");
    let p = photo_named(&s, "one.png");
    let imported = p.develop.negative.measured.expect("measured by the import");
    s.execute("library.select", &json!({"ids": [p.id.0]})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    assert_eq!(s.develop_of(p.id).unwrap().negative.measured, Some(imported), "as Measure Again has it");
}

/// The master's sidecar states its measurement, so only the import look of its untouched virtual copy needs the scan:
/// the copy is measured, or listed with the scan's reason. Both as a new file and as a content duplicate.
#[test]
fn a_catalog_copy_is_measured_when_its_master_states_a_measurement() {
    use lightcraft_develop::{DevelopSettings, NegativeMeasurement};
    let stated = NegativeMeasurement { base: [0.9, 0.6, 0.4], black: [0.8, 0.5, 0.3], white: [0.1, 0.05, 0.02], balance: [1.0, 1.1, 0.9] };
    let mut from_sidecar = DevelopSettings::default();
    from_sidecar.negative.enabled = true;
    from_sidecar.negative.measured = Some(stated);
    let xmp =
        lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("settings", serde_json::to_string(&from_sidecar).unwrap().as_str())]);
    for (duplicate, flat) in [(true, false), (false, false), (true, true), (false, true)] {
        let case = format!("duplicate {duplicate}, flat {flat}");
        let dir = temp_dir(&format!("negative-catalog-copy-{duplicate}-{flat}"));
        for folder in ["Other", "Photos"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        let file = dir.join("Photos/one.png");
        if flat {
            write_flat_png(&file);
        } else {
            write_scan_png(&file, 40, 200, 140);
        }
        let mut s = Session::new().with_fs();
        if duplicate {
            std::fs::copy(&file, dir.join("Other/first.png")).unwrap();
            s.execute("library.import", &json!({"paths": [dir.join("Other").to_string_lossy()]})).unwrap();
        }
        std::fs::write(dir.join("Photos/one.xmp"), &xmp).unwrap();
        s.presets.push(converting_preset("user.2.convert", json!({})));
        s.import_defaults.other_preset = Some("user.2.convert".into());

        let catalog = catalog_of_one_file(&dir, "one.png", true);
        let report = s.execute("library.importLightroom", &json!({"path": catalog.to_string_lossy()})).unwrap();
        let find = |copy: bool| {
            let found = s.catalog.photos().find(|p| p.file_name == "one.png" && p.copy_of.is_some() == copy);
            found.unwrap_or_else(|| panic!("{case}: {report}")).clone()
        };
        let (master, copy) = (find(false), find(true));
        assert_eq!(master.develop.negative.measured, Some(stated), "{case}: the sidecar's");
        assert!(copy.develop.negative.enabled, "{case}");
        let imported = copy.develop.negative.measured;
        s.execute("library.select", &json!({"ids": [copy.id.0]})).unwrap();
        let again = s.execute("develop.negative", &json!({"measure": true}));
        if flat {
            assert!(imported.is_none(), "{case}");
            let listed = report["notMeasured"].as_array().unwrap_or_else(|| panic!("{case}: {report}"));
            assert_eq!(listed.len(), 1, "{case}: {report}");
            assert_eq!(listed[0]["id"], copy.id.0, "{case}: {report}");
            let why = listed[0]["reason"].as_str().unwrap_or_default();
            let refused = again.expect_err("a flat frame").to_string();
            assert!(!why.is_empty() && refused.contains(why), "{case}: the scan's own reason: {why} / {refused}");
        } else {
            assert!(report.get("notMeasured").is_none(), "{case}: {report}");
            assert!(imported.is_some(), "{case}: measured by the import");
            again.unwrap();
            assert_eq!(s.develop_of(copy.id).unwrap().negative.measured, imported, "{case}: as Measure Again has it");
        }
    }
}

/// A failed settings scan and a failed import-look scan can fail for different reasons. An untouched copy uses the look.
#[test]
fn a_catalog_copy_reports_its_own_scan_failure() {
    let mut settings = lightcraft_develop::DevelopSettings::default();
    settings.negative.enabled = true;
    settings.crop.geometry.rect.x1 = 0.001;
    let settings = serde_json::to_string(&settings).unwrap();
    let xmp = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("settings", &settings)]);
    for duplicate in [false, true] {
        let dir = temp_dir(&format!("negative-catalog-copy-reason-{duplicate}"));
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        let file = dir.join("Photos/one.png");
        write_flat_png(&file);
        let mut s = Session::new().with_fs();
        if duplicate {
            let other = dir.join("first.png");
            std::fs::copy(&file, &other).unwrap();
            s.execute("library.import", &json!({"paths": [other.to_string_lossy()]})).unwrap();
        }
        std::fs::write(file.with_extension("xmp"), &xmp).unwrap();
        s.presets.push(converting_preset("user.2.convert", json!({})));
        s.import_defaults.other_preset = Some("user.2.convert".into());

        let catalog = catalog_of_one_file(&dir, "one.png", true);
        let report = s.execute("library.importLightroom", &json!({"path": catalog.to_string_lossy()})).unwrap();
        let listed = report["notMeasured"].as_array().unwrap();
        assert_eq!(listed.len(), 2, "{report}");
        for (row, expected) in [("1", "crop is too small"), ("2", "no tonal range")] {
            let id = &report["mapping"][row];
            let entry = listed.iter().find(|entry| &entry["id"] == id).unwrap_or_else(|| panic!("{report}"));
            let reason = entry["reason"].as_str().unwrap();
            assert!(reason.contains(expected), "duplicate {duplicate}, row {row}: {report}");
        }
    }
}

/// A file that becomes a content duplicate only after it was prepared (another path's photo with its bytes arrives
/// before the commit) keeps the measurement of the scan read for it.
#[test]
fn a_late_content_duplicate_keeps_its_measurement() {
    let dir = temp_dir("negative-catalog-late-duplicate");
    for folder in ["Other", "Photos"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    write_scan_png(&dir.join("Photos/one.png"), 40, 200, 140);
    std::fs::copy(dir.join("Photos/one.png"), dir.join("Other/first.png")).unwrap();
    let mut s = Session::new().with_fs();
    s.presets.push(converting_preset("user.2.convert", json!({})));
    s.import_defaults.other_preset = Some("user.2.convert".into());

    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, one_photo_catalog(&dir, "one.png"), false).unwrap();
    let prepared = job.prepare(&std::sync::atomic::AtomicBool::new(false)).unwrap();
    s.execute("library.import", &json!({"paths": [dir.join("Other").to_string_lossy()]})).unwrap();
    let report = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    assert!(report.get("notMeasured").is_none(), "{report}");
    assert_eq!(s.catalog.photos().count(), 2, "{report}");
    let p = photo_named(&s, "one.png");
    let imported = p.develop.negative.measured.expect("measured by the import");
    s.execute("library.select", &json!({"ids": [p.id.0]})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    assert_eq!(s.develop_of(p.id).unwrap().negative.measured, Some(imported), "as Measure Again has it");
}

/// Every photo a catalog import leaves converted without a measurement is listed: a flat frame, with the scan's reason,
/// and a missing original.
#[test]
fn a_catalog_import_reports_the_scans_it_did_not_measure() {
    for flat in [true, false] {
        let dir = temp_dir(&format!("negative-catalog-unmeasured-{flat}"));
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        if flat {
            write_flat_png(&dir.join("Photos/one.png"));
        }
        let mut s = Session::new().with_fs();
        s.presets.push(converting_preset("user.2.convert", json!({})));
        s.import_defaults.other_preset = Some("user.2.convert".into());
        // (a missing original has only the catalog's word for what it is: a raw)
        s.import_defaults.raw_preset = Some("user.2.convert".into());

        let report = s.execute("library.importLightroom", &json!({"path": one_photo_catalog(&dir, "one.png").to_string_lossy()})).unwrap();
        let p = photo_named(&s, "one.png");
        assert!(p.develop.negative.enabled && p.develop.negative.measured.is_none(), "converted, not measured");
        let listed = report["notMeasured"].as_array().expect("listed");
        assert_eq!(listed.len(), 1, "{report}");
        assert_eq!(listed[0]["id"], p.id.0, "{report}");
    }
}

/// A PNG scan whose left and right parts differ: a tonal range everywhere, or (`flat_right`) none in the right half.
fn write_sided_png(path: &Path, flat_right: bool) {
    let (w, h) = (200, 140);
    let data: Vec<[u8; 4]> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            match flat_right && x >= w / 2 {
                true => [120, 90, 60, 255],
                false => [(x * x * 220 / (w * w)) as u8 + 20, (y * 200 / h) as u8 + 30, ((x + y) * 180 / (w + h)) as u8, 255],
            }
        })
        .collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// The crop of the left part of a scan, as preset settings.
fn left_crop() -> serde_json::Value {
    json!({"geometry": {"rect": {"x0": 0.0, "y0": 0.0, "x1": 0.4, "y1": 1.0}, "angle": 0.0}})
}

/// The generated packet replaces the file settings and supplies a crop which is applied after measurement.
#[test]
fn a_catalog_packet_keeps_or_gets_its_scan_measurement() {
    use lightcraft_develop::{DevelopSettings, NegativeMeasurement};
    let stated = NegativeMeasurement { base: [0.9, 0.6, 0.4], black: [0.8, 0.5, 0.3], white: [0.1, 0.05, 0.02], balance: [1.0, 1.1, 0.9] };
    for duplicate in [false, true] {
        for (preset, measured) in [(true, None), (false, None), (true, Some(stated))] {
            let dir = temp_dir(&format!("negative-catalog-packet-{duplicate}-{preset}-{}", measured.is_some()));
            std::fs::create_dir_all(dir.join("Photos")).unwrap();
            let file = dir.join("Photos/one.png");
            write_sided_png(&file, true);
            let mut s = Session::new().with_fs();
            if duplicate {
                let first = dir.join("first.png");
                std::fs::copy(&file, &first).unwrap();
                s.execute("library.import", &json!({"paths": [first]})).unwrap();
            }
            if preset {
                s.presets.push(converting_preset("user.2.convert", json!({"crop": null})));
                s.import_defaults.other_preset = Some("user.2.convert".into());
            }
            let mut d = DevelopSettings::default();
            d.negative.enabled = true;
            d.negative.measure_border = 0.2;
            d.negative.measured = measured;
            d.crop.geometry.rect.x0 = 0.6; // the flat part of the scan would not measure
            let packet = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("settings", &serde_json::to_string(&d).unwrap())]);
            let catalog = catalog_with_packet(&dir, "one.png", false, Some((1, packet)));
            let report = s.execute("library.importLightroom", &json!({"path": catalog})).unwrap();
            assert!(report.get("notMeasured").is_none(), "{duplicate}, {preset}: {report}");
            let p = photo_named(&s, "one.png");
            assert_eq!(p.develop.crop, d.crop);
            let expected = measured.unwrap_or_else(|| {
                let src = s.source_now(p.id, crate::cmd::SCAN).unwrap();
                d.crop = Default::default();
                crate::cmd::measure_read(&src, &d, "test").map_err(|e| e.why).unwrap()
            });
            assert_eq!(p.develop.negative.measured, Some(expected));
        }
    }
}

#[test]
fn a_catalog_only_copy_conversion_keeps_the_files_auto_white_balance() {
    let dir = temp_dir("negative-catalog-only-copy-auto");
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    write_scan_png(&dir.join("Photos/one.png"), 29, 200, 140);
    let mut s = Session::new().with_fs();
    s.presets.push(converting_preset(
        "user.2.auto",
        json!({"negative": null, "crop": null, "wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
    ));
    s.import_defaults.other_preset = Some("user.2.auto".into());
    let mut copy_settings = lightcraft_develop::DevelopSettings::default();
    copy_settings.negative.enabled = true;
    let packet =
        lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("settings", &serde_json::to_string(&copy_settings).unwrap())]);
    let catalog = catalog_with_packet(&dir, "one.png", true, Some((2, packet)));
    let report = s.execute("library.importLightroom", &json!({"path": catalog})).unwrap();
    assert!(report.get("notMeasured").is_none(), "{report}");
    let master = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap().clone();
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(master.id)).unwrap();
    assert!(!master.develop.negative.enabled);
    assert!(copy.develop.negative.measured.is_some());
    let thumb = s.source_now(master.id, crate::media::SourceLevel::Thumb).unwrap();
    let mut expected = (*master.develop).clone();
    crate::work_out_auto_wb(&thumb, &s.source_info(master.id), &mut expected);
    assert_eq!(master.develop.wb, expected.wb);
    assert_eq!(master.import_defaults().wb, expected.wb);
}

/// The same normalized crop under a half turn reads the extra column at the rounded left endpoint.
#[test]
fn a_centered_catalog_copy_measures_its_rounded_crop() {
    use lightcraft_develop::{DevelopSettings, Process, ProcessVersion};
    for (duplicate, file_turn, catalog_turn) in
        [(false, true, false), (true, true, false), (false, false, true), (true, false, true), (false, true, true), (true, true, true)]
    {
        let dir = temp_dir(&format!("negative-centered-catalog-copy-{duplicate}-{file_turn}-{catalog_turn}"));
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        let file = dir.join("Photos/one.png");
        let (width, height) = (202, 100);
        let data = (0..width * height).map(|i| if i % width == 50 { [220, 180, 150, 255] } else { [80, 60, 40, 255] }).collect();
        let img = lightcraft_raster::Rgba8 { width, height, data };
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        let mut s = Session::new().with_fs();
        if duplicate {
            let first = dir.join("first.png");
            std::fs::copy(&file, &first).unwrap();
            s.execute("library.import", &json!({"paths": [first]})).unwrap();
        }
        let mut master = DevelopSettings { orientation: lightcraft_geom::Orientation::Rotate180, ..Default::default() };
        if file_turn {
            let packet =
                lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("settings", &serde_json::to_string(&master).unwrap())]);
            std::fs::write(file.with_extension("xmp"), packet).unwrap();
        }
        if catalog_turn {
            // The same turned scan can already have been requested under the latest file process.
            master.process = Process::V52.version();
        }
        let packet = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("settings", &serde_json::to_string(&master).unwrap())]);
        s.presets.push(converting_preset(
            "user.2.convert",
            json!({
                "negative": {"enabled": true, "measure_border": 0.0},
                "crop": {"geometry": {"rect": {"x0": 0.25, "y0": 0.0, "x1": 0.75, "y1": 1.0}}},
                "wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"},
            }),
        ));
        s.import_defaults.other_preset = Some("user.2.convert".into());
        let catalog = catalog_with_packet(&dir, "one.png", true, catalog_turn.then_some((1, packet)));
        let report = s.execute("library.importLightroom", &json!({"path": catalog, "updateExisting": file_turn && catalog_turn})).unwrap();
        let case = format!("duplicate {duplicate}, file turn {file_turn}, catalog turn {catalog_turn}");
        assert!(report.get("notMeasured").is_none(), "{case}: {report}");
        let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap().clone();
        assert_eq!(copy.develop.process, if catalog_turn { Process::V52.version() } else { ProcessVersion::LATEST }, "{case}");
        assert!(copy.import_defaults().negative.measured.is_none());
        let measured = copy.develop.negative.measured.expect("the rounded crop has tonal range");
        let thumb = s.source_now(copy.id, crate::media::SourceLevel::Thumb).unwrap();
        let mut expected = (*copy.develop).clone();
        crate::work_out_auto_wb(&thumb, &s.source_info(copy.id), &mut expected);
        assert_eq!(copy.develop.wb, expected.wb, "{duplicate}, {file_turn}, {catalog_turn}: Auto is measured on the copy's positive");
        s.execute("library.select", &json!({"ids": [copy.id.0]})).unwrap();
        s.execute("develop.negative", &json!({"measure": true})).unwrap();
        assert_eq!(s.develop_of(copy.id).unwrap().negative.measured, Some(measured));
    }
}

/// The master's sidecar turns it half round; its untouched virtual copy takes the default preset's look, cropping the
/// left side, under that turn. The copy is measured on the part it frames, or listed with that part's reason, whether or
/// not the master converts the same part. A measurement the preset states is no scan's and stays, also one the preset
/// was given after the files were prepared.
#[test]
fn a_catalog_copy_is_measured_under_its_masters_orientation() {
    use lightcraft_develop::{DevelopSettings, NegativeMeasurement};
    let stated = NegativeMeasurement { base: [0.9, 0.6, 0.4], black: [0.8, 0.5, 0.3], white: [0.1, 0.05, 0.02], balance: [1.0, 1.1, 0.9] };
    // (`states`: the preset states a measurement, from the start or only after the files were prepared)
    for (duplicate, master_converts, flat, states) in [
        (false, false, false, None),
        (true, false, false, None),
        (false, true, false, None),
        (true, true, false, None),
        (false, false, true, None),
        (true, false, true, None),
        (false, false, false, Some("at the start")),
        (false, false, false, Some("later")),
        (true, false, false, Some("later")),
    ] {
        let case = format!("duplicate {duplicate}, master converts {master_converts}, flat {flat}, preset states {states:?}");
        let preset_timing = states.unwrap_or("unstated").replace(' ', "-");
        let dir = temp_dir(&format!("negative-catalog-turned-{duplicate}-{master_converts}-{flat}-{preset_timing}"));
        for folder in ["Other", "Photos"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        let file = dir.join("Photos/one.png");
        write_sided_png(&file, flat);
        let mut s = Session::new().with_fs();
        if duplicate {
            std::fs::copy(&file, dir.join("Other/first.png")).unwrap();
            s.execute("library.import", &json!({"paths": [dir.join("Other").to_string_lossy()]})).unwrap();
        }
        let mut turned = DevelopSettings { orientation: lightcraft_geom::Orientation::Rotate180, ..Default::default() };
        if master_converts {
            turned.negative.enabled = true;
            turned.negative.measure_border = 0.2;
            turned.crop = serde_json::from_value(left_crop()).unwrap();
        }
        let xmp =
            lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("settings", serde_json::to_string(&turned).unwrap().as_str())]);
        std::fs::write(dir.join("Photos/one.xmp"), xmp).unwrap();
        let stating = json!({"crop": left_crop(), "negative": {"enabled": true, "measure_border": 0.2, "measured": stated}});
        let extra = if states == Some("at the start") { stating.clone() } else { json!({"crop": left_crop()}) };
        s.presets.push(converting_preset("user.2.convert", extra));
        s.import_defaults.other_preset = Some("user.2.convert".into());

        let catalog = catalog_of_one_file(&dir, "one.png", true);
        let mut job = crate::lightroom_job::LightroomJob::new(&mut s, catalog, false).unwrap();
        let prepared = job.prepare(&std::sync::atomic::AtomicBool::new(false)).unwrap();
        if states == Some("later") {
            s.presets.retain(|p| p.id != "user.2.convert");
            s.presets.push(converting_preset("user.2.convert", stating));
        }
        let report = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
        let find = |copy: bool| {
            let found = s.catalog.photos().find(|p| p.file_name == "one.png" && p.copy_of.is_some() == copy);
            found.unwrap_or_else(|| panic!("{case}: {report}")).clone()
        };
        let (master, copy) = (find(false), find(true));
        assert_eq!(copy.develop.orientation, master.develop.orientation, "{case}");
        assert_eq!(master.develop.negative.enabled, master_converts, "{case}");
        let imported = copy.develop.negative.measured;
        if states.is_some() {
            assert_eq!(imported, Some(stated), "{case}");
            assert!(report.get("notMeasured").is_none(), "{case}: {report}");
            continue;
        }
        // (the look keeps the measurement of the part it frames itself)
        let look = copy.import_look.as_ref().unwrap().negative.measured;
        assert!(look.is_some(), "{case}");
        let mut again = |id: PhotoId| {
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            s.execute("develop.negative", &json!({"measure": true})).map(|_| s.develop_of(id).unwrap().negative.measured)
        };
        if flat {
            assert!(imported.is_none(), "{case}: {imported:?}");
            let listed = report["notMeasured"].as_array().unwrap_or_else(|| panic!("{case}: {report}"));
            assert_eq!(listed.len(), 1, "{case}: {report}");
            assert_eq!(listed[0]["id"], copy.id.0, "{case}: {report}");
            let why = listed[0]["reason"].as_str().unwrap_or_default();
            let refused = again(copy.id).expect_err("a flat part").to_string();
            assert!(!why.is_empty() && refused.contains(why), "{case}: the scan's own reason: {why} / {refused}");
        } else {
            assert!(report.get("notMeasured").is_none(), "{case}: {report}");
            assert_ne!(imported, look, "{case}: another part of the scan");
            assert_eq!(again(copy.id).unwrap(), imported, "{case}: as Measure Again has it");
        }
        if master_converts {
            let measured = master.develop.negative.measured;
            assert_eq!(again(master.id).unwrap(), measured, "{case}: the master's own");
        } else {
            assert_eq!(master.develop.negative.measured, None, "{case}");
        }
    }
}

/// A stored import look does not say whether its measurement was scanned or stated: Update Existing keeps the one a
/// preset stated, also once that preset is gone.
#[test]
fn a_catalog_update_keeps_a_stated_measurement_of_a_deleted_preset() {
    let stated =
        lightcraft_develop::NegativeMeasurement { base: [0.9, 0.6, 0.4], black: [0.8, 0.5, 0.3], white: [0.1, 0.05, 0.02], balance: [1.0, 1.1, 0.9] };
    let dir = temp_dir("negative-catalog-turned-update");
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    write_sided_png(&dir.join("Photos/one.png"), false);
    let mut s = Session::new().with_fs();
    let negative = json!({"enabled": true, "measure_border": 0.2, "measured": stated});
    s.presets.push(converting_preset("user.2.convert", json!({"crop": left_crop(), "negative": negative})));
    s.import_defaults.other_preset = Some("user.2.convert".into());
    s.execute("library.import", &json!({"paths": [dir.join("Photos").to_string_lossy()]})).unwrap();
    let id = photo_named(&s, "one.png").id;
    s.execute("photo.rotateRight", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rotateRight", &json!({"ids": [id.0]})).unwrap();
    s.presets.retain(|p| p.id != "user.2.convert");

    let path = one_photo_catalog(&dir, "one.png").to_string_lossy().into_owned();
    let report = s.execute("library.importLightroom", &json!({"path": path, "updateExisting": true})).unwrap();
    assert_eq!(photo_named(&s, "one.png").develop.negative.measured, Some(stated), "{report}");
}
