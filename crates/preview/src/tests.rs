use std::sync::Arc;

use lightcraft_raster::Rgba8;

use super::*;

/// The word of the library the tests' chosen folders are marked for.
const WORD: &str = "0123456789abcdef0123456789abcdef";

/// A chosen cache in `dir` for the tests' library, the folder marked as that library's when it is
/// there now (a chosen folder is used only while it is proven so), and looked at once, as the
/// library does when it opens.
fn ours(dir: &std::path::Path, budget: u64) -> DiskCache {
    if dir.is_dir() {
        disk::mark(dir, WORD).unwrap();
    }
    let d = DiskCache::chosen(dir, budget, WORD);
    d.look();
    d
}

#[test]
fn cleared_generation_cannot_read_or_repopulate_memory_or_disk() {
    let dir = std::env::temp_dir().join(format!("lc-thumbnail-generation-{}-{}", std::process::id(), next_tick()));
    let cache = Arc::new(PreviewCache::with_disk(1 << 20, &dir, 1 << 20));
    let key = hash_bytes(b"same-key");
    let old = cache.generation();
    let wrong = Arc::new(gradient(8, 8, 255));
    let correct = Arc::new(gradient(8, 8, 0));
    cache.put_at(old, key, wrong.clone());
    assert!(cache.get_at(old, key).is_some());
    cache.clear();
    assert!(cache.get(key).is_none());
    assert!(cache.get_at(old, key).is_none());
    cache.put_at(old, key, wrong.clone());
    cache.put_deferred_at(old, key, wrong);
    assert!(cache.get(key).is_none());
    assert!(cache.disk().unwrap().get(key).is_none());
    cache.put_at(cache.generation(), key, correct.clone());
    assert_eq!(cache.get(key).unwrap().as_bytes(), correct.as_bytes());
    cache.clear();
}

#[test]
fn retired_cache_keeps_its_files_but_refuses_every_read_and_write() {
    let dir = temp_dir("retire");
    let old = Arc::new(PreviewCache::with_disk(1 << 20, &dir, 1 << 20));
    let (kept, late) = (hash_bytes(b"kept"), hash_bytes(b"late"));
    let img = Arc::new(gradient(8, 8, 7));
    let generation = old.generation();
    old.put_at(generation, kept, img.clone());
    old.retire();
    assert_ne!(old.generation(), generation);
    assert!(old.get_at(generation, kept).is_none());
    assert!(old.get(kept).is_none());
    old.put_at(generation, late, img.clone());
    old.put_deferred_at(generation, late, img.clone());
    old.put(late, img.clone());
    old.put_deferred(late, img.clone());
    old.clear();
    // a replacement for the same directory still finds the valid file, and only that
    let new = PreviewCache::with_disk(1 << 20, &dir, 1 << 20);
    assert_eq!(new.get(kept).map(|i| (i.width, i.height)), Some((8, 8)), "the disk file stays (JPEG: lossy)");
    assert!(new.get(late).is_none());
    new.clear();
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-preview-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn gradient(w: usize, h: usize, seed: u8) -> Rgba8 {
    let data = (0..w * h).map(|i| [((i % w) * 255 / w) as u8, ((i / w) * 255 / h) as u8, seed, 255]).collect();
    Rgba8 { width: w, height: h, data }
}

#[test]
fn hashes_are_stable_and_distinct() {
    let a = hash_bytes(b"hello");
    assert_eq!(a, hash_bytes(b"hello"));
    assert_ne!(a, hash_bytes(b"hellp"));
    assert_eq!(Hash128::parse(&a.to_string()), Some(a));
    assert_ne!(Hasher128::new().str("ab").str("c").finish(), Hasher128::new().str("a").str("bc").finish());
    // streaming == one shot
    assert_eq!(Hasher128::new().update(b"hel").update(b"lo").finish(), a);
}

#[test]
fn lru_evicts_least_recent_by_cost() {
    let mut l = Lru::new(10);
    l.insert(1, "a", 4);
    l.insert(2, "b", 4);
    assert_eq!(l.get(&1), Some(&"a")); // 1 is now most recent
    l.insert(3, "c", 4); // over budget: evicts 2
    assert!(l.contains(&1) && !l.contains(&2) && l.contains(&3));
    assert_eq!(l.cost(), 8);
    l.insert(4, "huge", 50); // alone over budget: kept, everything else evicted
    assert_eq!((l.len(), l.cost()), (1, 50));
    l.insert(4, "small", 1);
    assert_eq!((l.len(), l.cost()), (1, 1));
    l.retain(|k| *k != 4);
    assert!(l.is_empty());
}

#[cfg(unix)]
#[test]
fn disk_cache_misses_a_fifo_without_a_writer() {
    check_fifo("fifo", disk::EXT, |cache, key| cache.get(key).is_none());
}

#[cfg(unix)]
#[test]
fn disk_cache_dims_misses_a_fifo_without_a_writer() {
    check_fifo("dims-fifo", disk::EXT, |cache, key| cache.dims(key).is_none());
}

#[cfg(unix)]
#[test]
fn disk_cache_dims_misses_a_legacy_fifo_without_a_writer() {
    check_fifo("old-fifo", "jpg", |cache, key| cache.dims(key).is_none());
}

#[cfg(unix)]
fn check_fifo(tag: &str, ext: &str, misses: fn(&DiskCache, Hash128) -> bool) {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = temp_dir(tag);
    let cache = DiskCache::new(&dir, 40_000);
    let key = hash_bytes(b"fifo");
    let hex = key.to_string();
    let shard = dir.join(&hex[..2]);
    std::fs::create_dir_all(&shard).unwrap();
    let fifo = shard.join(format!("{hex}.{ext}"));
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(misses(&cache, key));
    });
    let result = rx.recv_timeout(std::time::Duration::from_secs(5));
    if result.is_err() {
        // Release a blocked open on regression without waiting for a reader ourselves.
        let _ = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
    }
    std::fs::remove_dir_all(dir).unwrap();
    assert!(result.expect("waited for a FIFO writer"));
}

