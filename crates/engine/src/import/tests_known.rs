//! What a scan or an import knows of the library: worked out for the files it meets, and not on
//! the session's thread. A library can hold millions of photos; looking at one folder must not
//! cost a table of them all before the first file is read.
use super::*;
use lightcraft_catalog::{Catalog, Op};

/// A library of `folders` folders of three photos each, the third a copy (by content) of a
/// photo in the folder before.
fn library(folders: usize) -> Catalog {
    let mut c = Catalog::new();
    for folder in 0..folders {
        for (n, name) in ["a.jpg", "b.jpg", "c.jpg"].into_iter().enumerate() {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::File { path: format!("/pics/{folder:03}/{name}") }, name, "JPEG", 6, 4, "2026-01-01");
            p.content_hash = Some(format!("{:032x}", if n == 2 { folder.saturating_sub(1) * 3 } else { folder * 3 + n }));
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
    }
    c
}

/// Given a library of many folders, when a scan meets the files of one of them (and one the
/// library does not have), then what it knows of the library is those files' photos, each as the
/// library has it, and nothing of the other folders.
#[test]
fn a_scan_knows_the_library_photos_of_the_files_it_found() {
    let c = library(100);
    let files: Vec<String> = ["/pics/007/a.jpg", "/pics/007/b.jpg", "/pics/007/new.jpg", "/pics/007//c.jpg"].map(String::from).to_vec();
    let known = library_files(&c, &files);
    assert_eq!(known.len(), 3, "the three the library has (a path is compared as a path, not as text)");
    let (id, as_found, _) = known.get(Path::new("/pics/007/b.jpg")).expect("b");
    let p = c.photo(*id).unwrap();
    assert_eq!((as_found.path.as_str(), as_found.existing, as_found.duplicate.as_deref()), ("/pics/007/b.jpg", Some(id.0), Some("path")));
    assert_eq!((as_found.format.as_str(), as_found.width, as_found.height, as_found.file_size), (p.format.as_str(), p.width, p.height, p.file_size));
    assert!(library_files(&c, &[]).is_empty());
    // two photos of one file, neither a virtual copy of the other: the later one is the one named,
    // as a table of the whole library named it
    let mut c = c;
    let copy = c.alloc_photo_id();
    c.apply(Op::AddPhoto { photo: Box::new(Photo::new(copy, Source::File { path: "/pics/007/a.jpg".into() }, "a.jpg", "JPEG", 6, 4, "2026-01-02")) })
        .unwrap();
    assert_eq!(library_files(&c, &files).get(Path::new("/pics/007/a.jpg")).map(|(id, _, _)| *id), Some(copy));
}

/// Given a library and a folder on disk that holds a file the library has by its path, one it
/// has by its content under another name, and a new one, when the folder is scanned (the whole
/// scan, as the import review runs it), then each is found for what it is.
#[test]
fn a_scan_finds_what_the_library_has_by_path_and_by_content() {
    let dir = std::env::temp_dir().join(format!("lc-known-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let at = |name: &str| dir.join(name).to_string_lossy().to_string();
    for name in ["here.jpg", "copy.jpg", "new.jpg"] {
        std::fs::write(dir.join(name), name.as_bytes()).unwrap();
    }
    let mut s = Session::new();
    s.catalog = library(20);
    let here = s.catalog.alloc_photo_id();
    s.catalog
        .apply(Op::AddPhoto { photo: Box::new(Photo::new(here, Source::File { path: at("here.jpg") }, "here.jpg", "JPEG", 6, 4, "2026-01-01")) })
        .unwrap();
    // (the probe: every file is a picture whose content is its name; `copy.jpg` has the content of a library photo)
    let had = s.catalog.photos().find(|p| p.file_name == "b.jpg").map(|p| (p.id, p.content_hash.clone().unwrap())).unwrap();
    let shared = had.1.clone();
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let content_hash = Some(if name == "copy.jpg" { shared.clone() } else { format!("hash-of-{name}") });
        Ok(ProbeInfo { format: "JPEG".into(), width: 6, height: 4, file_size: 8, content_hash, ..Default::default() })
    }));
    let found = scan(&mut s, &[dir.to_string_lossy().to_string()]);
    let of = |name: &str| found.iter().find(|c| c.name == name).map(|c| (c.duplicate.as_deref(), c.existing)).unwrap();
    assert_eq!(of("here.jpg"), (Some("path"), Some(here.0)));
    assert_eq!(of("copy.jpg"), (Some("content"), Some(had.0.0)));
    assert_eq!(of("new.jpg"), (None, None));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given the hashes of the files a scan probed, when the library is asked who has them, then it
