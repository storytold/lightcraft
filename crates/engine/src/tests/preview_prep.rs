//! Previews are made once and used (notes 47–49): the loupe shows a built or prepared preview
//! instead of rendering the photo again, a build skips photos whose previews are there, built
//! previews are on disk when the build says it is done, the import's queue shows one row, and the
//! background preparation follows the user and gives way to a build that was asked for.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::media::QuickSource;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-preview-prep-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(p: &Path, seed: u8) {
    let img = lightcraft_raster::Rgba8::from_fn(600, 400, |x, y| [(x % 251) as u8, (y % 241) as u8, seed, 255]);
    let b =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() }).unwrap();
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b).unwrap();
}

/// A library on disk with `n` photos (600 × 400 PNGs) imported, in name order.
fn library(tag: &str, n: usize) -> (Session, PathBuf, Vec<PhotoId>) {
    let root = temp_dir(tag);
    let paths: Vec<String> = (0..n)
        .map(|i| {
            let p = root.join("shoot").join(format!("p{i:02}.png"));
            png(&p, (i * 20) as u8);
            p.to_string_lossy().to_string()
        })
        .collect();
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    // (as the app's first frames do: the library's denoised pictures indexed)
    s.denoise_pump(crate::denoise::Pace::Pause);
    let mut ids: Vec<(String, PhotoId)> = s.catalog.photos().map(|p| (p.file_name.clone(), p.id)).collect();
    ids.sort();
    (s, root, ids.into_iter().map(|(_, id)| id).collect())
}

/// The library of [`library`] opened again in a new session, as the app opens it: its denoised
/// pictures indexed by the first frames' pump.
fn reopen(root: &Path) -> Session {
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    s.denoise_pump(crate::denoise::Pace::Pause);
    s
}

fn saved_unfinished(root: &Path) -> bool {
    let prefs = std::fs::read(root.join("lib/prefs.json")).unwrap();
    serde_json::from_slice::<serde_json::Value>(&prefs).unwrap()["prepUnfinished"].as_bool().unwrap_or(false)
}

fn ids_json(ids: &[PhotoId]) -> Vec<u64> {
    ids.iter().map(|i| i.0).collect()
}

/// #5904: even the parallel work *inside* a decode must leave the interactive pool free.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn background_preview_decodes_leave_the_interactive_pool_free() {
    let (mut s, root, ids) = library("prep-pool", 3);
    let interactive = rayon::broadcast(|_| std::thread::current().id());
    let (tx, rx) = std::sync::mpsc::channel();
    s.prep.set_light(true);
    let light = s.prep.light.clone();
    let load = s.media.file_loader.take().unwrap();
    s.media.reduced_loader = None;
    s.media.file_loader = Some(std::sync::Arc::new(move |path, edge, with| {
        let worker = || std::thread::current().id();
        tx.send((rayon::join(worker, worker), crate::memory::is_background(), rayon::current_num_threads())).unwrap();
        // The user goes idle during the first decode. At least one photo is still in the queue.
        light.store(false, Ordering::Relaxed);
        load(path, edge, with)
    }));
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "background": true, "wait": true})).unwrap();
    assert_eq!(r["failed"], 0, "{r}");
    let decodes: Vec<_> = rx.try_iter().collect();
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(decodes.len(), ids.len());
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    if cores >= 4 {
        assert!(decodes.iter().any(|d| d.2 > decodes[0].2), "the same build should speed up at idle");
    } else {
        lightcraft_testkit::skip!(System, "the idle speed-up needs 4 or more cores, this machine has {cores}");
    }
    for ((a, b), waits, _) in decodes {
        assert!(!interactive.contains(&a) && !interactive.contains(&b), "a preview occupied the interactive pool");
        assert!(!waits, "a nested decode on a pool worker must never wait for memory");
    }
}

/// FredApps on #3077: building previews (asked for, and the background preparation while culling)
/// writes only into the library's own cache, never next to the photos: the shoot folder holds the
/// same files afterwards, byte for byte.
#[test]
fn building_previews_writes_nothing_next_to_the_photos() {
    let (mut s, root, ids) = library("prep-beside", 4);
    let shoot = root.join("shoot");
    let listing = |dir: &std::path::Path| {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .map(|p| (p.file_name().unwrap().to_string_lossy().to_string(), std::fs::read(&p).unwrap()))
            .collect();
        v.sort();
        v
    };
    let before = listing(&shoot);
    assert_eq!(before.len(), 4);
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    assert_eq!(r["done"], 4, "{r}");
    for id in &ids {
        s.prep_tick(crate::prep::Mode::Library, Some(*id), false);
    }
    if let Some(b) = s.preview_build.clone() {
        assert!(wait_finished(&b), "the background build stops (a late write would slip past the check)");
    }
    assert_eq!(listing(&shoot), before, "nothing was written next to the photos");
    let _ = std::fs::remove_dir_all(&root);
}

/// Note 47: a built preview at least as big as the loupe's size is what the loupe shows (fitted
/// down, no render); a smaller one is not (the photo renders).
#[test]
fn the_loupe_uses_a_built_preview_that_is_big_enough() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("library.buildPreviews", &json!({"ids": [id.0], "edge": 512, "wait": true})).unwrap();
    let r = s.loupe_job(id, 300, 300, true).unwrap().run();
    assert_eq!(r.quick, Some(QuickSource::Cached), "taken from the built preview");
    let img = r.rendered.unwrap().image;
    assert_eq!(img.width.max(img.height), 300, "fitted to the loupe's size");
    // bigger than what was built: rendered
    let r = s.loupe_job(id, 900, 900, true).unwrap().run();
    assert_eq!(r.quick, None, "a preview too small for the loupe is not used");
    assert!(r.rendered.is_ok());
    // a draft (a slider held) never comes from the cache
    let r = s.loupe_job(id, 300, 300, true).unwrap().draft().run();
    assert_eq!(r.quick, None);
}

/// Shrinking a cached view keeps its colour (an average of the pixels it covers) and its aspect,
/// and refuses to enlarge.
#[test]
fn a_cached_view_is_fitted_down_never_up() {
    let img = lightcraft_raster::Rgba8::from_fn(400, 200, |x, _| if x % 2 == 0 { [200, 100, 0, 255] } else { [100, 50, 0, 255] });
    let f = crate::media::fit_cached(&img, 100, 100).unwrap();
    assert_eq!((f.width, f.height), (100, 50));
    assert!(f.data.iter().all(|p| p[0] == 150 && p[1] == 75), "averaged");
    assert!(crate::media::fit_cached(&img, 800, 800).is_none(), "never enlarged");
    assert_eq!(crate::media::fit_cached(&img, 401, 999).map(|f| f.width), Some(400), "a pixel short is the same size");
    assert!(crate::media::fit_cached(&img, 0, 10).is_none());
}

/// Note 47: the rendered previews in memory follow the memory budget (they were capped at
/// 128 MB, about 84 loupe renders, whatever the budget).
#[test]
fn the_memory_for_rendered_previews_grows_with_the_budget() {
    let share = crate::memory::cache_share(20 << 30);
    assert!(crate::media::rendered_budget(share) >= 2 << 30, "a 20 GB budget keeps gigabytes of previews");
    assert_eq!(crate::media::rendered_budget(256 << 20), 128 << 20, "a small budget keeps the old floor where it can");
    assert!(crate::media::rendered_budget(64 << 20) <= 32 << 20, "and never more than the share allows");
}

/// Note 47: the disk cache's default room grows with the library, so a wedding's previews are not
/// pruned while they are built (the fixed 2 GB held about 2 000 standard previews).
#[test]
fn the_disk_cache_default_grows_with_the_library() {
    assert_eq!(crate::media::default_disk_cache_bytes(10), crate::media::DISK_CACHE_BYTES);
    assert!(crate::media::default_disk_cache_bytes(4000) >= 4000 * (1 << 20));
    let (mut s, root, ids) = library("diskroom", 2);
    assert_eq!(s.cache_bytes(), crate::media::DISK_CACHE_BYTES);
    s.cache_mb = 700;
    assert_eq!(s.cache_bytes(), 700 << 20, "a size the user chose is kept");
    assert_eq!(ids.len(), 2);
    let _ = std::fs::remove_dir_all(root);
}

/// A source wider than the loupe and its next build step.
fn import_wide(s: &mut Session, root: &Path, seed: u8) -> PhotoId {
    let name = format!("wide-{seed}.png");
    let path = root.join("shoot").join(&name);
    let wide = lightcraft_raster::Rgba8::from_fn(4400, 128, |x, y| [(x % 251) as u8, y as u8, seed, 255]);
    let png = crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() };
    std::fs::write(&path, crate::export::encode_image(&wide, &png).unwrap()).unwrap();
    s.execute("library.import", &json!({"paths": [path]})).unwrap();
    s.catalog.photos().find(|p| p.file_name == name).unwrap().id
}

