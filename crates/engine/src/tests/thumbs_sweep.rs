//! Issue #4690: the thumbnail cache doesn't keep the pictures nothing will ask for again. A photo that leaves the
//! library takes its pictures with it; the sweep removes earlier looks that were not used for a while. Neither
//! removes a picture a photo of the library shows now, so nothing is rendered again.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::thumbs_sweep::{UNUSED_FOR, sweep};

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-thumbs-sweep-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A library on disk with `n` photos (600 × 400 PNGs, each its own picture) imported, in name order.
pub(super) fn library(tag: &str, n: usize) -> (Session, PathBuf, Vec<PhotoId>) {
    let root = temp_dir(tag);
    let paths: Vec<String> = (0..n)
        .map(|i| {
            let p = root.join("shoot").join(format!("p{i:02}.png"));
            let img = lightcraft_raster::Rgba8::from_fn(600, 400, |x, y| [(x % 251) as u8, (y % 241) as u8, (i * 40) as u8, 255]);
            let opts = crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() };
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, crate::export::encode_image(&img, &opts).unwrap()).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let mut ids: Vec<(String, PhotoId)> = s.catalog.photos().map(|p| (p.file_name.clone(), p.id)).collect();
    ids.sort();
    (s, root, ids.into_iter().map(|(_, id)| id).collect())
}

/// The pictures in the cache folder `thumbs`.
pub(super) fn pictures(thumbs: &Path) -> Vec<PathBuf> {
    // (an entry that can't be read fails the test: dropping it would make a count look smaller than it is)
    std::fs::read_dir(thumbs)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.path().is_dir())
        .flat_map(|shard| std::fs::read_dir(shard.path()).unwrap().map(|f| f.unwrap().path()))
        .filter(|p| p.extension().is_some_and(|e| e == lightcraft_preview::disk::EXT))
        .collect()
}

/// Wait until the removals of cached pictures queued so far have run every turn: a flush alone can come back between
/// two (the turns after the first queue behind it).
fn removals_done(s: &Session) -> bool {
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while let Some(left) = until.checked_duration_since(std::time::Instant::now())
        && s.media.rendered.flush(left)
    {
        if std::sync::Arc::strong_count(&s.removals) == 1 {
            return true;
        }
    }
    false
}

/// Build `ids`' previews (as Build Previews does) and wait until they are saved.
pub(super) fn build(s: &mut Session, ids: &[PhotoId]) -> serde_json::Value {
    let ids: Vec<u64> = ids.iter().map(|i| i.0).collect();
    let r = s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 1024, "wait": true})).unwrap();
    // (grid thumbnails are saved by the cache's writer thread: counted once it is done)
    assert!(s.media.rendered.flush(Duration::from_secs(30)), "the thumbnails were saved");
    r
}

/// Date every picture in the cache folder `thumbs` back to before what a sweep keeps when nothing uses it.
pub(super) fn age_all(thumbs: &Path) {
    let long_ago = SystemTime::now() - UNUSED_FOR - Duration::from_secs(24 * 3600);
    for p in pictures(thumbs) {
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(long_ago).unwrap();
    }
}

/// Sweep `s`'s cache now, as a library open does when a sweep is due.
pub(super) fn sweep_now(s: &mut Session) -> lightcraft_preview::Swept {
    let cache = s.media.rendered.clone();
    let photos = s.sweep_photos();
    sweep(cache.disk().unwrap(), photos, crate::thumbs_sweep::Keep::weekly(), &|| false, &|_, _| {}).unwrap()
}

