//! Tasks waiting in line for their lane (see `crate::activity`), with the preview builds.
//!
//! Scenarios, in the words of an agent building previews for several shoots:
//!
//! * Build Previews while a build runs: without `queue` it is refused, as it always was. With `queue` it waits
//!   behind the build, `activity.list` says it is next, and it builds the photos chosen when it was asked.
//! * It starts by itself when the build ahead of it ends.
//! * `activity.cancel` on it takes it out of the line: it never runs; `all` empties the line.
//! * The line is bounded.
//! * Another library: nothing waits for it.
//!
//! These go through commands and `activity.list` only, so that they describe what a control or MCP client sees.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::Session;
use crate::activity::{Cancel, MAX_WAITING, TaskGuard};
use crate::cmd::previews::{FollowUp, PreviewBuild};

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-task-queue-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A preview build that holds the lane until [`release`]: its row runs, and the build reads as unfinished.
struct Hold {
    _row: TaskGuard,
    build: Arc<PreviewBuild>,
}

fn hold(s: &mut Session) -> Hold {
    let build = Arc::new(PreviewBuild::default());
    s.preview_build = Some(build.clone());
    Hold { _row: s.activity.start("previews", "Building previews", Cancel::Yes), build }
}

/// The held build ends as a real one does: finished first, then its row goes.
fn release(h: Hold) {
    h.build.finished.store(true, Ordering::Release);
    drop(h);
}

/// Wait (at most a minute) until no task runs or waits.
fn settle(s: &mut Session) {
    let t0 = std::time::Instant::now();
    loop {
        // any command lets a waiting task whose lane is free start (the app's frame loop does too)
        let rows = tasks(s);
        if rows.is_empty() {
            return;
        }
        assert!(t0.elapsed().as_secs() < 60, "tasks still listed: {rows:?}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn tasks(s: &mut Session) -> Vec<Value> {
    s.execute("activity.list", &json!({})).unwrap()["tasks"].as_array().cloned().unwrap_or_default()
}

fn build_ids(s: &Session, n: usize) -> Vec<u64> {
    s.catalog.photos().take(n).map(|p| p.id.0).collect()
}

/// Given a preview build running and two photos chosen, when Build Previews is asked for with `queue`, then it waits
/// behind the build, first in line, with nothing done. When other photos are chosen meanwhile and the build ahead
/// ends, then it starts by itself and builds the two photos chosen when it was asked.
#[test]
fn a_build_asked_for_while_one_runs_waits_behind_it_and_builds_the_photos_chosen_then() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 3);
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let h = hold(&mut s);
    let r = s.execute("library.buildPreviews", &json!({"edge": 256, "queue": true})).unwrap();
    let id = r["queued"].as_u64().expect("an id while it waits");
    assert_eq!(r["place"], 1);
    let rows = tasks(&mut s);
    assert_eq!(rows.len(), 2, "the running build, then the waiting one: {rows:?}");
    assert_eq!(rows[1]["id"], id);
    assert_eq!((rows[1]["waiting"].as_bool(), rows[1]["place"].as_u64(), rows[1]["lane"].as_str()), (Some(true), Some(1), Some("previews")));
    assert_eq!((rows[1]["done"].as_u64(), rows[1]["total"].as_u64()), (Some(0), Some(0)));
    assert_eq!(rows[1]["label"], "Building previews");
    assert_eq!((rows[0]["waiting"].as_bool(), rows[0]["place"].as_u64()), (Some(false), Some(0)), "the running one is not in line");
    s.execute("library.select", &json!({"ids": [ids[2]]})).unwrap();
    release(h);
    settle(&mut s);
    let progress = s.execute("library.previewProgress", &json!({})).unwrap();
    assert_eq!((progress["total"].as_u64(), progress["done"].as_u64()), (Some(2), Some(2)), "{progress}");
    // the journal has the call that asked for it, once: starting it was not a second call
    assert_eq!(s.journal.iter().filter(|(c, _)| c == "library.buildPreviews").count(), 1, "{:?}", s.journal);
}