fn large_library(tag: &str) -> (Session, PathBuf, PhotoId) {
    use lightcraft_catalog::{Op, Photo, Source};
    let (mut s, root, _) = library(tag, 1);
    let wide = import_wide(&mut s, &root, 120);
    for i in 3..=1600 {
        let photo = Photo::new(PhotoId(i), Source::Demo { scene: 0 }, &format!("{i}.jpg"), "JPEG", 6000, 4000, "");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    s.close_library().unwrap();
    drop(s);
    (reopen(&root), root, wide)
}

#[test]
fn an_automatic_build_keeps_an_existing_view_that_already_fits_the_loupe() {
    let (mut s, root, ids) = library("prep-between-steps", 3);
    let id = import_wide(&mut s, &root, 120);
    let build = |s: &mut Session, edge: Option<usize>| {
        let options = json!({"ids": [id.0], "edge": edge, "wait": true});
        s.execute("library.buildPreviews", &options).unwrap()
    };
    assert_eq!(build(&mut s, Some(3008))["failed"], 0);
    s.note_loupe_edge(3000);
    let before = s.media.rendered.disk().unwrap().writes.load(Ordering::Relaxed);
    assert_eq!(build(&mut s, None)["skipped"], 1, "the menu should accept an existing loupe preview");
    assert_eq!(s.media.rendered.disk().unwrap().writes.load(Ordering::Relaxed), before);
    let b = prepare_view(&mut s, &ids);
    assert!(b.skipped.load(Ordering::Relaxed) > 0, "preparation also keeps the existing view");
    assert!(s.prep.prepared[0].edge >= s.loupe_edge);
    drop(s);
    let mut s = reopen(&root);
    s.note_loupe_edge(3060);
    assert!(s.prep.prepared[0].edge < s.loupe_edge, "only the smaller view is ready");
    let b = prepare_view(&mut s, &ids);
    assert_eq!(b.failed.load(Ordering::Relaxed), 0);
    assert!(b.skipped.load(Ordering::Relaxed) < b.total, "the photo now actually needs a larger preview");
    assert_eq!(s.loupe_job(id, s.loupe_edge, s.loupe_edge, true).unwrap().run().quick, Some(QuickSource::Cached));
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unwritable_size_hint_is_kept_until_preferences_can_be_saved() {
    let (mut s, root, id) = large_library("diskroom-prefs");
    let small = s.cache_bytes();
    let prefs = root.join("lib/prefs.json");
    let _ = std::fs::remove_file(&prefs);
    std::fs::create_dir_all(prefs.join("blocked")).unwrap();
    let built = s.execute("library.buildPreviews", &json!({"edge": 3840, "ids": [id.0], "wait": true})).unwrap();
    assert_eq!(built["failed"], 0);
    s.finish_preview_budget();
    assert!(s.cache_bytes() > small, "keep room even though the hint could not be saved");
    assert_eq!(s.unsaved(), None);
    std::fs::remove_dir_all(&prefs).unwrap();
    s.save_prefs().unwrap();
    drop(s);
    let s = reopen(&root);
    assert!(s.cache_bytes() > small, "the next successful save included the size");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn clearing_previews_with_unwritable_preferences_does_not_hold_a_library_open() {
    let (mut s, root, id) = large_library("diskroom-clear");
    let small = s.cache_bytes();
    let built = s.execute("library.buildPreviews", &json!({"edge": 3840, "ids": [id.0], "wait": true})).unwrap();
    assert_eq!(built["failed"], 0);
    s.finish_preview_budget();
    assert!(s.media.rendered.disk().unwrap().size() > 0);
    let prefs = root.join("lib/prefs.json");
    std::fs::remove_file(&prefs).unwrap();
    std::fs::create_dir_all(prefs.join("blocked")).unwrap();
    s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!(s.media.rendered.disk().unwrap().size(), 0);
    assert_eq!(s.cache_bytes(), small);
    assert_eq!(s.unsaved(), None, "the discarded cache is not an unsaved user edit");
    s.open_library(root.join("other"), false).unwrap();
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_partial_build_keeps_room_for_only_the_previews_it_made() {
    let (mut s, root, id) = large_library("diskroom-partial");
    let small = s.cache_bytes();
    let little = s.catalog.photos().find(|p| p.file_name == "p00.png").unwrap().id;
    std::fs::remove_file(root.join("shoot/p00.png")).unwrap();
    let r = s.execute("library.buildPreviews", &json!({"edge": 8192, "ids": [id.0, little.0], "wait": true, "force": true})).unwrap();
    assert_eq!(r["failed"], 1);
    assert_eq!(r["done"], 2);
    drop(s);
    let mut s = reopen(&root);
    let retained = s.cache_bytes();
    assert!(retained > small, "the successful photo still needs room");
    assert!(retained < 2 * small, "one large photo must not multiply the allowance for every photo");
    s.note_loupe_edge(3840);
    let large = s.cache_bytes();
    assert!(large > retained);
    s.note_loupe_edge(1440);
    assert_eq!(s.cache_bytes(), large, "the previews left by browsing still need room");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn separate_builds_make_room_for_both_selections_without_double_counting_rewrites() {
    let (mut s, root, a) = large_library("diskroom-selections");
    let b = import_wide(&mut s, &root, 121);
    let build = |s: &mut Session, id: PhotoId| {
        let r = s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [id.0], "wait": true, "force": true})).unwrap();
        assert_eq!(r["failed"], 0);
        s.cache_bytes()
    };
    let one = build(&mut s, a);
    assert_eq!(build(&mut s, a), one);
    let both = build(&mut s, b);
    assert!(both > one);
    drop(s);
    let mut s = reopen(&root);
    assert_eq!(build(&mut s, a), both);
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_oversized_request_for_a_small_photo_does_not_grow_the_library_budget() {
    let (mut s, root, _) = large_library("diskroom-native");
    let small = s.cache_bytes();
    let id = s.catalog.photos().find(|p| p.file_name == "p00.png").unwrap().id;
    let build = json!({"edge": 8192, "ids": [id.0], "wait": true});
    s.execute("library.buildPreviews", &build).unwrap();
    let r = s.execute("library.buildPreviews", &build).unwrap();
    assert_eq!(r["skipped"], 1);
    assert_eq!(s.cache_bytes(), small, "the original is smaller than the standard preview");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// #5905: the first grid thumbnail written on reopening must not trim a 4K build to the small-screen budget.
#[test]
fn the_automatic_cache_keeps_room_for_prepared_views_before_the_loupe_opens() {
    let (mut s, root, _) = large_library("diskroom-large");
    let small = s.cache_bytes();
    s.note_loupe_edge(3840);
    let large = s.cache_bytes();
    assert!(large > 2 * small, "room for the larger JPEGs as well as thumbnails");
    assert_eq!(s.media.rendered.disk().unwrap().budget(), large, "ordinary browsing without a build");
    s.set_cache_mb(512).unwrap();
    s.note_loupe_edge(0);
    assert_eq!(s.media.rendered.disk().unwrap().budget(), 512 << 20, "a resized loupe respects the manual limit");
    s.set_cache_mb(0).unwrap();
    s.prep.remember(crate::prep::Prepared { view: 1, edge: 3840 });
    assert_eq!(s.cache_bytes(), large, "the saved size protects the previews at startup");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// A menu or CLI build has no background-prepared view, and its status can be replaced at any time.
#[test]
fn an_explicit_build_keeps_its_cache_space_after_a_no_op_and_restart() {
    let (mut s, root, id) = large_library("diskroom-explicit");
    let small = s.cache_bytes();
    let build = json!({"edge": 3840, "ids": [id.0], "wait": true});
    let r = s.execute("library.buildPreviews", &build).unwrap();
    assert_eq!(r["failed"], 0, "{r}");
    let large = s.media.rendered.disk().unwrap().budget();
    assert!(large > small, "an explicit build size before opening the loupe");
    s.execute("library.buildPreviews", &json!({"ids": [], "edge": 8192, "wait": true})).unwrap();
    assert_eq!(s.media.rendered.disk().unwrap().budget(), large, "an empty build should leave the files alone");
    drop(s);
    let mut s = reopen(&root);
    assert_eq!(s.media.rendered.disk().unwrap().budget(), large, "room before the first new thumbnail");
    s.set_cache_mb(512).unwrap();
    assert_eq!(s.cache_bytes(), 512 << 20, "an explicit limit still wins");
    s.set_cache_mb(0).unwrap();
    assert_eq!(s.media.rendered.disk().unwrap().budget(), large);
    s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!(s.media.rendered.disk().unwrap().budget(), small, "the discarded previews no longer need space");
    drop(s);
    let s = reopen(&root);
    assert_eq!(s.media.rendered.disk().unwrap().budget(), small);
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn automatic_space_follows_the_large_views_left_after_pruning() {
    let (mut s, root, a) = large_library("diskroom-pruned");
    let b = import_wide(&mut s, &root, 121);
    let small = s.cache_bytes();
    let build = |s: &mut Session, id: PhotoId| {
        let r = s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [id.0], "wait": true})).unwrap();
        assert_eq!(r["failed"], 0, "{r}");
        s.cache_bytes()
    };
    let one = build(&mut s, a);
    let both = build(&mut s, b);
    assert!(both > one && one > small);
    s.set_cache_mb(1).unwrap();
    drop(s);
    let mut s = reopen(&root);
    let a_key = s.view_key(s.catalog.photo(a).unwrap(), true);
    let b_key = s.view_key(s.catalog.photo(b).unwrap(), true);
    let disk = s.media.rendered.disk().unwrap();
    // Keep only the recently used view. The amount of space depends on the encoded image.
    assert!(disk.get(b_key).is_some());
    let hex = b_key.to_string();
    let bytes = std::fs::metadata(disk.dir().join(&hex[..2]).join(format!("{hex}.lcthumb"))).unwrap().len();
    disk.set_budget(bytes + bytes / 2);
    disk.prune();
    assert!(disk.dims(a_key).is_none());
    assert!(disk.dims(b_key).is_some());
    s.set_cache_mb(0).unwrap();
    assert_eq!(s.cache_bytes(), one, "only the surviving preview still needs space");
    drop(s);
    let mut s = reopen(&root);
    assert_eq!(s.cache_bytes(), one);
    assert_eq!(build(&mut s, a), both, "the rebuilt view needs space again");
    for clean_close in [true, false] {
        if !clean_close {
            assert_eq!(build(&mut s, b), one);
        }
        s.set_cache_mb(1).unwrap();
        let disk = s.media.rendered.disk().unwrap();
        disk.set_budget(1);
        disk.prune();
        assert_eq!(disk.size(), 0);
        if clean_close {
            s.close_library().unwrap();
        }
        drop(s);
        s = reopen(&root);
        s.set_cache_mb(0).unwrap();
        assert_eq!(s.cache_bytes(), small, "an empty cache must not restore the old allowance (clean close: {clean_close})");
    }
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn returning_to_automatic_counts_a_view_restored_after_a_manual_limit_pruned_it() {
    let (mut s, root, a) = large_library("diskroom-deferred");
    let b = import_wide(&mut s, &root, 121);
    let small = s.cache_bytes();
    let result = s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [a.0, b.0], "wait": true})).unwrap();
    assert_eq!(result["failed"], 0, "{result}");
    let both = s.cache_bytes();
    s.set_cache_mb(64).unwrap();
    let manual = s.cache_bytes();
    let key = s.view_key(s.catalog.photo(b).unwrap(), true);
    let disk = s.media.rendered.disk().unwrap();
    let image = disk.get(key).unwrap();
    disk.set_budget(1);
    disk.prune();
    assert_eq!(disk.size(), 0);
    disk.set_budget(manual);

    // One build ends while both large views are gone. A later loupe write restores just b.
    let result = s.execute("library.buildPreviews", &json!({"edge": 512, "ids": [a.0], "force": true, "wait": true})).unwrap();
    assert_eq!(result["failed"], 0, "{result}");
    assert_eq!(s.cache_bytes(), manual);
    assert!(s.media.rendered.disk().unwrap().put(key, &image));
    s.set_cache_mb(0).unwrap();
    let room = s.cache_bytes();
    assert!(small < room && room < both, "the manual build must not discard the restored view's allowance");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_interrupted_return_to_automatic_recovers_the_views_left_by_the_last_writer() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let (mut s, root, a) = large_library("diskroom-interrupted");
    let b = import_wide(&mut s, &root, 121);
    let small = s.cache_bytes();
    let result = s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [a.0, b.0], "wait": true})).unwrap();
    assert_eq!(result["failed"], 0, "{result}");
    let both = s.cache_bytes();
    s.set_cache_mb(1).unwrap();
    let disk = s.media.rendered.disk().unwrap();
    disk.set_budget(1);
    disk.prune();
    assert_eq!(disk.size(), 0);

    let gate = PreviewGate::new();
    let release = ReleaseOnDrop(gate.clone());
    test_gate::install(gate.clone());
    s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [a.0], "force": true})).unwrap();
    assert!(gate.wait_entered(1));
    s.set_cache_mb(0).unwrap();
    drop(release);
    let build = s.preview_build.as_ref().unwrap();
    assert!(wait_finished(build));
    assert_eq!(build.failed.load(Ordering::Relaxed), 0);
    drop(s); // no tick or clean close to save the finished build

    let s = reopen(&root);
    let room = s.media.rendered.disk().unwrap().budget();
    assert!(small < room && room < both, "only the rebuilt view needs space after reopening");
    assert_eq!(s.cache_bytes(), room);
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_all_hit_build_recovers_the_allowance_for_previews_without_a_saved_hint() {
    let (mut s, root, id) = large_library("diskroom-hits");
    let small = s.cache_bytes();
    // Populate the old cache without a build or a prepared-view marker.
    let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(4096));
    assert!(crate::cmd::previews::run_photo(jobs, false));
    drop(s);
    let mut s = reopen(&root);
    assert_eq!(s.cache_bytes(), small);
    let r = s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [id], "wait": true})).unwrap();
    assert_eq!(r["skipped"], 1);
    assert!(s.media.rendered.disk().unwrap().budget() > small);
    drop(s);
    let s = reopen(&root);
    assert!(s.cache_bytes() > small);
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn disjoint_cache_hits_add_space_only_for_new_photos_even_across_restarts() {
    let (mut s, root, a) = large_library("diskroom-overlap");
    let b = import_wide(&mut s, &root, 121);
    let c = import_wide(&mut s, &root, 122);
    for id in [a, b, c] {
        let jobs = crate::cmd::previews::jobs_for(&mut s, id, Some(4096));
        assert!(crate::cmd::previews::run_photo(jobs, false));
    }
    drop(s);
    let hit = |s: &mut Session, ids: &[PhotoId]| {
        let r = s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": ids, "wait": true})).unwrap();
        assert_eq!(r["skipped"], ids.len());
        s.cache_bytes()
    };
    let mut s = reopen(&root);
    let one = hit(&mut s, &[a]);
    let two = hit(&mut s, &[b]);
    assert!(two > one);
    assert_eq!(hit(&mut s, &[a, b]), two);
    drop(s);
    let mut s = reopen(&root);
    let three = hit(&mut s, &[c, b]);
    assert!(three > two);
    assert_eq!(hit(&mut s, &[b, a, c]), three);
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn switching_libraries_during_a_build_keeps_only_the_finished_views() {
    let (mut s, root, a) = large_library("diskroom-switch");
    let b = import_wide(&mut s, &root, 121);
    let small = s.cache_bytes();
    // The second photo is held by another render until after the switch.
    let jobs = crate::cmd::previews::jobs_for(&mut s, b, Some(4096));
    let held = crate::cmd::previews::hold_building(b.0, &jobs).unwrap();
    s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [a, b]})).unwrap();
    let build = s.preview_build.clone().unwrap();
    for _ in 0..1500 {
        if build.done.load(Ordering::Relaxed) > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(build.done.load(Ordering::Relaxed), 1);
    assert_eq!(build.failed.load(Ordering::Relaxed), 0);
    let reserved = s.cache_bytes();
    let damaged = root.join("damaged");
    std::fs::create_dir(&damaged).unwrap();
    std::fs::write(damaged.join("catalog.snap"), b"{").unwrap();
    assert!(s.switch_library(&damaged).is_err());
    assert!(!build.cancel.load(Ordering::Relaxed), "a failed switch leaves the build running");
    assert_eq!(s.cache_bytes(), reserved);
    s.open_library(root.join("other"), false).unwrap();
    assert_eq!(s.cache_bytes(), crate::media::DISK_CACHE_BYTES);
    drop(held);
    assert!(wait_finished(&build));
    s.open_library(root.join("lib"), false).unwrap();
    let kept = s.media.rendered.disk().unwrap().budget();
    assert!(kept > small, "the first preview still needs space");
    assert!(kept < reserved, "the second preview was never written");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_finished_async_preview_build_keeps_space_only_in_its_library() {
    let (mut s, root, id) = large_library("diskroom-async");
    let small = s.cache_bytes();
    s.execute("library.buildPreviews", &json!({"edge": 4096, "ids": [id.0]})).unwrap();
    let b = s.preview_build.clone().unwrap();
    assert!(wait_finished(&b));
    assert_eq!(b.failed.load(Ordering::Relaxed), 0);
    let large = s.cache_bytes();
    assert!(large > small);
    s.open_library(root.join("other"), false).unwrap();
    assert_eq!(s.cache_bytes(), crate::media::DISK_CACHE_BYTES, "another library has its own budget");
    s.open_library(root.join("lib"), false).unwrap();
    assert_eq!(s.media.rendered.disk().unwrap().budget(), large);
    std::fs::remove_file(root.join("shoot/wide-120.png")).unwrap();
    let r = s.execute("library.buildPreviews", &json!({"edge": 8192, "ids": [id.0], "force": true, "wait": true})).unwrap();
    assert_eq!(r["failed"], 1, "{r}");
    assert_eq!(s.media.rendered.disk().unwrap().budget(), large, "a failed rebuild releases its extra reservation");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// Notes 47 and 49: a build skips photos whose previews are there (built before, or by the loupe),
/// renders those whose preview is too small, and its previews are on disk when it is done (they
/// were left to a writer that skips writes when it falls behind).
#[test]
fn a_build_skips_what_is_there_and_leaves_it_on_disk() {
    let (mut s, root, ids) = library("skip", 4);
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    assert_eq!((r["done"].as_u64(), r["skipped"].as_u64(), r["failed"].as_u64()), (Some(4), Some(0), Some(0)), "{r}");
    // on disk now (no waiting for a writer), at the size built
    for id in &ids {
        let p = s.catalog.photo(*id).unwrap().clone();
        let key = s.view_key(&p, true);
        let disk = s.media.rendered.disk().expect("a library has a disk cache");
        let (w, h) = disk.dims(key).expect("the view preview is on disk");
        assert_eq!(w.max(h), 300);
    }
    // again: nothing is rendered
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    assert_eq!((r["done"].as_u64(), r["skipped"].as_u64()), (Some(4), Some(4)), "{r}");
    // forced, or bigger: rendered
    let r = s.execute("library.buildPreviews", &json!({"ids": [ids[0].0], "edge": 300, "wait": true, "force": true})).unwrap();
    assert_eq!(r["skipped"], 0, "{r}");
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 500, "wait": true})).unwrap();
    assert_eq!(r["skipped"], 0, "too small for what is asked: built again {r}");
    // a library opened again finds them on disk (memory is empty)
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 500, "wait": true})).unwrap();
    assert_eq!(r["skipped"], 4, "{r}");
    let r = s.loupe_job(ids[1], 400, 400, true).unwrap().run();
    assert_eq!(r.quick, Some(QuickSource::Cached), "the loupe uses the preview built in the last session");
    let _ = std::fs::remove_dir_all(root);
}

/// A forced build renders the grid thumbnail again too, not the one its cache holds (CodeRabbit on #3577:
/// the thumbnail job read its cache first, so `force` rebuilt only the view).
#[test]
fn a_forced_build_renders_the_thumbnail_again() {
    let (mut s, root, ids) = library("force-thumb", 1);
    let build = |s: &mut Session, force: bool| {
        s.execute("library.buildPreviews", &json!({"ids": [ids[0].0], "edge": 300, "wait": true, "force": force})).unwrap()
    };
    build(&mut s, false);
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[0], Some(300));
    let thumb = jobs.iter().find(|j| j.view_cache.is_none() && j.cache.is_some()).expect("a thumbnail job");
    let ((cache, key), generation) = (thumb.cache.clone().unwrap(), thumb.cache_generation);
    let stand_in = lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[1, 2, 3, 255]] };
    assert!(cache.put_at(generation, key, std::sync::Arc::new(stand_in)));
    let r = build(&mut s, false);
    assert_eq!(r["skipped"], 1, "{r}");
    assert_eq!(cache.get_at(generation, key).map(|i| i.width), Some(1), "unforced: kept");
    let r = build(&mut s, true);
    assert_eq!(r["failed"], 0, "{r}");
    assert!(cache.get_at(generation, key).is_some_and(|i| i.width > 1), "forced: rendered again");
    let _ = std::fs::remove_dir_all(root);
}

/// Note 47: standard previews are built at least as big as the loupe on this screen asks for.
#[test]
fn standard_previews_are_as_big_as_the_loupe() {
    let mut s = Session::with_demo();
    assert_eq!(crate::cmd::previews::standard_edge(&s), crate::cmd::previews::STANDARD_EDGE);
    s.loupe_edge = 3000;
    assert_eq!(crate::cmd::previews::standard_edge(&s), 3000);
    s.loupe_edge = 1200;
    assert_eq!(crate::cmd::previews::standard_edge(&s), crate::cmd::previews::STANDARD_EDGE);
}

/// Note 48: a background build goes from where the user is, in the direction they step, and
/// follows them when they jump.
#[test]
fn the_background_build_starts_where_the_user_is() {
    use std::collections::BTreeMap;

    use crate::cmd::previews::PreviewBuild;
    let b = PreviewBuild { order: (10..20).collect(), ..Default::default() };
    let mut queue: BTreeMap<_, u64> = (10..20).enumerate().collect();
    b.focus_on(PhotoId(14), false);
    let mut took = Vec::new();
    for _ in 0..3 {
        let i = b.next_index(&queue).unwrap();
        took.push(queue.remove(&i).unwrap());
    }
    assert_eq!(took, vec![14, 15, 16], "forward from the photo on screen");
    b.focus_on(PhotoId(12), true);
    let i = b.next_index(&queue).unwrap();
    assert_eq!(queue.remove(&i), Some(12), "jumped back: from there, backwards");
    assert_eq!(b.next_index(&queue).map(|i| queue[&i]), Some(11));
    // the end reached: the rest the other way
    b.focus_on(PhotoId(19), false);
    for expected in [19, 18, 17, 13, 11, 10] {
        let i = b.next_index(&queue).unwrap();
        assert_eq!(queue.remove(&i), Some(expected));
    }
    assert!(b.next_index(&queue).is_none(), "all taken");
}

/// Note 49: the background preparation gives way to a build that is asked for (no error, no
/// two builds), and is not started again for a view the user stopped it in.
#[test]
fn a_build_asked_for_replaces_the_background_one() {
    let (mut s, root, ids) = library("replace", 3);
    // held back: the photo on screen is being made all along (held until released below, not for a
    // deadline a slow test machine could pass before the build asked for comes)
    let hold = crate::prep::TestHold::new();
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "background": true})).unwrap();
    let bg = s.preview_build.clone().unwrap();
    assert!(bg.background && bg.running());
    assert!(s.activity.list().iter().any(|t| t.label == "Preparing photos in the background"), "{:?}", s.activity.list());
    // a second background build is refused; one that is asked for replaces it
    assert!(s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "background": true})).is_err());
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    assert_eq!(r["done"], 3, "{r}");
    assert!(bg.cancel.load(Ordering::Relaxed), "the background build was stopped");
    drop(hold);
    // its workers stop before their library is removed under them
    assert!(wait_finished(&bg), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Note 48: the background preparation starts once the user steps through photos in the loupe
/// (not when a library opens), builds the view's previews in one cancellable row, and a stop
/// from that row holds for the view.
#[test]
fn the_background_preparation_starts_when_culling_and_can_be_stopped() {
    let (mut s, root, ids) = library("prep", 4);
    let mode = crate::prep::Mode::Library;
    s.prep_tick(mode, None, false);
    s.prep_tick(mode, Some(ids[0]), false);
    assert!(s.preview_build.is_none(), "opening and looking at one photo starts nothing");
    s.prep_tick(mode, Some(ids[1]), false);
    s.prep_tick(mode, Some(ids[2]), false);
    let b = s.preview_build.clone().expect("culling: the view is prepared");
    assert!(b.background);
    assert_eq!(b.total, 4);
    for _ in 0..600 {
        s.prep_tick(mode, Some(ids[2]), false);
        if !b.running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!b.running(), "built");
    assert_eq!(b.done.load(Ordering::Relaxed), 4);
    s.prep_tick(mode, Some(ids[3]), false);
    assert!(same_build(&s, &b), "not started again for the same view");
    // switched off: nothing starts in a new view either
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"previews": false}}})).unwrap();
    let off = s.execute("prefs.backgroundPrep", &json!({})).unwrap();
    assert_eq!(off["settings"]["library"]["previews"], false, "{off}");
    assert_eq!(off["settings"]["culling"]["previews"], true, "each mode has its own");
    let _ = std::fs::remove_dir_all(root);
}

