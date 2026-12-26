//! Heap blocks a copy of the catalog allocates, and the first edit made while the copy is held, measured with
//! dhat's testing mode. A count on a worker thread takes a copy on the UI thread; it used to copy the map of photos
//! entry by entry (about a tenth of a second per million photos), so copies share the photos' storage, and an edit
//! after a copy copies only a small part of it. A library that deletions left with about one photo per shard of 1024
//! ids gains nothing on the copy (it costs what the flat map's did), only on the edit. One test per binary (dhat's
//! profiler is global).

use std::collections::BTreeMap;
use std::sync::Arc;

use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

fn photo(id: u64) -> Photo {
    Photo::new(PhotoId(id), Source::Demo { scene: 0 }, "IMG_0001.JPG", "JPEG", 6000, 4000, "2026-09-20T10:00:00")
}

/// A catalog of `n` photos whose ids are `step` apart (1 for photos added in a run; more where deletions left gaps).
fn catalog(n: u64, step: u64) -> Catalog {
    let mut cat = Catalog::new();
    let ops = (1..=n).map(|i| Op::AddPhoto { photo: Box::new(photo(i * step)) }).collect();
    cat.apply(Op::Batch { ops }).unwrap();
    // warm what an edit builds lazily, so that the count is of the copy and what it shares
    cat.apply(Op::SetRating { id: PhotoId(n / 3 * step), rating: 1 }).unwrap();
    cat
}

fn blocks() -> u64 {
    dhat::HeapStats::get().total_blocks
}

/// The heap blocks of a copy of `cat`, and of the first edit (of photo `id`) while that copy is held.
fn copy_then_edit(cat: &mut Catalog, id: PhotoId) -> (u64, u64) {
    let before = blocks();
    let copy = cat.clone();
    let copied = blocks() - before;
    let before = blocks();
    cat.apply(Op::SetRating { id, rating: 5 }).unwrap();
    let edited = blocks() - before;
    assert!(copy.photo(id).is_some_and(|p| p.rating != 5), "the copy keeps the photo as it was");
    assert!(cat.photo(id).is_some_and(|p| p.rating == 5));
    assert_eq!(copy.len(), cat.len());
    (copied, edited)
}

#[test]
fn a_copy_of_the_catalog_and_the_edit_after_it_cost_no_pass_over_the_photos() {
    let n = 20_000u64;
    // ids in a run; nine photos in ten deleted; and the worst case, one photo left per 1024 ids (a shard each)
    let (mut dense, mut thinned, mut sparse) = (catalog(n, 1), catalog(n, 10), catalog(n, 1024));
    // what a copy cost before shards: the map of photos copied entry by entry (filled one photo at a time, as the
    // catalog fills it: a map collected at once packs its nodes fuller)
    let mut flat = BTreeMap::new();
    for i in 1..=n {
        flat.insert(PhotoId(i * 1024), Arc::new(photo(i * 1024)));
    }
    let _profiler = dhat::Profiler::builder().testing().build();
    let before = blocks();
    let flat_copy = flat.clone();
    let flat_copied = blocks() - before;
    drop(flat_copy);
    // what copying one shard costs: the 1024 photos of ids 1024..2048, filled one at a time as the catalog fills them
    let mut shard = BTreeMap::new();
    for i in 1024..2048 {
        shard.insert(PhotoId(i), Arc::new(photo(i)));
    }
    let before = blocks();
    let shard_copy = shard.clone();
    let shard_copied = blocks() - before;
    drop(shard_copy);
    let (copied, edited) = copy_then_edit(&mut dense, PhotoId(n / 2));
    let (thinned_copied, thinned_edited) = copy_then_edit(&mut thinned, PhotoId(n / 2 * 10));
    let (sparse_copied, sparse_edited) = copy_then_edit(&mut sparse, PhotoId(n / 2 * 1024));
    let all = format!(
        "{n} photos, heap blocks of a copy / the edit after it: ids in a run {copied} / {edited}, one in ten left \
         {thinned_copied} / {thinned_edited}, one per 1024 ids {sparse_copied} / {sparse_edited}; the flat map's copy {flat_copied}, \
         one full shard's {shard_copied}"
    );
    eprintln!("{all}");
    // Copying the map entry by entry allocates a block per handful of photos (thousands here); the harness's own
    // thread can allocate a few blocks meanwhile.
    assert!(copied * 100 < n && thinned_copied * 100 < n, "{all}");
    assert!(edited * 20 < n && thinned_edited * 20 < n && sparse_edited * 20 < n, "{all}");
    // ... and copies the one shard it touches: less than two full shards' worth with ids in a run, less than one
    // where the shards are thinner (the unit test `a_change_after_a_copy_copies_one_shard` counts the shards)
    assert!(edited < 2 * shard_copied && thinned_edited < shard_copied && sparse_edited < shard_copied, "{all}");
    // With a photo per shard the copy steps through every photo, as the flat map did, and costs no more than that.
    assert!(copied * 100 < flat_copied && sparse_copied <= flat_copied + 16, "{all}");
}