/// Given a preview build running, when a build is asked for without `queue`, then it is refused as before, and
/// nothing waits.
#[test]
fn a_build_asked_for_while_one_runs_is_refused_unless_it_asks_to_queue() {
    let mut s = Session::with_demo();
    let h = hold(&mut s);
    let e = s.execute("library.buildPreviews", &json!({"edge": 256})).unwrap_err().to_string();
    assert!(e.contains("a preview build is already running"), "{e}");
    let e = s.execute("library.buildPreviews", &json!({"edge": 256, "queue": false})).unwrap_err().to_string();
    assert!(e.contains("a preview build is already running"), "{e}");
    assert_eq!(tasks(&mut s).len(), 1, "only the running build is listed");
    release(h);
    assert!(tasks(&mut s).is_empty());
}

/// Given no build running, when a build is asked for with `queue`, then it starts at once, as one without it does.
#[test]
fn a_build_that_asks_to_queue_starts_at_once_when_nothing_is_ahead_of_it() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 2);
    let r = s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true, "wait": true})).unwrap();
    assert!(r.get("queued").is_none(), "{r}");
    assert_eq!((r["total"].as_u64(), r["done"].as_u64()), (Some(2), Some(2)), "{r}");
}

/// Given a build waiting behind another, when `activity.cancel` is asked for it, then it leaves the line and never
/// runs.
#[test]
fn a_waiting_build_taken_out_of_the_line_never_runs() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let h = hold(&mut s);
    let held = h.build.clone();
    let id = s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap()["queued"].as_u64().unwrap();
    assert_eq!(s.execute("activity.cancel", &json!({"id": id})).unwrap()["cancelled"], 1);
    assert_eq!(tasks(&mut s).len(), 1, "only the running build is left");
    assert!(s.execute("activity.cancel", &json!({"id": id})).is_err(), "it is gone: an unknown id");
    release(h);
    settle(&mut s);
    assert!(s.preview_build.as_ref().is_some_and(|b| Arc::ptr_eq(b, &held)), "no build started after the held one");
}

/// Given builds waiting, when every task is cancelled, then the line is empty and the count includes the waiting ones,
/// so that nothing starts as soon as the running build stops.
#[test]
fn cancelling_every_task_empties_the_line() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let h = hold(&mut s);
    let held = h.build.clone();
    for _ in 0..2 {
        s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    }
    assert_eq!(tasks(&mut s).len(), 3);
    assert_eq!(s.execute("activity.cancel", &json!({"all": true})).unwrap()["cancelled"], 3, "the running one and the two waiting");
    assert_eq!(tasks(&mut s).len(), 1, "only the running (stopping) build is listed");
    release(h);
    settle(&mut s);
    assert!(s.preview_build.as_ref().is_some_and(|b| Arc::ptr_eq(b, &held)), "nothing started after it");
}

/// Given a full line, when one more build is asked for, then it is refused and says why; the line is as it was.
#[test]
fn the_line_is_bounded() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let h = hold(&mut s);
    for place in 1..=MAX_WAITING {
        let r = s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
        assert_eq!(r["place"].as_u64(), Some(place as u64));
    }
    let e = s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap_err().to_string();
    assert!(e.contains(&MAX_WAITING.to_string()), "{e}");
    assert_eq!(tasks(&mut s).len(), MAX_WAITING + 1);
    s.execute("activity.cancel", &json!({"all": true})).unwrap();
    release(h);
}

