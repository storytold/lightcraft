//! Import → Move: files (and their sidecars) end up at the destination, and a source is removed
//! only when its move fully succeeded. Temp dirs only.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;
use crate::import_move::{Fault, inject};

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-move-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The clock these tests run on; an undated file is pinned to it too (see `write_png`).
const CLOCK: &str = "2026-01-14T05:58:48";

pub(super) fn write_png(path: &Path, seed: u8) {
    let (w, h) = (40usize, 24usize);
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

fn xmp(rating: u8) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
    )
}

fn session() -> Session {
    let mut s = Session::new().with_fs();
    // undated files are filed by the import time
    s.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    s
}

fn import_move(s: &mut Session, paths: &[&Path], dest: &Path, extra: Value) -> Value {
    let mut p =
        json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(), "mode": "move", "destination": dest.to_string_lossy()});
    if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    s.execute("library.import", &p).unwrap()
}

fn len(v: &Value, key: &str) -> usize {
    v[key].as_array().map(Vec::len).unwrap_or(0)
}

fn photo_paths(s: &Session) -> Vec<String> {
    let mut v: Vec<String> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            lightcraft_catalog::Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    v.sort();
    v
}

fn files_under(d: &Path) -> Vec<String> {
    fn walk(d: &Path, base: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(d, d, &mut out);
    out.sort();
    out
}

/// Same volume: renamed into the folder template, sidecars (both namings) along, sources gone,
/// the catalog points at the new files; undo forgets the photos but leaves the files.
#[test]
fn move_into_a_folder_template_with_sidecars() {
    let base = temp_dir("same");
    let (card, dest) = (base.join("card"), base.join("Photos"));
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(3)).unwrap();
    write_png(&card.join("b.png"), 2);
    std::fs::write(card.join("b.png.xmp"), xmp(4)).unwrap();
    let a_bytes = std::fs::read(card.join("a.png")).unwrap();
    let mut s = session();
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "{date:%Y}/{date:%Y%m%d}", "rename": "{date:%Y%m%d}_{seq:3}"}));
    assert_eq!(len(&r, "imported"), 2, "{r}");
    assert_eq!(len(&r, "moved"), 2, "{r}");
    assert_eq!(len(&r, "kept"), 0, "{r}");
    assert_eq!(
        files_under(&dest),
        ["2026/20260114/20260114_001.png", "2026/20260114/20260114_001.xmp", "2026/20260114/20260114_002.png", "2026/20260114/20260114_002.png.xmp"]
    );
    assert_eq!(files_under(&card), Vec::<String>::new(), "the card is empty");
    assert_eq!(std::fs::read(dest.join("2026/20260114/20260114_001.png")).unwrap(), a_bytes);
    let day = dest.join("2026").join("20260114");
    assert_eq!(photo_paths(&s), [day.join("20260114_001.png").to_string_lossy(), day.join("20260114_002.png").to_string_lossy()]);
    let mut ratings: Vec<u8> = s.catalog.photos().map(|p| p.rating).collect();
    ratings.sort();
    assert_eq!(ratings, [3, 4], "the sidecars were read");
    assert_eq!(r["moved"][0]["sidecars"][0], day.join("20260114_001.xmp").to_string_lossy().as_ref());
    // undo: the photos leave the library, the moved files stay where they are now
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0);
    assert_eq!(files_under(&dest).len(), 4);
    let _ = std::fs::remove_dir_all(&base);
}

/// Another volume (no hard links): copied, verified and only then the source removed.
#[test]
fn move_across_volumes_copies_then_removes() {
    let base = temp_dir("xvol");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(2)).unwrap();
    let bytes = std::fs::read(card.join("a.png")).unwrap();
    let mut s = session();
    inject(Fault::NoLink);
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    inject(Fault::None);
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(files_under(&dest), ["a.png", "a.xmp"]);
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(dest.join("a.png")).unwrap().nlink(), 1, "a real copy, not a link");
    }
    assert!(!card.join("a.png").exists() && !card.join("a.xmp").exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// Hands out at most 8 KiB per read, as `io::copy` reads a file.
struct Trickle<'a>(&'a [u8]);