#[cfg(unix)]
#[test]
fn stale_hit_does_not_touch_a_replacement() {
    let dir = temp_dir("stale-swap");
    let cache = DiskCache::new(&dir, 40_000);
    let key = hash_bytes(b"swap");
    let hex = key.to_string();
    let path = dir.join(&hex[..2]).join(format!("{hex}.{}", disk::EXT));
    assert!(cache.put(key, &gradient(160, 100, 1)));
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 24 * 3600);
    std::fs::File::open(&path).unwrap().set_modified(old).unwrap();
    // Swap the name between the stale check and the timestamp update. Reopening it
    // for writing could touch an unrelated file or wait forever on a FIFO.
    let replacement = dir.join("other");
    std::fs::File::create(&replacement).unwrap().set_modified(old).unwrap();
    let before = modified(&replacement);
    let target = path.clone();
    cache.set_gate(Arc::new(move || {
        std::fs::rename(&replacement, &target).unwrap();
        true
    }));
    assert!(cache.get(key).is_some());
    assert_eq!(modified(&path), before);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A folder the user chose for the cache is never made, nor anything above it (issue #903: an
/// unplugged drive's folder stays missing, and nothing appears at its mount point); the library's
/// own folder still is.
#[test]
fn disk_cache_makes_its_own_folder_but_never_a_chosen_one() {
    let root = temp_dir("mkdir");
    std::fs::create_dir_all(&root).unwrap();
    let img = gradient(16, 16, 3);
    let k = hash_bytes(b"mk");
    let own = root.join("thumbs");
    assert!(DiskCache::new(&own, 1 << 20).put(k, &img));
    assert!(DiskCache::new(&own, 1 << 20).get(k).is_some(), "the library's own folder is made");
    let unplugged = root.join("unplugged").join("thumbs");
    assert!(!ours(&unplugged, 1 << 20).put(k, &img));
    assert!(!root.join("unplugged").exists(), "nothing at the mount point");
    let chosen = root.join("chosen");
    let d = ours(&chosen, 1 << 20);
    assert!(!d.put(k, &img));
    assert!(!chosen.exists(), "a chosen folder is not made");
    assert!(d.get(k).is_none());
    std::fs::create_dir(&chosen).unwrap();
    assert!(!d.put(k, &img), "a folder at its path that is not marked as the library's is not used");
    super::disk::mark(&chosen, WORD).unwrap();
    assert!(d.put(k, &img), "written once it is back");
    assert_eq!(super::disk::stats(&chosen, super::disk::Place::Chosen).0, 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// Moving a cache to another folder takes its thumbnails (under the name they have now) and
/// nothing else; deleting one removes only its thumbnails.
#[test]
fn disk_cache_files_move_and_go_alone() {
    let root = temp_dir("move");
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&to).unwrap();
    let a = DiskCache::new(&from, 1 << 20);
    let (ka, kb) = (hash_bytes(b"a"), hash_bytes(b"b"));
    assert!(a.put(ka, &gradient(8, 8, 1)) && a.put(kb, &gradient(8, 8, 2)));
    // a thumbnail under the name of before, and somebody's file in the folder
    let b = from.join(&kb.to_string()[..2]).join(format!("{kb}.lcthumb"));
    std::fs::rename(&b, b.with_extension("jpg")).unwrap();
    std::fs::write(from.join("notes.txt"), b"mine").unwrap();
    let none = super::disk::Control::none();
    let h = super::disk::move_all(&from, super::disk::Place::Library, &to, &none);
    assert!(h.failed.is_empty() && h.stopped.is_none(), "{h:?}");
    assert_eq!((h.done, super::disk::stats(&from, super::disk::Place::Library).0, super::disk::stats(&to, super::disk::Place::Library).0), (2, 0, 2));
    let there = DiskCache::new(&to, 1 << 20);
    assert!(there.get(ka).is_some() && there.get(kb).is_some(), "both are read in the new folder");
    assert!(from.join("notes.txt").is_file(), "not the cache's");
    let h = super::disk::remove_all(&to, super::disk::Place::Library, &from, &none);
    assert!(h.failed.is_empty() && h.done == 2 && super::disk::stats(&to, super::disk::Place::Library).0 == 0, "{h:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The folder in use named another way (here a link to it) is the same folder: a move into it, or
/// a delete of it while it is in use, leaves every thumbnail where it is (issue #903: each was taken
/// for a copy "already there" and deleted).
#[cfg(unix)]
#[test]
fn a_cache_folder_named_another_way_is_never_emptied() {
    let root = temp_dir("alias");
    let real = root.join("thumbs");
    let c = DiskCache::new(&real, 1 << 20);
    let (ka, kb) = (hash_bytes(b"a"), hash_bytes(b"b"));
    assert!(c.put(ka, &gradient(8, 8, 1)) && c.put(kb, &gradient(8, 8, 2)));
    let link = root.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let spelled = root.join("link").join("..").join("thumbs");
    let none = super::disk::Control::none();
    for other in [&link, &spelled] {
        assert!(super::folder::same_file(&real, other) && super::folder::within(other, &real));
        let h = super::disk::move_all(&real, super::disk::Place::Library, other, &none);
        assert!(h.done == 0 && h.stopped.is_some(), "{h:?}");
        let h = super::disk::move_all(other, super::disk::Place::Library, &real, &none);
        assert!(h.done == 0 && h.stopped.is_some(), "{h:?}");
        let h = super::disk::remove_all(other, super::disk::Place::Library, &real, &none);
        assert!(h.done == 0 && h.stopped.is_some(), "{h:?}");
        assert_eq!(super::disk::stats(&real, super::disk::Place::Library).0, 2, "nothing lost through {}", other.display());
    }
    // a shard of the destination that leads back into the source is not followed either
    let to = root.join("to");
    std::fs::create_dir_all(&to).unwrap();
    let shard = ka.to_string()[..2].to_string();
    std::os::unix::fs::symlink(real.join(&shard), to.join(&shard)).unwrap();
    assert!(!super::folder::same_file(&real, &to));
    let h = super::disk::move_all(&real, super::disk::Place::Library, &to, &none);
    assert!(h.kept >= 1, "kept: its shard is the destination's: {h:?}");
    assert!(c.get(ka).is_some(), "the thumbnail whose shard is linked stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// In a folder the person chose, a file named as the cache named its thumbnails before
/// (`<shard>/<32 hex>.jpg`) is theirs: the cache never wrote that name there. Pruning, Discard,
/// moving, deleting, counting and the quick look all leave it alone; only the library's own folder
/// still knows the old name (issue #903).
#[test]
fn a_file_named_like_an_old_thumbnail_in_a_chosen_folder_is_never_the_caches() {
    use super::disk::{Control, Place, any, move_all, remove_all, stats};
    let root = temp_dir("oldname");
    let (chosen, to, elsewhere) = (root.join("chosen"), root.join("to"), root.join("elsewhere"));
    for d in [&chosen, &to, &elsewhere] {
        std::fs::create_dir_all(d).unwrap();
    }
    let k = hash_bytes(b"theirs");
    let hex = k.to_string();
    let theirs = chosen.join(&hex[..2]).join(format!("{hex}.jpg"));
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    std::fs::write(&theirs, encode_jpeg(&gradient(8, 8, 5)).unwrap()).unwrap();
    let none = Control::none();
    assert!(!any(&chosen, Place::Chosen) && stats(&chosen, Place::Chosen).0 == 0, "not counted");
    let d = ours(&chosen, 1);
    assert!(d.get(k).is_none(), "not read as a thumbnail");
    d.prune();
    d.clear();
    assert_eq!(d.size(), 0);
    assert_eq!(move_all(&chosen, Place::Chosen, &to, &none).total, 0);
    assert_eq!(remove_all(&chosen, Place::Chosen, &elsewhere, &none).total, 0);
    assert!(theirs.is_file() && stats(&to, Place::Chosen).0 == 0, "it stays where it is, untouched");
    // the library's own folder still takes it for a thumbnail of before
    assert!(any(&chosen, Place::Library) && DiskCache::new(&chosen, 1 << 20).get(k).is_some());
    let _ = std::fs::remove_dir_all(&root);
}

/// A folder the person chose is never tidied: the pass would write its marks (and maybe the cache
/// tag) into a folder that was there before, perhaps with their files, or into an empty mount point
/// whose drive is away (issue #903). The library's own folder still is.
#[test]
fn a_chosen_cache_folder_is_never_tidied() {
    let root = temp_dir("tidy");
    let folder = root.join("chosen");
    std::fs::create_dir_all(&folder).unwrap();
    assert!(DiskCache::new(&folder, 1 << 20).needs_tidying(), "the library's own folder is");
    assert!(!ours(&folder, 1 << 20).needs_tidying());
    assert!(!ours(&root.join("missing"), 1 << 20).needs_tidying());
    let _ = std::fs::remove_dir_all(&root);
}

/// A move stops when asked, leaving the rest where it was, and keeps at most a few failures by name
/// (a dropped share would otherwise list every file).
#[test]
fn a_cache_move_stops_when_asked_and_caps_its_failures() {
    let root = temp_dir("movecap");
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&to).unwrap();
    let c = DiskCache::new(&from, 1 << 30);
    let keys: Vec<_> = (0..(super::disk::MAX_FAILURES as u32 + 6)).map(|i| hash_bytes(&i.to_le_bytes())).collect();
    for (i, k) in keys.iter().enumerate() {
        assert!(c.put(*k, &gradient(4, 4, i as u8)));
    }
    // each destination is taken by a folder: every move fails
    for k in &keys {
        std::fs::create_dir_all(to.join(&k.to_string()[..2]).join(format!("{k}.lcthumb")).join("x")).unwrap();
    }
    let h = super::disk::move_all(&from, super::disk::Place::Library, &to, &super::disk::Control::none());
    assert!(h.failed_count == keys.len() && h.failed.len() < h.failed_count, "{h:?}");
    assert_eq!(super::disk::stats(&from, super::disk::Place::Library).0, keys.len(), "nothing lost");
    std::fs::remove_dir_all(&to).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    let done = std::sync::atomic::AtomicUsize::new(0);
    let stop = || done.load(std::sync::atomic::Ordering::Relaxed) >= 3;
    let progress = |n: usize, _: usize| done.store(n, std::sync::atomic::Ordering::Relaxed);
    let ctl = super::disk::Control { stop: &stop, progress: &progress, gate: &|| true };
    let h = super::disk::move_all(&from, super::disk::Place::Library, &to, &ctl);
    let (left, moved) = (super::disk::stats(&from, super::disk::Place::Library).0, super::disk::stats(&to, super::disk::Place::Library).0);
    assert!(h.stopped.is_some() && h.done == moved && moved > 0 && left > 0 && left + moved == keys.len(), "{h:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A shard folder that can't be listed is a failure of a move or delete, not a folder skipped
/// in silence: its thumbnails stay behind, and the person is told.
#[cfg(unix)]
#[test]
fn a_cache_folder_that_cannot_be_listed_is_a_failure() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_dir("unlisted");
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&to).unwrap();
    let k = hash_bytes(b"locked");
    assert!(DiskCache::new(&from, 1 << 30).put(k, &gradient(4, 4, 1)));
    let shard = from.join(&k.to_string()[..2]);
    let mode = |m: u32| std::fs::set_permissions(&shard, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    if std::fs::read_dir(&shard).is_ok() {
        mode(0o755);
        let _ = std::fs::remove_dir_all(&root);
        lightcraft_testkit::skip!(System, "folder permissions are not enforced for this user (root)");
        return;
    }
    let (place, ctl) = (super::disk::Place::Library, super::disk::Control::none());
    let moved = super::disk::move_all(&from, place, &to, &ctl);
    let deleted = super::disk::remove_all(&from, place, &to, &ctl);
    mode(0o755);
    assert!(moved.failed_count > 0 && deleted.failed_count > 0, "{moved:?} {deleted:?}");
    assert!(moved.unlisted > 0 && deleted.unlisted > 0, "how many were left is not known: {moved:?} {deleted:?}");
    assert_eq!(super::disk::stats(&from, place).0, 1, "the thumbnail stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// A move into a folder that holds a cut-short or empty file under a thumbnail's name replaces that
/// file with the usable thumbnail: the source is not dropped for a copy that would miss.
#[test]
fn a_move_replaces_a_damaged_copy_in_the_new_folder() {
    use super::disk::{Control, Place, move_all};
    let root = temp_dir("movedamaged");
    let (from, to) = (root.join("from"), root.join("to"));
    let c = DiskCache::new(&from, 1 << 30);
    let (k1, k2, k3) = (hash_bytes(b"empty"), hash_bytes(b"cut"), hash_bytes(b"good"));
    let (k4, k5) = (hash_bytes(b"lastbyte"), hash_bytes(b"junk"));
    for k in [k1, k2, k3, k4, k5] {
        assert!(c.put(k, &gradient(16, 16, 3)));
    }
    let dst = |k: Hash128| to.join(&k.to_string()[..2]).join(format!("{k}.lcthumb"));
    let src = |k: Hash128| from.join(&k.to_string()[..2]).join(format!("{k}.lcthumb"));
    let whole = std::fs::read(src(k2)).unwrap();
    // not a JPEG at its start, though it ends as one
    let mut junk = vec![0u8; whole.len()];
    junk[whole.len() - 2..].copy_from_slice(&[0xFF, 0xD9]);
    let copies: [(Hash128, &[u8]); 5] =
        [(k1, &whole[..0]), (k2, &whole[..whole.len() / 3]), (k3, &whole[..]), (k4, &whole[..whole.len() - 1]), (k5, &junk)];
    for (k, bytes) in copies {
        std::fs::create_dir_all(dst(k).parent().unwrap()).unwrap();
        std::fs::write(dst(k), bytes).unwrap();
    }
    let h = move_all(&from, Place::Library, &to, &Control::none());
    assert_eq!((h.done, h.failed_count), (5, 0), "{h:?}");
    let moved = ours(&to, 1 << 30);
    for k in [k1, k2, k3, k4, k5] {
        assert!(moved.get(k).is_some(), "{k} reads after the move");
        assert!(!src(k).exists(), "{k} is not left behind");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A move from a folder that is gone (its drive unplugged after the move was asked for) says so:
/// it is not a move of every thumbnail of an empty folder.
#[test]
fn a_move_from_a_folder_that_is_gone_says_so() {
    let root = temp_dir("movegone");
    std::fs::create_dir_all(root.join("to")).unwrap();
    let h = super::disk::move_all(&root.join("gone"), super::disk::Place::Chosen, &root.join("to"), &super::disk::Control::none());
    assert!(h.stopped.as_deref().is_some_and(|w| w.contains("not available")), "{h:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A move or delete whose gate closes stops right there: the gate is asked before every change to
/// a folder, so nothing more is moved after it says no, and what is left stays where it was.
#[test]
fn a_closed_gate_stops_a_move_or_a_delete() {
    use super::disk::{Control, Place, move_all, remove_all, stats};
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = temp_dir("movegate");
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&to).unwrap();
    let c = DiskCache::new(&from, 1 << 30);
    let n = 7;
    for i in 0..n as u32 {
        assert!(c.put(hash_bytes(&i.to_le_bytes()), &gradient(4, 4, i as u8)));
    }
    // open until the first thumbnail is moved, then closed
    let open = AtomicBool::new(true);
    let gate = || open.load(Ordering::SeqCst);
    let progress = |done: usize, _: usize| {
        if done == 1 {
            open.store(false, Ordering::SeqCst);
        }
    };
    let ctl = Control { gate: &gate, progress: &progress, ..Control::none() };
    let h = move_all(&from, Place::Library, &to, &ctl);
    assert!(h.stopped.is_some() && h.failed_count == 0, "{h:?}");
    let (left, moved) = (stats(&from, Place::Library).0, stats(&to, Place::Library).0);
    assert!(moved == h.done && moved == 1 && left + moved == n, "{h:?}");
    let ctl = Control { gate: &|| false, ..Control::none() };
    let h = remove_all(&from, Place::Library, &to, &ctl);
    assert!(h.stopped.is_some() && h.done == 0, "{h:?}");
    assert_eq!(stats(&from, Place::Library).0, left, "nothing deleted");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn disk_cache_roundtrip_and_prune() {
    let dir = temp_dir("disk");
    let d = DiskCache::new(&dir, 40_000);
    let img = gradient(160, 100, 7);
    let k = hash_bytes(b"k1");
    assert!(d.get(k).is_none());
    d.put(k, &img);
    let back = d.get(k).expect("hit");
    assert_eq!((back.width, back.height), (160, 100));
    let err: i64 = img.data.iter().zip(&back.data).map(|(a, b)| (a[0] as i64 - b[0] as i64).abs() + (a[1] as i64 - b[1] as i64).abs()).max().unwrap();
    assert!(err < 24, "JPEG error {err}");
    assert!(back.data.iter().all(|p| p[3] == 255));
    // fill past the budget: the oldest entries go, the newest stay
    let keys: Vec<_> = (0..40u8).map(|i| hash_bytes(&[i, 1])).collect();
    for (i, k) in keys.iter().enumerate() {
        d.put(*k, &gradient(160, 100, i as u8));
    }
    assert!(d.size() <= 40_000, "{}", d.size());
    assert!(d.get(*keys.last().unwrap()).is_some());
    assert!(d.get(keys[0]).is_none());
    // a corrupt file is a miss and gets removed
    let k2 = hash_bytes(b"corrupt");
    d.put(k2, &img);
    let hex = k2.to_string();
    let p = dir.join(&hex[..2]).join(format!("{hex}.lcthumb"));
    std::fs::write(&p, b"not a jpeg").unwrap();
    assert!(d.get(k2).is_none());
    assert!(!p.exists());
    d.clear();
    assert_eq!(d.size(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn disk_cache_overwrite_accounts_for_replaced_jpeg_only_once() {
    let dir = temp_dir("overwrite");
    let cache = DiskCache::new(&dir, 1 << 20);
    let (a, b) = (hash_bytes(b"overwrite-a"), hash_bytes(b"overwrite-b"));
    let first = gradient(80, 60, 4);
    cache.put(a, &first);
    cache.put(b, &gradient(80, 60, 7));
    let initial = cache.size();

    // Re-rendering the same key used to double-count bytes although the
    // replacement occupied exactly the same pathname on disk.
    cache.put(a, &first);
    assert_eq!(cache.size(), initial);
    assert!(cache.get(b).is_some());

    // A replacement with a different encoded size must also update the total.
    cache.put(a, &gradient(120, 90, 9));
    let path = |key: Hash128| {
        let hex = key.to_string();
        dir.join(&hex[..2]).join(format!("{hex}.lcthumb"))
    };
    let actual = std::fs::metadata(path(a)).unwrap().len() + std::fs::metadata(path(b)).unwrap().len();
    assert_eq!(cache.size(), actual);
    cache.clear();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preview_cache_memory_then_disk() {
    let dir = temp_dir("pc");
    let k = hash_bytes(b"x");
    {
        let c = PreviewCache::with_disk(1 << 20, &dir, 1 << 24);
        c.put(k, Arc::new(gradient(64, 48, 1)));
        assert_eq!(c.mem_usage().0, 1);
        assert!(c.get(k).is_some());
    }
    // a new process: memory is empty, disk serves it
    let c = PreviewCache::with_disk(1 << 20, &dir, 1 << 24);
    assert_eq!(c.mem_usage().0, 0);
    assert_eq!(c.get(k).map(|i| i.width), Some(64));
    assert_eq!(c.mem_usage().0, 1);
    assert_eq!(c.disk().unwrap().hits.load(std::sync::atomic::Ordering::Relaxed), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pool_priorities_dedupe_and_drop() {
    let mut p: JobPool<u32, u32> = JobPool::new(1);
    // One worker, held busy by a gate job while the others queue up.
    let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let g = gate.clone();
    p.submit(
        999,
        0,
        1000,
        Box::new(move || {
            let (m, cv) = &*g;
            let (_open, waited) = cv.wait_timeout_while(m.lock().unwrap(), std::time::Duration::from_secs(60), |open| !*open).unwrap();
            assert!(!waited.timed_out(), "the test never opened the gate");
            999
        }),
    );
    // wait until the worker took the gate job
    assert!(eventually(30, || p.queued() == 0), "the worker never took the gate job");
    p.submit(1, 1, 5, Box::new(|| 1)); // off-screen thumb
    p.submit(2, 1, 10, Box::new(|| 2)); // visible thumb
    p.submit(3, 1, 100, Box::new(|| 3)); // loupe
    p.submit(2, 2, 10, Box::new(|| 22)); // newer request for slot 2 replaces the queued one
    p.submit(4, 1, 5, Box::new(|| 4));
    assert_eq!(p.queued(), 4);
    let dropped = p.reprioritize(|s, pr| if *s == 4 { None } else { Some(pr) });
    assert_eq!(dropped, vec![4]);
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let mut order = Vec::new();
    let all_done = eventually(30, || {
        order.extend(std::iter::from_fn(|| p.try_recv()).map(|d| (d.slot, d.key, d.result)));
        order.len() >= 4
    });
    assert!(all_done, "four jobs done: {order:?}");
    assert_eq!(order, vec![(999, 0, 999), (3, 1, 3), (2, 2, 22), (1, 1, 1)]);
}

#[test]
fn queue_slots_and_priorities_are_indexed() {
    use std::cell::Cell;

    thread_local! {
        static COMPARISONS: Cell<usize> = const { Cell::new(0) };
    }

    #[derive(Copy, Clone, Eq)]
    struct CountedSlot(u32);

    impl std::hash::Hash for CountedSlot {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            state.write_u32(self.0);
        }
    }

    impl PartialEq for CountedSlot {
        fn eq(&self, other: &Self) -> bool {
            COMPARISONS.with(|count| count.set(count.get() + 1));
            self.0 == other.0
        }
    }

    let mut pool = JobPool::new(0);
    COMPARISONS.with(|count| count.set(0));
    for id in 0..128 {
        pool.submit(CountedSlot(id), 0, 1, Box::new(move || id));
    }
    pool.submit(CountedSlot(10), 1, 1, Box::new(|| 999));
    let dropped = pool.reprioritize(|slot, priority| match slot.0 {
        127 => None,
        20 => Some(priority + 1),
        _ => Some(priority),
    });
    assert_eq!(dropped.iter().map(|slot| slot.0).collect::<Vec<_>>(), [127]);
    assert_eq!(pool.run_inline(128), 127);
    let results: Vec<_> = std::iter::from_fn(|| pool.try_recv()).map(|done| done.result).collect();
    assert_eq!(&results[..3], &[20, 999, 126]);
    assert!(!results.contains(&10));
    assert!(COMPARISONS.with(Cell::get) < 128 * 32, "the queue should not scan every pending slot for each submission");
}

#[test]
fn pool_runs_inline() {
    // No workers: run_inline drains the queue on the caller's thread (the wasm path).
    let mut p: JobPool<u8, u8> = JobPool::new(0);
    p.submit(1, 0, 1, Box::new(|| 1));
    p.submit(2, 0, 9, Box::new(|| 2));
    assert_eq!(p.run_inline(1), 1);
    assert_eq!(p.try_recv().map(|d| d.result), Some(2));
    assert_eq!(p.run_inline(10), 1);
    assert_eq!(p.try_recv().map(|d| d.result), Some(1));
}

/// A pool with one worker that is inside a job until the returned sender is used or dropped.
fn pool_with_a_running_job() -> (JobPool<u8, ()>, std::sync::mpsc::Sender<()>) {
    let mut p: JobPool<u8, ()> = JobPool::new(1);
    let (started, has_started) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    p.submit(
        1,
        0,
        1,
        Box::new(move || {
            let _ = started.send(());
            let _ = released.recv_timeout(std::time::Duration::from_secs(60));
        }),
    );
    has_started.recv_timeout(std::time::Duration::from_secs(30)).expect("the job starts");
    (p, release)
}

#[test]
fn pool_drop_waits_for_running_job() {
    // issue #620: a job that outlives its pool can still be inside the GPU driver when the process exits
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut p: JobPool<u8, ()> = JobPool::new(1);
    let (started, has_started) = std::sync::mpsc::channel();
    let (finished, queued_ran) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let f = finished.clone();
    p.submit(
        1,
        0,
        9,
        Box::new(move || {
            let _ = started.send(());
            std::thread::sleep(std::time::Duration::from_millis(200));
            f.store(true, Ordering::SeqCst);
        }),
    );
    has_started.recv_timeout(std::time::Duration::from_secs(30)).expect("the job starts");
    let q = queued_ran.clone();
    p.submit(2, 0, 1, Box::new(move || q.store(true, Ordering::SeqCst)));
    drop(p);
    assert!(finished.load(Ordering::SeqCst), "drop returned while the job was still running");
    assert!(!queued_ran.load(Ordering::SeqCst), "a job that had not started is discarded");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pool_shutdown_reports_workers_and_drop_does_not_wait_again() {
    let (mut p, release) = pool_with_a_running_job();
    assert_eq!(p.live_workers(), 1);
    let t0 = std::time::Instant::now();
    assert!(!p.shutdown(std::time::Duration::from_millis(100)), "the job is still running");
    let waited = t0.elapsed();
    assert!(waited >= std::time::Duration::from_millis(100) && waited < std::time::Duration::from_secs(30), "{waited:?}");
    assert_eq!(p.live_workers(), 1);
    // stopped: nothing new is queued, and the job that ends is noticed
    p.submit(2, 0, 1, Box::new(|| ()));
    assert_eq!(p.queued(), 0);
    drop(release);
    assert!(p.shutdown(std::time::Duration::from_secs(30)));
    assert_eq!(p.live_workers(), 0);

    // a budget spent before the first look (a thread starved that long) still counts the wait, and
    // leaves the job running: a drop that waited again would count another
    let (mut p, _release) = pool_with_a_running_job();
    let before = pool_waits();
    assert!(!p.shutdown(std::time::Duration::ZERO));
    assert!(pool_waits() > before, "shutdown came to wait for the running job");
    assert_eq!(p.live_workers(), 1, "the job is still running");
    let before = pool_waits();
    drop(p);
    assert_eq!(pool_waits(), before, "dropped after a shutdown: no second wait");

    // a budget that lasts sleeps until the job ends: the job is released only once that sleep began
    let (mut p, release) = pool_with_a_running_job();
    let slept = std::rc::Rc::new(std::cell::Cell::new(false));
    let s = slept.clone();
    crate::pool::BEFORE_SLEEP.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            s.set(true);
            drop(release);
        }))
    });
    assert!(p.shutdown(std::time::Duration::from_secs(60)), "the job ended while shutdown waited");
    assert!(slept.get(), "shutdown slept waiting for the job");
}

/// How many times the job pool has waited for a worker to end, on this thread.
#[cfg(not(target_arch = "wasm32"))]
fn pool_waits() -> usize {
    crate::pool::WAITS.with(std::cell::Cell::get)
}

#[test]
fn pool_drop_is_bounded_when_a_job_never_ends() {
    // a job blocked on something its owner holds must not hang the owner (it would hang quitting)
    let (p, _release) = pool_with_a_running_job();
    let t0 = std::time::Instant::now();
    drop(p);
    let waited = t0.elapsed();
    assert!(waited >= std::time::Duration::from_secs(1) && waited < std::time::Duration::from_secs(30), "{waited:?}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pool_stops_after_a_job_panicked_and_when_dropped_by_its_own_job() {
    // a worker that unwound is not waited for
    let mut p: JobPool<u8, ()> = JobPool::new(1);
    p.submit(1, 0, 1, Box::new(|| panic!("a job panics (expected in this test)")));
    assert!(eventually(30, || p.live_workers() == 0), "the worker that panicked is still counted");
    assert!(p.shutdown(std::time::Duration::from_secs(30)));

    // the last owner of a pool is one of its jobs: the worker must not wait for (or join) itself
    let slot: Arc<std::sync::Mutex<Option<JobPool<u8, ()>>>> = Arc::new(std::sync::Mutex::new(None));
    let (dropped, has_dropped) = std::sync::mpsc::channel();
    let mut p: JobPool<u8, ()> = JobPool::new(1);
    let s = slot.clone();
    p.submit(
        1,
        0,
        1,
        Box::new(move || {
            let own = loop {
                if let Some(p) = s.lock().unwrap().take() {
                    break p;
                }
                std::thread::yield_now();
            };
            let before = pool_waits();
            drop(own);
            let _ = dropped.send(pool_waits() - before);
        }),
    );
    *slot.lock().unwrap() = Some(p);
    let waits = has_dropped.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_eq!(waits, 0, "the worker never waited for itself");
}

#[test]
fn disk_cache_never_touches_foreign_files() {
    // issue #98: a library opened on a folder that already has a `thumbs/` folder
    let dir = temp_dir("foreign");
    let foreign = [
        dir.join("readme.txt"),
        dir.join("ab").join("holiday.jpg"),
        dir.join("ab").join("0123456789abcdef0123456789abcdef.jpg"), // wrong shard
        dir.join("small").join("0123456789abcdef0123456789abcdef.jpg"),
        dir.join("01").join("0123456789ABCDEF0123456789ABCDEF.jpg"), // upper case
        dir.join("01").join("0123456789abcdef0123456789abcdef.jpeg"),
        dir.join("01").join("0123456789abcdef0123456789abcdef.tmp"),
    ];
    for p in &foreign {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![7u8; 50_000]).unwrap();
    }
    // a stale temp file of our own is cleaned up
    let own_tmp = dir.join("01").join("0123456789abcdef0123456789abcdef.tmpThreadId9");
    std::fs::write(&own_tmp, b"partial").unwrap();
    let d = DiskCache::new(&dir, 40_000);
    assert_eq!(d.size(), 7, "only the cache's own temp file counts");
    // fill past the budget (forces prunes), then clear
    for i in 0..40u8 {
        d.put(hash_bytes(&[i, 2]), &gradient(160, 100, i));
    }
    assert!(d.size() <= 40_000);
    d.clear();
    assert_eq!(d.size(), 0);
    assert!(!own_tmp.exists());
    for p in &foreign {
        assert!(p.exists(), "foreign file deleted: {}", p.display());
    }
    assert!(disk::is_cache_file("01", "0123456789abcdef0123456789abcdef.lcthumb"));
    // (what the cache wrote before it stopped naming its files as pictures is still its own)
    assert!(disk::is_cache_file("01", "0123456789abcdef0123456789abcdef.jpg"));
    assert!(!disk::is_cache_file("01", "0123456789abcdef0123456789abcdef.jpg.bak"));
    assert!(!disk::is_cache_file("01", "0123456789abcdef0123456789abcdef.lcthumb.bak"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- the cache is nobody's pictures (issues #610, #1066)

/// Every file under `dir`, by its path from there.
fn files_under(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                todo.push(e.path());
            } else {
                out.push(e.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

/// The endings by which a photo gallery, a backup of "my pictures" or a media scanner takes a
/// file for a picture.
const PICTURE_ENDINGS: [&str; 12] = ["jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "avif"];

fn is_named_as_a_picture(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ending)| PICTURE_ENDINGS.contains(&ending.to_ascii_lowercase().as_str()))
}

/// Given a library in the Pictures folder, when thumbnails are cached, then no file the cache
/// writes is named as a picture: a photo gallery that looks through Pictures does not list the
/// cache as the person's photos, however many thumbnails there are.
#[test]
fn nothing_the_cache_writes_is_named_as_a_picture() {
    let dir = temp_dir("not-pictures");
    let d = DiskCache::new(&dir, 10 << 20);
    for i in 0..12u8 {
        d.put(hash_bytes(&[i, 9]), &gradient(160, 100, i));
    }
    let written = files_under(&dir);
    assert!(written.len() >= 12, "{written:?}");
    let pictures: Vec<&String> = written.iter().filter(|f| is_named_as_a_picture(f)).collect();
    assert!(pictures.is_empty(), "named as pictures: {pictures:?}");
    // and they are found again under those names
    assert!((0..12u8).all(|i| d.get(hash_bytes(&[i, 9])).is_some()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A shard directory that is a symlink to a folder outside the cache is neither listed, cleared,
/// pruned, read nor written (issue #1504).
#[cfg(unix)]
#[test]
fn disk_cache_ignores_symlinked_shard_directories() {
    let dir = temp_dir("symlink-shard");
    let outside = temp_dir("symlink-outside");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let key = hash_bytes(&[9, 9]);
    let hex = key.to_string();
    let sentinel = outside.join(format!("{hex}.jpg"));
    std::fs::write(&sentinel, vec![7u8; 50_000]).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(&hex[..2])).unwrap();
    let d = DiskCache::new(&dir, 10);
    assert_eq!(d.size(), 0, "files behind the link are not the cache's");
    d.prune();
    assert!(sentinel.exists(), "prune followed the link");
    assert!(d.get(key).is_none(), "get read through the link");
    d.put(key, &gradient(16, 16, 1));
    assert_eq!(std::fs::metadata(&sentinel).unwrap().len(), 50_000, "put wrote through the link");
    d.clear();
    assert!(sentinel.exists(), "clear followed the link");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

/// A folder whose shard is a symlink to somewhere else is not only the cache's: tidying it
/// neither follows the link nor tags the folder as a cache (issue #1504).
#[cfg(unix)]
#[test]
fn tidying_does_not_declare_a_folder_with_a_symlinked_shard_a_cache() {
    let dir = temp_dir("symlink-tidy");
    let outside = temp_dir("symlink-tidy-outside");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let hex = hash_bytes(&[9, 8]).to_string();
    // (named as a thumbnail is now: only the link says it is not the cache's)
    let sentinel = outside.join(format!("{hex}.lcthumb"));
    std::fs::write(&sentinel, b"somebody's file").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(&hex[..2])).unwrap();
    let d = DiskCache::new(&dir, 100 << 20);
    assert!(d.needs_tidying());
    assert_eq!(d.take_over_old(&|| false, &|_, _| {}), 0, "nothing behind the link is taken over");
    assert!(sentinel.is_file(), "the file behind the link is where it was");
    assert!(!dir.join("CACHEDIR.TAG").exists(), "a folder with a link in it is not declared a cache");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

/// The bytes of every file under `dir` that is the cache's own.
fn cache_bytes_on_disk(dir: &std::path::Path) -> u64 {
    files_under(dir)
        .iter()
        .filter(|f| f.split_once('/').is_some_and(|(shard, name)| disk::is_cache_file(shard, name)))
        .map(|f| std::fs::metadata(dir.join(f)).unwrap().len())
        .sum()
}

/// Given a cache from before, whose thumbnails are `.jpg` files, when one is asked for, then it
/// is found (nothing is rendered again for the change of name) and is no longer a `.jpg`. When
/// the cache is tidied, none of its old files is a `.jpg` any more, each thumbnail is there
/// once and counted once, and the folder (which holds nothing but the cache) is tagged. Asking
/// how big the cache is renames nothing: that is asked from the interface.
#[test]
fn thumbnails_cached_as_jpg_files_are_taken_over_under_the_new_name() {
    let dir = temp_dir("taken-over");
    let old_path = |k: Hash128| {
        let hex = k.to_string();
        dir.join(&hex[..2]).join(format!("{hex}.jpg"))
    };
    // (thousands in one folder: renaming while a folder is listed lists some of them twice)
    let keys: Vec<Hash128> = (0..3000u128).map(|i| Hash128((0xab << 120) | i)).collect();
    let jpeg = disk::encode_jpeg(&gradient(32, 20, 3)).unwrap();
    for k in &keys {
        std::fs::create_dir_all(old_path(*k).parent().unwrap()).unwrap();
        std::fs::write(old_path(*k), &jpeg).unwrap();
    }
    // one that is there under both names (an older build ran after a newer one)
    std::fs::write(old_path(keys[1]).with_extension("lcthumb"), &jpeg).unwrap();

    let d = DiskCache::new(&dir, 100 << 20);
    let back = d.get(keys[0]).expect("found under its old name");
    assert_eq!((back.width, back.height), (32, 20));
    assert!(!old_path(keys[0]).exists(), "and no longer a .jpg");
    assert_eq!(d.writes.load(std::sync::atomic::Ordering::Relaxed), 0, "nothing was rendered or written anew");
    let before = d.size();
    assert_eq!(before, cache_bytes_on_disk(&dir));
    assert!(old_path(keys[2]).exists(), "asking for the size renames nothing");

    let seen = std::sync::atomic::AtomicUsize::new(0);
    let taken = d.take_over_old(&|| false, &|done, of| {
        assert_eq!(of, 2999, "the old files, less the one already asked for");
        seen.store(done, std::sync::atomic::Ordering::Relaxed);
    });
    assert_eq!(taken, 2998, "all but the one already asked for and the one that was there twice");
    assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 2999, "and its progress came to the end");
    let left: Vec<String> = files_under(&dir).into_iter().filter(|f| is_named_as_a_picture(f)).collect();
    assert_eq!(left, Vec::<String>::new(), "nothing of the cache's is named as a picture");
    assert_eq!(d.size(), cache_bytes_on_disk(&dir), "each thumbnail counted once");
    assert_eq!(d.size(), jpeg.len() as u64 * 3000);
    assert!(keys.iter().all(|k| d.get(*k).is_some()));
    assert!(dir.join("CACHEDIR.TAG").is_file(), "a folder that holds nothing but the cache is tagged");
    // tidied once: there is nothing more to do, and it says so
    assert!(!d.needs_tidying());
    assert_eq!(d.take_over_old(&|| false, &|_, _| {}), 0);
    // a thumbnail written while the size was not known is counted with the rest, not alone
    let fresh = DiskCache::new(&dir, 100 << 20);
    fresh.put(hash_bytes(b"one more"), &gradient(32, 20, 9));
    assert_eq!(fresh.size(), cache_bytes_on_disk(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a `thumbs` folder that also holds somebody else's files (a library opened on a photo
/// folder, issue #98), when the cache is tidied, then their files are as they were, whatever
/// they are named, and the folder is not declared a cache. A thing that is no file under a
/// thumbnail's new name keeps the old one from being touched. And tidying can be stopped.
#[test]
fn tidying_leaves_what_is_somebodys_and_can_be_stopped() {
    let dir = temp_dir("tidy-shared");
    let jpeg = disk::encode_jpeg(&gradient(32, 20, 3)).unwrap();
    let key = hash_bytes(b"ours");
    let hex = key.to_string();
    let ours = dir.join(&hex[..2]).join(format!("{hex}.jpg"));
    std::fs::create_dir_all(ours.parent().unwrap()).unwrap();
    std::fs::write(&ours, &jpeg).unwrap();
    let theirs = [dir.join("holiday.jpg"), dir.join(&hex[..2]).join("holiday.jpg"), dir.join("album").join("one.jpg")];
    for p in &theirs {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"somebody's picture").unwrap();
    }
    // something that is no file has another thumbnail's new name
    let blocked = hash_bytes(b"blocked").to_string();
    let blocked_old = dir.join(&blocked[..2]).join(format!("{blocked}.jpg"));
    std::fs::create_dir_all(blocked_old.with_extension("lcthumb")).unwrap();
    std::fs::write(&blocked_old, &jpeg).unwrap();

    let d = DiskCache::new(&dir, 100 << 20);
    assert!(d.needs_tidying());
    assert_eq!(d.take_over_old(&|| true, &|_, _| {}), 0, "stopped before anything");
    assert!(ours.exists() && d.needs_tidying(), "and to be gone on with");
    assert_eq!(d.take_over_old(&|| false, &|_, _| {}), 1);
    assert!(!ours.exists() && ours.with_extension("lcthumb").is_file());
    assert!(blocked_old.is_file(), "left where it is");
    for p in &theirs {
        assert_eq!(std::fs::read(p).unwrap(), b"somebody's picture", "{}", p.display());
    }
    assert!(!dir.join("CACHEDIR.TAG").exists(), "a folder with somebody's files in it is not declared a cache");
    assert!(d.needs_tidying(), "one could not be taken over: it is tried again");
    // with that out of the way it is done, once, though the folder is still shared
    std::fs::remove_dir(blocked_old.with_extension("lcthumb")).unwrap();
    assert_eq!(d.take_over_old(&|| false, &|_, _| {}), 1);
    assert!(!d.needs_tidying() && !dir.join("CACHEDIR.TAG").exists());

    // what a file manager leaves behind in a folder it showed does not make it somebody's
    let own = temp_dir("tidy-droppings");
    let k = hash_bytes(b"k").to_string();
    std::fs::create_dir_all(own.join(&k[..2])).unwrap();
    std::fs::write(own.join(&k[..2]).join(format!("{k}.jpg")), &jpeg).unwrap();
    for left in [own.join(".DS_Store"), own.join("desktop.ini"), own.join(&k[..2]).join("Thumbs.db"), own.join("._thumbs")] {
        std::fs::write(left, b"x").unwrap();
    }
    let d = DiskCache::new(&own, 100 << 20);
    assert_eq!(d.take_over_old(&|| false, &|_, _| {}), 1);
    assert!(own.join("CACHEDIR.TAG").is_file() && !d.needs_tidying());
    let _ = std::fs::remove_dir_all(&own);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a full cache, when it has to let thumbnails go, then the ones read in this session
/// stay over ones that were written later and never looked at: what is in use is not the first
/// to go, though reading it wrote nothing.
#[test]
fn a_full_cache_keeps_what_was_read_this_session() {
    let dir = temp_dir("read-kept");
    let d = DiskCache::new(&dir, 60_000);
    let keys: Vec<Hash128> = (0..8u8).map(|i| hash_bytes(&[i, 7])).collect();
    for (i, k) in keys.iter().enumerate() {
        d.put(*k, &gradient(160, 100, i as u8));
    }
    // the first two written are the ones in use
    assert!(d.get(keys[0]).is_some() && d.get(keys[1]).is_some());
    for i in 0..40u8 {
        d.put(hash_bytes(&[i, 8]), &gradient(160, 100, i));
    }
    assert!(d.size() <= 60_000, "{}", d.size());
    assert!(d.get(keys[0]).is_some() && d.get(keys[1]).is_some(), "what was read stayed");
    assert!(d.get(keys[5]).is_none(), "what was written after it and never read went");
    let _ = std::fs::remove_dir_all(&dir);
}

fn modified(p: &std::path::Path) -> std::time::SystemTime {
    std::fs::metadata(p).unwrap().modified().unwrap()
}

/// Given cached thumbnails, when they are read (as at every launch, for every photo in view),
/// then nothing is written: a file read today is as it was, date and all. Only one that was not
/// used for a long while has its date brought forward, so that what is still in use is not the
/// first to go when the cache is full.
#[test]
fn reading_a_thumbnail_writes_nothing() {
    let dir = temp_dir("read-only");
    let d = DiskCache::new(&dir, 10 << 20);
    let (fresh, stale) = (hash_bytes(b"fresh"), hash_bytes(b"stale"));
    let path = |k: Hash128| {
        let hex = k.to_string();
        dir.join(&hex[..2]).join(format!("{hex}.lcthumb"))
    };
    d.put(fresh, &gradient(160, 100, 1));
    d.put(stale, &gradient(160, 100, 2));
    let day = std::time::Duration::from_secs(24 * 3600);
    let now = std::time::SystemTime::now();
    let set = |k: Hash128, at: std::time::SystemTime| std::fs::File::options().write(true).open(path(k)).unwrap().set_modified(at).unwrap();
    set(fresh, now - day);
    set(stale, now - day * 60);
    let before = (modified(&path(fresh)), std::fs::read(path(fresh)).unwrap());
    for _ in 0..3 {
        assert!(d.get(fresh).is_some());
    }
    assert_eq!((modified(&path(fresh)), std::fs::read(path(fresh)).unwrap()), before, "read, and untouched");
    assert!(d.get(stale).is_some());
    assert!(modified(&path(stale)) > now - day, "one not used for two months is in use again");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder the cache makes for itself says that it is a cache (`CACHEDIR.TAG`, which backup
/// programs go by), and the tag is not one of its thumbnails: clearing the cache leaves it. A
/// folder that was there before (it may hold somebody's files, issue #98) is not tagged.
#[test]
fn a_folder_the_cache_makes_is_tagged_as_a_cache_and_one_that_was_there_is_not() {
    let (made, theirs) = (temp_dir("tagged"), temp_dir("untagged"));
    let own = made.join("thumbs");
    let d = DiskCache::new(&own, 10 << 20);
    assert!(!own.exists(), "nothing is made before there is something to keep");
    d.put(hash_bytes(b"a"), &gradient(160, 100, 1));
    let tag = std::fs::read_to_string(own.join("CACHEDIR.TAG")).expect("tagged");
    assert!(tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55"), "{tag}");
    d.clear();
    assert_eq!(d.size(), 0);
    assert!(own.join("CACHEDIR.TAG").is_file());

    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(theirs.join("holiday.jpg"), b"somebody's picture").unwrap();
    let d = DiskCache::new(&theirs, 10 << 20);
    d.put(hash_bytes(b"a"), &gradient(160, 100, 1));
    assert!(d.get(hash_bytes(b"a")).is_some());
    assert!(!theirs.join("CACHEDIR.TAG").exists(), "a folder with somebody's files in it is not declared a cache");
    for dir in [made, theirs] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// [`JobPool::wait`] returns once a job finishes, which [`JobPool::try_recv`] then hands out, or
/// after the timeout.
#[test]
fn pool_wait_keeps_the_finished_job_for_try_recv() {
    let mut p: JobPool<u8, u8> = JobPool::new(1);
    assert!(!p.wait(std::time::Duration::from_millis(10)), "nothing runs");
    p.submit(1, 0, 1, Box::new(|| 7));
    assert!(p.wait(std::time::Duration::from_secs(10)));
    assert!(p.wait(std::time::Duration::ZERO), "kept until taken");
    assert_eq!(p.try_recv().map(|d| d.result), Some(7));
    assert!(p.try_recv().is_none());
}

/// A worker calls the wake only once the job's result can be received.
#[test]
fn pool_wake_runs_after_the_result_can_be_received() {
    let mut p: JobPool<u8, u8> = JobPool::new(1);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = std::sync::Mutex::new(tx);
    p.set_wake(std::sync::Arc::new(move || {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(());
    }));
    p.submit(1, 0, 1, Box::new(|| 7));
    assert!(rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok(), "the wake ran");
    assert_eq!(p.try_recv().map(|d| d.result), Some(7), "the result was already there");
}

/// Wait up to `secs` for `f` to hold.
fn eventually(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(secs) {
        if f() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

/// A slider drag submits for a view faster than its renders finish. A newer job for a slot used
/// to start beside the running one on another worker: one view's renders piled up on the GPU and
/// most were thrown away. Now a slot runs one job at a time: the newer one waits (replacing an
/// older one still queued), other slots keep going, and it starts when the slot's job ends.
#[test]
fn a_slot_runs_one_job_at_a_time() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut p: JobPool<u8, u32> = JobPool::new(4);
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (started, has_started) = std::sync::mpsc::channel();
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let job = |n: u32, wait: Option<std::sync::mpsc::Receiver<()>>| -> crate::pool::Job<u32> {
        let (running, most, started) = (running.clone(), most.clone(), started.clone());
        Box::new(move || {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            let _ = started.send(n);
            if let Some(w) = wait {
                let _ = w.recv_timeout(std::time::Duration::from_secs(30));
            }
            running.fetch_sub(1, Ordering::SeqCst);
            n
        })
    };
    p.submit(1, 1, 9, job(1, Some(released)));
    assert_eq!(has_started.recv_timeout(std::time::Duration::from_secs(30)).expect("slot 1's first job starts"), 1);
    // two newer requests for the busy slot: the second replaces the first, neither starts
    p.submit(1, 2, 9, job(2, None));
    p.submit(1, 3, 9, job(3, None));
    // another slot is not held up
    p.submit(2, 9, 1, Box::new(|| 9));
    let mut done = Vec::new();
    assert!(eventually(10, || {
        done.extend(std::iter::from_fn(|| p.try_recv()).map(|d| d.result));
        done.contains(&9)
    }));
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(has_started.try_recv().is_err(), "a second job of slot 1 started beside the first");
    assert!(p.is_queued(1));
    drop(release);
    assert!(eventually(10, || {
        done.extend(std::iter::from_fn(|| p.try_recv()).map(|d| d.result));
        done.contains(&3)
    }));
    assert!(!done.contains(&2), "the replaced job never runs");
    assert_eq!(most.load(Ordering::SeqCst), 1, "slot 1 ran two jobs at once");
}

/// A job that panics still frees its slot: the slot's next job runs (on another worker).
#[test]
fn a_panicking_job_frees_its_slot() {
    let mut p: JobPool<u8, u32> = JobPool::new(2);
    p.submit(1, 1, 9, Box::new(|| panic!("simulated render panic")));
    assert!(eventually(10, || !p.is_queued(1) && p.live_workers() == 1));
    p.submit(1, 2, 9, Box::new(|| 2));
    let mut got = None;
    assert!(eventually(10, || {
        got = got.or_else(|| p.try_recv().map(|d| d.result));
        got.is_some()
    }));
    assert_eq!(got, Some(2));
}

/// Deferred disk writes go through one writer with a byte budget: a burst of big renders can't queue more than the
/// budget (each used to start a thread of its own, holding its image; issue #1522), and what was queued reaches disk.
#[test]
fn deferred_writes_are_bounded_and_drain_to_disk() {
    let dir = temp_dir("deferred-budget");
    let cache = Arc::new(PreviewCache::with_disk(1 << 30, &dir, 1 << 31));
    let big = Arc::new(gradient(4096, 2048, 3)); // 32 MiB each
    let keys: Vec<Hash128> = (0..24u32).map(|i| hash_bytes(&i.to_le_bytes())).collect();
    for key in &keys {
        cache.put_deferred(*key, big.clone());
        assert!(cache.queued_bytes() <= MAX_QUEUED_BYTES, "{} bytes queued", cache.queued_bytes());
    }
    let t = std::time::Instant::now();
    while cache.queued_bytes() > 0 && t.elapsed() < std::time::Duration::from_secs(120) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(cache.queued_bytes(), 0, "the queue drains");
    assert!(cache.disk().unwrap().get(keys[0]).is_some(), "the first write reached disk");
    // every image is still in memory, written to disk or not
    assert!(keys.iter().all(|k| cache.get(*k).is_some()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_thumbnail_header_past_the_pixel_cap_is_refused_before_decoding() {
    let img = Rgba8 { width: 8, height: 8, data: vec![[10, 20, 30, 255]; 64] };
    let mut jpeg = encode_jpeg(&img).unwrap();
    assert!(decode_jpeg(&jpeg).is_some());
    // the frame header's height and width, patched to 65535 x 65535 (4 gigapixels)
    let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    jpeg[sof + 5..sof + 9].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    assert!(decode_jpeg(&jpeg).is_none());
}

/// `put_at` says whether the image is kept where it lasts: not for a job made before the cache was cleared or
/// retired, nor when the disk cache can't write it (CodeRabbit on #3077).
#[test]
fn put_at_says_whether_the_image_was_kept() {
    let dir = temp_dir("put-at-kept");
    let cache = PreviewCache::with_disk(1 << 20, &dir, 1 << 20);
    let (key, img) = (hash_bytes(b"kept"), Arc::new(gradient(8, 8, 3)));
    let old = cache.generation();
    assert!(cache.put_at(old, key, img.clone()), "kept");
    cache.clear();
    assert!(!cache.put_at(old, key, img.clone()), "a job from before the clear keeps nothing");
    assert!(cache.put_at(cache.generation(), key, img.clone()));
    let generation = cache.generation();
    cache.retire();
    assert!(!cache.put_at(generation, key, img.clone()), "nor one for a retired cache");
    // a file where the cache folder goes: the write fails
    let blocked = temp_dir("put-at-blocked");
    std::fs::write(&blocked, b"not a folder").unwrap();
    let cache = PreviewCache::with_disk(1 << 20, &blocked, 1 << 20);
    assert!(!cache.put_at(cache.generation(), key, img.clone()), "not written");
    let memory = PreviewCache::memory(1 << 20);
    assert!(memory.put_at(memory.generation(), key, img), "a memory-only cache keeps it");
    let _ = std::fs::remove_file(&blocked);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `dims` reads a cached file's first few KiB, and further when its size marker comes later (CodeRabbit on #3080).
#[test]
fn dims_finds_a_size_marker_past_the_first_few_kib() {
    let dir = temp_dir("dims-far");
    let d = DiskCache::new(&dir, 1 << 20);
    let key = hash_bytes(b"far");
    assert!(d.put(key, &gradient(40, 30, 5)));
    assert_eq!(d.dims(key), Some((40, 30)));
    // the same picture with a 10 KiB application segment before its frame header
    let file = files_under(&dir).into_iter().find(|f| f.ends_with(disk::EXT)).expect("the cached file");
    let path = dir.join(file);
    let jpeg = std::fs::read(&path).unwrap();
    let mut padded = jpeg[..2].to_vec();
    let pad = 10 << 10;
    padded.extend_from_slice(&[0xFF, 0xEF, ((pad + 2) >> 8) as u8, ((pad + 2) & 0xFF) as u8]);
    padded.extend(std::iter::repeat_n(0u8, pad));
    padded.extend_from_slice(&jpeg[2..]);
    std::fs::write(&path, padded).unwrap();
    assert_eq!(d.dims(key), Some((40, 30)), "found past the first read");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is written, reported by `dims` and decoded share one pixel bound.
#[test]
fn the_pixel_bound_is_the_same_for_write_dims_and_read() {
    use crate::disk::encode_jpeg;
    // too big to write (the size is checked before any pixel is read)
    assert!(encode_jpeg(&Rgba8 { width: 65_535, height: 20_000, data: Vec::new() }).is_none());
    let dir = temp_dir("pixel-bound");
    let d = DiskCache::new(&dir, 1 << 28);
    let key = hash_bytes(b"bound");
    assert!(d.put(key, &gradient(40, 30, 5)));
    assert_eq!(d.dims(key), Some((40, 30)));
    // a file whose header claims 40 000 x 12 800 (a 512 MP panorama) is within the bound
    let file = files_under(&dir).into_iter().find(|f| f.ends_with(disk::EXT)).expect("the cached file");
    let path = dir.join(file);
    let mut jpeg = std::fs::read(&path).unwrap();
    let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    jpeg[sof + 5..sof + 9].copy_from_slice(&[0x32, 0x00, 0x9C, 0x40]);
    std::fs::write(&path, &jpeg).unwrap();
    assert_eq!(d.dims(key), Some((40_000, 12_800)));
    // a file whose header claims 65 535 x 20 000: not reported as kept, and not decoded
    jpeg[sof + 5..sof + 9].copy_from_slice(&[0x4E, 0x20, 0xFF, 0xFF]);
    std::fs::write(&path, jpeg).unwrap();
    assert_eq!(d.dims(key), None);
    assert!(d.get(key).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `dims` does not report an entry that `get` refuses for its size.
#[test]
fn dims_skips_an_entry_past_the_byte_cap() {
    let dir = temp_dir("dims-cap");
    let d = DiskCache::new(&dir, 1 << 20);
    let key = hash_bytes(b"cap");
    assert!(d.put(key, &gradient(40, 30, 5)));
    assert_eq!(d.dims(key), Some((40, 30)));
    let file = files_under(&dir).into_iter().find(|f| f.ends_with(disk::EXT)).expect("the cached file");
    // a sparse file: the valid JPEG start, then a length one past the cap (nothing is allocated)
    let f = std::fs::OpenOptions::new().write(true).open(dir.join(file)).unwrap();
    f.set_len((2u64 << 30) + 1).unwrap();
    assert_eq!(d.dims(key), None);
    assert!(d.get(key).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A picture bigger than the room pruning leaves is removed by the pruning its own write starts: `put` says it
/// was not kept (CodeRabbit on #3077).
#[test]
fn a_write_the_pruning_removes_is_not_reported_as_kept() {
    let dir = temp_dir("pruned-away");
    let d = DiskCache::new(&dir, 64);
    assert!(!d.put(hash_bytes(b"too big"), &gradient(64, 64, 9)), "pruned away at once");
    let roomy = DiskCache::new(&dir, 1 << 20);
    assert!(roomy.put(hash_bytes(b"fits"), &gradient(64, 64, 9)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The cache's folder as it is: every file with its bytes and its date.
fn folder_as_is(dir: &std::path::Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    let mut out = Vec::new();
    for f in files_under(dir) {
        let p = dir.join(&f);
        out.push((f, std::fs::read(&p).unwrap(), modified(&p)));
    }
    out
}

/// Given a cache whose gate says no (the library's path leads to another folder than the one it was
/// opened from, issue #3240), when it is asked to write, prune, clear, tidy, or to read a thumbnail
/// that it would take over, touch or remove, then its folder is as it was: nothing is written, made,
/// renamed or removed, and reads still serve. With the gate open again, all of that works.
#[test]
fn a_closed_gate_keeps_the_cache_from_changing_its_folder() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = temp_dir("gate");
    let open = Arc::new(AtomicBool::new(true));
    let d = DiskCache::new(&dir, 10 << 20);
    let flag = open.clone();
    d.set_gate(Arc::new(move || flag.load(Ordering::SeqCst)));

    let (kept, stale, old, junk) = (hash_bytes(b"kept"), hash_bytes(b"stale"), hash_bytes(b"old"), hash_bytes(b"junk"));
    let path = |k: Hash128, ext: &str| {
        let hex = k.to_string();
        dir.join(&hex[..2]).join(format!("{hex}.{ext}"))
    };
    assert!(d.put(kept, &gradient(160, 100, 1)));
    assert!(d.put(stale, &gradient(160, 100, 2)));
    let jpeg = disk::encode_jpeg(&gradient(160, 100, 3)).unwrap();
    for (key, ext, bytes) in [(old, "jpg", &jpeg[..]), (junk, "lcthumb", b"not a picture")] {
        std::fs::create_dir_all(path(key, ext).parent().unwrap()).unwrap();
        std::fs::write(path(key, ext), bytes).unwrap();
    }
    // not used for two months: reading it brings its date forward
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 24 * 3600);
    std::fs::File::options().write(true).open(path(stale, "lcthumb")).unwrap().set_modified(long_ago).unwrap();
    let before = folder_as_is(&dir);

    open.store(false, Ordering::SeqCst);
    assert!(!d.put(hash_bytes(b"new"), &gradient(160, 100, 4)), "not written");
    assert!(d.get(kept).is_some() && d.get(stale).is_some(), "reads still serve, and touch nothing");
    assert!(d.get(old).is_some(), "found under the name of before, and not renamed");
    assert!(d.get(junk).is_none(), "unreadable, and not removed");
    d.set_budget(1);
    d.prune();
    assert!(d.clear().stopped.is_some(), "a clear that the gate keeps out is not said to be done");
    assert_eq!(d.take_over_old(&|| false, &|_, _| {}), 0);
    assert_eq!(folder_as_is(&dir), before, "the folder is as it was");
    // a folder that isn't there is not made
    let fresh = temp_dir("gate-fresh").join("thumbs");
    let nowhere = DiskCache::new(&fresh, 10 << 20);
    nowhere.set_gate(Arc::new(|| false));
    assert!(!nowhere.put(kept, &gradient(160, 100, 1)));
    assert!(!fresh.exists());

    open.store(true, Ordering::SeqCst);
    d.set_budget(10 << 20);
    assert_eq!(d.take_over_old(&|| false, &|_, _| {}), 1, "the thumbnail under the name of before is taken over");
    assert!(d.get(junk).is_none() && !path(junk, "lcthumb").exists(), "an unreadable one goes");
    assert!(d.put(hash_bytes(b"new"), &gradient(160, 100, 4)));
    assert!(d.get(stale).is_some() && modified(&path(stale, "lcthumb")) > long_ago, "and one not used for long is touched");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `n` files of the cache's own shape named by the keys `0..n`, all in one shard, holding `bytes`.
fn thumbnails_named(dir: &std::path::Path, n: usize, ext: &str, bytes: &[u8]) -> Vec<std::path::PathBuf> {
    (0..n as u128)
        .map(|i| {
            let hex = Hash128((0xab << 120) | i).to_string();
            let path = dir.join(&hex[..2]).join(format!("{hex}.{ext}"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path
        })
        .collect()
}

/// A gate that closes while the cache is pruned or cleared stops the pass at the next look (every
/// `TIDY_GATE_EVERY` files), not only at the one before it starts: no more files are removed from
/// the folder the library's path leads to now (issue #3240). With the gate open again the rest goes.
#[test]
fn a_gate_that_closes_during_a_prune_or_a_clear_stops_it() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let n = disk::TIDY_GATE_EVERY * 2 + 44;
    for what in ["prune", "clear"] {
        let dir = temp_dir(&format!("gate-pass-{what}"));
        let files = thumbnails_named(&dir, n, "lcthumb", b"x");
        let d = DiskCache::new(&dir, 1);
        // open for the look before the pass starts and for no other, until it is opened again
        let (looks, reopened) = (AtomicUsize::new(0), Arc::new(AtomicBool::new(false)));
        let again = reopened.clone();
        d.set_gate(Arc::new(move || looks.fetch_add(1, Ordering::SeqCst) < 1 || again.load(Ordering::SeqCst)));
        let pass = |d: &DiskCache| {
            if what == "prune" {
                d.prune();
                None
            } else {
                Some(d.clear())
            }
        };

        let cleared = pass(&d);
        assert!(cleared.is_none_or(|c| c.stopped.is_some() && !c.complete()), "{what}: a clear the gate stopped says so");
        let left = files.iter().filter(|p| p.exists()).count();
        assert_eq!(left, n - disk::TIDY_GATE_EVERY, "{what}: stopped at the first look inside the pass");

        reopened.store(true, Ordering::SeqCst);
        pass(&d);
        assert_eq!(files.iter().filter(|p| p.exists()).count(), 0, "{what}: with the gate open again the rest goes");
        assert_eq!(d.known_size(), Some(0), "{what}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The same for the takeover of old thumbnails: the gate closed from the progress callback at the
/// last file before a look stops it right there, with the files it hadn't got to as they were and the
/// folder not marked as tidied, so the rest is done at the next open. (The test above closes the gate
/// before the call, which the first look of the takeover catches.)
#[test]
fn a_gate_that_closes_during_the_takeover_stops_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let n = disk::TIDY_GATE_EVERY + 44;
    let dir = temp_dir("gate-takeover");
    let jpeg = disk::encode_jpeg(&gradient(32, 20, 3)).unwrap();
    let old = thumbnails_named(&dir, n, "jpg", &jpeg);
    let open = Arc::new(AtomicBool::new(true));
    let d = DiskCache::new(&dir, 100 << 20);
    let flag = open.clone();
    d.set_gate(Arc::new(move || flag.load(Ordering::SeqCst)));

    let taken = d.take_over_old(&|| false, &|done, _| {
        if done == disk::TIDY_GATE_EVERY - 1 {
            open.store(false, Ordering::SeqCst);
        }
    });
    assert_eq!(taken, disk::TIDY_GATE_EVERY, "stopped at the look after the last one it was allowed");
    let left: Vec<_> = old.iter().filter(|p| p.exists()).collect();
    assert_eq!(left.len(), n - disk::TIDY_GATE_EVERY, "the others are as they were");
    assert!(left.iter().all(|p| std::fs::read(p).unwrap() == jpeg && !p.with_extension("lcthumb").exists()));
    assert!(d.needs_tidying() && !dir.join("CACHEDIR.TAG").exists(), "not finished, so not marked as done");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A chosen cache folder that is missing (its drive unplugged) counts as empty only while it is
/// missing: once it is back, the thumbnails it holds are counted, so its size limit applies to
/// them (issue #903: the 0 was kept, and the folder grew past its limit by what it held).
#[test]
fn a_missing_chosen_folder_is_counted_once_it_is_back() {
    let root = temp_dir("missing-size");
    let dir = root.join("chosen");
    let away = ours(&dir, 1 << 20);
    assert_eq!(away.size(), 0);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(ours(&dir, 1 << 20).put(hash_bytes(b"back"), &gradient(8, 8, 3)));
    assert!(away.size() > 0, "the thumbnail in the folder that came back is counted");
    let _ = std::fs::remove_dir_all(&root);
}

/// Clearing or pruning a chosen cache whose folder is not there (its drive unplugged) removes
/// nothing, says so, and keeps the bytes as they were known: once the folder is back its thumbnails
/// are still there and counted, so its size limit applies to them (issue #903: Clear Cache reported
/// success and kept 0 bytes for good).
#[test]
fn clearing_a_missing_chosen_folder_is_said_and_forgets_nothing() {
    let root = temp_dir("clear-away");
    let (dir, aside) = (root.join("chosen"), root.join("aside"));
    std::fs::create_dir_all(&dir).unwrap();
    let d = ours(&dir, 1 << 20);
    assert!(d.put(hash_bytes(b"kept"), &gradient(8, 8, 1)));
    let held = d.size();
    assert!(held > 0);
    std::fs::rename(&dir, &aside).unwrap();
    assert!(!d.clear().complete(), "a folder that is not there is not cleared");
    d.prune();
    assert_eq!(d.known_size(), Some(held), "neither the clear nor the prune took the missing folder for an empty one");
    std::fs::rename(&aside, &dir).unwrap();
    let on_disk = ours(&dir, 1 << 20).size();
    assert!(on_disk > 0, "the thumbnail is still there");
    assert_eq!(d.size(), on_disk);
    // a count while it is missing is not kept either: the folder is counted as it is once back
    d.forget_size();
    std::fs::rename(&dir, &aside).unwrap();
    assert_eq!(d.size(), 0);
    std::fs::rename(&aside, &dir).unwrap();
    assert_eq!(d.size(), on_disk);
    // and with the folder there, a clear is one
    assert!(d.clear().complete());
    assert_eq!((d.size(), ours(&dir, 1 << 20).size()), (0, 0));
    let _ = std::fs::remove_dir_all(&root);
}

/// A chosen folder that goes away while it is listed (a drive unplugged midway) is taken for
/// neither an empty folder nor a cleared one: a clear says so, and a count made then is not kept,
/// so the folder is counted as it is once back (issue #903).
#[test]
fn a_chosen_folder_gone_while_it_is_listed_is_not_counted() {
    let root = temp_dir("listed-away");
    let (dir, aside) = (root.join("chosen"), root.join("aside"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(ours(&dir, 1 << 20).put(hash_bytes(b"one"), &gradient(8, 8, 1)));
    // a cache's first listing takes the folder away once it has been made (where an unplugged drive would)
    let pull = |d: &DiskCache| {
        let (dir, aside) = (dir.clone(), aside.clone());
        let first = std::sync::atomic::AtomicBool::new(true);
        d.set_hold(Arc::new(move |at| {
            if at == "scan" && first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                std::fs::rename(&dir, &aside).unwrap();
            }
        }));
    };
    let d = ours(&dir, 1 << 20);
    pull(&d);
    assert!(!d.clear().complete(), "a folder gone while it was listed is not cleared");
    std::fs::rename(&aside, &dir).unwrap();
    let on_disk = ours(&dir, 1 << 20).size();
    assert!(on_disk > 0, "the thumbnail is still there");
    let c = ours(&dir, 1 << 20);
    pull(&c);
    assert_eq!(c.size(), 0);
    std::fs::rename(&aside, &dir).unwrap();
    assert!(ours(&dir, 1 << 20).put(hash_bytes(b"two"), &gradient(8, 8, 2)));
    let on_disk = ours(&dir, 1 << 20).size();
    assert!(c.size() == on_disk && d.size() == on_disk, "the folder is counted as it is now");
    let _ = std::fs::remove_dir_all(&root);
}

/// Deleting the thumbnails of a folder that is gone (an unplugged drive) says it stopped, not that
/// it deleted them all: they are still on that drive.
#[test]
fn deleting_from_a_missing_folder_is_not_a_clean_finish() {
    let root = temp_dir("remove-missing");
    let (gone, in_use) = (root.join("gone"), root.join("in-use"));
    std::fs::create_dir_all(&in_use).unwrap();
    let h = super::disk::remove_all(&gone, super::disk::Place::Chosen, &in_use, &super::disk::Control::none());
    assert!(h.stopped.as_deref().is_some_and(|w| w.contains("not available")), "{h:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A hold for [`DiskCache::set_hold`] that holds every call until `open` (or 30 s pass), and tells
/// `entered` where it holds.
fn holding(open: Arc<std::sync::atomic::AtomicBool>, entered: std::sync::mpsc::Sender<&'static str>, only_first: bool) -> super::disk::Hold {
    let entered = std::sync::Mutex::new(entered);
    let first = std::sync::atomic::AtomicBool::new(true);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    Arc::new(move |at| {
        let _ = entered.lock().unwrap().send(at);
        if only_first && !first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        while !open.load(std::sync::atomic::Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    })
}

/// `known_size` from another thread, if it answers within 10 s.
fn looks(d: &Arc<DiskCache>) -> Result<Option<u64>, std::sync::mpsc::RecvTimeoutError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let d = d.clone();
    std::thread::spawn(move || {
        let _ = tx.send(d.known_size());
    });
    rx.recv_timeout(std::time::Duration::from_secs(10))
}

/// A look at the bytes a cache holds (each frame of Settings) never waits on a count of its folder
/// or on a write into it, either of which a sleeping share can hold (issue #903); what is kept in
/// the end is what is on disk.
#[test]
fn the_known_size_never_waits_on_a_count_or_a_write() {
    let root = temp_dir("known-size");
    let dir = root.join("c");
    let d = Arc::new(DiskCache::new(&dir, 1 << 30));
    assert!(d.put(hash_bytes(b"first"), &gradient(8, 8, 1)));
    d.forget_size();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (entered, inside) = std::sync::mpsc::channel();
    d.set_hold(holding(open.clone(), entered, false));
    let wait = std::time::Duration::from_secs(10);
    // a count held when it has listed the folder
    let counting = {
        let d = d.clone();
        std::thread::spawn(move || d.size())
    };
    assert_eq!(inside.recv_timeout(wait), Ok("scan"));
    assert_eq!(looks(&d), Ok(None), "the look waited for the count");
    // a write held inside the cache: it counts the folder first, with the lock writes take held
    let writing = {
        let d = d.clone();
        std::thread::spawn(move || d.put(hash_bytes(b"second"), &gradient(8, 8, 2)))
    };
    assert_eq!(inside.recv_timeout(wait), Ok("scan"), "the write did not start while the count was held");
    assert!(looks(&d).is_ok(), "the look waited for the write");
    open.store(true, std::sync::atomic::Ordering::SeqCst);
    counting.join().unwrap();
    assert!(writing.join().unwrap());
    let on_disk = DiskCache::new(&dir, 1 << 30).size();
    assert_eq!((d.size(), d.known_size()), (on_disk, Some(on_disk)));
    let _ = std::fs::remove_dir_all(&root);
}

/// A count made while a thumbnail was written and the count forgotten (files moved in) is not
/// kept: the next look counts the folder again, so the stored count is never left short.
#[test]
fn a_count_made_while_the_files_changed_is_not_kept() {
    let root = temp_dir("stale-size");
    let dir = root.join("c");
    let d = Arc::new(DiskCache::new(&dir, 1 << 30));
    assert!(d.put(hash_bytes(b"first"), &gradient(8, 8, 1)));
    d.forget_size();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (entered, inside) = std::sync::mpsc::channel();
    d.set_hold(holding(open.clone(), entered, true));
    let counting = {
        let d = d.clone();
        std::thread::spawn(move || d.size())
    };
    // the count has listed the folder (one thumbnail); then another is written and the count forgotten
    assert_eq!(inside.recv_timeout(std::time::Duration::from_secs(10)), Ok("scan"));
    assert!(d.put(hash_bytes(b"second"), &gradient(16, 16, 2)));
    d.forget_size();
    open.store(true, std::sync::atomic::Ordering::SeqCst);
    counting.join().unwrap();
    let on_disk = DiskCache::new(&dir, 1 << 30).size();
    assert_eq!(d.size(), on_disk, "the count made before the write was kept");
    let _ = std::fs::remove_dir_all(&root);
}

/// Two keys whose thumbnails are in different shard folders.
fn two_shards() -> (Hash128, Hash128) {
    let ka = hash_bytes(b"a");
    let kb = (0u32..).map(|i| hash_bytes(&i.to_le_bytes())).find(|k| k.to_string()[..2] != ka.to_string()[..2]).unwrap();
    (ka, kb)
}

fn thumb_in(dir: &std::path::Path, k: Hash128) -> std::path::PathBuf {
    dir.join(&k.to_string()[..2]).join(format!("{k}.lcthumb"))
}

/// A shard folder of the old cache that is also the one of that name in the folder in use (here
/// through a link from the folder in use; a bind mount is the same) is kept by a delete and by a
/// move: its thumbnails are the cache in use's (issue #903). The other shards are handled.
#[cfg(unix)]
#[test]
fn a_shard_shared_with_the_folder_in_use_is_never_emptied() {
    let root = temp_dir("shared-shard");
    let (old, in_use) = (root.join("old"), root.join("in-use"));
    let c = DiskCache::new(&old, 1 << 20);
    let (ka, kb) = two_shards();
    assert!(c.put(ka, &gradient(8, 8, 1)) && c.put(kb, &gradient(8, 8, 2)));
    std::fs::create_dir_all(&in_use).unwrap();
    let shard = ka.to_string()[..2].to_string();
    std::os::unix::fs::symlink(old.join(&shard), in_use.join(&shard)).unwrap();
    let none = super::disk::Control::none();
    let h = super::disk::remove_all(&old, super::disk::Place::Library, &in_use, &none);
    assert_eq!((h.done, h.kept, h.failed_count, h.total), (1, 1, 0, 2), "{h:?}");
    assert!(thumb_in(&old, ka).is_file(), "the thumbnail of the shared shard stays");
    assert!(!thumb_in(&old, kb).exists());
    assert!(c.put(kb, &gradient(8, 8, 2)));
    let h = super::disk::move_all(&old, super::disk::Place::Library, &in_use, &none);
    assert_eq!((h.done, h.kept, h.failed_count), (1, 1, 0), "{h:?}");
    assert!(thumb_in(&old, ka).is_file() && thumb_in(&in_use, kb).is_file());
    let _ = std::fs::remove_dir_all(&root);
}

/// The same with the folders' identities given (where no link or mount is made): a shard whose
/// identity is that of the shard of that name in the folder in use is kept by a delete and by a
/// move. One whose identity (or that of its namesake in the folder in use) can't be read is left
/// too, but as a failure that says why: it is not known to be in the cache in use. Shards of other
/// identities are handled.
#[test]
fn a_shard_of_the_same_identity_is_kept_and_an_unknown_one_fails() {
    use super::disk::FolderId;
    let root = temp_dir("shard-identity");
    let (old, in_use) = (root.join("old"), root.join("in-use"));
    let c = DiskCache::new(&old, 1 << 20);
    let (ka, kb) = two_shards();
    let put = || assert!(c.put(ka, &gradient(8, 8, 1)) && c.put(kb, &gradient(8, 8, 2)));
    put();
    for k in [ka, kb] {
        std::fs::create_dir_all(in_use.join(&k.to_string()[..2])).unwrap();
    }
    let (a, b) = (ka.to_string()[..2].to_string(), kb.to_string()[..2].to_string());
    // (`unknown`: the shard of that name in that folder can't be identified)
    let identify =
        |same: Option<String>, unknown: Option<(String, std::path::PathBuf)>| -> Box<dyn Fn(&std::path::Path) -> Option<Option<FolderId>>> {
            Box::new(move |p: &std::path::Path| {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
                if unknown.as_ref().is_some_and(|(n, under)| *n == name && p.parent() == Some(under.as_path())) {
                    return None;
                }
                Some(Some(if Some(&name) == same.as_ref() { FolderId::Path(name.into()) } else { FolderId::Path(p.to_path_buf()) }))
            })
        };
    let none = super::disk::Control::none();
    for (is, run, unknown_in) in [("remove", 0, &old), ("move", 1, &old), ("remove", 0, &in_use), ("move", 1, &in_use)] {
        super::disk::FOLDER_ID.with(|f| *f.borrow_mut() = Some(identify(Some(a.clone()), Some((b.clone(), unknown_in.clone())))));
        let h = if run == 0 {
            super::disk::remove_all(&old, super::disk::Place::Library, &in_use, &none)
        } else {
            super::disk::move_all(&old, super::disk::Place::Library, &in_use, &none)
        };
        assert_eq!((h.done, h.kept, h.failed_count), (0, 1, 1), "{is}, {}: {h:?}", unknown_in.display());
        let why = h.failed.first().map(String::as_str).unwrap_or_default();
        assert!(why.contains(&kb.to_string()) && why.contains("can't be read"), "{is}: the failure names the thumbnail and why: {why}");
        assert!(thumb_in(&old, ka).is_file() && thumb_in(&old, kb).is_file(), "{is}");
        // other identities: handled
        super::disk::FOLDER_ID.with(|f| *f.borrow_mut() = Some(identify(None, None)));
        let h = if run == 0 {
            super::disk::remove_all(&old, super::disk::Place::Library, &in_use, &none)
        } else {
            super::disk::move_all(&old, super::disk::Place::Library, &in_use, &none)
        };
        assert_eq!((h.done, h.kept), (2, 0), "{is}: {h:?}");
        put();
    }
    super::disk::FOLDER_ID.with(|f| *f.borrow_mut() = None);
    let _ = std::fs::remove_dir_all(&root);
}

/// Discard is said to be done only when every cache file is gone (issue #903): a shard folder that
/// can't be listed (a share that answers a look but not a listing), a cache folder that can't be
/// listed, and a file that can't be removed are each counted in what the clear says, and the bytes
/// on disk are then not known (counted again by the next look), never 0. Each, once it can, is
/// cleared.
/// Every way the cache touches a chosen folder (read, size read, write, prune, count, clear) against
/// every state of the folder at its path (issue #903): only a folder proven this library's by its
/// owner file is used. One that is away, holds another library's word, holds thumbnails and no
/// word, or came back as another folder at the path (a drive swapped with no look in between) is
/// neither read, written, pruned, counted nor cleared, and what was found is told once.
#[test]
fn a_chosen_folder_is_used_only_while_it_is_proven_ours() {
    let root = temp_dir("owner-table");
    let dir = root.join("drive").join("thumbs");
    let key = |i: u8| hash_bytes(&[i, 7]);
    // a folder at the path, as `state` makes it, holding a thumbnail of key 9 and one unreadable file of key 8
    let make = |state: &str| {
        let _ = std::fs::remove_dir_all(root.join("drive"));
        std::fs::create_dir_all(&dir).unwrap();
        match state {
            "ours" => disk::mark(&dir, WORD).unwrap(),
            "another word" => disk::mark(&dir, "fedcba9876543210fedcba9876543210").unwrap(),
            _ => {}
        }
        assert!(DiskCache::new(&dir, 1 << 30).put(key(9), &gradient(8, 8, 9)));
        let bad = thumb_in(&dir, key(8));
        std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
        std::fs::write(&bad, b"not a picture").unwrap();
    };
    for state in ["ours", "away", "another word", "no word", "came back as another"] {
        let _ = std::fs::remove_dir_all(root.join("drive"));
        let d = DiskCache::chosen(&dir, 1 << 30, WORD);
        match state {
            "away" => {
                let _ = std::fs::remove_dir_all(root.join("drive"));
            }
            "came back as another" => {
                // proven ours and in use; then another folder at the path, with no look in between
                make("ours");
                assert_eq!(d.look(), disk::Look::Usable);
                assert!(d.get(key(9)).is_some());
                std::fs::rename(root.join("drive"), root.join("drive-before")).unwrap();
                make("no word");
            }
            other => make(other),
        }
        // (the first look, as the library makes when it opens; a folder that came back as another
        // was looked at before it changed, so its reads are still open)
        if state != "came back as another" {
            d.look();
        }
        let used = state == "ours";
        // a read that finds a file it can't decode removes it only in a folder proven ours now
        let _ = d.get(key(8));
        if state != "away" {
            assert_eq!(!thumb_in(&dir, key(8)).exists(), used, "{state}: an unreadable file removed by a read");
        }
        assert_eq!(d.put(key(1), &gradient(8, 8, 1)), used, "{state}: write");
        assert_eq!(d.get(key(9)).is_some(), used, "{state}: read");
        assert_eq!(d.dims(key(9)).is_some(), used, "{state}: size read");
        assert_eq!(d.size() > 0, used, "{state}: count");
        d.set_budget(0);
        d.prune();
        d.set_budget(1 << 30);
        let c = d.clear();
        assert_eq!(c.complete(), used, "{state}: clear {c:?}");
        if state != "away" {
            assert_eq!(thumb_in(&dir, key(9)).is_file(), !used, "{state}: its thumbnail is as it was");
        }
        assert_eq!(d.readable(), used, "{state}");
        match state {
            "ours" => assert_eq!(d.take_notice(), None, "{state}"),
            _ => {
                let told = d.take_notice();
                assert_eq!(told == Some(disk::Look::Away), state == "away", "{state}: {told:?}");
                assert!(told.is_some(), "{state}: told");
                // (another look finds the same: not told again)
                assert!(!d.put(key(3), &gradient(8, 8, 3)));
                assert_eq!(d.take_notice(), None, "{state}: told once");
            }
        }
        let _ = std::fs::remove_dir_all(root.join("drive-before"));
    }
    // a folder that is proven ours again is used again
    make("no word");
    let d = DiskCache::chosen(&dir, 1 << 30, WORD);
    assert!(!d.put(key(2), &gradient(8, 8, 2)));
    disk::mark(&dir, WORD).unwrap();
    assert!(d.put(key(2), &gradient(8, 8, 2)) && d.get(key(2)).is_some() && d.readable());
    let _ = std::fs::remove_dir_all(&root);
}

/// Reads of a chosen folder are shut until a look has proven it ours, and shut again by a look that
/// finds it away: a folder that then appears (with another cache's thumbnail and a file the cache
/// can't decode) is not read, and nothing in it is removed or touched, before a look asks (issue
/// #903). A look (any write's) opens the reads of a folder of ours.
#[test]
fn reads_stay_shut_until_a_look_proves_the_folder_ours() {
    let root = temp_dir("owner-shut");
    let dir = root.join("thumbs");
    let (theirs, bad) = (hash_bytes(b"theirs"), hash_bytes(b"bad"));
    let d = ours(&dir, 1 << 30);
    assert_eq!(d.look(), disk::Look::Away);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(DiskCache::new(&dir, 1 << 30).put(theirs, &gradient(8, 8, 9)));
    std::fs::write(thumb_in(&dir, theirs).with_file_name(format!("{bad}.lcthumb")), b"junk").unwrap();
    let bad_file = thumb_in(&dir, theirs).with_file_name(format!("{bad}.lcthumb"));
    assert!(d.get(theirs).is_none() && d.dims(theirs).is_none(), "read before it was asked about");
    assert!(d.get(bad).is_none());
    assert!(bad_file.is_file(), "removed in a folder not asked about");
    // proven ours: a fresh cache's reads are shut too, until its first look
    disk::mark(&dir, WORD).unwrap();
    let fresh = DiskCache::chosen(&dir, 1 << 30, WORD);
    assert!(fresh.get(theirs).is_none(), "read before any look");
    assert!(fresh.put(hash_bytes(b"mine"), &gradient(8, 8, 1)));
    assert!(fresh.get(theirs).is_some(), "a write's look opened the reads");
    let _ = std::fs::remove_dir_all(&root);
}

/// A claim of `dir` as it is now (`tag`: made for the cache), for a cache.
fn claim(dir: &std::path::Path, tag: bool) -> disk::Claimed {
    Arc::new(std::sync::Mutex::new(Some(disk::Claim::of(dir, tag).unwrap())))
}

/// The owner file is written only by a claim (the person chose the folder) and only where there is
/// none: a claimed folder with no owner file is marked, and declared a cache when it was made for
/// it; one marked as another library's is never marked over, and stays unused.
#[test]
fn only_a_claim_marks_a_folder_and_never_over_another_mark() {
    let root = temp_dir("owner-claim");
    let (plain, made, other) = (root.join("plain"), root.join("made"), root.join("other"));
    for d in [&plain, &made, &other] {
        std::fs::create_dir_all(d).unwrap();
    }
    disk::mark(&other, "fedcba9876543210fedcba9876543210").unwrap();
    let k = hash_bytes(b"claimed");
    // not claimed: no mark is written, nothing is
    let d = DiskCache::chosen(&plain, 1 << 30, WORD);
    assert!(!d.put(k, &gradient(8, 8, 1)));
    assert!(!plain.join(disk::OWNER).exists() && std::fs::read_dir(&plain).unwrap().count() == 0);
    let d = DiskCache::chosen(&plain, 1 << 30, WORD).with_claim(claim(&plain, false));
    assert!(d.put(k, &gradient(8, 8, 1)));
    assert_eq!(disk::owner_word(&plain).unwrap().as_deref(), Some(WORD));
    assert!(!plain.join(disk::TAG).exists(), "a folder that was there is not declared a cache");
    let d = DiskCache::chosen(&made, 1 << 30, WORD).with_claim(claim(&made, true));
    assert_eq!(d.look(), disk::Look::Usable);
    assert!(made.join(disk::TAG).is_file(), "a folder made for the cache is declared one");
    let d = DiskCache::chosen(&other, 1 << 30, WORD).with_claim(claim(&other, true));
    assert!(!d.put(k, &gradient(8, 8, 1)));
    assert_eq!(disk::owner_word(&other).unwrap().as_deref(), Some("fedcba9876543210fedcba9876543210"), "marked over");
    assert!(!other.join(disk::TAG).exists());
    assert!(matches!(disk::is_ours(&other, WORD), disk::Look::Refused(why) if why.contains("another")));
    assert!(matches!(disk::is_ours(std::path::Path::new("relative/thumbs"), WORD), disk::Look::Refused(_)));
    assert!(matches!(disk::is_ours(&other, ""), disk::Look::Refused(_)), "no word proves nothing");
    let _ = std::fs::remove_dir_all(&root);
}

/// A claim is for the folder the change checked, not for its path (issue #903): the first look
/// after the change makes it or drops it. A folder away at that look (then back, the very same
/// one), or another folder put at the path before it (a drive swapped while the old folder's
/// writes held the look back), is never marked, tagged or written, and the person's files in it
/// stay as they are; what was found is told, and the folder is used once chosen again.
#[test]
fn a_claim_is_for_the_folder_that_was_checked() {
    let root = temp_dir("claim-bound");
    let dir = root.join("thumbs");
    let (aside, notes) = (root.join("aside"), dir.join("notes.txt"));
    let untouched = |what: &str| {
        assert!(!dir.join(disk::OWNER).exists() && !dir.join(disk::TAG).exists(), "{what}: marked or tagged");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{what}: written");
        assert_eq!(std::fs::read(&notes).unwrap(), b"mine", "{what}");
    };
    // away at the first look, then the same folder back
    std::fs::create_dir_all(&dir).unwrap();
    let claimed = claim(&dir, true);
    std::fs::write(&notes, b"mine").unwrap();
    std::fs::rename(&dir, &aside).unwrap();
    let d = DiskCache::chosen(&dir, 1 << 30, WORD).with_claim(claimed);
    assert_eq!(d.look(), disk::Look::Away);
    assert_eq!(d.take_notice(), Some(disk::Look::Away));
    std::fs::rename(&aside, &dir).unwrap();
    assert!(matches!(d.look(), disk::Look::Refused(_)));
    assert!(!d.put(hash_bytes(b"k"), &gradient(8, 8, 1)));
    untouched("back after a look found it away");
    assert!(matches!(d.take_notice(), Some(disk::Look::Refused(_))), "told");
    // another folder at the path before the first look
    std::fs::rename(&dir, &aside).unwrap();
    let claimed = claim(&aside, true);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&notes, b"mine").unwrap();
    let d = DiskCache::chosen(&dir, 1 << 30, WORD).with_claim(claimed);
    assert!(matches!(d.look(), disk::Look::Refused(_)));
    assert!(!d.put(hash_bytes(b"k"), &gradient(8, 8, 1)));
    untouched("another folder at the path");
    // chosen again: claimed as it is now, and used
    let d = DiskCache::chosen(&dir, 1 << 30, WORD).with_claim(claim(&dir, false));
    assert!(d.put(hash_bytes(b"k"), &gradient(8, 8, 1)) && d.readable());
    assert_eq!(std::fs::read(&notes).unwrap(), b"mine");
    let _ = std::fs::remove_dir_all(&root);
}

/// Two caches of one folder share its claim (a Discard swaps in a fresh cache before the claim is
/// made): it is made once, by whichever looks first, and neither finds the folder unmarked.
#[test]
fn caches_of_one_folder_share_its_claim() {
    let root = temp_dir("claim-shared");
    let dir = root.join("thumbs");
    std::fs::create_dir_all(&dir).unwrap();
    let old = DiskCache::chosen(&dir, 1 << 30, WORD).with_claim(claim(&dir, false));
    let fresh = DiskCache::chosen(&dir, 1 << 30, WORD).with_claim(old.claimed());
    assert_eq!(fresh.look(), disk::Look::Usable);
    assert_eq!(old.look(), disk::Look::Usable);
    assert_eq!((old.take_notice(), fresh.take_notice()), (None, None));
    let _ = std::fs::remove_dir_all(&root);
}

/// A look held on a sleeping share holds up nobody but its caller: what the window reads of the
/// cache (the refusal, the size known) answers at once, and another write does its own look.
#[test]
fn a_look_held_on_a_share_holds_nobody_else() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let root = temp_dir("look-held");
    let dir = root.join("thumbs");
    std::fs::create_dir_all(&dir).unwrap();
    let d = Arc::new(ours(&dir, 1 << 30));
    let (first, open) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
    let (entered, inside) = std::sync::mpsc::channel();
    let entered = std::sync::Mutex::new(entered);
    let (f, gate, until) = (first.clone(), open.clone(), Instant::now() + Duration::from_secs(30));
    d.set_hold(Arc::new(move |at| {
        if at == "look" && f.swap(false, Ordering::SeqCst) {
            let _ = entered.lock().unwrap().send(());
            while !gate.load(Ordering::SeqCst) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }));
    let writer = {
        let d = d.clone();
        std::thread::spawn(move || d.put(hash_bytes(b"first"), &gradient(8, 8, 1)))
    };
    inside.recv_timeout(Duration::from_secs(20)).unwrap();
    let t0 = Instant::now();
    assert_eq!(d.take_notice(), None);
    assert_eq!(d.known_size(), None);
    assert!(d.put(hash_bytes(b"second"), &gradient(8, 8, 2)), "another write does its own look");
    assert!(t0.elapsed() < Duration::from_secs(5), "waited on the held look: {:?}", t0.elapsed());
    open.store(true, Ordering::SeqCst);
    assert!(writer.join().unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_clear_that_could_not_list_or_remove_everything_says_so() {
    let root = temp_dir("clear-partial");
    let dir = root.join("chosen");
    std::fs::create_dir_all(&dir).unwrap();
    let d = ours(&dir, 1 << 20);
    let (ka, kb) = two_shards();
    let put = || assert!(d.put(ka, &gradient(8, 8, 1)) && d.put(kb, &gradient(8, 8, 2)));
    let unlistable = |p: Option<std::path::PathBuf>| super::disk::UNLISTABLE.with(|u| *u.borrow_mut() = p.into_iter().collect());
    // a shard that can't be listed
    put();
    unlistable(Some(dir.join(&kb.to_string()[..2])));
    let c = d.clear();
    assert!(!c.complete() && c.unlisted == 1 && c.removed == 1, "{c:?}");
    assert!(thumb_in(&dir, kb).is_file() && !thumb_in(&dir, ka).exists());
    assert_eq!(d.known_size(), None, "what was not listed is not taken for gone");
    // the cache's folder itself can't be listed
    unlistable(Some(dir.clone()));
    let c = d.clear();
    assert!(!c.complete() && c.unlisted == 1 && c.removed == 0, "{c:?}");
    assert!(thumb_in(&dir, kb).is_file());
    unlistable(None);
    // a file that can't be removed (a folder put under its name after the listing)
    put();
    let blocked = thumb_in(&dir, ka);
    d.set_hold(Arc::new(move |at| {
        if at == "clear" && blocked.is_file() {
            std::fs::remove_file(&blocked).unwrap();
            std::fs::create_dir_all(blocked.join("inside")).unwrap();
        }
    }));
    let c = d.clear();
    assert!(!c.complete() && c.failed >= 1, "{c:?}");
    assert_eq!(d.known_size(), None);
    std::fs::remove_dir_all(thumb_in(&dir, ka)).unwrap();
    let c = d.clear();
    assert!(c.complete(), "{c:?}");
    assert_eq!((d.known_size(), ours(&dir, 1 << 20).size()), (Some(0), 0));
    let _ = std::fs::remove_dir_all(&root);
}

/// A chosen folder whose drive goes away while its files are removed is not said to be cleared,
/// and its bytes are not known then (issue #903: the check after the removals).
#[test]
fn a_chosen_folder_gone_while_it_is_cleared_is_not_cleared() {
    let root = temp_dir("clear-gone");
    let (dir, aside) = (root.join("chosen"), root.join("aside"));
    std::fs::create_dir_all(&dir).unwrap();
    let d = ours(&dir, 1 << 20);
    let (ka, kb) = two_shards();
    assert!(d.put(ka, &gradient(8, 8, 1)) && d.put(kb, &gradient(8, 8, 2)));
    let (from, to) = (dir.clone(), aside.clone());
    let once = std::sync::atomic::AtomicBool::new(true);
    d.set_hold(Arc::new(move |at| {
        if at == "clear" && once.swap(false, std::sync::atomic::Ordering::SeqCst) {
            std::fs::rename(&from, &to).unwrap();
        }
    }));
    let c = d.clear();
    assert!(!c.complete() && c.stopped.is_some(), "{c:?}");
    assert_eq!(d.known_size(), None);
    let _ = std::fs::remove_dir_all(&root);
}

/// A delete leaves a temp file whose shard folder's identity can't be read, as it leaves the
/// thumbnails there, and says so: a failure with why, but no thumbnail (issue #903).
#[test]
fn a_temp_file_left_in_a_shard_of_unknown_identity_is_a_failure() {
    let root = temp_dir("temp-unknown");
    let (old, in_use) = (root.join("old"), root.join("in-use"));
    let shard = old.join("01");
    std::fs::create_dir_all(&shard).unwrap();
    std::fs::create_dir_all(in_use.join("01")).unwrap();
    let tmp = shard.join("0123456789abcdef0123456789abcdef.tmpThreadId9");
    std::fs::write(&tmp, b"partial").unwrap();
    let unknown = shard.clone();
    super::disk::FOLDER_ID.with(|f| {
        *f.borrow_mut() =
            Some(Box::new(move |p: &std::path::Path| if p == unknown { None } else { Some(Some(super::disk::FolderId::Path(p.to_path_buf()))) }))
    });
    let seen = std::sync::Mutex::new(Vec::new());
    let progress = |done: usize, total: usize| seen.lock().unwrap().push((done, total));
    let ctl = super::disk::Control { stop: &|| false, progress: &progress, gate: &|| true };
    let h = super::disk::remove_all(&old, super::disk::Place::Library, &in_use, &ctl);
    super::disk::FOLDER_ID.with(|f| *f.borrow_mut() = None);
    assert!(tmp.is_file(), "left as it is");
    assert_eq!((h.done, h.total, h.failed_count), (0, 0, 1), "{h:?}");
    assert!(h.failed.first().is_some_and(|w| w.contains("can't be read")), "{h:?}");
    assert!(seen.lock().unwrap().iter().all(|(d, t)| d <= t), "no thumbnail counted for it: {:?}", seen.lock().unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

/// A move across drives (the rename fails) opens an entry as the cache does: one past the cache's entry bound is
/// a failure and stays where it is, never read whole into memory (PR #6935 review).
#[test]
fn a_move_across_drives_leaves_an_entry_past_the_bound_in_place() {
    let root = temp_dir("move-bound");
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    let src = from.join("big.lcthumb");
    // (sparse: no disk space used)
    std::fs::File::create(&src).unwrap().set_len((2u64 << 30) + 1).unwrap();
    let dst = to.join("big.lcthumb");
    let open = super::disk::Guarded::new(&|| true);
    assert!(super::disk::copy_across(&open, &src, &dst).is_err());
    assert!(src.is_file() && !dst.exists(), "the source stays and nothing is written");
    assert_eq!(std::fs::read_dir(&to).unwrap().count(), 0, "no temp file left");
    // an entry within the bound is moved
    let small = from.join("small.lcthumb");
    std::fs::write(&small, b"\xFF\xD8ok\xFF\xD9").unwrap();
    super::disk::copy_across(&open, &small, &to.join("small.lcthumb")).unwrap();
    assert!(!small.exists() && to.join("small.lcthumb").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

/// A chosen folder replaced at its path between two files of a Move, a Delete or a Discard (another
/// drive mounted there, holding files of the same names but not the library's mark) has none of
/// its files moved, deleted or written: ownership is proven before every change, not once per
/// pass (issue #903). The same for a destination replaced during a Move, and for the last steps of
/// a copy across drives (publishing the copy, removing the source).
#[test]
fn a_folder_replaced_between_two_files_is_not_touched() {
    use super::disk::{Control, Guarded, Place, is_ours, move_all, remove_all, stats};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let n = 5;
    // `dir` with `n` thumbnails, marked as the library's
    let filled = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir).unwrap();
        let c = ours(dir, 1 << 30);
        for i in 0..n as u32 {
            assert!(c.put(hash_bytes(&i.to_le_bytes()), &gradient(4, 4, i as u8)));
        }
    };
    // `dir` moved aside and another folder put at its path: a copy of what it holds, without the mark
    let replace = |dir: &std::path::Path, aside: &std::path::Path| {
        std::fs::rename(dir, aside).unwrap();
        std::fs::create_dir_all(dir).unwrap();
        for e in std::fs::read_dir(aside).unwrap().flatten().filter(|e| e.path().is_dir()) {
            let shard = dir.join(e.file_name());
            std::fs::create_dir_all(&shard).unwrap();
            for f in std::fs::read_dir(e.path()).unwrap().flatten() {
                std::fs::copy(f.path(), shard.join(f.file_name())).unwrap();
            }
        }
    };
    let ours_now = |d: &std::path::Path| is_ours(d, WORD) == disk::Look::Usable;
    for (what, swap_to) in [("move, old folder replaced", false), ("move, new folder replaced", true), ("delete", false)] {
        let root = temp_dir("replaced");
        let (old, new, aside) = (root.join("old"), root.join("new"), root.join("aside"));
        filled(&old);
        std::fs::create_dir_all(&new).unwrap();
        disk::mark(&new, WORD).unwrap();
        let gate = || ours_now(&old) && (what == "delete" || ours_now(&new));
        let swapped = std::sync::atomic::AtomicBool::new(false);
        let progress = |done: usize, _: usize| {
            if done == 1 && !swapped.swap(true, Ordering::SeqCst) {
                replace(if swap_to { &new } else { &old }, &aside);
            }
        };
        let ctl = Control { gate: &gate, progress: &progress, ..Control::none() };
        let h = if what == "delete" { remove_all(&old, Place::Chosen, &new, &ctl) } else { move_all(&old, Place::Chosen, &new, &ctl) };
        assert!(h.done == 1 && h.stopped.is_some(), "{what}: stopped at the next file: {h:?}");
        let there = if swap_to { &new } else { &old };
        let expect = if swap_to { 1 } else { n - 1 };
        assert_eq!(stats(there, Place::Chosen).0, expect, "{what}: the folder now at the path is as it was put there");
        if swap_to {
            assert_eq!(stats(&old, Place::Chosen).0, n - 1, "{what}: the rest stays in the old folder");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    // Discard Preview Cache of a chosen folder: replaced before its second file is removed
    let root = temp_dir("replaced-clear");
    let (dir, aside) = (root.join("chosen"), root.join("aside"));
    filled(&dir);
    let d = DiskCache::chosen(&dir, 1 << 30, WORD);
    d.look();
    let files = AtomicUsize::new(0);
    let (at, away) = (dir.clone(), aside.clone());
    d.set_hold(Arc::new(move |step| {
        if step == "clear" && files.fetch_add(1, Ordering::SeqCst) == 1 {
            replace(&at, &away);
        }
    }));
    let c = d.clear();
    assert!(c.removed == 1 && c.stopped.is_some(), "{c:?}");
    assert_eq!(stats(&dir, Place::Chosen).0, n - 1, "the folder now at the path is as it was put there");
    let _ = std::fs::remove_dir_all(&root);

    // a copy across drives: a gate that says no before the copy is published publishes nothing and keeps the source
    let root = temp_dir("replaced-copy");
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    let src = from.join("a.lcthumb");
    std::fs::write(&src, b"\xFF\xD8ok\xFF\xD9").unwrap();
    let dst = to.join("a.lcthumb");
    // open for the temp file's steps (the stale one's removal, its creation), closed from the publishing on
    let asked = AtomicUsize::new(0);
    let gate = || asked.fetch_add(1, Ordering::SeqCst) < 2;
    let g = Guarded::new(&gate);
    assert!(super::disk::copy_across(&g, &src, &dst).is_err() && g.closed());
    assert!(src.is_file() && !dst.exists(), "the source stays and nothing is published");
    // open until the copy is published, closed before the source is removed
    let asked = AtomicUsize::new(0);
    let gate = || asked.fetch_add(1, Ordering::SeqCst) < 3;
    let g = Guarded::new(&gate);
    assert!(super::disk::copy_across(&g, &src, &dst).is_err() && g.closed());
    assert!(src.is_file(), "the source is not removed once the gate says no");
    let _ = std::fs::remove_dir_all(&root);
}

/// A chosen folder replaced at its path after a look proved it ours and before the next read (a
/// drive swapped at its mount point, issue #903): the read misses, never giving a picture from the
/// folder now there; once the proven folder is back, it is read again.
#[test]
fn a_chosen_folder_replaced_after_its_look_is_not_read() {
    let root = temp_dir("replaced-read");
    let (dir, aside) = (root.join("thumbs"), root.join("aside"));
    let key = hash_bytes(&[4, 2]);
    std::fs::create_dir_all(&dir).unwrap();
    disk::mark(&dir, WORD).unwrap();
    let d = DiskCache::chosen(&dir, 1 << 30, WORD);
    assert_eq!(d.look(), disk::Look::Usable);
    assert!(d.put(key, &gradient(8, 8, 1)));
    assert!(d.get(key).is_some() && d.dims(key).is_some(), "proven ours: read");
    // another library's folder put at the path, holding a thumbnail under the same key, with no look in between
    std::fs::rename(&dir, &aside).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    disk::mark(&dir, "fedcba9876543210fedcba9876543210").unwrap();
    assert!(DiskCache::new(&dir, 1 << 30).put(key, &gradient(16, 16, 2)));
    assert!(d.get(key).is_none(), "a read from the folder put at the path");
    assert!(d.dims(key).is_none(), "a size read from the folder put at the path");
    // the proven folder back at the path: read again, with no look in between
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::rename(&aside, &dir).unwrap();
    assert_eq!(d.dims(key), Some((8, 8)), "the proven folder is back");
    assert!(d.get(key).is_some(), "the proven folder is back");
    let _ = std::fs::remove_dir_all(&root);
}