/// Deleting photos permanently removes their pictures from the cache, except those a photo still in the library has
/// too: a virtual copy, unedited, shows what its original shows, and the original's previews stay built.
#[test]
fn photos_that_leave_the_library_take_their_cached_pictures_with_them() {
    let (mut s, root, ids) = library("leave", 4);
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [ids[0].0]})).unwrap()["ids"][0].as_u64().unwrap());
    build(&mut s, &[ids.clone(), vec![copy]].concat());
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let before = pictures(&thumbs).len();

    s.execute("photo.deletePermanently", &json!({"ids": [copy.0, ids[1].0, ids[2].0]})).unwrap();
    assert!(removals_done(&s), "the removal is done on the cache's writer thread");
    let after = pictures(&thumbs).len();
    assert!(after < before, "the pictures of the deleted photos went ({before} → {after})");
    // the photos left have all their previews still: nothing to build
    let r = build(&mut s, &[ids[0], ids[3]]);
    assert_eq!(r["skipped"], 2, "{r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// A photo that came after an earlier removal still keeps the pictures it shares with one that leaves: what each
/// removal knows of which photos have which content follows the ops in between.
#[test]
fn a_virtual_copy_made_after_a_removal_keeps_its_pictures_when_its_original_leaves() {
    let (mut s, root, ids) = library("later-copy", 3);
    s.execute("photo.deletePermanently", &json!({"ids": [ids[2].0]})).unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [ids[0].0]})).unwrap()["ids"][0].as_u64().unwrap());
    build(&mut s, &[ids[0], ids[1], copy]);

    s.execute("photo.deletePermanently", &json!({"ids": [ids[0].0]})).unwrap();
    assert!(s.catalog.photo(copy).is_some(), "the copy stays");
    assert!(removals_done(&s), "the removal is done on the cache's writer thread");
    let r = build(&mut s, &[copy, ids[1]]);
    assert_eq!(r["skipped"], 2, "{r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// A render under way as its photo leaves the library doesn't bring back the pictures the removal took away: Build
/// Previews makes its photos' jobs as it starts, and one may render after its photo has gone. A photo brought back
/// by an undo has its renders kept again.
#[test]
fn a_render_under_way_as_its_photo_leaves_does_not_bring_its_pictures_back() {
    let (mut s, root, ids) = library("in-flight", 2);
    build(&mut s, &[ids[0]]);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let before = pictures(&thumbs).len();
    // (made before the removal and run after it, as a build under way does)
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[1], Some(1024));
    assert!(!jobs.is_empty());
    s.execute("photo.deletePermanently", &json!({"ids": [ids[1].0]})).unwrap();
    assert!(removals_done(&s), "the removal is done on the cache's writer thread");
    assert!(!crate::cmd::previews::run_photo(jobs), "not built: its photo has gone");
    assert!(s.media.rendered.flush(Duration::from_secs(30)));
    assert_eq!(pictures(&thumbs).len(), before, "nothing of the photo that left was written");

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(ids[1]).is_some(), "back in the library");
    assert!(crate::cmd::previews::run_photo(crate::cmd::previews::jobs_for(&mut s, ids[1], Some(1024))), "built again");
    assert!(s.media.rendered.flush(Duration::from_secs(30)));
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[1], Some(1024));
    assert!(crate::cmd::previews::already_built(&jobs), "and each of its pictures kept");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// A photo brought back (an undo) before the removal of its pictures came to run keeps them: the removal waits for
