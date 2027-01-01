//! A scan takes the probes of earlier scans from the session (`ScanInput::new`) and hands them back
//! however it ends: finished, stopped by another folder or by ✕, or unable to list its folder, so a later
//! import doesn't read those files again. A browse hands its folder's listing to the import that follows.

use std::time::Duration;

use crate::LightcraftApp;
use crate::headless::Headless;
use crate::import::ScanEnd;

const T: Duration = Duration::from_secs(10);
const KEPT: &str = "/nowhere/kept.cr3";

fn demo() -> Headless {
    let services = crate::Services { png: None, ..Default::default() };
    Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), [1000.0, 700.0], 1.0)
}

fn probes() -> std::collections::HashMap<String, lightcraft_engine::media::ProbeInfo> {
    [(KEPT.to_string(), lightcraft_engine::media::ProbeInfo { file_size: 7, ..Default::default() })].into_iter().collect()
}

fn kept(h: &Headless) -> bool {
    h.app.session.import_probes.get(KEPT).is_some_and(|p| p.file_size == 7)
}

fn failed_toast(h: &Headless) -> bool {
    h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Scan failed"))
}

fn cancel_scan(h: &mut Headless) {
    let id = h.app.session.activity.list().iter().find(|t| t.kind == "scan").map(|t| t.id).expect("the scan's row");
    h.app.session.activity.cancel(id).expect("the scan can be cancelled");
}

