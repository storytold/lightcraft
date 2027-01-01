//! A synchronize ordered while the folder is still being scanned (`early.rs`) does what the finished scan would
//! have led to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::json;

use super::{EarlySync, SyncChoice, SyncCommit, SyncInput, SyncJob, SyncMode, SyncProgress, SyncReport, SyncStep, scan_or_synchronize};
use crate::Session;
use crate::import::batch_size;
use crate::media::ProbeInfo;

const EVERYTHING: SyncChoice = SyncChoice { import_new: true, relink_moved: true, remove_missing: true, read_metadata: true };

struct Scratch(PathBuf);

impl Scratch {
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).components().collect::<PathBuf>().to_string_lossy().into_owned()
    }
    fn write(&self, rel: &str, content: &str) {
        let path = self.path(rel);
        std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    fn rename(&self, from: &str, to: &str) {
        std::fs::create_dir_all(Path::new(&self.path(to)).parent().unwrap()).unwrap();
        std::fs::rename(self.path(from), self.path(to)).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Reads = Arc<Mutex<HashMap<String, usize>>>;
/// Done once, by the thread that reads the third file.
type OnThirdRead = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// A library of `trip` (and one photo outside it), whose folder then changed in every way a synchronize knows. A
/// photo's content is its file's bytes, and its height their number.
fn changed_folder(tag: &str) -> (Scratch, Session, Reads) {
    let (dir, s, reads, _) = changed_folder_noticing_reads(tag);
    (dir, s, reads)
}

fn changed_folder_noticing_reads(tag: &str) -> (Scratch, Session, Reads, OnThirdRead) {
    let root = std::env::temp_dir().join(format!("lc-sync-early-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = Scratch(root);
    for name in ["keep", "gone", "moved", "hashless", "deleted", "news"] {
        dir.write(&format!("trip/{name}.jpg"), &format!("{name:>12}{}", name.len() * 1000));
    }
    dir.write("elsewhere/known.jpg", "known elsewhere");
    let reads = Reads::default();
    let third = OnThirdRead::default();
    let (counted, on_third) = (reads.clone(), third.clone());
    let mut s = Session::new();
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        let read = {
            let mut counted = counted.lock().unwrap();
            *counted.entry(p.to_string()).or_default() += 1;
            counted.len()
        };
        if read >= 3
            && let Some(then) = on_third.lock().unwrap().take()
        {
            then();
        }
        let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
        Ok(ProbeInfo {
            width: 60,
            height: u32::try_from(bytes.len()).unwrap(),
            format: "JPEG".into(),
            file_size: bytes.len() as u64,
            content_hash: Some(String::from_utf8_lossy(&bytes).into_owned()),
            ..Default::default()
        })
    }));
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("library.import", &json!({"paths": [dir.path("trip"), dir.path("elsewhere")]})).unwrap();
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name.starts_with(name)).unwrap().id;
    let deleted = id(&s, "deleted");
    s.execute("photo.delete", &json!({"ids": [deleted.0]})).unwrap();
    // (as a photo taken over from another catalog: its content was never read)
    let mut hashless = (**s.catalog.photo(id(&s, "hashless")).unwrap()).clone();
    hashless.content_hash = None;
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: hashless.id }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(hashless) }).unwrap();

    std::fs::remove_file(dir.path("trip/gone.jpg")).unwrap();
    // (found first by the walk, or last)
    dir.rename("trip/moved.jpg", "trip/a/renamed.jpg");
    dir.rename("trip/hashless.jpg", "trip/z/renamed too.jpg");
    dir.write("trip/m/copy of known.jpg", "known elsewhere");
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/>
</rdf:RDF></x:xmpmeta>"#;
    dir.write("trip/news.xmp", xmp);
    std::fs::File::options().write(true).open(dir.path("trip/news.xmp")).unwrap().set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
    for folder in 0..5 {
        for i in 0..batch_size() {
            dir.write(&format!("trip/new{folder}/{i:02}.jpg"), &format!("new {folder} {i}"));
        }
        dir.write(&format!("trip/new{folder}/twice.jpg"), "in each folder");
    }
    reads.lock().unwrap().clear();
    (dir, s, reads, third)
}

