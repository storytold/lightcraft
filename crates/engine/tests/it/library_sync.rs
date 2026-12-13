//! Library sync through changes files, on libraries on disk: `library.exportChanges` /
//! `library.importChanges` between a library and a copy of it opened elsewhere.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lightcraft_catalog::PhotoId;
use lightcraft_engine::Session;
use serde_json::{Value, json};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lc-sync-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), target).unwrap();
        }
    }
}

/// A session on the library in `dir`, whose sync clock reads `clock`.
fn open(dir: &Path, clock: &Arc<AtomicU64>, demo: bool) -> Session {
    let mut s = Session::new().with_fs();
    let c = clock.clone();
    s.sync_clock = Box::new(move || c.load(Ordering::Relaxed));
    s.open_library(dir, demo).unwrap();
    s
}

fn run(s: &mut Session, id: &str, p: Value) -> Value {
    let r = s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"));
    s.persist().unwrap();
    r
}

fn exposure(s: &Session, id: PhotoId) -> f64 {
    s.catalog.photo(id).unwrap().develop.light.exposure
}

#[test]
fn a_copy_edited_elsewhere_and_the_original_meet_through_changes_files() {
    let root = scratch("meet");
    let (dir_a, dir_b) = (root.join("A"), root.join("B"));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    // the library, its sync turned on by a first export, then copied (as to another computer)
    let mut a = open(&dir_a, &clock, true);
    let first = a.catalog.photos().next().unwrap().id;
    run(&mut a, "library.exportChanges", json!({"path": root.join("start.lcchanges").to_string_lossy()}));
    drop(a);
    copy_dir(&dir_a, &dir_b);
    let mut a = open(&dir_a, &clock, false);
    let mut b = open(&dir_b, &clock, false);
    // edited apart: a rating there, an exposure here, then a later exposure there
    clock.store(2_000_000, Ordering::Relaxed);
    run(&mut a, "photo.rate", json!({"rating": 4, "ids": [first.0]}));
    run(&mut a, "develop.set", json!({"control": "light.exposure", "value": 0.3, "ids": [first.0]}));
    clock.store(3_000_000, Ordering::Relaxed);
    run(&mut b, "develop.set", json!({"control": "light.exposure", "value": 0.8, "ids": [first.0]}));
    // A → B, then B → A (B now knows A, so its file holds only what A lacks)
    clock.store(4_000_000, Ordering::Relaxed);
    let to_b = root.join("a-to-b.lcchanges");
    run(&mut a, "library.exportChanges", json!({"path": to_b.to_string_lossy()}));
    let unchanged = b.catalog.clone();
    let preview = run(&mut b, "library.importChanges", json!({"path": to_b.to_string_lossy(), "preview": true}));
    assert_eq!(b.catalog, unchanged, "a preview changes nothing");
    assert!(preview["updated"].as_u64().is_some_and(|n| n > 0), "but says what it would: {preview}");
    let got = run(&mut b, "library.importChanges", json!({"path": to_b.to_string_lossy()}));
    assert_eq!(got["complete"], json!(true), "{got}");
    assert_eq!(b.catalog.photo(first).unwrap().rating, 4, "A's rating came: {got}");
    assert!((exposure(&b, first) - 0.8).abs() < 1e-9, "B's later exposure stays");
    let a_replica = b.execute("library.syncInfo", &json!({})).unwrap()["libraries"][0]["replica"].clone();
    let to_a = root.join("b-to-a.lcchanges");
    let sent = run(&mut b, "library.exportChanges", json!({"path": to_a.to_string_lossy(), "for": a_replica}));
    assert_eq!(sent["full"], json!(false), "{sent}");
    let back = run(&mut a, "library.importChanges", json!({"path": to_a.to_string_lossy()}));
    assert!((exposure(&a, first) - 0.8).abs() < 1e-9, "the later exposure, on both sides: {back}");
    assert_eq!(back["keptInHistory"], json!(1), "{back}");
    let history = &a.catalog.photo(first).unwrap().history;
    assert!(history.iter().any(|h| (h.settings.light.exposure - 0.3).abs() < 1e-9), "A's own exposure is a step back in its History");
    // one undo step takes the whole file back
    run(&mut a, "edit.undo", json!({}));
    assert!((exposure(&a, first) - 0.3).abs() < 1e-9);
    // the sync data outlives the session
    drop(b);
    let mut b = open(&dir_b, &clock, false);
    let info = b.execute("library.syncInfo", &json!({})).unwrap();
    assert_eq!(info["enabled"], json!(true));
    assert_eq!(info["libraries"].as_array().map(Vec::len), Some(1), "{info}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_library_that_never_syncs_carries_no_sync_data() {
    let root = scratch("off");
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let mut s = open(&root.join("L"), &clock, true);
    let first = s.catalog.photos().next().unwrap().id;
    run(&mut s, "photo.rate", json!({"rating": 2, "ids": [first.0]}));
    assert!(!root.join("L").join("sync.json").exists() && !root.join("L").join("sync.log").exists());
    assert_eq!(s.execute("library.syncInfo", &json!({})).unwrap()["enabled"], json!(false));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_damaged_changes_file_is_refused_and_changes_nothing() {
    let root = scratch("damaged");
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let mut a = open(&root.join("A"), &clock, true);
    let file = root.join("a.lcchanges");
    run(&mut a, "library.exportChanges", json!({"path": file.to_string_lossy()}));
    let text = std::fs::read(&file).unwrap();
    std::fs::write(&file, &text[..text.len() / 2]).unwrap();
    let mut b = open(&root.join("B"), &clock, true);
    let before = b.catalog.clone();
    assert!(b.execute("library.importChanges", &json!({"path": file.to_string_lossy()})).is_err());
    assert_eq!(b.catalog, before, "nothing of a file cut short goes in");
    let _ = std::fs::remove_dir_all(&root);
}
