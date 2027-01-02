use std::sync::Arc;

use lightcraft_raster::Rgba8;

use super::*;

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
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            999
        }),
    );
    // wait until the worker took the gate job
    while p.queued() > 0 {
        std::thread::yield_now();
    }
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
    while order.len() < 4 {
        if let Some(d) = p.try_recv() {
            order.push((d.slot, d.key, d.result));
        } else {
            std::thread::yield_now();
        }
    }
    assert_eq!(order, vec![(999, 0, 999), (3, 1, 3), (2, 2, 22), (1, 1, 1)]);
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
    has_started.recv().unwrap();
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
    has_started.recv().unwrap();
    let q = queued_ran.clone();
    p.submit(2, 0, 1, Box::new(move || q.store(true, Ordering::SeqCst)));
    drop(p);
    assert!(finished.load(Ordering::SeqCst), "drop returned while the job was still running");
    assert!(!queued_ran.load(Ordering::SeqCst), "a job that had not started is discarded");
}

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

    let (mut p, _release) = pool_with_a_running_job();
    assert!(!p.shutdown(std::time::Duration::ZERO));
    let t0 = std::time::Instant::now();
    drop(p);
    assert!(t0.elapsed() < std::time::Duration::from_secs(1), "dropped after a shutdown: no second wait");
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

#[test]
fn pool_stops_after_a_job_panicked_and_when_dropped_by_its_own_job() {
    // a worker that unwound is not waited for
    let mut p: JobPool<u8, ()> = JobPool::new(1);
    p.submit(1, 0, 1, Box::new(|| panic!("a job panics (expected in this test)")));
    while p.live_workers() > 0 {
        std::thread::yield_now();
    }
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
            let t0 = std::time::Instant::now();
            drop(own);
            let _ = dropped.send(t0.elapsed());
        }),
    );
    *slot.lock().unwrap() = Some(p);
    let waited = has_dropped.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert!(waited < std::time::Duration::from_secs(1), "{waited:?}");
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
    assert_eq!(has_started.recv().unwrap(), 1);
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
    d.clear();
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
                d.prune()
            } else {
                let _ = d.clear();
            }
        };

        pass(&d);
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