/// answers for those hashes only; and where two photos have one content, the same one of them
/// as a table of the whole library would name (the later one).
#[test]
fn a_scan_knows_who_has_the_contents_it_probed() {
    let c = library(100);
    // (the content of /pics/006/a.jpg, which /pics/007/c.jpg has too; and one nobody has)
    let shared = format!("{:032x}", 6 * 3);
    let nobody = format!("{:032x}", 999_999);
    let known = library_hashes(&c, c.photos(), [shared.as_str(), nobody.as_str()].into_iter());
    assert_eq!(known.len(), 1);
    let whole: HashMap<String, PhotoId> = c.photos().filter_map(|p| p.content_hash.clone().map(|h| (h, p.id))).collect();
    assert_eq!(known.get(&shared), whole.get(&shared));
    assert!(matches!(&c.photo(known[&shared]).unwrap().source, Source::File { path } if path == "/pics/007/c.jpg"));
}

/// Given a session with a library, when an import is set up, then no table of the library is
/// made on the spot (that is the session's thread); it is made when the first files are
/// prepared, and then finds a file the library has by its path and one it has by its content.
#[test]
fn an_import_looks_the_library_up_when_it_prepares_files() {
    let mut s = Session::new();
    s.catalog = library(50);
    let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, ..ImportOptions::default() }).unwrap();
    assert!(job.by_path.is_empty() && job.by_hash.is_empty() && job.library.is_some(), "nothing is looked up yet");
    let out = job.prepare_files(vec!["/pics/007/a.jpg".into()], &std::sync::atomic::AtomicBool::new(false));
    assert!(job.library.is_none(), "looked up once");
    assert_eq!((job.by_path.len(), job.by_hash.len()), (150, 100));
    assert!(matches!(out.items.as_slice(), [PreparedItem::Duplicate { reason: "path", existing: Some(_), .. }]), "found by its path");
    // what the options said when the import was set up decides, whatever is made of them after
    let id = s.catalog.photos().next().unwrap().id;
    s.catalog.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, on_deleted: OnDeleted::Fresh, ..ImportOptions::default() }).unwrap();
    job.opts.on_deleted = OnDeleted::Skip;
    job.prepare_files(Vec::new(), &std::sync::atomic::AtomicBool::new(false));
    assert_eq!(job.by_path.len(), 149, "the trashed photo was passed over, as set up");
}

/// Given a photo in Recently Deleted and an import that replaces such photos with a fresh
/// import, when the library is looked up, then that photo is no duplicate (as before the lookup
/// moved to the first files).
#[test]
fn a_trashed_photo_is_not_looked_up_when_imports_replace_it() {
    let mut s = Session::new();
    s.catalog = library(2);
    // (a photo whose content is its own: nobody else in this library has it)
    let id = s.catalog.photos().find(|p| p.file_name == "b.jpg").unwrap().id;
    s.catalog.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    for (on_deleted, expected) in [(OnDeleted::Fresh, 5), (OnDeleted::Skip, 6)] {
        let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, on_deleted, ..ImportOptions::default() }).unwrap();
        job.prepare_files(Vec::new(), &std::sync::atomic::AtomicBool::new(false));
        assert_eq!(job.by_path.len(), expected, "{on_deleted:?}");
        let its_content = s.catalog.photo(id).and_then(|p| p.content_hash.clone()).unwrap();
        assert_eq!(job.by_hash.contains_key(&its_content), on_deleted == OnDeleted::Skip, "{on_deleted:?}");
    }
}

