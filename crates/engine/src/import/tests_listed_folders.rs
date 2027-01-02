//! An import asks the disk for a photo's sidecar only where the folder's listing leaves room for
//! one: on a network share every name asked about is a round trip, found or not.
use super::*;
use crate::sidecar::SidecarNaming;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-listed-sidecars-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Make `dir` and the folders in it an hour old, so the walk vouches for their times
/// (`walk::TIME_GRAIN`, two seconds) without the test waiting.
pub(crate) fn settle(dir: &Path) {
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            settle(&e.path());
        }
    }
    set_folder_time(dir, hour_ago);
}

/// Set a folder's modification time (Unix: a plain handle; Windows: one opened for attributes,
/// with backup semantics, which is how a folder is opened there).
fn set_folder_time(dir: &Path, at: std::time::SystemTime) {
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

fn modified(dir: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(dir).and_then(|m| m.modified()).ok()
}

fn xmp(rating: u8) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
    )
}

/// An import of files that are not read (the probe says "a JPEG") with the naming `naming`.
fn job(naming: SidecarNaming) -> ImportJob {
    let mut s = Session::new();
    let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, ..ImportOptions::default() }).unwrap();
    job.naming = naming;
    job.probe = Some(std::sync::Arc::new(|_: &str| Ok(ProbeInfo { format: "JPEG".into(), ..ProbeInfo::default() })));
    job
}

/// (file name → the rating its sidecar gave, `None`: no sidecar) in the order imported.
fn ratings(p: Prepared) -> Vec<(String, Option<u8>)> {
    p.items
        .into_iter()
        .map(|i| match i {
            PreparedItem::Ready(r) => (Path::new(&r.path).file_name().unwrap().to_string_lossy().to_string(), r.sidecar.and_then(|sc| sc.rating)),
            other => panic!("not ready: {other:?}"),
        })
        .collect()
}

