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

/// Verify that changed copies never cause the original import to be removed.
#[test]
fn finish_keeps_the_original_when_the_copy_changed_to_the_same_length() {
    use crate::import_move::{finish, place};
    let base = temp_dir("finish-recheck");
    let (src, dest) = (base.join("card/IMG_1.jpg"), base.join("dest"));
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, b"original bytes").unwrap();
    inject(Fault::NoLink);
    let placed = place(&src, &dest, "IMG_1.jpg").unwrap();
    // unchanged copy: the original goes
    assert!(finish(&placed).is_ok());
    assert!(!src.exists());
    // a copy replaced by other bytes of the same length: the original stays
    std::fs::write(&src, b"original bytes").unwrap();
    let placed = place(&src, &dest, "IMG_1.jpg").unwrap();
    std::fs::write(&placed.dst, b"different byte").unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"original bytes");
    // an original edited meanwhile to other bytes of the same length: it stays too
    let placed = place(&src, &dest, "IMG_1.jpg").unwrap();
    std::fs::write(&src, b"edited  bytes!").unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"edited  bytes!");
    inject(Fault::None);
    let _ = std::fs::remove_dir_all(&base);
}

/// A confined same-volume move may remove a source with exactly one placed hard-link name.
#[test]
fn a_confined_move_removes_its_placed_photo_and_sidecar_hard_links() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::import_move::{finish, place};
    let base = temp_dir("move-hard-links-confined");
    let root = base.join("root");
    let src = root.join("card/a.png");
    let dst_dir = root.join("library");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    write_png(&src, 1);
    let sidecar = src.with_extension("png.xmp");
    std::fs::write(&sidecar, xmp(1)).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let placed = confine(Some(&roots), || place(&src, &dst_dir, "a.png")).unwrap();
    assert!(lightcraft_catalog::safe_file::same_file(&src, &placed.dst), "the photo was linked on the same volume");
    assert!(lightcraft_catalog::safe_file::same_file(&sidecar, &placed.sidecars[0].dst), "the sidecar was linked too");
    assert!(confine(Some(&roots), || finish(&placed)).unwrap().is_empty());
    assert!(!src.exists() && !sidecar.exists(), "both source names were removed");
    assert!(placed.dst.exists() && placed.sidecars[0].dst.exists(), "both placed files remain");
    let _ = std::fs::remove_dir_all(&base);
}

/// A third hard-link name outside the roots keeps a placed sidecar's source in place.
#[test]
fn a_confined_move_keeps_a_sidecar_with_an_unknown_hard_link_name() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::import_move::{finish, place};
    let base = temp_dir("move-hard-link-escape");
    let root = base.join("root");
    let outside = base.join("outside");
    let src = root.join("card/a.png");
    let dst_dir = root.join("library");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    write_png(&src, 1);
    let sidecar = src.with_extension("png.xmp");
    std::fs::write(&sidecar, xmp(1)).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let placed = confine(Some(&roots), || place(&src, &dst_dir, "a.png")).unwrap();
    let unknown = outside.join("a.png.xmp");
    std::fs::hard_link(&sidecar, &unknown).unwrap();
    let kept = confine(Some(&roots), || finish(&placed)).unwrap();
    assert!(!src.exists(), "the photo pair is wholly inside the roots and is removed");
    assert!(sidecar.exists() && unknown.exists(), "the sidecar's untrusted third name is preserved");
    assert!(kept.iter().any(|(_, why)| why.contains("has 3 names")), "{kept:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A sidecar link leading out of the automation roots stops the move, and nothing is left behind.
#[cfg(unix)]
#[test]
fn a_sidecar_link_out_of_the_roots_stops_the_move_and_leaves_nothing() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::import_move::place;
    let base = temp_dir("sidecar-link");
    let (root, dst, outside) = (base.join("root"), base.join("root/dst"), base.join("outside"));
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let secret = outside.join("secret.xmp");
    std::fs::write(&secret, xmp(5)).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    // the source's sidecar is the link
    let a = root.join("src/a.png");
    write_png(&a, 1);
    std::os::unix::fs::symlink(&secret, root.join("src/a.png.xmp")).unwrap();
    assert!(confine(Some(&roots), || place(&a, &dst, "a.png")).is_err());
    assert!(!dst.exists(), "refused before anything is placed");

    // a sidecar is already at the destination, and it's the link
    let b = root.join("src/b.png");
    write_png(&b, 2);
    std::fs::write(root.join("src/b.png.xmp"), xmp(1)).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::os::unix::fs::symlink(&secret, dst.join("b.png.xmp")).unwrap();
    assert!(confine(Some(&roots), || place(&b, &dst, "b.png")).is_err());
    assert!(!dst.join("b.png").exists(), "the placed photo is rolled back");

    assert!(a.is_file() && b.is_file(), "the sources stay");
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), xmp(5));
    let _ = std::fs::remove_dir_all(&base);
}