/// Given a Cancel that is set when a batch of files the library already has is prepared (they
/// need no work, so the Cancel came after the last file that had any), when the batch ends,
/// then it says it was not cut short: every file has its item, whatever the flag says by then.
#[test]
fn a_batch_prepared_to_its_end_is_not_cut_short_by_a_later_cancel() {
    let mut s = Session::new();
    s.catalog = library(50);
    let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, ..ImportOptions::default() }).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let out = job.prepare_files(vec!["/pics/007/a.jpg".into(), "/pics/007/b.jpg".into()], &cancel);
    assert_eq!(out.items.len(), 2, "both files have their item");
    assert!(!out.cut_short, "nothing was left undone");
}

/// Given a Cancel that comes before a file of the batch is prepared, when the batch ends, then
/// it says it was cut short, and that file has no item.
#[test]
fn a_batch_cancel_stopped_before_a_file_is_cut_short() {
    let mut s = Session::new();
    s.catalog = library(50);
    let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, ..ImportOptions::default() }).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let out = job.prepare_files(vec!["/pics/007/a.jpg".into(), "/pics/007/new.jpg".into()], &cancel);
    assert_eq!(out.items.len(), 1, "only the known file has its item");
    assert!(out.cut_short, "the new file was left undone");
}

/// A folder of files for a review, and a session that notes which of them it reads in full. The files are made up: the
/// first line is the capture time. Like the native ones, the header probe gives no content hash and the whole probe does.
struct Card {
    dir: PathBuf,
    s: Session,
    read_in_full: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Card {
    fn new(tag: &str, files: &[(&str, &str)]) -> Card {
        let dir = std::env::temp_dir().join(format!("lc-card-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, content) in files {
            std::fs::write(dir.join(name), content).unwrap();
        }
        fn describe(path: &str, whole: bool) -> Result<ProbeInfo, String> {
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
            let meta = file.metadata().map_err(|e| e.to_string())?;
            Ok(ProbeInfo {
                format: "CR2".into(),
                width: 6,
                height: 4,
                file_size: bytes.len() as u64,
                captured: String::from_utf8_lossy(&bytes).lines().next().map(str::to_string),
                content_hash: whole.then(|| lightcraft_preview::hash_bytes(&bytes).to_string()),
                sparse_header: !whole,
                file_modified_stamp: crate::files::modified_stamp(&meta),
                file_number: lightcraft_catalog::file_number::file_number(&file, &meta),
                ..Default::default()
            })
        }
        let read_in_full = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let noted = read_in_full.clone();
        let mut s = Session::new();
        s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
            noted.lock().unwrap().push(name_of(path));
            describe(path, true)
        }));
        s.media.header_probe =
            Some(std::sync::Arc::new(move |path: &str| if path.ends_with("odd.cr2") { Err("not understood".into()) } else { describe(path, false) }));
        Card { dir, s, read_in_full }
    }

    /// A photo of the library with `content`, whose file (elsewhere) is not there.
    fn add_photo(&mut self, name: &str, content: &str, with: impl FnOnce(&mut Photo)) -> PhotoId {
        let id = self.s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/pics/{name}") }, name, "CR2", 6, 4, "2026-01-01");
        p.file_size = content.len() as u64;
        p.content_hash = Some(hash_of(content));
        with(&mut p);
        self.s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    }

    fn review(&mut self) -> Vec<ImportCandidate> {
        scan(&mut self.s, &[self.dir.to_string_lossy().to_string()])
    }

    /// The files read in full since the last time this was asked, by name.
    fn read(&self) -> Vec<String> {
        let mut read = std::mem::take(&mut *self.read_in_full.lock().unwrap());
        read.sort();
        read
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn name_of(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

fn hash_of(content: &str) -> String {
    lightcraft_preview::hash_bytes(content.as_bytes()).to_string()
}

/// How the review marks the file `name`: the kind of duplicate, and the photo that has it.
fn mark_of(found: &[ImportCandidate], name: &str) -> (Option<String>, Option<u64>) {
    found.iter().find(|c| c.name == name).map(|c| (c.duplicate.clone(), c.existing)).unwrap()
}

/// Given a card of new raws (two of one size, taken at different times), when it is reviewed, then no file is read in
/// full and each is described; the import that follows reads each once and stores its content hash, unless it is one
/// that adds files by their headers alone.
#[test]
fn a_review_of_new_raws_reads_none_of_them_in_full() {
    let files = [("a.cr2", "2026-01-01T10:00:00\nfirst"), ("b.cr2", "2026-01-01T10:00:01\nother"), ("c.cr2", "2026-01-01T10:00:02\nlonger one")];
    for headers_only in [false, true] {
        let mut card = Card::new("new", &files);
        card.add_photo("had.cr2", "2025-01-01T10:00:00\na photo of another size", |_| {});
        let found = card.review();
        assert_eq!(card.read(), Vec::<String>::new());
        assert_eq!(found.len(), files.len());
        for c in &found {
            assert!(c.duplicate.is_none() && c.error.is_none() && c.width > 0 && c.file_size > 0 && c.captured.is_some(), "{c:?}");
        }
        // (reviewed again: the probes that were kept will do)
        assert_eq!(card.review(), found);
        assert_eq!(card.read(), Vec::<String>::new());
        let paths: Vec<String> = found.into_iter().map(|c| c.path).collect();
        let report = import_with(&mut card.s, &paths, &ImportOptions { headers_only, ..Default::default() }).unwrap();
        assert_eq!(report.imported.len(), files.len(), "{report:?}");
        assert_eq!(card.read(), if headers_only { Vec::new() } else { files.map(|(name, _)| name.to_string()).to_vec() });
        for (id, (_, content)) in report.imported.iter().zip(files) {
            let hash = card.s.catalog.photo(PhotoId(*id)).unwrap().content_hash.clone();
            assert_eq!(hash, (!headers_only).then(|| hash_of(content)));
        }
    }
}

/// Given a raw that was reviewed by its headers, when another one of the same size takes its place before the Copy
/// (taken at another time, or alike but written at another time, or alike in that too but another file), then it is not
/// copied and the report says why; a review after that, or before the Copy, shows the new one, and it is copied.
#[test]
fn a_raw_replaced_after_its_review_is_not_copied() {
    let reviewed = "2026-01-01T10:00:00\nfirst";
    let alike = "2026-01-01T10:00:00\nother";
    for (tag, replacement, age) in
        [("facts", "2026-01-01T10:00:09\nother", 60), ("stamp", alike, 30), ("file", alike, 60), ("file-reviewed-again", alike, 60)]
    {
        let mut card = Card::new(&format!("replaced-{tag}"), &[("a.cr2", reviewed), ("b.cr2", "2026-01-01T10:00:01\nsecond")]);
        let dest = card.dir.join("copied");
        if tag.starts_with("file") && !lightcraft_catalog::file_number::numbers_last(&card.dir.join("a.cr2")) {
            lightcraft_testkit::skip!(System, "the file system of {} is not known to keep a file's number", card.dir.display());
            continue;
        }
        // (written beside it and moved over it, as a program that saves a file safely does)
        let write = |content: &str, age: u64| {
            let new = card.dir.join("a.tmp");
            let mut file = std::fs::File::create(&new).unwrap();
            std::io::Write::write_all(&mut file, content.as_bytes()).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 - age)).unwrap();
            drop(file);
            std::fs::rename(&new, card.dir.join("a.cr2")).unwrap();
        };
        write(reviewed, 60);
        let destination = Some(dest.to_string_lossy().to_string());
        let opts = ImportOptions { mode: ImportMode::Copy, destination, reviewed: true, ..Default::default() };
        let files = |found: Vec<ImportCandidate>| -> Vec<String> { found.into_iter().filter(|c| c.duplicate.is_none()).map(|c| c.path).collect() };
        let paths = files(scan(&mut card.s, &[card.dir.to_string_lossy().to_string()]));
        assert_eq!((paths.len(), card.read()), (2, Vec::new()), "{tag}");
        assert_eq!(reviewed.len(), replacement.len());
        write(replacement, age);
        if tag == "file-reviewed-again" {
            let paths = files(scan(&mut card.s, &[card.dir.to_string_lossy().to_string()]));
            let report = import_with(&mut card.s, &paths, &opts).unwrap();
            assert!(report.imported.len() == 2 && report.failed.is_empty(), "{report:?}");
            let hashes: Vec<_> = report.imported.iter().map(|id| card.s.catalog.photo(PhotoId(*id)).unwrap().content_hash.clone()).collect();
            assert!(hashes.contains(&Some(hash_of(replacement))), "{hashes:?}");
            continue;
        }
        // (with a file that is gone in the selection: it fails too, but it is not one that changed)
        let gone = card.dir.join("gone.cr2");
        let mut selection = paths.clone();
        selection.push(gone.to_string_lossy().to_string());
        let report = import_with(&mut card.s, &selection, &opts).unwrap();
        assert_eq!(report.imported.len(), 1, "{tag}: the other raw is copied: {report:?}");
        assert!(
            report.failed.len() == 2 && format!("{:?}", report.failed).contains("a.cr2") && format!("{:?}", report.failed).contains("scan again"),
            "{report:?}"
        );
        assert!(report.changed.len() == 1 && report.changed[0].ends_with("a.cr2"), "only the raw that changed is said to have: {report:?}");
        assert!(report.failed.iter().any(|(path, _)| path.ends_with("gone.cr2")), "{report:?}");

        let again = files(scan(&mut card.s, &[card.dir.join("a.cr2").to_string_lossy().to_string()]));
        let report = import_with(&mut card.s, &again, &opts).unwrap();
        assert_eq!(report.imported.len(), 1, "{tag}: {report:?}");
        let hash = card.s.catalog.photo(PhotoId(report.imported[0])).unwrap().content_hash.clone();
        assert_eq!(hash, Some(hash_of(replacement)), "{tag}");
    }
}