/// #3947: the background build makes standard previews at the size the frontend's Build
/// Standard-Sized Previews asks for, so that build skips them instead of rendering every one again.
#[test]
fn the_background_build_makes_previews_at_the_frontends_standard_size() {
    let (mut s, root, ids) = library("prep-edge", 3);
    s.prep.edge = 300;
    let mode = crate::prep::Mode::Library;
    for id in &ids {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("culling: the view is prepared");
    assert!(b.background);
    assert!(wait_finished(&b), "built");
    assert_eq!(b.failed.load(Ordering::Relaxed), 0);
    for id in &ids {
        let p = s.catalog.photo(*id).unwrap().clone();
        let (w, h) = s.media.rendered.disk().expect("a disk cache").dims(s.view_key(&p, true)).expect("on disk");
        assert_eq!(w.max(h), 300, "built at the frontend's standard size");
    }
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    assert_eq!(r["skipped"], 3, "the build asked for skips what the background made {r}");
    // Review on #4096: a new size in the same view is prepared again, at that size
    let first = s.preview_build.clone().expect("the build asked for");
    s.prep.edge = 500;
    s.prep_tick(mode, Some(ids[2]), false);
    let bigger = s.preview_build.clone().filter(|b| !std::sync::Arc::ptr_eq(b, &first)).expect("built again at the new size");
    assert!(bigger.background);
    assert!(wait_finished(&bigger), "built");
    for id in &ids {
        let p = s.catalog.photo(*id).unwrap().clone();
        let (w, h) = s.media.rendered.disk().expect("a disk cache").dims(s.view_key(&p, true)).expect("on disk");
        assert!(w.max(h) > 300, "bigger than the size before");
    }
    // a stop from its row still holds for the view, whatever size comes next
    let hold = crate::prep::TestHold::new();
    s.prep.edge = 800;
    s.prep_tick(mode, Some(ids[2]), false);
    let stopped = s.preview_build.clone().filter(|b| !std::sync::Arc::ptr_eq(b, &bigger)).expect("started at the next size");
    stopped.cancel.store(true, Ordering::Relaxed);
    drop(hold);
    assert!(wait_finished(&stopped), "a cancelled build stops");
    s.prep_tick(mode, Some(ids[2]), false);
    s.prep.edge = 900;
    s.prep_tick(mode, Some(ids[1]), false);
    assert!(same_build(&s, &stopped), "not started again in the view it was stopped in");
    let _ = std::fs::remove_dir_all(root);
}

/// Review on #4096: a smaller size (or one within 1 %) is covered by the build that runs: the
/// same build goes on, and no pass starts over the view once it has finished.
#[test]
fn a_smaller_size_keeps_the_running_build_and_starts_no_new_pass() {
    let (mut s, root, ids) = library("prep-edge-shrink", 3);
    s.prep.edge = 300;
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    for id in &ids {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("the view is prepared");
    assert!(b.running());
    for edge in [299, 200] {
        s.prep.edge = edge;
        s.prep_tick(mode, Some(ids[2]), false);
        assert!(b.running() && !b.cancel.load(Ordering::Relaxed), "a smaller size ({edge}) doesn't stop the build");
        assert!(same_build(&s, &b), "the same build goes on at {edge}");
    }
    drop(hold);
    assert!(wait_finished(&b), "built");
    assert_eq!(b.failed.load(Ordering::Relaxed), 0);
    for k in 0..3 {
        s.prep_tick(mode, Some(ids[k]), false);
    }
    assert!(same_build(&s, &b), "no new pass after it finished");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// A stop in one view is not forgotten when a new size cancels the pass of another view: going back
/// to the view stopped in doesn't prepare it again.
#[test]
fn a_stop_in_one_view_survives_a_size_change_cancelling_another_views_pass() {
    let (mut s, root, ids) = library("prep-edge-decline", 4);
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
    let mode = crate::prep::Mode::Library;
    let tick = |s: &mut Session, k: usize| s.prep_tick(mode, Some(ids[k % 3]), false);
    // view A (the photos marked): its pass is stopped from its row
    s.execute("photo.rate", &json!({"ids": [ids[1].0], "rating": 3})).unwrap();
    let hold = crate::prep::TestHold::new();
    for k in 0..3 {
        tick(&mut s, k);
    }
    let a = s.preview_build.clone().expect("view A is prepared");
    a.cancel.store(true, Ordering::Relaxed);
    drop(hold);
    assert!(wait_finished(&a), "a cancelled build stops");
    tick(&mut s, 0);
    // view B (another photo marked): its pass starts
    s.execute("photo.rate", &json!({"ids": [ids[3].0], "rating": 2})).unwrap();
    let hold = crate::prep::TestHold::new();
    for k in 0..3 {
        tick(&mut s, k);
    }
    let b = s.preview_build.clone().filter(|b| !std::sync::Arc::ptr_eq(b, &a)).expect("view B is prepared");
    assert!(b.running());
    // a bigger size cancels B's pass (not the user)
    s.prep.edge = 500;
    tick(&mut s, 0);
    assert!(b.cancel.load(Ordering::Relaxed), "the new size cancelled the pass");
    drop(hold);
    assert!(wait_finished(&b), "a cancelled build stops");
    // back in view A, where the user stopped: not prepared again
    s.execute("photo.rate", &json!({"ids": [ids[3].0], "rating": 0})).unwrap();
    for k in 0..6 {
        tick(&mut s, k);
    }
    assert!(same_build(&s, &b), "view A isn't prepared again after the stop");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// CodeRabbit on #4096: a size that changes while a stopped build is still finishing its photos
/// doesn't undo the stop: the view it was stopped in isn't prepared again at the new size.
#[test]
fn a_stop_holds_when_the_size_changes_while_the_build_winds_down() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};
    let (mut s, root, ids) = library("prep-edge-stop", 3);
    s.prep.edge = 300;
    let mode = crate::prep::Mode::Library;
    // a lane parked at the gate keeps the build unfinished whatever `cancel` says (the foreground
    // hold doesn't: its wait gives up once `cancel` is set), so the stop is still winding down
    // when the size changes; the gate also opens if an assertion below fails
    let gate = PreviewGate::new();
    let release = ReleaseOnDrop(gate.clone());
    test_gate::install(gate.clone());
    for id in &ids {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("the view is prepared");
    assert!(gate.wait_entered(1), "a lane reached its first photo");
    b.cancel.store(true, Ordering::Relaxed);
    s.prep.edge = 500;
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(b.running(), "the size changed while the stopped build was still winding down");
    drop(release);
    assert!(wait_finished(&b), "a cancelled build stops");
    for k in 0..3 {
        s.prep_tick(mode, Some(ids[k]), false);
    }
    assert!(same_build(&s, &b), "not started again at the new size in the view it was stopped in");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// A library whose view was prepared isn't gone over again when it is opened (issue #5138): a
/// spread of its previews is looked at, not every photo's. A preview lost outside that spread
/// doesn't start the whole background build again; the photo is rendered when it is shown.
#[test]
fn a_prepared_view_is_sampled_on_reopen_not_gone_over_again() {
    let (mut s, root, ids) = library("reopen", 12);
    let mode = crate::prep::Mode::Library;
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("culling: the view is prepared");
    for _ in 0..600 {
        s.prep_tick(mode, Some(ids[2]), false);
        if !b.running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!b.running(), "built");
    // (seen finished: the view is remembered as prepared)
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(!s.prep.prepared.is_empty(), "a build that ran to the end is remembered");
    drop(s);

    // opened again: nothing starts, and only a spread of the photos is looked at
    let mut s = reopen(&root);
    crate::prep::SPOT_CHECKED.with(|c| c.borrow_mut().clear());
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    assert!(s.preview_build.is_none(), "a prepared view starts no build");
    let checked = crate::prep::SPOT_CHECKED.with(|c| c.borrow().clone());
    assert!(!checked.is_empty(), "the previews were looked at");
    assert!(checked.len() < ids.len(), "a spread was looked at, not every photo: {checked:?}");

    // a preview lost outside the spread
    let gone = ids.iter().copied().find(|id| !checked.contains(&id.0) && !ids[..3].contains(id)).expect("a photo outside the spread");
    let p = s.catalog.photo(gone).unwrap().clone();
    let key = s.view_key(&p, true);
    let disk_dir = s.media.rendered.disk().expect("a library has a disk cache").dir().to_path_buf();
    let mut removed = 0;
    for sub in std::fs::read_dir(&disk_dir).unwrap().flatten() {
        let Ok(files) = std::fs::read_dir(sub.path()) else { continue };
        for f in files.flatten() {
            if f.path().file_stem().is_some_and(|n| n.to_string_lossy() == key.to_string()) {
                std::fs::remove_file(f.path()).unwrap();
                removed += 1;
            }
        }
    }
    assert!(removed > 0, "the view preview was on disk");
    drop(s);

    // opened again, stepping through other photos (not the lost one): the spread is looked at, and
    // the lost preview isn't in it, so nothing starts
    let mut s = reopen(&root);
    for id in ids[3..7].iter().filter(|id| **id != gone) {
        s.prep_tick(mode, Some(*id), false);
    }
    assert!(s.preview_build.is_none(), "the lost preview isn't in the spread");
    // (the view is looked at once per session, so browsing on doesn't check it again)
    s.prep_tick(mode, Some(gone), false);
    assert!(s.preview_build.is_none(), "browsing to the photo starts no whole-view build");
    let r = s.loupe_job(gone, 400, 400, true).unwrap().run();
    assert_ne!(r.quick, Some(QuickSource::Cached), "nothing built is left to take it from");
    assert!(r.rendered.is_ok(), "rendered on demand");
    drop(s);
    let _ = std::fs::remove_dir_all(root);
}

/// Views prepared in turn are remembered together, the latest first and no more than a few, so a
/// build on another view doesn't make the library forget the first; a view prepared at a smaller
/// size than is asked for now isn't taken as prepared.
#[test]
fn several_prepared_views_are_remembered_a_bounded_number() {
    let (mut s, root, _) = library("prep-markers", 1);
    let marker = |view: u64, edge: usize| crate::prep::Prepared { view, edge };
    s.prep.remember(marker(1, 100));
    s.prep.remember(marker(2, 100));
    assert!(s.prep.is_prepared(marker(1, 100)), "the first view is still remembered");
    assert!(s.prep.is_prepared(marker(1, 50)), "previews larger than asked for serve");
    assert!(!s.prep.is_prepared(marker(1, 200)), "smaller previews don't");
    s.prep.remember(marker(1, 100));
    assert_eq!(s.prep.prepared.first(), Some(&marker(1, 100)), "remembered again: the latest");
    assert_eq!(s.prep.prepared.len(), 2, "a view is there once");
    for view in 10..10 + 2 * crate::prep::MAX_PREPARED as u64 {
        s.prep.remember(marker(view, 100));
    }
    assert_eq!(s.prep.prepared.len(), crate::prep::MAX_PREPARED, "the oldest go");
    assert!(!s.prep.is_prepared(marker(1, 100)));
    let _ = std::fs::remove_dir_all(root);
}

/// Steps through the first photos of `ids` until the background build starts, and ticks until it
/// is over and seen to be: the build.
pub(super) fn prepare_view(s: &mut Session, ids: &[PhotoId]) -> std::sync::Arc<crate::cmd::previews::PreviewBuild> {
    let mode = crate::prep::Mode::Library;
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("culling: the view is prepared");
    for _ in 0..600 {
        s.prep_tick(mode, Some(ids[2]), false);
        if !b.running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!b.running(), "built");
    s.prep_tick(mode, Some(ids[2]), false);
    b
}

/// #5905: an extra strip of canvas after a restart should cost neither a plan nor a render.
#[test]
fn a_slightly_wider_loupe_reuses_the_finished_build_after_reopening() {
    let (mut s, root, ids) = library("prep-resize", 3);
    // Include a photo wider than either loupe so a source-size cap cannot hide an undersized preview.
    let id = import_wide(&mut s, &root, 120);
    s.loupe_edge = 3000;
    let b = prepare_view(&mut s, &ids);
    assert_eq!(b.failed.load(Ordering::Relaxed), 0);
    drop(s);

    let mut s = reopen(&root);
    s.loupe_edge = 3060;
    for &photo in &ids {
        s.prep_tick(crate::prep::Mode::Library, Some(photo), false);
    }
    assert!(s.preview_build.is_none() && s.prep.planned == 0, "the saved view is still prepared");
    let r = s.loupe_job(id, s.loupe_edge, s.loupe_edge, true).unwrap().run();
    assert_eq!(r.quick, Some(QuickSource::Cached), "the file on disk fits the wider loupe");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// A photo edited after its view was prepared, where the spot check on reopen doesn't look, is
/// prepared again: the view's previews are made from what the photos are now, not taken as made.
#[test]
fn a_photo_edited_after_its_view_was_prepared_is_prepared_again_on_reopen() {
    let (mut s, root, ids) = library("prep-edited", 12);
    let mode = crate::prep::Mode::Library;
    prepare_view(&mut s, &ids);
    assert!(!s.prep.prepared.is_empty(), "remembered");
    drop(s);

    // opened again: nothing to make, and the photos the spot check looks at are known
    let mut s = reopen(&root);
    crate::prep::SPOT_CHECKED.with(|c| c.borrow_mut().clear());
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    assert!(s.preview_build.is_none(), "unchanged: nothing starts");
    let checked = crate::prep::SPOT_CHECKED.with(|c| c.borrow().clone());
    let edited = ids.iter().copied().rev().find(|id| !checked.contains(&id.0) && !ids[..3].contains(id)).expect("a photo outside the spot check");
    // edited where the spot check doesn't look
    s.execute("library.select", &json!({"ids": [edited.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let p = s.catalog.photo(edited).unwrap().clone();
    let key = s.view_key(&p, true);
    assert!(s.media.rendered.disk().and_then(|d| d.dims(key)).is_none(), "the edited look has no preview yet");
    s.close_library().unwrap();
    drop(s);

    // opened again: the view is prepared again, and the edited look is made
    let mut s = reopen(&root);
    let b = prepare_view(&mut s, &ids);
    assert_eq!(b.failed.load(Ordering::Relaxed), 0);
    assert!(s.media.rendered.disk().and_then(|d| d.dims(key)).is_some(), "the edited photo's preview was made");
    drop(s);
    let _ = std::fs::remove_dir_all(root);
}

/// A prepared view whose prefs.json write fails is not remembered, and leaves nothing unsaved: the
/// library closes, where a preference the user changed would hold it open.
#[test]
fn a_prepared_view_that_cant_be_saved_leaves_nothing_unsaved() {
    for recover in [false, true] {
        let (mut s, root, ids) = library("prep-marker-unsaved", 4);
        let mode = crate::prep::Mode::Library;
        step_through(&mut s, &ids, mode);
        let b = s.preview_build.clone().expect("preparation started");
        assert!(wait_finished(&b) && b.failed.load(Ordering::Relaxed) == 0, "the build ran to the end");
        assert!(saved_unfinished(&root));
        let prefs = root.join("lib/prefs.json");
        let backup = prefs.with_extension("bak");
        std::fs::rename(&prefs, &backup).unwrap();
        std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
        s.prep_tick(mode, None, false);
        assert!(s.prep.prepared.is_empty(), "the prepared view was discarded after the failed save");
        assert_eq!(s.unsaved(), None);
        let deadline = s.prep.unfinished_save_at.expect("the failed completion write scheduled a retry");
        s.prep.unfinished_save_at = Some(deadline + std::time::Duration::from_secs(3600));
        if recover {
            std::fs::remove_dir_all(&prefs).unwrap();
            std::fs::rename(&backup, &prefs).unwrap();
        }
        s.close_library().unwrap();
        assert!(s.prep.unfinished_save_at.is_none());
        if recover {
            assert!(!saved_unfinished(&root), "close retried the completed build's resume flag");
        }
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn an_automatic_resume_save_retries_after_backoff() {
    let (mut s, root, ids) = library("prep-launch-save-retry", 4);
    s.save_prefs().unwrap();
    let prefs = root.join("lib/prefs.json");
    let backup = prefs.with_extension("bak");
    std::fs::rename(&prefs, &backup).unwrap();
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let mode = crate::prep::Mode::Library;
    step_through(&mut s, &ids, mode);
    let b = s.preview_build.clone().expect("preparation started");
    assert!(s.prep.unfinished);
    assert_eq!(s.unsaved(), None);

    let deadline = s.prep.unfinished_save_at.expect("the failed launch write scheduled a retry");
    assert_eq!(s.prep_retry_in_at(deadline), Some(std::time::Duration::ZERO), "an idle window wakes for the save");
    let due = web_time::Instant::now();
    s.prep.unfinished_save_at = Some(due);
    s.persist().unwrap();
    let deadline = s.prep.unfinished_save_at.expect("a retry that still fails schedules another");
    assert!(deadline > due);
    assert_eq!(s.unsaved(), None);

    std::fs::remove_dir_all(&prefs).unwrap();
    std::fs::rename(backup, prefs).unwrap();
    s.prep.unfinished_save_at = Some(deadline + std::time::Duration::from_secs(3600));
    s.persist().unwrap();
    s.persist_if_dirty();
    assert!(!saved_unfinished(&root), "commands and frames wait out the backoff");

    s.prep.unfinished_save_at = Some(web_time::Instant::now());
    s.persist_if_dirty();
    assert!(saved_unfinished(&root), "an idle frame retries the launch write when due");
    assert!(s.prep.unfinished_save_at.is_none());
    assert!(wait_finished(&b));
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// While editing, the whole view's build follows the Library row (its switch and "which photos");
/// the Editing row's scope is only for the photos kept ready ahead.
#[test]
fn editing_builds_the_view_by_the_library_rows_scope() {
    let (mut s, root, ids) = library("prep-develop", 4);
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"develop": {"scope": "onScreen"}, "library": {"scope": "marked"}}})).unwrap();
    s.execute("photo.rate", &json!({"ids": [ids[1].0], "rating": 3})).unwrap();
    let mode = crate::prep::Mode::Develop;
    for id in &ids {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("the Library row asks for the view while editing");
    assert_eq!(b.total, 1, "only the marked photos, as the Library row says");
    b.cancel.store(true, Ordering::Relaxed);
    // its workers stop before their library is removed under them
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// With "which photos" = marked, marking another photo changes what the view's build prepares: a
/// build for the newly marked set follows (it wasn't, as the view itself stayed the same).
#[test]
fn marking_a_photo_prepares_it_in_the_marked_scope() {
    let (mut s, root, ids) = library("prep-marked", 4);
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
    s.execute("photo.rate", &json!({"ids": [ids[1].0], "rating": 3})).unwrap();
    let mode = crate::prep::Mode::Library;
    let tick = |s: &mut Session, k: usize| s.prep_tick(mode, Some(ids[k % 3]), false);
    for k in 0..3 {
        tick(&mut s, k);
    }
    let first = s.preview_build.clone().expect("the marked photos are prepared");
    assert_eq!(first.total, 1);
    s.execute("photo.rate", &json!({"ids": [ids[3].0], "rating": 2})).unwrap();
    let mut next = None;
    for k in 0..600 {
        tick(&mut s, k);
        if let Some(b) = s.preview_build.clone().filter(|b| !std::sync::Arc::ptr_eq(b, &first)) {
            next = Some(b);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let next = next.expect("a build for the newly marked set");
    assert_eq!(next.total, 2);
    next.cancel.store(true, Ordering::Relaxed);
    // both builds' workers stop before their library is removed under them
    for b in [&first, &next] {
        assert!(wait_finished(b), "a cancelled build stops");
    }
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Waits (up to 30 s) for a build's workers to finish.
fn wait_finished(b: &crate::cmd::previews::PreviewBuild) -> bool {
    for _ in 0..1500 {
        if b.finished.load(Ordering::Acquire) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

/// A background build started for one view is stopped when another view is shown (here the
/// library changes under it), not left building photos no longer shown; it doesn't count as
/// stopped by the user, so the view now shown is prepared.
#[test]
fn a_view_change_stops_the_background_build_for_the_old_view() {
    let (mut s, root, ids) = library("prep-view", 6);
    let mode = crate::prep::Mode::Library;
    s.prep.settle = Some(std::time::Duration::from_secs(3600));
    // the build's lanes wait at their foreground check until released below
    let hold = crate::prep::TestHold::new();
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("the view is prepared");
    assert!(b.running());
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: ids[5] }).unwrap();
    s.prep_tick(mode, Some(ids[2]), false);
    let stopped = b.cancel.load(Ordering::Relaxed);
    drop(hold);
    assert!(stopped, "the old view's build is stopped");
    assert!(wait_finished(&b));
    s.prep_tick(mode, None, false);
    assert!(same_build(&s, &b) && s.prep_retry_in().is_some(), "the new view is still settling");
    let deadline = s.prep.not_before.unwrap();
    let expired = deadline + std::time::Duration::from_millis(1);
    assert_eq!(s.prep_retry_in_at(expired), Some(std::time::Duration::ZERO), "the deadline passed after the tick observed the wait");
    s.defer_prep(mode);
    assert_eq!(s.prep_retry_in_at(expired), None, "a tick that did not wait clears the wake");
    s.prep.not_before = Some(web_time::Instant::now());
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: ids[4] }).unwrap();
    s.prep_tick(mode, None, false);
    assert!(same_build(&s, &b) && s.prep_retry_in().is_some(), "another change restarts the wait");
    // Resume for the latest view without opening a photo.
    s.prep.not_before = Some(web_time::Instant::now());
    s.prep_tick(mode, None, false);
    let next = s.preview_build.clone().expect("a build for the view now shown");
    assert!(!std::sync::Arc::ptr_eq(&next, &b));
    assert_eq!(next.total, 4);
    next.cancel.store(true, Ordering::Relaxed);
    // both builds' workers stop before their library is removed under them
    for b in [&b, &next] {
        assert!(wait_finished(b), "a cancelled build stops");
    }
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_unfinished_build_reopens_in_the_grid_and_skips_cached_previews() {
    let (mut s, root, ids) = library("prep-restart", 7);
    let mode = crate::prep::Mode::Library;
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids_json(&ids[..3]), "rating": 3})).unwrap();
    let prepared = prepare_view(&mut s, &ids);
    assert_eq!(prepared.failed.load(Ordering::Relaxed), 0);
    assert!(!s.prep.prepared.is_empty());

    // Leave the next build unfinished after preparing part of the library.
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "all"}}})).unwrap();
    let hold = crate::prep::TestHold::new();
    step_through(&mut s, &ids, mode);
    let interrupted = s.preview_build.clone().filter(|b| !std::sync::Arc::ptr_eq(b, &prepared) && b.running()).expect("a build of the full view");
    assert!(saved_unfinished(&root), "the resume flag is saved at launch");
    s.cancel_tasks_for_quit();
    assert!(interrupted.cancel.load(Ordering::Relaxed), "quit stops the background worker");
    drop(hold);
    assert!(wait_finished(&interrupted));
    s.close_library().unwrap();
    assert!(saved_unfinished(&root), "a stopped worker with work remaining still resumes after close");
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    s.prep.slice = Some(2);
    s.prep_tick(mode, None, false);
    assert!(s.prep_waits_for_denoise_index() && s.prep_retry_in().is_some());
    assert_eq!(s.prep.planned, 0, "no preview keys are planned before denoise indexing");
    let expired = s.prep.index_retry_at.unwrap() + std::time::Duration::from_millis(1);
    assert_eq!(s.prep_retry_in_at(expired), Some(std::time::Duration::ZERO), "an expired index wait still wakes the next tick");
    // This host only ticks prep. Let the fallback index denoised pictures.
    s.prep.index_retry_at = Some(web_time::Instant::now());
    s.prep_tick(mode, None, false);
    assert!(!s.denoise_index_pending() && !s.prep_waits_for_denoise_index());
    assert_eq!(s.prep_retry_in_at(expired), None, "indexing clears the wake");
    assert!(s.prep_planning() && s.preview_build.is_none(), "the grid only plans a slice");
    assert_eq!(s.prep.markers, 0, "no synchronous marker pass, even with prior prepared views");
    for _ in 0..ids.len() {
        s.prep_tick(mode, None, false);
    }
    let resumed = s.preview_build.clone().expect("the grid launched the plan");
    assert!(wait_finished(&resumed));
    assert_eq!(resumed.skipped.load(Ordering::Relaxed), prepared.total, "the previously prepared photos are reused");
    assert!(all_built(&mut s, &ids));
    s.prep_tick(mode, None, false);
    assert!(!saved_unfinished(&root), "the completed queue clears the saved flag");
    drop(s);

    let mut s = reopen(&root);
    s.prep_tick(mode, None, false);
    assert!(s.preview_build.is_none() && !s.prep_planning(), "the completed library stays idle in the grid");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_empty_grid_clears_the_resume_flag_only_after_settling() {
    let (mut s, root, _) = library("prep-empty-grid", 4);
    let mode = crate::prep::Mode::Library;
    s.prep.unfinished = true;
    s.save_prefs().unwrap();
    s.prep.settle = Some(std::time::Duration::from_secs(3600));
    s.filter.text = "no matching photos".into();
    assert!(s.visible().is_empty());
    s.prep_tick(mode, None, false);
    assert!(saved_unfinished(&root), "a transient empty view preserves the interrupted pass");

    s.prep.not_before = Some(web_time::Instant::now());
    s.prep_tick(mode, None, false);
    assert!(!saved_unfinished(&root));
    assert!(s.prep.prepared.is_empty() && s.prep_retry_in().is_none());
    s.filter.text.clear();
    assert!(!s.visible().is_empty());
    s.prep_tick(mode, None, false);
    assert!(s.preview_build.is_none() && !s.prep_planning() && s.prep_retry_in().is_none());
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resuming_a_marked_view_without_marks_clears_the_saved_flag() {
    let (mut s, root, ids) = library("prep-restart-unmarked", 4);
    let mode = crate::prep::Mode::Library;
    s.execute("prefs.setBackgroundPrep", &json!({"library": true, "settings": {"library": {"scope": "marked"}}})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids_json(&ids), "rating": 3})).unwrap();
    let hold = crate::prep::TestHold::new();
    step_through(&mut s, &ids, mode);
    let build = s.preview_build.clone().expect("preparation started");
    s.execute("photo.rate", &json!({"ids": ids_json(&ids), "rating": 0})).unwrap();
    s.cancel_tasks_for_quit();
    drop(hold);
    assert!(wait_finished(&build));
    s.close_library().unwrap();
    assert!(saved_unfinished(&root));
    drop(s);

    let mut s = reopen(&root);
    s.prep_tick(mode, None, false);
    assert!(!saved_unfinished(&root), "an empty plan clears the resume flag");
    assert!(s.preview_build.is_none() && !s.prep_planning() && s.prep.prepared.is_empty());
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

fn same_build(s: &Session, b: &std::sync::Arc<crate::cmd::previews::PreviewBuild>) -> bool {
    s.preview_build.as_ref().is_some_and(|p| std::sync::Arc::ptr_eq(p, b))
}

/// Note 48: a library keeps its own background settings (a timelapse library prepares nothing),
/// saved with it; the app-wide ones apply elsewhere.
#[test]
fn a_library_can_keep_its_own_background_settings() {
    let (mut s, root, _ids) = library("own", 1);
    let r = s.execute("prefs.setBackgroundPrep", &json!({"library": true, "settings": {"culling": {"previews": false, "ahead": 0}}})).unwrap();
    assert_eq!(r["own"], true, "{r}");
    assert_eq!(r["settings"]["culling"]["ahead"], 0);
    assert_eq!(r["app"]["culling"]["ahead"], 5, "the app-wide ones are unchanged");
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    assert_eq!(s.prep_settings().culling.ahead, 0, "kept with the library");
    assert_eq!(s.prep_settings().ahead(crate::prep::Mode::Culling), 0);
    assert!(s.execute("prefs.setBackgroundPrep", &json!({"reset": true, "settings": {"culling": {"ahead": 3}}})).is_err());
    assert_eq!(s.prep_settings().culling.ahead, 0, "reset with valid settings keeps the library setting");
    assert!(s.execute("prefs.setBackgroundPrep", &json!({"reset": true, "settings": 3})).is_err());
    assert_eq!(s.prep_settings().culling.ahead, 0, "invalid reset keeps the library setting");
    s.execute("prefs.setBackgroundPrep", &json!({"reset": true})).unwrap();
    assert_eq!(s.prep_settings().culling.ahead, 5, "back to the app-wide settings");
    assert!(s.execute("prefs.setBackgroundPrep", &json!({"settings": 3})).is_err());
    let _ = std::fs::remove_dir_all(root);
}

/// `library` and `reset` that aren't true or false, and an unknown setting, are errors that
/// leave the app-wide and the library's own settings as they were.
#[test]
fn background_prep_flags_must_be_booleans() {
    let root = temp_dir("flags");
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"culling": {"ahead": 2}}})).unwrap();
    s.execute("prefs.setBackgroundPrep", &json!({"library": true, "settings": {"culling": {"ahead": 1}}})).unwrap();
    let before = s.execute("prefs.backgroundPrep", &json!({})).unwrap();
    for p in [
        json!({"library": "yes", "settings": {"culling": {"ahead": 4}}}),
        json!({"library": 1, "settings": {"culling": {"ahead": 4}}}),
        json!({"reset": "true"}),
        json!({"reset": 1}),
        json!({"settings": {"culling": {"ahead": 4}, "unknown": true}}),
        json!({"library": true, "settings": {"develop": {"ahead": 0, "unknown": true}}}),
    ] {
        assert!(s.execute("prefs.setBackgroundPrep", &p).is_err(), "{p}");
        let after = s.execute("prefs.backgroundPrep", &json!({})).unwrap();
        assert_eq!(after["app"], before["app"], "{p} keeps the app-wide settings");
        assert_eq!(after["library"], before["library"], "{p} keeps the library's own settings");
    }
    let _ = std::fs::remove_dir_all(root);
}

/// Resetting a library's settings with no library open is an error and leaves the app-wide
/// settings as they were.
#[test]
fn background_prep_reset_needs_an_open_library() {
    let mut s = Session::new();
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"culling": {"ahead": 2}}})).unwrap();
    assert!(s.execute("prefs.setBackgroundPrep", &json!({"reset": true})).is_err());
    let r = s.execute("prefs.backgroundPrep", &json!({})).unwrap();
    assert_eq!(r["app"]["culling"]["ahead"], 2, "{r}");
    assert_eq!(r["own"], false, "{r}");
}

