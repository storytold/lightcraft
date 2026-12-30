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
    prepared.discard_uncommitted(&s);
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

/// A Move batch committed (and saved) with its originals not yet removed: the photos `card/a.png`
/// and `card/b.png`, placed by copy (no hard link, so a copy can change apart from its original),
/// with a backup in `bk` when `backup`. Issue #5353.
fn committed_move(tag: &str, backup: bool) -> (PathBuf, Session, crate::import::ImportCleanup) {
    let base = temp_dir(tag);
    let card = base.join("card");
    write_png(&card.join("a.png"), 21);
    write_png(&card.join("b.png"), 22);
    let mut s = session();
    let read = crate::import_move::inputs_opened();
    let (r, cleanup) = commit_move_batch(&mut s, &card, &base, backup).unwrap();
    assert_eq!(crate::import_move::inputs_opened(), read, "the commit reads no file: {r}");
    assert_eq!(len(&r, "imported"), 2, "{r}");
    assert_eq!(len(&r, "moved") + len(&r, "kept"), 0, "the originals wait for the worker: {r}");
    assert_eq!(files_under(&card), ["a.png", "b.png"]);
    (base, s, cleanup)
}

/// Commit one Move batch of `folder` into `base/out` (backup in `base/bk` when `backup`), leaving its originals to the
/// returned cleanup, as the desktop's import does with each batch.
pub(super) fn commit_move_batch(s: &mut Session, folder: &Path, base: &Path, backup: bool) -> crate::Result<(Value, crate::import::ImportCleanup)> {
    let mut cleanup = crate::import::ImportCleanup::default();
    let r = commit_move_batch_into(s, folder, base, backup, &mut cleanup)?;
    Ok((r, cleanup))
}

/// [`commit_move_batch`] into a given cleanup, as the desktop does with the batches it commits in one tick.
fn commit_move_batch_into(
    s: &mut Session,
    folder: &Path,
    base: &Path,
    backup: bool,
    cleanup: &mut crate::import::ImportCleanup,
) -> crate::Result<Value> {
    let (job, prepared) = prepare_move_batch(s, folder, base, backup);
    let r = crate::import::commit_batch(s, &job.opts, job.now(), prepared, cleanup)?;
    Ok(serde_json::to_value(r).unwrap())
}