/// Build Smart Previews in the background waits in the same line (one preview build at a time).
#[test]
fn smart_previews_wait_behind_a_preview_build() {
    let dir = temp_dir("smart");
    let mut s = Session::new();
    s.open_library(&dir, true).unwrap();
    let ids = build_ids(&s, 2);
    let h = hold(&mut s);
    let e = s.execute("library.smartPreviews", &json!({"ids": ids, "background": true})).unwrap_err().to_string();
    assert!(e.contains("already running"), "{e}");
    let r = s.execute("library.smartPreviews", &json!({"ids": ids, "background": true, "queue": true})).unwrap();
    assert!(r["queued"].is_u64(), "{r}");
    let rows = tasks(&mut s);
    assert_eq!(
        (rows[1]["kind"].as_str(), rows[1]["waiting"].as_bool(), rows[1]["lane"].as_str()),
        (Some("smartPreviews"), Some(true), Some("previews"))
    );
    release(h);
    settle(&mut s);
    let progress = s.execute("library.previewProgress", &json!({})).unwrap();
    // (the demo photos aren't files, so it has nothing to build: that it ran at all is what counts)
    assert_eq!(progress["what"], "smart previews", "{progress}");
    assert_eq!(progress["running"], false, "{progress}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two builds waiting, the first of which can't start (here: it was asked for a size no build accepts, as if what it
/// needs went away while it waited): the second still runs.
#[test]
fn a_build_that_can_not_start_does_not_hold_up_the_line() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let h = hold(&mut s);
    let bad = crate::activity::Request { command: "library.buildPreviews".into(), params: json!({"size": "huge"}) };
    s.activity.enqueue("previews", "Building previews", bad).unwrap();
    s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    release(h);
    settle(&mut s);
    let progress = s.execute("library.previewProgress", &json!({})).unwrap();
    assert_eq!((progress["total"].as_u64(), progress["done"].as_u64()), (Some(1), Some(1)), "{progress}");
}

/// `queue` with `wait` while a build runs: the call can't both wait in line and return when the build is done.
#[test]
fn a_build_that_would_wait_for_its_turn_and_its_end_is_refused() {
    let mut s = Session::with_demo();
    let h = hold(&mut s);
    let e = s.execute("library.buildPreviews", &json!({"edge": 256, "queue": true, "wait": true})).unwrap_err().to_string();
    assert!(e.contains("wait"), "{e}");
    assert_eq!(tasks(&mut s).len(), 1);
    release(h);
}

/// Given a build waiting and one still running, when another library is opened, then nothing waits any more: the
/// build asked for was about the old library's photos.
#[test]
fn another_library_drops_what_waits() {
    let dir = temp_dir("switch");
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let h = hold(&mut s);
    s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    assert_eq!(tasks(&mut s).len(), 2);
    s.open_library(&dir, false).unwrap();
    let rows = tasks(&mut s);
    assert_eq!(rows.len(), 1, "only the old library's running build: {rows:?}");
    assert_eq!(rows[0]["waiting"], false);
    release(h);
    settle(&mut s);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a build that ended and a build waiting behind it, when the next command starts the waiting one before the
/// app announced the first, then the first is kept (once, with its counts) for the frontend to announce, and the
/// new build is the current one.
#[test]
fn a_build_replaced_by_the_one_waiting_behind_it_is_kept_until_it_is_announced() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let h = hold(&mut s);
    let first = h.build.clone();
    first.done.store(2, Ordering::Relaxed);
    first.failed.store(1, Ordering::Relaxed);
    s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    release(h);
    tasks(&mut s); // the command that ends up starting the waiting build
    assert!(s.preview_build.as_ref().is_some_and(|b| !Arc::ptr_eq(b, &first)), "the waiting build is the current one");
    let kept = s.take_unreported_builds();
    assert_eq!(kept.len(), 1);
    assert!(Arc::ptr_eq(&kept[0], &first));
    assert_eq!((kept[0].done.load(Ordering::Relaxed), kept[0].failed.load(Ordering::Relaxed)), (2, 1));
    assert!(s.take_unreported_builds().is_empty(), "once");
    settle(&mut s);
}

#[test]
fn explicit_takeover_keeps_a_draining_builds_failures_until_it_finishes() {
    for (deferred, cancelled) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut s = Session::new();
        let build = Arc::new(PreviewBuild { background: true, total: 2, ..Default::default() });
        build.deferred_for_visibility.store(deferred, Ordering::Relaxed);
        s.preview_build = Some(build.clone());
        if cancelled {
            s.execute("library.cancelPreviews", &json!({})).unwrap();
        }

        let params = json!({"ids": [], "wait": true});
        s.execute("library.buildPreviews", &params).unwrap();
        let replacement = s.preview_build.clone().unwrap();
        assert!(!Arc::ptr_eq(&replacement, &build));
        assert!(s.take_unreported_builds().is_empty(), "the displaced build is still draining");

        s.execute("library.buildPreviews", &params).unwrap();
        let ready = s.take_unreported_builds();
        assert_eq!(ready.len(), 1);
        assert!(Arc::ptr_eq(&ready[0], &replacement), "a finished result can pass a draining build");

        build.done.store(1, Ordering::Relaxed);
        build.failed.store(1, Ordering::Relaxed);
        build.finished.store(true, Ordering::Release);
        let kept = s.take_unreported_builds();
        assert_eq!(kept.len(), 1);
        assert!(Arc::ptr_eq(&kept[0], &build));
        assert_eq!(kept[0].failed.load(Ordering::Relaxed), 1);
        assert!(s.take_unreported_builds().is_empty(), "each result is returned once");
    }
}