/// Note 47: Build Previews with one photo open (selected) builds every photo in view, as its menu
/// item says ("Visible"); it built only the open photo, so culling after it found nothing built.
#[test]
fn build_previews_with_one_photo_open_builds_the_view() {
    let mut s = Session::with_demo();
    let n = s.visible_cloned().len();
    assert!(n > 2);
    let one = s.visible_cloned()[0];
    s.selection = crate::Selection::single(one);
    let r = s.execute("library.buildPreviews", &json!({"edge": 256, "wait": true})).unwrap();
    assert_eq!(r["total"], n, "{r}");
    let two: Vec<PhotoId> = s.visible_cloned().into_iter().take(2).collect();
    s.selection = crate::Selection { ids: two.clone(), active: two.first().copied() };
    let r = s.execute("library.buildPreviews", &json!({"edge": 256, "wait": true})).unwrap();
    assert_eq!(r["total"], 2, "a choice of photos is built alone {r}");
}

/// A view the loupe kept only in memory (its deferred disk write skipped when the writer fell behind) is not
/// counted as built: the build renders it and writes it to disk (CodeRabbit on #3077).
#[test]
fn a_preview_kept_only_in_memory_is_built_and_written() {
    let (mut s, root, ids) = library("memonly", 1);
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[0], Some(300));
    assert!(!jobs.is_empty());
    for j in &jobs {
        let img = std::sync::Arc::new(lightcraft_raster::Rgba8::new(300, 200));
        if let Some((cache, key)) = &j.view_cache {
            cache.put_memory(*key, img);
        } else if let Some((cache, key)) = &j.cache {
            cache.put_memory(*key, img);
        }
    }
    assert!(!crate::cmd::previews::already_built(&jobs), "a copy only in memory is not a built preview");
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    assert_eq!((r["skipped"].as_u64(), r["failed"].as_u64()), (Some(0), Some(0)), "{r}");
    let p = s.catalog.photo(ids[0]).unwrap().clone();
    let key = s.view_key(&p, true);
    assert!(s.media.rendered.disk().and_then(|d| d.dims(key)).is_some(), "the view preview is on disk");
    let _ = std::fs::remove_dir_all(root);
}

/// A view preview the cache folder can't take (full, or not writable) fails the photo instead of counting it
/// as built (CodeRabbit on #3077).
#[test]
fn a_preview_that_cannot_be_written_fails_the_build() {
    let (mut s, root, ids) = library("unwritable", 2);
    let dir = s.media.rendered.disk().expect("a library has a disk cache").dir().to_path_buf();
    let _ = std::fs::remove_dir_all(&dir);
    // a file where the cache folder goes: nothing can be written under it
    std::fs::write(&dir, b"not a folder").unwrap();
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    assert_eq!(r["failed"].as_u64(), Some(2), "{r}");
    let _ = std::fs::remove_file(&dir);
    let _ = std::fs::remove_dir_all(root);
}

/// A photo whose preview cache is discarded while it renders is not counted as built: its preview isn't kept
/// (CodeRabbit on #3077).
#[test]
fn a_preview_rendered_for_a_discarded_cache_fails_the_photo() {
    let (mut s, root, ids) = library("discarded", 1);
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[0], Some(300));
    s.execute("library.clearPreviews", &json!({})).unwrap();
    assert!(!crate::cmd::previews::run_photo(jobs, false), "nothing was kept: the photo is not built");
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[0], Some(300));
    assert!(crate::cmd::previews::run_photo(jobs, false), "built for the cache as it is now");
    let _ = std::fs::remove_dir_all(root);
}

/// A forced build renders a photo itself even when another build was rendering it and made its previews
/// (CodeRabbit on #3080): the other build's result is not taken as this one's.
#[test]
fn a_forced_build_renders_a_photo_another_build_was_rendering() {
    let (mut s, root, ids) = library("forced-shared", 1);
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "wait": true})).unwrap();
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[0], Some(300));
    let held = crate::cmd::previews::hold_building(ids[0].0, &jobs).expect("nobody renders it now");
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300, "force": true})).unwrap();
    let b = s.preview_build.clone().expect("the build");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(b.done.load(Ordering::Relaxed), 0, "not counted while the other build holds it");
    drop(held);
    assert!(wait_finished(&b));
    let counts =
        (b.done.load(Ordering::Relaxed), b.failed.load(Ordering::Relaxed), b.shared.load(Ordering::Relaxed), b.skipped.load(Ordering::Relaxed));
    assert_eq!(counts, (1, 0, 0, 0), "rendered here, not taken from the other build");
    let _ = std::fs::remove_dir_all(root);
}

/// A photo another build is rendering is not counted until that render is over: here the other build never
/// made its previews, so this build renders it (CodeRabbit on #3080).
#[test]
fn a_photo_another_build_is_rendering_is_counted_only_once_it_is_built() {
    let (mut s, root, ids) = library("shared", 1);
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[0], Some(300));
    let held = crate::cmd::previews::hold_building(ids[0].0, &jobs).expect("nobody renders it yet");
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "edge": 300})).unwrap();
    let b = s.preview_build.clone().expect("the build");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(b.done.load(Ordering::Relaxed), 0, "not counted while the other build holds it");
    drop(held);
    assert!(wait_finished(&b));
    assert_eq!((b.done.load(Ordering::Relaxed), b.failed.load(Ordering::Relaxed), b.shared.load(Ordering::Relaxed)), (1, 0, 0));
    let p = s.catalog.photo(ids[0]).unwrap().clone();
    let key = s.view_key(&p, true);
    assert!(s.media.rendered.disk().and_then(|d| d.dims(key)).is_some(), "rendered here, on disk");
    let _ = std::fs::remove_dir_all(root);
}

/// CodeRabbit on #3544: a library preparation setting that can't be saved is not kept, nor is
/// going back to the app-wide settings: the session stays as the command's error says.
#[test]
fn a_prep_setting_that_cant_be_saved_is_not_kept() {
    use crate::prep::PrepSettings;
    let (mut s, root, _) = library("prep-unsaved", 1);
    let mut own = PrepSettings::default();
    own.culling.ahead = 3;
    s.set_prep_settings(own, true).unwrap();
    // prefs.json can't be written: a folder stands in its place
    let prefs = root.join("lib").join("prefs.json");
    let _ = std::fs::remove_file(&prefs);
    std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
    let mut other = own;
    other.culling.ahead = 5;
    assert!(s.set_prep_settings(other, true).is_err());
    assert_eq!(s.prep_json()["library"], json!(own), "the setting that couldn't be saved is not kept");
    assert!(s.clear_library_prep().is_err());
    assert_eq!(s.prep_json()["library"], json!(own), "nor going back to the app-wide settings");
    let _ = std::fs::remove_dir_all(&root);
}

/// CodeRabbit on #3544: a build asked for with malformed ids fails without stopping the
/// background preparation that is running.
#[test]
fn a_bad_build_request_leaves_the_background_build_running() {
    let _hold = crate::prep::TestHold::new();
    let (mut s, root, ids) = library("prep-bad-ids", 3);
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "background": true})).unwrap();
    let b = s.preview_build.clone().expect("the background build");
    assert!(b.running());
    assert!(s.execute("library.buildPreviews", &json!({"ids": ["x"]})).is_err(), "ids that are not photo ids");
    assert!(!b.cancel.load(std::sync::atomic::Ordering::Relaxed), "the background build was not stopped");
    let _ = std::fs::remove_dir_all(&root);
}

/// CodeRabbit on #3577: smart previews asked for in the background with malformed ids fail without
/// stopping the background preparation either.
#[test]
fn a_bad_smart_preview_request_leaves_the_background_build_running() {
    let _hold = crate::prep::TestHold::new();
    let (mut s, root, ids) = library("prep-bad-smart-ids", 3);
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "background": true})).unwrap();
    let b = s.preview_build.clone().expect("the background build");
    assert!(b.running());
    assert!(s.execute("library.smartPreviews", &json!({"ids": ["x"], "background": true})).is_err(), "ids that are not photo ids");
    assert!(!b.cancel.load(std::sync::atomic::Ordering::Relaxed), "the background build was not stopped");
    // a smart-preview worker that can't start: the background build carries on, and stays the session's
    crate::cmd::previews::test_gate::fail_next_spawn();
    assert!(s.execute("library.smartPreviews", &json!({"ids": ids_json(&ids), "background": true})).is_err(), "the worker didn't start");
    assert!(!b.cancel.load(std::sync::atomic::Ordering::Relaxed), "the background build was not stopped");
    assert!(s.preview_build.as_ref().is_some_and(|now| std::sync::Arc::ptr_eq(now, &b)), "and is still the session's build");
    // (stopped and finished before its folder goes)
    b.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(_hold);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while b.running() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// CodeRabbit on #3544: a build asked for whose worker can't start fails without stopping or