/// Every photo: file, whether it is in Recently Deleted, rating. (Of files with the same content, any may be the
/// one imported.)
fn holdings(dir: &Scratch, s: &Session) -> Vec<(String, bool, u8)> {
    let mut v: Vec<_> = s
        .catalog
        .photos()
        .map(|p| {
            let lightcraft_catalog::Source::File { path } = &p.source else { panic!("not a file: {p:?}") };
            let file = path.replace(&*dir.0.to_string_lossy(), "").replace('\\', "/");
            let name = if file.ends_with("twice.jpg") { "twice.jpg".to_string() } else { file };
            (name, p.deleted, p.rating)
        })
        .collect();
    v.sort();
    v
}

struct Ordered {
    early: Arc<EarlySync>,
    steps: Arc<Mutex<Vec<(SyncStep, bool)>>>,
    commit: SyncCommit,
}

/// Order a synchronize of the folder `input` scans. Each step is kept, with whether the listing was over by then.
fn order(s: &mut Session, input: &SyncInput, path: &str, mode: SyncMode, choice: SyncChoice, progress: &Arc<SyncProgress>) -> Ordered {
    let (work, commit) = SyncJob::start_early(s, path, input.basis(), mode, choice).unwrap();
    let (early, steps) = (Arc::new(EarlySync::default()), Arc::new(Mutex::new(Vec::new())));
    let (out, p) = (steps.clone(), progress.clone());
    assert!(early.order(
        work,
        Box::new(move |step| {
            out.lock().unwrap().push((step, p.listing().is_none()));
            true
        })
    ));
    Ordered { early, steps, commit }
}

fn commit(s: &mut Session, ordered: Ordered) -> SyncReport {
    let Ordered { steps, mut commit, .. } = ordered;
    for (step, _) in steps.lock().unwrap().drain(..) {
        commit.apply(s, step);
    }
    commit.finish(s)
}

/// Synchronize ordered during the listing: as after the whole scan, but photos are handed over before the listing is
/// over, and nothing but new photos is.
#[test]
fn ordered_during_the_listing_it_does_what_the_finished_scan_leads_to() {
    for mode in [SyncMode::Full, SyncMode::Fast] {
        let choice = SyncChoice { read_metadata: mode == SyncMode::Full, ..EVERYTHING };
        let (dir, mut s, _) = changed_folder(&format!("waited-{mode:?}"));
        let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
        let changes = super::scan_with_mode(input, &SyncProgress::default(), mode).there().unwrap();
        let waited = super::synchronize(&mut s, changes, choice).unwrap();
        assert!(waited.relinked == 2 && waited.removed == 1 && waited.failed.is_empty(), "{waited:?}");
        let expected = holdings(&dir, &s);

        let (dir, mut s, reads) = changed_folder(&format!("early-{mode:?}"));
        let undo0 = s.undo.len();
        let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
        let progress = Arc::new(SyncProgress::default());
        let ordered = order(&mut s, &input, &dir.path("trip"), mode, choice, &progress);
        assert!(scan_or_synchronize(input, &progress, mode, &ordered.early).is_none());
        {
            let steps = ordered.steps.lock().unwrap();
            assert!(steps.iter().any(|(_, listed)| !listed), "photos came while the folder was listed");
            assert!(steps.iter().all(|(step, listed)| *listed || matches!(step, SyncStep::Import(_))), "the rest waits for the listing");
        }
        assert!(reads.lock().unwrap().values().all(|n| *n == 1), "read twice: {:?}", reads.lock().unwrap());
        let (done, total) = progress.counts();
        assert_eq!(done, total, "all of it was done");
        assert_eq!(commit(&mut s, ordered), waited, "{mode:?}");
        assert_eq!(holdings(&dir, &s), expected, "{mode:?}");
        assert_eq!(s.undo.len(), undo0 + 1, "one undo step");
    }
}