/// Issue #4690: a cache folder this cache made holds nothing unused, so it is not due for a sweep; one without the
/// note (left by a build from before the sweep) or swept under another renderer is, until it is marked swept.
#[test]
fn a_sweep_is_due_for_a_cache_from_before_or_another_renderer() {
    let dir = temp_dir("sweep-due");
    let _ = std::fs::remove_dir_all(&dir);
    let week = std::time::Duration::from_secs(7 * 24 * 3600);
    let made = DiskCache::new(&dir, 1 << 20);
    made.set_sweep_note("render 1\n".into());
    assert!(!made.sweep_due(week), "no folder: nothing to sweep");
    assert!(made.put(hash_bytes(b"one"), &gradient(8, 8, 1)));
    assert!(!made.sweep_due(week), "made by this cache");
    let newer = DiskCache::new(&dir, 1 << 20);
    newer.set_sweep_note("render 2\n".into());
    assert!(newer.sweep_due(week), "swept under another renderer");
    newer.mark_swept();
    assert!(!newer.sweep_due(week) && newer.sweep_due(std::time::Duration::ZERO), "swept now");
    std::fs::remove_file(dir.join(".lightcraft-swept")).unwrap();
    assert!(newer.sweep_due(week), "a folder from before");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689: a clear left to the background makes every file of before count as gone at once (not read, measured
/// or counted), also one written in the same tick of the file clock just before it, while what is written after it is
/// kept, also in the same tick. When the app quits before the files are deleted, the next cache object of the folder
/// still has them gone, and deletes them.
#[test]
fn a_clear_left_to_the_background_hides_its_files_at_once_and_the_next_open_finishes_it() {
    let dir = temp_dir("clear-later");
    let path = |k: Hash128| {
        let hex = k.to_string();
        dir.join(&hex[..2]).join(format!("{hex}.lcthumb"))
    };
    let d = DiskCache::new(&dir, 1 << 30);
    let (old, just, new) = (hash_bytes(b"before the clear"), hash_bytes(b"just before"), hash_bytes(b"after the clear"));
    assert!(d.put(old, &gradient(16, 16, 1)));
    let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(path(old)).unwrap().set_modified(earlier).unwrap();
    assert!(d.put(just, &gradient(16, 16, 2)));
    assert!(d.begin_clear(), "there are files to delete");
    assert!(d.get(old).is_none() && d.dims(old).is_none() && d.get(just).is_none(), "gone at once");
    assert!(d.put(new, &gradient(16, 16, 3)));
    assert_eq!(d.count(&|| false).map(|c| c.files), Some(1), "only what was written since counts");
    assert!(path(old).exists(), "not deleted yet");
    d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(!path(old).exists() && !path(just).exists(), "deleted");
    assert!(!d.clearing() && d.get(new).is_some(), "done, and what was written since stays");

    assert!(d.begin_clear());
    drop(d);
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.clearing() && d.get(new).is_none(), "still gone for the cache of the next open");
    d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(!path(new).exists() && !d.clearing(), "deleted then");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The file of `key` in the cache folder `dir`.
fn cache_file(dir: &std::path::Path, key: Hash128) -> std::path::PathBuf {
    let hex = key.to_string();
    dir.join(&hex[..2]).join(format!("{hex}.lcthumb"))
}

/// Issue #4689 (CodeRabbit on #4919): a write that fails while a clear's files are deleted keeps nothing, and the
/// picture of before under its key stays gone and is deleted with the others.
#[test]
fn a_write_that_fails_while_a_clear_deletes_leaves_the_picture_of_before_gone() {
    let dir = temp_dir("clear-failed-write");
    let d = DiskCache::new(&dir, 1 << 30);
    let key = hash_bytes(b"one picture");
    assert!(d.put(key, &gradient(16, 16, 1)));
    assert!(d.begin_clear());
    // the write's temp file can't be made: a folder has its name
    let tmp = cache_file(&dir, key).with_extension(format!("tmp{:?}", std::thread::current().id()).replace(['(', ')'], ""));
    std::fs::create_dir(&tmp).unwrap();
    assert!(!d.put(key, &gradient(16, 16, 2)), "not written");
    assert!(d.get(key).is_none(), "the picture of before is still gone");
    std::fs::remove_dir(&tmp).unwrap();
    d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(!cache_file(&dir, key).exists() && !d.clearing(), "and deleted with the others");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): when a cleared file can't be deleted (another program holds it open), the
/// clear is not done: its mark stays, the files still count as gone, and the next open goes on with it.
#[test]
fn a_clear_whose_file_cant_be_deleted_stays_in_force_for_the_next_open() {
    let dir = temp_dir("clear-held");
    let d = DiskCache::new(&dir, 1 << 30);
    let key = hash_bytes(b"held open");
    assert!(d.put(key, &gradient(16, 16, 1)));
    assert!(d.begin_clear());
    let file = cache_file(&dir, key);
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        // (shared with nobody: it can't be deleted while this is open)
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap()
    };
    #[cfg(unix)]
    let held = {
        use std::os::unix::fs::PermissionsExt;
        let shard = file.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&shard, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(shard.join("probe"), b"").is_ok() {
            std::fs::set_permissions(&shard, std::fs::Permissions::from_mode(0o755)).unwrap();
            lightcraft_testkit::skip!(System, "a read-only folder can be written here (running as root)");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        shard
    };
    let s = d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(s.failed > 0, "{s:?}");
    assert!(d.clearing() && d.get(key).is_none(), "the clear is still in force");
    drop(d);
    #[cfg(windows)]
    drop(held);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.clearing(), "the next open goes on with it");
    let s = d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(s.failed == 0 && !file.exists() && !d.clearing(), "and finishes it: {s:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): a picture written again after a clear's deleting listed its folder, before
/// its turn to be deleted, is a new file, and stays.
#[test]
fn a_picture_written_again_while_a_clear_deletes_its_folder_stays() {
    let dir = temp_dir("clear-rewrite");
    let d = DiskCache::new(&dir, 1 << 30);
    // (one shard folder, and as many files as go by before the deleting looks at `stop` again)
    let keys: Vec<Hash128> = (0..disk::TIDY_GATE_EVERY as u128).map(|i| Hash128((0xab << 120) | i)).collect();
    for k in &keys {
        assert!(d.put(*k, &gradient(8, 8, 1)));
    }
    assert!(d.begin_clear());
    let looks = std::cell::Cell::new(0);
    // (asked before the folder is listed, once while it is listed (after as many entries), then before its last
    // file is deleted: every picture is written again then)
    let stop = || {
        looks.set(looks.get() + 1);
        if looks.get() == 3 {
            for k in &keys {
                assert!(d.put(*k, &gradient(8, 8, 2)));
            }
        }
        false
    };
    d.finish_clear(&stop, &|_, _| {}).unwrap();
    assert_eq!(looks.get(), 3, "the folder was listed before the pictures were written again");
    let kept = keys.iter().filter(|k| d.get(**k).is_some()).count();
    assert_eq!(kept, keys.len(), "every picture written again stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Runs its closure when dropped, also while a panic unwinds: a test's threads are told to stop whatever happens.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// Issue #4689 (CodeRabbit on #4919): while the first write after a clear replaces a picture of before, a reader
/// gets either nothing or the new picture, never the one of before.
#[test]
fn a_read_during_the_first_write_after_a_clear_never_gets_the_picture_of_before() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = temp_dir("clear-read-race");
    let d = DiskCache::new(&dir, 1 << 30);
    let keys: Vec<Hash128> = (0..200u32).map(|i| hash_bytes(&i.to_le_bytes())).collect();
    for k in &keys {
        assert!(d.put(*k, &gradient(16, 16, 0)));
    }
    assert!(d.begin_clear());
    for k in &keys {
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                // (done also when the write panics: the reads stop, and the panic is the test's)
                let _done = OnDrop(|| done.store(true, Ordering::Release));
                d.put(*k, &gradient(16, 16, 250))
            });
            while !done.load(Ordering::Acquire) {
                if let Some(img) = d.get(*k) {
                    // (stored with loss: the blue of before is near 0, the new one near 250)
                    assert!(img.data[0][2] > 125, "the picture of before was read back");
                }
            }
            assert!(writer.join().unwrap(), "written");
        });
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): writes that fail while a clear's files are deleted never make the deleting
/// keep the picture of before.
#[test]
fn writes_that_fail_while_a_clear_deletes_never_keep_the_picture_of_before() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = temp_dir("clear-failed-write-race");
    let d = DiskCache::new(&dir, 1 << 30);
    let key = hash_bytes(b"one picture");
    for round in 0..300 {
        assert!(d.put(key, &gradient(16, 16, 1)));
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(cache_file(&dir, key)).unwrap().set_modified(earlier).unwrap();
        assert!(d.begin_clear());
        let (stop, writing) = (AtomicBool::new(false), AtomicBool::new(false));
        std::thread::scope(|s| {
            // (the writer stops also when this side panics)
            let _stop = OnDrop(|| stop.store(true, Ordering::Release));
            let writer = s.spawn(|| {
                // (ready also when the writer ends early, or panics: the deleting is not waited for forever)
                let _ready = OnDrop(|| writing.store(true, Ordering::Release));
                // (the write's temp file can't be made: a folder has its name)
                let tmp = cache_file(&dir, key).with_extension(format!("tmp{:?}", std::thread::current().id()).replace(['(', ')'], ""));
                std::fs::create_dir(&tmp).unwrap();
                let _tmp = OnDrop(|| {
                    let _ = std::fs::remove_dir(&tmp);
                });
                while !stop.load(Ordering::Acquire) {
                    assert!(!d.put(key, &gradient(16, 16, 2)));
                    writing.store(true, Ordering::Release);
                }
            });
            while !writing.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            d.finish_clear(&|| false, &|_, _| {}).unwrap();
            stop.store(true, Ordering::Release);
            writer.join().unwrap();
        });
        assert!(!cache_file(&dir, key).exists() && !d.clearing(), "round {round}: the picture of before was kept");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): when the clear's mark can't be removed once its files are deleted, that is a
/// failure (the engine's deleting thread stops instead of going round again), and the clear stays in force.
#[test]
fn a_clear_whose_mark_cant_be_removed_is_not_done() {
    let dir = temp_dir("clear-mark-held");
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.put(hash_bytes(b"a picture"), &gradient(16, 16, 1)));
    assert!(d.begin_clear());
    let mark = dir.join(".lightcraft-clearing");
    assert!(mark.is_file());
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        // (shared with nobody: it can't be deleted while this is open)
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&mark).unwrap()
    };
    #[cfg(unix)]
    let held = {
        use std::os::unix::fs::PermissionsExt;
        // (the picture's folder is deleted by hand first; then the cache folder can't be changed)
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            if e.path().is_dir() {
                std::fs::remove_dir_all(e.path()).unwrap();
            }
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(dir.join("probe"), b"").is_ok() {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            lightcraft_testkit::skip!(System, "a read-only folder can be written here (running as root)");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        dir.clone()
    };
    let s = d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(s.failed > 0, "{s:?}");
    assert!(d.clearing() && mark.exists(), "the clear is still in force");
    #[cfg(windows)]
    drop(held);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let s = d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(s.failed == 0 && !d.clearing() && !mark.exists(), "done once the mark can go: {s:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): a picture of before kept under the name thumbnails had earlier goes with the
/// clear, also when the same picture is written again since under the name of now.
#[test]
fn a_picture_of_before_under_its_old_name_goes_with_the_clear_when_written_again() {
    let dir = temp_dir("clear-old-name");
    let d = DiskCache::new(&dir, 1 << 30);
    let key = hash_bytes(b"one picture");
    assert!(d.put(key, &gradient(16, 16, 1)));
    let old_name = cache_file(&dir, key).with_extension("jpg");
    std::fs::copy(cache_file(&dir, key), &old_name).unwrap();
    assert!(d.begin_clear());
    assert!(d.put(key, &gradient(16, 16, 2)));
    d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(!old_name.exists(), "the file under the old name was one of before");
    assert!(cache_file(&dir, key).exists() && d.get(key).is_some(), "the one written since stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): when the clear's mark says another line than this cache's (a clear begun from
/// another session of the folder), the deleting is not done: that is a failure (the engine's deleting thread stops
/// instead of going round again), and the next open goes on by the mark.
#[test]
fn a_clear_whose_mark_says_another_line_is_not_done() {
    let dir = temp_dir("clear-mark-moved");
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.put(hash_bytes(b"a picture"), &gradient(16, 16, 1)));
    assert!(d.begin_clear());
    let mark = dir.join(".lightcraft-clearing");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&mark).unwrap().set_modified(later).unwrap();
    let s = d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(s.failed > 0, "{s:?}");
    assert!(d.clearing() && mark.exists(), "not done");
    drop(d);
    let d = DiskCache::new(&dir, 1 << 30);
    let s = d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(s.failed == 0 && !d.clearing() && !mark.exists(), "the next open finishes it: {s:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): pruning while a clear's files are deleted counts only the files that are
/// there, and leaves the clear's to its deleting: the size it keeps is that of the pictures that are there.
#[test]
fn a_prune_while_a_clear_deletes_counts_only_what_is_there() {
    let dir = temp_dir("clear-prune");
    let d = DiskCache::new(&dir, 1 << 30);
    let keys: Vec<Hash128> = (0..10u32).map(|i| hash_bytes(&i.to_le_bytes())).collect();
    for k in &keys {
        assert!(d.put(*k, &gradient(32, 32, 1)));
    }
    let each = d.size() / keys.len() as u64;
    assert!(d.begin_clear());
    let new = hash_bytes(b"written since");
    assert!(d.put(new, &gradient(32, 32, 2)));
    let there = std::fs::metadata(cache_file(&dir, new)).unwrap().len();
    d.set_budget(each * 6);
    d.prune();
    assert_eq!(d.known_size(), Some(there), "only the picture written since is there");
    assert_eq!(d.count(&|| false).map(|c| c.files), Some(1));
    assert!(d.get(new).is_some());
    d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(keys.iter().all(|k| !cache_file(&dir, *k).exists()) && !d.clearing());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689: a picture written while a clear's files are deleted is dated after that clear's line; a second clear
/// begun right after (before the clock reaches that date) still takes it.
#[test]
fn a_second_clear_right_after_the_first_takes_what_was_written_between() {
    let dir = temp_dir("clear-twice");
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.put(hash_bytes(b"before"), &gradient(16, 16, 1)));
    assert!(d.begin_clear());
    let between = hash_bytes(b"between the clears");
    assert!(d.put(between, &gradient(16, 16, 2)));
    assert!(d.get(between).is_some(), "written since the first clear");
    assert!(d.begin_clear());
    assert!(d.get(between).is_none(), "taken by the second");
    d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(!cache_file(&dir, between).exists() && !d.clearing());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Work on the writer thread may queue more work (a removal goes on in turns, issue #4690) while a clear is waiting
/// for the cache: neither waits for the other for good.
#[test]
fn writer_work_can_queue_more_while_a_clear_waits() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    let dir = temp_dir("queue-while-clearing");
    let cache = Arc::new(PreviewCache::with_disk(1 << 20, &dir, 1 << 20));
    let (started, has_started) = channel();
    let (go, may_go) = channel::<()>();
    let (done, is_done) = channel();
    let weak = Arc::downgrade(&cache);
    cache.after_writes(Box::new(move |_| {
        let _ = started.send(());
        let _ = may_go.recv();
        if let Some(c) = weak.upgrade() {
            c.after_writes(Box::new(move |_| {
                let _ = done.send(());
            }));
        }
    }));
    has_started.recv_timeout(Duration::from_secs(10)).unwrap();
    let clearing = {
        let c = cache.clone();
        std::thread::spawn(move || c.clear())
    };
    // (time for the clear to be waiting for the cache)
    std::thread::sleep(Duration::from_millis(200));
    go.send(()).unwrap();
    assert!(is_done.recv_timeout(Duration::from_secs(10)).is_ok(), "the work queued from the writer thread ran");
    clearing.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sweep can be stopped while it lists a big shard folder, not only between folders or while it removes files: a
/// folder of files that all stay may be thousands of entries on a slow drive.
#[test]
fn a_sweep_stops_while_it_lists_a_big_shard() {
    let dir = temp_dir("sweep-stop-listing");
    let _ = std::fs::remove_dir_all(&dir);
    let shard = dir.join("ab");
    std::fs::create_dir_all(&shard).unwrap();
    for i in 0..(3 * crate::disk::TIDY_GATE_EVERY) {
        std::fs::write(shard.join(format!("ab{i:030x}.{}", crate::disk::EXT)), b"x").unwrap();
    }
    let disk = DiskCache::new(&dir, 1 << 30);
    let asked = std::sync::atomic::AtomicUsize::new(0);
    // (go on into the first shard, then stop at the next look)
    let stop = || asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0;
    let swept = disk.sweep(&|_| true, std::time::SystemTime::now() + std::time::Duration::from_secs(3600), &stop, &|_, _| {});
    assert!(swept.is_none(), "stopped while listing: {swept:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): a read that opened a cleared file just before the clear's deleting removed it
/// and finished never gets the picture of before, though there is no clear by the time it looks at the file's date.
#[test]
fn a_read_while_a_clear_finishes_never_gets_the_picture_of_before() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let dir = temp_dir("clear-finish-read-race");
    let d = DiskCache::new(&dir, 1 << 30);
    let key = hash_bytes(b"one picture");
    let got = AtomicUsize::new(0);
    for _ in 0..1000 {
        assert!(d.put(key, &gradient(16, 16, 1)));
        assert!(d.begin_clear());
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let _stop = OnDrop(|| stop.store(true, Ordering::Release));
            let reader = s.spawn(|| {
                while !stop.load(Ordering::Acquire) {
                    if d.get(key).is_some() || d.dims(key).is_some() {
                        got.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
            d.finish_clear(&|| false, &|_, _| {}).unwrap();
            stop.store(true, Ordering::Release);
            reader.join().unwrap();
        });
        assert!(!d.clearing());
    }
    assert_eq!(got.load(Ordering::Relaxed), 0, "a cleared picture was read back");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (review of #4919): a clear makes its mark as a new file, so a file linked under the mark's name (a hard
/// link to something outside the cache) is left as it was, not emptied.
#[test]
fn a_clear_never_writes_through_a_link_under_its_marks_name() {
    let dir = temp_dir("clear-mark-hard-link");
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.put(hash_bytes(b"one picture"), &gradient(16, 16, 1)));
    let outside = temp_dir("clear-mark-hard-link-outside").join("somebodys.txt");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, b"not the cache's").unwrap();
    std::fs::hard_link(&outside, dir.join(".lightcraft-clearing")).unwrap();
    assert!(d.begin_clear());
    assert_eq!(std::fs::read(&outside).unwrap(), b"not the cache's", "the linked file was written through");
    assert!(d.clearing());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(outside.parent().unwrap());
}

/// Issue #4689 (review of #4919): a clear begun while the deleting of the one before has looked at that clear's mark
/// and is about to remove it keeps its own mark: the deleting removes only its own, so the new clear is still in force
/// for the next open of the folder.
#[test]
fn a_clear_begun_as_the_one_before_removes_its_mark_keeps_its_own() {
    let dir = temp_dir("clear-mark-handover");
    let d = Arc::new(DiskCache::new(&dir, 1 << 30));
    assert!(d.put(hash_bytes(b"one picture"), &gradient(16, 16, 1)));
    assert!(d.begin_clear());
    let second: Arc<std::sync::Mutex<Option<std::thread::JoinHandle<bool>>>> = Arc::default();
    let (d2, s2) = (d.clone(), second.clone());
    *d.hook.lock().unwrap() = Some((
        "mark looked at",
        Box::new(move |_: &DiskCache| {
            // (the second clear, from another thread, given time to put its mark there if it can)
            let h = std::thread::spawn(move || d2.begin_clear());
            std::thread::sleep(std::time::Duration::from_millis(300));
            *s2.lock().unwrap() = Some(h);
        }),
    ));
    let swept = d.finish_clear(&|| false, &|_, _| {}).unwrap();
    assert!(d.hook.lock().unwrap().is_none(), "the second clear came as the mark was looked at");
    assert_eq!((swept.unread, swept.failed), (0, 0), "{swept:?}");
    let h = second.lock().unwrap().take().unwrap();
    assert!(h.join().unwrap(), "the second clear began");
    assert!(d.clearing(), "the second clear is in force");
    assert!(dir.join(".lightcraft-clearing").is_file(), "the second clear's mark was removed");
    assert!(DiskCache::new(&dir, 1 << 30).clearing(), "the second clear is in force for the next open");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (review of #4919): a clear (from the interface thread) does not wait for the folder scans a disk
/// write may need: counting the cache's size at the first write, pruning it when a write takes it over its budget.
/// Both for a write made at once and one left to the writer thread. Nor for the count the low-disk alert makes
/// ([`DiskCache::size`]), which then gives the cleared cache's size.
#[test]
fn a_clear_does_not_wait_for_a_writes_scan_of_the_cache() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    for (n, (why, deferred)) in [("count", false), ("count", true), ("prune", false), ("prune", true), ("size", false)].into_iter().enumerate() {
        let dir = temp_dir(&format!("clear-during-scan-{n}"));
        // (a file there already, of a size the cache doesn't know yet; a budget a second write is over, for the prune)
        std::fs::create_dir_all(&dir).unwrap();
        let before = DiskCache::new(&dir, 1 << 30);
        assert!(before.put(hash_bytes(b"of before"), &gradient(64, 64, 1)));
        let budget = if why == "prune" { before.size() + 1 } else { 1 << 30 };
        let cache = Arc::new(PreviewCache::with_disk(1 << 20, &dir, budget));
        let d = cache.disk().unwrap();
        if why == "prune" {
            d.size();
            assert!(d.known_size().is_some_and(|s| s < budget));
        } else {
            assert!(d.known_size().is_none());
        }
        let (result, cleared) = channel();
        let c2 = cache.clone();
        *d.hook.lock().unwrap() = Some((
            "scan",
            Box::new(move |_: &DiskCache| {
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    c2.begin_clear();
                    let _ = tx.send(());
                });
                let _ = result.send(rx.recv_timeout(Duration::from_secs(2)).is_ok());
            }),
        ));
        let (key, img) = (hash_bytes(b"made now"), Arc::new(gradient(64, 64, 2)));
        if why == "size" {
            assert_eq!(d.size(), 0, "the clear came while it counted");
        } else if deferred {
            cache.put_deferred(key, img);
            assert!(cache.flush(Duration::from_secs(10)));
        } else {
            cache.put(key, img);
        }
        let label = format!("{why}, {}", if deferred { "deferred" } else { "at once" });
        assert!(
            cleared.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| panic!("{label}: the write scanned")),
            "{label}: the clear waited for the scan"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Issue #4689 (review of #4919): a removal of unused pictures takes what it removed off the size it was counted in:
/// when a clear and a write come before the pass ends, the size of the files written since stays.
#[test]
fn a_sweep_that_ends_after_a_clear_and_a_write_keeps_their_size() {
    let dir = temp_dir("sweep-then-clear");
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.put(hash_bytes(b"of before"), &gradient(64, 64, 1)));
    assert!(d.known_size().is_some_and(|s| s > 0));
    let after = std::cell::Cell::new(None);
    let progress = |done: usize, of: usize| {
        if done == of && after.get().is_none() {
            assert!(d.begin_clear());
            assert!(d.put(hash_bytes(b"made since"), &gradient(64, 64, 2)));
            after.set(d.known_size());
        }
    };
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    let swept = d.sweep(&|_| false, later, &|| false, &progress).unwrap();
    assert_eq!(swept.files, 1, "the picture of before was removed");
    let after = after.get().expect("the clear and the write came at the end of the pass");
    assert!(after > 0);
    assert_eq!(d.known_size(), Some(after), "the size of what was written since stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (review of #4919): a count that ends after a clear (or a write) doesn't put back the size it listed
/// before: the clear's size of 0 stands.
#[test]
fn a_count_that_ends_after_a_clear_keeps_the_clears_size() {
    let dir = temp_dir("count-then-clear");
    let d = DiskCache::new(&dir, 1 << 30);
    assert!(d.put(hash_bytes(b"one picture"), &gradient(64, 64, 1)));
    assert!(d.known_size().is_some_and(|s| s > 0));
    *d.hook.lock().unwrap() = Some((
        "counted",
        Box::new(|d: &DiskCache| {
            assert!(d.begin_clear());
        }),
    ));
    let counted = d.count(&|| false).unwrap();
    assert!(d.hook.lock().unwrap().is_none(), "the clear ran during the count");
    assert!(counted.bytes > 0, "the count listed the file of before");
    assert_eq!(d.known_size(), Some(0), "the clear's size stands");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (review of #4919): removing the pictures of photos that left while a clear's files are being deleted
/// takes off the size only what is still counted in it: a file the clear left is out of it already.
#[test]
fn a_removal_while_a_clear_deletes_keeps_the_size_right() {
    let dir = temp_dir("remove-during-clear");
    let d = DiskCache::new(&dir, 1 << 30);
    let (old, new) = (hash_bytes(b"of before"), hash_bytes(b"made since"));
    assert!(d.put(old, &gradient(64, 64, 1)));
    let p = dir.join(files_under(&dir).into_iter().find(|f| f.ends_with(&format!(".{}", disk::EXT))).unwrap());
    std::fs::File::options().write(true).open(&p).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
    assert!(d.begin_clear());
    assert!(d.put(new, &gradient(16, 16, 2)));
    let size = d.known_size().expect("counted");
    assert!(size > 0);
    assert_eq!(d.remove(&[old], std::time::SystemTime::now()), 1, "the file of before is removed");
    assert_eq!(d.known_size(), Some(size), "nothing taken off for a file the clear left");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (CodeRabbit on #4919): a read that opened a file before a clear began never gets the picture of
/// before, though that clear began, deleted every file and ended before the read looked at what it opened, or
/// between its look at the clear's line and its look at the count of clears: no line was there before it opened the
/// file, and none is there after.
#[test]
fn a_read_across_a_whole_clear_never_gets_the_picture_of_before() {
    let dir = temp_dir("read-across-clear");
    let d = DiskCache::new(&dir, 1 << 30);
    let key = hash_bytes(b"one picture");
    for (read, point) in [("get", "open"), ("dims", "open"), ("get", "count"), ("dims", "count")] {
        assert!(d.put(key, &gradient(16, 16, 1)));
        let name = files_under(&dir).into_iter().find(|f| f.ends_with(&format!(".{}", disk::EXT))).unwrap();
        let p = dir.join(name);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
            .unwrap();
        assert!(!d.clearing());
        *d.hook.lock().unwrap() = Some((
            point,
            Box::new(|d: &DiskCache| {
                assert!(d.begin_clear());
                let swept = d.finish_clear(&|| false, &|_, _| {}).unwrap();
                // (the whole clear, the file opened by the read deleted with it)
                assert_eq!((swept.files, swept.unread, swept.failed), (1, 0, 0), "{swept:?}");
                assert!(!d.clearing(), "the clear's deleting is over");
            }),
        ));
        let got = if read == "get" { d.get(key).is_some() } else { d.dims(key).is_some() };
        assert!(d.hook.lock().unwrap().is_none(), "{read} ({point}): the clear ran during the read");
        assert!(!got, "{read} ({point}): a cleared picture was read back");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A picture written again after the sweep listed its shard is a new file, which stays: the sweep looks at each file
/// again just before it removes it, and the cache's size goes on counting what is there.
#[test]
fn a_sweep_keeps_a_picture_written_again_after_it_was_listed() {
    use std::time::{Duration, SystemTime};
    let dir = temp_dir("sweep-rewritten");
    let d = DiskCache::new(&dir, 10 << 20);
    let key = hash_bytes(b"rewritten");
    assert!(d.put(key, &gradient(160, 100, 1)));
    let hex = key.to_string();
    let path = dir.join(&hex[..2]).join(format!("{hex}.{}", disk::EXT));
    let long_ago = SystemTime::now() - Duration::from_secs(60 * 24 * 3600);
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(long_ago).unwrap();
    // nobody wants it; while its shard is listed, a render writes it again
    let rewritten = std::cell::Cell::new(false);
    let keep = |k: u128| {
        if k == key.0 && !rewritten.replace(true) {
            assert!(d.put(key, &gradient(160, 100, 2)));
        }
        false
    };
    let swept = d.sweep(&keep, SystemTime::now() - Duration::from_secs(3600), &|| false, &|_, _| {}).unwrap();
    assert!(rewritten.get(), "the picture was listed");
    assert_eq!(swept.files, 0, "{swept:?}");
    assert!(d.get(key).is_some(), "the new picture stays");
    assert_eq!(d.known_size(), Some(std::fs::metadata(&path).unwrap().len()), "and the size counts it");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A picture read after the sweep listed its shard stays: the sweep asks the reads of this session again just before
/// it removes a file, not a copy taken as it began.
#[test]
fn a_sweep_keeps_a_picture_read_after_it_was_listed() {
    use std::time::{Duration, SystemTime};
    let dir = temp_dir("sweep-read");
    let d = DiskCache::new(&dir, 10 << 20);
    let key = hash_bytes(b"read meanwhile");
    assert!(d.put(key, &gradient(160, 100, 1)));
    let hex = key.to_string();
    let path = dir.join(&hex[..2]).join(format!("{hex}.{}", disk::EXT));
    // nobody wants it and it counts as unused; while its shard is listed, it is shown (a read that leaves its date
    // alone: it was not unused for long)
    let read = std::cell::Cell::new(false);
    let keep = |k: u128| {
        if k == key.0 && !read.replace(true) {
            assert!(d.get(key).is_some());
        }
        false
    };
    let swept = d.sweep(&keep, SystemTime::now() + Duration::from_secs(3600), &|| false, &|_, _| {}).unwrap();
    assert!(read.get(), "the picture was listed");
    assert_eq!(swept.files, 0, "{swept:?}");
    assert!(path.is_file(), "the picture read stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file the sweep could not remove is counted: the sweep did not do all of the cache, and the engine sweeps again
/// at the next open instead of a week later.
#[test]
fn a_file_the_sweep_could_not_remove_is_counted() {
    use std::time::{Duration, SystemTime};
    let dir = temp_dir("sweep-failed");
    let d = DiskCache::new(&dir, 10 << 20);
    let key = hash_bytes(b"cannot go");
    assert!(d.put(key, &gradient(160, 100, 1)));
    let hex = key.to_string();
    let path = dir.join(&hex[..2]).join(format!("{hex}.{}", disk::EXT));
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(60 * 24 * 3600)).unwrap();
    // asked once at the listing and once just before the removal: then the name is made something a file removal
    // fails on (a folder), as a file held open elsewhere or a drive that dropped out would
    let asked = std::cell::Cell::new(0);
    let keep = |k: u128| {
        if k == key.0 && asked.replace(asked.get() + 1) == 1 {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        false
    };
    let swept = d.sweep(&keep, SystemTime::now() - Duration::from_secs(3600), &|| false, &|_, _| {}).unwrap();
    assert_eq!(asked.get(), 2, "looked at again before the removal");
    assert_eq!((swept.files, swept.failed), (0, 1), "{swept:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A photo's removal leaves the files written after it was decided: they are somebody's again (a photo brought back
/// by an undo, or another that shows the same).
#[test]
fn a_removal_leaves_a_picture_written_after_it_was_decided() {
    use std::time::{Duration, SystemTime};
    let dir = temp_dir("remove-before");
    let d = DiskCache::new(&dir, 10 << 20);
    let decided = SystemTime::now();
    let (old, new) = (hash_bytes(b"from before"), hash_bytes(b"written since"));
    for (key, at) in [(old, decided - Duration::from_secs(60)), (new, decided + Duration::from_secs(60))] {
        assert!(d.put(key, &gradient(160, 100, 1)));
        let hex = key.to_string();
        let path = dir.join(&hex[..2]).join(format!("{hex}.{}", disk::EXT));
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
    }
    assert_eq!(d.remove(&[old, new], decided), 1);
    assert!(d.get(old).is_none(), "the file from before goes");
    assert!(d.get(new).is_some(), "the one written since stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write let through just before its photo left, and made only after the photo's removal was decided, leaves no
/// file behind: dated after the decision, it would look like somebody's again.
#[test]
fn a_write_under_way_as_its_photo_leaves_leaves_no_file() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::time::{Duration, SystemTime};
    let dir = temp_dir("write-during-leave");
    let cache = Arc::new(PreviewCache::with_disk(1 << 20, &dir, 1 << 20));
    let (photo, key) = (7, hash_bytes(b"its picture"));
    let (admitted, was_admitted) = channel();
    let (go, may_go) = channel::<()>();
    let writer = cache.clone();
    let write = std::thread::spawn(move || {
        // (stops between being let through and writing, holding the lock a write holds)
        let stopped = AtomicBool::new(false);
        writer.disk().unwrap().put_unless(key, &gradient(160, 100, 1), &|| {
            let left = writer.photo_left(photo);
            if !stopped.swap(true, Ordering::SeqCst) {
                admitted.send(left).unwrap();
                let _ = may_go.recv_timeout(Duration::from_secs(30));
            }
            left
        })
    });
    assert!(!was_admitted.recv_timeout(Duration::from_secs(30)).unwrap(), "let through: the photo is there");
    // (as the engine does when a photo leaves)
    cache.leave([photo]);
    let before = SystemTime::now();
    cache.after_writes(Box::new(move |d| {
        d.remove(&[key], before);
    }));
    // (a file system's clock may be some milliseconds behind: the write is dated after `before` for sure)
    std::thread::sleep(Duration::from_millis(100));
    go.send(()).unwrap();
    let kept = write.join().unwrap();
    assert!(cache.flush(Duration::from_secs(30)), "the removal has run");
    assert!(cache.disk().unwrap().dims(key).is_none(), "no file of the photo that left");
    assert!(!kept, "and the write says so");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clear (or a retire, as another library opens) does not wait for work on the writer thread to finish: removing a
/// folder's pictures on a network drive takes a while, and the clear comes from the interface thread.
#[test]
fn a_clear_does_not_wait_for_writer_work() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    let dir = temp_dir("clear-during-work");
    let cache = Arc::new(PreviewCache::with_disk(1 << 20, &dir, 1 << 20));
    let (started, has_started) = channel();
    let (go, may_go) = channel::<()>();
    cache.after_writes(Box::new(move |_| {
        let _ = started.send(());
        let _ = may_go.recv_timeout(Duration::from_secs(30));
    }));
    has_started.recv_timeout(Duration::from_secs(10)).unwrap();
    let (cleared, is_cleared) = channel();
    let c = cache.clone();
    std::thread::spawn(move || {
        c.clear();
        let _ = cleared.send(());
    });
    let done = is_cleared.recv_timeout(Duration::from_secs(10));
    go.send(()).unwrap();
    assert!(done.is_ok(), "the clear was done while the work went on");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hold the file at `p` so that it can't be deleted until what this returns is dropped.
#[cfg(windows)]
fn hold_open(p: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    // (shared for reading only)
    std::fs::OpenOptions::new().read(true).share_mode(1).open(p).unwrap()
}

/// Issue #4689 (review of #4919): a clear that deletes the files itself says when it could not: `None` with the gate
/// closed, the count of the files left otherwise, whose size is then counted again rather than taken for 0.
#[test]
fn a_clear_that_leaves_files_says_so_and_counts_them_again() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = temp_dir("clear-says");
    let cache = PreviewCache::with_disk(1 << 20, &dir, 1 << 30);
    let d = cache.disk().unwrap();
    let open = Arc::new(AtomicBool::new(true));
    let flag = open.clone();
    d.set_gate(Arc::new(move || flag.load(Ordering::SeqCst)));
    let (a, b) = (hash_bytes(b"a"), hash_bytes(b"b"));
    assert!(d.put(a, &gradient(16, 16, 1)) && d.put(b, &gradient(16, 16, 2)));
    let size = d.size();

    open.store(false, Ordering::SeqCst);
    assert_eq!(cache.clear(), None, "the gate is closed");
    assert!(d.get(a).is_some() && d.size() == size, "nothing went");
    open.store(true, Ordering::SeqCst);

    #[cfg(windows)]
    {
        let held = hold_open(&cache_file(&dir, a));
        let s = cache.clear().unwrap();
        assert_eq!((s.files, s.unread, s.failed), (1, 0, 1), "{s:?}");
        assert_eq!(d.known_size(), None, "not taken for empty");
        assert!(d.get(a).is_some() && d.size() > 0, "the file left is counted, and still there");
        drop(held);
    }
    assert!(cache.clear().unwrap().complete());
    assert!(d.get(a).is_none() && d.get(b).is_none() && d.known_size() == Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (review of #4919): a clear that can't delete everything while an earlier one is still being deleted
/// leaves that one in force: the pictures it took don't come back, here or at the next open.
#[cfg(windows)]
#[test]
fn a_clear_that_leaves_files_keeps_the_one_before_in_force() {
    let dir = temp_dir("clear-keeps-mark");
    let d = DiskCache::new(&dir, 1 << 30);
    let key = hash_bytes(b"a picture");
    assert!(d.put(key, &gradient(16, 16, 1)));
    assert!(d.begin_clear() && d.get(key).is_none());
    let held = hold_open(&cache_file(&dir, key));
    assert_eq!(d.clear().unwrap().failed, 1);
    assert!(d.clearing() && d.get(key).is_none(), "the picture of before the clear came back");
    assert!(DiskCache::new(&dir, 1 << 30).get(key).is_none(), "nor at the next open");
    drop(held);
    assert!(d.clear().unwrap().complete());
    assert!(!d.clearing() && !dir.join(".lightcraft-clearing").exists(), "over once every file is gone");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4689 (review of #4919): a scan that could not read part of the cache (here a shard folder) gives it no
/// smaller size: a count says so and leaves the size as it was, a prune keeps the room the rest takes, and a first
/// look keeps nothing. A cache that isn't there is empty, not unread.
#[test]
fn a_scan_that_misses_part_of_the_cache_leaves_its_size() {
    let dir = temp_dir("count-unread");
    let d = DiskCache::new(&dir, 1 << 30);
    let none = d.count(&|| false).unwrap();
    assert_eq!((none, d.known_size()), (Counted::default(), Some(0)), "no folder: empty");

    let (a, b) = (hash_bytes(b"a"), hash_bytes(b"b"));
    assert!(d.put(a, &gradient(64, 64, 1)) && d.put(b, &gradient(64, 64, 2)));
    let size = d.known_size().unwrap();
    let whole = d.count(&|| false).unwrap();
    assert_eq!((whole.files, whole.bytes, whole.unread), (2, size, 0));
    let shard = cache_file(&dir, a).parent().unwrap().to_path_buf();
    assert_ne!(Some(shard.as_path()), cache_file(&dir, b).parent(), "the two are in different folders");

    for unlistable in [&shard, &dir] {
        *d.unlistable.lock().unwrap() = Some(unlistable.clone());
        let part = d.count(&|| false).unwrap();
        assert!(part.unread == 1 && part.files < 2, "{part:?}");
        assert_eq!(d.known_size(), Some(size), "after a count");
        d.prune();
        assert_eq!(d.known_size(), Some(size), "after a prune");
        let fresh = DiskCache::new(&dir, 1 << 30);
        *fresh.unlistable.lock().unwrap() = Some(unlistable.clone());
        assert!(fresh.size() < size && fresh.known_size().is_none(), "a first look");
        *fresh.unlistable.lock().unwrap() = None;
        assert_eq!(fresh.size(), size, "counted whole at the next");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
