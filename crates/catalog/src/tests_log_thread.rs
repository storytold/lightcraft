//! PERF-STEP-STALL: the catalog log's own thread ([`crate::log_writer`]). Appends return at once
//! however slow the drive is; everything handed over is written in order; a write that fails is
//! held, reported and retried, never dropped, and the log never has a gap.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::fault::{self, Step};
use crate::store::{FsStore, Store};

const LOG: &str = "catalog.log";

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-log-thread-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Appends are written by the thread in order; a read through the store sees every one; a cut
/// and a replace come after the appends before them; dropping the store writes what is left.
#[test]
fn appends_are_written_in_order_and_cuts_and_replaces_come_after_them() {
    let dir = temp_dir("order");
    let mut store = FsStore::open(&dir).unwrap();
    let mut want = Vec::new();
    for i in 0..200u32 {
        let line = format!("{i}\n");
        store.append(LOG, line.as_bytes()).unwrap();
        want.extend_from_slice(line.as_bytes());
        if i % 50 == 0 {
            assert_eq!(store.read(LOG).unwrap().unwrap(), want, "all of it, through the store");
        }
    }
    store.flush().unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), want, "all of it, in the file");
    store.truncate(LOG, 4).unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"0\n1\n");
    // never longer than it is
    store.truncate(LOG, 400).unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"0\n1\n");
    store.append(LOG, b"x\n").unwrap();
    store.write_atomic(LOG, b"tail\n").unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"tail\n");
    store.append(LOG, b"more\n").unwrap();
    drop(store);
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"tail\nmore\n");
    let _ = std::fs::remove_dir_all(&dir);
}