impl std::io::Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(8192).min(self.0.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

/// Keeps what is written and counts the writes.
#[derive(Default)]
struct CountedWrites {
    data: Vec<u8>,
    writes: usize,
}

impl std::io::Write for CountedWrites {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.writes += 1;
        self.data.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Copies to another volume reach it in 1 MiB writes, not one per 8 KiB read: on a network share
/// every write waits for the server (issue #3561).
#[test]
fn copies_are_written_in_large_chunks() {
    use crate::import_move::{COPY_CHUNK, copy_in_chunks};
    for len in [0, 1, COPY_CHUNK - 1, COPY_CHUNK, COPY_CHUNK + 1, 3 * COPY_CHUNK + 12_345] {
        let src: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
        let mut out = CountedWrites::default();
        let n = copy_in_chunks(&mut Trickle(&src), &mut out).unwrap();
        assert_eq!(n, len as u64);
        assert!(out.data == src, "{len} bytes: the copy differs");
        assert_eq!(out.writes, len.div_ceil(COPY_CHUNK), "{len} bytes");
    }
}

/// Both copies to another volume go through `copy_in_chunks`: moving a photo
/// (`RealFs::copy_no_replace`) and Import > Copy (`copy_verified`). A caller back on `io::copy`
/// would write 8 KiB at a time on Windows again (issue #3561).
#[test]
fn copies_to_another_volume_go_through_large_chunks() {
    use crate::import_move::{CHUNKED_COPIES, COPY_CHUNK, copy_verified};
    use crate::rename::{MoveFs, RealFs};
    let base = temp_dir("chunkedcopies");
    let src = base.join("src.bin");
    let bytes: Vec<u8> = (0..2 * COPY_CHUNK + 7).map(|i| (i * 31 % 251) as u8).collect();
    std::fs::write(&src, &bytes).unwrap();
    let copies = || CHUNKED_COPIES.with(|c| c.get());
    let before = copies();
    RealFs.copy_no_replace(&src, &base.join("moved.bin")).unwrap();
    assert_eq!(copies(), before + 1, "copy_no_replace copies through copy_in_chunks");
    copy_verified(&src, &base.join("imported.bin"), None).unwrap();
    assert_eq!(copies(), before + 2, "copy_verified copies through copy_in_chunks");
    for name in ["moved.bin", "imported.bin"] {
        assert!(std::fs::read(base.join(name)).unwrap() == bytes, "{name}: the copy differs");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A copy that fails while writing, or comes out different, leaves nothing behind and keeps the
/// source; nothing is catalogued.
#[test]
fn a_failed_or_corrupt_copy_keeps_the_source() {
    for fault in [Fault::FailWrite, Fault::Corrupt] {
        let base = temp_dir(&format!("fail-{fault:?}"));
        let (card, dest) = (base.join("card"), base.join("out"));
        write_png(&card.join("a.png"), 1);
        std::fs::write(card.join("a.xmp"), xmp(2)).unwrap();
        let bytes = std::fs::read(card.join("a.png")).unwrap();
        let mut s = session();
        inject(fault);
        let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
        inject(Fault::None);
        assert_eq!(len(&r, "failed"), 1, "{fault:?}: {r}");
        assert_eq!(len(&r, "moved"), 0, "{fault:?}: {r}");
        assert_eq!(s.catalog.len(), 0);
        assert_eq!(std::fs::read(card.join("a.png")).unwrap(), bytes, "{fault:?}: source intact");
        assert!(card.join("a.xmp").is_file());
        assert_eq!(files_under(&dest), Vec::<String>::new(), "{fault:?}: no partial copy left");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Issue #96: Import → Copy used a plain unverified copy (and check-then-copy naming that could
/// replace a file). It now gets the same verified copy as Move: a copy that fails or comes out
/// different is removed and reported as a failed import, nothing is catalogued, and the card
/// is untouched; a good copy never replaces an existing file.
#[test]
fn copy_import_verifies_each_copy() {
    let import_copy = |s: &mut Session, card: &Path, dest: &Path| {
        s.execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap()
    };
    for fault in [Fault::FailWrite, Fault::Corrupt] {
        let base = temp_dir(&format!("copyfail-{fault:?}"));
        let (card, dest) = (base.join("card"), base.join("out"));
        write_png(&card.join("a.png"), 3);
        let bytes = std::fs::read(card.join("a.png")).unwrap();
        let mut s = session();
        inject(fault);
        let r = import_copy(&mut s, &card, &dest);
        inject(Fault::None);
        assert_eq!(len(&r, "failed"), 1, "{fault:?}: {r}");
        assert_eq!(len(&r, "imported"), 0, "{fault:?}: {r}");
        assert!(r.to_string().contains("the original is untouched"), "{r}");
        assert_eq!(s.catalog.len(), 0);
        assert_eq!(std::fs::read(card.join("a.png")).unwrap(), bytes, "{fault:?}: source intact");
        assert_eq!(files_under(&dest), Vec::<String>::new(), "{fault:?}: no bad copy left");
        let _ = std::fs::remove_dir_all(&base);
    }
    // a good copy: verified, and a taken name gets -1 instead of being replaced
    let base = temp_dir("copyok");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 4);
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.png"), b"someone else's file").unwrap();
    let mut s = session();
    let r = import_copy(&mut s, &card, &dest);
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), b"someone else's file");
    assert_eq!(std::fs::read(dest.join("a-1.png")).unwrap(), std::fs::read(card.join("a.png")).unwrap());
    let _ = std::fs::remove_dir_all(&base);
}

/// Copy verifies against the probe's content hash (issue #134): the hash, not a re-read of the
/// source, is the reference — a copy that matches the source but not the hash is refused, a
/// corrupted copy is caught, and the file hash agrees with `hash_bytes` across read chunks.
#[test]
fn copy_is_verified_against_the_probe_hash() {
    use crate::import_move::copy_verified;
    let base = temp_dir("copyhash");
    let src = base.join("src.bin");
    // larger than one 1 MB read, not a multiple of it
    let bytes: Vec<u8> = (0..(3 << 20) + 12_345u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    std::fs::write(&src, &bytes).unwrap();
    let good = lightcraft_preview::hash_bytes(&bytes);
    copy_verified(&src, &base.join("ok.bin"), Some(good)).unwrap();
    assert_eq!(std::fs::read(base.join("ok.bin")).unwrap(), bytes);
    // a hash that doesn't match: refused (a byte compare with the source would have passed)
    let stale = lightcraft_preview::hash_bytes(b"what the probe read earlier");
    let e = copy_verified(&src, &base.join("stale.bin"), Some(stale)).unwrap_err();
    assert!(e.to_string().contains("differs"), "{e}");
    assert!(!base.join("stale.bin").exists(), "the refused copy is removed");
    // a copy that comes out different: caught by the hash
    inject(Fault::Corrupt);
    let r = copy_verified(&src, &base.join("bad.bin"), Some(good));
    inject(Fault::None);
    assert!(r.is_err());
    assert!(!base.join("bad.bin").exists());
    assert_eq!(std::fs::read(&src).unwrap(), bytes, "the source is untouched");
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(windows)]
#[test]
fn copies_without_file_ids_check_the_path_and_clean_up_only_the_writer() {
    use crate::import_move::finish_unidentified_copy;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    let dir = temp_dir("unidentified-copy");
    let dst = dir.join("dest");
    let moved = dir.join("moved");
    let mut out = OpenOptions::new().read(true).write(true).create_new(true).open(&dst).unwrap();
    out.write_all(b"photo").unwrap();
    let out = finish_unidentified_copy(&dst, out, Ok(())).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), b"photo");
    fs::rename(&dst, &moved).unwrap();
    fs::write(&dst, b"other").unwrap();
    assert!(finish_unidentified_copy(&dst, out, Ok(())).is_err());
    assert_eq!(fs::read(&dst).unwrap(), b"other");
    assert!(!moved.exists());
    fs::remove_dir_all(dir).unwrap();

    check_windows_short_name_aliases();

    fn check_windows_short_name_aliases() {
        let base = temp_dir("short-alias-move");
        let dest = base.join("out");
        let inbox = dest.join("inbox");
        let long_name = "Long photograph filename for catalog.png";
        let long = inbox.join(long_name);
        write_png(&long, 1);
        let listing = std::process::Command::new("cmd.exe").args(["/D", "/C", "dir", "/X", "/A:-D"]).current_dir(&inbox).output().unwrap();
        assert!(listing.status.success(), "{}", String::from_utf8_lossy(&listing.stderr));
        let listing = String::from_utf8_lossy(&listing.stdout);
        let short = listing
            .lines()
            .filter_map(|line| line.trim_end().strip_suffix(long_name))
            .filter_map(|prefix| prefix.split_whitespace().last())
            .map(|name| inbox.join(name))
            .find(|path| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png")) && path.is_file());
        // Volumes with 8.3 names exercise the short-name lookup in both directions.
        // The alternate parent spelling also works on volumes with 8.3 names disabled.
        let alternate = short.unwrap_or_else(|| inbox.join("..").join("inbox").join(long_name));
        for (catalogued, arrival) in [(&long, &alternate), (&alternate, &long)] {
            let mut s = session();
            s.execute("library.import", &json!({"paths":[catalogued]})).unwrap();
            write_png(&long, 5);
            let bytes = fs::read(&long).unwrap();
            let report = import_move(&mut s, &[arrival], &dest, json!({"organize":"flat"}));
            assert_eq!(len(&report, "moved"), 0, "{report}");
            assert!(report["kept"][0]["reason"].as_str().unwrap().contains("library photo"), "{report}");
            assert_eq!(fs::read(&long).unwrap(), bytes);
            write_png(&long, 1);
        }
        let _ = fs::remove_dir_all(base);
    }
}

/// A file replaced after Review Import probed it is not imported on the strength of the old probe:
/// its copy no longer matches the probe's hash, so it's reported as failed and nothing is left.
#[test]
fn copy_import_refuses_a_file_changed_since_the_review() {
    let base = temp_dir("copychanged");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 3);
    let mut s = session();
    let r = s.execute("library.importPreview", &json!({"paths": [card.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 1, "{r}");
    write_png(&card.join("a.png"), 9); // other pixels
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    assert_eq!(len(&r, "imported"), 0, "{r}");
    assert_eq!(len(&r, "failed"), 1, "{r}");
    assert!(r.to_string().contains("changed meanwhile"), "{r}");
    assert_eq!(files_under(&dest), Vec::<String>::new());
    // importing again probes afresh and succeeds
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    assert_eq!(len(&r, "imported"), 1, "{r}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A source that can't be removed (a read-only card) stays and is reported; the photo is
/// imported from its copy.
#[test]
fn a_source_that_cannot_be_removed_is_kept_and_reported() {
    let base = temp_dir("ro");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    let mut s = session();
    inject(Fault::FailRemove);
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    inject(Fault::None);
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert_eq!(len(&r, "kept"), 1, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("could not remove"), "{r}");
    assert!(card.join("a.png").is_file() && dest.join("a.png").is_file());
    assert_eq!(photo_paths(&s), [dest.join("a.png").to_string_lossy()]);
    let _ = std::fs::remove_dir_all(&base);
}

/// Duplicates, unreadable files and files that fail (here: a different sidecar already at the
/// destination) keep their sources; the rest of the batch still moves.
#[test]
fn duplicates_and_failures_keep_their_sources() {
    let base = temp_dir("dup");
    let (lib_src, card, dest) = (base.join("old"), base.join("card"), base.join("out"));
    write_png(&lib_src.join("known.png"), 7);
    let mut s = session();
    s.execute("library.import", &json!({"paths": [lib_src.to_string_lossy()]})).unwrap();
    std::fs::create_dir_all(&card).unwrap();
    std::fs::copy(lib_src.join("known.png"), card.join("same.png")).unwrap(); // same bytes
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(1)).unwrap();
    write_png(&card.join("b.png"), 2);
    std::fs::write(card.join("broken.jpg"), "garbage").unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.xmp"), xmp(5)).unwrap(); // someone else's sidecar
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "duplicates"), 1, "{r}");
    assert_eq!(len(&r, "failed"), 2, "{r}"); // broken.jpg (unreadable) and a.png (sidecar clash)
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(r["moved"][0]["from"], card.join("b.png").to_string_lossy().as_ref());
    assert_eq!(files_under(&card), ["a.png", "a.xmp", "broken.jpg", "same.png"]);
    assert_eq!(files_under(&dest), ["a.xmp", "b.png"], "a.png's copy was taken back");
    assert_eq!(std::fs::read_to_string(dest.join("a.xmp")).unwrap(), xmp(5), "never overwritten");
    let _ = std::fs::remove_dir_all(&base);
}

/// A taken name gets -1 (never overwritten), its sidecar follows the new name; a file in a folder
/// of the destination is filed like any other.
#[test]
fn collisions_are_numbered_and_files_in_destination_folders_are_filed() {
    let base = temp_dir("coll");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(2)).unwrap();
    write_png(&dest.join("a.png"), 9); // a different photo, same name
    let theirs = std::fs::read(dest.join("a.png")).unwrap();
    write_png(&dest.join("inbox/c.png"), 3);
    let mut s = session();
    let r = import_move(&mut s, &[&card, &dest.join("inbox")], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "imported"), 2, "{r}");
    assert_eq!(len(&r, "moved"), 2, "{r}");
    assert_eq!(len(&r, "kept"), 0, "{r}");
    assert_eq!(files_under(&dest), ["a-1.png", "a-1.xmp", "a.png", "c.png"]);
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), theirs);
    assert!(photo_paths(&s).contains(&dest.join("c.png").to_string_lossy().to_string()));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn transfers_number_past_missing_catalog_originals() {
    for mode in ["copy", "move"] {
        let base = temp_dir(&format!("reserve-{mode}"));
        let dest = base.join("out");
        let source = dest.join("inbox/a.png");
        let old = [dest.join("a.png"), dest.join("a-1.png")];
        let mut s = session();
        for (i, path) in old.iter().enumerate() {
            write_png(path, i as u8);
            s.execute("library.import", &json!({"paths":[path]})).unwrap();
            std::fs::remove_file(path).unwrap();
        }
        write_png(&source, 5);
        let bytes = std::fs::read(&source).unwrap();
        let report = import_move(&mut s, &[&source], &dest, json!({"mode":mode,"organize":"flat"}));
        assert_eq!(len(&report, "imported"), 1, "{report}");
        assert_eq!(source.exists(), mode == "copy", "{report}");
        assert!(old.iter().all(|p| !p.exists()));
        assert_eq!(std::fs::read(dest.join("a-2.png")).unwrap(), bytes);
        let paths = photo_paths(&s);
        assert_eq!(paths.len(), 3);
        assert!(old.iter().chain(&[dest.join("a-2.png")]).all(|p| paths.iter().any(|path| Path::new(path) == p)));
        let _ = std::fs::remove_dir_all(base);
    }
}

#[test]
fn a_fresh_transfer_replaces_the_deleted_record_only_after_success() {
    use lightcraft_catalog::PhotoId;
    for mode in ["copy", "move"] {
        let base = temp_dir(&format!("fresh-transfer-{mode}"));
        let dest = base.join("out");
        let source = dest.join("inbox/a.png");
        write_png(&source, 1);
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths":[source]})).unwrap();
        let old = PhotoId(added["imported"][0].as_u64().unwrap());
        s.execute("photo.delete", &json!({"ids":[old.0]})).unwrap();
        write_png(&source, 5);
        inject(Fault::FailWrite);
        let opts = json!({"mode":mode,"organize":"flat","onDeleted":"fresh"});
        let failed = import_move(&mut s, &[&source], &dest, opts.clone());
        inject(Fault::None);
        assert_eq!((len(&failed, "imported"), len(&failed, "failed")), (0, 1), "{failed}");
        assert!(s.catalog.photo(old).unwrap().deleted);
        assert!(source.is_file());
        let report = import_move(&mut s, &[&source], &dest, opts);
        assert_eq!(len(&report, "imported"), 1, "{report}");
        assert!(s.catalog.photo(old).is_none());
        assert_eq!(source.exists(), mode == "copy", "{report}");
        assert_eq!(photo_paths(&s), [dest.join("a.png").to_string_lossy().to_string()]);
        let _ = std::fs::remove_dir_all(base);
    }
}

/// A file that is already where the move would put it is added there, under its own name.
#[test]
fn a_file_at_its_own_target_is_added_where_it_is() {
    let base = temp_dir("own-target");
    let dest = base.join("out");
    write_png(&dest.join("c.png"), 3);
    let mut s = session();
    let r = import_move(&mut s, &[&dest.join("c.png")], &dest, json!({"organize": "flat"}));
    assert_eq!((len(&r, "imported"), len(&r, "moved"), len(&r, "kept")), (1, 0, 1), "{r}");
    assert_eq!(files_under(&dest), ["c.png"]);
    assert_eq!(photo_paths(&s), [dest.join("c.png").to_string_lossy().to_string()]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A library photo's file, replaced since it was imported (so no content match) and named by
/// another spelling, is not moved out from under that photo.
#[test]
fn a_move_leaves_a_library_photos_file_named_by_another_spelling() {
    let base = temp_dir("alias");
    let dest = base.join("out");
    let file = dest.join("trip").join("a.png");
    write_png(&file, 1);
    std::fs::create_dir_all(dest.join("inbox")).unwrap();
    let mut s = session();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    write_png(&file, 5);
    let alias = dest.join("inbox").join("..").join("trip").join("a.png");
    let r = import_move(&mut s, &[&alias], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("library photo"), "{r}");
    assert!(file.is_file());
    assert!(photo_paths(&s).contains(&file.to_string_lossy().to_string()));
    let _ = std::fs::remove_dir_all(&base);
}

/// A library photo can be a symbolic link with another name than the file it points to.
#[cfg(unix)]
#[test]
fn a_move_leaves_the_target_of_a_library_photos_link() {
    let base = temp_dir("link-target");
    let dest = base.join("out");
    let real = dest.join("inbox").join("real.png");
    write_png(&real, 1);
    let alias = dest.join("alias.png");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let mut s = session();
    s.execute("library.import", &json!({"paths": [alias.to_string_lossy()]})).unwrap();
    write_png(&real, 5);
    let r = import_move(&mut s, &[&real], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("library photo"), "{r}");
    assert!(real.is_file());
    assert!(photo_paths(&s).contains(&alias.to_string_lossy().to_string()));
    let _ = std::fs::remove_dir_all(&base);

    a_move_checks_known_links_in_a_searchable_unlistable_folder();
    a_move_keeps_a_source_whose_catalog_link_was_retargeted_during_placement();
    a_move_checks_a_new_link_even_if_its_directory_time_was_restored();
    a_move_refuses_a_destination_link_to_its_full_name_sidecar();
    a_destination_link_to_the_arrival_is_a_collision();

    fn a_move_checks_known_links_in_a_searchable_unlistable_folder() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("unlistable-link-folder");
        let dest = base.join("out");
        let card = base.join("card");
        let links = base.join("links");
        let real = card.join("real.png");
        let alias = links.join("alias.png");
        write_png(&real, 1);
        std::fs::create_dir_all(&links).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let mut s = session();
        s.execute("library.import", &json!({"paths":[alias]})).unwrap();
        write_png(&real, 5);
        let old = links.metadata().unwrap().permissions();
        std::fs::set_permissions(&links, std::fs::Permissions::from_mode(0o111)).unwrap();
        let report = import_move(&mut s, &[&real], &dest, json!({"organize":"flat"}));
        std::fs::set_permissions(&links, old).unwrap();
        assert_eq!(len(&report, "moved"), 0, "{report}");
        assert!(report["kept"][0]["reason"].as_str().unwrap().contains("library photo"), "{report}");
        assert!(alias.is_file());
        let _ = std::fs::remove_dir_all(base);
    }

    fn a_move_keeps_a_source_whose_catalog_link_was_retargeted_during_placement() {
        use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
        let base = temp_dir("retargeted-catalog-link");
        let dest = base.join("out");
        let source = dest.join("inbox/a.png");
        let old = base.join("old.png");
        let alias = base.join("alias.png");
        let intermediate = base.join("links/hop.png");
        write_png(&source, 1);
        write_png(&old, 3);
        std::fs::create_dir_all(intermediate.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&old, &intermediate).unwrap();
        std::os::unix::fs::symlink(&intermediate, &alias).unwrap();
        let mut s = session();
        s.execute("library.import", &json!({"paths":[alias]})).unwrap();
        let opts = ImportOptions {
            mode: ImportMode::Move,
            destination: Some(dest.to_string_lossy().into()),
            organize: Organize::Flat,
            ..Default::default()
        };
        let mut job = ImportJob::new(&mut s, opts).unwrap();
        let prepared = job.prepare(&[source.to_string_lossy().into()], &std::sync::atomic::AtomicBool::new(false));
        assert!(dest.join("a.png").is_file());
        std::fs::remove_file(&intermediate).unwrap();
        std::os::unix::fs::symlink(&source, &intermediate).unwrap();
        let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        assert_eq!(report.imported.len(), 1, "{report:?}");
        assert!(report.moved.is_empty(), "{report:?}");
        assert!(report.kept.iter().any(|kept| kept.reason.contains("library photo")), "{report:?}");
        assert!(alias.is_file());
        let _ = std::fs::remove_dir_all(base);
    }

    fn a_move_checks_a_new_link_even_if_its_directory_time_was_restored() {
        use crate::import::{ImportCleanup, ImportJob, ImportMode, ImportOptions, Organize, commit_batch};
        use std::sync::{Arc, atomic::AtomicBool};
        let base = temp_dir("catalog-link-restored-time");
        let dest = base.join("out");
        let source = dest.join("inbox/real.png");
        let folder = base.join("catalog");
        let alias = folder.join("alias.png");
        write_png(&source, 1);
        write_png(&alias, 2);
        let mut s = session();
        s.execute("library.import", &json!({"paths":[alias]})).unwrap();
        let opts = ImportOptions {
            mode: ImportMode::Move,
            destination: Some(dest.to_string_lossy().into()),
            organize: Organize::Flat,
            ..Default::default()
        };
        let mut job = ImportJob::new(&mut s, opts).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let prepared = job.prepare(&[source.to_string_lossy().into()], &cancel);
        assert!(dest.join("real.png").is_file());
        let time = folder.metadata().unwrap().modified().unwrap();
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&source, &alias).unwrap();
        std::fs::File::open(&folder).unwrap().set_modified(time).unwrap();
        assert_eq!(folder.metadata().unwrap().modified().unwrap(), time);
        let mut cleanup = ImportCleanup::default();
        cleanup.defer_move_surveys(cancel, || {});
        let committed = commit_batch(&mut s, &job.opts, job.now(), prepared, &mut cleanup).unwrap();
        assert_eq!(committed.imported.len(), 1, "{committed:?}");
        assert!(committed.moved.is_empty() && committed.kept.is_empty(), "{committed:?}");
        assert!(source.is_file());
        let report = poll_move_completion(&mut s, &mut cleanup);
        assert!(report.moved.is_empty(), "{report:?}");
        assert!(report.kept.iter().any(|kept| kept.reason.contains("library photo")), "{report:?}");
        assert!(alias.is_file());
        let _ = std::fs::remove_dir_all(base);
    }

    fn a_move_refuses_a_destination_link_to_its_full_name_sidecar() {
        let base = temp_dir("linked-sidecar");
        let dest = base.join("out");
        let source = dest.join("inbox/a.png");
        let sidecar = dest.join("inbox/a.png.xmp");
        let linked = dest.join("a.png.xmp");
        write_png(&source, 1);
        std::fs::write(&sidecar, xmp(3)).unwrap();
        std::os::unix::fs::symlink(&sidecar, &linked).unwrap();
        let mut s = session();
        let report = import_move(&mut s, &[&source], &dest, json!({"organize":"flat"}));
        assert_eq!((len(&report, "imported"), len(&report, "failed")), (0, 1), "{report}");
        assert!(source.is_file());
        assert!(!dest.join("a.png").exists());
        assert_eq!(std::fs::read_to_string(&linked).unwrap(), xmp(3));

        // A destination replaced with the same link after placement cannot authorize removal either.
        std::fs::remove_file(&linked).unwrap();
        let placed = crate::import_move::place(&source, &dest, "a.png", true, &|_| false).unwrap();
        std::fs::remove_file(&linked).unwrap();
        std::os::unix::fs::symlink(&sidecar, &linked).unwrap();
        let kept = crate::import_move::finish(&placed).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&linked).unwrap(), xmp(3));
        let _ = std::fs::remove_dir_all(base);
    }

    fn a_destination_link_to_the_arrival_is_a_collision() {
        for mode in ["copy", "move"] {
            let base = temp_dir(mode);
            let dest = base.join("out");
            let source = base.join("card/a.png");
            write_png(&source, 1);
            let bytes = std::fs::read(&source).unwrap();
            std::fs::create_dir_all(&dest).unwrap();
            std::os::unix::fs::symlink(&source, dest.join("a.png")).unwrap();
            let mut s = session();
            let report = import_move(&mut s, &[&source], &dest, json!({"mode":mode,"organize":"flat"}));
            assert_eq!(len(&report, "imported"), 1, "{report}");
            assert_eq!(source.exists(), mode == "copy", "{report}");
            assert_eq!(std::fs::read(dest.join("a-1.png")).unwrap(), bytes);
            assert_eq!(photo_paths(&s), [dest.join("a-1.png").to_string_lossy().to_string()]);
            let _ = std::fs::remove_dir_all(base);
        }
    }
}

