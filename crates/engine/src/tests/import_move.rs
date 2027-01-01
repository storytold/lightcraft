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

/// A taken name gets -1 (never overwritten), its sidecar follows the new name; a file already
/// inside the destination is added where it is, not moved.
#[test]
fn collisions_are_numbered_and_files_in_the_destination_stay() {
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
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(len(&r, "kept"), 1, "{r}");
    assert_eq!(files_under(&dest), ["a-1.png", "a-1.xmp", "a.png", "inbox/c.png"]);
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), theirs);
    assert!(photo_paths(&s).contains(&dest.join("inbox").join("c.png").to_string_lossy().to_string()));
    let _ = std::fs::remove_dir_all(&base);
}

/// CodeRabbit on #1635: a camera's staged file is moved even when the destination holds the temp
/// folder (a home folder on Windows does), so the library's original is never left there for the
/// system to clear.
#[test]
fn a_staged_camera_file_leaves_the_temp_folder() {
    let name = unique("staged");
    let staging = crate::camera_import::staging_dir(&name).unwrap();
    // the destination holds the staging folder: the temp folder itself (under a name of its own)
    let dest = std::env::temp_dir();
    let moved = dest.join(format!("{name}.png"));
    let _cleanup = Cleanup(vec![staging.clone(), moved.clone()]);
    write_png(&staging.join("DCIM/100/a.png"), 1);
    let mut s = session();
    let r = import_move(&mut s, &[&staging.join("DCIM")], &dest, json!({"organize": "flat", "rename": name}));
    assert_eq!((len(&r, "moved"), len(&r, "kept")), (1, 0), "{r}");
    assert!(moved.is_file() && files_under(&staging).is_empty(), "{r}");
    assert_eq!(photo_paths(&s), [moved.to_string_lossy().to_string()]);
}

/// CodeRabbit on #1635: a path that only passes through the staging folder (`…/staging/../x`) is
/// judged by where the file really is: outside staging but inside the destination, it is added
/// where it is, not moved.
#[test]
fn a_path_through_the_staging_folder_is_not_staged() {
    let name = unique("dotdot");
    let staging = crate::camera_import::staging_dir(&name).unwrap();
    let outside = std::env::temp_dir().join(&name);
    let moved_by_mistake = std::env::temp_dir().join(format!("{name}.png"));
    let _cleanup = Cleanup(vec![staging.clone(), outside.clone(), moved_by_mistake]);
    // a file in it makes the staging root exist, so `..` from there resolves
    write_png(&staging.join("keep.png"), 2);
    write_png(&outside.join("a.png"), 1);
    let root = staging.parent().unwrap();
    let through = root.join("..").join(&name).join("a.png");
    let mut s = session();
    let r = import_move(&mut s, &[&through], &std::env::temp_dir(), json!({"organize": "flat", "rename": name}));
    assert_eq!((len(&r, "moved"), len(&r, "kept")), (0, 1), "{r}");
    assert!(outside.join("a.png").is_file(), "{r}");
}

/// A staged file is never added in place: the system clears the temp folder. Copy and Move work.
#[test]
fn a_staged_camera_file_is_not_added_in_place() {
    let name = unique("addstaged");
    let staging = crate::camera_import::staging_dir(&name).unwrap();
    let base = temp_dir("addstaged");
    let _cleanup = Cleanup(vec![staging.clone(), base.clone()]);
    let staged = staging.join("DCIM/100/a.png");
    write_png(&staged, 1);
    write_png(&base.join("card/b.png"), 2);
    let mut s = session();
    let e = s.execute("library.import", &json!({"paths": [staged.to_string_lossy()], "mode": "add"})).unwrap_err();
    assert!(e.to_string().contains(crate::camera_import::ADD_REFUSED), "{e}");
    // found by expanding a folder: reported, and the others are still added
    let opts = crate::import::ImportOptions { mode: crate::import::ImportMode::Add, ..Default::default() };
    let paths = [staging.to_string_lossy().to_string(), base.join("card").to_string_lossy().to_string()];
    let r = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    assert_eq!((r.imported.len(), r.failed.len()), (1, 1), "{r:?}");
    assert_eq!(r.failed[0].1, crate::camera_import::ADD_REFUSED);
    assert_eq!(photo_paths(&s), [base.join("card").join("b.png").to_string_lossy().to_string()]);
    let r = s
        .execute("library.import", &json!({"paths": [staged.to_string_lossy()], "mode": "copy", "destination": base.join("out").to_string_lossy()}))
        .unwrap();
    assert_eq!(len(&r, "imported"), 1, "{r}");
    write_png(&staging.join("DCIM/100/c.png"), 3);
    let r = import_move(&mut s, &[&staging.join("DCIM/100/c.png")], &base.join("out"), json!({}));
    assert_eq!(len(&r, "moved"), 1, "{r}");
}

/// A name no other test or run uses: the process, the time and the tag.
fn unique(tag: &str) -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("lc-move-{tag}-{}-{nanos}", std::process::id())
}

/// Removes its files and folders when the test ends, also when an assertion fails.
struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_dir_all(p);
            let _ = std::fs::remove_file(p);
        }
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

/// `x.jpg`, `x.png` and the `x.xmp` they share, on `card`.
fn write_pair(card: &Path) {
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
}

/// Both photos of a name are moved: the sidecar they share goes with them, and nothing is reported
/// as kept beside a photo that is gone.
#[test]
fn a_pair_moved_together_leaves_no_sidecar_behind() {
    let base = temp_dir("pair-moved");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_pair(&card);
    let mut s = session();
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat", "rename": "{seq:4}"}));
    assert_eq!(len(&r, "moved"), 2, "{r}");
    assert_eq!(files_under(&card), Vec::<String>::new(), "{r}");
    assert_eq!(len(&r, "kept"), 0, "{r}");
    assert_eq!(files_under(&dest).iter().filter(|f| f.ends_with(".xmp")).count(), 1);
    let _ = std::fs::remove_dir_all(&base);
}