/// (a) Each sync takes 300 ms: 100 appends still return at once, and a flush then finds all of
/// them in the file (before, each append waited for its own sync: 30 s for these).
#[test]
fn an_append_never_waits_for_a_slow_sync() {
    let dir = temp_dir("slow");
    let mut store = FsStore::open(&dir).unwrap();
    store.append(LOG, b"first\n").unwrap();
    let syncs = Arc::new(AtomicUsize::new(0));
    let n = syncs.clone();
    fault::install(
        &dir,
        Arc::new(move |step| {
            if step == Step::Sync {
                n.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(300));
            }
            Ok(())
        }),
    );
    let mut want = b"first\n".to_vec();
    let mut slowest = Duration::ZERO;
    for i in 0..100u32 {
        let line = format!("{i}\n");
        let t = Instant::now();
        store.append(LOG, line.as_bytes()).unwrap();
        slowest = slowest.max(t.elapsed());
        want.extend_from_slice(line.as_bytes());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(slowest < Duration::from_millis(50), "an append waited {slowest:?}");
    store.flush().unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), want);
    // batched: far fewer syncs than appends
    assert!(syncs.load(Ordering::SeqCst) < 50, "{} syncs", syncs.load(Ordering::SeqCst));
    fault::remove(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A caller can queue a flush even while the log thread is still syncing.
#[test]
fn a_deferred_flush_can_be_requested_during_a_sync() {
    let dir = temp_dir("deferred-flush");
    let mut store = FsStore::open(&dir).unwrap();
    let (release, resume) = std::sync::mpsc::channel::<()>();
    let resume = std::sync::Mutex::new(Some(resume));
    fault::install(
        &dir,
        Arc::new(move |step| {
            if step == Step::Sync
                && let Some(resume) = resume.lock().unwrap().take()
            {
                resume.recv_timeout(Duration::from_secs(20)).map_err(std::io::Error::other)?;
            }
            Ok(())
        }),
    );
    store.append(LOG, b"record\n").unwrap();
    let finish = store.flush_later().unwrap();
    release.send(()).unwrap();
    finish().unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"record\n");
    fault::remove(&dir);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (c) Writes fail for a while: what was handed over is held (reported, with the reason), later
/// appends are refused so the caller keeps them, and once writes work again the held bytes land,
/// in order, with no fragment of the failed attempts and no gap.
#[test]
fn a_failed_write_is_held_reported_and_retried() {
    let dir = temp_dir("fail");
    let mut store = FsStore::open(&dir).unwrap();
    store.append(LOG, b"0\n").unwrap();
    store.flush().unwrap();
    let fail = Arc::new(AtomicBool::new(true));
    let f = fail.clone();
    let log_path = dir.join(LOG);
    fault::install(
        &dir,
        Arc::new(move |step| {
            if f.load(Ordering::SeqCst) && step == fault::Step::Sync {
                // Inject the torn tail before the failed sync returns. Writing it from the test
                // thread races a successful retry and can append a foreign tail after that retry.
                use std::io::Write;
                std::fs::OpenOptions::new().append(true).open(&log_path)?.write_all(b"{\"seq\":")?;
                Err(std::io::Error::other("disk full (test)"))
            } else {
                Ok(())
            }
        }),
    );
    // (one append: the log thread can fail the first before a second arrives, and then refuses it)
    store.append(LOG, b"1\n2\n").unwrap();
    wait_until("the failure is published", || store.unwritten().is_some());
    let (held, why) = store.unwritten().unwrap();
    assert!(why.contains("disk full"), "{why}");
    assert!(held >= 1, "{held}");
    let refused = store.append(LOG, b"3\n");
    assert!(refused.is_err(), "refused while held");
    assert!(store.flush().is_err(), "a flush says it isn't written");
    assert!(store.flush_later().unwrap()().is_err(), "the waiting worker gets the failure");
    // a read through the store still sees what was handed over
    assert_eq!(store.read(LOG).unwrap().unwrap(), b"0\n1\n2\n");
    // a cut within what is held keeps it (the journal cuts back to its own length on an error)
    store.truncate(LOG, 6).unwrap();
    assert_eq!(store.read(LOG).unwrap().unwrap(), b"0\n1\n2\n");
    // The failed sync injected a fragment: the retry must remove it before writing the held bytes.
    fail.store(false, Ordering::SeqCst);
    wait_until("retried on its own", || store.unwritten().is_none());
    store.append(LOG, b"3\n").unwrap();
    store.flush().unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"0\n1\n2\n3\n");
    fault::remove(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log longer than the thread wrote is cut back only when a write of its own failed (that
/// fragment is its own). A failure that never touched the file (here the write step, as a folder
/// refused while another is put at the path) leaves the log it finds alone: it may be another
/// folder's, and cutting it would corrupt it.
#[test]
fn a_log_longer_than_the_thread_wrote_is_not_cut_unless_its_own_write_failed() {
    let dir = temp_dir("not-torn");
    let mut store = FsStore::open(&dir).unwrap();
    store.append(LOG, b"0\n").unwrap();
    store.flush().unwrap();
    let fail = Arc::new(AtomicBool::new(true));
    let f = fail.clone();
    fault::install(
        &dir,
        Arc::new(
            move |step| if f.load(Ordering::SeqCst) && step == fault::Step::Write { Err(std::io::Error::other("refused (test)")) } else { Ok(()) },
        ),
    );
    store.append(LOG, b"1\n").unwrap();
    wait_until("the failure is published", || store.unwritten().is_some());
    let theirs = b"0\nrecords of another log\n";
    std::fs::write(dir.join(LOG), theirs).unwrap();
    fail.store(false, Ordering::SeqCst);
    wait_until("looked at again", || store.unwritten().is_some_and(|(_, why)| why.contains("another file")));
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), theirs, "left as it was found");
    fault::remove(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (b, c) Through the journal: ops appended while the drive is slow or failing all reopen, and a
/// journal over a log that failed has no gap (no damage on load).
#[test]
fn the_journal_reopens_every_op_after_a_slow_then_failing_drive() {
    use crate::{Catalog, Journal, Op, Photo, PhotoId, Source};
    let dir = temp_dir("journal");
    let (mut j, mut c, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    let fail = Arc::new(AtomicBool::new(false));
    let f = fail.clone();
    fault::install(
        &dir,
        Arc::new(move |step| {
            if f.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("network share dropped (test)"));
            }
            if step == Step::Sync {
                std::thread::sleep(Duration::from_millis(40));
            }
            Ok(())
        }),
    );
    let mut queued: Vec<Op> = Vec::new();
    for id in 1..=60u64 {
        if id == 20 {
            fail.store(true, Ordering::SeqCst);
        }
        if id == 40 {
            fail.store(false, Ordering::SeqCst);
        }
        let p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 4, 3, "2026-11-02");
        let op = Op::AddPhoto { photo: Box::new(p) };
        c.apply(op.clone()).unwrap();
        queued.push(op);
        // as the engine does: a failed append keeps its ops queued for the next one
        if j.append(&queued).is_ok() {
            queued.clear();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    wait_until("everything written", || {
        if !queued.is_empty() && j.append(&queued).is_ok() {
            queued.clear();
        }
        queued.is_empty() && j.unwritten().is_none()
    });
    j.flush().unwrap();
    let expect = c.to_snapshot();
    drop(j);
    fault::remove(&dir);
    let (_, again, report): (_, Catalog, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert!(report.damaged.is_none(), "{report:?}");
    assert_eq!(again.to_snapshot(), expect);
    assert_eq!(again.len(), 60);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sync that fails leaves the written bytes past the synced length in the file; a cut to exactly
/// that length removes them from the file too, so they never come back on the next open (review
/// of #3557).
#[test]
fn a_cut_to_the_synced_length_removes_bytes_a_failed_sync_left() {
    let dir = temp_dir("cut-synced");
    let mut store = FsStore::open(&dir).unwrap();
    store
        .append(
            LOG, b"0
",
        )
        .unwrap();
    store.flush().unwrap();
    fault::install(&dir, Arc::new(|step| if step == Step::Sync { Err(std::io::Error::other("sync failed (test)")) } else { Ok(()) }));
    store
        .append(
            LOG, b"1
",
        )
        .unwrap();
    wait_until("the failure is published", || store.unwritten().is_some());
    assert_eq!(
        std::fs::read(dir.join(LOG)).unwrap(),
        b"0
1
",
        "written, not synced"
    );
    store.truncate(LOG, 2).unwrap();
    fault::remove(&dir);
    drop(store);
    assert_eq!(
        std::fs::read(dir.join(LOG)).unwrap(),
        b"0
"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #2637: the log thread reads and writes the journal as the synchronous store does. A link put at
/// `catalog.log` while the thread holds it is refused: the file it points to isn't read, and a record handed over
/// meanwhile is held for the next write (none is lost); with the real file back it is all there.
#[cfg(any(unix, windows))]
#[test]
fn the_log_thread_never_reads_through_a_link_at_the_journal() {
    let dir = temp_dir("read-link");
    let mut store = FsStore::open(&dir).unwrap();
    store.append(LOG, b"0\n").unwrap();
    store.flush().unwrap();
    let victim = dir.join("victim.txt");
    // as long as the journal, so the length check alone would not keep the thread from appending to it
    std::fs::write(&victim, b"p\n").unwrap();
    let real = dir.join("real.log");
    std::fs::rename(dir.join(LOG), &real).unwrap();
    if let Err(e) = crate::safe_file::plant_link(&victim, &dir.join(LOG)) {
        lightcraft_testkit::skip!(System, "can't make a file link here: {e}");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    // handed over while the link is there: the thread can't write it, so it is held
    store.append(LOG, b"1\n").unwrap();
    let e = store.read(LOG).unwrap_err();
    assert!(e.to_string().contains("not a regular file"), "{e}");
    std::fs::remove_file(dir.join(LOG)).unwrap();
    std::fs::rename(&real, dir.join(LOG)).unwrap();
    assert_eq!(store.read(LOG).unwrap().unwrap(), b"0\n1\n", "the real journal and the held record, read again");
    store.flush().unwrap();
    assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"0\n1\n", "the held record, written to the real journal");
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Once a background snapshot is written, the log is replaced on its own thread: neither a poll nor an append waits for a
/// drive that stalls there, whether the log was opened before or not, and what is appended meanwhile stays in the log,
/// also when the replacement fails (review of #6905).
#[test]
fn the_log_is_replaced_after_a_snapshot_without_waiting_for_the_drive() {
    use crate::journal::Journal;
    use crate::{Album, AlbumId};
    let album = |id: u64| crate::Op::AddAlbum { album: Album::new(AlbumId(id), format!("Album {id}")) };
    for (opened, fails) in [(true, false), (true, true), (false, false), (false, true)] {
        let what = format!("opened {opened}, fails {fails}");
        let dir = temp_dir(&format!("reset-{opened}-{fails}"));
        let (mut j, mut cat, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        let add = |j: &mut Journal, cat: &mut crate::Catalog, id: u64| {
            let op = album(id);
            cat.apply(op.clone()).unwrap();
            j.append(std::slice::from_ref(&op)).unwrap();
        };
        add(&mut j, &mut cat, 1);
        j.flush().unwrap();
        if !opened {
            drop(j);
            (j, cat, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        }
        let whole = (j.log_records(), j.log_bytes());
        let (stalled, failing) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(fails)));
        let (s, f) = (stalled.clone(), failing.clone());
        let on = std::thread::current().id();
        fault::install(
            &dir,
            Arc::new(move |_| {
                assert_ne!(std::thread::current().id(), on, "the drive is waited for");
                let t = Instant::now();
                while s.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if f.load(Ordering::SeqCst) { Err(std::io::Error::other("the drive is gone (test)")) } else { Ok(()) }
            }),
        );
        j.snapshot_in_background(&cat).unwrap();
        wait_until("the snapshot is written", || j.snapshot_written());
        for _ in 0..3 {
            assert!(!j.poll().unwrap(), "{what}");
        }
        assert!(j.snapshot_running() && !j.wants_snapshot(), "{what}");
        assert_eq!((j.log_records(), j.log_bytes()), whole, "{what}: the log counts as whole");
        add(&mut j, &mut cat, 2);
        assert!(stalled.load(Ordering::SeqCst));
        stalled.store(false, Ordering::SeqCst);
        let mut polled = Ok(false);
        wait_until("the log is replaced", || {
            polled = j.poll();
            !matches!(polled, Ok(false))
        });
        assert_eq!(polled.is_err(), fails, "{what}");
        assert!(!j.snapshot_running());
        failing.store(false, Ordering::SeqCst);
        wait_until("the log is written", || j.flush().is_ok());
        assert_eq!(j.log_records(), if fails { 2 } else { 1 }, "{what}");
        assert_eq!(j.log_bytes(), std::fs::metadata(dir.join(LOG)).unwrap().len(), "{what}");
        fault::remove(&dir);
        drop(j);
        let (_, reopened, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        assert_eq!(reopened.albums().map(|a| a.id.0).collect::<Vec<_>>(), [1, 2], "{what}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A folder that takes new files isn't enough: the log itself must open for writing. And no file that is there already
/// is taken for the check's own.
#[test]
fn asking_whether_the_folder_takes_writes_opens_the_log_and_removes_no_other_file() {
    let dir = temp_dir("check-log");
    let mut store = FsStore::open(&dir).unwrap();
    let mut ask = || {
        let check = store.check_writes();
        let mut answer = None;
        wait_until("the answer", || {
            answer = check.poll();
            answer.is_some()
        });
        answer.unwrap()
    };
    std::fs::write(dir.join("catalog.check.tmp"), b"someone's").unwrap();
    ask().unwrap();
    assert_eq!(std::fs::read(dir.join("catalog.check.tmp")).unwrap(), b"someone's");
    // (a folder at the log's name can't be written, also by a user no file mode holds back)
    std::fs::create_dir(dir.join(LOG)).unwrap();
    assert!(ask().is_err());
    assert_eq!(std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains("check-")).count(), 0);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Whether the folder takes writes is asked without waiting for a drive that stalls, and the answer, either way, leaves
/// nothing behind: no record in the log, none held, no file.
#[test]
fn asking_whether_the_folder_takes_writes_waits_for_nothing_and_leaves_nothing() {
    for appended in [false, true] {
        let dir = temp_dir(&format!("check-{appended}"));
        let mut store = FsStore::open(&dir).unwrap();
        if appended {
            store.append(LOG, b"0\n").unwrap();
            store.flush().unwrap();
        }
        let files = || {
            let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
            names.sort();
            (names, std::fs::read(dir.join(LOG)).ok())
        };
        let before = files();
        let (stalled, failing) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        let (s, f) = (stalled.clone(), failing.clone());
        fault::install(
            &dir,
            Arc::new(move |_| {
                while s.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if f.load(Ordering::SeqCst) { Err(std::io::Error::other("the drive is gone (test)")) } else { Ok(()) }
            }),
        );
        for fails in [false, true] {
            stalled.store(true, Ordering::SeqCst);
            failing.store(fails, Ordering::SeqCst);
            let check = store.check_writes();
            assert!(check.poll().is_none(), "the drive hasn't answered");
            stalled.store(false, Ordering::SeqCst);
            let mut answer = None;
            wait_until("the answer", || {
                answer = check.poll();
                answer.is_some()
            });
            let answer = answer.unwrap();
            assert_eq!(answer.is_err(), fails, "{answer:?}");
            assert_eq!(files(), before);
            assert_eq!(store.unwritten(), None);
        }
        fault::remove(&dir);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A drive that stalls while it is asked whether it takes writes holds nothing else up: with the question dropped (a copy
/// that was cancelled), what was handed over is flushed, as quitting does, the next question is asked, and the store
/// closes. A thread that comes back to a dropped question makes no file (review of #6905).
#[test]
fn a_stalled_check_that_was_dropped_holds_up_no_flush_and_no_close() {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    let long = Duration::from_secs(20);
    let dir = temp_dir("check-stalled");
    let mut store = FsStore::open(&dir).unwrap();
    // (so that the log has its thread)
    store.append(LOG, b"0\n").unwrap();
    store.flush().unwrap();
    let (arrive, arrived) = channel::<()>();
    let (release, gate) = channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let went_on = Arc::new(AtomicBool::new(false));
    let passed = went_on.clone();
    fault::install(
        &dir,
        Arc::new(move |_| {
            let _ = arrive.send(());
            // (until `release` is dropped; the limit only ends a test that failed)
            let waited = gate.lock().unwrap().recv_timeout(long);
            passed.store(true, Ordering::SeqCst);
            if waited == Err(RecvTimeoutError::Timeout) { Err(std::io::Error::other("never released (test)")) } else { Ok(()) }
        }),
    );
    let cancelled = store.check_writes();
    arrived.recv_timeout(long).unwrap();
    drop(cancelled);
    store.flush().unwrap();
    assert!(!went_on.load(Ordering::SeqCst), "the flush waited for the drive");
    let again = store.check_writes();
    arrived.recv_timeout(long).unwrap();
    assert!(again.poll().is_none(), "the drive hasn't answered");
    let folder = store.folder().clone();
    drop(store);
    assert!(!went_on.load(Ordering::SeqCst), "closing waited for the drive");
    drop(release);
    let mut answer = None;
    wait_until("the answer", || {
        answer = again.poll();
        answer.is_some()
    });
    answer.unwrap().unwrap();
    // what the first thread does once the drive answers, with no one left to tell
    let synced = Arc::new(AtomicBool::new(false));
    let s = synced.clone();
    fault::install(
        &dir,
        Arc::new(move |step| {
            s.fetch_or(step == Step::Sync, Ordering::SeqCst);
            Ok(())
        }),
    );
    assert!(crate::store::try_write(&folder, &dir.join(LOG), &std::sync::Weak::new()).is_err());
    assert!(!synced.load(Ordering::SeqCst), "it made its file");
    fault::remove(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The check passes only once its own file is known to be removed. One that isn't at its name any more may still be in the
/// folder: a name that can't be looked at says nothing about that.
#[test]
fn a_write_check_whose_file_was_not_removed_fails() {
    let dir = temp_dir("check-moved");
    let mut store = FsStore::open(&dir).unwrap();
    store.append(LOG, b"0\n").unwrap();
    store.flush().unwrap();
    let folder = store.folder().clone();
    drop(store);
    let files = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        let tmp = |p: &std::path::PathBuf| p.extension().is_some_and(|e| e == "tmp");
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(tmp).collect()
    };
    let asked = Arc::new(web_time::Instant::now());
    let check = || crate::store::try_write(&folder, &dir.join(LOG), &Arc::downgrade(&asked));
    check().unwrap();
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    let moved = Arc::new(AtomicUsize::new(0));
    let (n, d) = (moved.clone(), dir.clone());
    fault::install(
        &dir,
        Arc::new(move |step| {
            if step == Step::Sync {
                for f in files(&d) {
                    std::fs::rename(&f, f.with_extension("moved"))?;
                    n.fetch_add(1, Ordering::SeqCst);
                }
            }
            Ok(())
        }),
    );
    let answer = check();
    fault::remove(&dir);
    assert_eq!(moved.load(Ordering::SeqCst), 1, "its file was moved away: {answer:?}");
    assert!(answer.is_err(), "the file it made is still in the folder");
    let _ = std::fs::remove_dir_all(&dir);
}