fn poll_move_completion(s: &mut Session, cleanup: &mut crate::import::ImportCleanup) -> crate::import::ImportReport {
    let start = std::time::Instant::now();
    loop {
        if let Some(report) = cleanup.poll_move_survey(s) {
            return report;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "the Move survey did not return");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn a_move_survey_only_removes_sources_for_a_current_batch() {
    use crate::import::{ImportCleanup, ImportJob, ImportMode, ImportOptions, Organize, commit_batch};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    for action in ["finish", "undo", "cancel", "switch"] {
        let base = temp_dir(&format!("move-survey-{action}"));
        let source = base.join("card/a.png");
        let dest = base.join("out");
        write_png(&source, 1);
        let mut s = session();
        let opts = ImportOptions {
            mode: ImportMode::Move,
            destination: Some(dest.to_string_lossy().into()),
            organize: Organize::Flat,
            ..Default::default()
        };
        let mut job = ImportJob::new(&mut s, opts).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let prepared = job.prepare(&[source.to_string_lossy().into()], &cancel);
        let mut cleanup = ImportCleanup::default();
        cleanup.defer_move_surveys(cancel.clone(), || {});
        let report = commit_batch(&mut s, &job.opts, job.now(), prepared, &mut cleanup).unwrap();
        assert_eq!(report.imported.len(), 1, "{report:?}");
        assert!(source.is_file());
        match action {
            "undo" => {
                s.execute("edit.undo", &json!({})).unwrap();
            }
            "cancel" => cancel.store(true, Ordering::Relaxed),
            "switch" => s = session(),
            _ => {}
        }
        let result = poll_move_completion(&mut s, &mut cleanup);
        if action == "finish" {
            assert_eq!(result.moved.len(), 1, "{result:?}");
            assert!(result.kept.is_empty() && !source.exists(), "{result:?}");
        } else {
            assert_eq!(result.kept.len(), 1, "{result:?}");
            assert!(result.moved.is_empty() && source.is_file(), "{result:?}");
        }
        let _ = std::fs::remove_dir_all(base);
    }
}

#[test]
fn a_transfer_refuses_to_catalogue_a_destination_claimed_after_preparation() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let base = temp_dir("transfer-claimed-destination");
    let dest = base.join("out");
    let source = dest.join("inbox/a.png");
    write_png(&source, 1);
    let mut s = session();
    let opts =
        ImportOptions { mode: ImportMode::Move, destination: Some(dest.to_string_lossy().into()), organize: Organize::Flat, ..Default::default() };
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let prepared = job.prepare(&[source.to_string_lossy().into()], &cancel);
    let placed = dest.join("a.png");
    s.execute("library.import", &json!({"paths":[placed]})).unwrap();
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert!(report.imported.is_empty(), "{report:?}");
    assert!(source.is_file() && placed.is_file());
    assert_eq!(photo_paths(&s), [placed.to_string_lossy().to_string()]);
    let _ = std::fs::remove_dir_all(base);
}

/// A file an earlier batch of the job added or moved there is the library's: a later batch doesn't
/// move it, also when it is named by another spelling.
#[test]
fn a_move_leaves_a_file_an_earlier_batch_stored() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for (tag, first) in [("batch-added", "out/Shot-1.png"), ("batch-moved", "card/x.png")] {
        let base = temp_dir(tag);
        let dest = base.join("out");
        std::fs::create_dir_all(dest.join("sub")).unwrap();
        let first = base.join(first);
        write_png(&first, 1);
        let mut s = session();
        let opts = ImportOptions {
            mode: ImportMode::Move,
            destination: Some(dest.to_string_lossy().to_string()),
            organize: Organize::Flat,
            rename: Some("Shot-{seq}".into()),
            ..Default::default()
        };
        let mut job = ImportJob::new(&mut s, opts).unwrap();
        let prepared = job.prepare(&[first.to_string_lossy().to_string()], &cancel);
        commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        let stored = dest.join("Shot-1.png");
        write_png(&stored, 5);
        let alias = dest.join("sub").join("..").join("Shot-1.png");
        let prepared = job.prepare(&[alias.to_string_lossy().to_string()], &cancel);
        let r = serde_json::to_value(commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap()).unwrap();
        assert_eq!(len(&r, "moved"), 0, "{tag}: {r}");
        assert!(stored.is_file(), "{tag}: {r}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A stem-named sidecar shared with a photo that isn't moved is copied along but stays beside
/// that photo.
#[test]
fn a_shared_sidecar_stays_with_the_photo_left_behind() {
    let base = temp_dir("shared");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("x.png"), 1);
    std::fs::write(card.join("x.tif"), "the other half (not imported)").unwrap();
    std::fs::write(card.join("x.xmp"), xmp(2)).unwrap();
    let mut s = session();
    let r = import_move(&mut s, &[&card.join("x.png")], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(files_under(&dest), ["x.png", "x.xmp"]);
    assert_eq!(files_under(&card), ["x.tif", "x.xmp"]);
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("x.tif"), "{r}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #4713 for Import → Move: a JPEG and a PNG of one name, renamed apart by the move, don't
/// both take the shared stem sidecar. Only the file that owns it (the one that read it) gets it
/// under its new name; the other is not handed a copy of a packet that isn't its own.
#[test]
fn a_renamed_move_gives_the_stem_sidecar_only_to_its_owner() {
    let base = temp_dir("stem-owner");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("x.png"), 1);
    let img = lightcraft_raster::Rgba8 { width: 16, height: 16, data: vec![[90, 120, 150, 255]; 256] };
    let jpeg = lightcraft_codecs::encode_jpeg(
        &lightcraft_codecs::EncodeImage::rgba8(&img),
        90,
        lightcraft_codecs::ChromaSubsampling::S444,
        &lightcraft_codecs::EncodeMeta::default(),
    )
    .unwrap();
    std::fs::write(card.join("x.jpg"), jpeg).unwrap();
    std::fs::write(card.join("x.xmp"), xmp(2)).unwrap();
    let mut s = session();
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat", "rename": "{seq:4}"}));
    assert_eq!(len(&r, "moved"), 2, "{r}");
    let files = files_under(&dest);
    let sidecars: Vec<&String> = files.iter().filter(|f| f.ends_with(".xmp")).collect();
    assert_eq!(sidecars.len(), 1, "one photo owns x.xmp: {files:?}");
    let rated: Vec<String> = s.catalog.photos().filter(|p| p.rating == 2).map(|p| p.file_name.clone()).collect();
    assert_eq!(rated.len(), 1, "{rated:?}");
    let owner_stem = rated[0].rsplit_once('.').map_or(rated[0].as_str(), |(stem, _)| stem);
    assert_eq!(sidecars[0].as_str(), format!("{owner_stem}.xmp"), "the sidecar went with the photo that read it: {files:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Into the open library's Originals/ (default destination): the records are saved before the
/// sources go, and are there after reopening. Move needs somewhere to go and never browses.
#[test]
fn move_into_the_library_is_saved_before_sources_go() {
    let base = temp_dir("lib");
    let (card, lib) = (base.join("card"), base.join("lib"));
    write_png(&card.join("a.png"), 1);
    let mut s = session();
    let p = json!({"paths": [card.to_string_lossy()], "mode": "move"});
    assert!(s.execute("library.import", &p).is_err(), "no destination, no library");
    let browse = json!({"paths": [card.to_string_lossy()], "mode": "move", "local": true, "destination": base.join("x").to_string_lossy()});
    assert!(s.execute("library.import", &browse).is_err(), "browsing never moves");
    assert!(card.join("a.png").is_file());
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &p).unwrap();
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert!(!card.join("a.png").exists());
    let want = lib.join("Originals").join("2026").join("2026-01-14").join("a.png");
    assert!(want.is_file());
    drop(s);
    let mut again = Session::new().with_fs();
    again.open_library(&lib, false).unwrap();
    assert_eq!(photo_paths(&again), [want.to_string_lossy()]);
    let _ = std::fs::remove_dir_all(&base);
}

/// Timing for issue #134 (not a pass/fail test): `cargo test -p lightcraft-engine --release
/// write_policy_timing -- --ignored --nocapture`. Writes N export-sized files durably (temp +
/// sync + rename) and atomically only, and copies N files verified byte for byte and against the
/// probe hash, alternating so a loaded machine affects both alike. `LIGHTCRAFT_BENCH_DIR` puts
/// the files on another volume (a USB drive or a NAS is where the difference shows).
#[test]
#[ignore]
fn write_policy_timing() {
    use crate::import_move::copy_verified;
    use lightcraft_catalog::safe_file::{write_atomic, write_atomic_nosync};
    use std::time::{Duration, Instant};
    let root = std::env::var_os("LIGHTCRAFT_BENCH_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let base = root.join(format!("lc-write-policy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let data = |n: usize, seed: u32| -> Vec<u8> { (0..n as u32).map(|i| (i.wrapping_add(seed).wrapping_mul(2_654_435_761) >> 11) as u8).collect() };
    let (n, size) = (200usize, 300 << 10);
    let (mut synced, mut unsynced) = (Duration::ZERO, Duration::ZERO);
    for i in 0..n {
        let b = data(size, i as u32);
        let t = Instant::now();
        write_atomic(&base.join(format!("sync-{i}.jpg")), &b).unwrap();
        synced += t.elapsed();
        let t = Instant::now();
        write_atomic_nosync(&base.join(format!("nosync-{i}.jpg")), &b).unwrap();
        unsynced += t.elapsed();
    }
    println!("export {n} × {} KB: write_atomic (synced) {synced:?}, write_atomic_nosync {unsynced:?}", size >> 10);
    let (n, size) = (40usize, 8 << 20);
    let card = base.join("card");
    std::fs::create_dir_all(&card).unwrap();
    let hashes: Vec<_> = (0..n)
        .map(|i| {
            let b = data(size, 7 * i as u32);
            std::fs::write(card.join(format!("{i}.raw")), &b).unwrap();
            lightcraft_preview::hash_bytes(&b)
        })
        .collect();
    let (mut bytewise, mut hashed) = (Duration::ZERO, Duration::ZERO);
    for (i, h) in hashes.iter().enumerate() {
        let src = card.join(format!("{i}.raw"));
        let t = Instant::now();
        copy_verified(&src, &base.join(format!("bytes-{i}.raw")), None).unwrap();
        bytewise += t.elapsed();
        let t = Instant::now();
        copy_verified(&src, &base.join(format!("hash-{i}.raw")), Some(*h)).unwrap();
        hashed += t.elapsed();
    }
    println!("copy {n} × {} MB: byte compare with the source {bytewise:?}, probe hash {hashed:?}", size >> 20);
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #367: Import → Copy wrote and verified one file after another on one thread. The copies
/// now run side by side, with the names, order, duplicates and reports a one-by-one copy gives:
/// like-named files take -1, -2… in file order (also against a file already there and a literal
/// `IMG_1-1`), and a file with the content of one copied earlier in the batch is its duplicate
/// (also while that copy is still under way).
#[test]
fn copies_run_side_by_side_with_the_same_outcome() {
    let base = temp_dir("parallel-copy");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a/IMG_1.png"), 1);
    write_png(&card.join("a/IMG_2.png"), 2);
    write_png(&card.join("b/IMG_1.png"), 3);
    write_png(&card.join("b/IMG_1-1.png"), 4);
    write_png(&card.join("c/IMG_1.png"), 5);
    for i in 0..8u8 {
        write_png(&card.join(format!("d/p{i}.png")), 10 + i);
    }
    // the content of a file whose copy is still under way
    std::fs::create_dir_all(card.join("e")).unwrap();
    std::fs::copy(card.join("d/p3.png"), card.join("e/dup.png")).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("IMG_2.png"), b"someone else's file").unwrap();

    let mut s = session();
    inject(Fault::Slow);
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    inject(Fault::None);
    let threads: std::collections::HashSet<_> = crate::import_move::copy_threads().into_iter().collect();
    if std::thread::available_parallelism().map_or(1, |n| n.get()) > 1 {
        assert!(threads.len() > 1, "copies ran on {} thread(s)", threads.len());
    }

    assert_eq!(len(&r, "imported"), 13, "{r}");
    assert_eq!(len(&r, "failed"), 0, "{r}");
    assert_eq!(len(&r, "duplicates"), 1, "{r}");
    assert_eq!(r["duplicates"][0]["reason"], "content");
    assert!(r["duplicates"][0]["path"].as_str().unwrap().ends_with("dup.png"), "{r}");
    // the order of a one-by-one copy (files in name order), each verified
    let expect = [
        ("a/IMG_1.png", "IMG_1.png"),
        ("a/IMG_2.png", "IMG_2-1.png"),
        ("b/IMG_1-1.png", "IMG_1-1.png"),
        ("b/IMG_1.png", "IMG_1-2.png"),
        ("c/IMG_1.png", "IMG_1-3.png"),
    ];
    for (src, dst) in expect {
        assert_eq!(std::fs::read(dest.join(dst)).unwrap(), std::fs::read(card.join(src)).unwrap(), "{src} → {dst}");
    }
    for i in 0..8 {
        assert_eq!(std::fs::read(dest.join(format!("p{i}.png"))).unwrap(), std::fs::read(card.join(format!("d/p{i}.png"))).unwrap());
    }
    assert_eq!(std::fs::read(dest.join("IMG_2.png")).unwrap(), b"someone else's file");
    assert_eq!(files_under(&dest).len(), 14, "{:?}", files_under(&dest));
    // the duplicate names the photo copied from the same content (d/p3); ids follow the file order
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
    assert_eq!(r["duplicates"][0]["existing"], ids[8], "{r}");
    let first = s.catalog.photo(lightcraft_catalog::PhotoId(ids[0])).unwrap();
    assert_eq!(first.file_name, "IMG_1.png");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn finish_keeps_the_original_when_the_copy_changed_to_the_same_length() {
    use crate::import_move::{finish, place};
    let base = temp_dir("finish-recheck");
    let (src, dest) = (base.join("card/IMG_1.jpg"), base.join("dest"));
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, b"original bytes").unwrap();
    inject(Fault::NoLink);
    let placed = place(&src, &dest, "IMG_1.jpg", true, &|_| false).unwrap();
    // unchanged copy: the original goes
    assert!(finish(&placed).is_ok());
    assert!(!src.exists());
    // a copy replaced by other bytes of the same length: the original stays
    std::fs::write(&src, b"original bytes").unwrap();
    let placed = place(&src, &dest, "IMG_1.jpg", true, &|_| false).unwrap();
    std::fs::write(&placed.dst, b"different byte").unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"original bytes");
    // an original edited meanwhile to other bytes of the same length: it stays too
    let placed = place(&src, &dest, "IMG_1.jpg", true, &|_| false).unwrap();
    std::fs::write(&src, b"edited  bytes!").unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"edited  bytes!");
    inject(Fault::None);
    let _ = std::fs::remove_dir_all(&base);
}

/// A backup copy (the `backup` param) mirrors the destination: the same folders and names the
/// import gave the main copies — the folder template, the rename template and its numbers, and the
/// `-1` a taken name got — not a folder of its own, and a Move's sidecars come along.
#[test]
fn a_backup_copy_mirrors_the_destination() {
    let base = temp_dir("backup-mirror");
    let (card, dest, backup) = (base.join("card"), base.join("Photos"), base.join("Backup"));
    write_png(&card.join("a.png"), 1);
    write_png(&card.join("b.png"), 2);
    // someone else's file holds the first name in the destination: the copy is numbered, and so is its backup
    let taken = dest.join("2026/20260114/20260114_001.png");
    std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
    std::fs::write(&taken, b"someone else's file").unwrap();
    let mut s = session();
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "backup": backup.to_string_lossy(),
                    "organize": "{date:%Y}/{date:%Y%m%d}", "rename": "{date:%Y%m%d}_{seq:3}"}),
        )
        .unwrap();
    assert_eq!(len(&r, "imported"), 2, "{r}");
    assert_eq!(len(&r, "backups"), 2, "{r}");
    assert_eq!(len(&r, "backupFailed"), 0, "{r}");
    let copies: Vec<String> = files_under(&dest).into_iter().filter(|f| *f != "2026/20260114/20260114_001.png").collect();
    assert_eq!(copies.len(), 2);
    assert!(copies.iter().any(|f| f.ends_with("_001-1.png")), "the taken name was numbered: {copies:?}");
    assert_eq!(files_under(&backup), copies, "the same folders and names as the main copies");
    for f in &copies {
        assert_eq!(std::fs::read(backup.join(f)).unwrap(), std::fs::read(dest.join(f)).unwrap(), "{f}");
    }
    // the library uses the main copies, never the backup
    assert!(photo_paths(&s).iter().all(|p| Path::new(p).starts_with(&dest)), "{:?}", photo_paths(&s));

    // Move: the sidecar beside the moved photo is backed up beside its backup
    let (card2, dest2, backup2) = (base.join("card2"), base.join("Photos2"), base.join("Backup2"));
    write_png(&card2.join("c.png"), 3);
    std::fs::write(card2.join("c.xmp"), xmp(4)).unwrap();
    let r = import_move(&mut s, &[&card2], &dest2, json!({"organize": "flat", "backup": backup2.to_string_lossy()}));
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(files_under(&backup2), files_under(&dest2));
    assert_eq!(files_under(&backup2), ["c.png", "c.xmp"]);
    assert_eq!(files_under(&card2), Vec::<String>::new(), "a backed-up move empties the card");
    let _ = std::fs::remove_dir_all(&base);
}