/// One photo of a pair can't be removed (its backup is gone by the end): the sidecar they share
/// stays beside it, whichever of the two it is.
#[test]
fn a_shared_sidecar_stays_when_one_of_the_pair_is_kept() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    for stays in ["x.jpg", "x.png"] {
        let base = temp_dir(&format!("pair-kept-{}", &stays[2..]));
        let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
        write_pair(&card);
        let packet = std::fs::read(card.join("x.xmp")).unwrap();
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
        std::fs::remove_file(backup.join(stays)).unwrap();
        let r = serde_json::to_value(commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap()).unwrap();
        assert_eq!(len(&r, "moved"), 1, "{stays}: {r}");
        assert_eq!(files_under(&card), [stays, "x.xmp"], "{stays}: {r}");
        assert_eq!(std::fs::read(card.join("x.xmp")).unwrap(), packet, "{stays}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A sidecar whose copy at the destination is no longer the same stays at the source, though its
/// photo moved.
#[test]
fn a_sidecar_whose_copy_changed_stays_at_the_source() {
    use crate::import_move::{finish, finish_sidecars, place};
    let base = temp_dir("sidecar-recheck");
    let (card, dest) = (base.join("card"), base.join("dest"));
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(card.join("x.jpg"), b"photo bytes").unwrap();
    std::fs::write(card.join("x.xmp"), xmp(2)).unwrap();
    let placed = place(&card.join("x.jpg"), &dest, "x.jpg", true).unwrap();
    // (removed first: a hard link would change the source with it)
    std::fs::remove_file(dest.join("x.xmp")).unwrap();
    std::fs::write(dest.join("x.xmp"), xmp(4)).unwrap();
    assert!(finish(&placed).is_ok());
    assert_eq!(finish_sidecars(&placed, None).len(), 1);
    assert_eq!(files_under(&card), ["x.xmp"]);
    assert_eq!(std::fs::read_to_string(card.join("x.xmp")).unwrap(), xmp(2));
    let _ = std::fs::remove_dir_all(&base);
}

/// A sidecar whose backup is gone or changed by the time it would be removed stays at the source,
/// though the backup was there when its photo was removed.
#[test]
fn a_sidecar_whose_backup_is_gone_stays_at_the_source() {
    use crate::import_move::{backup_intact, finish, finish_sidecars, place};
    for (name, now) in [("gone", None), ("changed", Some(xmp(4))), ("intact", Some(xmp(2)))] {
        let base = temp_dir(&format!("sidecar-backup-{name}"));
        let (card, dest, backup) = (base.join("card"), base.join("dest"), base.join("bk"));
        for dir in [&card, &backup] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("x.jpg"), b"photo bytes").unwrap();
            std::fs::write(dir.join("x.xmp"), xmp(2)).unwrap();
        }
        let placed = place(&card.join("x.jpg"), &dest, "x.jpg", true).unwrap();
        backup_intact(&placed, &backup.join("x.jpg")).unwrap();
        finish(&placed).unwrap();
        std::fs::remove_file(backup.join("x.xmp")).unwrap();
        if let Some(text) = now {
            std::fs::write(backup.join("x.xmp"), text).unwrap();
        }
        let kept = finish_sidecars(&placed, Some(&backup.join("x.jpg")));
        let stays = name != "intact";
        assert_eq!(kept.len(), usize::from(stays), "{name}: {kept:?}");
        assert_eq!(card.join("x.xmp").exists(), stays, "{name}");
        let _ = std::fs::remove_dir_all(&base);
    }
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
    let placed = place(&src, &dest, "IMG_1.jpg", true).unwrap();
    // unchanged copy: the original goes
    assert!(finish(&placed).is_ok());
    assert!(!src.exists());
    // a copy replaced by other bytes of the same length: the original stays
    std::fs::write(&src, b"original bytes").unwrap();
    let placed = place(&src, &dest, "IMG_1.jpg", true).unwrap();
    std::fs::write(&placed.dst, b"different byte").unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"original bytes");
    // an original edited meanwhile to other bytes of the same length: it stays too
    let placed = place(&src, &dest, "IMG_1.jpg", true).unwrap();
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