#[test]
fn displaced_builds_keep_separate_finished_and_draining_capacity() {
    let mut s = Session::new();
    let builds: Vec<_> = (0..34).map(|total| Arc::new(PreviewBuild { total, ..Default::default() })).collect();
    // Queue 16 finished builds and 17 draining builds, so the oldest draining build is evicted.
    for build in &builds[..33] {
        build.finished.store(build.total < 16, Ordering::Release);
        s.keep_unreported_build(build.clone());
    }

    // Two retained builds finish before the next insertion and displace the two oldest finished results.
    for build in &builds[17..19] {
        build.finished.store(true, Ordering::Release);
    }
    s.keep_unreported_build(builds[33].clone());

    let report_totals = |s: &mut Session| s.take_unreported_builds().into_iter().map(|build| build.total).collect::<Vec<_>>();
    assert_eq!(report_totals(&mut s), (2..16).chain(17..19).collect::<Vec<_>>());
    assert!(report_totals(&mut s).is_empty());

    for build in &builds[16..] {
        build.finished.store(true, Ordering::Release);
    }
    assert_eq!(report_totals(&mut s), (19..34).collect::<Vec<_>>());
    assert!(report_totals(&mut s).is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn worker_spawn_failures_leave_the_current_result_available_once() {
    let dir = temp_dir("spawn-failure");
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    let h = hold(&mut s);
    let first = h.build.clone();
    release(h);

    for command in ["library.buildPreviews", "library.smartPreviews"] {
        crate::cmd::previews::test_gate::fail_next_spawn();
        let err = s.execute(command, &json!({"ids": [], "background": true})).unwrap_err();
        assert!(err.to_string().contains("could not start"), "{err}");
        assert!(s.preview_build.as_ref().is_some_and(|b| Arc::ptr_eq(b, &first)));
        assert!(s.take_unreported_builds().is_empty());
    }

    s.execute("library.buildPreviews", &json!({"ids": [], "wait": true})).unwrap();
    let kept = s.take_unreported_builds();
    assert_eq!(kept.len(), 1);
    assert!(Arc::ptr_eq(&kept[0], &first));
    assert!(s.take_unreported_builds().is_empty());
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// A build the frontend announced already is not kept when the next one replaces it.
#[test]
fn a_build_that_was_announced_is_not_kept_when_the_next_one_replaces_it() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let h = hold(&mut s);
    h.build.reported.store(true, Ordering::Relaxed);
    s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    release(h);
    tasks(&mut s);
    assert!(s.take_unreported_builds().is_empty());
    settle(&mut s);
}

/// Given a build that ended and a build waiting in line behind it that has not been started yet, when Build Previews is
/// asked for without `queue`, then it is refused, as it is while a build runs: it does not start ahead of the one
/// waiting, which the line starts after this command.
#[test]
fn a_build_asked_for_without_queue_does_not_go_ahead_of_one_waiting_in_line() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let running = hold(&mut s);
    s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap()["queued"].as_u64().expect("it waits");
    // the build ends, and nothing has started the one waiting yet (no command or frame since)
    release(running);
    let refused = s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256})).unwrap_err().to_string();
    assert!(refused.contains("preview build"), "{refused}");
    settle(&mut s);
}

/// Given a build running and two builds waiting behind it, when the build ends, then both start in turn, each one when
/// the lane is free (the line is not "ahead" of the build it is starting).
#[test]
fn builds_waiting_in_line_all_start_in_turn() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 1);
    let running = hold(&mut s);
    for _ in 0..2 {
        s.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap()["queued"].as_u64().expect("it waits");
    }
    release(running);
    settle(&mut s);
    // the held build, and the first of the two, were replaced by the next: three builds ran in all
    assert_eq!(s.take_unreported_builds().len(), 2, "both waiting builds started");
}

