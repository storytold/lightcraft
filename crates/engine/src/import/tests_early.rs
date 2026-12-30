//! Importing a folder while it is still being scanned (`early.rs`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use super::{EarlyImport, ImportJob, ImportOptions, Prepared, ScanInput, ScanProgress, batch_size, commit_prepared, scan_or_import};
use crate::Session;
use crate::media::ProbeInfo;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Six folders of a batch of photos each; the last file of every folder has the same content.
fn tree(tag: &str) -> Scratch {
    let root = std::env::temp_dir().join(format!("lc-early-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for folder in 0..6 {
        let dir = root.join(format!("day{folder}"));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 1..batch_size() {
            std::fs::write(dir.join(format!("{i:02}.jpg")), format!("{folder}-{i}")).unwrap();
        }
        std::fs::write(dir.join("same.jpg"), "same").unwrap();
    }
    Scratch(root)
}

/// A session whose photos' content is their bytes, and how often each file was read.
fn session() -> (Session, Arc<Mutex<HashMap<String, usize>>>) {
    let reads: Arc<Mutex<HashMap<String, usize>>> = Default::default();
    let counted = reads.clone();
    let mut s = Session::new();
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        *counted.lock().unwrap().entry(p.to_string()).or_default() += 1;
        let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
        Ok(ProbeInfo {
            width: 60,
            height: 40,
            format: "JPEG".into(),
            file_size: bytes.len() as u64,
            content_hash: Some(String::from_utf8_lossy(&bytes).into_owned()),
            ..Default::default()
        })
    }));
    (s, reads)
}

fn names(s: &Session) -> Vec<String> {
    let mut v: Vec<String> = s.catalog.photos().filter_map(|p| p.library_file().map(str::to_string)).collect();
    v.sort();
    v
}

/// Ordered while the folder is listed, the import hands over photos before the listing is over; it brings in what
/// an import of the whole folder brings in, and reads no file twice.
#[test]
fn an_import_ordered_during_the_listing_hands_over_photos_before_it_is_over() {
    let root = tree("listing");
    let paths = vec![root.0.to_string_lossy().to_string()];
    let (mut whole, _) = session();
    super::import(&mut whole, &paths, super::ImportMode::Add).unwrap();

    let (mut s, reads) = session();
    let (input, _) = ScanInput::new(&mut s, &paths);
    let opts = ImportOptions::default();
    let job = ImportJob::new(&mut s, opts.clone()).unwrap();
    let now = job.now().to_string();
    let progress = Arc::new(ScanProgress::default());
    let batches: Arc<Mutex<Vec<Prepared>>> = Default::default();
    let listed_at_first = Arc::new(AtomicUsize::new(0));
    let early = EarlyImport::default();
    let (out, at, p) = (batches.clone(), listed_at_first.clone(), progress.clone());
    let send = Box::new(move |prepared| {
        let mut out = out.lock().unwrap();
        if out.is_empty() {
            at.store(p.folders_listed.load(Relaxed), Relaxed);
        }
        out.push(prepared);
        true
    });
    assert!(early.order(job, send).is_ok());
    let done = scan_or_import(input, &paths, &progress, &early);

    assert!(done.imported && done.candidates.is_empty(), "nothing is left to review");
    assert!(listed_at_first.load(Relaxed) < progress.folders_listed.load(Relaxed), "the first photos came while folders were still to be listed");
    for prepared in batches.lock().unwrap().drain(..) {
        commit_prepared(&mut s, &opts, &now, prepared).unwrap();
    }
    assert_eq!(names(&s), names(&whole));
    assert!(reads.lock().unwrap().values().all(|n| *n == 1), "{:?}", reads.lock().unwrap());
}

/// An import stopped while the folder is listed ends the listing too.
#[test]
fn an_import_nobody_takes_ends_the_listing() {
    let root = tree("stopped");
    let paths = vec![root.0.to_string_lossy().to_string()];
    let (mut s, _) = session();
    let (input, _) = ScanInput::new(&mut s, &paths);
    let job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let (progress, early) = (ScanProgress::default(), EarlyImport::default());
    assert!(early.order(job, Box::new(|_| false)).is_ok());
    scan_or_import(input, &paths, &progress, &early);
    assert!(progress.folders_listed.load(Relaxed) < 7, "the root and its six folders were not all listed");
}