/// Given a raw that was reviewed by its headers and not imported, when it is written again and then browsed in Local, or
/// imported without confirming that review (by `library.import` on its folder, by a job with the default options as for
/// files dropped on the window, or as an Auto Import that adds in place hands it out), then it is read again and taken
/// as it is now. An import that does confirm the review refuses it.
#[test]
fn a_raw_changed_after_a_review_left_aside_is_read_again() {
    let now = "2026-01-01T10:00:09\nother";
    for how in ["local", "command", "dropped", "auto-add", "confirmed"] {
        let local = how == "local";
        let mut card = Card::new(&format!("left-{how}"), &[("a.cr2", "2026-01-01T10:00:00\nfirst")]);
        let path = card.dir.join("a.cr2");
        card.review();
        assert_eq!(card.read(), Vec::<String>::new());
        std::fs::write(&path, now).unwrap();
        if how == "command" || how == "confirmed" {
            let params = serde_json::json!({"paths": [card.dir.to_string_lossy()], "reviewed": how == "confirmed"});
            let report = card.s.execute("library.import", &params).unwrap();
            let count = |key: &str| report[key].as_array().map_or(0, Vec::len);
            let refused = usize::from(how == "confirmed");
            assert_eq!((count("imported"), count("failed"), count("changedSinceReview")), (1 - refused, refused, refused), "{report}");
            let hashes: Vec<_> = card.s.catalog.photos().map(|p| p.content_hash.clone()).collect();
            assert_eq!(hashes, if how == "confirmed" { Vec::new() } else { vec![Some(hash_of(now))] });
        } else if how == "auto-add" {
            let params = serde_json::json!({"paths": [path.to_string_lossy()], "mode": "add", "onDeleted": "skip"});
            let req = crate::cmd::library::import_params(&card.s, &params).unwrap();
            let mut job = ImportJob::new(&mut card.s, req.opts).unwrap();
            let out = job.prepare_files(vec![path.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
            assert!(matches!(out.items.as_slice(), [PreparedItem::Ready(_)]), "{out:?}");
        } else if local {
            let report = card.s.execute("library.browse", &serde_json::json!({"path": card.dir.to_string_lossy()})).unwrap();
            assert_eq!((report["new"].as_u64(), report["failed"].as_u64()), (Some(1), Some(0)), "{report}");
            let hashes: Vec<_> = card.s.catalog.photos().map(|p| p.content_hash.clone()).collect();
            assert_eq!(hashes, [Some(hash_of(now))]);
        } else {
            let mut job = ImportJob::new(&mut card.s, ImportOptions { mode: ImportMode::Add, ..Default::default() }).unwrap();
            let out = job.prepare_files(vec![path.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
            assert!(matches!(out.items.as_slice(), [PreparedItem::Ready(_)]), "{out:?}");
        }
        assert_eq!(card.read(), ["a.cr2"], "{how}");
    }
}

/// Given files of the size of a library photo, when they are reviewed, then they are read in full and only the one with
/// the photo's content is marked, also when a review before the photo was imported knew them by their headers.
#[test]
fn a_review_reads_a_file_of_a_library_photos_size_in_full() {
    let had = "2026-01-01T10:00:00\nsame";
    let mut card = Card::new("size", &[("copy.cr2", had), ("new.cr2", "2026-01-01T10:00:02\nlonger"), ("other.cr2", "2026-01-01T10:00:01\nelse")]);
    card.review();
    assert_eq!(card.read(), Vec::<String>::new(), "nothing to compare with yet");
    // (its capture time was edited: the size alone decides)
    let id = card.add_photo("had.cr2", had, |p| p.captured = Some("2020-01-01T00:00:00".into()));
    let found = card.review();
    assert_eq!(card.read(), ["copy.cr2", "other.cr2"]);
    assert_eq!(mark_of(&found, "copy.cr2"), (Some("content".into()), Some(id.0)));
    assert_eq!(mark_of(&found, "other.cr2"), (None, None));
    assert_eq!(mark_of(&found, "new.cr2"), (None, None));
}

/// Given two copies of one new raw on a card, and a third of their size taken at another time, when the card is reviewed,
/// then the copies are read in full and the second is marked; every file is counted once.
#[test]
fn a_review_tells_copies_on_the_card_apart() {
    let twin = "2026-01-01T10:00:00\nsame";
    let mut card = Card::new("twins", &[("a.cr2", twin), ("b.cr2", twin), ("c.cr2", "2026-01-01T10:00:01\nelse")]);
    let (input, paths) = ScanInput::new(&mut card.s, &[card.dir.to_string_lossy().to_string()]);
    let progress = ScanProgress::default();
    let found = scan_with(input, &paths, &progress).candidates;
    assert_eq!(card.read(), ["a.cr2", "b.cr2"]);
    assert_eq!(mark_of(&found, "a.cr2"), (None, None));
    assert_eq!(mark_of(&found, "b.cr2"), (Some("content".into()), None));
    assert_eq!(mark_of(&found, "c.cr2"), (None, None));
    let count = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!((count(&progress.done), count(&progress.total)), (3, 3));
}

/// Given many copies of one new raw on a card and a raw of its own, when ✕ comes while the copies are read in full, then
/// the ones not reached are listed as not read and not vouched for, and the raw of its own is listed as it was found.
#[test]
fn a_review_stopped_while_it_tells_copies_apart_keeps_what_it_has() {
    let names: Vec<String> = (0..200).map(|i| format!("twin-{i:03}.cr2")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "2026-01-01T10:00:00\nsame")).collect();
    files.push(("own.cr2", "2026-01-01T10:00:01\na size of its own"));
    let mut card = Card::new("stopped", &files);
    let progress = ScanProgress::default();
    let (whole, cancel) = (card.s.media.file_probe.take().unwrap(), progress.cancel.clone());
    card.s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        whole(path)
    }));
    let (input, paths) = ScanInput::new(&mut card.s, &[card.dir.to_string_lossy().to_string()]);
    let out = scan_with(input, &paths, &progress);
    let read = card.read();
    assert!(!read.is_empty() && read.len() < names.len(), "{} of the copies were reached", read.len());
    for c in &out.candidates {
        let reached = c.name == "own.cr2" || read.contains(&c.name);
        assert_eq!((c.error.is_none(), c.width > 0, out.probes.contains_key(&c.path)), (reached, reached, reached), "{c:?}");
    }
    assert_eq!(out.candidates.len(), files.len());
}

