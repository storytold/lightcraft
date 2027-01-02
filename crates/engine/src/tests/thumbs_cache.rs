//! Issue #4689: the thumbnail cache can be made smaller by hand. Remove Unused Previews takes what no photo shows now
//! and nobody used this session; Clear takes everything at once and deletes the files in the background, without
//! taking what is made meanwhile.

use std::time::{Duration, SystemTime};

use serde_json::json;

use super::thumbs_sweep::{build, library, pictures};

/// Set every file of `files` back by `by`, as if it had been written that long ago.
fn age(files: &[std::path::PathBuf], by: Duration) {
    let at = SystemTime::now() - by;
    for p in files {
        std::fs::File::options().write(true).open(p).unwrap().set_modified(at).unwrap();
    }
}

/// Wait (up to a minute) until Remove Unused Previews or a clear's deleting is done.
fn wait_idle(s: &crate::Session) {
    let until = std::time::Instant::now() + Duration::from_secs(60);
    while s.preview_cache_busy() {
        assert!(std::time::Instant::now() < until, "the cache's job did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Remove Unused Previews keeps what this session made, whatever it shows; of what is older, it removes the earlier
/// looks of an edited photo and never a picture of what a photo looks like now, so nothing has to be made again.
#[test]
fn removing_unused_previews_keeps_this_sessions_and_every_current_picture() {
    let (mut s, root, ids) = library("prune", 3);
    build(&mut s, &ids);
    for v in [0.4, 0.8] {
        s.execute("develop.set", &json!({"ids": [ids[0].0], "control": "light.exposure", "value": v})).unwrap();
        build(&mut s, &ids[..1]);
    }
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let before = pictures(&thumbs);

    let r = s.execute("library.prunePreviews", &json!({"wait": true})).unwrap();
    assert_eq!(r["files"], 0, "made this session: kept ({r})");

    // as if they were made two days ago
    age(&before, Duration::from_secs(2 * 24 * 3600));
    let r = s.execute("library.prunePreviews", &json!({"wait": true})).unwrap();
    let after = pictures(&thumbs).len();
    assert!(r["files"].as_u64().is_some_and(|n| n > 0) && after < before.len(), "the earlier looks went ({r}, {} → {after})", before.len());
    let r = build(&mut s, &ids);
    assert_eq!(r["skipped"].as_u64(), Some(ids.len() as u64), "every photo's previews are still there: {r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Clear takes every picture at once (the count says none, a build makes them again) and deletes the files in the
/// background, until none of before is left. (That a file made while they are deleted is not deleted with them is
/// checked where the deleting is, in `lightcraft-preview`: here the deleting may be done before the build.)
#[test]
fn a_clear_takes_every_picture_at_once_and_deletes_only_the_files_of_before() {
    let (mut s, root, ids) = library("clear", 3);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    // (made a while before the clear: a file clock may tick only every few milliseconds)
    age(&pictures(&thumbs), Duration::from_secs(60));

    let r = s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!(r["deleting"], true, "{r}");
    let info = s.execute("library.previewCacheInfo", &json!({"wait": true})).unwrap();
    assert_eq!(info["files"], 0, "none counts as there: {info}");
    // made again while the files of before may still be deleted
    let r = build(&mut s, &ids[..1]);
    assert_eq!(r["skipped"], 0, "rendered again: {r}");

    wait_idle(&s);
    let info = s.execute("library.previewCacheInfo", &json!({"wait": true})).unwrap();
    assert_eq!(info["clearing"], false, "done: {info}");
    // the one made again is there; the others went
    let r = build(&mut s, &ids);
    assert_eq!(r["skipped"], 1, "{r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (CodeRabbit on #4919): a clear begun while the deleting of the one before runs leaves its files to
/// that deleting, which goes on to them: none is left for the next open. (A clear stops a removal of unused previews,
/// not that deleting.)
#[test]
fn a_clear_while_the_one_before_is_deleted_is_deleted_too() {
    let (mut s, root, ids) = library("clear-twice", 2);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    age(&pictures(&thumbs), Duration::from_secs(60));

    // (the first deleting waits, at its first look for the photo on screen, until the second clear has come)
    let hold = crate::prep::TestHold::new();
    let r = s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!(r["deleting"], true, "{r}");
    assert!(s.preview_cache_busy(), "the first deleting runs");
    build(&mut s, &ids[..1]);
    let r = s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!(r["deleting"], true, "{r}");
    drop(hold);
    wait_idle(&s);
    let info = s.execute("library.previewCacheInfo", &json!({"wait": true})).unwrap();
    assert_eq!(info["clearing"], false, "both clears' files were deleted: {info}");
    assert!(pictures(&thumbs).is_empty(), "nothing of before either clear is left");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): a clear begun while the deleting of the one before runs is deleted too, also when
/// that deleting can't delete everything (another program holds a file open): it goes on to the newer clear's files
/// before it ends, rather than leave them to the next open.
#[cfg(windows)]
#[test]
fn a_clear_during_a_deleting_that_leaves_a_file_is_deleted_too() {
    use std::os::windows::fs::OpenOptionsExt;
    let (mut s, root, ids) = library("clear-left-twice", 2);
    build(&mut s, &ids[..1]);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let first = pictures(&thumbs);
    age(&first, Duration::from_secs(60));
    // (shared with nobody: it can't be deleted while this is open)
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&first[0]).unwrap();
    // (the first deleting waits, at its first look for the photo on screen, until the second clear has come)
    let hold = crate::prep::TestHold::new();
    assert_eq!(s.execute("library.clearPreviews", &json!({})).unwrap()["deleting"], true);
    build(&mut s, &ids[1..]);
    assert!(pictures(&thumbs).len() > first.len(), "the second photo's pictures were made");
    assert_eq!(s.execute("library.clearPreviews", &json!({})).unwrap()["deleting"], true);
    drop(hold);
    wait_idle(&s);
    assert_eq!(pictures(&thumbs), vec![first[0].clone()], "only the file held open is left");
    drop(held);
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): the sweep when a library opens is the cache's job while it runs, like Remove Unused:
/// a second removal isn't started over the same folder, and Settings shows the cache busy.
#[test]
fn the_sweep_at_open_is_the_caches_job() {
    let (mut s, root, ids) = library("open-sweep-job", 1);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    // (as if never swept: due at the next open)
    let _ = std::fs::remove_file(thumbs.join(".lightcraft-swept"));
    // (the sweep waits, at its first look for the photo on screen, until this is dropped)
    let hold = crate::prep::TestHold::new();
    s.open_library(root.join("lib"), false).unwrap();
    assert!(s.preview_cache_busy(), "the sweep at open is the cache's job");
    assert!(s.execute("library.prunePreviews", &json!({})).is_err(), "a second removal is refused meanwhile");
    drop(hold);
    wait_idle(&s);
    assert!(!s.preview_cache_busy(), "the job ends with the sweep");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): a clear whose mark can't be made (a full disk; here something else under its name)
/// deletes the files on the spot, as before #4689, rather than say it cleared and leave them all.
#[test]
fn a_clear_without_its_mark_deletes_the_files_at_once() {
    let (mut s, root, ids) = library("clear-no-mark", 1);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    assert!(!pictures(&thumbs).is_empty());
    std::fs::create_dir(thumbs.join(".lightcraft-clearing")).unwrap();
    let r = s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!((r["cleared"].as_bool(), r["deleting"].as_bool()), (Some(true), Some(false)), "{r}");
    assert!(pictures(&thumbs).is_empty(), "every file went");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): `library.previewCacheInfo {wait: true}` counts before it returns, also when a count
/// runs on another thread already (Settings open starts one): it waits for that one.
#[test]
fn a_waiting_look_at_the_cache_waits_for_a_count_running_elsewhere() {
    let (s, root, _) = library("info-wait", 1);
    let state = s.cache_state.clone();
    let revision = crate::thumbs_cache::count_begun(&state);
    let other = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        crate::thumbs_cache::count_ended(&state, revision, Some(lightcraft_preview::Counted { files: 3, bytes: 300, unread: 0 }));
    });
    let info = s.preview_cache_info(true);
    other.join().unwrap();
    assert_eq!((info["files"].as_u64(), info["counting"].as_bool()), (Some(3), Some(false)), "{info}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (CodeRabbit on #4919): Remove Unused Previews says what it could not read or remove (nothing here).
#[test]
fn removing_unused_previews_reports_what_it_could_not_do() {
    let (mut s, root, ids) = library("prune-report", 1);
    build(&mut s, &ids);
    let r = s.execute("library.prunePreviews", &json!({"wait": true})).unwrap();
    assert_eq!((r["unread"].as_u64(), r["failed"].as_u64()), (Some(0), Some(0)), "{r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (CodeRabbit on #4919): a removal that kept files unused for longer than the weekly sweep does (Remove
/// Unused in a library open for more than a month) doesn't count as that sweep: the weekly one still runs.
#[test]
fn only_a_removal_as_thorough_as_the_weekly_sweep_counts_as_it() {
    let (mut s, root, ids) = library("prune-marks", 1);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let week = Duration::from_secs(7 * 24 * 3600);
    let cache = s.media.rendered.clone();
    let disk = cache.disk().unwrap();
    let mut sweep = |keep| {
        let _ = std::fs::remove_file(thumbs.join(".lightcraft-swept"));
        crate::thumbs_sweep::sweep(disk, s.sweep_photos(), keep, &|| false, &|_, _| {}).unwrap();
        disk.sweep_due(week)
    };
    let longer = SystemTime::now() - crate::thumbs_sweep::UNUSED_FOR - Duration::from_secs(3600);
    assert!(sweep(crate::thumbs_sweep::Keep::since(longer)), "a narrower pass: the weekly sweep is still due");
    assert!(!sweep(crate::thumbs_sweep::Keep::weekly()), "the weekly sweep's own pass marks it done");
    assert!(!sweep(crate::thumbs_sweep::Keep::since(SystemTime::now() - Duration::from_secs(3600))), "Remove Unused this session counts as it");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (CodeRabbit on #4919): a clear's deleting that could not delete a file (another program holds it open)
/// says so in `library.previewCacheInfo` (`left`), which Settings shows, rather than look done; the next job forgets it.
#[cfg(windows)]
#[test]
fn a_clear_that_could_not_delete_everything_says_so() {
    use std::os::windows::fs::OpenOptionsExt;
    let (mut s, root, ids) = library("clear-left", 1);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let files = pictures(&thumbs);
    age(&files, Duration::from_secs(60));
    // (shared with nobody: it can't be deleted while this is open)
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&files[0]).unwrap();
    s.execute("library.clearPreviews", &json!({})).unwrap();
    wait_idle(&s);
    let info = s.execute("library.previewCacheInfo", &json!({})).unwrap();
    assert_eq!(info["left"]["job"], "clear", "{info}");
    assert!(info["left"]["failed"].as_u64().is_some_and(|n| n > 0), "{info}");
    assert_eq!(info["clearing"], true, "still in force: {info}");
    drop(held);
    s.execute("library.prunePreviews", &json!({"wait": true})).unwrap();
    let info = s.execute("library.previewCacheInfo", &json!({})).unwrap();
    assert!(info["left"].is_null(), "forgotten by the next job: {info}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): a clear whose cache folder can't be changed (the gate is closed: the library's path
/// leads to another folder now) says it did not clear, with and without `wait`; the pictures are still there.
#[test]
fn a_clear_the_gate_keeps_out_says_it_did_not_clear() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut s, root, ids) = library("clear-gate", 1);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let open = Arc::new(AtomicBool::new(true));
    let flag = open.clone();
    s.media.attach_disk_cache(&thumbs, 1 << 30, Some(Arc::new(move || flag.load(Ordering::SeqCst))));
    build(&mut s, &ids);
    let before = pictures(&thumbs);
    assert!(!before.is_empty());
    for wait in [false, true] {
        open.store(false, Ordering::SeqCst);
        let r = s.execute("library.clearPreviews", &json!({"wait": wait})).unwrap();
        assert_eq!((r["cleared"].as_bool(), r["deleting"].as_bool()), (Some(false), Some(false)), "wait {wait}: {r}");
        assert!(r.get("left").is_some_and(|l| l.is_null()), "wait {wait}: {r}");
        assert_eq!(pictures(&thumbs), before, "wait {wait}");
        open.store(true, Ordering::SeqCst);
        assert_eq!(build(&mut s, &ids)["skipped"], 1, "wait {wait}: they are still read");
    }
    let r = s.execute("library.clearPreviews", &json!({"wait": true})).unwrap();
    assert!(r["cleared"] == true && r.get("left").is_none() && pictures(&thumbs).is_empty(), "with the gate open: {r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): a clear that deletes the files itself (`wait`, or no mark could be made) and can't
/// delete one says so in its result and in `library.previewCacheInfo`, which Settings shows; a whole clear forgets it.
#[cfg(windows)]
#[test]
fn a_clear_that_leaves_a_file_itself_says_so() {
    use std::os::windows::fs::OpenOptionsExt;
    let (mut s, root, ids) = library("clear-now-left", 1);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    std::fs::create_dir_all(thumbs.join(".lightcraft-clearing")).unwrap();
    for wait in [false, true] {
        build(&mut s, &ids);
        let first = pictures(&thumbs)[0].clone();
        // (shared with nobody: it can't be deleted while this is open)
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&first).unwrap();
        let r = s.execute("library.clearPreviews", &json!({"wait": wait})).unwrap();
        assert_eq!((r["cleared"].as_bool(), r["left"]["failed"].as_u64()), (Some(false), Some(1)), "wait {wait}: {r}");
        drop(held);
        let info = s.execute("library.previewCacheInfo", &json!({"wait": true})).unwrap();
        assert_eq!((info["left"]["job"].as_str(), info["files"].as_u64()), (Some("clearNow"), Some(1)), "wait {wait}: {info}");
        let r = s.execute("library.clearPreviews", &json!({"wait": wait})).unwrap();
        assert_eq!(r["cleared"], true, "wait {wait}: {r}");
        assert!(s.execute("library.previewCacheInfo", &json!({})).unwrap()["left"].is_null(), "wait {wait}: forgotten");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): Clear and Rebuild leaves Build and Discard Smart Previews running (they are not in
/// this cache), and its own build waits behind: every smart preview is built, or discarded, and then the rebuild runs.
#[test]
fn a_rebuild_waits_behind_smart_previews_and_does_not_stop_them() {
    use std::sync::atomic::Ordering;
    let (mut s, root, ids) = library("rebuild-smart", 3);
    build(&mut s, &ids);
    let all: Vec<u64> = ids.iter().map(|i| i.0).collect();
    let dir = s.media.smart_dir.clone().unwrap();
    for discard in [false, true] {
        // (its worker waits before its first file)
        let hold = crate::cmd::previews::hold_smart_previews();
        s.execute("library.smartPreviews", &json!({"ids": all, "background": true, "discard": discard})).unwrap();
        let smart = s.preview_build.clone().unwrap();
        let r = s.execute("library.clearPreviews", &json!({"rebuild": true})).unwrap();
        assert!(r["cleared"] == true && r["rebuild"]["queued"].is_u64(), "discard {discard}: it waits in line: {r}");
        assert!(smart.running() && !smart.cancel.load(Ordering::Relaxed), "discard {discard}: not stopped");
        drop(hold);
        let until = std::time::Instant::now() + Duration::from_secs(60);
        // (any command lets a waiting build start once the one before it is done)
        while !s.execute("activity.list", &json!({})).unwrap()["tasks"].as_array().unwrap().is_empty() {
            assert!(std::time::Instant::now() < until, "discard {discard}: the builds did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(smart.done.load(Ordering::Relaxed), ids.len(), "discard {discard}: every photo");
        assert_eq!(crate::smart::stats(&dir).0, if discard { 0 } else { ids.len() }, "discard {discard}");
        let now = s.execute("library.previewProgress", &json!({})).unwrap();
        assert_eq!((now["what"].as_str(), now["done"].as_u64()), (Some("previews"), Some(ids.len() as u64)), "discard {discard}: {now}");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #4689 (review of #4919): a catalog in memory opened after a library on disk (as an embedder of the engine
/// does) keeps no cache on disk: none is reported, and neither Remove Unused nor Clear touches the library's files.
#[test]
fn a_catalog_in_memory_after_a_library_on_disk_leaves_its_cache_alone() {
    use lightcraft_catalog::MemStore;
    let (mut s, root, ids) = library("to-memory", 1);
    build(&mut s, &ids);
    let thumbs = s.library.as_ref().unwrap().thumbs_dir();
    let before = pictures(&thumbs);
    assert!(!before.is_empty());
    // (old enough for Remove Unused to take, were it to look)
    age(&before, Duration::from_secs(2 * 24 * 3600));
    let stores = crate::library::LibraryStores {
        dir: "memory-library".into(),
        catalog: Box::new(MemStore::new()),
        files: Box::new(MemStore::new()),
        on_disk: false,
    };
    s.open_library_in(stores, false).unwrap();
    let info = s.execute("library.previewCacheInfo", &json!({"wait": true})).unwrap();
    assert_eq!(info["disk"], false, "{info}");
    assert!(s.execute("library.prunePreviews", &json!({"wait": true})).is_err(), "no cache on disk to look through");
    for wait in [false, true] {
        let r = s.execute("library.clearPreviews", &json!({"wait": wait})).unwrap();
        assert_eq!((r["cleared"].as_bool(), r["deleting"].as_bool()), (Some(true), Some(false)), "{r}");
    }
    assert_eq!(pictures(&thumbs), before, "the library's cache is as it was");
    assert!(!thumbs.join(".lightcraft-clearing").exists(), "and not marked as cleared");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}