/// A backup copy gets the check the main copy gets: one that comes out different is removed and
/// reported, the photo is still imported, and a Move keeps that photo's original, so the card never
/// loses a photo that has one copy only. A different file already at the backup's place is left
/// alone (and not given another name, which would break the mirror); the same file counts.
#[test]
fn a_bad_backup_copy_is_caught_and_a_move_keeps_its_original() {
    for mode in ["copy", "move"] {
        let base = temp_dir(&format!("backup-bad-{mode}"));
        let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
        write_png(&card.join("a.png"), 5);
        let bytes = std::fs::read(card.join("a.png")).unwrap();
        let mut s = session();
        inject(Fault::CorruptBackup);
        let r = s.execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": mode, "destination": dest.to_string_lossy(), "backup": backup.to_string_lossy(), "organize": "flat"}),
        );
        inject(Fault::None);
        let r = r.unwrap();
        assert_eq!(len(&r, "imported"), 1, "{mode}: {r}");
        assert_eq!(len(&r, "backups"), 0, "{mode}: {r}");
        assert_eq!(len(&r, "backupFailed"), 1, "{mode}: {r}");
        assert!(r["backupFailed"][0]["reason"].as_str().unwrap().contains("differs"), "{r}");
        assert_eq!(files_under(&backup), Vec::<String>::new(), "{mode}: no bad backup left");
        assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), bytes, "{mode}: the main copy is good");
        assert_eq!(std::fs::read(card.join("a.png")).unwrap(), bytes, "{mode}: the original stays");
        if mode == "move" {
            assert_eq!(len(&r, "moved"), 0, "{r}");
            assert!(r["kept"][0]["reason"].as_str().unwrap().contains("no backup copy"), "{r}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // a backup folder that is the card itself: the original sits at the backup's place with the same
    // bytes, but it is the file being moved, not a backup of it, so it is kept
    let base = temp_dir("backup-is-source");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 9);
    let mut s = session();
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat", "backup": card.to_string_lossy()}));
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(len(&r, "backups"), 0, "{r}");
    assert!(r["backupFailed"][0]["reason"].as_str().unwrap().contains("the file being imported"), "{r}");
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert!(card.join("a.png").is_file(), "the original stays: {r}");
    let _ = std::fs::remove_dir_all(&base);

    let base = temp_dir("backup-taken");
    let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
    write_png(&card.join("a.png"), 6);
    write_png(&card.join("b.png"), 7);
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(backup.join("a.png"), b"another file").unwrap();
    std::fs::copy(card.join("b.png"), backup.join("b.png")).unwrap();
    let mut s = session();
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "backup": backup.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    assert_eq!(len(&r, "imported"), 2, "{r}");
    assert_eq!(len(&r, "backups"), 1, "the identical file counts: {r}");
    assert_eq!(len(&r, "backupFailed"), 1, "{r}");
    assert!(r["backupFailed"][0]["reason"].as_str().unwrap().contains("different file"), "{r}");
    assert_eq!(std::fs::read(backup.join("a.png")).unwrap(), b"another file", "left as it was");
    assert_eq!(files_under(&backup), ["a.png", "b.png"], "no renamed backup");
    let _ = std::fs::remove_dir_all(&base);
}

