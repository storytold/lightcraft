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