/// Ordered once the listing is over, while the files are read: what was read is not read again.
#[test]
fn ordered_while_files_are_read_it_goes_on_from_there() {
    let (dir, mut s, reads) = changed_folder("reading");
    let changes = super::scan(&mut s, &dir.path("trip"), false).unwrap();
    let waited = super::synchronize(&mut s, changes, EVERYTHING).unwrap();
    let expected = holdings(&dir, &s);
    drop(dir);
    drop(reads);

    let (dir, mut s, reads, third) = changed_folder_noticing_reads("reading");
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = Arc::new(SyncProgress::default());
    let ordered = order(&mut s, &input, &dir.path("trip"), SyncMode::Full, EVERYTHING, &progress);
    // hand the order in once a few files were read
    let (work, send) = {
        let order = ordered.early.close().unwrap();
        (order.work, order.send)
    };
    let early = Arc::new(EarlySync::default());
    let e = early.clone();
    *third.lock().unwrap() = Some(Box::new(move || assert!(e.order(work, send), "the scan was still running")));
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &early).is_none());
    assert!(reads.lock().unwrap().values().all(|n| *n == 1), "read twice: {:?}", reads.lock().unwrap());
    assert_eq!(commit(&mut s, ordered), waited);
    assert_eq!(holdings(&dir, &s), expected);
}

/// Stopped while the folder is listed: nothing is taken for missing, and the counts say that work was left.
#[test]
fn stopped_during_the_listing_it_removes_nothing_and_says_so() {
    let (dir, mut s, _) = changed_folder("stopped");
    let before = s.catalog.photos().filter(|p| p.deleted).count();
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = Arc::new(SyncProgress::default());
    let (work, commit) = SyncJob::start_early(&mut s, &dir.path("trip"), input.basis(), SyncMode::Full, EVERYTHING).unwrap();
    let mut commit = commit;
    let (early, steps) = (EarlySync::default(), Arc::new(Mutex::new(Vec::new())));
    let (out, cancel) = (steps.clone(), progress.files.cancel.clone());
    assert!(early.order(
        work,
        Box::new(move |step| {
            out.lock().unwrap().push(step);
            cancel.store(true, Relaxed);
            true
        })
    ));
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &early).is_none());
    for step in steps.lock().unwrap().drain(..) {
        commit.apply(&mut s, step);
    }
    let report = commit.finish(&mut s);
    assert!(report.imported > 0 && report.relinked == 0 && report.removed == 0, "{report:?}");
    assert_eq!(s.catalog.photos().filter(|p| p.deleted).count(), before);
    let (done, total) = progress.counts();
    assert!(done < total, "{done} of {total}");
}

/// The folder (a share, say) goes away while it is synchronized: its photos are not missing, and the end says it is
/// gone, also when nothing was to be removed.
#[test]
fn a_folder_that_goes_away_meanwhile_loses_no_photo() {
    for (tag, remove_missing) in [("away", true), ("away-keep", false)] {
        let (dir, mut s, _) = changed_folder(tag);
        let before = holdings(&dir, &s).iter().filter(|p| p.1).count();
        let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
        let progress = Arc::new(SyncProgress::default());
        let choice = SyncChoice { remove_missing, ..EVERYTHING };
        let (work, mut commit) = SyncJob::start_early(&mut s, &dir.path("trip"), input.basis(), SyncMode::Full, choice).unwrap();
        let (early, steps) = (EarlySync::default(), Arc::new(Mutex::new(Vec::new())));
        let (out, from, to) = (steps.clone(), dir.path("trip"), dir.path("away"));
        assert!(early.order(
            work,
            Box::new(move |step| {
                let _ = std::fs::rename(&from, &to);
                out.lock().unwrap().push(step);
                true
            })
        ));
        assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &early).is_none());
        for step in steps.lock().unwrap().drain(..) {
            commit.apply(&mut s, step);
        }
        let report = commit.finish(&mut s);
        assert!(report.offline && report.removed == 0 && report.relinked == 0, "{tag}: {report:?}");
        assert!(!report.failed.is_empty(), "{tag}: and it is said wherever the report goes: {report:?}");
        assert_eq!(holdings(&dir, &s).iter().filter(|p| p.1).count(), before, "{tag}: nothing was removed");
    }
}

/// The app is in use while the folder is listed: a photo edited meanwhile keeps the edit, whatever its sidecar says.
#[test]
fn a_photo_changed_while_the_folder_is_listed_is_left_as_it_is() {
    let (dir, mut s, _) = changed_folder("edited");
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = Arc::new(SyncProgress::default());
    let ordered = order(&mut s, &input, &dir.path("trip"), SyncMode::Full, EVERYTHING, &progress);
    let news = s.catalog.photos().find(|p| p.file_name == "news.jpg").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [news.0], "rating": 2})).unwrap();
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &ordered.early).is_none());
    let report = commit(&mut s, ordered);
    assert_eq!((report.read, report.failed.len()), (0, 1), "{report:?}");
    assert_eq!(s.catalog.photo(news).unwrap().rating, 2);
}