/// A backup folder is refused where it could not be honest: adding in place copies nothing, and a
/// folder that is the destination, or inside it, or holds it, could put the backup on the main
/// copies themselves and count it as made.
#[test]
fn a_backup_folder_that_cannot_be_a_backup_is_refused() {
    let base = temp_dir("backup-refused");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 8);
    let mut s = session();
    let run = |s: &mut Session, mode: &str, backup: &Path| {
        s.execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": mode, "destination": dest.to_string_lossy(), "backup": backup.to_string_lossy()}),
        )
    };
    assert!(run(&mut s, "add", &base.join("bk")).is_err());
    // (the last one goes through a folder that doesn't exist yet and back out of it, into the destination)
    for b in [dest.clone(), dest.join("bk"), base.clone(), base.join("not-yet").join("..").join("out").join("bk")] {
        let e = run(&mut s, "copy", &b).unwrap_err().to_string();
        assert!(e.contains("outside the destination"), "{}: {e}", b.display());
    }
    assert_eq!(s.catalog.len(), 0);
    assert_eq!(files_under(&card), ["a.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A backup folder inside the destination is refused however the two are spelled: here the
/// destination's first folder doesn't exist, and the backup reaches it through folders that do and
/// back out with `..`. On Windows the two then resolved to different forms of the drive (`C:\` and
/// `\?\C:\`) and passed as separate; letter case doesn't tell Windows folders apart either.
#[test]
fn a_backup_inside_a_destination_that_does_not_exist_yet_is_refused() {
    use crate::import::{ImportMode, backup_folder_error};
    let tmp = std::env::temp_dir();
    let top = tmp.ancestors().last().unwrap().to_path_buf();
    let absent = format!("lc-not-there-{}", std::process::id());
    let dest = top.join(&absent).join("out");
    assert!(!top.join(&absent).exists());
    let up = tmp.components().count();
    let backup = (0..up).fold(tmp.clone(), |p, _| p.join("..")).join(&absent).join("out").join("bk");
    assert!(backup_folder_error(ImportMode::Copy, true, Some(&dest), &backup).is_some(), "{}", backup.display());
    // the same folder in other letter case: the same folder on Windows, another one elsewhere
    let shouted = top.join(absent.to_uppercase()).join("OUT").join("bk");
    assert_eq!(backup_folder_error(ImportMode::Copy, true, Some(&dest), &shouted).is_some(), cfg!(windows), "{}", shouted.display());
    // a folder beside the destination is still a backup folder, also when it is named through it
    assert!(backup_folder_error(ImportMode::Copy, true, Some(&dest), &top.join(&absent).join("bk")).is_none());
    let beside = dest.join("..").join("bk");
    assert!(backup_folder_error(ImportMode::Copy, true, Some(&dest), &beside).is_none(), "{}", beside.display());
}

/// A Move looks at the backup again before it removes the original: a backup made with the copy
/// and gone by the time the library is saved (a backup drive unplugged meanwhile) keeps the
/// original, as a backup that failed does.
#[test]
fn a_move_keeps_the_original_when_its_backup_is_gone_before_the_end() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let base = temp_dir("backup-gone");
    let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
    write_png(&card.join("a.png"), 11);
    let mut s = session();
    let opts = ImportOptions {
        mode: ImportMode::Move,
        destination: Some(dest.to_string_lossy().to_string()),
        backup: Some(backup.to_string_lossy().to_string()),
        organize: Organize::Flat,
        ..Default::default()
    };
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let prepared = job.prepare(&[card.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
    assert!(backup.join("a.png").is_file(), "the backup was made with the copy");
    std::fs::remove_file(backup.join("a.png")).unwrap();
    let r = serde_json::to_value(commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap()).unwrap();
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("no backup copy"), "{r}");
    assert!(card.join("a.png").is_file(), "the original stays: {r}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A synchronous Copy prepares the entire card before committing. Its verified outputs
/// must not consume one descriptor each. Limit only the child running this test.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn copy_import_can_exceed_the_descriptor_limit() {
    use rustix::process::{Resource, getrlimit, setrlimit};

    const CHILD: &str = "LIGHTCRAFT_TEST_COPY_DESCRIPTOR_LIMIT";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::import_move::copy_import_can_exceed_the_descriptor_limit", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains(CHILD), "the import child did not run");
        return;
    }
    let mut limit = getrlimit(Resource::Nofile);
    limit.current = Some(limit.current.unwrap_or(64).min(64));
    setrlimit(Resource::Nofile, limit).unwrap();
    let dir = super::TestDir::new("copy-descriptors");
    let card = dir.join("card");
    for i in 0..80 {
        write_png(&card.join(format!("{i}.png")), i);
    }
    let mut s = session();
    let p = json!({"paths":[card],"mode":"copy","destination":dir.join("dest"), "organize":"flat"});
    let r = s.execute("library.import", &p).unwrap();
    assert_eq!(len(&r, "failed"), 0, "{r}");
    assert_eq!(len(&r, "imported"), std::fs::read_dir(card).unwrap().count());
    println!("{CHILD}");
}

/// A rollback removes the files `place` made, and leaves one that another process put at the same path since (the
/// photo or its sidecar), so it never deletes what is not ours.
#[test]
fn a_rollback_leaves_a_file_that_replaced_the_placed_one() {
    let dir = temp_dir("rollback-replaced");
    let (src, dst) = (dir.join("in"), dir.join("out"));
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    std::fs::write(src.join("a.png.xmp"), xmp(3)).unwrap();
    std::fs::write(src.join("b.png.xmp"), xmp(4)).unwrap();
    let untouched = crate::import_move::place(&src.join("a.png"), &dst, "a.png", true, &|_| false).unwrap();
    let replaced = crate::import_move::place(&src.join("b.png"), &dst, "b.png", true, &|_| false).unwrap();
    assert_eq!((untouched.sidecars.len(), replaced.sidecars.len()), (1, 1));
    // another file takes each path of `b.png`: written elsewhere and moved over it, as an editor saves
    for (path, bytes) in [(&replaced.dst, b"other photo".to_vec()), (&replaced.sidecars[0].dst, b"other sidecar".to_vec())] {
        let tmp = dir.join("tmp");
        std::fs::write(&tmp, &bytes).unwrap();
        std::fs::rename(&tmp, path).unwrap();
    }
    crate::import_move::rollback(&untouched);
    crate::import_move::rollback(&replaced);
    assert!(!untouched.dst.exists() && !untouched.sidecars[0].dst.exists(), "what was placed is removed");
    assert_eq!(std::fs::read(&replaced.dst).unwrap(), b"other photo");
    assert_eq!(std::fs::read(&replaced.sidecars[0].dst).unwrap(), b"other sidecar");
    assert!(src.join("b.png").exists(), "the source is never touched");
    let _ = std::fs::remove_dir_all(dir);
}

/// A Fresh Move replaces the deleted record spelled like its source. A live record that spells the
/// same file another way (`./`) still owns it, so the file stays where it is.
#[test]
fn a_fresh_move_leaves_a_file_a_live_record_spells_another_way() {
    let base = temp_dir("fresh-spelling");
    let dest = base.join("out");
    let file = dest.join("inbox/a.png");
    let live = dest.join("inbox").join(".").join("a.png");
    write_png(&file, 1);
    let mut s = session();
    let added = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    s.execute("photo.delete", &json!({"ids": [added["imported"][0].as_u64().unwrap()]})).unwrap();
    write_png(&file, 2);
    s.execute("library.import", &json!({"paths": [live.to_string_lossy()]})).unwrap();
    assert!(photo_paths(&s).contains(&live.to_string_lossy().to_string()));
    // the file has changed since, so no record holds its content
    write_png(&file, 5);
    let r = import_move(&mut s, &[&file], &dest, json!({"organize": "flat", "onDeleted": "fresh"}));
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("library photo"), "{r}");
    assert!(file.is_file(), "{r}");
    assert!(photo_paths(&s).contains(&live.to_string_lossy().to_string()));
    let _ = std::fs::remove_dir_all(&base);
}

/// A library folder that cannot be looked into confirms no use of any source: a Move from elsewhere
/// is still filed and verified, and its source stays for the reason.
#[test]
fn a_move_is_filed_when_a_catalog_folder_cannot_be_checked() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("unchecked-catalog-folder");
        let (card, dest, links) = (base.join("card"), base.join("out"), base.join("links"));
        write_png(&links.join("kept.png"), 3);
        let mut s = session();
        s.execute("library.import", &json!({"paths": [links.join("kept.png").to_string_lossy()]})).unwrap();
        write_png(&card.join("a.png"), 1);
        let old = links.metadata().unwrap().permissions();
        std::fs::set_permissions(&links, std::fs::Permissions::from_mode(0o000)).unwrap();
        // (the super-user ignores permissions: the test then has nothing to check)
        let report = std::fs::read_dir(&links).is_err().then(|| import_move(&mut s, &[&card.join("a.png")], &dest, json!({"organize": "flat"})));
        std::fs::set_permissions(&links, old).unwrap();
        if let Some(r) = report {
            assert_eq!((len(&r, "imported"), len(&r, "moved"), len(&r, "kept")), (1, 0, 1), "{r}");
            assert!(r["kept"][0]["reason"].as_str().unwrap().contains("could not be checked"), "{r}");
            assert_eq!(files_under(&dest), ["a.png"], "the photo is filed in the destination");
            assert!(card.join("a.png").is_file(), "{r}");
            assert!(photo_paths(&s).contains(&dest.join("a.png").to_string_lossy().to_string()));
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// The desktop surveys the library once for the batches it saved, not once per batch: their sources
/// stay until the survey, which still sees what the library gained between the batches.
#[test]
fn move_batches_are_surveyed_together_and_see_what_was_added_between_them() {
    #[cfg(unix)]
    {
        use crate::import::{ImportCleanup, ImportJob, ImportMode, ImportOptions, Organize, commit_batch};
        use std::sync::{Arc, atomic::AtomicBool};
        let base = temp_dir("move-survey-group");
        let (card, dest) = (base.join("card"), base.join("out"));
        let (first, second, other) = (card.join("a.png"), card.join("b.png"), base.join("other.png"));
        write_png(&first, 1);
        write_png(&second, 2);
        let mut s = session();
        let opts = ImportOptions {
            mode: ImportMode::Move,
            destination: Some(dest.to_string_lossy().into()),
            organize: Organize::Flat,
            ..Default::default()
        };
        let mut job = ImportJob::new(&mut s, opts).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut cleanup = ImportCleanup::default();
        cleanup.defer_move_surveys(cancel.clone(), || {});
        cleanup.survey_moves_in_groups();
        let prepared = job.prepare(&[first.to_string_lossy().into()], &cancel);
        let one = commit_batch(&mut s, &job.opts, job.now(), prepared, &mut cleanup).unwrap();
        assert_eq!(one.imported.len(), 1, "{one:?}");
        assert!(first.is_file(), "its source waits for the survey of the group");
        let prepared = job.prepare(&[second.to_string_lossy().into()], &cancel);
        // another writer adds a photo after the first batch, and it comes to name the second source
        write_png(&other, 9);
        s.execute("library.import", &json!({"paths": [other.to_string_lossy()]})).unwrap();
        std::fs::remove_file(&other).unwrap();
        std::os::unix::fs::symlink(&second, &other).unwrap();
        let two = commit_batch(&mut s, &job.opts, job.now(), prepared, &mut cleanup).unwrap();
        assert_eq!(two.imported.len(), 1, "{two:?}");
        assert!(first.is_file() && second.is_file());
        assert!(cleanup.moves_pending());
        let started = cleanup.survey_pending_moves(&mut s);
        assert!(started.kept.is_empty(), "{started:?}");
        let report = poll_move_completion(&mut s, &mut cleanup);
        assert_eq!(report.moved.len(), 1, "{report:?}");
        assert_eq!(report.kept.len(), 1, "{report:?}");
        assert!(report.kept[0].reason.contains("library photo"), "{report:?}");
        assert!(!first.exists() && second.is_file() && other.is_file());
        assert!(!cleanup.moves_pending());
        let _ = std::fs::remove_dir_all(base);
    }
}

/// A file already at its target needs a check of what it holds when the probe gave no content hash
/// (no probe at all, or one that leaves the hash out). The file that goes or changes is still refused.
#[test]
fn a_file_at_its_own_target_is_verified_without_a_probe_hash() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    for (tag, probe) in [("no-probe", false), ("no-hash", true)] {
        for mode in [ImportMode::Copy, ImportMode::Move] {
            let base = temp_dir(&format!("in-place-{tag}-{mode:?}"));
            let dest = base.join("out");
            let file = dest.join("c.png");
            let make = || {
                let mut s = if probe { session() } else { Session::new() };
                s.clock = Box::new(|| CLOCK.to_string());
                if let Some(real) = s.media.file_probe.clone() {
                    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
                        let mut info = real(path)?;
                        info.content_hash = None;
                        Ok(info)
                    }));
                }
                s
            };
            let opts = || ImportOptions { mode, destination: Some(dest.to_string_lossy().into()), organize: Organize::Flat, ..Default::default() };
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let run = |gone: Option<fn(&Path)>| {
                write_png(&file, 3);
                let mut s = make();
                let mut job = ImportJob::new(&mut s, opts()).unwrap();
                let prepared = job.prepare(&[file.to_string_lossy().into()], &cancel);
                if let Some(change) = gone {
                    change(&file);
                }
                commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap()
            };
            let report = run(None);
            assert_eq!((report.imported.len(), report.failed.len()), (1, 0), "{tag} {mode:?}: {report:?}");
            assert!(file.is_file());
            let report = run(Some(|path| std::fs::remove_file(path).unwrap()));
            assert_eq!((report.imported.len(), report.failed.len()), (0, 1), "{tag} {mode:?}: {report:?}");
            #[cfg(unix)]
            {
                let report = run(Some(|path| write_png(path, 7)));
                assert_eq!((report.imported.len(), report.failed.len()), (0, 1), "{tag} {mode:?}: {report:?}");
            }
            let _ = std::fs::remove_dir_all(base);
        }
    }
}