/// Given a raw that was only browsed in Local and a copy of it beside it, when the folder is reviewed, then the copy is
/// read in full and marked as the browsed one's.
#[test]
fn a_review_finds_the_copy_of_a_browsed_raw() {
    let content = "2026-01-01T10:00:00\nsame";
    let mut card = Card::new("browsed", &[("a.cr2", content), ("copy.cr2", content)]);
    let browsed = card.dir.join("a.cr2").to_string_lossy().to_string();
    card.add_photo("a.cr2", content, |p| (p.source, p.local) = (Source::File { path: browsed.clone() }, true));
    let found = card.review();
    assert_eq!(card.read(), ["copy.cr2"]);
    let copy = found.iter().find(|c| c.name == "copy.cr2").unwrap();
    assert_eq!((copy.duplicate.as_deref(), copy.browsed_twin.as_ref()), (Some("content"), Some(&browsed)));
}

/// Given a raw whose headers can't be read, when it is reviewed, then it is read in full instead of listed as unreadable.
#[test]
fn a_review_reads_a_file_in_full_when_its_headers_fail() {
    let mut card = Card::new("odd", &[("a.cr2", "2026-01-01T10:00:00\nfirst"), ("odd.cr2", "2026-01-01T10:00:01\nsecond one")]);
    let found = card.review();
    assert_eq!(card.read(), ["odd.cr2"]);
    assert!(found.iter().all(|c| c.error.is_none() && c.width > 0), "{found:?}");
}