/// Moving a link from outside the write root would remove the link, outside the write root.
#[cfg(unix)]
#[test]
fn a_link_from_outside_the_roots_is_not_moved_or_removed() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::import_move::{finish, place};
    let base = temp_dir("link-from-outside");
    let (root, dst, outside) = (base.join("root"), base.join("root/dst"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    write_png(&root.join("target.png"), 1);
    let link = outside.join("a.png");
    std::os::unix::fs::symlink(root.join("target.png"), &link).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    assert!(confine(Some(&roots), || place(&link, &dst, "a.png")).is_err());
    assert!(!dst.exists(), "nothing is placed");
    // placed before the roots came into force: the removal is still refused
    let placed = place(&link, &dst, "a.png").unwrap();
    assert!(confine(Some(&roots), || finish(&placed)).is_err());
    assert!(link.symlink_metadata().is_ok(), "the link stays");
    let _ = std::fs::remove_dir_all(&base);
}

/// Planning a rename asks whether names are taken in the photo's folder: not outside the roots.
#[test]
fn a_rename_of_a_photo_outside_the_roots_is_refused_before_it_is_planned() {
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("rename-outside");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    let photo = outside.join("a.png");
    write_png(&photo, 1);
    let mut s = session();
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].clone();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    for cmd in ["photo.renamePreview", "photo.rename"] {
        let e = confine(Some(&roots), || s.execute(cmd, &json!({"ids": [id], "template": "new"}))).expect_err(cmd);
        assert!(e.to_string().contains("outside the read root"), "{cmd}: {e}");
    }
    assert!(photo.is_file());
    let _ = std::fs::remove_dir_all(&base);
}