/// An abandoned import removes the copies and backups it made, never an identical backup that was
/// already in the backup folder.
#[test]
fn an_abandoned_import_keeps_a_preexisting_backup() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize};
    let base = temp_dir("backup-abandoned");
    let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
    for (name, seed) in [("a.png", 1), ("b.png", 2)] {
        write_png(&card.join(name), seed);
    }
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::copy(card.join("a.png"), backup.join("a.png")).unwrap();
    let mut s = session();
    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dest.to_string_lossy().to_string()),
        backup: Some(backup.to_string_lossy().to_string()),
        organize: Organize::Flat,
        ..Default::default()
    };
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let prepared = job.prepare(&[card.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
    assert!(dest.join("a.png").is_file() && dest.join("b.png").is_file(), "both copies were made");
    assert!(backup.join("b.png").is_file(), "the missing backup was made");
    prepared.discard_uncommitted(&mut s);
    s.finish_import_cleanup();
    assert!(!dest.join("a.png").exists() && !dest.join("b.png").exists(), "the copies are removed");
    assert!(backup.join("a.png").is_file(), "the backup that was already there stays");
    assert!(!backup.join("b.png").exists(), "the backup this import made is removed");
    assert!(card.join("a.png").is_file() && card.join("b.png").is_file(), "the sources are untouched");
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
    let untouched = crate::import_move::place(&src.join("a.png"), &dst, "a.png", true).unwrap();
    let replaced = crate::import_move::place(&src.join("b.png"), &dst, "b.png", true).unwrap();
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

/// A program that overwrites the placed file in place keeps its inode: the rollback tells it by its size and
/// modification time too, and leaves it.
#[test]
fn a_rollback_leaves_a_file_overwritten_in_place() {
    let dir = temp_dir("rollback-overwritten");
    let (src, dst) = (dir.join("in"), dir.join("out"));
    write_png(&src.join("a.png"), 1);
    let placed = crate::import_move::place(&src.join("a.png"), &dst, "a.png", true).unwrap();
    // (`fs::write` truncates the file and writes into the same inode)
    std::fs::write(&placed.dst, b"newer content from another program").unwrap();
    crate::import_move::rollback(&placed);
    assert_eq!(std::fs::read(&placed.dst).unwrap(), b"newer content from another program");
    let _ = std::fs::remove_dir_all(dir);
}

/// A program that writes as many bytes into a file the import made and sets its modification time back leaves the inode,
/// the size and the time as they were: the undo of a Move and of a Copy tell it by its content, leave it and say so.
#[test]
fn an_undo_leaves_an_overwrite_of_equal_length_and_time() {
    use crate::import_move::{Written, place, remove_written, rollback};
    let dir = temp_dir("rollback-same-stamp");
    let (src, dst) = (dir.join("in"), dir.join("out"));
    write_png(&src.join("a.png"), 1);
    std::fs::write(src.join("a.png.xmp"), xmp(3)).unwrap();
    // (a copy, as across volumes: writing into a hard link writes into the source too)
    inject(Fault::NoLink);
    let placed = place(&src.join("a.png"), &dst, "a.png", true).unwrap();
    inject(Fault::None);
    let copied = dir.join("copied.png");
    std::fs::copy(src.join("a.png"), &copied).unwrap();
    let written = [Written::copy_of(&src.join("a.png"), &copied, None).unwrap()];
    let overwrite = |path: &Path| {
        let m = std::fs::metadata(path).unwrap();
        let theirs = vec![b'x'; m.len() as usize];
        std::fs::write(path, &theirs).unwrap();
        std::fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(m.modified().unwrap()).unwrap();
        assert_eq!(crate::import_move::FileId::of(path).as_ref(), if path == copied { Some(&written[0].made) } else { placed_id(&placed, path) });
        theirs
    };
    let paths = [placed.sidecars[0].dst.clone(), placed.dst.clone(), copied.clone()];
    let theirs: Vec<Vec<u8>> = paths.iter().map(|p| overwrite(p)).collect();
    assert_eq!(rollback(&placed), paths[..2]);
    assert_eq!(remove_written(&written), paths[2..]);
    for (path, bytes) in paths.iter().zip(&theirs) {
        assert!(std::fs::read(path).is_ok_and(|b| b == *bytes), "{}", path.display());
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The identity `placed` has for the file at `path`.
fn placed_id<'a>(placed: &'a crate::import_move::Placed, path: &Path) -> Option<&'a crate::import_move::FileId> {
    if path == placed.dst { placed.made.as_ref() } else { placed.sidecars.iter().find(|s| s.dst == path)?.made.as_ref() }
}

/// When the source went away after the photo was placed, the placed file is the only one left: the undo keeps it, as a hard
/// link and as a copy.
#[test]
fn a_rollback_keeps_the_last_copy_of_a_photo() {
    for fault in [Fault::None, Fault::NoLink] {
        let dir = temp_dir("rollback-last-copy");
        let src = dir.join("a.png");
        write_png(&src, 1);
        inject(fault);
        let placed = crate::import_move::place(&src, &dir.join("out"), "a.png", true).unwrap();
        inject(Fault::None);
        std::fs::remove_file(&src).unwrap();
        assert_eq!(crate::import_move::rollback(&placed), std::slice::from_ref(&placed.dst), "{fault:?}");
        assert!(placed.dst.is_file(), "{fault:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Another program removes or replaces the original after it was compared with the file made from it, while the undo still
/// has it open: that file may be the last one with the photo's bytes, so it stays and is told. This holds for a Move by
/// link and by copy, its sidecar, and what a Copy wrote.
#[test]
fn an_undo_keeps_a_file_whose_original_went_away_while_they_were_compared() {
    use crate::import_move::{COMPARED, Written, place, remove_written, rollback};
    let remove = |original: &Path| std::fs::remove_file(original).unwrap();
    let replace = |original: &Path| {
        let tmp = original.with_extension("tmp");
        std::fs::write(&tmp, b"another photo").unwrap();
        std::fs::rename(&tmp, original).unwrap();
    };
    let changes: [(&str, Option<fn(&Path)>); 3] = [("untouched", None), ("removed", Some(remove)), ("replaced", Some(replace))];
    for fault in [Fault::None, Fault::NoLink] {
        for (what, change) in changes {
            let dir = temp_dir(&format!("undo-race-{what}"));
            let src = dir.join("in").join("a.png");
            write_png(&src, 1);
            std::fs::write(dir.join("in").join("a.png.xmp"), xmp(3)).unwrap();
            inject(fault);
            let placed = place(&src, &dir.join("out"), "a.png", true).unwrap();
            inject(Fault::None);
            let other = dir.join("in").join("b.png");
            write_png(&other, 2);
            let copied = dir.join("copied.png");
            std::fs::copy(&other, &copied).unwrap();
            let written = [Written::copy_of(&other, &copied, None).unwrap()];
            let files = [placed.sidecars[0].dst.clone(), placed.dst.clone(), copied];
            let before: Vec<Vec<u8>> = files.iter().map(|p| std::fs::read(p).unwrap()).collect();

            COMPARED.set(change.map(|change| Box::new(change) as Box<dyn FnMut(&Path)>));
            let mut left = rollback(&placed);
            left.extend(remove_written(&written));
            COMPARED.set(None);
            if change.is_none() {
                assert!(left.is_empty() && files.iter().all(|p| !p.exists()), "{fault:?}: {left:?}");
            } else {
                assert_eq!(left, files, "{fault:?} {what}");
                for (path, bytes) in files.iter().zip(&before) {
                    assert!(std::fs::read(path).is_ok_and(|b| b == *bytes), "{fault:?} {what}: {}", path.display());
                }
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// The copy of a temporary download that is gone is removed, but not a file another program put in its place while the copy
/// was read.
#[test]
fn a_file_put_in_place_of_a_dropped_copy_while_it_was_read_stays() {
    use crate::import_move::{COMPARED, Written, remove_written};
    let replace = |copy: &Path| {
        let tmp = copy.with_extension("tmp");
        std::fs::write(&tmp, b"someone else's photo").unwrap();
        std::fs::rename(&tmp, copy).unwrap();
    };
    for replaced in [false, true] {
        let dir = temp_dir(&format!("orphan-race-{replaced}"));
        let (download, copy) = (dir.join("download.png"), dir.join("copy.png"));
        write_png(&download, 1);
        std::fs::copy(&download, &copy).unwrap();
        let written = [Written::copy_of(&download, &copy, None).unwrap().with_temporary_original(true)];
        std::fs::remove_file(&download).unwrap();

        COMPARED.set(replaced.then(|| Box::new(replace) as Box<dyn FnMut(&Path)>));
        let left = remove_written(&written);
        COMPARED.set(None);
        if replaced {
            assert_eq!(left, std::slice::from_ref(&copy), "it is told as left behind");
            assert_eq!(std::fs::read(&copy).unwrap(), b"someone else's photo");
        } else {
            assert!(left.is_empty() && !copy.exists(), "{left:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// What a Move placed for a photo that is not added, a duplicate or one of a batch whose commit failed, is read and taken back
/// by the cleanup job, not by the commit, which runs on the UI thread. A file the library uses by then stays.
#[test]
fn the_cleanup_takes_back_what_a_move_placed_for_photos_not_added() {
    use crate::import::{ImportCleanup, ImportJob, ImportMode, ImportOptions, Organize, commit_batch};
    use lightcraft_catalog::{Op, Photo};
    for case in ["duplicate", "failed commit", "in use"] {
        let base = temp_dir(&format!("cleanup-{}", case.replace(' ', "-")));
        let (card, dest) = (base.join("card"), base.join("out"));
        let paths = ["one.png", "two.png"].map(|n| card.join(n));
        paths.iter().for_each(|p| write_png(p, 40));
        let mut s = Session::new().with_fs();
        let opts = ImportOptions {
            mode: ImportMode::Move,
            destination: Some(dest.to_string_lossy().to_string()),
            organize: Organize::Flat,
            ..Default::default()
        };
        let mut cleanup = ImportCleanup::default();
        inject(Fault::NoLink);
        // (two jobs: neither knows the other's photo has the same content)
        let batches = paths.each_ref().map(|p| {
            let mut job = ImportJob::new(&mut s, opts.clone()).unwrap();
            job.prepare(&[p.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false))
        });
        inject(Fault::None);
        let [mut first, second] = batches;
        let placed = dest.join("two.png");
        let now = "2026-01-01T00:00:00";
        if case == "failed commit" {
            // (another cleanup holds the catalog: the commit is refused)
            let identity = s.cleanup_identity.clone();
            let _weak = std::sync::Arc::downgrade(&identity);
            let (tx, _rx) = std::sync::mpsc::channel();
            s.cleanup_changes.push(tx);
            let _held = identity.lock().unwrap();
            assert!(commit_batch(&mut s, &opts, now, second, &mut cleanup).is_err());
        } else {
            first.absorb(second);
            let report = commit_batch(&mut s, &opts, now, first, &mut cleanup).unwrap();
            assert_eq!((report.moved.len(), report.duplicates.len()), (1, 1), "{case}");
        }
        assert!(placed.is_file(), "{case}: the commit leaves the file to the cleanup");
        let job = cleanup.job(&mut s).unwrap();
        if case == "in use" {
            let source = lightcraft_catalog::Source::File { path: placed.to_string_lossy().into() };
            let p = Photo::new(s.catalog.alloc_photo_id(), source, "two.png", "PNG", 1, 1, "");
            s.commit("Import", Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let left = std::thread::spawn(job).join().unwrap();
        assert!(left.is_empty(), "{case}: {left:?}");
        assert_eq!(placed.exists(), case == "in use", "{case}");
        assert!(paths[1].is_file(), "{case}: the original stays");
        let _ = std::fs::remove_dir_all(base);
    }
}

/// A Copy with a backup, cancelled after its original changed: both files may be the last ones with the photo's bytes, so they
/// stay and are reported. The original may be gone, hold other bytes (also of the same length and time) or be a link to one
/// of the copies. An original that was rewritten with the same bytes is no reason to keep them.
#[test]
fn a_cancelled_copy_keeps_its_files_unless_the_original_holds_the_same_bytes() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize, commit_prepared};
    let auto = lightcraft_develop::Preset {
        id: "user.0.auto".into(),
        name: "Auto".into(),
        group: "User Presets".into(),
        settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
        favorite: false,
        builtin: false,
    };
    let left_after = |tag: &str, mode: ImportMode, change: &dyn Fn(&Path, &Path)| {
        let base = temp_dir(&format!("cancel-original-{tag}"));
        let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
        let src = card.join("one.png");
        write_png(&src, 40);
        let bytes = std::fs::read(&src).unwrap();
        std::fs::write(card.join("one.png.xmp"), xmp(3)).unwrap();
        let mut s = Session::new().with_fs();
        let opts = ImportOptions {
            mode,
            destination: Some(dest.to_string_lossy().to_string()),
            backup: Some(backup.to_string_lossy().to_string()),
            organize: Organize::Flat,
            preset: Some(auto.clone()),
            ..Default::default()
        };
        let mut job = ImportJob::new(&mut s, opts).unwrap();
        // (a Move by copy, as across volumes: writing into a hard link writes into the placed file too)
        inject(Fault::NoLink);
        let mut prepared = job.prepare(&[src.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        inject(Fault::None);
        prepared.forget_auto_reads();
        change(&src, &backup.join("one.png"));
        assert!(prepared.read_autos(&job, &std::sync::atomic::AtomicBool::new(true)), "{tag}: the reads were not made");
        let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        assert!(report.imported.is_empty() && report.failed.is_empty(), "{tag}: {:?}", report.failed);
        let kept: Vec<_> = report.kept.iter().map(|k| Path::new(&k.path).to_path_buf()).collect();
        let left = [dest.join("one.png"), backup.join("one.png")].map(|f| {
            let there = std::fs::read(&f).is_ok_and(|b| b == bytes);
            assert_eq!(there, kept.contains(&f), "{tag}: {} is reported when it stays: {kept:?}", f.display());
            there
        });
        let _ = std::fs::remove_dir_all(base);
        left
    };
    for mode in [ImportMode::Copy, ImportMode::Move] {
        assert_eq!(left_after("untouched", mode, &|_, _| {}), [false; 2], "{mode:?}");
        assert_eq!(left_after("gone", mode, &|src, _| std::fs::remove_file(src).unwrap()), [true; 2], "{mode:?}");
        assert_eq!(left_after("replaced", mode, &|src, _| write_png(src, 200)), [true; 2], "{mode:?}");
        let same_stamp = |src: &Path, _: &Path| {
            let m = std::fs::metadata(src).unwrap();
            std::fs::write(src, vec![b'x'; m.len() as usize]).unwrap();
            std::fs::OpenOptions::new().write(true).open(src).unwrap().set_modified(m.modified().unwrap()).unwrap();
        };
        assert_eq!(left_after("same-stamp", mode, &same_stamp), [true; 2], "{mode:?}");
        let rewritten = |src: &Path, _: &Path| {
            let bytes = std::fs::read(src).unwrap();
            std::fs::remove_file(src).unwrap();
            std::fs::write(src, bytes).unwrap();
        };
        assert_eq!(left_after("rewritten", mode, &rewritten), [false; 2], "{mode:?}");
        #[cfg(unix)]
        {
            let link = |src: &Path, backup: &Path| {
                std::fs::remove_file(src).unwrap();
                std::os::unix::fs::symlink(backup, src).unwrap();
            };
            assert_eq!(left_after("link", mode, &link), [false, true], "{mode:?}: the backup is the one file left");
        }
    }
}

/// A backed-up sidecar has an original of its own: the undo of a Move keeps its backup when only the sidecar changed.
#[test]
fn an_undo_checks_each_file_against_its_own_original() {
    use crate::import_move::{Original, Written, remove_written};
    let dir = temp_dir("undo-own-original");
    std::fs::create_dir_all(&dir).unwrap();
    let at = |n: &str| dir.join(n);
    for (n, bytes) in [("a.png", "photo"), ("a.xmp", "edits"), ("bk.png", "photo"), ("bk.xmp", "edits"), ("raw.nef", "raw"), ("raw.dng", "dng")] {
        std::fs::write(at(n), bytes).unwrap();
    }
    let raw = |content| Original { path: at("raw.nef"), content, temporary: false };
    let hash = crate::import_move::hash_file(&at("raw.nef")).ok();
    let photo = Written::copy_of(&at("a.png"), &at("bk.png"), None).unwrap();
    let sidecar = Written::copy_of(&at("a.xmp"), &at("bk.xmp"), None).unwrap();
    // (a DNG has other bytes than its raw; without the raw's hash nothing tells that the raw is still the one read)
    let unknown = Written::made_from(&raw(None), &at("raw.dng"), None).unwrap();
    let dng = Written::made_from(&raw(hash), &at("raw.dng"), None).unwrap();
    std::fs::write(at("a.xmp"), "newer").unwrap();
    assert_eq!(remove_written(&[photo, sidecar, unknown]), [at("bk.xmp"), at("raw.dng")]);
    assert!(remove_written(&[dng]).is_empty() && !at("raw.dng").exists());
    let _ = std::fs::remove_dir_all(dir);
}

/// A Move of a symbolic link whose copy was not made does not report it as copied.
#[cfg(unix)]
#[test]
fn a_link_that_was_not_copied_is_not_reported_as_copied() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, commit_prepared};
    let dir = temp_dir("link-note");
    write_png(&dir.join("real.png"), 1);
    std::fs::create_dir_all(dir.join("card")).unwrap();
    let link = dir.join("card").join("link.png");
    std::os::unix::fs::symlink(dir.join("real.png"), &link).unwrap();
    let kept = |fault: Fault| {
        let mut s = session();
        let destination = Some(dir.join("out").to_string_lossy().to_string());
        let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Move, destination, ..Default::default() }).unwrap();
        inject(fault);
        let prepared = job.prepare(&[link.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        inject(Fault::None);
        let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        (report.imported.len(), report.failed.len(), report.kept.len())
    };
    assert_eq!(kept(Fault::FailWrite), (0, 1, 0), "a copy that failed");
    assert_eq!(kept(Fault::None), (1, 0, 1), "a copy that was made");
    let _ = std::fs::remove_dir_all(dir);
}

/// A backup folder that reaches the destination through a second mount (same filesystem identity)
/// overlaps it in every direction, including through sub-folders that do not exist yet, while
/// distinct sibling sub-folders under the same mount stay separate.
#[test]
fn backup_folders_under_a_second_mount_overlap() {
    use crate::import_move::{folders_overlap_with, resolved};
    let base = temp_dir("backup-second-mount");
    let (raw_a, raw_b, raw_other) = (base.join("a"), base.join("b"), base.join("other"));
    for d in [&raw_a, &raw_b, &raw_other, &raw_a.join("sub"), &raw_b.join("sub")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (mount_a, mount_b) = (resolved(&raw_a), resolved(&raw_b));
    let same_id = |x: &Path, y: &Path| {
        let pair = (x == mount_a && y == mount_b) || (x == mount_b && y == mount_a);
        Some(x == y || pair)
    };
    assert!(folders_overlap_with(&raw_b, &raw_a, same_id));
    assert!(folders_overlap_with(&raw_b.join("sub"), &raw_a, same_id));
    assert!(folders_overlap_with(&raw_b.join("not-yet/bk"), &raw_a, same_id));
    assert!(folders_overlap_with(&raw_b, &raw_a.join("sub"), same_id));
    assert!(folders_overlap_with(&raw_b, &raw_a.join("not-yet/dest"), same_id));
    assert!(folders_overlap_with(&raw_b.join("imports/2026/bk"), &raw_a.join("imports/2026"), same_id));
    assert!(folders_overlap_with(&raw_b.join("imports/2026"), &raw_a.join("imports/2026/bk"), same_id));
    assert!(!folders_overlap_with(&raw_b.join("2025"), &raw_a.join("2026"), same_id));
    assert!(!folders_overlap_with(&raw_b.join("sub"), &raw_a.join("2026"), same_id));
    assert!(!folders_overlap_with(&raw_other, &raw_a, same_id));
    let no_id = |_: &Path, _: &Path| None;
    assert!(!folders_overlap_with(&raw_b, &raw_a, no_id));
    assert!(folders_overlap_with(&raw_a.join("sub"), &raw_a, no_id));
    let _ = std::fs::remove_dir_all(&base);
}

/// A file at the backup's place that is the same file on disk as the imported source or its
/// destination copy (same device and inode / file id, as under a hard link or a second mount) is
/// never accepted as a backup, so a Move keeps the original.
#[test]
fn a_backup_file_that_is_the_same_file_on_disk_is_refused() {
    use crate::import_move::{backup_copy, backup_intact, place};
    let base = temp_dir("backup-same-file-id");
    let (dest, backup) = (base.join("dest"), base.join("backup"));
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&backup).unwrap();
    write_png(&dest.join("a.png"), 1);
    std::fs::hard_link(dest.join("a.png"), backup.join("a.png")).unwrap();
    let e = backup_copy(&dest.join("a.png"), &dest, &backup, None).unwrap_err();
    assert!(e.contains("the file being imported or its copy"), "{e}");

    let (src, dst, bk) = (base.join("src"), base.join("dst"), base.join("bk"));
    std::fs::create_dir_all(&bk).unwrap();
    write_png(&src.join("b.png"), 2);
    let placed = place(&src.join("b.png"), &dst, "b.png", true).unwrap();
    std::fs::hard_link(&placed.dst, bk.join("b.png")).unwrap();
    let e = backup_intact(&placed, &bk.join("b.png")).unwrap_err();
    assert!(e.contains("is the placed file itself"), "{e}");
    let _ = std::fs::remove_dir_all(&base);

    for fault in [Fault::None, Fault::NoLink] {
        let base = temp_dir(&format!("backup-same-source-id-{fault:?}"));
        let (card, dest, backup) = (base.join("card"), base.join("out"), base.join("bk"));
        std::fs::create_dir_all(&backup).unwrap();
        write_png(&card.join("a.png"), 3);
        std::fs::hard_link(card.join("a.png"), backup.join("a.png")).unwrap();
        let mut s = session();
        inject(fault);
        let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat", "backup": backup.to_string_lossy()}));
        inject(Fault::None);
        assert_eq!(len(&r, "imported"), 1, "{fault:?}: {r}");
        assert_eq!(len(&r, "backups"), 0, "{fault:?}: {r}");
        assert!(r["backupFailed"][0]["reason"].as_str().unwrap().contains("the file being imported or its copy"), "{fault:?}: {r}");
        assert_eq!(len(&r, "moved"), 0, "{fault:?}: {r}");
        assert!(r["kept"][0]["reason"].as_str().unwrap().contains("no backup copy"), "{fault:?}: {r}");
        assert!(card.join("a.png").is_file(), "{fault:?}: original stays: {r}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Issue #7205: importing a file with Move and `onDeleted: fresh` replaces the trashed photo in
/// the same undoable batch. Removing the source would leave that restored photo pointing at a
/// missing file after Undo, so the source stays in place.
#[test]
fn move_with_fresh_keeps_a_source_that_undo_would_restore() {
    let base = temp_dir("fresh-keeps-trashed-source");
    let (card, dest) = (base.join("card"), base.join("out"));
    let src = card.join("a.png");
    write_png(&src, 11);
    let mut s = session();
    let added = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let old = added["imported"][0].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [old]})).unwrap();

    let r = import_move(&mut s, &[src.as_path()], &dest, json!({"organize": "flat", "onDeleted": "fresh"}));
    assert_eq!(len(&r, "imported"), 1, "{r}");
    let new = r["imported"][0].as_u64().unwrap();
    assert_ne!(new, old);
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert_eq!(len(&r, "kept"), 1, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("deleted photo"), "{r}");
    assert!(src.is_file(), "source stays for undo: {r}");
    assert!(dest.join("a.png").is_file(), "new photo uses the moved copy: {r}");

    s.execute("edit.undo", &json!({})).unwrap();
    let restored = s.catalog.photo(lightcraft_catalog::PhotoId(old)).expect("undo restores the trashed photo");
    assert!(restored.deleted, "restored photo is back in Recently Deleted");
    assert!(src.is_file(), "restored photo's file still exists");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(new)).is_none());
    let _ = std::fs::remove_dir_all(&base);
}

/// Make `link` a symlink to `file`, or note in the skip log that this machine can't.
fn link_file(file: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(file, link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(file, link);
    if let Err(e) = &made {
        lightcraft_testkit::skip!(System, "can't create a symlink here ({e}); Windows needs Developer Mode or an admin shell");
    }
    made.is_ok()
}

/// Which deleted photo has a moved file is found out while the files are prepared, not at the commit, for which the
/// window waits: here the photo's path leads nowhere by then. A photo deleted in between was not looked at, so the file
/// stays, and the photo too.
#[test]
fn move_with_fresh_asks_for_the_files_of_trashed_photos_before_the_commit() {
    let base = temp_dir("fresh-before-commit");
    for deleted_first in [true, false] {
        let base = base.join(deleted_first.to_string());
        let (card, link) = (base.join("card"), base.join("link"));
        let src = card.join("a.png");
        write_png(&src, 1);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&card, &link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).args([&link, &card]).output().unwrap().status.success());
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [link.join("a.png").to_string_lossy()]})).unwrap();
        let old = lightcraft_catalog::PhotoId(added["imported"][0].as_u64().unwrap());
        write_png(&src, 2);
        let mut delete = Some(json!({"ids": [old.0]}));
        if deleted_first && let Some(which) = delete.take() {
            s.execute("photo.delete", &which).unwrap();
        }

        let opts = move_as_new(&base.join("out"));
        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        let batch = job.prepare(&[src.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        if let Some(which) = delete.take() {
            s.execute("photo.delete", &which).unwrap();
        }
        #[cfg(unix)]
        std::fs::remove_file(&link).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(&link).unwrap();
        let report = crate::import::commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
        assert_eq!(report.imported.len(), 1, "{deleted_first}: {report:?}");
        assert_eq!(s.catalog.photo(old).is_none(), deleted_first, "{deleted_first}: {report:?}");
        assert!(src.is_file(), "{deleted_first}: {report:?}");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A link that leads to a deleted photo's file is pointed at another folder, or another file, while the import runs. The
/// import replaces that photo by content and moves the file it leads to now, which has to stay for Undo. With the link left
/// alone the file is moved away.
#[test]
fn move_with_fresh_keeps_the_file_a_link_was_pointed_at_while_it_runs() {
    let base = temp_dir("fresh-relinked");
    for (folder, changes) in [(true, true), (true, false), (false, true), (false, false)] {
        let case = format!("folder {folder}, changes {changes}");
        let base = base.join(&case);
        let (one, two, link) = (base.join("one"), base.join("two"), base.join("link"));
        for at in [&one, &two] {
            write_png(&at.join("a.png"), 1);
        }
        if !point_link(&link, &one, folder) {
            continue;
        }
        let original = if folder { link.join("a.png") } else { link.clone() };
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        assert_eq!(len(&added, "imported"), 1, "{case}: {added}");
        let old = lightcraft_catalog::PhotoId(added["imported"][0].as_u64().unwrap());
        s.execute("photo.delete", &json!({"ids": [old.0]})).unwrap();

        let (opts, moved) = (move_as_new(&base.join("out")), two.join("a.png"));
        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        let batch = job.prepare(&[moved.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        if changes {
            assert!(point_link(&link, &two, folder));
        }
        let report = crate::import::commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
        assert_eq!(report.imported.len(), 1, "{case}: {report:?}");
        assert!(s.catalog.photo(old).is_none(), "{case}: replaced");
        assert_eq!(moved.is_file(), changes, "{case}: {report:?}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photo(old).is_some_and(|p| p.deleted) && original.is_file(), "{case}: back with its file");
    }
    let _ = std::fs::remove_dir_all(&base);
}

fn move_as_new(dest: &Path) -> crate::import::ImportOptions {
    crate::import::ImportOptions {
        mode: crate::import::ImportMode::Move,
        on_deleted: crate::import::OnDeleted::Fresh,
        destination: Some(dest.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

/// Points `link` at the folder `to`, or at the `a.png` in it, also when it leads elsewhere.
fn point_link(link: &Path, to: &Path, folder: bool) -> bool {
    if !folder {
        let _ = std::fs::remove_file(link);
        return link_file(&to.join("a.png"), link);
    }
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(link);
        std::os::unix::fs::symlink(to, link).unwrap();
    }
    #[cfg(windows)]
    {
        let _ = std::fs::remove_dir(link);
        assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).args([link, to]).output().unwrap().status.success());
    }
    true
}

/// A deleted photo's file, or its folder, was no link when the import began, and becomes one to a file the import moves:
/// before the batch that replaces the photo is committed, or while a later batch is prepared. The other files move away.
#[test]
fn move_with_fresh_keeps_the_file_a_replaced_photo_became_a_link_to() {
    let base = temp_dir("fresh-became-link");
    for (folder, later) in [(true, false), (true, true), (false, false), (false, true)] {
        let case = format!("folder {folder}, later {later}");
        let base = base.join(&case);
        let (old, card, other) = (base.join("old"), base.join("card"), base.join("other"));
        let original = old.join("a.png");
        write_png(&original, 1);
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        s.execute("photo.delete", &json!({"ids": added["imported"]})).unwrap();
        // (the photo is replaced by the file that has its content)
        write_png(&card.join("a.png"), if later { 2 } else { 1 });
        write_png(&other.join("b.png"), if later { 1 } else { 2 });

        let opts = move_as_new(&base.join("out"));
        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        let (moved, away) = (card.join("a.png"), other.join("b.png"));
        let mut linked = true;
        for path in if later { [&away, &moved] } else { [&moved, &away] } {
            let batch = job.prepare(&[path.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
            if path == &moved {
                std::fs::remove_file(&original).unwrap();
                if folder {
                    std::fs::remove_dir(&old).unwrap();
                }
                linked = point_link(if folder { &old } else { &original }, &card, folder);
            }
            let report = crate::import::commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
            assert_eq!(report.imported.len(), 1, "{case}: {report:?}");
        }
        assert_eq!(s.catalog.photos().filter(|p| p.deleted).count(), 0, "{case}: replaced");
        assert!(!away.exists(), "{case}: no photo uses this one");
        if linked {
            assert!(moved.is_file() && original.is_file(), "{case}: Undo brings its photo back");
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// The same for a photo that stays in Recently Deleted, as the moved file has other content: its path becomes a link to
/// that file while the import runs.
#[test]
fn move_with_fresh_keeps_the_file_a_photo_left_in_the_trash_became_a_link_to() {
    let base = temp_dir("fresh-trashed-became-link");
    for folder in [true, false] {
        let case = format!("folder {folder}");
        let base = base.join(&case);
        let (old, card) = (base.join("old"), base.join("card"));
        let (original, moved) = (old.join("a.png"), card.join("a.png"));
        write_png(&original, 1);
        write_png(&moved, 2);
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        s.execute("photo.delete", &json!({"ids": added["imported"]})).unwrap();

        let opts = move_as_new(&base.join("out"));
        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        let batch = job.prepare(&[moved.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        std::fs::remove_file(&original).unwrap();
        if folder {
            std::fs::remove_dir(&old).unwrap();
        }
        if !point_link(if folder { &old } else { &original }, &card, folder) {
            continue;
        }
        let report = crate::import::commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
        assert_eq!(report.imported.len(), 1, "{case}: {report:?}");
        assert_eq!(s.catalog.photos().filter(|p| p.deleted).count(), 1, "{case}: not replaced");
        assert!(moved.is_file(), "{case}: {report:?}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photos().filter(|p| p.deleted).count(), 1, "{case}: still there");
        assert!(moved.is_file() && original.is_file(), "{case}: with its file");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// An import comes in batches, undone together: a file stays when the first batch replaced its trashed photo by content
/// and the second one moves that file, under its own name or as the target of the photo's link.
#[test]
fn move_with_fresh_keeps_the_file_of_a_photo_that_an_earlier_batch_replaced() {
    let base = temp_dir("fresh-earlier-batch");
    for case in ["the file", "a link"] {
        let base = base.join(case);
        let (card, dest) = (base.join("card"), base.join("out"));
        let (same, changed) = (card.join("a.png"), card.join("z.png"));
        write_png(&changed, 1);
        let mut original = changed.clone();
        if case == "a link" {
            original = card.join("picked").join("best.png");
            std::fs::create_dir_all(original.parent().unwrap()).unwrap();
            if !link_file(&changed, &original) {
                continue;
            }
        }
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        s.execute("photo.delete", &json!({"ids": added["imported"]})).unwrap();
        std::fs::copy(&changed, &same).unwrap();
        write_png(&changed, 2);

        let opts = move_as_new(&dest);
        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        for path in [&same, &changed] {
            let batch = job.prepare(&[path.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
            let report = crate::import::commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
            assert_eq!(report.imported.len(), 1, "{case}: {report:?}");
        }
        assert_eq!(s.catalog.photos().filter(|p| p.deleted).count(), 0, "{case}: replaced");
        assert!(changed.is_file() && original.is_file(), "{case}: Undo brings its photo back");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo deleted while the import runs may be a link to a file moved later, also when it was added since. Not when this
/// import added it: that one has a file of its own.
#[test]
fn move_with_fresh_keeps_the_file_of_a_photo_added_and_deleted_while_it_runs() {
    let base = temp_dir("fresh-added-meanwhile");
    for by_this_import in [true, false] {
        let base = base.join(by_this_import.to_string());
        let (card, link) = (base.join("card"), base.join("link"));
        let (first, second) = (card.join("a.png"), card.join("b.png"));
        write_png(&first, 1);
        write_png(&second, 2);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&card, &link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).args([&link, &card]).output().unwrap().status.success());
        let mut s = session();
        let opts = move_as_new(&base.join("out"));
        let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
        let mut import = |s: &mut Session, file: &Path| {
            let batch = job.prepare(&[file.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
            crate::import::commit_prepared(s, &opts, job.now(), batch).unwrap()
        };
        let mut added = json!(import(&mut s, &first).imported);
        if !by_this_import {
            added = s.execute("library.import", &json!({"paths": [link.join("b.png").to_string_lossy()]})).unwrap()["imported"].clone();
        }
        s.execute("photo.delete", &json!({"ids": added})).unwrap();
        let report = import(&mut s, &second);
        assert_eq!(report.imported.len(), 1, "{by_this_import}: {report:?}");
        assert_eq!(second.is_file(), !by_this_import, "{by_this_import}: {report:?}");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A trashed photo's file is a link that can't be followed, so it may lead to any file moved: they all stay in place.
#[test]
fn move_with_fresh_keeps_the_originals_while_a_trashed_link_cannot_be_checked() {
    let base = temp_dir("fresh-unchecked-link");
    let (card, dest, link) = (base.join("card"), base.join("out"), base.join("picked").join("best.png"));
    let mut s = session();
    write_png(&link, 1);
    let added = s.execute("library.import", &json!({"paths": [link.to_string_lossy()]})).unwrap();
    s.execute("photo.delete", &json!({"ids": added["imported"]})).unwrap();
    std::fs::remove_file(&link).unwrap();
    // a link to itself
    if link_file(&link, &link) {
        for (name, stays) in [("a.png", true), ("b.png", false)] {
            let from = card.join(name);
            write_png(&from, name.as_bytes()[0]);
            if !stays {
                std::fs::remove_file(&link).unwrap();
            }
            let r = import_move(&mut s, &[from.as_path()], &dest, json!({"organize": "flat", "onDeleted": "fresh"}));
            assert_eq!(len(&r, "imported"), 1, "{name}: {r}");
            assert!(dest.join(name).is_file(), "{name}: {r}");
            assert_eq!((from.is_file(), len(&r, "kept") == 1), (stays, stays), "{name}: {r}");
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A trashed photo is a link of another name, or in a linked folder, and what the link leads to is gone: it can't be told
/// which file was the photo's. A file of the old name in another folder stays in place, whatever its content, and the
/// report says why.
#[test]
fn move_with_fresh_keeps_the_originals_while_a_trashed_link_leads_nowhere() {
    let base = temp_dir("fresh-broken-link");
    for (folder, same) in [(true, true), (true, false), (false, true), (false, false)] {
        let case = format!("folder {folder}, same {same}");
        let base = base.join(&case);
        let (one, link) = (base.join("one"), base.join(if folder { "picked" } else { "best.png" }));
        write_png(&one.join("a.png"), 1);
        if !point_link(&link, &one, folder) {
            continue;
        }
        let original = if folder { link.join("a.png") } else { link };
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        let old = lightcraft_catalog::PhotoId(added["imported"][0].as_u64().unwrap());
        s.execute("photo.delete", &json!({"ids": [old.0]})).unwrap();
        std::fs::remove_dir_all(&one).unwrap();

        let (from, dest) = (base.join("two").join("a.png"), base.join("out"));
        write_png(&from, if same { 1 } else { 2 });
        let r = import_move(&mut s, &[from.as_path()], &dest, json!({"organize": "flat", "onDeleted": "fresh"}));
        assert_eq!((len(&r, "imported"), len(&r, "moved"), len(&r, "kept")), (1, 0, 1), "{case}: {r}");
        let why = if folder { "behind a link that leads nowhere" } else { "a link to a file that can't be found" };
        assert!(r["kept"][0]["reason"].as_str().unwrap().contains(why), "{case}: {r}");
        assert!(from.is_file() && dest.join("a.png").is_file(), "{case}: {r}");
        assert_eq!(s.catalog.photo(old).is_none(), same, "{case}: {r}");

        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photo(old).is_some_and(|p| p.deleted), "{case}: back in Recently Deleted");
        assert!(from.is_file(), "{case}: Undo leaves the original");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A trashed photo whose plain file, or its folder, is gone doesn't hold up a Move, also when a link is beside it.
#[test]
fn move_with_fresh_moves_while_the_file_of_a_trashed_photo_is_missing() {
    let base = temp_dir("fresh-missing-file");
    for folder in [true, false] {
        let base = base.join(folder.to_string());
        let (old, card) = (base.join("old"), base.join("card"));
        let (original, from) = (old.join("a.png"), card.join("a.png"));
        write_png(&original, 1);
        write_png(&from, 2);
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        s.execute("photo.delete", &json!({"ids": added["imported"]})).unwrap();
        std::fs::remove_file(&original).unwrap();
        if folder {
            std::fs::remove_dir(&old).unwrap();
        } else {
            assert!(point_link(&old.join("beside"), &card, true));
        }
        let r = import_move(&mut s, &[from.as_path()], &base.join("out"), json!({"organize": "flat", "onDeleted": "fresh"}));
        assert_eq!((len(&r, "imported"), len(&r, "moved"), len(&r, "kept")), (1, 1, 0), "folder {folder}: {r}");
        assert!(!from.exists(), "folder {folder}: {r}");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// The drive of a trashed photo's link stops answering once the files are prepared. The commit doesn't wait for it: the
/// photos are added, the originals stay and the report says why, also in the next batch.
#[test]
fn move_with_fresh_keeps_the_originals_when_a_trashed_link_stalls_at_the_commit() {
    let base = temp_dir("fresh-stalled-commit");
    let (one, card, link) = (base.join("one"), base.join("card"), base.join("link"));
    write_png(&one.join("a.png"), 1);
    assert!(point_link(&link, &one, true));
    let mut s = session();
    let added = s.execute("library.import", &json!({"paths": [link.join("a.png").to_string_lossy()]})).unwrap();
    s.execute("photo.delete", &json!({"ids": added["imported"]})).unwrap();

    let opts = move_as_new(&base.join("out"));
    let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
    let mut answer = None;
    for (name, seed) in [("b.png", 2), ("c.png", 3)] {
        let from = card.join(name);
        write_png(&from, seed);
        let batch = job.prepare(&[from.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        if answer.is_none() {
            answer = batch.stall_trash(std::time::Duration::from_millis(20));
            assert!(answer.is_some());
        }
        let report = crate::import::commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
        assert_eq!((report.imported.len(), report.moved.len()), (1, 0), "{name}: {report:?}");
        assert!(report.kept.iter().any(|k| k.reason.contains("does not answer")), "{name}: {report:?}");
        assert!(from.is_file(), "{name}: {report:?}");
    }
    drop(answer);
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #7570: the file of a trashed photo has other content since, or its hash was never read. Moved in as new, it still
/// replaces that photo, which would be left without a file, and stays in place for Undo, also when the photo is a link of
/// another name to it. Another file of that name leaves the trashed photo alone.
#[test]
fn move_with_fresh_replaces_the_trashed_photo_of_a_changed_file() {
    let base = temp_dir("fresh-replaces-changed-source");
    for case in ["changed", "never hashed", "through a link", "a link of another name", "another folder"] {
        let base = base.join(case);
        let (card, dest) = (base.join("card"), base.join("out"));
        let src = card.join("a.png");
        write_png(&src, 11);
        let mut original = src.clone();
        if case == "a link of another name" {
            original = base.join("picked").join("best.png");
            std::fs::create_dir_all(original.parent().unwrap()).unwrap();
            if !link_file(&src, &original) {
                continue;
            }
        }
        let mut s = session();
        let added = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        let old = lightcraft_catalog::PhotoId(added["imported"][0].as_u64().unwrap());
        if case == "never hashed" {
            let p = s.catalog.photo(old).unwrap().clone();
            let op = lightcraft_catalog::Op::SetContent {
                id: old,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: None,
                preview_only: p.preview_only.clone(),
                preview_checked: p.preview_checked.clone(),
            };
            s.apply_system(op).unwrap();
        }
        s.execute("photo.delete", &json!({"ids": [old.0]})).unwrap();
        let from = match case {
            "through a link" => {
                let link = base.join("link");
                #[cfg(unix)]
                std::os::unix::fs::symlink(&card, &link).unwrap();
                #[cfg(windows)]
                assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).args([&link, &card]).output().unwrap().status.success());
                link.join("a.png")
            }
            "another folder" => base.join("other").join("a.png"),
            _ => src.clone(),
        };
        if case != "never hashed" {
            write_png(&from, 12);
        }

        let r = import_move(&mut s, &[from.as_path()], &dest, json!({"organize": "flat", "onDeleted": "fresh"}));
        assert_eq!(len(&r, "imported"), 1, "{case}: {r}");
        assert!(dest.join("a.png").is_file(), "{case}: {r}");
        let replaced = case != "another folder";
        assert_eq!(s.catalog.photo(old).is_none(), replaced, "{case}: {r}");
        assert_eq!((len(&r, "kept"), len(&r, "moved")), if replaced { (1, 0) } else { (0, 1) }, "{case}: {r}");
        assert_eq!(from.is_file(), replaced, "{case}: {r}");

        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photo(old).is_some_and(|p| p.deleted), "{case}: back in Recently Deleted");
        assert!(src.is_file() && original.is_file(), "{case}: with its file");
    }
    let _ = std::fs::remove_dir_all(&base);
}