/// Ready one Move batch of `folder` into `base/out` (backup in `base/bk` when `backup`), placed and not committed.
fn prepare_move_batch(s: &mut Session, folder: &Path, base: &Path, backup: bool) -> (crate::import::ImportJob, crate::import::Prepared) {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize};
    let opts = ImportOptions {
        mode: ImportMode::Move,
        destination: Some(base.join("out").to_string_lossy().to_string()),
        backup: backup.then(|| base.join("bk").to_string_lossy().to_string()),
        organize: Organize::Flat,
        ..Default::default()
    };
    inject(Fault::NoLink);
    let mut job = ImportJob::new(s, opts).unwrap();
    let prepared = job.prepare(&[folder.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
    inject(Fault::None);
    (job, prepared)
}

/// Run a Move's removals on another thread, as the desktop's import does, and hold the worker right before it unlinks
/// the original called `name` (entered as being removed, every check passed): returns once it is there. Send on (or
/// drop) the sender to let it go on; the handle gives what it did.
fn worker_at_unlink(
    cleanup: &mut crate::import::ImportCleanup,
    name: &str,
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<crate::import::MovesDone>) {
    let mut moves = cleanup.take_moves().expect("the batch left originals to remove");
    let (arrived, at) = std::sync::mpsc::channel();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let name = name.to_string();
    moves.hook(move |stage, path| {
        if stage == crate::import::MoveStage::Unlink && path.file_name().is_some_and(|n| n.to_string_lossy() == name) {
            let _ = arrived.send(());
            let _ = gate.lock().unwrap().recv_timeout(std::time::Duration::from_secs(60));
        }
    });
    let worker = std::thread::spawn(move || moves.run(crate::import::MoveThread::Worker, &|| false));
    if at.recv_timeout(std::time::Duration::from_secs(60)).is_err() {
        panic!("the worker never reached the unlink: {:?}", outcome(worker.join().unwrap()));
    }
    (go, worker)
}

/// What a worker did: how many originals it moved, and why it kept the others.
fn outcome(done: crate::import::MovesDone) -> (usize, Vec<String>) {
    (done.moved.len(), done.kept.into_iter().map(|k| k.reason).collect())
}

/// Run a Move's removals on another thread while a change under way has reserved both originals' names (`a.png`,
/// `b.png`), as one does from before it touches the disk until it is committed: once the worker has compared the first
/// original and waits for it, `meanwhile` runs, then the reservation ends. What the worker moved and kept (the
/// reasons).
fn run_moves_with_claim_held(s: &Session, cleanup: &mut crate::import::ImportCleanup, meanwhile: impl FnOnce()) -> (usize, Vec<String>) {
    let reserved = s.reserve_move_keys(vec!["a.png".into(), "b.png".into()]).unwrap();
    run_moves_holding(reserved, cleanup, meanwhile)
}

/// [`run_moves_with_claim_held`], with the reservation given (so `meanwhile` can change the session).
fn run_moves_holding(
    reserved: Option<crate::MoveReservation>,
    cleanup: &mut crate::import::ImportCleanup,
    meanwhile: impl FnOnce(),
) -> (usize, Vec<String>) {
    assert!(reserved.is_some(), "the names are reserved");
    let mut moves = cleanup.take_moves().expect("the batch left originals to remove");
    let (arrived, at) = std::sync::mpsc::channel();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(Some(gate));
    // (held the first time an original waits, before any other is compared)
    moves.hook(move |stage, _| {
        if stage == crate::import::MoveStage::Waiting
            && let Some(gate) = gate.lock().unwrap().take()
        {
            let _ = arrived.send(());
            let _ = gate.recv_timeout(std::time::Duration::from_secs(60));
        }
    });
    // (the worker sees the file system as the calling thread's fault makes it look)
    let fault = crate::import_move::injected_fault();
    let worker = std::thread::spawn(move || {
        inject(fault);
        moves.run(crate::import::MoveThread::Worker, &|| false)
    });
    at.recv_timeout(std::time::Duration::from_secs(60)).expect("the worker waits for the change under way");
    meanwhile();
    drop(reserved);
    let _ = go.send(());
    outcome(worker.join().unwrap())
}

/// Run a Move's removals on another thread, as the desktop's import does.
fn run_moves_elsewhere(cleanup: &mut crate::import::ImportCleanup, stop: bool) -> (usize, Vec<String>) {
    let moves = cleanup.take_moves().expect("the batch left originals to remove");
    let fault = crate::import_move::injected_fault();
    let done = std::thread::spawn(move || {
        inject(fault);
        moves.run(crate::import::MoveThread::Worker, &|| stop)
    })
    .join()
    .unwrap();
    assert!(cleanup.take_moves().is_none(), "taken once");
    (done.moved.len(), done.kept.into_iter().map(|k| k.reason).collect())
}

fn photo_id(s: &Session, name: &str) -> u64 {
    s.catalog.photos().find(|p| p.file_name == name).map(|p| p.id.0).unwrap()
}

/// Issue #5353: the commit on the UI thread compares nothing; the worker removes each original only
/// after its copy and backup compare equal.
#[test]
fn a_move_compares_its_originals_off_the_committing_thread() {
    let (base, _s, mut cleanup) = committed_move("off-thread", true);
    let read = crate::import_move::inputs_opened();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!(crate::import_move::inputs_opened(), read, "the comparisons ran on the worker");
    assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
    assert!(files_under(&base.join("card")).is_empty());
    assert_eq!(files_under(&base.join("out")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// Each way a Move's worker can fail keeps the original: a stop (Cancel), a copy that changed or a
/// destination that went away, a backup that went away, a quit before the worker ran.
#[test]
fn a_move_worker_keeps_the_original_on_every_way_out() {
    // stopped before it started
    let (base, _s, mut cleanup) = committed_move("stop", false);
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, true);
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(kept.iter().all(|k| k.contains("stopped")), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);

    // one copy changed, the other's folder is gone with it (a drive unplugged)
    let (base, _s, mut cleanup) = committed_move("changed", false);
    let out = base.join("out");
    let mut bytes = std::fs::read(out.join("a.png")).unwrap();
    bytes.push(0);
    std::fs::write(out.join("a.png"), bytes).unwrap();
    std::fs::remove_file(out.join("b.png")).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);

    // the backup drive went away between the commit and the worker
    let (base, _s, mut cleanup) = committed_move("backup-gone-later", true);
    std::fs::remove_dir_all(base.join("bk")).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(kept.iter().all(|k| k.contains("no backup copy")), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);

    // the app quit before the worker ran: what it held is dropped, nothing is removed
    let (base, _s, mut cleanup) = committed_move("quit", false);
    drop(cleanup.take_moves());
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    assert_eq!(files_under(&base.join("out")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);

    // the session went (the window closed) while the worker had them
    let (base, s, mut cleanup) = committed_move("closed", false);
    let moves = cleanup.take_moves().unwrap();
    drop(s);
    let done = moves.run(crate::import::MoveThread::Worker, &|| false);
    assert_eq!((done.moved.len(), done.kept.len()), (0, 2), "{:?}", done.kept);
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// Undo of the import while its originals wait for the worker: the photos are gone from the library,
/// so every original stays beside the copies the library no longer knows.
#[test]
fn an_import_undone_before_the_move_worker_keeps_its_originals() {
    let (base, mut s, mut cleanup) = committed_move("undo", false);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(photo_paths(&s).is_empty());
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(kept.iter().all(|k| k.contains("undone")), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo removed from the library (to Recently Deleted) before the worker reaches it keeps its
/// original; the other photo's goes.
#[test]
fn a_photo_removed_before_the_move_worker_keeps_its_original() {
    let (base, mut s, mut cleanup) = committed_move("removed", false);
    let a = photo_id(&s, "a.png");
    s.execute("photo.delete", &json!({"ids": [a]})).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo relinked (here to its own original on the card) before the worker reaches it: that file
/// is the photo's now, so it stays.
#[test]
fn a_photo_relinked_before_the_move_worker_keeps_its_original() {
    let (base, mut s, mut cleanup) = committed_move("relinked", false);
    let a = photo_id(&s, "a.png");
    let original = base.join("card").join("a.png");
    s.execute("photo.relink", &json!({"id": a, "path": original.to_string_lossy()})).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(original.exists(), "the relinked photo's file is still there");
    let _ = std::fs::remove_dir_all(&base);
}

/// Another photo relinked to a waiting original's file: that file is the other photo's now, so it
/// stays, although the photo it was copied to did not change.
#[test]
fn an_original_another_photo_was_relinked_to_stays() {
    let (base, mut s, mut cleanup) = committed_move("relinked-other", false);
    let b = photo_id(&s, "b.png");
    let original = base.join("card").join("a.png");
    s.execute("photo.relink", &json!({"id": b, "path": original.to_string_lossy()})).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!(moved, 0, "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("another photo")), "{kept:?}");
    assert!(original.exists(), "the file the other photo uses now is still there");
    let _ = std::fs::remove_dir_all(&base);
}

/// A panic caught while a thread held what the workers and the library's changes share poisons it: that changes
/// nothing. The library still takes a removal, which still reaches the worker, and the next original still goes.
#[test]
fn a_poisoned_claim_still_lets_the_library_and_the_move_worker_through() {
    let (base, mut s, mut cleanup) = committed_move("poisoned", false);
    let moves = cleanup.take_moves().unwrap();
    let claim = s.move_claim();
    let _ = std::thread::spawn(move || {
        let _held = claim.state.lock().unwrap();
        panic!("a thread panicked while it held the claim");
    })
    .join();
    assert!(s.move_claim.state.is_poisoned());
    let a = photo_id(&s, "a.png");
    s.execute("photo.delete", &json!({"ids": [a]})).unwrap();
    let done = std::thread::spawn(move || moves.run(crate::import::MoveThread::Worker, &|| false)).join().unwrap();
    assert_eq!((done.moved.len(), done.kept.len()), (1, 1), "{:?}", done.kept);
    assert_eq!(files_under(&base.join("card")), ["a.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// Another library opened in the same session before the worker runs: the photos are not in the
/// open library, so the originals stay.
#[test]
fn another_library_opened_before_the_move_worker_keeps_the_originals() {
    let (base, mut s, mut cleanup) = committed_move("switched", false);
    s.open_library(base.join("other-library"), false).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// While the worker removes an original, the import's next batch goes in at once, and so does its undo; only the undo
/// of the photos whose original is being removed at that moment is refused ("try again"), with nothing changed, and
/// goes through once the removals are over.
#[test]
fn a_move_worker_removing_an_original_does_not_block_the_next_batch() {
    let (base, mut s, mut cleanup) = committed_move("claim", false);
    let card2 = base.join("card2");
    write_png(&card2.join("c.png"), 23);
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    let r = import_move(&mut s, &[&card2], &base.join("out"), json!({"organize": "flat", "mode": "copy"}));
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert!(s.execute("edit.undo", &json!({})).is_ok(), "the added photo names no original being removed");
    let (undo, photos) = (s.undo.len(), s.catalog.photos().count());
    let e = s.execute("edit.undo", &json!({})).expect_err("the undo names the original being removed");
    assert!(e.to_string().contains("Try again"), "{e}");
    assert_eq!((s.undo.len(), s.catalog.photos().count()), (undo, photos), "nothing changed");
    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photos().count(), 0);
    assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Two files of one size and modification time (two pictures written in the same second, an original and its copy)
/// are two files: which file a path holds is told by the number the file system gives it, never by size and time
/// alone. Issue #5353 (on Windows every original stayed: each counted as another photo's file of the same size and
/// time).
#[test]
fn two_files_of_one_size_and_time_are_told_apart() {
    let base = temp_dir("identity");
    let (a, b) = (base.join("a.png"), base.join("b.png"));
    write_png(&a, 1);
    std::fs::copy(&a, &b).unwrap();
    let at = std::fs::metadata(&a).unwrap().modified().unwrap();
    std::fs::File::options().write(true).open(&b).unwrap().set_modified(at).unwrap();
    let (ia, ib) = (crate::import_move::FileId::of(&a).unwrap(), crate::import_move::FileId::of(&b).unwrap());
    assert_eq!(ia.size_and_time(), ib.size_and_time(), "the two files have one size and time");
    assert_ne!(ia, ib, "but are two files");
    assert!(!ia.surely_same(&ib) && ia.surely_same(&crate::import_move::FileId::followed(&a).unwrap()));
    let (sa, sb) = (crate::import_move::Stamp::of(&a).unwrap(), crate::import_move::Stamp::of(&b).unwrap());
    assert_ne!(sa, sb);
    // a file system that numbers no files can't tell them apart: they are not surely one either
    inject(Fault::NoFileIds);
    let (na, nb) = (crate::import_move::FileId::of(&a).unwrap(), crate::import_move::FileId::of(&b).unwrap());
    inject(Fault::None);
    assert_eq!(na, nb);
    assert!(!na.surely_same(&nb));
    let _ = std::fs::remove_dir_all(&base);
}

/// Where the file system records no change time (some Windows volumes), a stamp can't tell a file rewritten in place
/// with as many bytes and its dates set back: an original, or a backup, rewritten so after the comparison is compared
/// byte for byte again before the original goes, and that original stays. Issue #5353 (on Windows a changed original
/// was removed).
#[test]
fn a_rewrite_that_sets_the_dates_back_keeps_the_original_where_no_change_time_is_recorded() {
    let rewrite = |path: &Path| {
        let mut bytes = std::fs::read(path).unwrap();
        let at = std::fs::metadata(path).unwrap().modified().unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xff;
        std::fs::write(path, &bytes).unwrap();
        std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
    };
    let id = |path: &Path| crate::import_move::FileId::of(path).unwrap();
    // the original of a.png, then the backup of a.png's copy (a.png was compared and waits; b.png is compared later)
    for (tag, backup) in [("blind-original", false), ("blind-backup", true)] {
        let (base, s, mut cleanup) = committed_move(tag, backup);
        let file = if backup {
            base.join("bk").join(files_under(&base.join("bk")).into_iter().find(|f| f.ends_with("a.png")).unwrap())
        } else {
            base.join("card").join("a.png")
        };
        let before = id(&file);
        inject(Fault::NoChangeTime);
        let (moved, kept) = run_moves_with_claim_held(&s, &mut cleanup, || rewrite(&file));
        inject(Fault::None);
        assert_eq!(id(&file), before, "{tag}: the same file, size and time");
        assert_eq!((moved, kept.len()), (1, 1), "{tag}: {kept:?}");
        assert!(kept[0].contains("after it was compared"), "{tag}: {kept:?}");
        assert_eq!(files_under(&base.join("card")), ["a.png"], "{tag}");
        let _ = std::fs::remove_dir_all(&base);
    }
    // unchanged, both go: the second read finds the same bytes
    let (base, s, mut cleanup) = committed_move("blind-same", true);
    inject(Fault::NoChangeTime);
    let (moved, kept) = run_moves_with_claim_held(&s, &mut cleanup, || {});
    inject(Fault::None);
    assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Another photo given a waiting photo's own copy, through another spelling of its path, is no other user of the
/// original: the copy is told by which file it is, not by how its path is written, and the original goes. Where the
/// file system numbers no files the copy can't be told from either original (one size and time): both stay.
#[test]
fn another_photo_given_the_copy_under_another_spelling_lets_the_original_go() {
    for (fault, moved_then) in [(Fault::None, 2), (Fault::NoFileIds, 0)] {
        let (base, mut s, mut cleanup) = committed_move(&format!("own-spelling-{moved_then}"), false);
        let other = another_photo(&mut s, &base);
        std::fs::create_dir_all(base.join("out").join("sub")).unwrap();
        // (Windows takes `..` out of a path before it is stored, and finds a folder in any letter case)
        let spelled = if cfg!(windows) { base.join("OUT") } else { base.join("out").join("sub").join("..") }.join("a.png");
        s.execute("photo.relink", &json!({"id": other, "path": spelled.to_string_lossy()})).unwrap();
        assert!(photo_paths(&s).iter().any(|p| Path::new(p).as_os_str() == spelled.as_os_str()), "the photo has the copy under another spelling");
        inject(fault);
        let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
        inject(Fault::None);
        assert_eq!((moved, kept.len()), (moved_then, 2 - moved_then), "{fault:?}: {kept:?}");
        assert!(kept.iter().all(|k| k.contains("another photo")), "{kept:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Each file the worker compared is looked at again, under the claim, right before the original goes: a copy removed
/// or replaced, a backup removed, or an original replaced after the comparison keeps the original (and the file that
/// replaced it). Here they change while the worker waits for the claim.
#[test]
fn files_that_change_after_the_comparison_keep_the_original() {
    let after = |kept: &[String]| kept.iter().any(|k| k.contains("after it was compared"));

    // the copies are removed (a drive's folder cleared): no original goes, or the photo would have no file at all
    let (base, s, mut cleanup) = committed_move("recheck-gone", false);
    let out = base.join("out");
    let (moved, kept) = run_moves_with_claim_held(&s, &mut cleanup, || {
        std::fs::remove_file(out.join("a.png")).unwrap();
        std::fs::remove_file(out.join("b.png")).unwrap();
    });
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(after(&kept), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);

    // the copies are replaced by other files with the same bytes: not the files compared, so the first original stays
    let (base, s, mut cleanup) = committed_move("recheck-replaced", false);
    let out = base.join("out");
    let (moved, kept) = run_moves_with_claim_held(&s, &mut cleanup, || {
        for name in ["a.png", "b.png"] {
            let bytes = std::fs::read(out.join(name)).unwrap();
            std::fs::remove_file(out.join(name)).unwrap();
            std::fs::write(out.join(name), bytes).unwrap();
        }
    });
    assert_eq!(moved + kept.len(), 2, "{kept:?}");
    assert!(after(&kept), "{kept:?}");
    assert!(!files_under(&base.join("card")).is_empty());
    let _ = std::fs::remove_dir_all(&base);

    // the requested backups are removed: the original is the photo's second copy, so it stays
    let (base, s, mut cleanup) = committed_move("recheck-backup", true);
    let bk = base.join("bk");
    let (moved, kept) = run_moves_with_claim_held(&s, &mut cleanup, || {
        for f in files_under(&bk).into_iter().filter(|f| f.ends_with(".png")) {
            std::fs::remove_file(bk.join(f)).unwrap();
        }
    });
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(after(&kept), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);

    // the originals are replaced by other pictures: never compared with any copy, so they are not removed
    let (base, s, mut cleanup) = committed_move("recheck-source", false);
    let card = base.join("card");
    let (moved, kept) = run_moves_with_claim_held(&s, &mut cleanup, || {
        write_png(&card.join("a.png"), 31);
        write_png(&card.join("b.png"), 32);
    });
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(after(&kept), "{kept:?}");
    assert_eq!(files_under(&card), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// While the Move worker removes an earlier batch's original, the import's own later batch restores a photo from
/// Recently Deleted, and an import promotes a browsed photo: as neither names it, each goes in at once, and as neither
/// takes a waiting photo or original, the earlier batch's originals still go.
#[test]
fn a_later_batch_that_restores_or_promotes_goes_in_and_keeps_no_original() {
    let (base, mut s, mut cleanup) = committed_move("later-restore", false);
    // a photo in Recently Deleted with the bytes the next batch brings
    let elsewhere = base.join("elsewhere");
    write_png(&elsewhere.join("c.png"), 23);
    let copy = json!({"paths": [elsewhere.to_string_lossy()], "mode": "copy", "destination": base.join("lib").to_string_lossy(), "organize": "flat"});
    let r = s.execute("library.import", &copy).unwrap();
    let deleted = r["imported"][0].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [deleted]})).unwrap();
    // a browsed photo
    let browsed = base.join("browsed").join("d.png");
    write_png(&browsed, 24);
    let r = s.execute("library.import", &json!({"paths": [browsed.to_string_lossy()], "local": true})).unwrap();
    let local = r["imported"][0].as_u64().unwrap();
    let card2 = base.join("card2");
    write_png(&card2.join("c.png"), 23);
    let photo = |s: &Session, id: u64| s.catalog.photo(lightcraft_catalog::PhotoId(id)).cloned().unwrap();
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    let later = commit_move_batch(&mut s, &card2, &base, false).map(|(r, _)| r);
    let promoted = s.execute("library.import", &json!({"paths": [browsed.to_string_lossy()]}));
    let later = later.expect("the later batch goes in at once");
    assert_eq!(len(&later, "restored"), 1, "{later}");
    assert!(!photo(&s, deleted).deleted, "the photo is back from Recently Deleted");
    promoted.expect("the promotion goes in at once");
    assert!(!photo(&s, local).local, "the browsed photo is in the library now");
    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    assert_eq!((moved, kept.len()), (2, 0), "the earlier batch's originals still go: {kept:?}");
    assert!(files_under(&base.join("card")).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo given a waiting original after the commit: a browsed record added for it (as a Local import does). While an
/// original of that name is being removed the addition is refused ("try again"); once committed, the worker keeps that
/// original, as the photo needs it, and the other one still goes.
#[test]
fn a_waiting_original_a_new_photo_refers_to_stays() {
    let (base, mut s, mut cleanup) = committed_move("new-reference", false);
    let original = base.join("card").join("a.png");
    let browse = json!({"paths": [original.to_string_lossy()], "local": true});
    let removing = s.move_claim().removing(&original.to_string_lossy()).unwrap();
    assert!(s.execute("library.import", &browse).is_err(), "adding a photo for the original being removed is refused");
    assert_eq!(s.catalog.photos().count(), 2, "nothing was added");
    drop(removing);
    let r = s.execute("library.import", &browse).unwrap();
    assert_eq!(len(&r, "imported"), 1, "{r}");
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("another photo")), "{kept:?}");
    assert!(original.is_file(), "the browsed photo's file is still there");
    let _ = std::fs::remove_dir_all(&base);
}

/// Another library opened while the worker removes an original: the switch goes through at once (it does not wait for
/// the drive); the original whose removal was under way still goes, and the worker keeps the one it had not reached.
#[test]
fn another_library_opens_while_an_original_is_removed_and_the_rest_stay() {
    let (base, mut s, mut cleanup) = committed_move("switch-held", false);
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    s.open_library(base.join("other-library"), false).expect("the switch waits for no removal");
    assert_eq!(s.catalog.photos().count(), 0, "the other library is open");
    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept.iter().all(|k| k.contains("another one opened") || k.contains("another library was opened")), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo outside the Move (a Copy import of `elsewhere/x.png`), whose id is returned: relinking it takes no waiting
/// photo away, so only the file it is given can make it wait for the claim.
fn another_photo(s: &mut Session, base: &Path) -> u64 {
    let elsewhere = base.join("elsewhere");
    write_png(&elsewhere.join("x.png"), 29);
    let copy = json!({"paths": [elsewhere.to_string_lossy()], "mode": "copy", "destination": base.join("lib").to_string_lossy(), "organize": "flat"});
    s.execute("library.import", &copy).unwrap()["imported"][0].as_u64().unwrap()
}

/// A photo relinked to a waiting original, or added for it, through a linked folder: the UI can't tell it is the same
/// file, so by its name it is refused while that original is being removed (between the worker's last look at the
/// library and the unlink) instead of slipping past it; once committed, the worker finds it is the same file and keeps
/// it.
#[cfg(unix)]
#[test]
fn a_relink_or_addition_through_a_linked_folder_keeps_the_original() {
    // a relink of another photo to it
    let (base, mut s, mut cleanup) = committed_move("alias-relink", false);
    let link = base.join("card-link");
    std::os::unix::fs::symlink(base.join("card"), &link).unwrap();
    let other = another_photo(&mut s, &base);
    let relink = json!({"id": other, "path": link.join("a.png").to_string_lossy()});
    let removing = s.move_claim().removing(&base.join("card").join("a.png").to_string_lossy()).unwrap();
    assert!(s.execute("photo.relink", &relink).is_err(), "a relink to the name of the original being removed is refused");
    drop(removing);
    s.execute("photo.relink", &relink).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("another photo")), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png"], "the relinked photo's file is still there");
    let _ = std::fs::remove_dir_all(&base);

    // a browsed record added for it (a Local import through the link)
    let (base, mut s, mut cleanup) = committed_move("alias-add", false);
    let link = base.join("card-link");
    std::os::unix::fs::symlink(base.join("card"), &link).unwrap();
    let browse = json!({"paths": [link.join("a.png").to_string_lossy()], "local": true});
    let removing = s.move_claim().removing(&base.join("card").join("a.png").to_string_lossy()).unwrap();
    assert!(s.execute("library.import", &browse).is_err(), "adding a file named like the original being removed is refused");
    drop(removing);
    assert_eq!(len(&s.execute("library.import", &browse).unwrap(), "imported"), 1);
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("another photo")), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A name that differs only in case and is the same file (a case-insensitive card; here a hard link stands in for
/// it): the relink is refused while that original is being removed, and the worker, comparing files rather than
/// names, keeps the original.
#[cfg(unix)]
#[test]
fn a_name_in_another_case_for_the_same_file_keeps_the_original() {
    let (base, mut s, mut cleanup) = committed_move("alias-case", false);
    let other_case = base.join("card").join("A.PNG");
    std::fs::hard_link(base.join("card").join("a.png"), &other_case).unwrap();
    let other = another_photo(&mut s, &base);
    let relink = json!({"id": other, "path": other_case.to_string_lossy()});
    let removing = s.move_claim().removing(&base.join("card").join("a.png").to_string_lossy()).unwrap();
    assert!(s.execute("photo.relink", &relink).is_err(), "a relink to the name of the original being removed is refused");
    drop(removing);
    s.execute("photo.relink", &relink).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("another photo")), "{kept:?}");
    assert!(base.join("card").join("a.png").is_file(), "the original the other photo uses is still there");
    let _ = std::fs::remove_dir_all(&base);
}

/// The import's own later batch copies a file named like a waiting original (another folder of the card) while the
/// worker is removing that original: as a copy it just wrote is no one's original, it goes in at once, and the
/// originals still go.
#[test]
fn a_later_batch_named_like_an_original_being_removed_goes_in_and_keeps_no_original() {
    let (base, mut s, mut cleanup) = committed_move("later-same-name", false);
    let card2 = base.join("card2");
    write_png(&card2.join("A.png"), 25);
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    let later = commit_move_batch(&mut s, &card2, &base, false);
    let (r, mut later) = later.expect("the later batch goes in at once");
    assert_eq!(len(&r, "imported"), 1, "{r}");
    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    assert_eq!((moved, kept.len()), (2, 0), "the earlier batch's originals still go: {kept:?}");
    let (moved, kept) = run_moves_elsewhere(&mut later, false);
    assert_eq!((moved, kept.len()), (1, 0), "{kept:?}");
    assert!(files_under(&base.join("card")).is_empty() && files_under(&card2).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

/// Two batches committed before the worker takes their originals (the desktop commits every batch ready in a tick):
/// the second batch's own additions are not changes to its photos, so every original goes.
#[test]
fn batches_committed_together_remove_every_original() {
    let base = temp_dir("together");
    write_png(&base.join("card").join("a.png"), 21);
    write_png(&base.join("card2").join("c.png"), 23);
    let mut s = session();
    let mut cleanup = crate::import::ImportCleanup::default();
    commit_move_batch_into(&mut s, &base.join("card"), &base, false, &mut cleanup).unwrap();
    commit_move_batch_into(&mut s, &base.join("card2"), &base, false, &mut cleanup).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
    assert!(files_under(&base.join("card")).is_empty() && files_under(&base.join("card2")).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

/// The library closed while a worker still holds on to what it shares with it (it upgraded it just before): that is
/// retired, so the worker keeps the originals it had left.
#[test]
fn closing_the_library_keeps_the_originals_a_worker_holds() {
    let base = temp_dir("close");
    write_png(&base.join("card").join("a.png"), 21);
    write_png(&base.join("card").join("b.png"), 22);
    let mut s = session();
    s.open_library(base.join("library"), false).unwrap();
    let (r, mut cleanup) = commit_move_batch(&mut s, &base.join("card"), &base, false).unwrap();
    assert_eq!(len(&r, "imported"), 2, "{r}");
    let moves = cleanup.take_moves().unwrap();
    let claim = s.move_claim();
    s.close_library().unwrap();
    let done = std::thread::spawn(move || moves.run(crate::import::MoveThread::Worker, &|| false)).join().unwrap();
    drop(claim);
    assert_eq!((done.moved.len(), done.kept.len()), (0, 2), "{:?}", done.kept);
    assert!(done.kept.iter().all(|k| k.reason.contains("closed")), "{:?}", done.kept);
    assert_eq!(files_under(&base.join("card")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo relinked to a waiting original through a link of another name: the UI can't tell where it leads, and does
/// not refuse it; once committed (and reported before the worker's last look), the worker finds the same file and
/// keeps it.
#[cfg(unix)]
#[test]
fn a_relink_through_a_link_of_another_name_keeps_the_original() {
    let (base, mut s, mut cleanup) = committed_move("alias-other-name", false);
    let link = base.join("fav.png");
    std::os::unix::fs::symlink(base.join("card").join("a.png"), &link).unwrap();
    let other = another_photo(&mut s, &base);
    let relink = json!({"id": other, "path": link.to_string_lossy()});
    s.execute("photo.relink", &relink).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("another photo")), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png"], "the file the link leads to is still there");
    let _ = std::fs::remove_dir_all(&base);
}

/// A reported link still identifies the original by its file number after its size changes. A hard-linked placed copy
/// changes with the original and still passes the byte comparison, so only the recorded reference keeps the link live.
#[cfg(unix)]
#[test]
fn a_relink_through_a_link_keeps_the_original_after_its_size_changes() {
    let (base, mut s, mut cleanup) = committed_move("alias-size-changed", false);
    let original = base.join("card/b.png");
    let copy = base.join("out/b.png");
    std::fs::remove_file(&copy).unwrap();
    std::fs::hard_link(&original, &copy).unwrap();
    let link = base.join("fav.png");
    std::os::unix::fs::symlink(&original, &link).unwrap();
    let other = another_photo(&mut s, &base);
    s.execute("photo.relink", &json!({"id": other, "path": link.to_string_lossy()})).unwrap();
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    // The worker recorded the link while checking a.png, before comparing b.png with its copy.
    let file = std::fs::File::options().write(true).open(&original).unwrap();
    file.set_len(file.metadata().unwrap().len() + 1).unwrap();
    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    assert!(link.is_file(), "the file the other photo uses is still there");
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept[0].contains("another photo in the library uses it now"), "{kept:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Another mount of the same share can name an original under another identity. A photo given a file with the
/// original's name, size and modification time but another identity (here a separate copy stands in for the second
/// mount) keeps the original; one whose modification time differs is another file, and that original goes.
#[test]
fn a_file_named_like_an_original_with_its_size_and_time_keeps_it() {
    let (base, mut s, mut cleanup) = committed_move("alias-mount", false);
    let card = base.join("card");
    let mount = base.join("mount");
    std::fs::create_dir_all(&mount).unwrap();
    for name in ["a.png", "b.png"] {
        std::fs::copy(card.join(name), mount.join(name)).unwrap();
    }
    let at = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
    let set = |p: &Path, t| std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    set(&mount.join("a.png"), at(&card.join("a.png")));
    set(&mount.join("b.png"), at(&card.join("b.png")) - std::time::Duration::from_secs(3600));
    // (both files are reported to the worker: the photo was given one, then the other)
    let other = another_photo(&mut s, &base);
    for name in ["b.png", "a.png"] {
        s.execute("photo.relink", &json!({"id": other, "path": mount.join(name).to_string_lossy()})).unwrap();
    }
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("another photo")), "{kept:?}");
    assert_eq!(files_under(&card), ["a.png"], "the original that might be the relinked file stays");
    let _ = std::fs::remove_dir_all(&base);
}

/// A virtual copy made of a just-moved photo while the worker waits for a change under way has the photo's own copy for
/// its file: no original, so it reserves no name, and the originals still go.
#[test]
fn a_virtual_copy_of_a_just_moved_photo_does_not_keep_its_original() {
    let (base, mut s, mut cleanup) = committed_move("virtual-copy", false);
    let a = photo_id(&s, "a.png");
    s.selection = crate::Selection::single(lightcraft_catalog::PhotoId(a));
    // (made while the worker waits: its file is the photo's copy, no original, so it names none)
    let mut names = Vec::new();
    let reserved = s.reserve_move_keys(vec!["a.png".into(), "b.png".into()]).unwrap();
    let mut made = None;
    let (moved, kept) = run_moves_holding(reserved, &mut cleanup, || {
        let op = lightcraft_catalog::Op::SetLocal { id: lightcraft_catalog::PhotoId(a), local: false };
        s.move_names(&op, &mut names);
        made = Some(s.execute("photo.virtualCopy", &json!({"ids": [a]})));
    });
    made.unwrap().expect("a virtual copy is made");
    assert_eq!(names, ["a.png"], "the moved photo itself names its original, not its copy");
    assert_eq!(s.catalog.photos().count(), 3);
    assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
    assert!(files_under(&base.join("card")).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

/// A batch (a Copy as DNG) committed while a Move's worker removes an original, that restores a deleted photo whose DNG
/// is gone to the DNG the batch just wrote (a relink): it goes in at once, and as that file is no one's original, the
/// Move's originals still go.
#[test]
fn a_later_batch_restoring_to_its_own_copy_goes_in_and_keeps_no_original() {
    use crate::import::{ImportMode, ImportOptions, Organize};
    let (base, mut s, mut cleanup) = committed_move("later-relocate", false);
    let raw = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("c.nef"), &raw).unwrap();
    let card2 = base.join("card2");
    std::fs::create_dir_all(&card2).unwrap();
    std::fs::write(card2.join("c.nef"), &raw).unwrap();
    // a photo with the same raw, converted, deleted, whose DNG is gone
    let opts = |to: &str| ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(base.join(to).to_string_lossy().to_string()),
        organize: Organize::Flat,
        convert_dng: true,
        ..Default::default()
    };
    let r = crate::import::import_with(&mut s, &[elsewhere.join("c.nef").to_string_lossy().to_string()], &opts("lib")).unwrap();
    let deleted = lightcraft_catalog::PhotoId(r.imported[0]);
    let lightcraft_catalog::Source::File { path: old } = s.catalog.photo(deleted).unwrap().source.clone() else { panic!("a file") };
    s.execute("photo.delete", &json!({"ids": [deleted.0]})).unwrap();
    std::fs::remove_file(&old).unwrap();
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    let paths = [card2.join("c.nef").to_string_lossy().to_string()];
    let later = crate::import::import_with(&mut s, &paths, &opts("out")).map(|r| serde_json::to_value(r).unwrap());
    let later = later.expect("the later batch goes in at once");
    assert_eq!(len(&later, "restored"), 1, "{later}");
    let photo = s.catalog.photo(deleted).unwrap();
    assert!(!photo.deleted, "{later}");
    let lightcraft_catalog::Source::File { path } = &photo.source else { panic!("a file") };
    assert!(Path::new(path).starts_with(base.join("out")), "restored to the batch's DNG: {path}");
    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    assert_eq!((moved, kept.len()), (2, 0), "the earlier batch's originals still go: {kept:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo of `name` copied into `base/<into>` (a Copy import), then deleted and its file removed: restoring it gives a
/// photo a file that does not exist. Its id and its file.
fn deleted_photo_without_file(s: &mut Session, base: &Path, name: &str, seed: u8, into: &str) -> (u64, PathBuf) {
    let from = base.join(format!("from-{into}"));
    write_png(&from.join(name), seed);
    let copy =
        json!({"paths": [from.join(name).to_string_lossy()], "mode": "copy", "destination": base.join(into).to_string_lossy(), "organize": "flat"});
    let id = s.execute("library.import", &copy).unwrap()["imported"][0].as_u64().unwrap();
    let lightcraft_catalog::Source::File { path } = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().source.clone() else {
        panic!("a file")
    };
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    std::fs::remove_file(&path).unwrap();
    (id, PathBuf::from(path))
}

/// Photos restored from Recently Deleted whose files are gone (an unplugged drive): a file that is not there is no
/// original, so the originals stay only where such a file has their name (in any case), and the others still go.
#[test]
fn a_missing_file_given_to_another_photo_keeps_only_the_original_of_its_name() {
    let (base, mut s, mut cleanup) = committed_move("missing-report", false);
    let (x, _) = deleted_photo_without_file(&mut s, &base, "x.png", 31, "lib");
    let (a, _) = deleted_photo_without_file(&mut s, &base, "A.png", 32, "lib2");
    s.execute("photo.restore", &json!({"ids": [x, a]})).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png"], "the original named like the missing file stays");
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo restored to a file that can't be looked at for another reason than its absence (here a folder on its path
/// is a file; elsewhere no permission, or a drive that doesn't answer): it might be any original, so all stay.
#[cfg(unix)]
#[test]
fn a_file_given_to_another_photo_that_cannot_be_looked_at_keeps_the_originals() {
    let (base, mut s, mut cleanup) = committed_move("unreadable-report", false);
    let (x, _) = deleted_photo_without_file(&mut s, &base, "x.png", 33, "lib");
    std::fs::remove_dir_all(base.join("lib")).unwrap();
    std::fs::write(base.join("lib"), b"not a folder").unwrap();
    s.execute("photo.restore", &json!({"ids": [x]})).unwrap();
    let (moved, kept) = run_moves_elsewhere(&mut cleanup, false);
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(kept.iter().all(|k| k.contains("could not be looked at")), "{kept:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// The files a test's library points at and those on disk under `base`, to tell that a refused change moved nothing.
fn holdings(s: &Session, base: &Path) -> (Vec<String>, Vec<String>) {
    (photo_paths(s), files_under(base))
}

/// While the worker removes the original `card/a.png` (held right before its unlink), changes run on the window's
/// thread: those that name no original being removed go in at once (rename, move to folder, undo and redo of another
/// photo; an import of another folder; Convert to DNG of another raw), and those that name it are refused ("try
/// again") before any file is moved or anything catalogued: a rename or move to folder of its photo, the undo of a
/// rename that gave another photo its name, a browsed record of it, a conversion of a raw of its name. Once it is
/// removed, the other original goes as usual.
#[test]
fn only_changes_that_name_the_original_being_removed_are_refused() {
    let (base, mut s, mut cleanup) = committed_move("at-unlink", false);
    let a = photo_id(&s, "a.png");
    let other = another_photo(&mut s, &base);
    // a raw (as the library knows it) with another name, and one with the original's
    let raw = |s: &mut Session, path: &Path| {
        std::fs::write(path, b"not really a raw").unwrap();
        let id = s.catalog.alloc_photo_id();
        let mut p =
            lightcraft_catalog::Photo::new(id, lightcraft_catalog::Source::File { path: path.to_string_lossy().into() }, "r", "NEF", 1, 1, "");
        p.kind = lightcraft_catalog::MediaKind::Raw;
        s.commit("Import", lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id.0
    };
    std::fs::create_dir_all(base.join("raws")).unwrap();
    let raw_other = raw(&mut s, &base.join("raws").join("r.nef"));
    let raw_named = raw(&mut s, &base.join("raws").join("A.PNG"));
    let pics = base.join("pics");
    write_png(&pics.join("p.png"), 42);
    std::fs::create_dir_all(base.join("moved")).unwrap();

    // a photo renamed to the original's name before the worker started (the last step to undo)
    let from = base.join("elsewhere2");
    write_png(&from.join("y.png"), 41);
    let copy = json!({"paths": [from.to_string_lossy()], "mode": "copy", "destination": base.join("lib2").to_string_lossy(), "organize": "flat"});
    let y = s.execute("library.import", &copy).unwrap()["imported"][0].as_u64().unwrap();
    s.execute("photo.rename", &json!({"ids": [y], "template": "a"})).unwrap();
    assert_eq!(files_under(&base.join("lib2")), ["a.png"]);
    // (another file than the original, which the worker can tell by its time: it removes the original)
    let renamed = std::fs::File::options().write(true).open(base.join("lib2").join("a.png")).unwrap();
    renamed.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    let refused = |s: &mut Session, cmd: &str, args: Value| {
        let (before, commits) = (holdings(s, &base), s.commits());
        let e = s.execute(cmd, &args).expect_err(cmd).to_string();
        assert!(e.contains("Try again"), "{cmd}: {e}");
        assert_eq!((holdings(s, &base), s.commits()), (before, commits), "{cmd} moved or catalogued nothing");
    };
    // (the files moved are counted: one moved and moved back would leave the same holdings)
    let fs = CountingFs::default();
    let (before, commits) = (holdings(&s, &base), s.commits());
    let e = s.undo_step_with(&fs).expect_err("the undo of the rename to the original's name").to_string();
    assert!(e.contains("Try again"), "{e}");
    let plans = s.plan_rename(&[lightcraft_catalog::PhotoId(a)], "kept", 1);
    let e = s.apply_rename_with(&fs, &plans).expect_err("a rename of the photo whose original is being removed").to_string();
    assert!(e.contains("Try again"), "{e}");
    assert_eq!(fs.moves.get(), 0, "no file was moved");
    assert_eq!((holdings(&s, &base), s.commits()), (before, commits), "nothing was moved or catalogued");
    refused(&mut s, "edit.undo", json!({}));
    refused(&mut s, "photo.rename", json!({"ids": [a], "template": "kept"}));
    refused(&mut s, "photo.moveToFolder", json!({"ids": [a], "folder": base.join("moved").to_string_lossy()}));
    refused(&mut s, "library.import", json!({"paths": [base.join("card").join("a.png").to_string_lossy()], "local": true}));
    refused(&mut s, "photo.convertToDng", json!({"ids": [raw_named]}));
    assert!(!files_under(&base.join("raws")).iter().any(|f| f.ends_with(".dng")), "no DNG was written");

    s.execute("photo.rename", &json!({"ids": [other], "template": "z"})).expect("a rename of another photo");
    assert!(files_under(&base.join("lib")).contains(&"z.png".to_string()));
    s.execute("edit.undo", &json!({})).expect("its undo");
    s.execute("edit.redo", &json!({})).expect("its redo");
    s.execute("photo.moveToFolder", &json!({"ids": [other], "folder": base.join("moved").to_string_lossy()})).expect("a move to folder");
    assert_eq!(files_under(&base.join("moved")), ["z.png"]);
    let r = s.execute("library.import", &json!({"paths": [pics.to_string_lossy()]})).expect("an import of another folder");
    assert_eq!(len(&r, "imported"), 1, "{r}");
    let r = s.execute("photo.convertToDng", &json!({"ids": [raw_other]})).expect("a conversion of another raw");
    assert_eq!(r["skipped"].as_array().map(Vec::len), Some(1), "it got as far as reading the raw: {r}");

    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
    assert!(files_under(&base.join("card")).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

/// The real file system, counting the files it moves, copies or removes.
#[derive(Default)]
struct CountingFs {
    moves: std::cell::Cell<usize>,
}

impl CountingFs {
    fn count(&self) {
        self.moves.set(self.moves.get() + 1);
    }
}

impl crate::rename::MoveFs for CountingFs {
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
        self.count();
        crate::rename::RealFs.rename_no_replace(a, b)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.count();
        crate::rename::RealFs.respell(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.count();
        crate::rename::RealFs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        self.count();
        crate::rename::RealFs.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        crate::rename::RealFs.stem_sibling(sidecar)
    }
}

/// A file system that, at the first file it moves, starts a Move's worker and waits until it has passed over the
/// original `a.png` (a change under way reserved its name), then moves as the real one does.
struct StartsTheWorker {
    moves: std::sync::Mutex<Option<crate::import::MoveFiles>>,
    worker: std::sync::Mutex<Option<std::thread::JoinHandle<crate::import::MovesDone>>>,
}

impl StartsTheWorker {
    fn start(&self) {
        let Some(mut moves) = self.moves.lock().unwrap().take() else { return };
        let (waits, waiting) = std::sync::mpsc::channel();
        moves.hook(move |stage, path| {
            if stage == crate::import::MoveStage::Waiting && path.ends_with("a.png") {
                let _ = waits.send(());
            }
        });
        *self.worker.lock().unwrap() = Some(std::thread::spawn(move || moves.run(crate::import::MoveThread::Worker, &|| false)));
        waiting.recv_timeout(std::time::Duration::from_secs(60)).expect("the worker passes over the original being renamed");
    }
}

impl crate::rename::MoveFs for StartsTheWorker {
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
        self.start();
        crate::rename::RealFs.rename_no_replace(a, b)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.start();
        crate::rename::RealFs.respell(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.start();
        crate::rename::RealFs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        crate::rename::RealFs.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        crate::rename::RealFs.stem_sibling(sidecar)
    }
}

/// The reverse: a rename of a moved photo is under way (its names reserved, its file being moved) when the worker
/// reaches that photo's original. The worker passes over it, removes the other, comes back once the rename is
/// committed and reported, and keeps the original; the rename went through.
#[test]
fn a_change_under_way_when_the_worker_reaches_its_original_is_waited_for() {
    let (base, mut s, mut cleanup) = committed_move("under-way", false);
    let a = lightcraft_catalog::PhotoId(photo_id(&s, "a.png"));
    let fs = StartsTheWorker { moves: std::sync::Mutex::new(cleanup.take_moves()), worker: std::sync::Mutex::new(None) };
    let plans = s.plan_rename(&[a], "renamed", 1);
    assert_eq!(s.apply_rename_with(&fs, &plans).expect("the rename goes through"), 1);
    let worker = fs.worker.lock().unwrap().take().expect("the rename moved a file");
    let (moved, kept) = outcome(worker.join().unwrap());
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept[0].contains("relinked"), "{kept:?}");
    assert_eq!(files_under(&base.join("card")), ["a.png"]);
    assert_eq!(files_under(&base.join("out")), ["b.png", "renamed.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A Copy batch that restores a deleted photo whose file had the name of the original being removed at that moment is
/// refused ("try again"): nothing is catalogued, and the copies it wrote are taken back, as for a cancelled import.
#[test]
fn a_refused_copy_batch_leaves_no_copies_behind() {
    let (base, mut s, mut cleanup) = committed_move("refused-copy", false);
    // a deleted photo once called a.png whose file is gone, with the bytes of the next batch's first file
    let (deleted, _) = deleted_photo_without_file(&mut s, &base, "a.png", 51, "lib");
    let card2 = base.join("card2");
    write_png(&card2.join("same.png"), 51);
    write_png(&card2.join("new.png"), 52);
    let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
    let photos = s.catalog.photos().count();
    let copy = json!({"paths": [card2.to_string_lossy()], "mode": "copy", "destination": base.join("out2").to_string_lossy(), "organize": "flat"});
    let e = s.execute("library.import", &copy).expect_err("the restore names the original being removed");
    assert!(e.to_string().contains("Try again"), "{e}");
    assert_eq!(s.catalog.photos().count(), photos, "nothing was catalogued");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(deleted)).unwrap().deleted);
    assert!(files_under(&base.join("out2")).is_empty(), "no copies were left: {:?}", files_under(&base.join("out2")));
    assert_eq!(files_under(&card2), ["new.png", "same.png"]);
    drop(go);
    let (moved, kept) = outcome(worker.join().unwrap());
    assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
    let r = s.execute("library.import", &copy).expect("once the removal is over");
    assert_eq!((len(&r, "imported"), len(&r, "restored")), (1, 1), "{r}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A Move run in place, on the thread that owns the session (the CLI, MCP, the control channel), never waits for a
/// change under way: a change that reserved an original's name ends on that same thread. Here Move Files to Trash of a
/// library photo whose file is `x.png` was planned (it holds the name from then until its commit), and the plan is held
/// by another thread, as the window's survey and work threads hold it; a Move import of another `x.png` comes back
/// while the Trash still holds the name, with that original kept and why; another original of the same run, `y.png`,
/// whose name nothing reserves, is still moved. Issue #5353 (review: the window froze for good when an import from the
/// control channel met a running Trash).
#[test]
fn a_move_run_in_place_keeps_an_original_whose_name_a_change_under_way_reserved() {
    let (base, mut s, _waiting) = committed_move("in-place-reserved", false);
    // (the system's Trash isn't there on every system; the plan is only held, never run)
    s.trash = std::sync::Arc::new(PlanOnlyBin);
    let other = another_photo(&mut s, &base);
    let plan = crate::trash_job::TrashPlan::new(&s, &[lightcraft_catalog::PhotoId(other)], "photo.trashFiles").unwrap();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _ = released.recv_timeout(std::time::Duration::from_secs(30));
        drop(plan);
    });
    let card2 = base.join("card2");
    write_png(&card2.join("x.png"), 31);
    write_png(&card2.join("y.png"), 32);
    let p = json!({"paths": [card2.to_string_lossy()], "mode": "move", "destination": base.join("out2").to_string_lossy(), "organize": "flat"});
    let r = s.execute("library.import", &p).expect("the import goes in");
    let held = !holder.is_finished();
    let _ = release.send(());
    holder.join().unwrap();
    assert!(held, "the import came back while the Trash still held the name: {r}");
    assert_eq!((len(&r, "imported"), len(&r, "moved"), len(&r, "kept")), (2, 1, 1), "{r}");
    assert!(r["kept"][0]["path"].as_str().unwrap().ends_with("x.png"), "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("a change under way"), "{r}");
    assert_eq!(files_under(&card2), ["x.png"], "the reserved original stays, the other one is moved");
    assert_eq!(files_under(&base.join("out2")), ["x.png", "y.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A Trash that takes nothing: a plan made with it holds its names on every system.
struct PlanOnlyBin;

impl crate::trash::Bin for PlanOnlyBin {
    fn trash(&self, _path: &Path) -> Result<Option<PathBuf>, crate::trash::BinError> {
        Err(crate::trash::BinError::Failed("this Trash takes nothing".into()))
    }
}

/// A cancel that comes between two originals (set as the first one is unlinked) keeps the second: the worker reads the
/// flag before each original, not once per batch, and the kept one says the import was stopped. Issue #5353 (review:
/// cover a cancel between two originals).
#[test]
fn a_cancel_between_two_originals_keeps_the_second() {
    let (base, _s, mut cleanup) = committed_move("cancel-between", false);
    let mut moves = cleanup.take_moves().expect("the batch left originals to remove");
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let set = cancel.clone();
    moves.hook(move |stage, _| {
        if stage == crate::import::MoveStage::Unlink {
            set.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let stopped = move || cancel.load(std::sync::atomic::Ordering::SeqCst);
    let done = std::thread::spawn(move || moves.run(crate::import::MoveThread::Worker, &stopped)).join().unwrap();
    let (moved, kept) = outcome(done);
    assert_eq!((moved, kept.len()), (1, 1), "{kept:?}");
    assert!(kept[0].contains("stopped"), "{kept:?}");
    assert_eq!(files_under(&base.join("card")).len(), 1, "the second original stays");
    assert_eq!(files_under(&base.join("out")), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// A Trash that is a folder, or with `erase` a disk without one whose files are erased (as approved), that races a
/// Move's worker for `a.png`: right before it takes that file it starts the worker (`moves`) and lets the file go only
/// once the worker has compared the original and either waits for it (a change under way reserved its name) or is
/// right before its unlink, which it reaches again only after the file went. Other files go at once.
struct RacingBin {
    dir: PathBuf,
    erase: bool,
    moves: std::sync::Mutex<Option<crate::import::MoveFiles>>,
    worker: std::sync::Mutex<Option<std::thread::JoinHandle<crate::import::MovesDone>>>,
    /// Where the worker was when the file went.
    seen: std::sync::Mutex<Option<crate::import::MoveStage>>,
    /// The files offered to it.
    calls: std::sync::atomic::AtomicUsize,
}

impl RacingBin {
    fn new(base: &Path, erase: bool, moves: Option<crate::import::MoveFiles>) -> std::sync::Arc<Self> {
        std::fs::create_dir_all(base.join("bin")).unwrap();
        std::sync::Arc::new(RacingBin {
            dir: base.join("bin"),
            erase,
            moves: std::sync::Mutex::new(moves),
            worker: std::sync::Mutex::new(None),
            seen: std::sync::Mutex::new(None),
            calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// Start the worker if `path` is `a.png` and wait until it is there; dropping the answer lets it go on.
    fn race(&self, path: &Path) -> Option<std::sync::mpsc::Sender<()>> {
        if path.file_name().is_none_or(|n| n != "a.png") {
            return None;
        }
        let mut moves = self.moves.lock().unwrap().take()?;
        let (arrived, at) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(Some((arrived, gate)));
        moves.hook(move |stage, p| {
            if p.file_name().is_some_and(|n| n == "a.png")
                && let Some((arrived, gate)) = held.lock().unwrap().take()
            {
                let _ = arrived.send(stage);
                let _ = gate.recv_timeout(std::time::Duration::from_secs(60));
            }
        });
        *self.worker.lock().unwrap() = Some(std::thread::spawn(move || moves.run(crate::import::MoveThread::Worker, &|| false)));
        let stage = at.recv_timeout(std::time::Duration::from_secs(60)).expect("the worker compared a.png");
        *self.seen.lock().unwrap() = Some(stage);
        Some(go)
    }

    fn worker(&self) -> (usize, Vec<String>) {
        let worker = self.worker.lock().unwrap().take().expect("the worker was started");
        outcome(worker.join().unwrap())
    }
}

impl crate::trash::Bin for RacingBin {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, crate::trash::BinError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.erase {
            return Err(crate::trash::BinError::NoTrash);
        }
        let _go = self.race(path);
        let to = self.dir.join(path.file_name().unwrap());
        std::fs::rename(path, &to).map_err(|e| crate::trash::BinError::Failed(e.to_string()))?;
        Ok(Some(to))
    }

    fn erase(&self, path: &Path) -> std::io::Result<()> {
        let _go = self.race(path);
        std::fs::remove_file(path)
    }

    fn trash_here(&self, _folder: &Path) -> crate::trash::TrashHere {
        if self.erase { crate::trash::TrashHere::No } else { crate::trash::TrashHere::Unknown }
    }
}

/// Move Files to Trash of `ids` as the command does, erasing files on a disk without a Trash.
fn trash_photos(s: &mut Session, ids: &[u64]) -> crate::Result<Value> {
    s.selection.ids = ids.iter().map(|i| lightcraft_catalog::PhotoId(*i)).collect();
    s.selection.active = s.selection.ids.first().copied();
    s.execute("photo.trashFiles", &json!({"ids": ids, "noTrash": "delete"}))
}

/// While the worker removes the original `card/a.png` (held right before its unlink), Move Files to Trash of its
/// photo, whose file is that original's copy, is refused ("try again") with no file offered to the Trash or erased and
/// nothing catalogued; an unrelated photo goes to the Trash at once. Once the original is removed, the photo's copy
/// can go. Issue #5353 (review: the Trash worker took its file before the catalog heard of it).
#[test]
fn trash_of_a_photo_whose_original_is_being_removed_is_refused_and_another_goes() {
    for erase in [false, true] {
        let (base, mut s, mut cleanup) = committed_move(if erase { "erase-at-unlink" } else { "trash-at-unlink" }, false);
        let a = photo_id(&s, "a.png");
        let other = another_photo(&mut s, &base);
        let bin = RacingBin::new(&base, erase, None);
        s.trash = bin.clone();
        let (go, worker) = worker_at_unlink(&mut cleanup, "a.png");
        let commits = s.commits();
        let e = trash_photos(&mut s, &[a]).expect_err("its original is being removed").to_string();
        assert!(e.contains("Try again"), "{e}");
        assert_eq!(bin.calls.load(std::sync::atomic::Ordering::SeqCst), 0, "no file was offered to the Trash");
        assert_eq!(files_under(&base.join("out")), ["a.png", "b.png"], "erase {erase}");
        assert_eq!(s.commits(), commits, "nothing was catalogued");
        let r = trash_photos(&mut s, &[other]).expect("an unrelated photo goes at once");
        assert_eq!(r["removed"], 1, "{r}");
        assert!(files_under(&base.join("lib")).is_empty(), "its file went: erase {erase}");
        drop(go);
        let (moved, kept) = outcome(worker.join().unwrap());
        assert_eq!((moved, kept.len()), (2, 0), "{kept:?}");
        let r = trash_photos(&mut s, &[a]).expect("once the original is removed");
        assert_eq!(r["removed"], 1, "{r}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// The reverse: Move Files to Trash of a just moved photo is under way (it reserved the names before touching a file)
/// when the worker compares that photo's original. The worker passes over it, removes the other original, and comes
/// back only once the Trash is committed, then sees the photo left and keeps its original: never are both the copy
/// (in the Trash, or erased) and the original gone. Issue #5353.
#[test]
fn a_trash_under_way_when_the_worker_reaches_its_original_is_waited_for() {
    for erase in [false, true] {
        let (base, mut s, mut cleanup) = committed_move(if erase { "erase-under-way" } else { "trash-under-way" }, false);
        let a = photo_id(&s, "a.png");
        let bin = RacingBin::new(&base, erase, cleanup.take_moves());
        s.trash = bin.clone();
        let r = trash_photos(&mut s, &[a]).expect("the Trash goes through");
        assert_eq!(r["removed"], 1, "{r}");
        let (moved, kept) = bin.worker();
        assert_eq!(files_under(&base.join("card")), ["a.png"], "the original stays: erase {erase}, {kept:?}");
        assert_eq!(*bin.seen.lock().unwrap(), Some(crate::import::MoveStage::Waiting), "the worker waited for the Trash");
        assert_eq!((moved, kept.len()), (1, 1), "erase {erase}: {kept:?}");
        assert!(kept[0].contains("removed"), "{kept:?}");
        assert_eq!(files_under(&base.join("out")), ["b.png"]);
        assert_eq!(files_under(&base.join("bin")), if erase { vec![] } else { vec!["a.png".to_string()] });
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// [`files_that_change_after_the_comparison_keep_the_original`] for copies placed as hard links (the same file under
/// two names): a copy removed while the worker waits takes one of the two names, and the original, compared with it,
/// stays. Issue #5353 (review: cover both link and copy).
#[cfg(unix)]
#[test]
fn a_linked_copy_removed_after_the_comparison_keeps_the_original() {
    use crate::import::{ImportJob, ImportMode, ImportOptions, Organize};
    use std::os::unix::fs::MetadataExt;
    let base = temp_dir("recheck-link");
    let card = base.join("card");
    write_png(&card.join("a.png"), 21);
    write_png(&card.join("b.png"), 22);
    let mut s = session();
    let opts = ImportOptions {
        mode: ImportMode::Move,
        destination: Some(base.join("out").to_string_lossy().to_string()),
        organize: Organize::Flat,
        ..Default::default()
    };
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let prepared = job.prepare(&[card.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
    let mut cleanup = crate::import::ImportCleanup::default();
    let r = crate::import::commit_batch(&mut s, &job.opts, job.now(), prepared, &mut cleanup).unwrap();
    assert_eq!(r.imported.len(), 2);
    let out = base.join("out");
    let ino = |p: PathBuf| std::fs::metadata(p).unwrap().ino();
    assert_eq!(ino(out.join("a.png")), ino(card.join("a.png")), "placed as a link");
    let (moved, kept) = run_moves_with_claim_held(&s, &mut cleanup, || {
        std::fs::remove_file(out.join("a.png")).unwrap();
        std::fs::remove_file(out.join("b.png")).unwrap();
    });
    assert_eq!((moved, kept.len()), (0, 2), "{kept:?}");
    assert!(kept.iter().any(|k| k.contains("after it was compared")), "{kept:?}");
    assert_eq!(files_under(&card), ["a.png", "b.png"]);
    let _ = std::fs::remove_dir_all(&base);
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
            // (the added photo's original goes on the Move's worker, issue #5353)
            let moves = cleanup.take_moves().expect("the added photo's original waits for the worker");
            let moved = std::thread::spawn(move || moves.run(crate::import::MoveThread::Worker, &|| false).moved.len()).join().unwrap();
            assert_eq!((report.moved.len(), moved, report.duplicates.len()), (0, 1, 1), "{case}");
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

/// A Move removes its original only while the copy that proves it survives is a file of its own: a placed copy, a
/// sidecar's copy or a backup replaced by a symbolic link back to the original (same bytes, read through the link) keeps
/// the original. A hard link is one file under two names and still lets it go.
#[cfg(unix)]
#[test]
fn a_copy_that_is_a_link_back_to_the_original_keeps_it() {
    use crate::import_move::{backup_compared, finish, finish_sidecars, place};
    use std::os::unix::fs::symlink;
    // the placed photo
    let base = temp_dir("dst-link-to-src");
    let (card, dest) = (base.join("card"), base.join("dest"));
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(card.join("x.jpg"), b"photo bytes").unwrap();
    std::fs::write(card.join("x.xmp"), xmp(2)).unwrap();
    inject(Fault::NoLink);
    let placed = place(&card.join("x.jpg"), &dest, "x.jpg", true).unwrap();
    inject(Fault::None);
    std::fs::remove_file(&placed.dst).unwrap();
    symlink(card.join("x.jpg"), &placed.dst).unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(card.join("x.jpg")).unwrap(), b"photo bytes");
    // its sidecar
    std::fs::remove_file(&placed.dst).unwrap();
    std::fs::write(&placed.dst, b"photo bytes").unwrap();
    let sidecar = dest.join("x.xmp");
    std::fs::remove_file(&sidecar).unwrap();
    symlink(card.join("x.xmp"), &sidecar).unwrap();
    finish(&placed).unwrap();
    assert_eq!(finish_sidecars(&placed, None).len(), 1);
    assert_eq!(std::fs::read_to_string(card.join("x.xmp")).unwrap(), xmp(2));
    let _ = std::fs::remove_dir_all(&base);

    // a backup that is a link to the original
    let base = temp_dir("backup-link-to-src");
    let (card, dest, bk) = (base.join("card"), base.join("dest"), base.join("bk"));
    std::fs::create_dir_all(&card).unwrap();
    std::fs::create_dir_all(&bk).unwrap();
    std::fs::write(card.join("x.jpg"), b"photo bytes").unwrap();
    inject(Fault::NoLink);
    let placed = place(&card.join("x.jpg"), &dest, "x.jpg", true).unwrap();
    inject(Fault::None);
    symlink(card.join("x.jpg"), bk.join("x.jpg")).unwrap();
    assert!(backup_compared(&placed, &bk.join("x.jpg")).is_err());
    // a real backup copy, and a hard-linked placed copy, still let the original go
    std::fs::remove_file(bk.join("x.jpg")).unwrap();
    std::fs::write(bk.join("x.jpg"), b"photo bytes").unwrap();
    assert!(backup_compared(&placed, &bk.join("x.jpg")).is_ok());
    std::fs::remove_file(&placed.dst).unwrap();
    std::fs::hard_link(card.join("x.jpg"), &placed.dst).unwrap();
    finish(&placed).unwrap();
    assert!(!card.join("x.jpg").exists());
    assert_eq!(std::fs::read(&placed.dst).unwrap(), b"photo bytes");
    let _ = std::fs::remove_dir_all(&base);
}