/// Renaming a folder link or saving a sidecar through a link acts where the link stands: outside.
#[cfg(unix)]
#[test]
fn folder_renames_and_sidecars_refuse_a_link_standing_outside_the_roots() {
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("writers-link");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    write_png(&root.join("target.png"), 1);
    std::fs::write(root.join("kept.xmp"), xmp(1)).unwrap();
    let dir_link = outside.join("backdir");
    let photo_link = outside.join("a.png");
    let sidecar_link = outside.join("a.png.xmp");
    std::os::unix::fs::symlink(root.join("sub"), &dir_link).unwrap();
    std::os::unix::fs::symlink(root.join("target.png"), &photo_link).unwrap();
    std::os::unix::fs::symlink(root.join("kept.xmp"), &sidecar_link).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let text = |p: &Path| p.to_string_lossy().to_string();

    let to = text(&root.join("moved"));
    let e = confine(Some(&roots), || crate::cmd::browse::rename_folder_on_disk(&text(&dir_link), &to)).unwrap_err();
    assert!(e.contains("outside the write root"), "{e}");
    assert!(dir_link.symlink_metadata().is_ok() && !root.join("moved").exists());

    let mut s = session();
    let id = confine(Some(&roots), || s.execute("library.import", &json!({"paths": [text(&photo_link)]}))).unwrap()["imported"][0].as_u64().unwrap();
    let e = confine(Some(&roots), || s.save_sidecar(lightcraft_catalog::PhotoId(id))).expect_err("a sidecar outside");
    assert!(e.to_string().contains("outside the write root"), "{e}");
    assert_eq!(std::fs::read_to_string(root.join("kept.xmp")).unwrap(), xmp(1));
    assert!(sidecar_link.symlink_metadata().unwrap().file_type().is_symlink());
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

/// A placed pair is judged by its paths before either file is opened: a source swapped for a link out
/// of the roots is refused outright, not compared with the copy, so no answer says whether the
/// bytes outside match.
#[cfg(unix)]
#[test]
fn finish_checks_the_paths_before_comparing_the_bytes() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::import_move::{finish, place};
    let base = temp_dir("finish-paths-first");
    let (root, outside) = (base.join("root"), base.join("outside"));
    let (src, dst_dir) = (root.join("card/a.png"), root.join("library"));
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    write_png(&src, 1);
    let sidecar = src.with_extension("png.xmp");
    std::fs::write(&sidecar, xmp(1)).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let placed = confine(Some(&roots), || place(&src, &dst_dir, "a.png")).unwrap();
    // the source photo becomes a link to a file outside whose bytes differ
    let secret = outside.join("secret.png");
    write_png(&secret, 2);
    std::fs::remove_file(&src).unwrap();
    std::os::unix::fs::symlink(&secret, &src).unwrap();
    let e = confine(Some(&roots), || finish(&placed)).unwrap_err();
    assert!(e.contains("automation") && !e.contains("missing or changed"), "{e}");
    assert!(secret.is_file() && src.symlink_metadata().is_ok(), "nothing was removed");
    // a sidecar swapped the same way is kept, and the reason is the refusal
    let (src2, dst2) = (root.join("card2/b.png"), root.join("library2"));
    std::fs::create_dir_all(&dst2).unwrap();
    write_png(&src2, 3);
    let sidecar2 = src2.with_extension("png.xmp");
    std::fs::write(&sidecar2, xmp(2)).unwrap();
    let placed2 = confine(Some(&roots), || place(&src2, &dst2, "b.png")).unwrap();
    let secret_xmp = outside.join("secret.xmp");
    std::fs::write(&secret_xmp, "not the same").unwrap();
    std::fs::remove_file(&sidecar2).unwrap();
    std::os::unix::fs::symlink(&secret_xmp, &sidecar2).unwrap();
    let kept = confine(Some(&roots), || finish(&placed2)).unwrap();
    assert!(kept.len() == 1 && kept[0].1.contains("automation") && !kept[0].1.contains("missing or changed"), "{kept:?}");
    assert!(secret_xmp.is_file());
    let _ = std::fs::remove_dir_all(&base);
}

/// An original outside the roots gets one answer from a sidecar save and a move to a folder, whether the
/// file is there or not: neither says what is outside.
#[test]
fn an_original_outside_the_roots_is_refused_the_same_whether_or_not_it_is_there() {
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("probe-original");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("dest")).unwrap();
    let photo = outside.join("a.png");
    write_png(&photo, 1);
    let mut s = session();
    let id = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap()["imported"][0].as_u64().unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let dest = root.join("dest").to_string_lossy().to_string();
    let ask = |s: &mut Session| {
        let sidecar = confine(Some(&roots), || s.save_sidecar(lightcraft_catalog::PhotoId(id))).expect_err("a sidecar outside").to_string();
        let moved = confine(Some(&roots), || s.execute("photo.moveToFolder", &json!({"ids": [id], "folder": dest}))).expect_err("a move outside");
        (sidecar, moved.to_string())
    };
    let there = ask(&mut s);
    std::fs::remove_file(&photo).unwrap();
    let gone = ask(&mut s);
    assert_eq!(there, gone, "{there:?} / {gone:?}");
    assert!(there.0.contains("outside the") && there.1.contains("outside the"), "{there:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// The rename planner asks the disk whether a name is taken: below a folder outside the roots it
/// hears "no", whether or not the name is there, and inside them it hears the truth.
#[test]
fn rename_probes_say_nothing_of_a_folder_outside_the_roots() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::rename::{MoveFs, RealFs};
    let base = temp_dir("probe-names");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    write_png(&outside.join("there.png"), 1);
    write_png(&root.join("here.png"), 2);
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    confine(Some(&roots), || {
        for name in ["there.png", "gone.png"] {
            assert!(!RealFs.exists(&outside.join(name)) && !RealFs.is_file(&outside.join(name)), "{name}");
        }
        assert!(RealFs.exists(&root.join("here.png")) && RealFs.is_file(&root.join("here.png")));
        assert!(!RealFs.exists(&root.join("gone.png")));
    });
    assert!(RealFs.exists(&outside.join("there.png")), "without roots the disk answers");
    let _ = std::fs::remove_dir_all(&base);
}