/// replacing the background preparation that is running.
#[test]
fn a_build_that_cant_start_leaves_the_background_build_running() {
    let _hold = crate::prep::TestHold::new();
    let (mut s, root, ids) = library("prep-no-thread", 3);
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "background": true})).unwrap();
    let b = s.preview_build.clone().expect("the background build");
    assert!(b.running());
    crate::cmd::previews::test_gate::fail_next_spawn();
    assert!(s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids)})).is_err(), "the worker didn't start");
    assert!(!b.cancel.load(std::sync::atomic::Ordering::Relaxed), "the background build was not stopped");
    assert!(s.preview_build.as_ref().is_some_and(|now| std::sync::Arc::ptr_eq(now, &b)), "and is still the session's build");
    let _ = std::fs::remove_dir_all(&root);
}

/// CodeRabbit on #3080: a background build that can't start isn't tried again on every tick; the
/// view tries again once [`crate::prep::RETRY_AFTER`] has passed.
#[test]
fn a_build_that_cant_start_waits_before_trying_again() {
    let (mut s, root, ids) = library("prep-retry", 3);
    let mode = crate::prep::Mode::Library;
    s.prep.fail_starts = 1;
    for id in &ids {
        s.prep_tick(mode, Some(*id), false);
    }
    assert!(s.preview_build.is_none(), "the start failed");
    assert!(s.prep.retry_at.is_some());
    // the app is told when to look again (a frame is asked for then)
    assert!(s.prep_retry_in().is_some_and(|d| d <= crate::prep::RETRY_AFTER && d > crate::prep::RETRY_AFTER / 2));
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(s.preview_build.is_none(), "not tried again at once");
    // the wait is over: no more frames asked for it (CodeRabbit on #3077 / #3080)
    s.prep.retry_at = s.prep.retry_at.map(|(view, _)| (view, web_time::Instant::now()));
    assert_eq!(s.prep_retry_in(), None, "a deadline that has passed asks for no frame");
    s.prep_tick(mode, Some(ids[2]), false);
    let b = s.preview_build.clone().expect("tried again");
    assert!(b.background && s.prep.retry_at.is_none());
    b.cancel.store(true, Ordering::Relaxed);
    let _ = wait_finished(&b);
    let _ = std::fs::remove_dir_all(&root);
}

/// A background build that started but whose render workers could not (it ends with an error) is tried
/// again for its view after [`crate::prep::RETRY_AFTER`], not left alone until the view changes.
#[test]
fn a_build_whose_workers_could_not_start_is_tried_again() {
    let (mut s, root, ids) = library("prep-retry-pool", 3);
    let mode = crate::prep::Mode::Library;
    for id in &ids {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("started");
    assert!(wait_finished(&b), "the build ends");
    *b.error.lock().unwrap() = Some("could not start background preview workers (test)".into());
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(s.prep.retry_at.is_some(), "the view is tried again later");
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(s.preview_build.as_ref().is_some_and(|now| std::sync::Arc::ptr_eq(now, &b)), "not at once");
    s.prep.retry_at = s.prep.retry_at.map(|(view, _)| (view, web_time::Instant::now()));
    s.prep_tick(mode, Some(ids[2]), false);
    let next = s.preview_build.clone().expect("tried again");
    assert!(!std::sync::Arc::ptr_eq(&next, &b) && s.prep.retry_at.is_none());
    next.cancel.store(true, Ordering::Relaxed);
    let _ = wait_finished(&next);
    let _ = std::fs::remove_dir_all(&root);
}

/// A background build's photos are planned a slice at a time, a frame each ([`crate::cmd::previews::jobs_for`]
/// costs every photo a settings hash and a cache key: all of a big view in one frame froze the app for
/// seconds), and the build starts once every photo is planned.
#[test]
fn a_background_build_plans_a_slice_of_photos_a_frame() {
    let (mut s, root, ids) = library("prep-slices", 7);
    s.prep.slice = Some(2);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    s.prep_tick(mode, None, false);
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    assert_eq!(s.prep.planned, 2, "the first slice, not the view");
    assert!(s.preview_build.is_none() && s.prep_planning(), "still planning");
    let mut planned = s.prep.planned;
    for _ in 0..10 {
        s.prep_tick(mode, Some(ids[2]), false);
        assert!(s.prep.planned - planned <= 2, "a frame plans a slice at most");
        planned = s.prep.planned;
        if s.preview_build.is_some() {
            break;
        }
    }
    let b = s.preview_build.clone().expect("every photo planned: the build starts");
    assert_eq!((planned, b.total), (7, 7));
    assert!(!s.prep_planning(), "nothing left to plan");
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Steps through the first photos of a view in `mode` until its build's photos are being planned, a slice
/// (two photos) a frame.
fn start_planning(s: &mut Session, ids: &[PhotoId], mode: crate::prep::Mode) {
    s.prep.slice = Some(2);
    s.prep_tick(mode, None, false);
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    assert_eq!(s.prep.planned, 2, "the first slice, not the view");
    assert!(s.preview_build.is_none() && s.prep_planning(), "still planning");
}

#[test]
fn a_hidden_plan_waits_for_the_same_view_to_be_shown_again() {
    let (mut s, root, ids) = library("prep-hidden-plan", 5);
    let mode = crate::prep::Mode::Library;
    start_planning(&mut s, &ids, mode);
    let planned = s.prep.planned;

    for _ in 0..3 {
        s.defer_prep(mode);
        assert!(!s.prep_planning() && prep_rows(&s).is_empty());
    }
    assert_eq!(s.prep.planned, planned);
    s.prep_tick(mode, None, false);
    assert!(s.prep_planning() && s.prep.planned > planned, "restoring into the grid resumes the view");

    s.defer_prep(mode);
    let planned = s.prep.planned;
    s.filter.text = "p01".into();
    s.defer_prep(mode);
    s.prep_tick(mode, None, false);
    assert_eq!(s.prep.planned, planned, "the new view does not inherit the old view's preparation");
    assert!(s.preview_build.is_none() && prep_rows(&s).is_empty());
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn hiding_an_active_build_stops_it_and_honors_cancellation_while_it_drains() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let mode = crate::prep::Mode::Library;
    for cancel in [false, true] {
        let (mut s, root, ids) = library("prep-hidden-build", 4);
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, mode);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1), "a photo was admitted before hiding");
        s.defer_prep(mode);
        // The viewport can come back before the admitted photo returns.
        s.prep_tick(mode, None, false);
        assert!(build.deferred_for_visibility() && !build.cancel.load(Ordering::Relaxed));
        if cancel {
            s.execute("library.cancelPreviews", &json!({})).unwrap();
            assert!(build.cancel.load(Ordering::Relaxed));
        }
        s.defer_prep(mode);
        drop(gate);
        assert!(wait_finished(&build), "the worker exits without another preparation tick");
        assert!(build.done.load(Ordering::Relaxed) < build.total, "the hidden build stopped admitting photos");
        assert_eq!(build.json()["deferred"], !cancel, "only interrupted work can resume");

        s.defer_prep(mode);
        assert!(s.prep.prepared.is_empty(), "an interrupted build did not prepare the whole view");
        s.prep_tick(mode, None, false);
        if cancel {
            step_through(&mut s, &ids, mode);
            assert!(same_build(&s, &build), "a user-cancelled view stays stopped");
        } else {
            let resumed = s.preview_build.clone().expect("restoring to the grid resumes work");
            assert!(!same_build(&s, &build) && wait_finished(&resumed));
            assert!(all_built(&mut s, &ids));
        }
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn restoring_cancels_obsolete_work_in_a_draining_build() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let mode = crate::prep::Mode::Library;
    for (change_view, start_edge, restore_edge, user_stop) in
        [(false, 300, 500, false), (true, 300, 300, false), (false, 0, 0, false), (false, 300, 500, true)]
    {
        let (mut s, root, mut ids) = library("prep-hidden-obsolete", 4);
        s.prep.edge = start_edge;
        s.loupe_edge = 2048;
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, mode);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1), "an admitted photo keeps the worker draining");
        s.defer_prep(mode);
        if change_view {
            let id = ids.pop().unwrap();
            s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
        }
        s.prep.edge = restore_edge;
        s.loupe_edge = 3000;

        s.prep_tick(mode, None, false);
        assert!(build.cancel.load(Ordering::Relaxed), "restoring cancels the obsolete jobs");
        assert!(build.deferred_for_visibility() && same_build(&s, &build), "the old worker is still draining");
        if user_stop {
            let row = prep_rows(&s).pop().expect("the old worker's row");
            s.execute("activity.cancel", &json!({"id": row.id})).unwrap();
        }
        drop(gate);
        assert!(wait_finished(&build));
        assert_eq!(build.done.load(Ordering::Relaxed), 0, "the stopped worker skips its next render job");

        s.prep_tick(mode, None, false);
        if user_stop {
            step_through(&mut s, &ids, mode);
            assert!(same_build(&s, &build) && !s.prep_planning(), "the Activity stop survives size revalidation");
        } else {
            let resumed = s.preview_build.as_ref().filter(|b| !std::sync::Arc::ptr_eq(b, &build)).expect("the grid resumes with current jobs");
            assert!(wait_finished(resumed));
            assert_eq!(resumed.done.load(Ordering::Relaxed), ids.len());
            assert_eq!(resumed.failed.load(Ordering::Relaxed), 0);
            let photo = s.catalog.photo(ids[0]).unwrap().clone();
            let key = s.view_key(&photo, true);
            let (w, h) = s.media.rendered.disk().unwrap().dims(key).unwrap();
            assert_eq!(w.max(h), if restore_edge == 0 { 600 } else { restore_edge });
        }
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn disabling_preparation_restarts_the_settle_wait_unless_the_user_stopped_it() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let mode = crate::prep::Mode::Library;
    for (defer_first, cancel_before_settings, cancel_after_settings, settings) in [
        (false, false, false, json!({"previews": false})),
        (true, false, false, json!({"scope": "onScreen"})),
        (true, true, false, json!({"previews": false})),
        (false, false, true, json!({"previews": false})),
        (true, false, true, json!({"scope": "onScreen"})),
    ] {
        let (mut s, root, ids) = library("prep-hidden-disabled", 4);
        let original = s.prep_settings();
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, mode);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1), "an admitted photo keeps the build running");
        // An elapsed deadline from before the interruption must be discarded.
        s.prep.not_before = Some(web_time::Instant::now());
        s.prep.settle = Some(std::time::Duration::from_secs(3600));
        if defer_first {
            s.defer_prep(mode);
            assert!(build.deferred_for_visibility() && !build.cancel.load(Ordering::Relaxed));
        }
        if cancel_before_settings {
            s.execute("library.cancelPreviews", &json!({})).unwrap();
        }

        s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": settings}})).unwrap();
        if defer_first {
            s.prep_tick(mode, None, false);
        } else {
            s.defer_prep(mode);
        }
        assert!(build.cancel.load(Ordering::Relaxed), "the settings change cancels on the next tick");
        if cancel_after_settings {
            assert!(build.running(), "the settings-stopped build is still draining");
            s.execute("library.cancelPreviews", &json!({})).unwrap();
        }
        let user_stop = cancel_before_settings || cancel_after_settings;
        assert_eq!(saved_unfinished(&root), !user_stop);
        drop(gate);
        assert!(wait_finished(&build));
        s.prep_tick(mode, None, false);

        s.set_prep_settings(original, false).unwrap();
        s.prep_tick(mode, None, false);
        assert!(same_build(&s, &build) && !s.prep_planning(), "re-enabling in the grid never resumes immediately");
        if user_stop {
            step_through(&mut s, &ids, mode);
            assert!(same_build(&s, &build), "the user stop still holds after re-enabling");
        } else {
            assert!(s.prep_retry_in().is_some(), "re-enabling schedules a fresh settle wait");
            s.prep.not_before = Some(web_time::Instant::now());
            s.prep_tick(mode, None, false);
            let next = s.preview_build.as_ref().filter(|next| !std::sync::Arc::ptr_eq(next, &build)).expect("preparation restarts in the grid");
            assert!(wait_finished(next));
        }
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn activity_cancel_preserves_a_user_stop_after_settings_stop_preparation() {
    use crate::activity::Cancel;
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    enum Target {
        Build,
        All,
        Unrelated,
    }

    let mode = crate::prep::Mode::Library;
    for target in [Target::Build, Target::All, Target::Unrelated] {
        let (mut s, root, ids) = library("prep-disabled-activity-cancel", 4);
        let original = s.prep_settings();
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, mode);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1), "an admitted photo keeps the build running");
        let row = s.activity.list().into_iter().find(|row| row.kind == "previews").expect("the automatic build's row");
        let other = s.activity.start("previews", "Building Previews", Cancel::Yes);

        s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"previews": false}}})).unwrap();
        s.prep_tick(mode, None, false);
        assert!(build.cancel.load(Ordering::Relaxed) && build.running(), "settings stopped the build and it is still draining");

        if matches!(target, Target::Build) {
            s.execute("activity.cancel", &json!({"id": row.id})).unwrap();
        }
        s.set_prep_settings(original, false).unwrap();
        s.prep_tick(mode, Some(ids[0]), false);
        assert!(same_build(&s, &build) && build.running(), "preparation was re-enabled while the build was draining");
        match target {
            Target::Build => {}
            Target::All => {
                let result = s.execute("activity.cancel", &json!({"all": true})).unwrap();
                assert_eq!(result["cancelled"], 2);
            }
            Target::Unrelated => {
                s.execute("activity.cancel", &json!({"id": other.id()})).unwrap();
            }
        }
        assert_eq!(saved_unfinished(&root), matches!(target, Target::Unrelated), "the stop is saved while the worker is still draining");
        drop(other);
        drop(gate);
        assert!(wait_finished(&build));

        step_through(&mut s, &ids, mode);
        if matches!(target, Target::Unrelated) {
            let next = s.preview_build.as_ref().filter(|next| !std::sync::Arc::ptr_eq(next, &build)).expect("preparation restarts in the loupe");
            assert!(wait_finished(next));
        } else {
            assert!(same_build(&s, &build) && !s.prep_planning(), "the Activity stop still holds after re-enabling");
        }
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cancelling_an_explicit_build_leaves_settings_stopped_preparation_eligible() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let (mut s, root, ids) = library("prep-disabled-explicit-cancel", 4);
    let mode = crate::prep::Mode::Library;
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids_json(&ids[..3]), "rating": 3})).unwrap();
    let original = s.prep_settings();
    let auto_gate = ReleaseOnDrop(PreviewGate::new());
    test_gate::install(auto_gate.0.clone());
    step_through(&mut s, &ids, mode);
    let auto = s.preview_build.clone().expect("preparation started");
    assert!(auto_gate.0.wait_entered(1));
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"previews": false}}})).unwrap();
    s.defer_prep(mode);
    assert!(auto.cancel.load(Ordering::Relaxed));

    let explicit_gate = ReleaseOnDrop(PreviewGate::new());
    test_gate::install(explicit_gate.0.clone());
    s.execute("library.buildPreviews", &json!({"ids": [ids[3].0]})).unwrap();
    let explicit = s.preview_build.clone().expect("the requested build started");
    assert!(!same_build(&s, &auto) && explicit_gate.0.wait_entered(1));
    s.execute("library.cancelPreviews", &json!({})).unwrap();
    assert!(explicit.cancel.load(Ordering::Relaxed));
    drop(explicit_gate);
    drop(auto_gate);
    assert!(wait_finished(&auto) && wait_finished(&explicit));

    s.set_prep_settings(original, false).unwrap();
    step_through(&mut s, &ids, mode);
    let resumed = s.preview_build.as_ref().filter(|b| b.background).expect("automatic preparation is still eligible");
    assert!(wait_finished(resumed) && all_built(&mut s, &ids[..3]));
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn explicit_takeover_preserves_grid_resume_and_user_stops() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    enum Stop {
        None,
        BeforeTakeover,
        OldRow,
        AllRows,
        ReplacementRow,
        PreviewCommand,
    }

    let mode = crate::prep::Mode::Library;
    for (hide_first, stop) in [
        (false, Stop::None),
        (true, Stop::None),
        (false, Stop::BeforeTakeover),
        (true, Stop::BeforeTakeover),
        (true, Stop::OldRow),
        (false, Stop::AllRows),
        (true, Stop::ReplacementRow),
        (true, Stop::PreviewCommand),
    ] {
        let (mut s, root, ids) = library("prep-hidden-takeover", 4);
        s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids_json(&ids[..3]), "rating": 3})).unwrap();
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, mode);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1), "an admitted photo keeps the worker running through takeover");
        let old_row = prep_rows(&s).pop().expect("the automatic worker's row");

        let scan = if hide_first {
            s.defer_prep(mode);
            assert!(build.deferred_for_visibility() && !build.cancel.load(Ordering::Relaxed));
            None
        } else {
            let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
            s.prep_tick(mode, None, false);
            assert!(build.scan_hold_requested());
            Some(scan)
        };
        if matches!(stop, Stop::BeforeTakeover) {
            s.execute("library.cancelPreviews", &json!({})).unwrap();
            assert!(build.cancel.load(Ordering::Relaxed));
        }
        let explicit_gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(explicit_gate.0.clone());
        s.execute("library.buildPreviews", &json!({"ids": [ids[3].0], "edge": 256})).unwrap();
        let explicit = s.preview_build.clone().expect("the requested build started");
        assert!(!same_build(&s, &build) && !explicit.background);
        assert!(explicit_gate.0.wait_entered(1), "the replacement is running alongside the draining worker");
        assert!(build.cancel.load(Ordering::Relaxed), "takeover interrupts admitted renders");
        match stop {
            Stop::OldRow => {
                s.execute("activity.cancel", &json!({"id": old_row.id})).unwrap();
            }
            Stop::AllRows => {
                assert_eq!(s.execute("activity.cancel", &json!({"all": true})).unwrap()["cancelled"], 2);
            }
            Stop::ReplacementRow => {
                let row = prep_rows(&s).into_iter().find(|row| row.id != old_row.id).expect("the replacement worker's row");
                s.execute("activity.cancel", &json!({"id": row.id})).unwrap();
            }
            Stop::PreviewCommand => {
                s.execute("library.cancelPreviews", &json!({})).unwrap();
            }
            Stop::None | Stop::BeforeTakeover => {}
        }
        assert_eq!(explicit.cancel.load(Ordering::Relaxed), matches!(stop, Stop::AllRows | Stop::ReplacementRow | Stop::PreviewCommand));
        let automatic_stopped = matches!(stop, Stop::BeforeTakeover | Stop::OldRow | Stop::AllRows);
        assert_eq!(saved_unfinished(&root), !automatic_stopped);
        if !hide_first {
            s.defer_prep(mode);
            assert!(!build.deferred_for_visibility(), "hiding leaves a displaced build's stop in place");
        }

        drop(scan);
        drop(gate);
        drop(explicit_gate);
        assert!(wait_finished(&build) && wait_finished(&explicit));
        assert_eq!(build.done.load(Ordering::Relaxed), 0, "the displaced worker left its admitted photos unfinished");
        s.defer_prep(mode);
        s.prep_tick(mode, None, false);
        if automatic_stopped {
            step_through(&mut s, &ids, mode);
            assert!(same_build(&s, &explicit) && !s.prep_planning(), "stopping the automatic worker declines its view");
        } else {
            let resumed = s.preview_build.clone().filter(|b| b.background).expect("the grid resumes interrupted preparation");
            assert!(wait_finished(&resumed) && all_built(&mut s, &ids[..3]));
        }
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_explicit_background_build_keeps_running_while_hidden() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let (mut s, root, ids) = library("prep-hidden-explicit", 4);
    let gate = ReleaseOnDrop(PreviewGate::new());
    test_gate::install(gate.0.clone());
    s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids), "background": true})).unwrap();
    let build = s.preview_build.clone().expect("the explicit request started");
    assert!(gate.0.wait_entered(1), "the explicit build is running");
    s.defer_prep(crate::prep::Mode::Library);
    assert!(!build.deferred_for_visibility() && !build.cancel.load(Ordering::Relaxed));
    drop(gate);
    assert!(wait_finished(&build) && all_built(&mut s, &ids));
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// Ticks on (the user at the third photo) until the plan is done and the build starts.
fn finish_planning(s: &mut Session, ids: &[PhotoId], mode: crate::prep::Mode) -> std::sync::Arc<crate::cmd::previews::PreviewBuild> {
    for _ in 0..30 {
        s.prep_tick(mode, Some(ids[2]), false);
        if let Some(b) = &s.preview_build {
            return b.clone();
        }
    }
    panic!("the build never started");
}

