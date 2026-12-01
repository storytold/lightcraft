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
    // (enough files that the first deleting still runs when the second clear comes)
    let shard = thumbs.join("ab");
    std::fs::create_dir_all(&shard).unwrap();
    for i in 0..3000u32 {
        std::fs::write(shard.join(format!("ab{i:030x}.{}", lightcraft_preview::disk::EXT)), b"x").unwrap();
    }
    let mut files = pictures(&thumbs);
    files.extend(std::fs::read_dir(&shard).unwrap().map(|e| e.unwrap().path()));
    age(&files, Duration::from_secs(60));

    let r = s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!(r["deleting"], true, "{r}");
    assert!(s.preview_cache_busy(), "the first deleting runs");
    build(&mut s, &ids[..1]);
    let r = s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_eq!(r["deleting"], true, "{r}");
    wait_idle(&s);
    let info = s.execute("library.previewCacheInfo", &json!({"wait": true})).unwrap();
    assert_eq!(info["clearing"], false, "both clears' files were deleted: {info}");
    assert!(pictures(&thumbs).is_empty(), "nothing of before either clear is left");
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
    let sweep = |unused_for| {
        let _ = std::fs::remove_file(thumbs.join(".lightcraft-swept"));
        crate::thumbs_sweep::sweep(disk, s.sweep_photos(), unused_for, &|| false, &|_, _| {}).unwrap();
        disk.sweep_due(week)
    };
    assert!(sweep(crate::thumbs_sweep::UNUSED_FOR + Duration::from_secs(3600)), "a narrower pass: the weekly sweep is still due");
    assert!(!sweep(crate::thumbs_sweep::UNUSED_FOR), "the weekly sweep's own pass marks it done");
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