/// Given a photo in Recently Deleted whose record states no size, when its file is reviewed, then the file is read in
/// full, and offered for the restore.
#[test]
fn a_review_reads_a_deleted_photos_file_in_full() {
    let content = "2026-01-01T10:00:00\nsame";
    let mut card = Card::new("deleted", &[("a.cr2", content)]);
    let path = card.dir.join("a.cr2").to_string_lossy().to_string();
    let id = card.add_photo("a.cr2", content, |p| {
        (p.source, p.file_size, p.captured, p.deleted) = (Source::File { path }, 0, Some("2020-01-01T00:00:00".into()), true);
    });
    let found = card.review();
    assert_eq!(card.read(), ["a.cr2"]);
    assert_eq!(mark_of(&found, "a.cr2"), (Some("path".into()), Some(id.0)));
    assert!(found[0].restore_refused.is_none(), "{found:?}");
}

/// Given library photos that don't state the size of the raw they came from (one without a size, one converted to DNG),
/// when copies of those raws are reviewed, then the ones taken when a photo was are read in full and marked. The copy of
/// the photo whose capture time was edited is listed as new, and the import still skips it and says so.
#[test]
fn a_duplicate_the_review_cannot_tell_is_skipped_by_the_import() {
    let (unsized_, converted, edited) = ("2026-01-01T10:00:00\na", "2026-01-01T10:00:01.250+02:00\nbb", "2026-01-01T10:00:02\nccc");
    let mut card = Card::new("untold", &[("converted.cr2", converted), ("edited.cr2", edited), ("unsized.cr2", unsized_)]);
    let of_unsized = card.add_photo("1.cr2", unsized_, |p| (p.file_size, p.captured) = (0, Some("2026-01-01T10:00:00".into())));
    let of_converted = card.add_photo("2.dng", "the DNG of it", |p| {
        p.dng_origin = Some(Box::new((hash_of(converted), hash_of("the DNG of it"))));
        p.captured = Some("2026-01-01T10:00:01".into());
    });
    let of_edited = card.add_photo("3.cr2", edited, |p| (p.file_size, p.captured) = (0, Some("2020-01-01T00:00:00".into())));
    let found = card.review();
    assert_eq!(card.read(), ["converted.cr2", "unsized.cr2"]);
    assert_eq!(mark_of(&found, "unsized.cr2"), (Some("content".into()), Some(of_unsized.0)));
    assert_eq!(mark_of(&found, "converted.cr2"), (Some("content".into()), Some(of_converted.0)));
    assert_eq!(mark_of(&found, "edited.cr2"), (None, None));

    let path = card.dir.join("edited.cr2").to_string_lossy().to_string();
    let report = import(&mut card.s, &[path], ImportMode::Add).unwrap();
    assert!(report.imported.is_empty() && report.failed.is_empty(), "{report:?}");
    assert_eq!(report.duplicates.iter().map(|d| (d.existing, d.reason)).collect::<Vec<_>>(), [(Some(of_edited.0), "content")]);
}