#[test]
fn a_file_replaced_while_the_folder_is_listed_is_not_relinked() {
    let (dir, mut s, reads) = changed_folder("replaced");
    let renamed = dir.path("trip/a/renamed.jpg");
    let (probe, path, done) = (s.media.file_probe.clone().unwrap(), renamed.clone(), Mutex::new(false));
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        // (a file of a folder listed well after it: the moved file has been read by then)
        if p.contains("new4") && !std::mem::replace(&mut *done.lock().unwrap(), true) {
            std::fs::write(&path, "somebody else's picture").unwrap();
        }
        probe(p)
    }));
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = Arc::new(SyncProgress::default());
    let ordered = order(&mut s, &input, &dir.path("trip"), SyncMode::Full, EVERYTHING, &progress);
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &ordered.early).is_none());
    let report = commit(&mut s, ordered);
    assert_eq!(reads.lock().unwrap()[&renamed], 2, "read again once it changed");
    // only the other moved photo is found again: the replacement is a new photo, and the one it replaced is missing
    assert_eq!(report.relinked, 1, "{report:?}");
    let held = holdings(&dir, &s);
    assert!(held.contains(&("/trip/a/renamed.jpg".into(), false, 0)), "{held:?}");
    assert!(held.contains(&("/trip/moved.jpg".into(), true, 0)), "{held:?}");
}

#[test]
fn a_file_moved_on_while_the_folder_is_listed_is_found_where_it_went() {
    let (dir, mut s, _) = changed_folder("moved-on");
    let (from, to) = (dir.path("trip/a/renamed.jpg"), dir.path("trip/z/again.jpg"));
    let (probe, done) = (s.media.file_probe.clone().unwrap(), Mutex::new(false));
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        // (a folder's files are read once the next one is listed: here after the first place is read, and before the
        // second is listed)
        if p.contains("new2") && !std::mem::replace(&mut *done.lock().unwrap(), true) {
            std::fs::create_dir_all(Path::new(&to).parent().unwrap()).unwrap();
            std::fs::rename(&from, &to).unwrap();
        }
        probe(p)
    }));
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = Arc::new(SyncProgress::default());
    let ordered = order(&mut s, &input, &dir.path("trip"), SyncMode::Full, EVERYTHING, &progress);
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &ordered.early).is_none());
    let report = commit(&mut s, ordered);
    assert_eq!(report.relinked, 2, "{report:?}");
    let held = holdings(&dir, &s);
    assert!(held.contains(&("/trip/z/again.jpg".into(), false, 0)), "{held:?}");
    assert!(held.iter().all(|(file, ..)| file != "/trip/a/renamed.jpg" && file != "/trip/moved.jpg"), "{held:?}");
}

/// With Import new photos off nothing comes in early, so no file is read until the listing is over: one read before
/// then, and replaced by a moved photo, would not be looked at again.
#[test]
fn without_import_no_file_is_read_before_the_listing_is_over() {
    let choice = SyncChoice { import_new: false, ..EVERYTHING };
    let (dir, mut s, _) = changed_folder("relink-waited");
    let changes = super::scan(&mut s, &dir.path("trip"), false).unwrap();
    let waited = super::synchronize(&mut s, changes, choice).unwrap();
    assert_eq!(waited.relinked, 2, "{waited:?}");
    let expected = holdings(&dir, &s);

    let (dir, mut s, _) = changed_folder("relink-early");
    let progress = Arc::new(SyncProgress::default());
    let listed = Arc::new(Mutex::new(Vec::new()));
    let (probe, at, over) = (s.media.file_probe.clone().unwrap(), progress.clone(), listed.clone());
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        over.lock().unwrap().push(at.listing().is_none());
        probe(p)
    }));
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let ordered = order(&mut s, &input, &dir.path("trip"), SyncMode::Full, choice, &progress);
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &ordered.early).is_none());
    {
        let listed = listed.lock().unwrap();
        assert!(!listed.is_empty() && listed.iter().all(|over| *over), "read during the listing: {listed:?}");
    }
    assert_eq!(commit(&mut s, ordered), waited);
    assert_eq!(holdings(&dir, &s), expected);
}