#[test]
fn a_browse_replaced_by_another_folder_hands_back_its_probes() {
    let mut h = demo();
    let base = std::env::temp_dir().join(format!("lc-ui-scan-probes-{}", std::process::id()));
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    h.app.session.import_probes = probes();
    crate::import::browse(&mut h.app, &a.to_string_lossy(), None).unwrap();
    assert!(h.app.session.import_probes.is_empty(), "the first browse took the probes");
    // another folder at once: the first browse is stopped (or its result left unread)
    crate::import::browse(&mut h.app, &b.to_string_lossy(), None).unwrap();
    assert!(h.step_until(T, |h| h.app.scan.is_none() && kept(h)), "the first browse's probes came back");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_browse_that_cannot_list_its_folder_hands_back_its_probes() {
    let mut h = demo();
    let tx = crate::import::scan_by_hand(&mut h.app, true);
    tx.send(ScanEnd::Stopped { probes: probes(), failed: true }).unwrap();
    h.step();
    assert!(h.app.scan.is_none());
    assert!(kept(&h), "the probes came back");
    assert!(failed_toast(&h), "the failure is reported: {:?}", h.app.ui.toast);
}

#[test]
fn a_scan_closed_with_its_cross_hands_back_its_probes_when_the_worker_ends() {
    let mut h = demo();
    let tx = crate::import::scan_by_hand(&mut h.app, false);
    cancel_scan(&mut h);
    h.step();
    assert!(h.app.scan.is_none(), "✕ closes the scan at once");
    // the worker ends later, with the probes it took
    tx.send(ScanEnd::Done(lightcraft_engine::import::ScanOutput {
        candidates: Vec::new(),
        probes: probes(),
        truncated: false,
        unreadable: 0,
        inaccessible: 0,
        unsupported: 0,
        listed: Default::default(),
    }))
    .unwrap();
    assert!(h.step_until(T, kept), "the probes came back");
    assert!(h.app.ui.dialog.is_none(), "no review opened");
    assert!(!failed_toast(&h));
}

#[test]
fn a_cancelled_scan_whose_worker_ends_without_a_result_is_not_a_failure() {
    let mut h = demo();
    let tx = crate::import::scan_by_hand(&mut h.app, true);
    cancel_scan(&mut h);
    drop(tx);
    h.step();
    assert!(h.app.scan.is_none());
    assert!(!failed_toast(&h), "a cancelled scan says nothing: {:?}", h.app.ui.toast);
}

/// Two stopped scans hand back a probe of one file: the later scan read it again, so its probe stays,
/// whichever worker ends first (CodeRabbit on #3577: the older one won when its worker ended first,
/// and its content hash is stale for a file changed at the same size).
#[test]
fn the_later_stopped_scans_probe_wins_whichever_worker_ends_first() {
    let probe = |hash: &str| {
        let p = lightcraft_engine::media::ProbeInfo { file_size: 7, content_hash: Some(hash.into()), ..Default::default() };
        [(KEPT.to_string(), p)].into_iter().collect()
    };
    for later_ends_first in [false, true] {
        let mut h = demo();
        let older = crate::import::scan_by_hand(&mut h.app, true);
        cancel_scan(&mut h);
        h.step();
        let newer = crate::import::scan_by_hand(&mut h.app, true);
        cancel_scan(&mut h);
        h.step();
        assert!(h.app.scan.is_none(), "both stopped");
        let a = ScanEnd::Stopped { probes: probe("older"), failed: false };
        let b = ScanEnd::Stopped { probes: probe("newer"), failed: false };
        if later_ends_first {
            newer.send(b).unwrap();
            h.step();
            older.send(a).unwrap();
        } else {
            older.send(a).unwrap();
            h.step();
            newer.send(b).unwrap();
        }
        h.step();
        let hash = h.app.session.import_probes.get(KEPT).and_then(|p| p.content_hash.clone());
        assert_eq!(hash.as_deref(), Some("newer"), "later worker ends first: {later_ends_first}");
    }
}

/// Browsing reads the disk only on its worker (CodeRabbit on #3077): a folder whose resolution is held (a link on
/// a stalled network mount) still lets `browse` return at once, the view shows the folder as given, and the scan
/// waits; once resolved, the folder is read.
#[test]
fn a_browse_whose_folder_resolves_slowly_returns_at_once_and_waits() {
    let mut h = demo();
    let dir = std::env::temp_dir().join(format!("lc-ui-browse-held-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // (spelled with `sub/..`: the worker is handed the path as given, not the view's spelling of it)
    let given = dir.join("sub").join("..").to_string_lossy().to_string();
    let spelled = lightcraft_engine::import::browse_spelling(&dir).unwrap().to_string_lossy().trim_end_matches(['/', '\\']).to_string();
    crate::import::HELD_RESOLVES.lock().unwrap().push(given.clone());
    let start = std::time::Instant::now();
    let r = crate::import::browse(&mut h.app, &given, None).unwrap();
    assert!(start.elapsed() < Duration::from_secs(2), "returned after {:?}", start.elapsed());
    assert_eq!(r["scanning"], true, "{r}");
    assert_eq!(h.app.session.browse.as_ref().map(|b| b.path.clone()), Some(spelled), "shown as spelled meanwhile");
    for _ in 0..5 {
        h.step();
    }
    assert!(h.app.scan.is_some(), "still waiting for the folder");
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != given);
    assert!(h.step_until(T, |h| h.app.scan.is_none()), "read once resolved");
    assert!(!failed_toast(&h), "{:?}", h.app.ui.toast);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A path that isn't a folder is found out by the worker, not by the window's thread: `browse` returns, and the scan
/// then ends as failed.
#[test]
fn a_browse_of_a_missing_folder_fails_on_its_worker() {
    let mut h = demo();
    let gone = std::env::temp_dir().join(format!("lc-ui-browse-gone-{}", std::process::id())).join("not-there");
    assert!(crate::import::browse(&mut h.app, &gone.to_string_lossy(), None).is_ok());
    assert!(h.step_until(T, |h| h.app.scan.is_none()));
    assert!(failed_toast(&h), "the failure is reported: {:?}", h.app.ui.toast);
}

/// The worker resolves the path as given (CodeRabbit on #3055 / #3077 / #3080): on Unix `photos/link/../select`, with
/// `link` pointing at `real/day`, is `real/select`, not the `photos/select` that taking `..` out by name would read.
#[cfg(unix)]
#[test]
fn a_browse_through_a_link_and_dot_dot_reads_the_folder_the_system_names() {
    let mut h = demo();
    let base = std::env::temp_dir().join(format!("lc-ui-browse-link-{}", std::process::id()));
    let (day, real_select, photos) = (base.join("real/day"), base.join("real/select"), base.join("photos"));
    for d in [&day, &real_select, &photos.join("select")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::os::unix::fs::symlink(&day, photos.join("link")).unwrap();
    let given = photos.join("link").join("..").join("select");
    crate::import::browse(&mut h.app, &given.to_string_lossy(), None).unwrap();
    assert!(h.step_until(T, |h| h.app.scan.is_none()), "the browse ended");
    assert!(!failed_toast(&h), "{:?}", h.app.ui.toast);
    let want = std::fs::canonicalize(&real_select).unwrap();
    let shown = h.app.session.browse.as_ref().map(|b| std::fs::canonicalize(&b.path).unwrap());
    assert_eq!(shown, Some(want), "the folder the system names, not photos/select");
    let _ = std::fs::remove_dir_all(&base);
}

/// Browsing a folder that is being read again keeps its progress, but not through `..` (CodeRabbit on #3583): past
/// a link, `x/link/../y` can be another folder than the `x/y` it is spelled as, so the worker reads it again.
#[test]
fn a_browse_through_dot_dot_reads_again_while_its_spelling_is_being_read() {
    let mut h = demo();
    let dir = std::env::temp_dir().join(format!("lc-ui-browse-dotdot-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let plain = dir.to_string_lossy().to_string();
    crate::import::HELD_RESOLVES.lock().unwrap().push(plain.clone());
    let row = |h: &Headless| h.app.session.activity.list().iter().find(|t| t.kind == "scan").map(|t| t.id);
    crate::import::browse(&mut h.app, &plain, None).unwrap();
    let first = row(&h);
    assert!(first.is_some(), "the browse's row");
    crate::import::browse(&mut h.app, &plain, None).unwrap();
    assert_eq!(row(&h), first, "the same folder again: the same read");
    let given = dir.join("sub").join("..").to_string_lossy().to_string();
    crate::import::browse(&mut h.app, &given, None).unwrap();
    assert_ne!(row(&h), first, "through `..`: read again");
    crate::import::HELD_RESOLVES.lock().unwrap().retain(|p| *p != plain);
    assert!(h.step_until(T, |h| h.app.scan.is_none()), "the browse ended");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Set a folder's modification time (Windows: a handle opened for attributes, with backup semantics, which is how a
/// folder is opened there).
fn set_folder_time(dir: &std::path::Path, at: std::time::SystemTime) {
    #[cfg(windows)]
    let handle = {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS
        std::fs::OpenOptions::new().write(true).access_mode(0x100).custom_flags(0x0200_0000).open(dir)
    };
    #[cfg(not(windows))]
    let handle = std::fs::File::open(dir);
    handle.unwrap().set_modified(at).unwrap();
}

/// Given a folder browsed under Local, when the browse's result comes in, then the import that reads its files gets
/// the folder's listing: it asks the disk neither whether each file is one nor about the sidecar names the listing
/// shows are missing, which on a network share was a round trip per file, one after another.
#[test]
fn a_browse_hands_its_folder_listing_to_the_import_that_reads_it() {
    let mut h = demo();
    let dir = std::env::temp_dir().join(format!("lc-ui-browse-listing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<std::path::PathBuf> = (0..3).map(|n| dir.join(format!("a{n}.jpg"))).collect();
    for f in &files {
        std::fs::write(f, b"x").unwrap();
    }
    // (an hour old: a folder time from the last clock tick isn't trusted)
    set_folder_time(&dir, std::time::SystemTime::now() - Duration::from_secs(3600));
    crate::import::browse(&mut h.app, &dir.to_string_lossy(), Some(false)).unwrap();
    // the scan's result is taken as a frame takes it, but the import is not started, so its listing is still there
    let ctx = h.view.ctx.clone();
    let start = std::time::Instant::now();
    while h.app.import.is_none() && start.elapsed() < T {
        crate::import::poll_scan(&mut h.app, &ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    let task = h.app.import.as_ref().expect("the browse starts an import of the folder's files");
    let listing = task.listing().expect("the import gets the browse's listing");
    for f in &files {
        assert!(listing.is_known_file(f), "{f:?} is not in the listing the import gets");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