/// A photo and a sibling with one stem share a sidecar. Moving the first gives the sidecar a second name, its placed
/// copy: moving the sibling after it is the same two names, not a third, and goes through.
#[test]
fn a_confined_move_of_two_photos_with_one_sidecar_goes_through() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::import_move::{finish, place};
    let base = temp_dir("move-shared-sidecar");
    let (root, card, library) = (base.join("root"), base.join("root/card"), base.join("root/library"));
    std::fs::create_dir_all(&library).unwrap();
    let (raw, jpg, sidecar) = (card.join("a.png"), card.join("a.jpg"), card.join("a.xmp"));
    write_png(&raw, 1);
    write_png(&jpg, 2);
    std::fs::write(&sidecar, xmp(1)).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let first = confine(Some(&roots), || place(&raw, &library, "a.png")).unwrap();
    let kept = confine(Some(&roots), || finish(&first)).unwrap();
    assert_eq!(kept.len(), 1, "the sidecar stays beside the photo that still uses it: {kept:?}");
    assert!(sidecar.exists() && library.join("a.xmp").exists());
    let second = confine(Some(&roots), || place(&jpg, &library, "a.jpg")).unwrap_or_else(|e| panic!("the sibling's move: {e}"));
    let kept = confine(Some(&roots), || finish(&second)).unwrap();
    assert!(kept.is_empty(), "{kept:?}");
    assert!(!raw.exists() && !jpg.exists() && !sidecar.exists(), "both photos and the sidecar left the card");
    assert!(library.join("a.png").exists() && library.join("a.jpg").exists() && library.join("a.xmp").exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// A name a sidecar could have is a candidate only inside the roots: outside them it is never asked
/// about, which on Windows would contact the host a link there leads to.
#[test]
fn a_sidecar_name_outside_the_roots_is_not_a_candidate() {
    use crate::file_access::{AutomationRoots, confine};
    use crate::sidecar::{SidecarLookup, SidecarNaming};
    let base = temp_dir("sidecar-candidates");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let lookup = SidecarLookup { naming: SidecarNaming::Full, owns_stem: true };
    let count = |dir: &Path| lookup.candidates(&dir.join("a.png").to_string_lossy()).count();
    assert!(confine(Some(&roots), || count(&root)) > 0, "inside the roots the names are candidates");
    assert_eq!(confine(Some(&roots), || count(&outside)), 0, "outside them none is");
    assert!(count(&outside) > 0, "without roots every name is");
    let _ = std::fs::remove_dir_all(&base);
}

/// A backup copy is a write: outside the write root nothing is made.
#[test]
fn a_backup_copy_outside_the_write_root_is_refused() {
    use crate::file_access::{AutomationRoots, confine};
    let base = temp_dir("backup-roots");
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let photo = root.join("dest").join("a.png");
    write_png(&photo, 1);
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    let copied = confine(Some(&roots), || crate::import_move::backup_copy(&photo, &root, &outside.join("backup"), None));
    assert!(copied.unwrap_err().contains("automation"));
    assert!(!outside.join("backup").exists(), "no folder is made out there");
    let _ = std::fs::remove_dir_all(&base);
}