/// the writes queued before it, and may run a while after the photo left.
#[test]
fn a_photo_brought_back_before_its_removal_ran_keeps_its_pictures() {
    use std::sync::mpsc::channel;
    let (mut s, root, ids) = library("came-back", 2);
    build(&mut s, &ids);
    // (the cache's writer thread is busy until `go`: the removal waits behind it)
    let (go, may_go) = channel::<()>();
    s.media.rendered.after_writes(Box::new(move |_| {
        let _ = may_go.recv_timeout(Duration::from_secs(30));
    }));
    s.execute("photo.deletePermanently", &json!({"ids": [ids[1].0]})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(ids[1]).is_some(), "back in the library");
    go.send(()).unwrap();
    assert!(removals_done(&s), "the removal has run");
    let jobs = crate::cmd::previews::jobs_for(&mut s, ids[1], Some(1024));
    assert!(crate::cmd::previews::already_built(&jobs), "each of its pictures kept");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// A removal of more than a turn's pictures is done only once its last turn has run: the turns after the first wait
/// behind what was queued meanwhile, a flush too.
#[test]
fn a_removal_of_many_pictures_runs_all_its_turns() {
    use std::collections::HashSet;
    use std::sync::mpsc::channel;
    // (22 photos that leave, each with 6 keys: more than two turns of 64)
    let (mut s, root, ids) = library("many", 23);
    build(&mut s, &ids[..1]);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let kept: HashSet<PathBuf> = pictures(&thumbs).into_iter().collect();
    build(&mut s, &ids);
    // (the writer thread is busy until `go`; the mark comes after the removal's first turn, as a flush's would)
    let (go, may_go) = channel::<()>();
    s.media.rendered.after_writes(Box::new(move |_| {
        let _ = may_go.recv_timeout(Duration::from_secs(30));
    }));
    let leaving: Vec<u64> = ids[1..].iter().map(|i| i.0).collect();
    s.execute("photo.deletePermanently", &json!({"ids": leaving})).unwrap();
    let (at, reached) = channel::<()>();
    let (on, may_go_on) = channel::<()>();
    s.media.rendered.after_writes(Box::new(move |_| {
        let _ = at.send(());
        let _ = may_go_on.recv_timeout(Duration::from_secs(30));
    }));
    go.send(()).unwrap();
    reached.recv_timeout(Duration::from_secs(30)).unwrap();
    // (where a flush would come back)
    assert!(pictures(&thumbs).len() > kept.len(), "pictures of the photos that left are there still");
    assert!(std::sync::Arc::strong_count(&s.removals) > 1, "and the removal has turns still to run");
    on.send(()).unwrap();
    assert!(removals_done(&s), "the removal is done on the cache's writer thread");
    let left: HashSet<PathBuf> = pictures(&thumbs).into_iter().collect();
    assert_eq!(left, kept, "only the pictures of the photo that stayed are left");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// A library in memory opened after one on disk has nothing to do with that one's cache: a photo both have, removed
/// from the one in memory, keeps its pictures in the other.
#[test]
fn a_library_in_memory_leaves_the_pictures_of_the_one_on_disk_before_it() {
    use lightcraft_catalog::MemStore;
    let (mut s, root, ids) = library("then-memory", 2);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let mut before = pictures(&thumbs);
    before.sort();
    assert!(!before.is_empty());

    let stores =
        crate::library::LibraryStores { dir: "memory".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let shared = root.join("shoot").join("p00.png").to_string_lossy().to_string();
    s.execute("library.import", &json!({"paths": [shared]})).unwrap();
    let id = s.catalog.photos().next().expect("imported").id;
    s.execute("photo.deletePermanently", &json!({"ids": [id.0]})).unwrap();
    assert!(s.catalog.photo(id).is_none(), "gone from the library in memory");
    assert!(removals_done(&s));
    let mut after = pictures(&thumbs);
    after.sort();
    assert_eq!(after, before, "the library on disk has all its pictures still");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// The sweep leaves what was used lately, whatever it shows, and once that has not been used for a while removes
/// the earlier looks of an edited photo, never a picture of what a photo looks like now.
#[test]
fn the_sweep_removes_earlier_looks_nobody_used_and_keeps_every_current_picture() {
    let (mut s, root, ids) = library("sweep", 3);
    build(&mut s, &ids);
    for v in [0.4, 0.8] {
        s.execute("develop.set", &json!({"ids": [ids[0].0], "control": "light.exposure", "value": v})).unwrap();
        build(&mut s, &ids[..1]);
    }
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let before = pictures(&thumbs);

    let swept = sweep_now(&mut s);
    assert_eq!(pictures(&thumbs).len(), before.len(), "used lately: kept ({swept:?})");

    // as if none was used for longer than the sweep keeps them
    age_all(&thumbs);
    sweep_now(&mut s);
    let after = pictures(&thumbs).len();
    assert!(after < before.len(), "the earlier looks went ({} → {after})", before.len());
    // every photo's previews of its look now are still there: nothing to build
    let r = build(&mut s, &ids);
    assert_eq!(r["skipped"].as_u64(), Some(ids.len() as u64), "{r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}