/// Every photo's view and grid previews are there under the keys its settings make now.
fn all_built(s: &mut Session, ids: &[PhotoId]) -> bool {
    let edge = crate::cmd::previews::standard_edge(s);
    ids.iter().all(|id| crate::cmd::previews::already_built(&crate::cmd::previews::jobs_for(s, *id, Some(edge))))
}

/// CodeRabbit on #3936: a preview cache cleared between planning slices isn't saved into by the jobs of the slices
/// before (they would fail, and the photos not be built): the plan begins again against the cache as it is now.
#[test]
fn a_cache_cleared_while_planning_is_planned_again() {
    let (mut s, root, ids) = library("prep-plan-clear", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    s.execute("library.clearPreviews", &json!({})).unwrap();
    let b = finish_planning(&mut s, &ids, mode);
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.total, b.failed.load(Ordering::Relaxed)), (7, 0), "no photo is lost to the cache it was planned for");
    assert!(all_built(&mut s, &ids), "every photo is built into the cache as it is now");
    assert_eq!(s.prep.planned, 2 + 7, "the two photos planned before the clear are planned again");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Opens another library in `s` holding 7 photos of the same names as [`library`]'s (so the same photo ids, in the
/// same order): a view that looks like the one before. Its folder, and its photos by name.
fn open_other_library(s: &mut Session, tag: &str) -> (PathBuf, Vec<PhotoId>) {
    let other = temp_dir(tag);
    let paths: Vec<String> = (0..7)
        .map(|i| {
            let p = other.join("shoot").join(format!("p{i:02}.png"));
            png(&p, (i * 20 + 7) as u8);
            p.to_string_lossy().to_string()
        })
        .collect();
    s.open_library(other.join("lib"), false).unwrap();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    // (as the app's first frames do: the library's denoised pictures indexed, which the preparation waits for)
    s.denoise_pump(crate::denoise::Pace::Pause);
    let mut now: Vec<(String, PhotoId)> = s.catalog.photos().map(|p| (p.file_name.clone(), p.id)).collect();
    now.sort();
    (other, now.into_iter().map(|(_, id)| id).collect())
}

/// Steps through the first three photos of the view now shown (the build waits for three steps in a view).
fn step_through(s: &mut Session, ids: &[PhotoId], mode: crate::prep::Mode) {
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
}

/// CodeRabbit on #3936: another library that shows the same photo ids (and as many photos) is not the one whose
/// photos were being planned: the plan of the library before is dropped, not resumed against it.
#[test]
fn a_library_opened_while_planning_is_planned_afresh() {
    let (mut s, root, ids) = library("prep-plan-lib-a", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let (other, now) = open_other_library(&mut s, "prep-plan-lib-b");
    assert_eq!(now, ids, "the same photo ids, and as many photos: a view that looks the same");
    step_through(&mut s, &now, mode);
    let b = finish_planning(&mut s, &now, mode);
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.total, b.failed.load(Ordering::Relaxed)), (7, 0), "no photo is rendered for the library before");
    assert!(all_built(&mut s, &now), "every photo of the library now open is built");
    assert_eq!(s.prep.planned, 2 + 7);
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(&other).unwrap();
}

