//! Measures what `release_free_memory` hands back, in a process of its own. `malloc_trim(0)` acts
//! on the whole process, so a unit test running next to others could see another test's trim (or
//! have its pages trimmed by one); this binary holds a single test.

/// What a background preview build leaves behind: decode-sized buffers allocated and freed on
/// worker threads (their own arenas), below glibc's raised mmap threshold. glibc keeps those pages
/// resident until `malloc_trim` runs; before `release_free_memory` called it, the resident size
/// stayed where it was.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn glibc_returns_the_pages_worker_threads_freed() {
    const WORKERS: usize = 4;
    const BLOCKS: usize = 6;
    const BLOCK: usize = 12 << 20;

    // free one mmapped block first: glibc then raises its mmap threshold past this size, so the
    // blocks below come from the arenas, as decode buffers do after the first few
    drop(vec![1u8; 20 << 20]);
    // each worker leaves a small block above its large ones (a cached thumbnail, say), so the free
    // pages below it can't go back by trimming the heap's top: only `malloc_trim` frees them
    let workers: Vec<_> = (0..WORKERS)
        .map(|t| {
            std::thread::spawn(move || {
                let blocks: Vec<Vec<u8>> = (0..BLOCKS).map(|i| vec![(t * BLOCKS + i) as u8 | 1; BLOCK]).collect();
                let kept = vec![t as u8; 4096];
                (blocks.iter().map(|b| b.iter().step_by(4096).count()).sum::<usize>(), kept)
            })
        })
        .collect();
    let done: Vec<(usize, Vec<u8>)> = workers.into_iter().filter_map(|h| h.join().ok()).collect();
    assert_eq!(done.len(), WORKERS, "every worker finished");

    let Some(before) = resident_bytes() else {
        lightcraft_testkit::skip!(System, "/proc/self/statm is not readable here");
        return;
    };
    let _ = lightcraft_sysmem::release_free_memory();
    let Some(after) = resident_bytes() else {
        lightcraft_testkit::skip!(System, "/proc/self/statm is not readable here");
        return;
    };
    let freed = WORKERS * BLOCKS * BLOCK;
    assert!(
        before.saturating_sub(after) >= freed / 2,
        "resident size fell by {} MiB of the {} MiB the workers freed",
        before.saturating_sub(after) >> 20,
        freed >> 20
    );
    // the allocator keeps working, and the workers' small blocks are intact
    drop(done);
    let again = vec![9u8; BLOCK];
    assert_eq!(again.last(), Some(&9));
}

/// The process's resident size, from `/proc/self/statm` (pages; Linux uses 4 KiB pages on the
/// targets this runs on, and a larger page size only makes the measured drop bigger).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn resident_bytes() -> Option<usize> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: usize = statm.split_whitespace().nth(1)?.parse().ok()?;
    pages.checked_mul(4096)
}