/// A JPEG and a raw of one name share `IMG.xmp`, which is the raw's, also when the JPEG is read in an earlier batch:
/// with a file or a folder listed between the two, or with neither.
#[test]
fn a_jpeg_read_before_its_raw_leaves_it_the_sidecar() {
    for (tag, between) in [("adjacent", None), ("file", Some("pair.k.jpg")), ("folder", Some("pair.m/other.jpg"))] {
        jpeg_then_raw(tag, between);
    }
}

fn jpeg_then_raw(tag: &str, between: Option<&str>) {
    let root = std::env::temp_dir().join(format!("lc-sync-early-pair-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = Scratch(root);
    dir.write("trip/keep.jpg", "kept");
    let mut s = Session::new();
    probe_by_content(&mut s);
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("library.import", &json!({"paths": [dir.path("trip")]})).unwrap();
    // (the JPEG ends the first batch, the raw would start the second)
    for i in 1..batch_size() {
        dir.write(&format!("trip/new/a{i:02}.jpg"), &format!("new {i}"));
    }
    dir.write("trip/new/pair.jpg", "the pair's JPEG");
    dir.write("trip/new/pair.nef", "the pair's raw");
    if let Some(between) = between {
        dir.write(&format!("trip/new/{between}"), "between the two");
    }
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/>
</rdf:RDF></x:xmpmeta>"#;
    dir.write("trip/new/pair.xmp", xmp);
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = Arc::new(SyncProgress::default());
    let ordered = order(&mut s, &input, &dir.path("trip"), SyncMode::Full, EVERYTHING, &progress);
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &ordered.early).is_none());
    let report = commit(&mut s, ordered);
    assert_eq!(report.imported, batch_size() + 1 + usize::from(between.is_some()), "{tag}: {report:?}");
    let held = holdings(&dir, &s);
    for (file, rating) in [("/trip/new/pair.jpg", 0), ("/trip/new/pair.nef", 4)] {
        assert!(held.contains(&(file.into(), false, rating)), "{tag}: {file} rated {rating}: {held:?}");
    }
}

/// Photos are what their bytes say, `.nef` files raws: all of one size in pixels.
fn probe_by_content(s: &mut Session) {
    s.media.file_probe = Some(Arc::new(|p: &str| {
        let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
        let raw = p.ends_with(".nef");
        Ok(ProbeInfo {
            width: 60,
            height: 40,
            format: if raw { "NEF" } else { "JPEG" }.into(),
            kind: if raw { lightcraft_catalog::MediaKind::Raw } else { lightcraft_catalog::MediaKind::Image },
            file_size: bytes.len() as u64,
            content_hash: Some(String::from_utf8_lossy(&bytes).into_owned()),
            ..Default::default()
        })
    }));
}

/// A raw that could be a photo of the library moved there waits for the listing to end, while the JPEG beside it is
/// read at once: `IMG.xmp` is the raw's all the same.
#[test]
fn a_raw_held_back_as_a_moved_photo_keeps_the_sidecar() {
    let root = std::env::temp_dir().join(format!("lc-sync-early-held-raw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = Scratch(root);
    dir.write("trip/old.nef", "0123456789");
    let mut s = Session::new();
    probe_by_content(&mut s);
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("library.import", &json!({"paths": [dir.path("trip")]})).unwrap();
    // (a photo without a recorded content: a new file of its size in bytes and pixels could be it)
    let mut old = (**s.catalog.photos().next().unwrap()).clone();
    old.content_hash = None;
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: old.id }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(old) }).unwrap();
    dir.write("trip/new/pair.jpg", "the pair's JPEG");
    dir.write("trip/new/pair.nef", "abcdefghij");
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/>
</rdf:RDF></x:xmpmeta>"#;
    dir.write("trip/new/pair.xmp", xmp);
    let input = SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = Arc::new(SyncProgress::default());
    let ordered = order(&mut s, &input, &dir.path("trip"), SyncMode::Full, EVERYTHING, &progress);
    assert!(scan_or_synchronize(input, &progress, SyncMode::Full, &ordered.early).is_none());
    commit(&mut s, ordered);
    let held = holdings(&dir, &s);
    for (file, rating) in [("/trip/new/pair.jpg", 0), ("/trip/new/pair.nef", 4)] {
        assert!(held.contains(&(file.into(), false, rating)), "{file} rated {rating}: {held:?}");
    }
}