/// Given a build that another job's row shows (`row: false`), when others wait in line, then they keep their places
/// until it ends, though no row holds the lane, and are built after it.
#[test]
fn builds_wait_for_one_without_a_row_of_its_own() {
    let mut s = Session::with_demo();
    let ids = build_ids(&s, 2);
    let rowless = Arc::new(PreviewBuild::default());
    s.preview_build = Some(rowless.clone());
    for id in &ids {
        let r = s.execute("library.buildPreviews", &json!({"ids": [id], "edge": 256, "queue": true})).unwrap();
        assert!(r["queued"].is_u64(), "{r}");
    }
    assert_eq!(tasks(&mut s).len(), 2, "both still wait");
    rowless.finished.store(true, Ordering::Release);
    settle(&mut s);
    let last = s.preview_build.clone().unwrap();
    assert_eq!((last.total, last.done.load(Ordering::Relaxed)), (1, 1));
    assert_eq!(s.take_unreported_builds().len(), 2, "the one without a row and the first of the two");
}

/// Given ended builds whose follow-ups wait in line and which no frontend has announced yet, when the library is
/// switched or every task cancelled, then they no longer say that a build follows.
#[test]
fn a_build_promises_no_follow_up_that_was_dropped_from_the_line() {
    let dir = temp_dir("dropped-follow-up");
    let mut s = Session::new().with_fs();
    for switch in [true, false] {
        let builds = [1, 2].map(|id| {
            let build = Arc::new(PreviewBuild { total: 1, ..Default::default() });
            build.outdated.lock().unwrap().push(id);
            build.finished.store(true, Ordering::Release);
            s.follow_ups.push(FollowUp { build: build.clone(), edge: Some(256), force: false });
            build
        });
        // (one was replaced by the other, and another task has the lane)
        s.keep_unreported_build(builds[0].clone());
        s.preview_build = Some(builds[1].clone());
        let row = s.activity.start("previews", "Building previews", Cancel::Yes);
        s.start_waiting();
        assert_eq!(tasks(&mut s).len(), 3, "both follow-ups wait");
        assert_eq!(builds.each_ref().map(|b| b.again()), [1, 1]);
        if switch {
            s.open_library(&dir, true).unwrap();
        } else {
            s.execute("activity.cancel", &json!({"all": true})).unwrap();
        }
        assert_eq!(tasks(&mut s).len(), 1, "switched: {switch}");
        assert_eq!(builds.each_ref().map(|b| b.again()), [0, 0], "switched: {switch}");
        assert!(!s.take_unreported_builds().is_empty(), "still to be announced");
        s.preview_build = None;
        drop(row);
    }
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

/// Given an ended build whose follow-up waits in line, when the user takes that one row out of the line by its id, then
/// that build no longer says that its photos follow, and the other build's follow-up is left alone.
#[test]
fn a_build_promises_no_follow_up_that_was_cancelled_in_the_line() {
    let mut s = Session::new().with_fs();
    let ended = |s: &mut Session| {
        let build = Arc::new(PreviewBuild { total: 1, ..Default::default() });
        build.outdated.lock().unwrap().push(1);
        build.finished.store(true, Ordering::Release);
        s.follow_ups.push(FollowUp { build: build.clone(), edge: Some(256), force: false });
        build
    };
    let [first, second] = [(); 2].map(|()| ended(&mut s));
    // (another task has the lane, so that both follow-ups wait in line)
    let row = s.activity.start("previews", "Building previews", Cancel::Yes);
    s.start_waiting();
    let waiting = tasks(&mut s);
    assert_eq!(waiting.len(), 1 + 2, "both follow-ups wait");
    assert_eq!([first.again(), second.again()], [1, 1]);
    // (the last in line, so that the id picks the build it belongs to)
    let id = waiting.last().and_then(|t| t["id"].as_u64()).expect("a waiting row");
    s.execute("activity.cancel", &json!({"id": id})).unwrap();
    assert_eq!(tasks(&mut s).len(), 1 + 1);
    assert_eq!([first.again(), second.again()], [1, 0], "only the build whose follow-up was cancelled stops promising it");
    assert_eq!(s.queued_follow_ups.len(), 1);
    // an id that is no waiting task any more changes nothing
    assert!(s.execute("activity.cancel", &json!({"id": id})).is_err());
    assert_eq!(first.again(), 1);
    drop(row);
}

/// Given an ended build whose follow-up waits in line, when the follow-up's worker can't start, then the build no longer
/// says that its photos follow.
#[test]
fn a_build_promises_no_follow_up_that_could_not_start() {
    let mut s = Session::with_demo();
    let build = Arc::new(PreviewBuild { total: 1, ..Default::default() });
    build.outdated.lock().unwrap().extend(build_ids(&s, 1));
    build.finished.store(true, Ordering::Release);
    s.follow_ups.push(FollowUp { build: build.clone(), edge: Some(256), force: false });
    let row = s.activity.start("previews", "Building previews", Cancel::Yes);
    s.start_waiting();
    assert_eq!(build.again(), 1);
    drop(row);
    crate::cmd::previews::test_gate::fail_next_spawn();
    s.start_waiting();
    assert!(s.queued_follow_ups.is_empty());
    assert_eq!(build.again(), 0, "a follow-up that could not start is not announced");
    settle(&mut s);
}

/// The photos a build set aside (a camera profile was saved meanwhile) are built again once it has ended, whatever its
/// size; not when it was stopped, nor after every task was cancelled, nor in the library opened after it.
#[test]
fn photos_set_aside_are_built_again_unless_the_build_was_stopped_or_its_library_closed() {
    let dir = temp_dir("follow-up");
    let mut s = Session::new().with_fs();
    let ended = |s: &mut Session, edge: Option<usize>, between: &dyn Fn(&mut Session, &PreviewBuild)| {
        let build = Arc::new(PreviewBuild { total: 1, ..Default::default() });
        build.outdated.lock().unwrap().push(1);
        s.follow_ups.push(FollowUp { build: build.clone(), edge, force: false });
        // (another task has the lane, so that what is asked for waits in line)
        let _row = s.activity.start("previews", "Building previews", Cancel::Yes);
        assert_eq!(tasks(s).len(), 1, "nothing follows a build that still runs");
        between(s, &build);
        build.finished.store(true, Ordering::Release);
        s.start_waiting();
        let waiting = tasks(s).len() - 1;
        s.activity.library_changed();
        assert_eq!(tasks(s).len(), 1, "asked for once");
        waiting
    };
    for edge in [Some(256), None] {
        assert_eq!(ended(&mut s, edge, &|_, _| ()), 1, "{edge:?}");
        assert_eq!(ended(&mut s, edge, &|_, build| build.cancel.store(true, Ordering::Relaxed)), 0, "{edge:?}");
        let cancel_all = |s: &mut Session, build: &PreviewBuild| {
            build.finished.store(true, Ordering::Release);
            assert_eq!(s.execute("activity.cancel", &json!({"all": true})).unwrap()["cancelled"], 2, "the row there is, and the rest");
            assert_eq!(build.again(), 0, "nothing follows any more");
        };
        assert_eq!(ended(&mut s, edge, &cancel_all), 0, "{edge:?}");
        // one that still runs, without a row to stop it by
        let cancel_running = |s: &mut Session, build: &PreviewBuild| {
            assert_eq!(s.execute("activity.cancel", &json!({"all": true})).unwrap()["cancelled"], 2);
            assert!(build.cancel.load(Ordering::Relaxed));
        };
        assert_eq!(ended(&mut s, edge, &cancel_running), 0, "{edge:?}");
        let other = dir.join(format!("{edge:?}").replace(['(', ')'], ""));
        let switch = |s: &mut Session, build: &PreviewBuild| {
            assert_eq!(build.again(), 1);
            s.open_library(&other, true).unwrap();
            assert_eq!(build.again(), 0, "it runs on, but doesn't announce what won't follow");
        };
        assert_eq!(ended(&mut s, edge, &switch), 0, "{edge:?}");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}