/// A library just opened (no op applied to its catalog yet: the catalog doesn't know what changed since its
/// revision) is planned through all its slices and its build starts, as it did before plans could be dropped.
#[test]
fn a_library_just_opened_is_planned_through_to_its_build() {
    let (s, root, _) = library("prep-plan-reopen", 7);
    drop(s);
    let mut s = reopen(&root);
    let ids = s.visible_cloned();
    assert_eq!(ids.len(), 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let b = finish_planning(&mut s, &ids, mode);
    assert_eq!(b.total, 7);
    assert_eq!(s.prep.planned, 7, "planned once, not again on every frame");
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn close_and_switch_save_a_build_that_finished_since_the_last_tick() {
    for (switch, replace) in [(false, false), (true, false), (true, true)] {
        let (mut s, root, ids) = library("prep-finished-handoff", 4);
        step_through(&mut s, &ids, crate::prep::Mode::Library);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(wait_finished(&build) && build.done.load(Ordering::Relaxed) == build.total);
        assert!(saved_unfinished(&root) && s.prep.prepared.is_empty(), "no tick has recorded completion");

        if replace {
            s.execute("library.buildPreviews", &json!({"ids": [ids[0].0], "wait": true})).unwrap();
            assert!(!same_build(&s, &build), "the manual build took the preview slot");
        }
        if switch {
            s.open_library(root.join("other"), false).unwrap();
        } else {
            s.close_library().unwrap();
        }
        assert!(!saved_unfinished(&root), "handoff records completion in the previous library");
        drop(s);

        let s = reopen(&root);
        assert!(!s.prep.prepared.is_empty(), "the prepared view is remembered on reopen");
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn quit_records_final_preview_progress_even_while_the_worker_is_draining() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let mode = crate::prep::Mode::Library;
    for (published, user_stop) in [(true, false), (false, false), (true, true)] {
        let (mut s, root, ids) = library("prep-last-progress", 4);
        s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
        s.execute("photo.rate", &json!({"ids": [ids[0].0], "rating": 3})).unwrap();
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, mode);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1));
        // Hold the worker open and simulate publication of the final count before it exits.
        if published {
            build.done.store(build.total, Ordering::Relaxed);
        }
        if user_stop {
            let row = prep_rows(&s).pop().expect("the automatic worker's row");
            s.activity.cancel(row.id).unwrap();
        }

        s.cancel_tasks_for_quit();
        assert!(build.running());
        assert_eq!(build.cancel.load(Ordering::Relaxed), !published || user_stop);
        assert_eq!(saved_unfinished(&root), !published);
        assert_eq!(s.prep.prepared.is_empty(), !published || user_stop);

        // If quit is abandoned, a last count published during cancellation still gets recorded.
        build.done.store(build.total, Ordering::Relaxed);
        build.cancel.store(true, Ordering::Relaxed);
        drop(gate);
        assert!(wait_finished(&build));
        s.defer_prep(mode);
        assert!(!saved_unfinished(&root));
        assert_eq!(s.prep.prepared.is_empty(), user_stop);
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn quit_interrupts_preparation_and_honors_a_row_stop_already_accepted() {
    use crate::activity::Cancel;
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let mode = crate::prep::Mode::Library;
    for user_stop in [false, true] {
        let (mut s, root, ids) = library("prep-quit", 4);
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, mode);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1));
        let row = prep_rows(&s).pop().expect("the automatic worker's row");
        let export = s.activity.start("export", "Exporting", Cancel::Yes);
        if user_stop {
            s.activity.cancel(row.id).unwrap();
        }
        assert!(saved_unfinished(&root), "the next session operation has yet to record any stop");

        s.cancel_tasks_for_quit();
        assert!(build.cancel.load(Ordering::Relaxed) && export.is_cancelled());
        assert!(s.activity.cancel(row.id).is_err(), "the draining row no longer accepts stops");
        s.defer_prep(mode);
        assert_eq!(saved_unfinished(&root), !user_stop);
        drop(gate);
        assert!(wait_finished(&build));
        s.defer_prep(mode);
        assert_eq!(saved_unfinished(&root), !user_stop, "a tick after the worker drains preserves the stop decision");

        // The user can abandon quit after a save prompt.
        s.prep_tick(mode, None, false);
        if user_stop {
            step_through(&mut s, &ids, mode);
            assert!(same_build(&s, &build) && !s.prep_planning());
        } else {
            let resumed = s.preview_build.as_ref().filter(|b| !std::sync::Arc::ptr_eq(b, &build)).expect("the grid resumes interrupted work");
            assert!(wait_finished(resumed));
        }
        drop(export);
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// CodeRabbit on #3936: opening another library that shows the same photo ids (and as many photos) stops the
/// background build of the library before, which renders for a cache that is gone, and prepares the new one.
#[test]
fn a_library_opened_while_its_build_runs_stops_it_and_prepares_the_new_one() {
    let (mut s, root, ids) = library("prep-run-a", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    step_through(&mut s, &ids, mode);
    let before = s.preview_build.clone().expect("the first library's build");
    let (other, now) = open_other_library(&mut s, "prep-run-b");
    assert_eq!(now, ids);
    let mut next = None;
    for k in 0..200 {
        s.prep_tick(mode, Some(now[k % 3]), false);
        if s.preview_build.as_ref().is_some_and(|p| !std::sync::Arc::ptr_eq(p, &before)) {
            next = s.preview_build.clone();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let next = next.expect("a build for the library now open");
    assert!(before.cancel.load(Ordering::Relaxed), "the first library's build was stopped");
    drop(hold);
    for b in [&before, &next] {
        assert!(wait_finished(b), "the builds end");
    }
    assert_eq!((next.total, next.failed.load(Ordering::Relaxed)), (7, 0));
    assert!(all_built(&mut s, &now), "every photo of the library now open is built");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(&other).unwrap();
}

/// A row stop accepted before a switch is saved to the old library while its worker drains.
/// The next library can still prepare its view even when its photo IDs match.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_library_opened_after_a_stopped_build_is_prepared() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let (mut s, root, ids) = library("prep-declined-a", 7);
    let mode = crate::prep::Mode::Library;
    let gate = ReleaseOnDrop(PreviewGate::new());
    test_gate::install(gate.0.clone());
    step_through(&mut s, &ids, mode);
    let stopped = s.preview_build.clone().expect("the first library's build");
    assert!(gate.0.wait_entered(1));
    let row = prep_rows(&s).pop().expect("the automatic worker's row");
    s.execute("activity.cancel", &json!({"id": row.id})).unwrap();
    assert!(stopped.running() && !saved_unfinished(&root));
    let (other, now) = open_other_library(&mut s, "prep-declined-b");
    assert_eq!(now, ids);
    assert!(!saved_unfinished(&root), "switching libraries keeps the stop in the previous library");
    drop(gate);
    assert!(wait_finished(&stopped));
    step_through(&mut s, &now, mode);
    let next = finish_planning(&mut s, &now, mode);
    assert!(!std::sync::Arc::ptr_eq(&next, &stopped), "a build for the library now open");
    assert!(wait_finished(&next), "the build ends");
    assert_eq!((next.total, next.failed.load(Ordering::Relaxed)), (7, 0));
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(&other).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_failed_stop_save_still_allows_close_and_switch() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};
    use crate::library::LibraryWarningKind;

    for (switch, recover, command, all) in [
        (false, false, "library.cancelPreviews", false),
        (false, true, "activity.cancel", false),
        (true, false, "activity.cancel", true),
        (true, true, "activity.cancel", false),
    ] {
        let (mut s, root, ids) = library("prep-stop-save-retry", 4);
        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        step_through(&mut s, &ids, crate::prep::Mode::Library);
        let build = s.preview_build.clone().expect("preparation started");
        assert!(gate.0.wait_entered(1));
        let row = prep_rows(&s).pop().expect("the automatic worker's row");
        assert!(saved_unfinished(&root));
        let _ = s.take_library_notices();

        let prefs = root.join("lib/prefs.json");
        let backup = prefs.with_extension("bak");
        std::fs::rename(&prefs, &backup).unwrap();
        std::fs::create_dir_all(prefs.join("in-the-way")).unwrap();
        let export = s.activity.start("export", "Exporting", crate::activity::Cancel::Yes);
        let unrelated = s.execute("activity.cancel", &json!({"id": export.id()})).unwrap();
        assert!(unrelated.get("warnings").is_none() && s.prep.unfinished, "an unrelated stop leaves preparation alone");
        assert!(s.take_library_notices().is_empty());
        drop(export);
        let prefs_error = !switch && recover;
        if prefs_error {
            s.save_prefs().unwrap_err();
        }
        let params = if command == "library.cancelPreviews" {
            json!({})
        } else if all {
            json!({"all": true})
        } else {
            json!({"id": row.id})
        };
        let stopped = s.execute(command, &params).unwrap();
        assert!(build.cancel.load(Ordering::Relaxed), "the worker received the stop");
        assert_eq!(stopped["warnings"], json!([crate::prep::PREP_STOP_WARNING]));
        let check_warning = |s: &mut Session| {
            let notices = s.take_library_notices();
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].kind, LibraryWarningKind::SettingsNotSaved);
            assert_eq!(notices[0].text, crate::prep::PREP_STOP_WARNING);
        };
        if !switch {
            check_warning(&mut s);
        }
        let repeated = s.execute("library.cancelPreviews", &json!({})).unwrap();
        assert!(repeated.get("warnings").is_none(), "a pending retry does not warn again");
        assert!(!s.prep.unfinished);
        if prefs_error {
            assert!(s.unsaved().is_some(), "stopping the worker preserves an earlier preferences error");
            assert!(matches!(s.close_library(), Err(crate::EngineError::NotSaved(_))));
        } else {
            assert_eq!(s.unsaved(), None);
        }
        if recover {
            std::fs::remove_dir_all(&prefs).unwrap();
            std::fs::rename(backup, prefs).unwrap();
        }

        if switch {
            s.open_library(root.join("other"), false).unwrap();
        } else {
            s.close_library().unwrap();
        }
        if switch && !recover {
            check_warning(&mut s);
        }
        assert!(s.take_library_notices().is_empty(), "the stop warning is delivered only once");
        assert!(s.prep.unfinished_save_at.is_none());
        if recover {
            assert!(!saved_unfinished(&root), "handoff retried saving the stop");
        }
        assert!(build.running());
        assert!(s.activity.cancel(row.id).is_err(), "the draining row can no longer accept stops");
        drop(gate);
        assert!(wait_finished(&build));
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// CodeRabbit on #3936: `library.cancelPreviews` while the photos are still being planned (no build runs yet) ends
/// the plan, and its view is not planned again; another view is.
#[test]
fn cancelling_previews_while_planning_ends_the_plan() {
    let (mut s, root, ids) = library("prep-plan-cancel", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    s.execute("library.cancelPreviews", &json!({})).unwrap();
    assert!(!s.prep_planning(), "nothing left to plan");
    for _ in 0..30 {
        s.prep_tick(mode, Some(ids[2]), false);
    }
    assert!(s.preview_build.is_none(), "no build for the view that was stopped");
    assert_eq!(s.prep.planned, 2, "and no planning of it");
    // another view is prepared, once the user has stepped through a few of its photos
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: ids[6] }).unwrap();
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = finish_planning(&mut s, &ids, mode);
    assert_eq!(b.total, 6);
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// CodeRabbit on #3936: a photo edited after its slice was planned is planned again, so its build renders (and keys)
/// it as it is now; a rating changes nothing a render is made from, and the plan goes on.
#[test]
fn an_edit_while_planning_plans_the_photos_again_but_a_rating_does_not() {
    let (mut s, root, ids) = library("prep-plan-edit", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    // (the view's first photo is planned in the first slice: whichever order the view shows them in)
    let planned_first = s.visible_cloned()[0];
    s.execute("photo.rate", &json!({"ids": [planned_first.0], "rating": 3})).unwrap();
    s.prep_tick(mode, Some(ids[2]), false);
    assert_eq!(s.prep.planned, 4, "a rating: the plan went on with the next slice");
    s.selection = crate::Selection::single(planned_first);
    let before = s.catalog.photo(planned_first).unwrap().develop.hash64();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    assert_ne!(s.catalog.photo(planned_first).unwrap().develop.hash64(), before, "the photo was edited");
    let b = finish_planning(&mut s, &ids, mode);
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.total, b.failed.load(Ordering::Relaxed)), (7, 0));
    assert!(all_built(&mut s, &ids), "the edited photo is built as it is now");
    assert_eq!(s.prep.planned, 4 + 7, "the edit began the plan again");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// An edit to a photo the plan has not reached yet leaves the plan going (it plans the photo as it is when its turn
/// comes); a steady stream of edits to such photos no longer starts the plan from the first photo each time.
#[test]
fn an_edit_to_a_photo_not_yet_planned_does_not_restart_the_plan() {
    let (mut s, root, ids) = library("prep-plan-edit-ahead", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    assert_eq!(s.prep.planned, 2, "the first slice");
    let ahead = s.visible_cloned()[6];
    s.selection = crate::Selection::single(ahead);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    s.prep_tick(mode, Some(ids[2]), false);
    assert_eq!(s.prep.planned, 4, "the plan went on with the next slice, not from the first photo");
    let b = finish_planning(&mut s, &ids, mode);
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.total, b.failed.load(Ordering::Relaxed)), (7, 0));
    assert!(all_built(&mut s, &ids), "the edited photo is built as it is now");
    assert_eq!(s.prep.planned, 7, "each photo planned once");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// A view's prepared marker goes over every photo of the view in one frame: it is worked out only when a view
/// prepared at this size is remembered, and once per view, so an edit while the photos are planned (a slider dragged
/// edits on every frame) begins the plan again without going over the view again. The marker the build records is
/// worked out as the photos are planned, and opening the library again finds the view prepared by it.
#[test]
fn a_plan_begun_again_does_not_go_over_the_whole_view_again() {
    let (mut s, root, ids) = library("prep-plan-marker", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    assert_eq!(s.prep.markers, 0, "no view remembered as prepared: none could match, and the view isn't gone over");
    // another view prepared at this size: this one could be it, and is looked for once
    let edge = crate::cmd::previews::standard_edge(&s);
    s.prep.remember(crate::prep::Prepared { view: 1, edge });
    let planned_first = s.visible_cloned()[0];
    s.selection = crate::Selection::single(planned_first);
    for (k, value) in [0.25, 0.5, 0.75].into_iter().enumerate() {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": value})).unwrap();
        s.prep_tick(mode, Some(ids[2]), false);
        assert_eq!(s.prep.planned, 2 + 2 * (k + 1), "the edit began the plan again");
        assert_eq!(s.prep.markers, 1, "the view was gone over once, not again on each new plan");
    }
    let b = finish_planning(&mut s, &ids, mode);
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.total, b.failed.load(Ordering::Relaxed)), (7, 0));
    // (seen finished: the view is remembered as prepared)
    s.prep_tick(mode, Some(ids[2]), false);
    assert_eq!(s.prep.prepared.len(), 2, "remembered beside the other view");
    drop(s);

    // opened again: the marker the plan worked out is the view's, so nothing starts
    let mut s = reopen(&root);
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    assert_eq!(s.prep.markers, 1);
    assert!(s.preview_build.is_none() && !s.prep_planning(), "a prepared view starts no build");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// CodeRabbit on #3936: no preview job reads a photo's analysis (focus and exposure scores, kept by assisted culling
/// in the background), so one stored while the photos are being planned doesn't begin the plan again.
#[test]
fn an_analysis_stored_while_planning_does_not_begin_the_plan_again() {
    let (mut s, root, ids) = library("prep-plan-analysis", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let planned_first = s.visible_cloned()[0];
    s.catalog.apply(lightcraft_catalog::Op::SetAnalysis { id: planned_first, analysis: Some(lightcraft_catalog::Analysis::default()) }).unwrap();
    let b = finish_planning(&mut s, &ids, mode);
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.total, b.failed.load(Ordering::Relaxed)), (7, 0));
    assert_eq!(s.prep.planned, 7, "each photo planned once: the plan went on");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// CodeRabbit on #3936: a flood of changes that touch nothing a render is made from (more than the catalog remembers
/// photo by photo, over the ticks of one plan) doesn't begin the plan again: each tick looks only at what changed
/// since the tick before.
#[test]
fn many_unrelated_changes_over_a_plan_do_not_begin_it_again() {
    let (mut s, root, ids) = library("prep-plan-flood", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let rate = |s: &mut Session, n: usize| {
        for k in 0..n {
            s.catalog.apply(lightcraft_catalog::Op::SetRating { id: ids[k % ids.len()], rating: (k % 5) as u8 }).unwrap();
        }
    };
    let mut started = None;
    for _ in 0..30 {
        // (more than 8,192 over the plan, far fewer than that between two ticks)
        rate(&mut s, 3000);
        s.prep_tick(mode, Some(ids[2]), false);
        if let Some(b) = &s.preview_build {
            started = Some(b.clone());
            break;
        }
    }
    let b = started.expect("the build started");
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.total, b.failed.load(Ordering::Relaxed)), (7, 0));
    assert_eq!(s.prep.planned, 7, "each photo planned once: the plan went on");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// The rows the background preparation has in the activity stack.
fn prep_rows(s: &Session) -> Vec<crate::activity::TaskInfo> {
    s.activity.list().into_iter().filter(|t| t.kind == "previews").collect()
}

/// @eliets2 on #3936: a big view takes seconds to plan, and nothing showed that the preparation was under way: its
/// row is there from the plan's start, with no count (the amount of work isn't known yet), and ends with the plan.
#[test]
fn the_row_shows_while_the_photos_are_planned() {
    let (mut s, root, ids) = library("prep-plan-row", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let rows = prep_rows(&s);
    assert_eq!(rows.len(), 1, "one row while the photos are planned: {rows:?}");
    assert_eq!(rows[0].label, "Preparing photos in the background");
    assert_eq!((rows[0].done, rows[0].total), (0, 0), "no count while planning");
    assert!(rows[0].cancellable, "it has its ✕");
    assert!(s.preview_build.is_none(), "no build yet");
    // (another view is shown: the plan ends with its row, the view shown now is planned again after three steps)
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: ids[6] }).unwrap();
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(!s.prep_planning() && prep_rows(&s).is_empty(), "the plan's row ends with it: {:?}", prep_rows(&s));
    drop(hold);
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// The row of the plan is the row of the build that follows it: one row from the plan's start to the build's end, and
/// it counts from the build's start.
#[test]
fn the_row_of_a_plan_is_the_row_of_its_build() {
    let (mut s, root, ids) = library("prep-plan-row-build", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let planning = prep_rows(&s);
    assert_eq!(planning.len(), 1, "one row while the photos are planned: {planning:?}");
    let b = finish_planning(&mut s, &ids, mode);
    let building = prep_rows(&s);
    assert_eq!(building.len(), 1, "still one row once the build runs: {building:?}");
    assert_eq!(building[0].id, planning[0].id, "the plan's row carries on");
    assert_eq!(building[0].total, 7, "counting from the build's start");
    drop(hold);
    assert!(wait_finished(&b), "the build ends");
    for _ in 0..500 {
        if prep_rows(&s).is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(prep_rows(&s).is_empty(), "the row goes with the build");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// The ✕ of the plan's row ends the plan, and no build starts: that view isn't planned again (another one is), as when
/// the build is stopped from its row.
#[test]
fn stopping_the_row_while_planning_ends_the_plan() {
    let (mut s, root, ids) = library("prep-plan-row-stop", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let row = prep_rows(&s).pop().expect("the plan's row");
    s.activity.cancel(row.id).expect("the row can be stopped");
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(!s.prep_planning(), "nothing left to plan");
    assert!(prep_rows(&s).is_empty(), "the row is gone");
    for _ in 0..30 {
        s.prep_tick(mode, Some(ids[2]), false);
    }
    assert!(s.preview_build.is_none(), "no build for the view that was stopped");
    assert_eq!(s.prep.planned, 2, "and no planning of it");
    // another view is prepared, once the user has stepped through a few of its photos
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: ids[6] }).unwrap();
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = finish_planning(&mut s, &ids, mode);
    assert_eq!(b.total, 6);
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// @vangel76 on #3936: back in the grid while the photos are planned, the plan stopped where it was and its row stayed,
/// a preparation that looked stuck for as long as the user stayed there. The plan carries on in the grid, as a build
/// that runs does, and its build starts (in the same row).
#[test]
fn a_plan_left_for_the_grid_carries_on_to_its_build() {
    let (mut s, root, ids) = library("prep-plan-grid", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    let row = prep_rows(&s).pop().expect("the plan's row");
    let mut planned = s.prep.planned;
    for _ in 0..30 {
        // (the grid: no photo in the loupe)
        s.prep_tick(mode, None, false);
        if s.preview_build.is_some() {
            break;
        }
        assert!(s.prep.planned > planned, "each grid frame plans more photos");
        assert!(s.prep_planning(), "and asks for the next frame");
        planned = s.prep.planned;
    }
    let b = s.preview_build.clone().expect("every photo planned in the grid: the build starts");
    assert_eq!(b.total, 7);
    let rows = prep_rows(&s);
    assert_eq!(rows.len(), 1, "one row: {rows:?}");
    assert_eq!(rows[0].id, row.id, "the plan's row carries on as the build's");
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// CodeRabbit on #3936: a plan that ends in the grid with a build that can't start is tried again there once the wait
/// is over, for the view it was of, instead of waiting for the loupe; a view that changed meanwhile is not started.
#[test]
fn a_build_that_cant_start_from_the_grid_is_tried_again_there() {
    let (mut s, root, ids) = library("prep-plan-grid-retry", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    s.prep.fail_starts = 1;
    for _ in 0..30 {
        s.prep_tick(mode, None, false);
        if s.prep.retry_at.is_some() {
            break;
        }
    }
    assert!(s.preview_build.is_none() && s.prep.retry_at.is_some(), "the start failed in the grid");
    s.prep_tick(mode, None, false);
    assert!(s.preview_build.is_none() && !s.prep_planning(), "not tried again at once");
    s.prep.retry_at = s.prep.retry_at.map(|(view, _)| (view, web_time::Instant::now()));
    for _ in 0..30 {
        s.prep_tick(mode, None, false);
        if s.preview_build.is_some() {
            break;
        }
    }
    let b = s.preview_build.clone().expect("tried again in the grid once the wait is over");
    assert!(b.background && b.total == 7 && s.prep.retry_at.is_none());
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// The retry of a failed start in the grid is for its own view: once the view changes, the grid starts nothing.
#[test]
fn a_retry_due_in_the_grid_does_not_start_another_view() {
    let (mut s, root, ids) = library("prep-plan-grid-retry-view", 7);
    let mode = crate::prep::Mode::Library;
    let _hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    s.prep.fail_starts = 1;
    for _ in 0..30 {
        s.prep_tick(mode, None, false);
        if s.prep.retry_at.is_some() {
            break;
        }
    }
    assert!(s.prep.retry_at.is_some(), "the start failed in the grid");
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: ids[6] }).unwrap();
    s.prep.retry_at = s.prep.retry_at.map(|(view, _)| (view, web_time::Instant::now()));
    s.prep_tick(mode, None, false);
    assert!(s.preview_build.is_none() && !s.prep_planning(), "no plan from the grid for another view");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// #5905: a window resize within one preview size keeps the slices already planned.
#[test]
fn a_resize_during_planning_keeps_jobs_that_still_fit() {
    let (mut s, root, ids) = library("prep-slice-resize", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    s.loupe_edge = 3750;
    start_planning(&mut s, &ids, mode);
    s.loupe_edge = 3840;
    let b = finish_planning(&mut s, &ids, mode);
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b));
    assert_eq!(s.prep.planned, ids.len(), "no slice planned twice");
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_finished_automatic_build_covers_growth_only_when_the_cached_views_fit() {
    // (2975 is within the tolerance of the 3000 request, but not of 3025)
    for (cached_edge, growth) in [(None, 3060), (Some(3008), 3060), (Some(3048), 3100), (Some(2975), 3025)] {
        let cached = cached_edge.is_some();
        // Every source must be wider than the step: a source-size cap also limits the marker.
        let root = temp_dir(&format!("prep-coverage-{growth}-{cached}"));
        std::fs::create_dir_all(root.join("shoot")).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(root.join("lib"), false).unwrap();
        let ids = [120, 121, 122].map(|seed| import_wide(&mut s, &root, seed));
        s.denoise_pump(crate::denoise::Pace::Pause);
        if let Some(edge) = cached_edge {
            let result = s.execute("library.buildPreviews", &json!({"edge": edge, "ids": [ids[0].0], "wait": true})).unwrap();
            assert_eq!(result["failed"], 0);
        }
        s.note_loupe_edge(3000);
        s.prep.edge = s.loupe_edge;
        s.prep.round_up = true;
        let build = prepare_view(&mut s, &ids);
        assert_eq!(build.failed.load(Ordering::Relaxed), 0);
        let covered = s.prep.prepared[0].edge;
        let markers = s.prep.markers;
        s.note_loupe_edge(growth);
        s.prep.edge = s.loupe_edge;
        assert_eq!(covered >= s.loupe_edge, !cached, "the smallest reused view limits coverage");
        step_through(&mut s, &ids, crate::prep::Mode::Library);
        if cached {
            let larger = prepare_view(&mut s, &ids);
            assert!(!same_build(&s, &build) && larger.skipped.load(Ordering::Relaxed) < larger.total, "replace the undersized hit");
        } else {
            assert!(same_build(&s, &build) && !s.prep_planning(), "the entire view is ready");
            assert_eq!(s.prep.markers, markers, "no new scan of the finished view");
        }
        drop(s);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_resize_within_one_automatic_step_keeps_the_running_build() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let (mut s, root, ids) = library("prep-running-resize", 6);
    let mode = crate::prep::Mode::Library;
    s.note_loupe_edge(3750);
    s.prep.edge = s.loupe_edge;
    s.prep.round_up = true;
    let gate = ReleaseOnDrop(PreviewGate::new());
    test_gate::install(gate.0.clone());
    step_through(&mut s, &ids, mode);
    let build = s.preview_build.clone().expect("preparation started");
    assert!(gate.0.wait_entered(1), "an admitted photo keeps the build running");

    s.note_loupe_edge(3840);
    s.prep.edge = s.loupe_edge;
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(same_build(&s, &build) && !build.cancel.load(Ordering::Relaxed), "both loupe sizes use the same render step");

    s.note_loupe_edge(crate::cmd::previews::preview_step(s.loupe_edge) + 100);
    s.prep.edge = s.loupe_edge;
    s.prep_tick(mode, Some(ids[2]), false);
    assert!(build.cancel.load(Ordering::Relaxed), "the larger render step needs a new build");
    drop(gate);
    assert!(wait_finished(&build));
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// CodeRabbit on #3936: the loupe's size changes while the photos are planned (the standard edge grows from 2048 to
/// 3000): the plan's jobs are of the old edge, so it is planned again at the new one, and the build it starts makes
/// previews as big as the loupe now asks for. (The photos here are smaller than either edge, so the plan's edge is
/// what shows it.)
#[test]
fn a_loupe_size_change_while_planning_plans_at_the_new_edge() {
    let (mut s, root, ids) = library("prep-plan-edge", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    s.loupe_edge = 3000;
    assert_ne!(crate::cmd::previews::standard_edge(&s), crate::cmd::previews::STANDARD_EDGE);
    s.prep_tick(mode, Some(ids[2]), false);
    assert_eq!(s.prep.plan_edge(), Some(crate::cmd::previews::standard_edge(&s)), "planned again at the new edge");
    let b = finish_planning(&mut s, &ids, mode);
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// A plan whose view changes while the grid is shown ends there, with its row, instead of waiting for the loupe.
#[test]
fn a_view_changed_in_the_grid_ends_the_plan_and_its_row() {
    let (mut s, root, ids) = library("prep-plan-grid-view", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    start_planning(&mut s, &ids, mode);
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: ids[6] }).unwrap();
    s.prep_tick(mode, None, false);
    assert!(!s.prep_planning(), "nothing left to plan");
    assert!(prep_rows(&s).is_empty(), "the plan's row ends with it: {:?}", prep_rows(&s));
    assert!(s.preview_build.is_none(), "no build from the grid for a view not stepped through");
    drop(hold);
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Independent review of #3936: a build asked for with `queue` waits behind the one that runs. When that one ends,
/// the preparation's tick (before the app starts what waits) must not begin a plan: its row holds the previews lane,
/// so the waiting build would wait for the whole plan, which is then refused for the line anyway. The plan gives
/// way to the line, and the waiting build starts as soon as the lane is free.
#[test]
fn a_build_waiting_in_line_starts_before_the_preparation_plans() {
    let (mut s, root, ids) = library("prep-plan-queue", 7);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    s.prep.slice = Some(2);
    // a build that runs, its row holding the lane
    let first = std::sync::Arc::new(crate::cmd::previews::PreviewBuild::default());
    s.preview_build = Some(first.clone());
    let row = s.activity.start("previews", "Building previews", crate::activity::Cancel::Yes);
    let r = s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids[..2]), "edge": 256, "queue": true})).unwrap();
    assert!(r["queued"].as_u64().is_some(), "it waits behind the running build: {r}");
    // the build ends (finished first, then its row goes), and the user steps through the loupe
    first.finished.store(true, Ordering::Release);
    drop(row);
    s.prep_tick(mode, None, false);
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    let running: Vec<_> = prep_rows(&s).into_iter().filter(|t| !t.waiting).collect();
    assert!(!s.prep_planning() && running.is_empty(), "no plan holds the lane: {running:?}");
    // what waits starts (the app does this later in the same frame)
    s.start_waiting();
    assert!(!s.activity.lane_waiting(crate::activity::Lane::Previews), "nothing waits any more");
    let b = s.preview_build.clone().expect("a build");
    assert!(!std::sync::Arc::ptr_eq(&b, &first) && !b.background, "the build that waited is the one that started");
    drop(hold);
    assert!(wait_finished(&b), "it ends");
    assert_eq!(b.total, 2, "the photos it was asked for");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// A tick with the loupe open over a view that did not change neither copies the visible list nor
/// hashes it again: a frame asks every time, and a view of millions made every frame cost seconds.
#[test]
fn a_tick_over_an_unchanged_view_neither_copies_nor_hashes_it() {
    let (mut s, root, ids) = library("prep-signature", 4);
    let mode = crate::prep::Mode::Library;
    let copies = s.visible_copies();
    let hold = crate::prep::TestHold::new();
    for id in &ids[..3] {
        s.prep_tick(mode, Some(*id), false);
    }
    let b = s.preview_build.clone().expect("the view is prepared");
    assert_eq!(s.prep.signatures, 1, "the view is hashed once");
    for k in 0..20 {
        s.prep_tick(mode, Some(ids[k % 3]), false);
    }
    assert_eq!((s.prep.signatures, s.visible_copies() - copies), (1, 0), "20 more frames: the same view is not hashed or copied again");
    // an edit that leaves the same photos in view is one more look at it, and no other view
    s.execute("photo.rate", &json!({"ids": [ids[1].0], "rating": 3})).unwrap();
    s.prep_tick(mode, Some(ids[2]), false);
    assert_eq!(s.prep.signatures, 2);
    assert!(!b.cancel.load(Ordering::Relaxed), "the same view: its build goes on");
    drop(hold);
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "a cancelled build stops");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #5466: while the face scan has photos left (its row in the activity stack), the background preparation, which
/// develops every photo of the view too, plans and builds nothing beside it: a plan under way is given up, and no row
/// sits there without moving. Once the scan is done the view is prepared, though the user is back in the grid by then
/// and edited a photo meanwhile.
#[test]
fn the_background_preparation_waits_for_the_face_scan_then_prepares_the_view() {
    let (mut s, root, ids) = library("prep-faces", 4);
    let mode = crate::prep::Mode::Library;
    start_planning(&mut s, &ids, mode);
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    let planned = s.prep.planned;
    for _ in 0..5 {
        s.prep_tick(mode, Some(ids[2]), false);
    }
    let preparing = s.activity.list().iter().any(|t| t.label == "Preparing photos in the background");
    assert!(s.preview_build.is_none() && !preparing, "nothing is planned or built while faces are being found");
    assert!(!s.prep_planning(), "and no frames are asked for to plan it");
    // back in the grid, edits, and then the scan ends
    let signatures = s.prep.signatures;
    s.prep_tick(mode, None, false);
    s.execute("photo.rate", &json!({"ids": [ids[1].0], "rating": 3})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    for _ in 0..5 {
        s.prep_tick(mode, None, false);
    }
    assert_eq!(s.prep.planned, planned, "no photo was planned during the scan");
    assert_eq!(s.prep.signatures, signatures, "the grid doesn't look at the view during the scan");
    drop(scan);
    let mut built = None;
    for _ in 0..30 {
        s.prep_tick(mode, None, false);
        if let Some(b) = &s.preview_build {
            built = Some(b.clone());
            break;
        }
    }
    let b = built.expect("the view is prepared once the scan is done");
    assert!(wait_finished(&b), "the build ends");
    assert_eq!((b.done.load(Ordering::Relaxed), b.failed.load(Ordering::Relaxed)), (4, 0));
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// A rating can change the marked view on the tick a scan interrupts planning, or after the
/// loupe has requested preparation during a scan. Both cases should resume in the grid.
#[test]
fn preparation_after_a_face_scan_uses_the_current_marked_view() {
    let mode = crate::prep::Mode::Library;
    for interrupted in [true, false] {
        let (mut s, root, ids) = library("prep-faces-marked", 5);
        s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids_json(&ids[..3]), "rating": 3})).unwrap();
        if interrupted {
            start_planning(&mut s, &ids, mode);
        }
        let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
        if !interrupted {
            step_through(&mut s, &ids, mode);
        }
        s.execute("photo.rate", &json!({"ids": [ids[3].0], "rating": 3})).unwrap();
        s.prep_tick(mode, None, false);
        assert!(s.preview_build.is_none() && !s.prep_planning() && prep_rows(&s).is_empty());
        drop(scan);

        for _ in 0..30 {
            s.prep_tick(mode, None, false);
            if s.preview_build.is_some() {
                break;
            }
        }
        let b = s.preview_build.clone().expect("the grid resumes preparation after the scan");
        assert!(wait_finished(&b));
        assert_eq!(b.total, 4, "only the currently marked photos are prepared");
        assert!(all_built(&mut s, &ids[..4]));
        drop(s);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn a_resumed_marked_view_restarts_in_the_grid_after_its_marks_change() {
    let mode = crate::prep::Mode::Library;
    for busy in [false, true] {
        let (mut s, root, ids) = library("prep-faces-resumed-marked", 5);
        s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
        s.execute("photo.rate", &json!({"ids": ids_json(&ids[..3]), "rating": 3})).unwrap();
        start_planning(&mut s, &ids, mode);
        let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
        s.prep_tick(mode, None, false);
        drop(scan);
        s.prep_tick(mode, None, false);
        assert!(s.prep_planning(), "the marked plan resumes in the grid");

        let explicit = busy.then(|| {
            let build = std::sync::Arc::new(crate::cmd::previews::PreviewBuild::default());
            s.preview_build = Some(build.clone());
            s.prep_tick(mode, None, false);
            assert!(!s.prep_planning(), "the plan gives way to explicit work");
            build
        });
        s.execute("photo.rate", &json!({"ids": [ids[3].0], "rating": 3})).unwrap();
        s.prep_tick(mode, None, false);
        if let Some(b) = &explicit {
            assert!(!s.prep_planning() && same_build(&s, b), "explicit work still has priority after the mark changes");
            b.finished.store(true, Ordering::Release);
        }
        for _ in &ids {
            s.prep_tick(mode, None, false);
            if s.preview_build.as_ref().is_some_and(|b| b.background) {
                break;
            }
        }
        let b = s.preview_build.clone().filter(|b| b.background).expect("the revised marked view is prepared from the grid");
        assert!(wait_finished(&b));
        assert_eq!(b.total, 4, "only the currently marked photos are prepared");
        assert!(all_built(&mut s, &ids[..4]));
        drop(s);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn editing_a_planned_photo_after_a_face_scan_restarts_the_plan_in_the_grid() {
    let (mut s, root, ids) = library("prep-faces-resumed-edit", 4);
    let mode = crate::prep::Mode::Library;
    start_planning(&mut s, &ids, mode);
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    assert!(!s.prep_planning());
    drop(scan);
    s.prep_tick(mode, None, false);
    assert!(s.prep_planning(), "the scan-deferred plan resumes in the grid");

    let first = s.visible_cloned()[0];
    s.selection = crate::Selection::single(first);
    let before = s.catalog.photo(first).unwrap().develop.hash64();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    assert_ne!(s.catalog.photo(first).unwrap().develop.hash64(), before, "the planned photo was edited");
    for _ in &ids {
        s.prep_tick(mode, None, false);
        if s.preview_build.is_some() {
            break;
        }
    }
    let b = s.preview_build.clone().expect("the plan restarts in the grid after the edit");
    assert!(wait_finished(&b));
    assert!(all_built(&mut s, &ids), "the current previews are built for the whole view");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_plan_resumed_after_a_face_scan_gives_way_then_restarts_in_the_grid() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let mode = crate::prep::Mode::Library;
    for edited in [false, true] {
        let (mut s, root, ids) = library("prep-faces-explicit", 4);
        start_planning(&mut s, &ids, mode);
        let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
        s.prep_tick(mode, None, false);
        drop(scan);
        s.prep_tick(mode, None, false);
        assert!(s.prep_planning(), "preparation resumed in the grid");

        let gate = ReleaseOnDrop(PreviewGate::new());
        test_gate::install(gate.0.clone());
        s.execute("library.buildPreviews", &json!({"ids": ids_json(&ids[2..]), "edge": 256})).unwrap();
        let explicit = s.preview_build.clone().expect("the explicit subset build started");
        assert!(gate.0.wait_entered(1), "the explicit build has reached its first photo");
        if edited {
            let first = s.visible_cloned()[0];
            s.selection = crate::Selection::single(first);
            s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
        }
        let planned = s.prep.planned;
        for _ in 0..3 {
            s.prep_tick(mode, None, false);
            assert!(!s.prep_planning() && same_build(&s, &explicit), "the explicit build has priority");
        }
        assert_eq!(s.prep.planned, planned, "preparation waits while the explicit build runs");
        if !edited {
            s.execute("library.cancelPreviews", &json!({})).unwrap();
            assert!(explicit.cancel.load(Ordering::Relaxed), "the cancel command targets the running build");
        }
        drop(gate);
        assert!(wait_finished(&explicit));

        for _ in &ids {
            s.prep_tick(mode, None, false);
            if !same_build(&s, &explicit) {
                break;
            }
        }
        let b = s.preview_build.clone().filter(|b| b.background).expect("preparation restarted in the grid");
        assert!(wait_finished(&b));
        assert!(all_built(&mut s, &ids), "the whole view has current previews");
        drop(s);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn cancelling_previews_during_a_face_scan_declines_the_deferred_view() {
    let (mut s, root, ids) = library("prep-faces-cancel", 4);
    let mode = crate::prep::Mode::Library;
    start_planning(&mut s, &ids, mode);
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    assert!(s.preview_build.is_none() && prep_rows(&s).is_empty(), "there is no running build or plan row");
    let planned = s.prep.planned;

    s.execute("library.cancelPreviews", &json!({})).unwrap();
    drop(scan);
    s.prep_tick(mode, None, false);
    step_through(&mut s, &ids, mode);
    assert_eq!(s.prep.planned, planned, "the declined view is not planned again in the grid or loupe");
    assert!(s.preview_build.is_none() && prep_rows(&s).is_empty());
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// The view deferred by a face scan stays eligible only in the view the user was in: switching to another view while
/// faces are found plans nothing there afterwards, in the grid or after a step in the loupe.
#[test]
fn a_view_the_user_switched_to_during_a_face_scan_is_not_prepared_after_it() {
    let (mut s, root, ids) = library("prep-faces-other-view", 4);
    let mode = crate::prep::Mode::Library;
    start_planning(&mut s, &ids, mode);
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    assert!(!s.prep_planning(), "the plan was given up for the scan");
    // another view: one photo found by name
    s.filter.text = "p01".into();
    assert_eq!(s.visible().len(), 1, "the filter shows another view");
    s.prep_tick(mode, None, false);
    drop(scan);
    let planned = s.prep.planned;
    for _ in 0..5 {
        s.prep_tick(mode, None, false);
    }
    s.prep_tick(mode, Some(ids[1]), false);
    assert_eq!(s.prep.planned, planned, "nothing of the other view is planned");
    assert!(s.preview_build.is_none() && !s.prep_planning() && prep_rows(&s).is_empty());
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

fn wait_for_scan_hold(b: &crate::cmd::previews::PreviewBuild) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    b.scan_ack.set(tx).expect("the acknowledgement is requested once per build");
    rx.recv_timeout(std::time::Duration::from_secs(30)).expect("the build has drained and is waiting for the scan");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_face_scan_hold_reports_held_after_admitted_photos_finish() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};

    let (mut s, root, ids) = library("prep-faces-draining", 4);
    let mode = crate::prep::Mode::Library;
    let gate = ReleaseOnDrop(PreviewGate::new());
    test_gate::install(gate.0.clone());
    step_through(&mut s, &ids, mode);
    let build = s.preview_build.clone().expect("the background build started");
    assert!(gate.0.wait_entered(1), "a photo was admitted before the scan");

    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    assert_eq!(build.json()["held"], false, "the admitted photo is still running");
    let before = build.done.load(Ordering::Relaxed) as u64;

    drop(gate);
    wait_for_scan_hold(&build);
    let progress = build.json();
    assert_eq!(progress["held"], true, "the lanes have drained");
    let done = progress["done"].as_u64().unwrap();
    assert!(done > before && done < build.total as u64, "admitted photos finished and work remains: {progress}");
    s.prep_tick(mode, None, false);
    assert_eq!(build.json(), progress, "progress stays frozen during the hold");
    assert_eq!(prep_rows(&s)[0].done, done, "the activity row includes the drained photos");

    drop(scan);
    s.prep_tick(mode, None, false);
    assert!(wait_finished(&build), "the same build finishes after release");
    assert_eq!(build.done.load(Ordering::Relaxed), ids.len());
    assert_eq!(build.json()["held"], false);
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #5466: a background build that runs when the face scan begins (recognition switched on, photos added) is held
/// while the scan has photos left, not stopped, and says so: its photos aren't planned again, and the same build goes on
/// once the scan is done, also in the grid.
#[test]
fn a_running_background_build_is_held_while_faces_are_found_then_goes_on() {
    let (mut s, root, ids) = library("prep-faces-held", 4);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    step_through(&mut s, &ids, mode);
    let b = s.preview_build.clone().expect("the view is prepared");
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    // the photo on screen is no longer being made: only the scan holds the build back
    drop(hold);
    wait_for_scan_hold(&b);
    assert!(b.running() && !b.cancel.load(Ordering::Relaxed), "held, not stopped");
    assert_eq!(b.done.load(Ordering::Relaxed), 0, "nothing is built while faces are being found");
    assert_eq!(b.json()["held"], true, "and the build says so");
    drop(scan);
    for _ in 0..600 {
        s.prep_tick(mode, None, false);
        if !b.running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(same_build(&s, &b), "the same build, not one planned again");
    assert!(wait_finished(&b), "it ends");
    assert_eq!((b.done.load(Ordering::Relaxed), b.failed.load(Ordering::Relaxed)), (4, 0));
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_mark_changed_while_a_worker_is_held_restarts_the_current_view() {
    let (mut s, root, ids) = library("prep-faces-held-marked", 4);
    let mode = crate::prep::Mode::Library;
    s.execute("prefs.setBackgroundPrep", &json!({"settings": {"library": {"scope": "marked"}}})).unwrap();
    s.execute("photo.rate", &json!({"ids": ids_json(&ids[..3]), "rating": 3})).unwrap();
    let hold = crate::prep::TestHold::new();
    step_through(&mut s, &ids, mode);
    let held = s.preview_build.clone().unwrap();
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    drop(hold);
    wait_for_scan_hold(&held);
    s.execute("photo.rate", &json!({"ids": [ids[3].0], "rating": 3})).unwrap();
    drop(scan);
    s.prep_tick(mode, None, false);
    assert!(wait_finished(&held) && held.cancel.load(Ordering::Relaxed));
    s.prep_tick(mode, None, false);
    let resumed = s.preview_build.clone().unwrap();
    assert!(!same_build(&s, &held) && wait_finished(&resumed));
    assert!(all_built(&mut s, &ids));
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn explicit_builds_replace_scan_held_preparation_and_the_grid_finishes_the_view() {
    use crate::cmd::previews::test_gate::fail_next_spawn;

    let mode = crate::prep::Mode::Library;
    for (command, wait) in [("library.buildPreviews", true), ("library.buildPreviews", false), ("library.smartPreviews", false)] {
        let (mut s, root, ids) = library("prep-faces-held-replaced", 4);
        let hold = crate::prep::TestHold::new();
        step_through(&mut s, &ids, mode);
        let held = s.preview_build.clone().expect("the background build started");
        let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
        s.prep_tick(mode, None, false);
        drop(hold);
        wait_for_scan_hold(&held);

        let subset = ids_json(&ids[..1]);
        let params =
            if command == "library.smartPreviews" { json!({"ids": subset, "background": true}) } else { json!({"ids": subset, "wait": wait}) };
        if !wait {
            fail_next_spawn();
            assert!(s.execute(command, &params).is_err());
            assert!(same_build(&s, &held) && held.running() && !held.cancel.load(Ordering::Relaxed), "a failed takeover leaves the scan hold intact");
        }
        s.execute(command, &params).unwrap();
        let explicit = s.preview_build.clone().expect("the requested build started");
        assert!(!same_build(&s, &held) && !explicit.background && explicit.total == 1);
        assert!(held.cancel.load(Ordering::Relaxed), "the held build gave way");
        drop(scan);
        assert!(wait_finished(&held) && wait_finished(&explicit));
        assert_eq!(explicit.done.load(Ordering::Relaxed), 1);
        assert_eq!(explicit.failed.load(Ordering::Relaxed), 0);

        s.prep_tick(mode, None, false);
        let resumed = s.preview_build.clone().filter(|b| b.background).expect("the grid resumes preparation after the takeover");
        assert!(wait_finished(&resumed));
        assert!(all_built(&mut s, &ids), "the rest of the view is prepared");
        drop(s);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

/// A held build that is cancelled ends: its progress no longer says "held", also after the scan is done.
#[test]
fn a_cancelled_held_build_does_not_report_held() {
    let (mut s, root, ids) = library("prep-faces-held-cancelled", 4);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    step_through(&mut s, &ids, mode);
    let b = s.preview_build.clone().expect("the view is prepared");
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    drop(hold);
    wait_for_scan_hold(&b);
    assert_eq!(b.json()["held"], true, "a live build waiting for the scan says so");
    b.cancel.store(true, Ordering::Relaxed);
    assert!(wait_finished(&b), "the cancelled build ends");
    drop(scan);
    s.prep_tick(mode, None, false);
    assert_eq!(b.json()["held"], false, "a build that ended is not waiting");
    drop(s);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dropping_the_session_stops_its_scan_held_build() {
    let (mut s, root, ids) = library("prep-faces-held-drop", 4);
    let mode = crate::prep::Mode::Library;
    let hold = crate::prep::TestHold::new();
    step_through(&mut s, &ids, mode);
    let b = s.preview_build.clone().expect("the view is prepared");
    let scan = s.activity.start("faces", "Finding faces", crate::activity::Cancel::No);
    s.prep_tick(mode, None, false);
    drop(hold);
    wait_for_scan_hold(&b);

    drop(s);
    let cancelled_on_drop = b.cancel.load(Ordering::Relaxed);
    if !cancelled_on_drop {
        // Let the detached worker exit even if the drop failed to cancel it.
        b.cancel.store(true, Ordering::Relaxed);
    }
    assert!(wait_finished(&b), "the worker exits while the scan still holds it");
    assert!(cancelled_on_drop, "dropping the session cancelled its held build");
    drop(scan);
    std::fs::remove_dir_all(&root).unwrap();
}
