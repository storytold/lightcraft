//! Heap blocks a copy of the catalog allocates, and the first edit made while the copy is held, measured with
//! dhat's testing mode. A count on a worker thread takes a copy on the UI thread; it used to copy the map of photos
//! entry by entry (about a tenth of a second per million photos), so copies share the photos' storage, and an edit
//! after a copy copies only a small part of it. One test per binary (dhat's profiler is global).

use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[test]
fn a_copy_of_the_catalog_and_the_edit_after_it_cost_no_pass_over_the_photos() {
    let n = 20_000u64;
    let mut cat = Catalog::new();
    let ops = (1..=n)
        .map(|i| Op::AddPhoto {
            photo: Box::new(Photo::new(PhotoId(i), Source::Demo { scene: 0 }, "IMG_0001.JPG", "JPEG", 6000, 4000, "2026-09-20T10:00:00")),
        })
        .collect();
    cat.apply(Op::Batch { ops }).unwrap();
    // warm what an edit builds lazily, so that the count is of the copy and what it shares
    cat.apply(Op::SetRating { id: PhotoId(n / 3), rating: 1 }).unwrap();
    let _profiler = dhat::Profiler::builder().testing().build();
    let blocks = || dhat::HeapStats::get().total_blocks;
    let before = blocks();
    let copy = cat.clone();
    let copied = blocks() - before;
    let before = blocks();
    cat.apply(Op::SetRating { id: PhotoId(n / 2), rating: 5 }).unwrap();
    let edited = blocks() - before;
    assert!(copy.photo(PhotoId(n / 2)).is_some_and(|p| p.rating != 5), "the copy keeps the photo as it was");
    assert!(cat.photo(PhotoId(n / 2)).is_some_and(|p| p.rating == 5));
    assert_eq!(copy.len(), cat.len());
    // Copying the map entry by entry allocates a block per handful of photos (thousands here); the harness's own
    // thread can allocate a few blocks meanwhile.
    assert!(copied * 100 < n, "{copied} heap blocks to copy a catalog of {n} photos");
    assert!(edited * 20 < n, "{edited} heap blocks for the first edit after a copy of {n} photos");
}