/// Given folders listed completely that hold no `.xmp`, when their files are imported, then no
/// sidecar name is asked of the disk (it was nine names for every file); and files named one by
/// one, whose folders nobody listed, are asked about as before.
#[test]
fn a_listed_folder_without_sidecars_is_not_asked_about_them() {
    let root = scratch("none");
    let mut named = Vec::new();
    for folder in 0..50 {
        let dir = root.join(format!("f{folder:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..20 {
            let f = dir.join(format!("IMG_{n:04}.jpg"));
            std::fs::write(&f, b"x").unwrap();
            named.push(f.to_string_lossy().to_string());
        }
    }
    settle(&root);
    let cancel = AtomicBool::new(false);

    let mut listed = job(SidecarNaming::Stem);
    let p = listed.prepare(&[root.to_string_lossy().to_string()], &cancel);
    assert_eq!(p.items.len(), 1000);
    assert_eq!(listed.listed.asked.load(Relaxed), 0, "1,000 files in 50 listed folders: no disk probe");

    let mut by_name = job(SidecarNaming::Stem);
    let p = by_name.prepare(&named, &cancel);
    assert_eq!(p.items.len(), 1000);
    assert_eq!(by_name.listed.asked.load(Relaxed), 1000, "files named directly keep their disk probes");
    let _ = std::fs::remove_dir_all(&root);
}

/// An explicit catalog path can reuse a complete listing, including after a sidecar is added.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn catalog_paths_use_listings_and_notice_new_sidecars_between_batches() {
    let root = scratch("catalog-paths");
    for name in ["a.jpg", "b.jpg"] {
        std::fs::write(root.join(name), b"x").unwrap();
    }
    settle(&root);
    let mut job = job(SidecarNaming::Stem);
    job.opts.headers_only = true;
    let paths = |name: &str| vec![root.join(name).to_string_lossy().to_string()];
    let cancel = AtomicBool::new(false);
    assert_eq!(ratings(job.prepare_files(paths("a.jpg"), &cancel)), [("a.jpg".to_string(), None)]);
    assert_eq!(job.listed.asked.load(Relaxed), 0);
    std::fs::write(root.join("b.XMP"), xmp(4)).unwrap();
    assert_eq!(ratings(job.prepare_files(paths("b.jpg"), &cancel)), [("b.jpg".to_string(), Some(4))]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Given files named one by one by a catalog (`list_folders`), when they are imported, then their folders are listed
/// first: a file without a sidecar is not asked about, also one whose stem sidecar belongs to the file beside it, and the
/// sidecars that are there are read.
#[test]
fn the_folders_of_a_catalogs_files_are_listed_for_their_sidecars() {
    let root = scratch("catalog");
    let (plain, pairs) = (root.join("plain"), root.join("pairs"));
    let mut named = Vec::new();
    for (dir, names) in [(&plain, ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]), (&pairs, ["e.jpg", "e.tif", "f.jpg", "g.jpg"])] {
        std::fs::create_dir_all(dir).unwrap();
        for name in names {
            std::fs::write(dir.join(name), b"x").unwrap();
            named.push(dir.join(name).to_string_lossy().to_string());
        }
    }
    std::fs::write(pairs.join("e.xmp"), xmp(3)).unwrap();
    std::fs::write(pairs.join("f.jpg.xmp"), xmp(4)).unwrap();
    settle(&root);
    let mut job = job(SidecarNaming::Stem);
    job.list_folders = true;
    let found = ratings(job.prepare_files(named, &AtomicBool::new(false)));
    let rated: Vec<(&str, u8)> = found.iter().filter_map(|(n, r)| Some((n.as_str(), (*r)?))).collect();
    assert_eq!((found.len(), rated), (8, vec![("e.jpg", 3), ("f.jpg", 4)]));
    assert_eq!(job.listed.asked.load(Relaxed), 2, "only the two with a sidecar are asked about");
    assert_eq!((job.sidecar_done.load(Relaxed), job.sidecar_total.load(Relaxed)), (8, 8), "every file is counted");
    assert_eq!((job.folder_done.load(Relaxed), job.folder_total.load(Relaxed)), (2, 2), "and every folder");
    assert!(crate::walk::list_folder(&plain, &AtomicBool::new(true)).is_none(), "a cancelled listing says nothing about the folder");
    let _ = std::fs::remove_dir_all(&root);
}

/// Given sidecars in every case and naming, when the folder is imported, then each is read, and
/// only the photo without one is not asked about.
#[test]
fn sidecars_in_the_listing_are_read_in_any_case() {
    for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
        let root = scratch("cases");
        let write = |name: &str, rating: u8| std::fs::write(root.join(name), xmp(rating)).unwrap();
        for p in ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "f.jpg"] {
            std::fs::write(root.join(p), b"x").unwrap();
        }
        write("a.xmp", 1);
        write("b.XMP", 2);
        write("c.Xmp", 3);
        write("d.jpg.xmp", 4);
        write("e.JPG.XMP", 5);
        settle(&root);
        let mut job = job(naming);
        let found = ratings(job.prepare(&[root.to_string_lossy().to_string()], &AtomicBool::new(false)));
        let expect: Vec<(String, Option<u8>)> =
            [("a.jpg", Some(1)), ("b.jpg", Some(2)), ("c.jpg", Some(3)), ("d.jpg", Some(4)), ("e.jpg", Some(5)), ("f.jpg", None)]
                .into_iter()
                .map(|(n, r)| (n.to_string(), r))
                .collect();
        let mut found = found;
        found.sort();
        assert_eq!(found, expect, "{naming:?}");
        assert_eq!(job.listed.asked.load(Relaxed), 5, "{naming:?}: the five with a sidecar are asked about, f.jpg is not");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A folder the walk did not list completely, or whose names the listing can't compare as the
/// disk does (not ASCII), is not trusted: its photos are asked about as before.
#[test]
fn a_listing_that_cannot_say_leaves_the_disk_to_decide() {
    let root = scratch("cannot-say");
    let (whole, partial, accents) = (root.join("whole"), root.join("partial"), root.join("accents"));
    for d in [&whole, &partial, &accents] {
        std::fs::create_dir_all(d).unwrap();
    }
    let in_ = |d: &Path, n: &str| d.join(n).to_string_lossy().to_string();
    let mut l = listed_folders::ListedFolders::default();
    let file = |n: &str| (std::ffi::OsString::from(n), crate::walk::EntryKind::File(None));
    l.note(&partial, vec![file("a.jpg")], false, modified(&partial));
    l.note(&accents, vec![file("é.jpg"), file("a.jpg")], true, modified(&accents));
    l.note(&whole, vec![file("a.jpg"), file("b.xmp")], true, modified(&whole));
    let naming = SidecarNaming::Stem;
    // (a folder that is not on disk any more has no time to compare: asked about, too)
    l.note(Path::new("/p/gone"), vec![file("a.jpg")], true, Some(std::time::SystemTime::UNIX_EPOCH));
    // (a folder too recent to vouch for, as the walk reports it: no time)
    let recent = root.join("recent");
    std::fs::create_dir_all(&recent).unwrap();
    l.note(&recent, vec![file("a.jpg")], true, None);
    let cases = [
        in_(&partial, "a.jpg"),
        in_(&accents, "a.jpg"),
        in_(&root.join("unlisted"), "a.jpg"),
        in_(&whole, "b.jpg"),
        in_(&whole, "a~1.jpg"),
        in_(&whole, "nul.jpg"),
        "/p/gone/a.jpg".to_string(),
        in_(&recent, "a.jpg"),
    ];
    for original in &cases {
        let before = l.asked.load(Relaxed);
        assert!(l.find(original, naming).is_none());
        assert_eq!(l.asked.load(Relaxed), before + 1, "{original}: the disk is asked");
    }
    let before = l.asked.load(Relaxed);
    assert!(l.find(&in_(&whole, "a.jpg"), naming).is_none());
    assert_eq!(l.asked.load(Relaxed), before, "a listed folder with no a.xmp: the disk is not asked");
    let _ = std::fs::remove_dir_all(&root);
}

/// Given a review (the scan before the Add Photos dialog) of folders without sidecars, and an
/// import of the files it listed, when the files are handled, then neither a sidecar name nor
/// "is it a folder" is asked of the disk for them; and the sidecar the review's listing shows is
/// read.
#[test]
fn an_import_after_a_review_trusts_the_folders_the_review_listed() {
    let root = scratch("review");
    for folder in 0..20 {
        let dir = root.join(format!("f{folder:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..10 {
            std::fs::write(dir.join(format!("IMG_{n:04}.jpg")), b"x").unwrap();
        }
    }
    std::fs::write(root.join("f07").join("IMG_0003.xmp"), xmp(4)).unwrap();
    settle(&root);
    let mut s = Session::new();
    s.media.file_probe = Some(std::sync::Arc::new(|_: &str| Ok(ProbeInfo { format: "JPEG".into(), file_size: 1, ..ProbeInfo::default() })));
    let (input, paths) = ScanInput::new(&mut s, &[root.to_string_lossy().to_string()]);
    let out = scan_with(input, &paths, &ScanProgress::default());
    let selected: Vec<String> = out.candidates.iter().map(|c| c.path.clone()).collect();
    assert_eq!(selected.len(), 200);
    // (what the app does with the scan's output)
    s.import_probes = out.probes;
    let listed = out.listed;
    let by_the_review = listed.asked.load(Relaxed);
    assert_eq!(by_the_review, 1, "the review asks only about the photo with a sidecar in the listing, for its label");

    let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, ..ImportOptions::default() }).unwrap().with_listed(listed);
    let p = job.prepare(&selected, &AtomicBool::new(false));
    assert_eq!(job.listed.asked.load(Relaxed) - by_the_review, 1, "only the photo with a sidecar in the listing is asked about");
    let found = ratings(p);
    assert_eq!(found.len(), 200);
    assert_eq!(found.iter().filter(|(_, r)| r.is_some()).collect::<Vec<_>>(), [&("IMG_0003.jpg".to_string(), Some(4))]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A path the listing calls a file is not asked about (here the disk holds a folder by that
/// name, which only a look at the disk would find) while its folder is as it was listed; one it
/// does not list still is.
#[test]
fn a_file_the_listing_does_not_know_is_still_checked() {
    let root = scratch("known");
    for name in ["known.jpg", "unknown.jpg"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("inner.jpg"), b"x").unwrap();
    }
    settle(&root);
    let mut job = job(SidecarNaming::Stem);
    // (the folder is as listed: its time is the one the listing holds)
    job.listed.note(&root, vec![("known.jpg".into(), crate::walk::EntryKind::File(None))], true, modified(&root));
    let (known, unknown) = (root.join("known.jpg"), root.join("unknown.jpg"));
    let files = job.expand(&[known.to_string_lossy().to_string(), unknown.to_string_lossy().to_string()]);
    assert_eq!(files, [known.to_string_lossy().to_string(), unknown.join("inner.jpg").to_string_lossy().to_string()]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Given a review whose listing was kept, when a sidecar appears in a folder afterwards (the
/// review was left open, or cancelled, and something else added it), then the import that gets
/// the listing still reads it: a folder that changed since it was listed is probed.
#[test]
fn a_folder_that_changed_since_it_was_listed_is_probed() {
    let root = scratch("stale");
    for n in 0..3 {
        std::fs::write(root.join(format!("a{n}.jpg")), b"x").unwrap();
    }
    settle(&root);
    let mut walked = ListedFolders::default();
    let (files, _) = expand_knowing(
        &[root.to_string_lossy().to_string()],
        None,
        crate::walk::Limits::default(),
        Some(&mut |dir, names, complete, modified| {
            walked.note(dir, names, complete, modified);
            true
        }),
        true,
        &|_| false,
    );
    assert_eq!(files.len(), 3);
    // a sidecar arrives, more than a clock tick after the listing
    std::fs::write(root.join("a1.xmp"), xmp(5)).unwrap();
    let mut job = job(SidecarNaming::Stem).with_listed(walked);
    let found = ratings(job.prepare_files(files, &AtomicBool::new(false)));
    assert_eq!(found.iter().filter(|(_, r)| *r == Some(5)).count(), 1, "{found:?}");
    assert_eq!(job.listed.asked.load(Relaxed), 3, "the folder is asked about, photo by photo");
    let _ = std::fs::remove_dir_all(&root);
}

/// A batch looks at the time of each folder its files are in, once: not once per file, and not
/// once per folder that was listed.
#[test]
fn a_batch_looks_at_each_of_its_folders_once() {
    let root = scratch("looks");
    for folder in 0..50 {
        let dir = root.join(format!("f{folder:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..20 {
            std::fs::write(dir.join(format!("IMG_{n:04}.jpg")), b"x").unwrap();
        }
    }
    settle(&root);
    let mut job = job(SidecarNaming::Stem);
    let files = job.expand(&[root.to_string_lossy().to_string()]);
    assert_eq!(files.len(), 1000);
    let in_folders = |names: &[&str]| -> Vec<String> {
        files.iter().filter(|f| Path::new(f).parent().and_then(Path::file_name).is_some_and(|d| names.iter().any(|n| d == *n))).cloned().collect()
    };
    let cancel = AtomicBool::new(false);
    let first = job.prepare_files(in_folders(&["f00", "f01"]), &cancel);
    assert_eq!(first.items.len(), 40);
    assert_eq!(job.listed.looked.load(Relaxed), 2, "40 files in 2 of the 50 listed folders");
    job.prepare_files(in_folders(&["f01", "f02", "f03"]), &cancel);
    assert_eq!(job.listed.looked.load(Relaxed), 2 + 3, "the next batch looks again, at its own 3");
    assert_eq!(job.listed.asked.load(Relaxed), 0);
    let _ = std::fs::remove_dir_all(&root);
}

/// Given photos named one by one (no listing to rule a sidecar out), when a batch of them is
/// handled, then their sidecars are not looked up one after another by the thread that plans the
/// batch: each is a few names asked of the disk, a round trip apiece on a network share, so the
/// lookups of a batch run together (`sidecars_of`).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_batchs_sidecars_are_looked_up_off_the_thread_that_plans_it() {
    let root = scratch("lookers");
    let files: Vec<String> = (0..6)
        .map(|n| {
            let f = root.join(format!("IMG_{n:04}.jpg"));
            std::fs::write(&f, b"x").unwrap();
            f.to_string_lossy().to_string()
        })
        .collect();
    let mut job = job(SidecarNaming::Stem);
    let prepared = job.prepare_files(files, &AtomicBool::new(false));
    assert_eq!(prepared.items.len(), 6);
    assert_eq!(job.listed.asked.load(Relaxed), 6, "each photo's sidecar is asked of the disk");
    let lookers = job.listed.lookers.lock().unwrap();
    assert!(!lookers.is_empty(), "no lookups were made");
    assert!(!lookers.contains(&std::thread::current().id()), "a lookup was made by the thread that plans the batch, one after another");
    drop(lookers);
    let _ = std::fs::remove_dir_all(&root);
}

/// Given photos with sidecars, when a batch of them is handled, then the sidecars found are not
/// read one after another by the thread that plans the batch (each read is a few round trips on
/// a network share), and each photo still gets its own.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_batchs_sidecars_are_read_off_the_thread_that_plans_it() {
    let root = scratch("readers");
    let files: Vec<String> = (0..6)
        .map(|n| {
            let f = root.join(format!("IMG_{n:04}.jpg"));
            std::fs::write(&f, b"x").unwrap();
            f.to_string_lossy().to_string()
        })
        .collect();
    for (n, rating) in [(1, 2), (2, 3), (4, 5)] {
        std::fs::write(root.join(format!("IMG_{n:04}.xmp")), xmp(rating)).unwrap();
    }
    let mut job = job(SidecarNaming::Stem);
    let found = ratings(job.prepare_files(files, &AtomicBool::new(false)));
    let rated: Vec<(&str, u8)> = found.iter().filter_map(|(n, r)| Some((n.as_str(), (*r)?))).collect();
    assert_eq!(rated, [("IMG_0001.jpg", 2), ("IMG_0002.jpg", 3), ("IMG_0004.jpg", 5)], "each photo gets its own sidecar");
    let readers = job.listed.readers.lock().unwrap();
    assert!(!readers.is_empty(), "no sidecar was read");
    assert!(!readers.contains(&std::thread::current().id()), "a sidecar was read by the thread that plans the batch, one after another");
    drop(readers);
    let _ = std::fs::remove_dir_all(&root);
}

/// Given sidecars of various sizes, when a window of reads is cut, then it ends where its bytes reach
/// the budget, and a sidecar over the budget is a window of its own, not skipped.
#[test]
fn a_window_of_sidecar_reads_is_cut_by_bytes_and_an_oversized_one_stands_alone() {
    use super::job::window_len;
    assert_eq!(window_len(&[10, 10, 10], 100), 3, "small ones share a window");
    assert_eq!(window_len(&[60, 60, 10], 100), 1, "the window ends before the one that would pass the budget");
    assert_eq!(window_len(&[500, 1, 1], 100), 1, "an oversized one is read on its own");
    assert_eq!(window_len(&[0, 0, 500, 1], 100), 3, "absent or empty ones cost nothing, and the oversized one still comes alone after them");
    assert_eq!(window_len(&[], 100), 0);
}

/// Given more photos than one window of sidecar reads, with sidecars on either side of each window's
/// edge, when the batch is handled, then each photo still gets its own sidecar.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sidecars_read_a_window_at_a_time_still_reach_their_own_photos() {
    use super::job::SIDECAR_WINDOW as W;
    let root = scratch("windows");
    let files: Vec<String> = (0..2 * W + 3)
        .map(|n| {
            let f = root.join(format!("IMG_{n:04}.jpg"));
            std::fs::write(&f, b"x").unwrap();
            f.to_string_lossy().to_string()
        })
        .collect();
    let edges = [(0, 1), (W - 1, 2), (W, 3), (W + 1, 4), (2 * W, 5)];
    for (n, rating) in edges {
        std::fs::write(root.join(format!("IMG_{n:04}.xmp")), xmp(rating)).unwrap();
    }
    let mut job = job(SidecarNaming::Stem);
    let found = ratings(job.prepare_files(files, &AtomicBool::new(false)));
    let rated: Vec<(String, u8)> = found.into_iter().filter_map(|(n, r)| Some((n, r?))).collect();
    let expected: Vec<(String, u8)> = edges.iter().map(|&(n, r)| (format!("IMG_{n:04}.jpg"), r)).collect();
    assert_eq!(rated, expected, "each photo gets its own sidecar, across the edges of the windows");
    let _ = std::fs::remove_dir_all(&root);
}

/// Given a folder read by Local browse, when the import that reads its files gets the browse's
/// listing, then it asks the disk neither whether each file is a folder nor for sidecar names
/// the listing rules out (on a network share each was a round trip per file), and still reads
/// the sidecar that is there; with or without subfolders, and a root spelled with a trailing
/// separator.
#[test]
fn a_browsed_folders_listing_spares_its_import_the_questions() {
    for subfolders in [false, true] {
        let root = scratch(if subfolders { "browse-deep" } else { "browse-flat" });
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for n in 0..3 {
            std::fs::write(root.join(format!("a{n}.jpg")), b"x").unwrap();
        }
        std::fs::write(root.join("sub").join("b.jpg"), b"x").unwrap();
        std::fs::write(root.join("a1.xmp"), xmp(5)).unwrap();
        settle(&root);
        let spelled = if subfolders { root.to_string_lossy().to_string() } else { format!("{}{}", root.display(), std::path::MAIN_SEPARATOR) };
        let (report, listed) = browse_listing(&ScanInput::new(&mut Session::new(), &[]).0, &spelled, subfolders).unwrap();
        assert_eq!(report.files.len(), if subfolders { 4 } else { 3 }, "{:?}", report.files);
        assert!(report.files.iter().all(|f| listed.is_known_file(Path::new(f))), "a browsed file is not in the listing under its own folder");
        let mut job = job(SidecarNaming::Stem).with_listed(listed);
        let files = job.expand(&report.files);
        assert_eq!(files.len(), report.files.len());
        let found = ratings(job.prepare_files(files, &AtomicBool::new(false)));
        let rated: Vec<(&str, u8)> = found.iter().filter_map(|(n, r)| Some((n.as_str(), (*r)?))).collect();
        assert_eq!(rated, [("a1.jpg", 5)], "subfolders {subfolders}");
        assert_eq!(job.listed.asked.load(Relaxed), 1, "subfolders {subfolders}: only the photo with a sidecar is asked about");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Given a folder read by Local browse without its subfolders, when a sidecar is written into it
/// and a photo removed from it before the import reads the files, then the import reads the
/// sidecar and fails the photo that is gone: the listing the browse hands over is not trusted for
/// a folder that changed since.
#[test]
fn a_folder_changed_after_a_browse_is_read_as_it_is_now() {
    let root = scratch("browse-later");
    for n in 0..3 {
        std::fs::write(root.join(format!("a{n}.jpg")), b"x").unwrap();
    }
    settle(&root);
    let (report, listed) = browse_listing(&ScanInput::new(&mut Session::new(), &[]).0, &root.to_string_lossy(), false).unwrap();
    std::fs::write(root.join("a2.xmp"), xmp(4)).unwrap();
    std::fs::remove_file(root.join("a0.jpg")).unwrap();
    let mut job = job(SidecarNaming::Stem).with_listed(listed);
    job.probe = Some(std::sync::Arc::new(|f: &str| {
        std::fs::metadata(f).map(|_| ProbeInfo { format: "JPEG".into(), ..ProbeInfo::default() }).map_err(|e| e.to_string())
    }));
    let files = job.expand(&report.files);
    let items = job.prepare_files(files, &AtomicBool::new(false)).items;
    let name = |p: &str| Path::new(p).file_name().unwrap().to_string_lossy().to_string();
    let failed: Vec<String> = items
        .iter()
        .filter_map(|i| match i {
            PreparedItem::Failed(p, _) => Some(name(p)),
            _ => None,
        })
        .collect();
    let rated: Vec<(String, Option<u8>)> = items
        .into_iter()
        .filter_map(|i| match i {
            PreparedItem::Ready(r) => Some((name(&r.path), r.sidecar.and_then(|sc| sc.rating))),
            _ => None,
        })
        .collect();
    assert_eq!(failed, ["a0.jpg"]);
    assert!(rated.contains(&("a2.jpg".to_string(), Some(4))), "{rated:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Given a folder listed in the same clock tick as its files were made, when a sidecar is
/// written into it right after the listing and the folder's time reads as it did before (a
/// volume that keeps folder times to the second or two), then the import still reads it: a
/// time too recent to vouch for is not trusted. (The test puts the folder's time back.)
#[test]
fn a_sidecar_written_in_the_tick_of_the_listing_is_read() {
    let root = scratch("racy");
    for n in 0..3 {
        std::fs::write(root.join(format!("a{n}.jpg")), b"x").unwrap();
    }
    let at_listing = modified(&root).unwrap();
    let mut walked = ListedFolders::default();
    let (files, _) = expand_knowing(
        &[root.to_string_lossy().to_string()],
        None,
        crate::walk::Limits::default(),
        Some(&mut |dir, names, complete, modified| {
            walked.note(dir, names, complete, modified);
            true
        }),
        true,
        &|_| false,
    );
    std::fs::write(root.join("a1.xmp"), xmp(5)).unwrap();
    set_folder_time(&root, at_listing);
    let mut job = job(SidecarNaming::Stem).with_listed(walked);
    let found = ratings(job.prepare_files(files, &AtomicBool::new(false)));
    assert_eq!(found.iter().filter(|(_, r)| *r == Some(5)).count(), 1, "{found:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Given a review whose listing was kept, when a listed file is replaced by a folder holding a
/// photo afterwards, then the import's expansion walks that folder: a name in a folder that
/// changed since it was listed is not trusted to still be a file.
#[test]
fn a_listed_file_replaced_by_a_folder_is_expanded() {
    let root = scratch("replaced");
    for n in 0..3 {
        std::fs::write(root.join(format!("a{n}.jpg")), b"x").unwrap();
    }
    settle(&root);
    let mut walked = ListedFolders::default();
    let (files, _) = expand_knowing(
        &[root.to_string_lossy().to_string()],
        None,
        crate::walk::Limits::default(),
        Some(&mut |dir, names, complete, modified| {
            walked.note(dir, names, complete, modified);
            true
        }),
        true,
        &|_| false,
    );
    assert_eq!(files.len(), 3);
    std::fs::remove_file(root.join("a1.jpg")).unwrap();
    std::fs::create_dir(root.join("a1.jpg")).unwrap();
    std::fs::write(root.join("a1.jpg").join("inside.jpg"), b"x").unwrap();
    let mut job = job(SidecarNaming::Stem).with_listed(walked);
    // (the paths handed to the import are the files the review listed)
    let found = job.expand(&files);
    assert!(found.iter().any(|f| f.ends_with("inside.jpg")), "{found:?}");
    assert_eq!(found.len(), 3, "{found:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A folder noted with no time (too recent to vouch for, or the volume keeps none) is not
/// trusted, and finding that out costs no look at the disk.
#[test]
fn a_folder_without_a_listed_time_costs_no_look() {
    let root = scratch("no-time");
    std::fs::write(root.join("a.jpg"), b"x").unwrap();
    let mut l = ListedFolders::default();
    l.note(&root, vec![("a.jpg".into(), crate::walk::EntryKind::File(None))], true, None);
    assert!(!l.is_known_file(&root.join("a.jpg")));
    assert_eq!(l.looked.load(Relaxed), 0);
    let _ = std::fs::remove_dir_all(&root);
}
