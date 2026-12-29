//! Issue #102: catalog format versions. Older formats load and are upgraded; a newer format is
//! refused with a clear error and left untouched (never read in part, truncated or set aside).

use crate::journal::{
    COMPACT_RECORDS_FORMAT_VERSION, FORMATS, LOG, MASK_CURVE_FORMAT_VERSION, MASK_MIXER_FORMAT_VERSION, SNAPSHOT, VERSION,
    WHOLE_PHOTO_MASK_FORMAT_VERSION, encode_record, has_history_provenance,
};
use crate::*;
use lightcraft_develop::{Mask, PointColor};
use lightcraft_geom::Point;
use std::sync::{Arc, Mutex};

fn photo(c: &mut Catalog) -> Op {
    let id = c.alloc_photo_id();
    Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, "p.jpg", "JPEG", 4, 3, "2026-01-01")) }
}

/// A catalog with two photos and the log line for a third op on top of it.
fn legacy_parts() -> (Catalog, String, Catalog) {
    let mut c = Catalog::new();
    for _ in 0..2 {
        let op = photo(&mut c);
        c.apply(op).unwrap();
    }
    let base = c.clone();
    let id = c.photos().next().unwrap().id;
    let op = Op::SetRating { id, rating: 4 };
    c.apply(op.clone()).unwrap();
    (base, format!("{}\n", encode_record(3, &op)), c)
}

fn snapshot_version(m: &MemStore) -> u64 {
    let v: serde_json::Value = serde_json::from_slice(&m.get(SNAPSHOT).unwrap()).unwrap();
    v["version"].as_u64().unwrap()
}

#[test]
fn v1_library_loads_and_is_upgraded() {
    let (base, log, full) = legacy_parts();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":1,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    m.set(LOG, log.into_bytes());
    let (mut j, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!((r.replayed, r.upgraded_from), (1, Some(1)));
    // rewritten in this format before anything is appended
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    assert!(m.get(LOG).unwrap().is_empty());
    assert_eq!(j.seq(), 3);
    j.append(&[Op::SetLabelName { label: ColorLabel::ALL[0], name: Some("x".into()) }]).unwrap();
    drop(j);
    let (_, _, r) = Journal::open(Box::new(m)).unwrap();
    assert_eq!((r.replayed, r.upgraded_from), (1, None));
}

/// A library saved before albums could be ordered by hand opens as it was and is rewritten in the current format.
#[test]
fn v2_library_loads_and_is_upgraded() {
    let (base, log, full) = legacy_parts();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":2,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    m.set(LOG, log.into_bytes());
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!((r.replayed, r.upgraded_from), (1, Some(2)));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// A library saved before keywords could be listed on their own opens as it was and is rewritten
/// in the current format.
#[test]
fn v3_library_loads_and_is_upgraded() {
    let (base, log, full) = legacy_parts();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":3,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    m.set(LOG, log.into_bytes());
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!((r.replayed, r.upgraded_from), (1, Some(3)));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// A v6 library (before preview-only photos recorded which version decided it, #662) opens with
/// an empty stamp on its preview-only photos, so they are rechecked once, and is rewritten in the
/// current format.
#[test]
fn v6_preview_only_photo_loads_unstamped_and_is_upgraded() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/p/a.cr3".into() }, "a.cr3", "CR3", 160, 120, "2026-01-01");
    p.kind = MediaKind::Raw;
    p.preview_only = Some("Cr3 files are not decoded yet".into());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let snap = c.to_snapshot();
    assert!(!snap.contains("preview_checked"), "an empty stamp isn't written");
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":6,\"seq\":1,\"catalog\":{snap}}}\n").into_bytes());
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    let p = loaded.photo(id).unwrap();
    assert_eq!(p.preview_only.as_deref(), Some("Cr3 files are not decoded yet"));
    assert_eq!(p.preview_checked, "");
    assert_eq!(r.upgraded_from, Some(6));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// A local Curve with RGB and blue points.
fn mask_curve() -> lightcraft_develop::PointCurves {
    lightcraft_develop::PointCurves {
        master: vec![Point::new(0.0, 0.0), Point::new(0.5, 0.62), Point::new(1.0, 1.0)],
        blue: vec![Point::new(0.0, 0.1), Point::new(1.0, 1.0)],
        ..Default::default()
    }
}

/// A library from before `Mask.curve` (its masks have none) opens as it was and is rewritten in this build's format;
/// a library with a mask curve keeps the curve across an unrelated op and the next snapshot.
#[test]
fn mask_curve_survives_open_op_and_snapshot() {
    let mut c = Catalog::new();
    let op = photo(&mut c);
    c.apply(op).unwrap();
    let id = c.photos().next().unwrap().id;
    let mut plain = DevelopSettings::default();
    plain.masks.push(Mask { id: 1, ..Mask::default() });
    c.apply(Op::SetDevelop { id, settings: Arc::new(plain), label: "Mask".into(), edited: None }).unwrap();

    // a mask without a curve is upgraded to the current format
    assert!(!serde_json::to_string(&c.photo(id).unwrap().develop.masks[0]).unwrap().contains("curve"), "an empty curve isn't written");
    let m = MemStore::new();
    let previous = MASK_CURVE_FORMAT_VERSION - 1;
    m.set(SNAPSHOT, snap_at(previous, &c, ""));
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.upgraded_from, Some(previous));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    assert_eq!(loaded.to_snapshot(), c.to_snapshot());

    // the current format: a mask curve is kept across an unrelated op and a snapshot
    let want = mask_curve();
    let curved = DevelopSettings { masks: vec![Mask { id: 1, curve: want.clone(), ..Default::default() }], ..Default::default() };
    c.apply(Op::SetDevelop { id, settings: Arc::new(curved), label: "Curve".into(), edited: None }).unwrap();
    let m = MemStore::new();
    m.set(SNAPSHOT, snap_at(VERSION, &c, ""));
    let (mut j, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.upgraded_from, None);
    assert_eq!(loaded.photo(id).unwrap().develop.masks[0].curve, want);
    let mut loaded = loaded;
    let op = Op::SetRating { id, rating: 5 };
    j.append(std::slice::from_ref(&op)).unwrap();
    loaded.apply(op).unwrap();
    j.snapshot(&loaded).unwrap();
    drop(j);
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    let (_, reread, r) = Journal::open(Box::new(m)).unwrap();
    assert_eq!((r.replayed, r.upgraded_from), (0, None));
    assert_eq!(reread.photo(id).unwrap().rating, 5);
    assert_eq!(reread.photo(id).unwrap().develop.masks[0].curve, want);
}

/// A library of format `from` with a folder label (a record without `made`) opens as it was and is
/// rewritten in the current format; a folder made afterwards is saved with it. A build of format
/// `from` then refuses the library by the rule `newer_snapshot_is_refused_untouched` tests.
fn folder_records_library_is_upgraded(from: u32) {
    let (mut base, _, _) = legacy_parts();
    let op = base.folder_label_op("/p", Some(ColorLabel::Red));
    base.apply(op).unwrap();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":{from},\"seq\":3,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    m.set(LOG, Vec::new());
    let (mut j, mut c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.upgraded_from, Some(from));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    assert_eq!(c.folder_color_label("/p"), Some(ColorLabel::Red));
    assert!(!c.holds_made_folder("/p"), "no folder was made in a v{from} library");
    let made = c.folder_made_op("/p/new");
    c.apply(made.clone()).unwrap();
    j.append(&[made]).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    let (_, reopened, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.upgraded_from, None);
    assert!(reopened.holds_made_folder("/p/new"));
    assert_eq!(reopened.folder_color_label("/p"), Some(ColorLabel::Red));
    // a build of format `from` refuses a snapshot above it
    assert!(snapshot_version(&m) > u64::from(from));
}

#[test]
fn v12_library_with_folder_records_is_upgraded_and_the_new_format_is_refused_by_older_builds() {
    folder_records_library_is_upgraded(12);
}

#[test]
fn v13_library_with_folder_records_is_upgraded_and_the_new_format_is_refused_by_older_builds() {
    folder_records_library_is_upgraded(13);
}

/// Format 38 introduced a mask's Curve. A format 38 library with a folder label still
/// upgrades and keeps the label when a new folder is made.
#[test]
fn v38_library_written_without_made_is_upgraded_and_the_new_format_is_refused_by_older_builds() {
    folder_records_library_is_upgraded(38);
}

/// Format 40 is the last one written before `FolderRecord.made`: such a library has no `made`
/// and is upgraded on open.
#[test]
fn v40_library_written_without_made_is_upgraded_and_the_new_format_is_refused_by_older_builds() {
    folder_records_library_is_upgraded(40);
}

#[test]
fn versionless_log_only_library_is_upgraded() {
    let mut c = Catalog::new();
    let op = photo(&mut c);
    c.apply(op.clone()).unwrap();
    let m = MemStore::new();
    m.set(LOG, format!("{}\n", encode_record(1, &op)).into_bytes());
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(loaded.to_snapshot(), c.to_snapshot());
    assert_eq!(r.upgraded_from, Some(0));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// A new library gets a snapshot in this format at once, so an older build never sees a bare log
/// it would read in part.
#[test]
fn new_library_is_written_in_this_format() {
    let m = MemStore::new();
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.created);
    assert_eq!(r.upgraded_from, None);
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

fn assert_refused_untouched(m: &MemStore) {
    let before = m.files.lock().unwrap().clone();
    let e = Journal::open(Box::new(m.clone())).err().expect("refused");
    assert!(matches!(e, CatalogError::Newer(_)), "{e:?}");
    let msg = e.to_string();
    assert!(msg.contains("newer version of LightCraft") && msg.contains("left unchanged"), "{msg}");
    assert_eq!(*m.files.lock().unwrap(), before, "nothing modified, nothing renamed");
}

#[test]
fn newer_snapshot_is_refused_untouched() {
    let (base, log, _) = legacy_parts();
    let m = MemStore::new();
    m.set(
        SNAPSHOT,
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":{},\"seq\":2,\"catalog\":{}}}\n", VERSION + 1, base.to_snapshot()).into_bytes(),
    );
    m.set(LOG, log.into_bytes());
    assert_refused_untouched(&m);
    // even when its catalog doesn't parse as this version's
    let m = MemStore::new();
    m.set(
        SNAPSHOT,
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":{},\"seq\":2,\"catalog\":{{\"photos\":7}}}}\n", VERSION + 1).into_bytes(),
    );
    assert_refused_untouched(&m);
    let e = Journal::open(Box::new(m)).err().unwrap().to_string();
    assert!(e.contains(&format!("v{}", VERSION + 1)), "{e}");
}

/// Issue #3962: `catalog.snap` at stamp `version` holding `base`, with `extra` spliced in as more
/// top-level members (empty: an ordinary snapshot).
fn snap_at(version: u32, base: &Catalog, extra: &str) -> Vec<u8> {
    format!("{{\"format\":\"lightcraft-catalog\",\"version\":{version},{extra}\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes()
}

/// The readable stamps the layout tests run at: this build's and an older one.
const READABLE: [u32; 2] = [VERSION, VERSION - 1];

/// A snapshot at a readable stamp with a top-level key this format never writes (a fork that kept
/// its photos elsewhere) is refused untouched, not loaded as a catalog without them and then saved
/// over by the upgrade or the next snapshot (#3962). Before the fix the open succeeded.
#[test]
fn unknown_top_level_key_is_refused_untouched() {
    let (base, log, _) = legacy_parts();
    for version in READABLE {
        for (key, extra) in [("segments", r#""segments":["0001.seg","0002.seg"],"#), ("photoIndex", r#""photoIndex":{"count":2},"#)] {
            let m = MemStore::new();
            m.set(SNAPSHOT, snap_at(version, &base, extra));
            m.set(LOG, log.clone().into_bytes());
            assert_refused_untouched(&m);
            let e = Journal::open(Box::new(m)).err().unwrap().to_string();
            assert!(e.contains(&format!("{key:?}")) && e.contains("layout isn't one this version reads"), "v{version}: {e}");
        }
    }
}

/// A `segments` folder next to an otherwise ordinary snapshot: the snapshot isn't the whole
/// library, so it is refused untouched (#3962). Also with no snapshot at all, where a new empty
/// one would otherwise be written beside the folder. Before the fix the open succeeded.
#[test]
fn segments_folder_is_refused_untouched() {
    let (base, log, _) = legacy_parts();
    for version in READABLE {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap_at(version, &base, ""));
        m.set(LOG, log.clone().into_bytes());
        m.set("segments/0001.seg", b"photos live here".to_vec());
        assert_refused_untouched(&m);
        let e = Journal::open(Box::new(m)).err().unwrap().to_string();
        assert!(e.contains("\"segments\" folder") && e.contains("layout isn't one this version reads"), "v{version}: {e}");
    }
    // no snapshot, with and without a log: refused for the folder, and no catalog.snap or
    // catalog.log appears beside it
    for log in [None, Some(log)] {
        let m = MemStore::new();
        m.set("segments/0001.seg", b"photos live here".to_vec());
        if let Some(log) = &log {
            m.set(LOG, log.clone().into_bytes());
        }
        assert_refused_untouched(&m);
        let e = Journal::open(Box::new(m.clone())).err().unwrap().to_string();
        assert!(e.contains("\"segments\" folder") && e.contains("layout isn't one this version reads"), "log {}: {e}", log.is_some());
        assert_eq!(m.get(SNAPSHOT), None, "no snapshot written beside the folder");
        assert_eq!(m.get(LOG).is_some(), log.is_some(), "no log created");
    }
}

/// A store that can't tell whether a `segments` folder is there fails the open with that error,
/// before anything is written: guessing "no folder" would let the upgrade or a new snapshot save
/// over a library it couldn't see (#3962). With a snapshot and without one.
#[test]
fn a_folder_check_that_fails_stops_the_open_untouched() {
    let (base, log, _) = legacy_parts();
    for snap in [Some(snap_at(VERSION - 1, &base, "")), None] {
        let t = crate::tests_torn_append::Torn::default();
        if let Some(snap) = &snap {
            t.files.set(SNAPSHOT, snap.clone());
        }
        t.files.set(LOG, log.clone().into_bytes());
        t.folder_fails.store(true, std::sync::atomic::Ordering::SeqCst);
        let before = t.files.files.lock().unwrap().clone();
        let e = Journal::open(Box::new(t.clone())).err().expect("the open fails");
        assert!(matches!(&e, CatalogError::Io(m) if m.contains("folder listing refused")), "snapshot {}: {e:?}", snap.is_some());
        assert_eq!(*t.files.files.lock().unwrap(), before, "nothing written, nothing renamed");
        // the same store once it can answer: the library opens
        t.folder_fails.store(false, std::sync::atomic::Ordering::SeqCst);
        Journal::open(Box::new(t)).unwrap();
    }
}

/// A snapshot whose top level isn't an object is corrupt, not newer and not a catalog, and keeps
/// its bytes (#3962): an array, a string, a number or `null`, and an array that reads as the
/// stamp (`[format, version]`, which the header check takes) and so reaches the key check.
#[test]
fn non_object_snapshot_is_corrupt_and_untouched() {
    let stamp_array = format!("[\"lightcraft-catalog\",{VERSION}]\n");
    for top in ["[]", "\"lightcraft-catalog\"", "7", "null", stamp_array.as_str()] {
        let m = MemStore::new();
        m.set(SNAPSHOT, top.as_bytes().to_vec());
        let e = Journal::open(Box::new(m.clone())).err().expect("refused");
        assert!(matches!(&e, CatalogError::Corrupt(msg) if msg.starts_with(SNAPSHOT)), "{top:.20}: {e:?}");
        assert_eq!(m.get(SNAPSHOT).as_deref(), Some(top.as_bytes()), "{top:.20}: snapshot untouched");
        assert_eq!(m.get(LOG), None, "{top:.20}: no log created");
    }
}

/// The checks behind the one-pass read keep their order (#3989): a snapshot whose keys come in
/// another order than this build writes them, or whose catalog doesn't parse, still gets the
/// answer of stamp, then layout, then catalog — not the first problem the pass ran into.
#[test]
fn snapshot_checks_keep_their_order_off_the_one_pass_read() {
    let (base, log, full) = legacy_parts();
    let cat = base.to_snapshot();
    let open = |snap: String| {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap.into_bytes());
        m.set(LOG, log.clone().into_bytes());
        (Journal::open(Box::new(m.clone())), m)
    };
    // the catalog first, the stamp last: still a readable library
    let (r, _) = open(format!("{{\"catalog\":{cat},\"seq\":2,\"version\":{VERSION},\"format\":\"lightcraft-catalog\"}}"));
    assert_eq!(r.unwrap().1.to_snapshot(), full.to_snapshot());
    // an unknown key after a catalog that doesn't parse: refused for the key, not corrupt
    let (r, m) = open(format!("{{\"format\":\"lightcraft-catalog\",\"version\":{VERSION},\"seq\":2,\"catalog\":{{\"photos\":7}},\"segments\":[]}}"));
    assert!(matches!(r.err(), Some(CatalogError::Newer(e)) if e.contains("\"segments\"")));
    assert_refused_untouched(&m);
    // a newer stamp after the catalog: refused for the version
    let (r, _) = open(format!("{{\"format\":\"lightcraft-catalog\",\"catalog\":{cat},\"seq\":2,\"version\":{}}}", VERSION + 1));
    assert!(matches!(r.err(), Some(CatalogError::Newer(e)) if e.contains(&format!("v{}", VERSION + 1))));
    // a key twice: corrupt, as the header check finds it
    let (r, _) = open(format!("{{\"format\":\"lightcraft-catalog\",\"version\":{VERSION},\"version\":{VERSION},\"seq\":2,\"catalog\":{cat}}}"));
    assert!(matches!(r.err(), Some(CatalogError::Corrupt(e)) if e.contains("duplicate field")));
}

/// The same refusal through the native store, where the folder is a real directory: the snapshot
/// and log keep their bytes and no file is added (#3962). Before the fix the open succeeded.
#[test]
fn segments_folder_on_disk_is_refused_untouched() {
    let (base, log, _) = legacy_parts();
    for version in READABLE {
        let dir = std::env::temp_dir().join(format!("lc-layout-{version}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("segments")).unwrap();
        std::fs::write(dir.join("segments").join("0001.seg"), b"photos live here").unwrap();
        let snap = snap_at(version, &base, "");
        std::fs::write(dir.join(SNAPSHOT), &snap).unwrap();
        std::fs::write(dir.join(LOG), log.as_bytes()).unwrap();
        let before = names(&dir);
        let e = Journal::open(Box::new(FsStore::open(&dir).unwrap())).err().expect("refused");
        assert!(matches!(e, CatalogError::Newer(_)), "{e:?}");
        assert_eq!(std::fs::read(dir.join(SNAPSHOT)).unwrap(), snap);
        assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), log.as_bytes());
        assert_eq!(names(&dir), before, "no file added or renamed");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// The entries of `dir`, sorted (what an open may not add to or rename).
fn names(dir: &std::path::Path) -> Vec<std::ffi::OsString> {
    let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    v.sort();
    v
}

/// The native store's `has_folder` on disk (#3962): a regular file named `segments` is no folder
/// (the library opens), a `segments` folder with no snapshot beside it is refused and no
/// `catalog.snap` or `catalog.log` is created, and a link to a folder counts as the folder.
#[test]
fn segments_entries_on_disk() {
    let (base, log, full) = legacy_parts();
    let dir = std::env::temp_dir().join(format!("lc-layout-entries-{}", std::process::id()));

    // a file called `segments`: no folder, the library opens
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("segments"), b"not a folder").unwrap();
    std::fs::write(dir.join(SNAPSHOT), snap_at(VERSION, &base, "")).unwrap();
    std::fs::write(dir.join(LOG), log.as_bytes()).unwrap();
    let mut store = FsStore::open(&dir).unwrap();
    assert!(!store.has_folder("segments").unwrap());
    let (_, c, _) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!(std::fs::read(dir.join("segments")).unwrap(), b"not a folder");

    // a `segments` folder and nothing else: refused, nothing created beside it
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("segments")).unwrap();
    std::fs::write(dir.join("segments").join("0001.seg"), b"photos live here").unwrap();
    let before = names(&dir);
    let e = Journal::open(Box::new(FsStore::open(&dir).unwrap())).err().expect("refused");
    assert!(matches!(&e, CatalogError::Newer(m) if m.contains("\"segments\" folder")), "{e:?}");
    assert_eq!(names(&dir), before, "no catalog.snap or catalog.log created");

    // a link to a folder elsewhere: what another build would read, so refused too
    #[cfg(unix)]
    {
        let elsewhere = std::env::temp_dir().join(format!("lc-layout-elsewhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&elsewhere);
        std::fs::create_dir_all(&elsewhere).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join("segments")).unwrap();
        let snap = snap_at(VERSION, &base, "");
        std::fs::write(dir.join(SNAPSHOT), &snap).unwrap();
        let before = names(&dir);
        assert!(FsStore::open(&dir).unwrap().has_folder("segments").unwrap());
        let e = Journal::open(Box::new(FsStore::open(&dir).unwrap())).err().expect("refused");
        assert!(matches!(e, CatalogError::Newer(_)), "{e:?}");
        assert_eq!(std::fs::read(dir.join(SNAPSHOT)).unwrap(), snap);
        assert_eq!(names(&dir), before, "no file added or renamed");
        assert_eq!(names(&elsewhere), Vec::<std::ffi::OsString>::new(), "nothing written through the link");
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file named `segments` does not stop the recovery of a damaged log on disk, which syncs the
/// copy it keeps: the library opens, the copy holds the log's bytes and the file is untouched.
#[test]
fn a_damaged_log_is_recovered_beside_a_file_named_segments() {
    let (base, log, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    // the first record damaged and a good one after it: damage, not a torn tail
    let bad = log.replacen("\"op\":{\"op\":\"", "\"op\":{\"op\":\"x", 1);
    assert_ne!(bad, log);
    let damaged = format!("{bad}{}\n", encode_record(4, &Op::SetRating { id, rating: 5 }));

    let dir = std::env::temp_dir().join(format!("lc-layout-damaged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("segments"), b"not a folder").unwrap();
    std::fs::write(dir.join(SNAPSHOT), snap_at(VERSION, &base, "")).unwrap();
    std::fs::write(dir.join(LOG), damaged.as_bytes()).unwrap();
    let (_, c, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert_eq!(c.to_snapshot(), base.to_snapshot());
    let name = r.damaged.expect("damage reported");
    assert_eq!(std::fs::read(dir.join(name)).unwrap(), damaged.as_bytes());
    assert_eq!(std::fs::read(dir.join("segments")).unwrap(), b"not a folder");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Controls for #3962: an ordinary library at a readable stamp still opens with its photos (a
/// `segments` *file* or a key-like string inside the catalog is no folder or top-level key), and a
/// stamp above [`VERSION`] is still refused for its version, even with an unknown key beside it.
#[test]
fn ordinary_layout_still_opens_and_a_newer_stamp_still_names_its_version() {
    let (base, log, full) = legacy_parts();
    for version in READABLE {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap_at(version, &base, ""));
        m.set(LOG, log.clone().into_bytes());
        m.set("segments", b"not a folder".to_vec());
        let (_, c, r) = Journal::open(Box::new(m)).unwrap();
        assert_eq!(c.to_snapshot(), full.to_snapshot());
        assert_eq!(r.upgraded_from, (version != VERSION).then_some(version));
    }
    let m = MemStore::new();
    m.set(SNAPSHOT, snap_at(VERSION + 1, &base, r#""segments":[],"#));
    assert_refused_untouched(&m);
    let e = Journal::open(Box::new(m)).err().unwrap().to_string();
    assert!(e.contains(&format!("is catalog format v{}", VERSION + 1)), "{e}");
}

/// A log record with a valid CRC whose op this version doesn't know: refused, not taken for a
/// torn tail (truncated) or damage (renamed) — wherever it is in the log.
#[test]
fn unknown_op_in_the_log_is_refused_untouched() {
    let (base, log, _) = legacy_parts();
    let future = |seq: u64| {
        let body = r#"{"op":"fromTheFuture","id":1,"what":"something new"}"#;
        format!("{{\"seq\":{seq},\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes()))
    };
    let snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":{VERSION},\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
    let id = base.photos().next().unwrap().id;
    let after = format!("{}\n", encode_record(5, &Op::SetRating { id, rating: 1 }));
    for log in [format!("{log}{}", future(4)), format!("{log}{}{after}", future(4)), format!("{}{log}", future(3))] {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap.clone().into_bytes());
        m.set(LOG, log.into_bytes());
        assert_refused_untouched(&m);
    }
    // a known op with a field of an unknown shape is "newer" too
    let body = r#"{"op":"setRating","id":1,"rating":"five stars"}"#;
    let m = MemStore::new();
    m.set(SNAPSHOT, snap.into_bytes());
    m.set(LOG, format!("{log}{{\"seq\":4,\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes())).into_bytes());
    assert_refused_untouched(&m);
}

/// A CRC mismatch is still damage / a torn tail (not "newer").
#[test]
fn bad_crc_is_still_a_torn_tail() {
    let (base, log, _) = legacy_parts();
    let m = MemStore::new();
    m.set(
        SNAPSHOT,
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":{VERSION},\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes(),
    );
    let body = r#"{"op":"fromTheFuture"}"#;
    m.set(LOG, format!("{log}{{\"seq\":4,\"crc\":1,\"op\":{body}}}\n").into_bytes());
    let (_, _, r) = Journal::open(Box::new(m)).unwrap();
    assert!(r.torn_bytes > 0 && r.damaged.is_none(), "{r:?}");
}

/// A v13 library (bursts as culling made them) reads every analysis as not arranged by hand and
/// is rewritten in the current format; a place set by hand survives the round trip, and none is
/// written for a photo left as culling placed it.
#[test]
fn v13_analysis_loads_unarranged_and_is_upgraded() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 160, 120, "2026-01-01");
    p.analysis = Some(Analysis { sharpness: 61.0, clipped: 0.01, group: Some(2), best: true, ..Default::default() });
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let snap = c.to_snapshot();
    assert!(!snap.contains("rank"), "nothing new is written for a burst culling made: {snap}");
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":13,\"seq\":1,\"catalog\":{snap}}}\n").into_bytes());
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    let a = loaded.photo(id).unwrap().analysis.unwrap();
    assert_eq!((a.group, a.best, a.rank, a.by_hand()), (Some(2), true, None, false));
    assert_eq!(r.upgraded_from, Some(13));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    // a place set by hand round-trips
    let mut c = loaded;
    let b = Analysis { rank: Some(1), best: false, ..a };
    c.apply(Op::SetAnalysis { id, analysis: Some(b) }).unwrap();
    let again: Catalog = serde_json::from_str(&c.to_snapshot()).unwrap();
    assert_eq!(again.photo(id).unwrap().analysis, Some(b));
}

#[test]
fn v14_denoiser_is_pinned_during_upgrade_and_only_once() {
    let mut base = Catalog::new();
    let id = base.alloc_photo_id();
    let mut local = Photo::new(id, Source::File { path: "/p/a.dng".into() }, "a.dng", "DNG", 160, 120, "2026-01-01");
    local.local = true;
    Arc::make_mut(&mut local.develop).enhance.denoise = 25.0;
    Arc::make_mut(&mut local.develop).enhance.denoise_on = Some(false);
    local.import_look = Some(local.develop.clone());
    local.set_local_baseline();
    base.apply(Op::AddPhoto { photo: Box::new(local) }).unwrap();

    let id2 = base.alloc_photo_id();
    let mut other = Photo::new(id2, Source::File { path: "/p/b.dng".into() }, "b.dng", "DNG", 160, 120, "2026-01-01");
    let legacy_pin = DenoiseModelPin { id: "legacy".into(), version: "1".into(), sha256: Some("a".repeat(64)) };
    let existing_pin = DenoiseModelPin { id: "existing".into(), version: "2".into(), sha256: None };
    let mut pinned = DevelopSettings::default();
    pinned.enhance.denoise = 40.0;
    pinned.enhance.denoise_model = Some(existing_pin.clone());
    other.versions.push(Version { name: "Saved".into(), created: "then".into(), settings: Arc::new(pinned), auto: false });
    let unedited = other.develop.clone();
    base.apply(Op::AddPhoto { photo: Box::new(other) }).unwrap();

    let mut step = DevelopSettings::default();
    step.enhance.denoise_on = Some(true);
    let op = Op::PushHistory { id: id2, step: HistoryStep { label: "Denoise".into(), settings: Arc::new(step), start: false, control: None } };
    let m = MemStore::new();
    let old = format!("{{\"format\":\"lightcraft-catalog\",\"version\":14,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes();
    m.set(SNAPSHOT, old.clone());
    let log = format!("{}\n", encode_record(3, &op)).into_bytes();
    m.set(LOG, log.clone());

    assert!(matches!(Journal::open(Box::new(m.clone())), Err(CatalogError::Invalid(why)) if why.contains("previous denoise model")));
    assert_eq!(m.get(SNAPSHOT), Some(old.clone()));
    assert_eq!(m.get(LOG), Some(log.clone()));
    let err = CatalogError::Io("cannot preserve the global model".into());
    assert_eq!(
        Journal::open_with_legacy_denoise(Box::new(m.clone()), || Err(CatalogError::Io("cannot preserve the global model".into()))).err(),
        Some(err)
    );
    assert_eq!(m.get(SNAPSHOT), Some(old.clone()));
    assert_eq!(m.get(LOG), Some(log));

    let (_, loaded, report) = Journal::open_with_legacy_denoise(Box::new(m.clone()), || Ok(legacy_pin.clone())).unwrap();
    assert_eq!((report.replayed, report.upgraded_from), (1, Some(14)));
    assert_eq!(m.get(&report.kept[0]), Some(old));
    let first = loaded.photo(id).unwrap();
    assert!(first.untouched_local());
    assert_eq!(first.develop.enhance.denoise_on, Some(false));
    assert_eq!(first.develop.enhance.denoise_model.as_ref(), Some(&legacy_pin));
    assert_eq!(first.import_look.as_ref().unwrap().enhance.denoise_model.as_ref(), Some(&legacy_pin));
    let second = loaded.photo(id2).unwrap();
    assert_eq!(second.develop, unedited);
    assert_eq!(second.history[0].settings.enhance.denoise_model.as_ref(), Some(&legacy_pin));
    assert_eq!(second.versions[0].settings.enhance.denoise_model.as_ref(), Some(&existing_pin));

    let snapshot = m.get(SNAPSHOT);
    let (_, reopened, report) = Journal::open_with_legacy_denoise(Box::new(m.clone()), || panic!("already migrated")).unwrap();
    assert_eq!(report.upgraded_from, None);
    assert_eq!(reopened.to_snapshot(), loaded.to_snapshot());
    assert_eq!(m.get(SNAPSHOT), snapshot);
}

#[test]
fn pinned_ops_protect_a_library_until_its_current_snapshot_is_durable() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FULL: AtomicBool = AtomicBool::new(true);
    for old_library in [true, false] {
        FULL.store(true, Ordering::SeqCst);
        let files = MemStore::new();
        let (base, old_log, _) = legacy_parts();
        let old_snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":14,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
        if old_library {
            files.set(SNAPSHOT, old_snap.as_bytes().to_vec());
            files.set(LOG, old_log.as_bytes().to_vec());
        }
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT && FULL.load(Ordering::SeqCst) };
        let (mut journal, mut catalog, report) = Journal::open(Box::new(store)).unwrap();
        assert_eq!(report.upgraded_from, None);
        let seq = journal.seq();
        let add = photo(&mut catalog);
        catalog.apply(add.clone()).unwrap();
        let id = catalog.photos().next().unwrap().id;
        let rating = Op::SetRating { id, rating: 1 };
        let mut develop = DevelopSettings::default();
        develop.enhance.denoise_model = Some(DenoiseModelPin { id: "custom".into(), version: "2".into(), sha256: Some("a".repeat(64)) });
        let develop = Arc::new(develop);
        let pinned = Op::Batch { ops: vec![Op::SetDevelop { id, settings: develop.clone(), label: "Model".into(), edited: None }] };
        catalog.apply(rating.clone()).unwrap();
        catalog.apply(pinned.clone()).unwrap();
        journal.append(&[add, rating.clone(), pinned.clone()]).unwrap();
        let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
        let mut tail = log.lines().rev();
        let protected = tail.next().unwrap();
        assert_eq!(tail.next().unwrap(), encode_record(seq + 2, &rating), "an ordinary edit stays readable");
        assert_eq!(journal::decode_record(protected), Some((seq + 3, pinned.clone())));
        // The v14 reader verifies the CRC, then deserializes the body directly as Op.
        // A valid CRC with an unknown op is Newer, which refuses the library untouched.
        let record: serde_json::Value = serde_json::from_str(protected).unwrap();
        let body = protected.split_once(",\"op\":").unwrap().1.strip_suffix('}').unwrap();
        assert_eq!(record["crc"].as_u64(), Some(u64::from(crc32fast::hash(body.as_bytes()))));
        assert!(serde_json::from_str::<Op>(body).is_err());

        // Reopening after a crash replays the tagged change from the log.
        let crashed = MemStore::new();
        if old_library {
            crashed.set(SNAPSHOT, old_snap.as_bytes().to_vec());
        }
        crashed.set(LOG, log.into_bytes());
        let (_, reopened, _) = Journal::open(Box::new(crashed)).unwrap();
        assert_eq!(reopened.photo(id).unwrap().develop, develop);

        FULL.store(false, Ordering::SeqCst);
        journal.snapshot(&catalog).unwrap();
        if old_library {
            assert_eq!(files.get("catalog.snap.v14-3"), Some(old_snap.into_bytes()));
            assert_eq!(files.get("catalog.log.v14-3"), Some(old_log.into_bytes()));
        }
        journal.append(std::slice::from_ref(&pinned)).unwrap();
        assert_eq!(String::from_utf8(files.get(LOG).unwrap()).unwrap(), encode_record(seq + 4, &pinned) + "\n");
    }
}

#[test]
fn an_album_with_a_custom_order_is_protected_while_the_library_is_in_its_old_format() {
    let files = MemStore::new();
    let (base, old_log, _) = legacy_parts();
    let old_snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":25,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
    files.set(SNAPSHOT, old_snap.into_bytes());
    files.set(LOG, old_log.into_bytes());
    let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, _) = Journal::open(Box::new(store)).unwrap();
    let seq = journal.seq();
    let ids: Vec<PhotoId> = catalog.photos().map(|p| p.id).collect();
    let (plain_id, ordered_id) = (catalog.alloc_album_id(), catalog.alloc_album_id());
    let plain = Op::AddAlbum { album: Album { photos: ids.clone(), ..Album::new(plain_id, "Plain") } };
    let ordered = Op::AddAlbum { album: Album { photos: ids.clone(), photo_order: vec![ids[1], ids[0]], ..Album::new(ordered_id, "Ordered") } };
    let batch = Op::Batch { ops: vec![ordered.clone()] };
    catalog.apply(plain.clone()).unwrap();
    catalog.apply(ordered.clone()).unwrap();
    journal.append(&[plain.clone(), ordered.clone(), batch.clone()]).unwrap();
    let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
    let mut tail = log.lines().rev();
    let (protected_batch, protected_album) = (tail.next().unwrap(), tail.next().unwrap());
    assert_eq!(tail.next().unwrap(), encode_record(seq + 1, &plain), "an album without an order stays readable");
    for (line, op) in [(protected_album, &ordered), (protected_batch, &batch)] {
        assert_eq!(journal::decode_record(line).map(|(_, op)| op), Some(op.clone()));
        let body = line.split_once(",\"op\":").unwrap().1.strip_suffix('}').unwrap();
        assert!(serde_json::from_str::<Op>(body).is_err(), "an older build refuses it");
        // what a format-25 build knows: a plain op, or the denoiser or Import-step tag around one
        #[derive(serde::Deserialize)]
        #[serde(tag = "op", rename_all = "camelCase")]
        enum Format25 {
            PinnedDenoise { change: Op },
            StartStep { change: Op },
        }
        let format25 = serde_json::from_str(body).map(|(Format25::PinnedDenoise { change } | Format25::StartStep { change })| change);
        assert!(format25.is_err(), "a format-25 build refuses it too");
    }
}

#[test]
fn a_bokeh_shape_is_protected_while_the_library_is_in_its_old_format() {
    use lightcraft_develop::Bokeh;
    let files = MemStore::new();
    let (base, old_log, _) = legacy_parts();
    let old_snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":34,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
    files.set(SNAPSHOT, old_snap.into_bytes());
    files.set(LOG, old_log.into_bytes());
    let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, report) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(report.upgraded_from, None);
    let seq = journal.seq();
    let id = catalog.photos().next().unwrap().id;
    let set = |bokeh: Bokeh| {
        let mut settings = DevelopSettings::default();
        settings.lens_blur.bokeh = bokeh;
        Op::SetDevelop { id, settings: Arc::new(settings), label: "Bokeh".into(), edited: None }
    };
    let (circle, ring) = (set(Bokeh::Circle), set(Bokeh::Ring));
    let batch = Op::Batch { ops: vec![set(Bokeh::CatEye)] };
    catalog.apply(circle.clone()).unwrap();
    catalog.apply(ring.clone()).unwrap();
    catalog.apply(batch.clone()).unwrap();
    journal.append(&[circle.clone(), ring.clone(), batch.clone()]).unwrap();
    let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
    let mut tail = log.lines().rev();
    let (protected_batch, protected_ring) = (tail.next().unwrap(), tail.next().unwrap());
    // (a library left behind gets whole records)
    let whole_circle = {
        let _full = crate::stored::writing_full();
        encode_record(seq + 1, &circle)
    };
    assert_eq!(tail.next().unwrap(), whole_circle, "a circle stays readable");
    for (line, op) in [(protected_ring, &ring), (protected_batch, &batch)] {
        assert_eq!(journal::decode_record(line).map(|(_, op)| op), Some(op.clone()));
        let body = line.split_once(",\"op\":").unwrap().1.strip_suffix('}').unwrap();
        assert!(serde_json::from_str::<Op>(body).is_err(), "an older build refuses it");
    }

    // a crash before the upgrade replays the tagged records
    let crashed = MemStore::new();
    crashed.set(SNAPSHOT, files.get(SNAPSHOT).unwrap());
    crashed.set(LOG, log.into_bytes());
    let (_, reopened, _) = Journal::open(Box::new(crashed)).unwrap();
    assert_eq!(reopened.photo(id).unwrap().develop.lens_blur.bokeh, Bokeh::CatEye);
}

#[test]
fn a_made_folder_is_protected_while_the_library_is_in_its_old_format() {
    let files = MemStore::new();
    let (base, old_log, _) = legacy_parts();
    let old_snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":40,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
    files.set(SNAPSHOT, old_snap.into_bytes());
    files.set(LOG, old_log.into_bytes());
    let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, report) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(report.upgraded_from, None);
    let seq = journal.seq();
    let labelled = catalog.folder_label_op("/p", Some(ColorLabel::Red));
    catalog.apply(labelled.clone()).unwrap();
    let made = catalog.folder_made_op("/p/new");
    let batch = Op::Batch { ops: vec![catalog.folder_made_op("/p/other")] };
    catalog.apply(made.clone()).unwrap();
    catalog.apply(batch.clone()).unwrap();
    journal.append(&[labelled.clone(), made.clone(), batch.clone()]).unwrap();
    let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
    let mut tail = log.lines().rev();
    let (protected_batch, protected_made) = (tail.next().unwrap(), tail.next().unwrap());
    assert_eq!(tail.next().unwrap(), encode_record(seq + 1, &labelled), "a label alone stays readable");
    for (line, op) in [(protected_made, &made), (protected_batch, &batch)] {
        assert_eq!(journal::decode_record(line).map(|(_, op)| op), Some(op.clone()));
        let body = line.split_once(",\"op\":").unwrap().1.strip_suffix('}').unwrap();
        assert!(serde_json::from_str::<Op>(body).is_err(), "an older build refuses it");
    }

    // a crash before the upgrade replays the tagged records
    let crashed = MemStore::new();
    crashed.set(SNAPSHOT, files.get(SNAPSHOT).unwrap());
    crashed.set(LOG, log.into_bytes());
    let (_, reopened, _) = Journal::open(Box::new(crashed)).unwrap();
    assert!(reopened.holds_made_folder("/p/new") && reopened.holds_made_folder("/p/other"));
}

#[test]
fn a_bokeh_shape_beside_older_protected_fields_is_refused_by_format_33() {
    use lightcraft_develop::Bokeh;
    let files = MemStore::new();
    let (base, old_log, _) = legacy_parts();
    // below every format that has a journal tag, so each check matches
    let old_snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":14,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
    files.set(SNAPSHOT, old_snap.into_bytes());
    files.set(LOG, old_log.into_bytes());
    let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, _) = Journal::open(Box::new(store)).unwrap();
    let id = catalog.photos().next().unwrap().id;
    let mut settings = DevelopSettings::default();
    settings.lens_blur.bokeh = Bokeh::Ring;
    let shaped = Arc::new(settings.clone());
    settings.enhance.denoise_model = Some(DenoiseModelPin { id: "custom".into(), version: "2".into(), sha256: None });
    let pinned = Arc::new(settings);
    let step = |settings, start| Op::PushHistory { id, step: HistoryStep { label: IMPORT_STEP.into(), settings, start, control: None } };
    let album = Album { photo_order: vec![id], photos: vec![id], ..Album::new(catalog.alloc_album_id(), "Ordered") };
    let set = |settings| Op::SetDevelop { id, settings, label: "Bokeh".into(), edited: None };
    let ops = [
        Op::Batch { ops: vec![set(shaped.clone()), step(shaped.clone(), true)] },
        Op::Batch { ops: vec![set(shaped), Op::AddAlbum { album }] },
        set(pinned),
    ];
    for op in &ops {
        catalog.apply(op.clone()).unwrap();
    }
    journal.append(&ops).unwrap();
    let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
    // what a format-33 build knows: a plain op, or one of the older tags around one
    #[derive(serde::Deserialize)]
    #[serde(tag = "op", rename_all = "camelCase")]
    enum Format33 {
        PinnedDenoise { change: Op },
        StartStep { change: Op },
        PinnedAlbumOrder { change: Op },
    }
    let lines: Vec<&str> = log.lines().collect();
    for (line, op) in lines[lines.len() - ops.len()..].iter().zip(&ops) {
        assert_eq!(journal::decode_record(line).map(|(_, op)| op), Some(op.clone()));
        let body = line.split_once(",\"op\":").unwrap().1.strip_suffix('}').unwrap();
        assert!(serde_json::from_str::<Op>(body).is_err(), "{body}");
        let format33 = serde_json::from_str(body)
            .map(|(Format33::PinnedDenoise { change } | Format33::StartStep { change } | Format33::PinnedAlbumOrder { change })| change);
        assert!(format33.is_err(), "a format-33 build refuses it: {body}");
    }
}

/// Both automatic and hand-picked profiles used five gain coefficients before v20. A library whose upgrade
/// is deferred must not journal measured attenuation, which an older reader would refuse the whole library for;
/// it is journaled once a snapshot has upgraded the library.
#[test]
fn vignette_gain_loads_and_attenuation_waits_for_the_upgrade() {
    use lightcraft_develop::LensSource;
    use serde_json::json;
    for (version, source) in [(16_u32, LensSource::Database), (17, LensSource::Chosen), (18, LensSource::Chosen), (19, LensSource::Chosen)] {
        let (base, _, _) = legacy_parts();
        let id = base.photos().next().unwrap().id;
        let key = id.0.to_string();
        let mut snap = json!({"format":"lightcraft-catalog", "version":version, "seq":2, "catalog":base});
        let gain = json!([0.5, 0.0, 0.0, 0.0, 0.0]);
        let mut lens = json!({"vignette":{"k":gain, "center":{"x":0.5, "y":0.5}, "radius":0.6}, "source":source});
        snap["catalog"]["photos"][&key]["embedded_lens"] = lens.clone();
        let files = MemStore::new();
        files.set(SNAPSHOT, serde_json::to_vec(&snap).unwrap());

        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let (mut journal, catalog, report) = Journal::open(Box::new(store)).unwrap();
        assert_eq!(report.upgraded_from, None);
        assert_eq!(snapshot_version(&files), u64::from(version));
        let loaded = catalog.photo(id).unwrap().embedded_lens.as_deref().unwrap();
        assert!(loaded.vignette.unwrap().gain_at_radius_squared(1.0) > 1.0);
        assert_eq!(serde_json::to_value(loaded).unwrap()["vignette"]["k"], gain);

        lens["vignette"]["k"] = json!({"attenuation":[-0.8, -0.3, 0.05]});
        let boxed: Box<lightcraft_develop::EmbeddedLens> = serde_json::from_value(lens).unwrap();
        let change = Op::SetEmbeddedLens { id, lens: Some(boxed.clone()) };
        let batch = Op::Batch { ops: vec![change.clone()] };
        let mut added = (**catalog.photo(id).unwrap()).clone();
        added.embedded_lens = Some(boxed);
        let add = Op::AddPhoto { photo: Box::new(added) };
        for op in [&change, &batch, &add] {
            assert!(journal.needs_snapshot_for(std::slice::from_ref(op)), "v{version}: attenuation needs the upgrade first");
            assert!(journal.append(std::slice::from_ref(op)).is_err());
            assert!(files.get(LOG).is_none_or(|log| log.is_empty()), "v{version}: nothing reached the log");
        }
        let rating = Op::SetRating { id, rating: 4 };
        assert!(!journal.needs_snapshot_for(std::slice::from_ref(&rating)));
        journal.append(std::slice::from_ref(&rating)).unwrap();
        drop(journal);

        // the plain store upgrades the library; then the attenuation is journaled and replays
        let (mut journal, _, report) = Journal::open(Box::new(files.clone())).unwrap();
        assert_eq!((report.upgraded_from, report.replayed), (Some(version), 1));
        assert_eq!(snapshot_version(&files), u64::from(VERSION));
        assert!(!journal.needs_snapshot_for(std::slice::from_ref(&change)));
        journal.append(std::slice::from_ref(&change)).unwrap();
        drop(journal);
        let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
        let last = log.lines().last().unwrap();
        assert_eq!(journal::decode_record(last), Some((4, change)));
        let record: serde_json::Value = serde_json::from_str(last).unwrap();
        let k = &record["op"]["lens"]["vignette"]["k"];
        assert_eq!(k, &json!({"attenuation":[-0.8, -0.3, 0.05]}));
        assert!(serde_json::from_value::<[f64; 5]>(k.clone()).is_err(), "older readers must reject the new coefficient shape");

        let (_, replayed, report) = Journal::open(Box::new(files.clone())).unwrap();
        assert_eq!((report.upgraded_from, report.replayed), (None, 1));
        let restored = replayed.photo(id).unwrap().embedded_lens.as_deref().unwrap();
        assert_eq!(restored.source, source);
        assert_eq!(restored.vignette.unwrap().gain_at_radius_squared(1.0), lightcraft_develop::EmbeddedVignette::MIN_ATTENUATION.recip());
        let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
        assert_eq!(reopened.photo(id).unwrap().embedded_lens.as_deref(), Some(restored));
    }
}

/// Both v18 and v19 readers already understand source facts. A deferred upgrade for lens shading
/// must not prevent Reload from saving the white balance it read from the file.
#[test]
fn v18_and_v19_can_still_journal_source_facts_during_a_deferred_lens_upgrade() {
    for version in [18, 19] {
        let (base, _, _) = legacy_parts();
        let id = base.photos().next().unwrap().id;
        let files = MemStore::new();
        files.set(SNAPSHOT, snap_at(version, &base, ""));
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let (mut journal, _, _) = Journal::open(Box::new(store)).unwrap();
        journal.append(&[Op::SetSourceWb { id, wb: Some((5200.0, 3.0)), relative: Some(true) }]).unwrap();
        drop(journal);
        let (_, catalog, report) = Journal::open(Box::new(files)).unwrap();
        assert_eq!((report.upgraded_from, report.replayed), (Some(version), 1));
        let photo = catalog.photo(id).unwrap();
        assert_eq!(photo.as_shot_wb, Some((5200.0, 3.0)));
        assert_eq!(photo.source_relative_wb, Some(true));
    }
}

/// A blocked snapshot upgrade must leave earlier features writable. Check the
/// next format as well so a newly added field cannot borrow its predecessor's stamp.
#[test]
fn deferred_upgrades_only_block_changes_the_snapshot_cannot_replay() {
    for version in 19..=29 {
        let (base, _, _) = legacy_parts();
        let id = base.photos().next().unwrap().id;
        let files = MemStore::new();
        files.set(SNAPSHOT, snap_at(version, &base, ""));
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let (mut journal, mut catalog, _) = Journal::open(Box::new(store)).unwrap();
        let mut check = |op, allowed| {
            let batch = Op::Batch { ops: vec![op] };
            let before = files.get(LOG);
            assert_eq!(journal.append(&[batch]).is_ok(), allowed, "format {version}");
            assert_eq!(files.get(LOG) != before, allowed, "format {version}");
        };
        let lens = serde_json::from_value(serde_json::json!({
            "vignette": {"k": {"attenuation": [-0.8, -0.3, 0.05]}, "center": {"x":0.5,"y":0.5}, "radius":0.6},
            "source": lightcraft_develop::LensSource::Chosen
        }))
        .unwrap();
        check(Op::SetEmbeddedLens { id, lens: Some(lens) }, version >= 20);
        let mut album = Album::new(catalog.alloc_album_id(), "Without a caption");
        album.smart = Some(Box::new(Filter { missing: Some("caption".into()), ..Default::default() }));
        check(Op::AddAlbum { album }, version >= 21);
        // A catalog with recipe support can still be too old for a JPEG-only album.
        let mut meta = catalog.photo(id).unwrap().meta.clone();
        meta.fuji_recipe_known = true;
        check(Op::SetMeta { id, meta: Box::new(meta) }, version >= 28);
        let mut jpeg = Album::new(catalog.alloc_album_id(), "JPEG");
        jpeg.smart = Some(Box::new(Filter { jpeg_only: true, ..Default::default() }));
        check(Op::AddAlbum { album: jpeg }, version >= 29);

        check(Op::SetRating { id, rating: 4 }, true);
    }
}

/// A reader through v22 would lose the raw alias on Add or refuse to replay a legacy DNG repair.
#[test]
fn dng_origins_wait_for_the_snapshot_upgrade_and_replay_together() {
    let (base, _, _) = legacy_parts();
    let mut added = (**base.photos().next().unwrap()).clone();
    let id = added.id;
    added.dng_origin = Some(Box::new(("raw".into(), "dng".into())));
    let change = Op::SetDngOrigin { id, origin: added.dng_origin.clone() };
    for version in [20, 21, 22] {
        let files = MemStore::new();
        files.set(SNAPSHOT, snap_at(version, &base, ""));
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let (mut journal, _, _) = Journal::open(Box::new(store)).unwrap();
        assert!(journal.append(&[Op::AddPhoto { photo: Box::new(added.clone()) }]).is_err());
        assert!(journal.append(&[Op::Batch { ops: vec![change.clone()] }]).is_err());
        journal.append(&[Op::SetRating { id, rating: 4 }]).unwrap();
        drop(journal);

        let (mut journal, _, report) = Journal::open(Box::new(files.clone())).unwrap();
        assert_eq!((report.upgraded_from, report.replayed), (Some(version), 1));
        journal.append(std::slice::from_ref(&change)).unwrap();
        drop(journal);
        let (_, catalog, _) = Journal::open(Box::new(files)).unwrap();
        assert_eq!(catalog.photo(id).unwrap().dng_origin.as_deref(), Some(&("raw".into(), "dng".into())));
    }
}

/// Guard for the version rule (see `journal` → *Format versions*): adding an [`Op`] variant breaks
/// this match. When it does, add a row to `journal::FORMATS` (flagged `NEW_OP`, naming the op), the
/// variant here under the new number and a sample of it to the list below (a variant that is neither
/// sampled nor one of format 1's fails the test too). A format that only adds serialized fields is a
/// `FIELDS` row instead.
#[test]
fn op_variants_are_versioned() {
    fn since(op: &Op) -> u32 {
        match op {
            Op::AddPhoto { .. }
            | Op::RemovePhoto { .. }
            | Op::SetRating { .. }
            | Op::SetFlag { .. }
            | Op::SetLabel { .. }
            | Op::SetDevelop { .. }
            | Op::SetMeta { .. }
            | Op::SetDeleted { .. }
            | Op::SetLocal { .. }
            | Op::SetVersions { .. }
            | Op::SetHistory { .. }
            | Op::PushHistory { .. }
            | Op::AddAlbum { .. }
            | Op::RemoveAlbum { .. }
            | Op::RenameAlbum { .. }
            | Op::MoveAlbum { .. }
            | Op::SetAlbumPhotos { .. }
            | Op::SetAlbumCover { .. }
            | Op::SetAlbumRules { .. }
            | Op::AddStack { .. }
            | Op::RemoveStack { .. }
            | Op::SetStack { .. }
            | Op::SetCaptured { .. }
            | Op::SetAnalysis { .. }
            | Op::SetFile { .. }
            | Op::Relink { .. }
            | Op::SetContent { .. }
            | Op::SetLabelName { .. }
            | Op::Batch { .. } => 1,
            Op::SetBrowsed { .. } => 2,
            Op::SetAlbumOrder { .. } => 3,
            Op::SetEmbeddedLens { .. } => 4,
            Op::SetKeyword { .. } => 5,
            Op::SetFolderRecord { .. } => 6,
            Op::SetAsShotWb { .. } => 7,
            Op::SetHistoryCursor { .. } => 8,
            Op::SetLensChecked { .. } => 16,
            Op::SetSourceWb { .. } => 18,
            Op::SetDngOrigin { .. } => 27,
            Op::SetSidecarReadProfile { .. } => 23,
            Op::SetAlbumPhotoOrder { .. } => 26,
            Op::SetCountryCode { .. } => 32,
            Op::SetHistoryExports { .. } => 40,
            Op::SetCopy { .. } => 44,
        }
    }
    // each op a later format added is named in the row of its format, and no other format says it adds one
    let (id, album) = (PhotoId(1), AlbumId(1));
    let added = [
        Op::SetBrowsed { folder: String::new(), at: None },
        Op::SetAlbumOrder { id: album, order: None },
        Op::SetEmbeddedLens { id, lens: None },
        Op::SetKeyword { path: String::new(), info: None },
        Op::SetFolderRecord { folder: String::new(), record: None },
        Op::SetAsShotWb { id, wb: None },
        Op::SetHistoryCursor { id, cursor: None },
        Op::SetLensChecked { id, checked: String::new() },
        Op::SetSourceWb { id, wb: None, relative: None },
        Op::SetSidecarReadProfile { id, profile: None },
        Op::SetAlbumPhotoOrder { id: album, order: Vec::new() },
        Op::SetDngOrigin { id, origin: None },
        Op::SetCountryCode { id, code: String::new() },
        Op::SetHistoryExports { id, serials: Vec::new() },
        Op::SetCopy { id, copy_of: None, copy_name: None },
    ];
    let mut versions = Vec::new();
    for op in &added {
        // (the variant's name, from the tag its record carries)
        let tag = serde_json::to_value(op).unwrap()["op"].as_str().unwrap().to_string();
        let mut chars = tag.chars();
        let name: String = chars.next().into_iter().map(|c| c.to_ascii_uppercase()).chain(chars).collect();
        let row = FORMATS.iter().find(|f| f.version == since(op)).unwrap();
        assert!(row.adds_op && row.adds.contains(&format!("`Op::{name}`")), "{name}: {row:?}");
        versions.push(row.version);
    }
    versions.sort_unstable();
    versions.dedup();
    // every variant is either sampled above (a later format's op) or one of format 1's: the tags serde knows
    // are read off its unknown-variant error, so a new variant cannot slip past by being left out of the sample list
    const FORMAT_1: [&str; 29] = [
        "addPhoto",
        "removePhoto",
        "setRating",
        "setFlag",
        "setLabel",
        "setDevelop",
        "setMeta",
        "setDeleted",
        "setLocal",
        "setVersions",
        "setHistory",
        "pushHistory",
        "addAlbum",
        "removeAlbum",
        "renameAlbum",
        "moveAlbum",
        "setAlbumPhotos",
        "setAlbumCover",
        "setAlbumRules",
        "addStack",
        "removeStack",
        "setStack",
        "setCaptured",
        "setAnalysis",
        "setFile",
        "relink",
        "setContent",
        "setLabelName",
        "batch",
    ];
    let error = serde_json::from_str::<Op>(r#"{"op":"?"}"#).unwrap_err().to_string();
    let listed = error.split_once("expected one of ").unwrap_or_else(|| panic!("no list of variants in: {error}")).1;
    let mut known: Vec<&str> = listed.split('`').skip(1).step_by(2).collect();
    let mut accounted: Vec<String> = FORMAT_1.iter().map(|t| t.to_string()).collect();
    for op in &added {
        assert_ne!(since(op), 1, "{op:?} was added after format 1");
        accounted.push(serde_json::to_value(op).unwrap()["op"].as_str().unwrap().to_string());
    }
    known.sort_unstable();
    accounted.sort_unstable();
    assert_eq!(
        known,
        accounted.iter().map(String::as_str).collect::<Vec<_>>(),
        "every op is a format 1 op or has a sample in `added` (and so a row naming it)"
    );
    let flagged: Vec<u32> = FORMATS.iter().filter(|f| f.here && f.adds_op).map(|f| f.version).collect();
    assert_eq!(versions, flagged, "the formats that say they add an op are the ones that do");
}

/// Given the list of catalog formats, then each number is there once, in order and without a
/// gap, and what this build writes is the newest of them it has (a number spoken for by a change
/// that is not here yet, [`Format::here`] false, comes after it): a number never means two formats.
#[test]
fn a_format_number_means_one_format() {
    let numbers: Vec<u32> = FORMATS.iter().map(|f| f.version).collect();
    assert_eq!(numbers, (1..=FORMATS.len() as u32).collect::<Vec<_>>());
    let here: Vec<u32> = FORMATS.iter().filter(|f| f.here).map(|f| f.version).collect();
    assert_eq!(here, (1..=VERSION).collect::<Vec<_>>(), "this build has every format up to the one it writes, and none after");
}

/// The formats this build has that carry no fixture: 10 to 35 came with main, from builds whose libraries are not kept
/// here (a fixture is what that build wrote, so none is made up).
const WITHOUT_FIXTURE: std::ops::RangeInclusive<u32> = 10..=35;

/// The library `fixtures/v<N>-catalog.*` holds, in format `N` (see the module docs of `journal` → *Format versions*).
fn fixture(version: u32) -> Option<(&'static str, &'static str)> {
    match version {
        6 => Some((include_str!("fixtures/v6-catalog.snap.json"), include_str!("fixtures/v6-catalog.log.jsonl"))),
        7 => Some((include_str!("fixtures/v7-catalog.snap.json"), include_str!("fixtures/v7-catalog.log.jsonl"))),
        8 => Some((include_str!("fixtures/v8-catalog.snap.json"), include_str!("fixtures/v8-catalog.log.jsonl"))),
        9 => Some((include_str!("fixtures/v9-catalog.snap.json"), include_str!("fixtures/v9-catalog.log.jsonl"))),
        36 => Some((include_str!("fixtures/v36-catalog.snap.json"), include_str!("fixtures/v36-catalog.log.jsonl"))),
        37 => Some((include_str!("fixtures/v37-catalog.snap.json"), include_str!("fixtures/v37-catalog.log.jsonl"))),
        38 => Some((include_str!("fixtures/v38-catalog.snap.json"), include_str!("fixtures/v38-catalog.log.jsonl"))),
        39 => Some((include_str!("fixtures/v39-catalog.snap.json"), include_str!("fixtures/v39-catalog.log.jsonl"))),
        40 => Some((include_str!("fixtures/v40-catalog.snap.json"), include_str!("fixtures/v40-catalog.log.jsonl"))),
        41 => Some((include_str!("fixtures/v41-catalog.snap.json"), include_str!("fixtures/v41-catalog.log.jsonl"))),
        42 => Some((include_str!("fixtures/v42-catalog.snap.json"), include_str!("fixtures/v42-catalog.log.jsonl"))),
        43 => Some((include_str!("fixtures/v43-catalog.snap.json"), include_str!("fixtures/v43-catalog.log.jsonl"))),
        44 => Some((include_str!("fixtures/v44-catalog.snap.json"), include_str!("fixtures/v44-catalog.log.jsonl"))),
        45 => Some((include_str!("fixtures/v45-catalog.snap.json"), include_str!("fixtures/v45-catalog.log.jsonl"))),
        46 => Some((include_str!("fixtures/v46-catalog.snap.json"), include_str!("fixtures/v46-catalog.log.jsonl"))),
        _ => None,
    }
}

/// Given an older library whose upgrade can't be written, or a new one whose first snapshot can't, when photos, metadata
/// and develop settings are changed, then each record states every field and every setting, as builds before compact
/// records wrote them and as those builds read them, and the library reopens as it was. Once a snapshot is written the
/// records are compact.
#[test]
fn a_library_left_behind_gets_whole_records_until_it_is_upgraded() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FULL: AtomicBool = AtomicBool::new(true);
    for from in [Some(6), Some(COMPACT_RECORDS_FORMAT_VERSION - 1), None] {
        FULL.store(true, Ordering::SeqCst);
        let files = MemStore::new();
        if let Some(version) = from {
            let (snap, log) = fixture(version).unwrap();
            files.set(SNAPSHOT, snap.as_bytes().to_vec());
            files.set(LOG, log.as_bytes().to_vec());
        }
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT && FULL.load(Ordering::SeqCst) };
        let (mut journal, mut catalog, report) = Journal::open(Box::new(store)).unwrap();
        assert_eq!(report.upgraded_from, None, "{from:?}");

        let add = photo(&mut catalog);
        let Op::AddPhoto { photo: added } = &add else { panic!("an added photo") };
        let (id, added) = (added.id, serde_json::to_string(added.as_ref()).unwrap());
        let meta = Box::new(Meta { title: "Harbour".into(), ..Default::default() });
        let mut settings = DevelopSettings::default();
        settings.light.exposure = 0.3;
        let settings = Arc::new(settings);
        let whole = [added, serde_json::to_string(&meta).unwrap(), serde_json::to_string(settings.as_ref()).unwrap()];
        let set = |settings| Op::SetDevelop { id, settings, label: "Exposure".into(), edited: None };
        let ops = [add, Op::SetMeta { id, meta }, set(settings.clone())];
        for op in &ops {
            catalog.apply(op.clone()).unwrap();
        }
        journal.append(&ops).unwrap();
        let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        for (line, whole) in lines[lines.len() - ops.len()..].iter().zip(&whole) {
            assert!(line.contains(whole.as_str()), "{from:?}: {line}");
        }

        // a crash before the upgrade replays them (and upgrades, applying any orphaned-copy
        // repair that the refused open deferred until the upgrade snapshot could be written, #6868)
        let crashed = MemStore::new();
        if let Some(snap) = files.get(SNAPSHOT) {
            crashed.set(SNAPSHOT, snap);
        }
        crashed.set(LOG, log.clone().into_bytes());
        let (_, mut reopened, report) = Journal::open(Box::new(crashed)).unwrap();
        let mut expected = catalog.clone();
        if report.upgraded_from.is_some() {
            expected.repair_orphaned_copies();
        }
        reopened.revision = expected.revision;
        assert_eq!(report.failed, 0, "{from:?}");
        assert_eq!(reopened, expected, "{from:?}");

        FULL.store(false, Ordering::SeqCst);
        journal.snapshot_mut(&mut catalog).unwrap();
        let again = set(settings);
        catalog.apply(again.clone()).unwrap();
        journal.append(&[again]).unwrap();
        let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
        let line = log.lines().last().unwrap();
        assert!(line.contains(r#""light":{"exposure":0.3}"#) && !line.contains(&whole[2]), "{from:?}: {line}");
    }
}

/// Given a library written by the build of each format from 6 on (its fixture), when this build
/// opens it, then it reads as that library and is left in this build's format. A format whose
/// change is not in this build yet has no fixture here, nor do the ones in [`WITHOUT_FIXTURE`]; every other one must
/// have its own.
#[test]
fn every_format_has_a_fixture_that_opens_as_it_was() {
    for f in FORMATS.iter().filter(|f| f.version >= 6) {
        let expected = crate::tests_stored::fixture_library(f.version);
        let Some((snap, log)) = fixture(f.version) else {
            assert!(
                !f.here || WITHOUT_FIXTURE.contains(&f.version),
                "format {} has no fixture (tests_stored::write_this_formats_fixture writes it)",
                f.version
            );
            continue;
        };
        assert!(f.here, "format {} has a fixture: it is in this build", f.version);
        assert!(snap.starts_with(&format!("{{\"format\":\"lightcraft-catalog\",\"version\":{},", f.version)), "v{}", f.version);
        let m = MemStore::new();
        m.set(SNAPSHOT, snap.as_bytes().to_vec());
        m.set(LOG, log.as_bytes().to_vec());
        let (_, mut loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
        loaded.revision = expected.revision;
        assert_eq!(loaded, expected, "v{}", f.version);
        assert_eq!((r.failed, r.upgraded_from), (0, (f.version != VERSION).then_some(f.version)), "v{}", f.version);
        assert_eq!(snapshot_version(&m), u64::from(VERSION), "v{}", f.version);
        // what it was rewritten as reads the same
        let (_, mut again, _) = Journal::open(Box::new(m)).unwrap();
        again.revision = expected.revision;
        assert_eq!(again, expected, "v{} reopened", f.version);
    }
    for version in WITHOUT_FIXTURE {
        assert!(fixture(version).is_none(), "format {version} is listed as having no fixture");
    }
}

/// A v27 reader silently drops recipe metadata. Require the new snapshot before writing it, including known absence.
#[test]
fn fuji_recipes_wait_for_the_snapshot_upgrade_and_replay() {
    let (base, _, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(27, &base, ""));
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, report) = Journal::open(Box::new(blocked)).unwrap();
    assert!(report.upgraded_from.is_none());
    let mut meta = catalog.photo(id).unwrap().meta.clone();
    assert!(!meta.fuji_recipe_known && meta.fuji_recipe.is_none());
    meta.film_stock = "Portra 400".into();
    journal.append(&[Op::SetMeta { id, meta: Box::new(meta.clone()) }]).unwrap();

    let recipe = lightcraft_meta::FujiRecipe {
        rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Classic Chrome".into() }],
    };
    meta.fuji_recipe = Some(recipe);
    let update = Op::SetMeta { id, meta: Box::new(meta.clone()) };
    let added_id = catalog.alloc_photo_id();
    let mut added = Photo::new(added_id, Source::File { path: "/p/new.jpg".into() }, "new.jpg", "JPEG", 4, 3, "2026-01-01");
    added.meta.fuji_recipe_known = true;
    let import = Op::Batch { ops: vec![Op::AddPhoto { photo: Box::new(added) }] };
    let before = files.get(LOG);
    for op in [&update, &import] {
        assert!(journal.append(std::slice::from_ref(op)).is_err());
    }
    assert_eq!(files.get(LOG), before);
    drop(journal);

    let (mut journal, _, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!((report.upgraded_from, report.replayed), (Some(27), 1));
    journal.append(&[update, import]).unwrap();
    drop(journal);
    let (_, reopened, report) = Journal::open(Box::new(files)).unwrap();
    assert_eq!((report.upgraded_from, report.replayed), (None, 2));
    assert_eq!(reopened.photo(id).unwrap().meta, meta);
    let absent = &reopened.photo(added_id).unwrap().meta;
    assert!(absent.fuji_recipe_known && absent.fuji_recipe.is_none());
}

#[test]
fn infrared_edits_wait_for_a_durable_upgrade() {
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(28, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, report) = Journal::open(Box::new(blocked)).unwrap();
    assert_eq!(report.upgraded_from, None);

    let photo = catalog.photos().next().unwrap();
    let id = photo.id;
    let mut meta = photo.meta.clone();
    meta.fuji_recipe_known = true;
    let settings = Arc::new(DevelopSettings { infrared: true, ..(*photo.develop).clone() });
    let op = Op::Batch { ops: vec![Op::SetDevelop { id, settings, label: "Infrared".into(), edited: None }] };
    let before = files.get(LOG);
    assert!(journal.needs_snapshot_for(std::slice::from_ref(&op)));
    assert!(journal.append(std::slice::from_ref(&op)).is_err());
    assert_eq!(files.get(LOG), before);
    let compatible = Op::SetRating { id, rating: 5 };
    catalog.apply(compatible.clone()).unwrap();
    journal.append(&[compatible]).unwrap();
    let mut recipe = [Op::SetMeta { id, meta: Box::new(meta.clone()) }];
    journal.omit_deferred_recipes(&mut recipe);
    journal.append(&recipe).unwrap();
    drop(journal);

    let (mut journal, mut catalog, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(28));
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
    catalog.apply(op.clone()).unwrap();
    journal.append(&[op]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    let photo = reopened.photo(id).unwrap();
    assert!(photo.develop.infrared);
    assert_eq!(photo.rating, 5);
    assert_eq!(photo.meta, meta);
}

#[test]
fn sidecar_records_are_protected_while_the_upgrade_is_deferred() {
    let (base, _, _) = legacy_parts();
    let mut photo = (**base.photos().next().unwrap()).clone();
    let id = photo.id;
    let files = MemStore::new();
    let previous = journal::SIDECAR_RECORD_FORMAT_VERSION - 1;
    files.set(SNAPSHOT, snap_at(previous, &base, ""));
    let blocked = || Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, report) = Journal::open(Box::new(blocked())).unwrap();
    assert_eq!(report.upgraded_from, None);
    let seq = journal.seq();

    let legacy = Op::SetSidecarReadProfile { id, profile: Some("lc.color".into()) };
    let read = Op::SetSidecarReadProfile { id, profile: Some(".xmp//.XMP/.jpg.xmp/lc.color".into()) };
    photo.id = catalog.alloc_photo_id();
    photo.sidecar_read_profile = Some(String::new());
    let added = photo.id;
    let batch = Op::Batch { ops: vec![Op::AddPhoto { photo: Box::new(photo) }] };
    journal.append(&[legacy.clone(), read.clone(), batch.clone()]).unwrap();
    assert_eq!(snapshot_version(&files), u64::from(previous));
    let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
    let mut tail = log.lines().rev();
    for op in [batch, read] {
        let line = tail.next().unwrap();
        assert_eq!(journal::decode_record(line).map(|(_, change)| change), Some(op));
        let body = line.split_once(",\"op\":").unwrap().1.strip_suffix('}').unwrap();
        assert!(serde_json::from_str::<Op>(body).is_err(), "an older build refuses the record");
    }
    assert_eq!(tail.next().unwrap(), encode_record(seq + 1, &legacy));
    drop(journal);

    let (_, reopened, report) = Journal::open(Box::new(blocked())).unwrap();
    assert_eq!((report.replayed, report.upgraded_from), (3, None));
    assert_eq!(reopened.photo(id).unwrap().sidecar_read_profile.as_deref(), Some(".xmp//.XMP/.jpg.xmp/lc.color"));
    assert_eq!(reopened.photo(added).unwrap().sidecar_read_profile.as_deref(), Some(""));
    let (_, upgraded, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(previous));
    assert_eq!(upgraded.to_snapshot(), reopened.to_snapshot());
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
}

/// History control IDs and export boundaries don't wait for the upgrade: while it is deferred they are left out
/// of what is appended, so the edits around them are still saved, and the live catalog keeps them.
#[test]
fn history_provenance_is_left_out_while_the_upgrade_is_deferred() {
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(37, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, report) = Journal::open(Box::new(blocked)).unwrap();
    assert_eq!(report.upgraded_from, None);

    let id = catalog.photos().next().unwrap().id;
    let settings = Arc::new(DevelopSettings::default());
    let control = Some(HistoryControl { id: "light.exposure".into(), serial: 7 });
    let step = HistoryStep { label: "Exposure".into(), settings, start: false, control };
    let new_id = catalog.alloc_photo_id();
    let mut added = Photo::new(new_id, Source::File { path: "/p/new.jpg".into() }, "new.jpg", "JPEG", 4, 3, "2026-01-01");
    added.history = vec![step.clone()];
    added.history_exports = vec![7];
    let mut ops = vec![
        Op::PushHistory { id, step: step.clone() },
        Op::SetHistory { id, history: vec![step.clone()] },
        Op::SetHistoryExports { id, serials: vec![7] },
        Op::Batch { ops: vec![Op::SetHistoryExports { id, serials: vec![7] }, Op::AddPhoto { photo: Box::new(added) }] },
        Op::SetRating { id, rating: 5 },
    ];
    for op in &ops {
        catalog.apply(op.clone()).unwrap();
    }
    assert!(!journal.needs_snapshot_for(&ops), "provenance doesn't ask for a snapshot");
    journal.omit_deferred_history_provenance(&mut ops);
    assert_eq!(ops.len(), 5, "the queue keeps its length");
    assert!(!ops.iter().any(has_history_provenance));
    journal.append(&ops).unwrap();
    drop(journal);
    assert_eq!(snapshot_version(&files), 37, "nothing was upgraded");
    assert!(!String::from_utf8(files.get(LOG).unwrap()).unwrap().contains("light.exposure"));
    assert!(catalog.photo(id).unwrap().history.iter().any(|step| step.control.is_some()), "the live catalog keeps its provenance");

    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    let photo = reopened.photo(id).unwrap();
    assert_eq!(photo.rating, 5, "the edit after the provenance is saved");
    assert!(photo.history.iter().all(|step| step.control.is_none()));
    assert!(photo.history_exports.is_empty());
    let added = reopened.photo(new_id).unwrap();
    assert!(added.history_exports.is_empty() && added.history.iter().all(|step| step.control.is_none()));
}

#[test]
fn older_catalogs_already_carrying_infrared_require_an_upgrade() {
    let (base, _, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let settings = Arc::new(DevelopSettings { infrared: true, ..DevelopSettings::default() });
    let step = HistoryStep { label: "Infrared".into(), settings, start: false, control: None };
    let op = Op::Batch { ops: vec![Op::PushHistory { id, step }] };
    let mut edited = base.clone();
    edited.apply(op.clone()).unwrap();

    for version in [27, 28, 29] {
        for (snapshot, log) in
            [(snap_at(version, &base, ""), format!("{}\n", encode_record(3, &op)).into_bytes()), (snap_at(version, &edited, ""), vec![])]
        {
            let files = MemStore::new();
            files.set(SNAPSHOT, snapshot.clone());
            files.set(LOG, log.clone());
            let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
            let error = Journal::open(Box::new(blocked)).err().expect("infrared settings require the upgrade");
            assert!(matches!(error, CatalogError::Io(message) if message.contains("can't be upgraded")));
            assert_eq!((files.get(SNAPSHOT), files.get(LOG)), (Some(snapshot), Some(log)));

            let (_, catalog, report) = Journal::open(Box::new(files.clone())).unwrap();
            assert_eq!(report.upgraded_from, Some(version));
            assert!(catalog.photo(id).unwrap().history.last().unwrap().settings.infrared);
            let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
            assert!(reopened.photo(id).unwrap().history.last().unwrap().settings.infrared);
        }
    }
}

/// One develop edit per field format 33 added to masks.
fn mask_effect_settings() -> [Arc<DevelopSettings>; 3] {
    let with = |edit: fn(&mut Mask)| {
        let mut mask = Mask::default();
        edit(&mut mask);
        Arc::new(DevelopSettings { masks: vec![mask], ..DevelopSettings::default() })
    };
    [with(|m| m.adjust.grain = 20.0), with(|m| m.set_section_enabled("tone", false)), with(|m| m.point_colors = vec![PointColor::default()])]
}

#[test]
fn mask_grading_waits_for_a_durable_upgrade() {
    let (base, log, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let files = MemStore::new();
    let previous = crate::journal::MASK_GRADING_FORMAT_VERSION - 1;
    files.set(SNAPSHOT, snap_at(previous, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, _, report) = Journal::open(Box::new(blocked)).unwrap();
    assert_eq!(report.upgraded_from, None);
    let before = files.get(LOG);
    let with = |mask| Arc::new(DevelopSettings { masks: vec![mask], ..Default::default() });
    let op = |settings| Op::SetDevelop { id, settings, label: "Mask Color Grading".into(), edited: None };
    let mut mask = Mask::default();
    assert!(!journal.needs_snapshot_for(&[op(with(mask.clone()))]));
    mask.set_section_enabled("grading", false);
    assert!(journal.needs_snapshot_for(&[op(with(mask.clone()))]), "a disabled eye is kept on its own");
    mask.set_section_enabled("grading", true);
    mask.grading.shadows.hue = 220.0;
    let edited = op(with(mask));
    assert!(journal.needs_snapshot_for(std::slice::from_ref(&edited)), "hue with no saturation is still saved");
    assert!(journal.append(std::slice::from_ref(&edited)).is_err());
    assert_eq!(files.get(LOG), before);
    drop(journal);

    let (mut journal, _, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(previous));
    journal.append(&[edited]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(reopened.photo(id).unwrap().develop.masks[0].grading.shadows.hue, 220.0);
}

#[test]
fn mask_effects_wait_for_a_durable_upgrade() {
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(32, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, _, report) = Journal::open(Box::new(blocked)).unwrap();
    assert_eq!(report.upgraded_from, None);
    let id = base.photos().next().unwrap().id;
    let before = files.get(LOG);
    for settings in mask_effect_settings() {
        let step = HistoryStep { label: "Mask".into(), settings: settings.clone(), start: false, control: None };
        for op in [
            Op::SetDevelop { id, settings: settings.clone(), label: "Mask".into(), edited: None },
            Op::PushHistory { id, step: step.clone() },
            Op::Batch { ops: vec![Op::PushHistory { id, step }] },
        ] {
            assert!(journal.needs_snapshot_for(std::slice::from_ref(&op)), "{op:?}");
            assert!(journal.append(std::slice::from_ref(&op)).is_err());
        }
    }
    assert_eq!(files.get(LOG), before);
    // a mask without any of them is nothing new
    let plain = Arc::new(DevelopSettings { masks: vec![Mask::default()], ..DevelopSettings::default() });
    assert!(!journal.needs_snapshot_for(&[Op::SetDevelop { id, settings: plain, label: "Mask".into(), edited: None }]));
}

#[test]
fn older_catalogs_already_carrying_mask_effects_require_an_upgrade() {
    let (base, _, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    for settings in mask_effect_settings() {
        let op = Op::Batch { ops: vec![Op::PushHistory { id, step: HistoryStep { label: "Mask".into(), settings, start: false, control: None } }] };
        let mut edited = base.clone();
        edited.apply(op.clone()).unwrap();
        for version in [30, 32] {
            for (snapshot, log) in
                [(snap_at(version, &base, ""), format!("{}\n", encode_record(3, &op)).into_bytes()), (snap_at(version, &edited, ""), vec![])]
            {
                let files = MemStore::new();
                files.set(SNAPSHOT, snapshot.clone());
                files.set(LOG, log.clone());
                let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
                let error = Journal::open(Box::new(blocked)).err().expect("mask effects require the upgrade");
                assert!(matches!(error, CatalogError::Io(message) if message.contains("can't be upgraded")));
                assert_eq!((files.get(SNAPSHOT), files.get(LOG)), (Some(snapshot), Some(log)));

                let (_, catalog, report) = Journal::open(Box::new(files.clone())).unwrap();
                assert_eq!(report.upgraded_from, Some(version));
                assert!(!catalog.photo(id).unwrap().history.last().unwrap().settings.masks.is_empty());
            }
        }
    }
}

#[test]
fn mask_curves_wait_for_the_snapshot_upgrade_and_replay() {
    let (base, log, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let previous = MASK_CURVE_FORMAT_VERSION - 1;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(previous, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, _, report) = Journal::open(Box::new(blocked)).unwrap();
    assert_eq!(report.upgraded_from, None);

    let plain = DevelopSettings { masks: vec![Mask { id: 1, ..Default::default() }], ..Default::default() };
    let mut curved = plain.clone();
    curved.masks[0].curve = mask_curve();
    let edit = |settings| Op::SetDevelop { id, settings: Arc::new(settings), label: "Curve".into(), edited: None };
    let step = HistoryStep { label: "Curve".into(), settings: Arc::new(curved.clone()), start: false, control: None };
    let change = Op::Batch { ops: vec![edit(curved), Op::PushHistory { id, step }] };

    let before = files.get(LOG);
    assert!(journal.needs_snapshot_for(std::slice::from_ref(&change)));
    assert!(journal.append(std::slice::from_ref(&change)).is_err());
    assert_eq!(files.get(LOG), before);
    journal.append(&[edit(plain)]).unwrap();
    drop(journal);

    let (mut journal, catalog, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(previous));
    assert!(catalog.photo(id).unwrap().develop.masks[0].curve.is_empty());
    assert!(!journal.needs_snapshot_for(std::slice::from_ref(&change)));
    journal.append(&[change]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    let photo = reopened.photo(id).unwrap();
    assert_eq!(photo.develop.masks[0].curve, mask_curve());
    assert_eq!(photo.history.last().unwrap().settings.masks[0].curve, mask_curve());
}

#[test]
fn older_catalogs_already_carrying_a_mask_curve_require_an_upgrade() {
    let (base, _, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let previous = MASK_CURVE_FORMAT_VERSION - 1;
    let mask = Mask { id: 1, curve: mask_curve(), ..Default::default() };
    let settings = Arc::new(DevelopSettings { masks: vec![mask], ..Default::default() });
    let op = Op::PushHistory { id, step: HistoryStep { label: "Curve".into(), settings, start: false, control: None } };
    let mut edited = base.clone();
    edited.apply(op.clone()).unwrap();

    for (snapshot, log) in
        [(snap_at(previous, &base, ""), format!("{}\n", encode_record(3, &op)).into_bytes()), (snap_at(previous, &edited, ""), vec![])]
    {
        let files = MemStore::new();
        files.set(SNAPSHOT, snapshot.clone());
        files.set(LOG, log.clone());
        let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let error = Journal::open(Box::new(blocked)).err().expect("a mask curve requires the upgrade");
        assert!(matches!(error, CatalogError::Io(message) if message.contains("can't be upgraded")));
        assert_eq!((files.get(SNAPSHOT), files.get(LOG)), (Some(snapshot), Some(log)));

        let (_, _, report) = Journal::open(Box::new(files.clone())).unwrap();
        assert_eq!(report.upgraded_from, Some(previous));
        let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
        assert_eq!(reopened.photo(id).unwrap().history.last().unwrap().settings.masks[0].curve, mask_curve());
    }
}

/// An older build can't read a record with a mask of the whole photo, so none is written to a library in its format,
/// and one that is there already isn't left in it.
#[test]
fn whole_photo_masks_wait_for_the_format_upgrade() {
    let (base, _, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let previous = WHOLE_PHOTO_MASK_FORMAT_VERSION - 1;
    let shape = lightcraft_develop::MaskShape::WholePhoto;
    let part = lightcraft_develop::MaskComponent { name: None, op: Default::default(), invert: false, shape };
    let mask = Mask { id: 1, components: vec![part], ..Default::default() };
    let settings = Arc::new(DevelopSettings { masks: vec![mask], ..Default::default() });
    let change = Op::Batch { ops: vec![Op::SetDevelop { id, settings: settings.clone(), label: "Mask".into(), edited: None }] };

    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(previous, &base, ""));
    let blocked = || Box::new(Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT });
    let (mut journal, _, report) = Journal::open(blocked()).unwrap();
    assert_eq!(report.upgraded_from, None);
    assert!(journal.needs_snapshot_for(std::slice::from_ref(&change)));
    assert!(journal.append(std::slice::from_ref(&change)).is_err());
    drop(journal);

    files.set(LOG, format!("{}\n", encode_record(3, &change)).into_bytes());
    assert!(Journal::open(blocked()).is_err(), "it is not opened without the upgrade");
    let (_, catalog, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(previous));
    assert_eq!(catalog.photo(id).unwrap().develop, settings);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(reopened.photo(id).unwrap().develop, settings);
}

#[test]
fn v38_mask_curve_survives_adding_a_mixer_and_compacting() {
    let (snap, log) = fixture(MASK_CURVE_FORMAT_VERSION).unwrap();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap.as_bytes().to_vec());
    files.set(LOG, log.as_bytes().to_vec());
    let (mut journal, mut catalog, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(MASK_CURVE_FORMAT_VERSION));
    let id = PhotoId(10);
    let mut settings = (*catalog.photo(id).unwrap().develop).clone();
    let curve = settings.masks[0].curve.clone();
    assert!(!curve.is_identity());
    settings.masks[0].mixer.orange.sat = 40.0;
    let mixer = settings.masks[0].mixer;
    let op = Op::SetDevelop { id, settings: Arc::new(settings), label: "Color Mixer".into(), edited: None };
    catalog.apply(op.clone()).unwrap();
    journal.append(&[op]).unwrap();
    journal.snapshot(&catalog).unwrap();
    drop(journal);

    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    let mask = &reopened.photo(id).unwrap().develop.masks[0];
    assert_eq!(mask.curve, curve);
    assert_eq!(mask.mixer, mixer);
}

#[test]
fn masked_mixer_waits_for_the_snapshot_upgrade_and_replays() {
    let (base, log, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let previous = MASK_MIXER_FORMAT_VERSION - 1;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(previous, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, _, report) = Journal::open(Box::new(blocked)).unwrap();
    assert_eq!(report.upgraded_from, None);

    let plain = DevelopSettings { masks: vec![Mask { id: 1, ..Default::default() }], ..Default::default() };
    let mut mixed = plain.clone();
    mixed.masks[0].mixer.orange.sat = 40.0;
    let mixer = mixed.masks[0].mixer;
    let edit = |settings| Op::SetDevelop { id, settings: Arc::new(settings), label: "Mask Color Mixer".into(), edited: None };
    let step = HistoryStep { label: "Mask Color Mixer".into(), settings: Arc::new(mixed.clone()), start: false, control: None };
    let change = Op::Batch { ops: vec![edit(mixed), Op::PushHistory { id, step }] };

    let before = files.get(LOG);
    assert!(journal.needs_snapshot_for(std::slice::from_ref(&change)));
    assert!(journal.append(std::slice::from_ref(&change)).is_err());
    assert_eq!(files.get(LOG), before);
    journal.append(&[edit(plain)]).unwrap();
    drop(journal);

    let (mut journal, catalog, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(previous));
    assert!(catalog.photo(id).unwrap().develop.masks[0].mixer.is_neutral());
    assert!(!journal.needs_snapshot_for(std::slice::from_ref(&change)));
    journal.append(&[change]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    let photo = reopened.photo(id).unwrap();
    assert_eq!(photo.develop.masks[0].mixer, mixer);
    assert_eq!(photo.history.last().unwrap().settings.masks[0].mixer, mixer);
}

#[test]
fn older_catalogs_already_carrying_a_masked_mixer_require_an_upgrade() {
    let (base, _, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let previous = MASK_MIXER_FORMAT_VERSION - 1;
    let mut mask = Mask { id: 1, ..Default::default() };
    mask.mixer.blue.hue = -30.0;
    let mixer = mask.mixer;
    let settings = Arc::new(DevelopSettings { masks: vec![mask], ..Default::default() });
    let op = Op::PushHistory { id, step: HistoryStep { label: "Mask Color Mixer".into(), settings, start: false, control: None } };
    let mut edited = base.clone();
    edited.apply(op.clone()).unwrap();

    for (snapshot, log) in
        [(snap_at(previous, &base, ""), format!("{}\n", encode_record(3, &op)).into_bytes()), (snap_at(previous, &edited, ""), vec![])]
    {
        let files = MemStore::new();
        files.set(SNAPSHOT, snapshot.clone());
        files.set(LOG, log.clone());
        let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let error = Journal::open(Box::new(blocked)).err().expect("masked mixer adjustments require the upgrade");
        assert!(matches!(error, CatalogError::Io(message) if message.contains("can't be upgraded")));
        assert_eq!((files.get(SNAPSHOT), files.get(LOG)), (Some(snapshot), Some(log)));

        let (_, _, report) = Journal::open(Box::new(files.clone())).unwrap();
        assert_eq!(report.upgraded_from, Some(previous));
        let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
        assert_eq!(reopened.photo(id).unwrap().history.last().unwrap().settings.masks[0].mixer, mixer);
    }
}

#[test]
fn sensor_promotion_waits_for_a_durable_upgrade_and_survives_reopen() {
    let mut base = Catalog::new();
    let id = base.alloc_photo_id();
    let mut raw = Photo::new(id, Source::File { path: "/p/original.arw".into() }, "original.arw", "ARW", 4, 3, "");
    raw.kind = MediaKind::Raw;
    raw.set_preview_only(Some("unsupported compression".into()));
    base.apply(Op::AddPhoto { photo: Box::new(raw.clone()) }).unwrap();
    // snap_at is also used by the older-format fixtures, at sequence 2.
    base.apply(Op::SetRating { id, rating: 2 }).unwrap();
    let promotion = Op::Batch {
        ops: vec![Op::SetContent {
            id,
            width: raw.width,
            height: raw.height,
            file_size: raw.file_size,
            content_hash: raw.content_hash.clone(),
            preview_only: None,
            preview_checked: SENSOR_PROMOTION_STAMP.into(),
        }],
    };
    let mut promoted = base.clone();
    promoted.apply(promotion.clone()).unwrap();
    let imported = Op::AddPhoto { photo: Box::new((**promoted.photo(id).unwrap()).clone()) };

    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(30, &base, ""));
    files.set(LOG, Vec::new());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, catalog, report) = Journal::open(Box::new(blocked)).unwrap();
    assert_eq!(report.upgraded_from, None);
    assert!(!catalog.photo(id).unwrap().sensor_promoted);
    for op in [&promotion, &imported] {
        assert!(journal.needs_snapshot_for(std::slice::from_ref(op)));
        assert!(journal.append(std::slice::from_ref(op)).is_err());
    }
    assert!(files.get(LOG).unwrap().is_empty());
    journal.append(&[Op::SetRating { id, rating: 5 }]).unwrap();
    drop(journal);

    let (mut journal, _, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(30));
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
    journal.append(std::slice::from_ref(&promotion)).unwrap();
    drop(journal);

    let assert_promoted = |catalog: &Catalog| {
        let p = catalog.photo(id).unwrap();
        assert!(p.sensor_promoted);
        assert!(p.preview_only.is_none());
        assert!(p.preview_checked.is_empty());
    };
    let (mut journal, replayed, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.replayed, 1);
    assert_promoted(&replayed);
    journal.snapshot(&replayed).unwrap();
    drop(journal);
    let (_, restored, report) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(report.replayed, 0);
    assert_promoted(&restored);

    // An older-format snapshot or log from a development build can already hold
    // promotion history. Refuse to open it if the durable upgrade is blocked.
    for (snapshot, log) in
        [(snap_at(30, &base, ""), format!("{}\n", encode_record(3, &promotion)).into_bytes()), (snap_at(30, &promoted, ""), Vec::new())]
    {
        let files = MemStore::new();
        files.set(SNAPSHOT, snapshot.clone());
        files.set(LOG, log.clone());
        let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        assert!(matches!(Journal::open(Box::new(blocked)), Err(CatalogError::Io(_))));
        assert_eq!((files.get(SNAPSHOT), files.get(LOG)), (Some(snapshot), Some(log)));
        let (_, restored, report) = Journal::open(Box::new(files)).unwrap();
        assert_eq!(report.upgraded_from, Some(30));
        assert_promoted(&restored);
    }
}

#[test]
fn v15_relink_replays_without_kind_and_new_classification_has_an_exact_inverse() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/old.dng".into() }, "old.dng", "DNG", 4, 3, "");
    p.kind = MediaKind::Raw;
    Arc::make_mut(&mut p.develop).enhance.denoise = 25.0;
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let legacy: Op = serde_json::from_value(serde_json::json!({
        "op": "relink", "id": id.0, "file_name": "moved.dng",
        "source": {"type": "file", "path": "/moved.dng"}, "format": "DNG"
    }))
    .unwrap();
    let record = encode_record(1, &legacy);
    assert!(!record.contains("\"kind\""), "old path-only records omit classification");
    let store = MemStore::new();
    store.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":15,\"seq\":0,\"catalog\":{}}}\n", c.to_snapshot()).into_bytes());
    store.set(LOG, format!("{record}\n").into_bytes());
    let (mut journal, mut c, report) = Journal::open(Box::new(store.clone())).unwrap();
    assert_eq!((report.replayed, report.upgraded_from), (1, Some(15)));
    assert_eq!(snapshot_version(&store), u64::from(VERSION));
    assert_eq!(c.photo(id).unwrap().file_name, "moved.dng");
    assert_eq!(c.photo(id).unwrap().source, Source::File { path: "/moved.dng".into() });
    let before = c.photo(id).unwrap().clone();
    assert_eq!(before.kind, MediaKind::Raw);
    assert!(before.develop.enhance.denoise_model.is_none(), "upgrading v15 must not pin the legacy v14 denoiser");
    let updated = Op::Relink {
        id,
        file_name: "image.png".into(),
        source: Source::File { path: "/image.png".into() },
        format: Some("PNG".into()),
        kind: Some(MediaKind::Image),
    };
    let inverse = c.apply(updated.clone()).unwrap();
    assert_eq!((c.photo(id).unwrap().kind, c.photo(id).unwrap().format.as_str()), (MediaKind::Image, "PNG"));
    assert!(matches!(&inverse, Op::Relink { kind: Some(MediaKind::Raw), format: Some(format), .. } if format == "DNG"));
    c.apply(inverse).unwrap();
    assert_eq!(c.photo(id).unwrap(), &before);
    c.apply(updated.clone()).unwrap();
    journal.append(&[updated]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(store)).unwrap();
    assert_eq!((reopened.photo(id).unwrap().kind, reopened.photo(id).unwrap().format.as_str()), (MediaKind::Image, "PNG"));
}

/// A film note is a field an older build would drop without saying so, so a library from before it is upgraded (and
/// its files kept) at open, and the note a later change set is not lost.
#[test]
fn format_22_film_notes_survive_the_upgrade() {
    let (catalog, _, _) = legacy_parts();
    let id = catalog.photos().next().unwrap().id;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(21, &catalog, ""));
    let mut meta = catalog.photo(id).unwrap().meta.clone();
    (meta.film_stock, meta.film_camera, meta.film_lens) = ("Portra 400".into(), "Pentax K1000".into(), "SMC 50mm f/2".into());
    files.set(LOG, format!("{}\n", encode_record(3, &Op::SetMeta { id, meta: Box::new(meta) })).into_bytes());

    let (_, reopened, report) = Journal::open(Box::new(files.clone())).unwrap();

    assert_eq!(report.upgraded_from, Some(21));
    let m = &reopened.photo(id).unwrap().meta;
    assert_eq!((m.film_stock.as_str(), m.film_camera.as_str(), m.film_lens.as_str()), ("Portra 400", "Pentax K1000", "SMC 50mm f/2"));
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
}

#[test]
fn format_21_toning_controls_survive_the_upgrade() {
    let (catalog, _, _) = legacy_parts();
    let id = catalog.photos().next().unwrap().id;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(21, &catalog, ""));
    let mut settings = (*catalog.photo(id).unwrap().develop).clone();
    let n = &mut settings.negative;
    (n.separation, n.highlight_hue, n.highlight_amount, n.highlight_reach) = (0.3, 40.0, 0.5, 20.0);
    (n.shadow_hue, n.shadow_amount, n.shadow_reach, n.mid_hue, n.mid_amount) = (210.0, 0.4, 25.0, 120.0, 0.2);
    (n.highlight_rolloff, n.shadow_rolloff) = (0.6, 0.7);
    let expected = n.clone();
    let set = Op::SetDevelop { id, settings: Arc::new(settings), label: "Toning".into(), edited: None };
    files.set(LOG, format!("{}\n", encode_record(3, &set)).into_bytes());

    let (journal, reopened, report) = Journal::open(Box::new(files.clone())).unwrap();

    assert_eq!(report.upgraded_from, Some(21));
    assert_eq!(reopened.photo(id).unwrap().develop.negative, expected);
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
    drop(journal);
    let (_, again, _) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(again.photo(id).unwrap().develop.negative, expected);
}

#[test]
fn format_18_measurement_border_survives_the_upgrade() {
    let (catalog, _, _) = legacy_parts();
    let id = catalog.photos().next().unwrap().id;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(18, &catalog, ""));
    let mut settings = (*catalog.photo(id).unwrap().develop).clone();
    settings.negative.measure_border = 0.2;
    let set = Op::SetDevelop { id, settings: Arc::new(settings), label: "Border".into(), edited: None };
    files.set(LOG, format!("{}\n", encode_record(3, &set)).into_bytes());

    let (journal, reopened, report) = Journal::open(Box::new(files.clone())).unwrap();

    assert_eq!(report.upgraded_from, Some(18));
    assert_eq!(reopened.photo(id).unwrap().develop.negative.measure_border, 0.2);
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
    drop(journal);
    let (_, again, _) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(again.photo(id).unwrap().develop.negative.measure_border, 0.2);
}

/// A library written by a format 20 build (measured lens shading stored as attenuation, in its snapshot and its log)
/// opens in this build, is upgraded with its files kept, keeps its attenuation, and then journals the profile a photo
/// had when another app's sidecar was read (format 23), which replays. Before format 23 had its own number, a v20
/// snapshot was taken as this build's own format: not upgraded, nothing kept, so the build that wrote it would accept
/// the library and then refuse it at the first such record.
#[test]
fn format_20_library_with_measured_shading_is_upgraded_to_record_sidecar_profiles() {
    use serde_json::json;
    let (base, _, _) = legacy_parts();
    let id = base.photos().next().unwrap().id;
    let key = id.0.to_string();
    let attenuation = json!({"attenuation":[-0.8, -0.3, 0.05]});
    let lens = json!({"vignette":{"k":attenuation, "center":{"x":0.5, "y":0.5}, "radius":0.6}, "source":"database"});
    let mut snap = json!({"format":"lightcraft-catalog", "version":20, "seq":2, "catalog":base});
    snap["catalog"]["photos"][&key]["embedded_lens"] = lens.clone();
    let snap = serde_json::to_vec(&snap).unwrap();
    let mut logged = lens;
    logged["vignette"]["k"] = json!({"attenuation":[-0.5, -0.2, 0.01]});
    let logged: Box<lightcraft_develop::EmbeddedLens> = serde_json::from_value(logged).unwrap();
    let change = Op::SetEmbeddedLens { id, lens: Some(logged.clone()) };
    let log = format!("{}\n", encode_record(3, &change));
    let files = MemStore::new();
    files.set(SNAPSHOT, snap.clone());
    files.set(LOG, log.clone().into_bytes());

    let (mut journal, catalog, report) = Journal::open(Box::new(files.clone())).unwrap();

    assert_eq!((report.upgraded_from, report.replayed), (Some(20), 1));
    assert_eq!(report.kept, ["catalog.snap.v20-3", "catalog.log.v20-3"]);
    assert_eq!(files.get("catalog.snap.v20-3"), Some(snap), "the v20 files are kept byte for byte");
    assert_eq!(files.get("catalog.log.v20-3"), Some(log.into_bytes()));
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
    assert_eq!(catalog.photo(id).unwrap().embedded_lens.as_deref(), Some(&*logged));
    let read = Op::SetSidecarReadProfile { id, profile: Some("lc.color".into()) };
    assert!(!journal.needs_snapshot_for(std::slice::from_ref(&read)));
    journal.append(std::slice::from_ref(&read)).unwrap();
    drop(journal);

    let (_, reopened, report) = Journal::open(Box::new(files)).unwrap();
    assert_eq!((report.upgraded_from, report.replayed), (None, 1));
    let photo = reopened.photo(id).unwrap();
    assert_eq!(photo.sidecar_read_profile.as_deref(), Some("lc.color"));
    assert_eq!(photo.embedded_lens.as_deref(), Some(&*logged), "the measured shading survives the upgrade");
}

#[test]
fn format_17_chosen_lens_survives_the_source_facts_upgrade() {
    use lightcraft_develop::{EmbeddedLens, LensSource};

    let (catalog, _, _) = legacy_parts();
    let id = catalog.photos().next().unwrap().id;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(17, &catalog, ""));
    let chosen = Op::SetEmbeddedLens { id, lens: Some(Box::new(EmbeddedLens { source: LensSource::Chosen, ..Default::default() })) };
    files.set(LOG, format!("{}\n", encode_record(3, &chosen)).into_bytes());

    let (_, reopened, report) = Journal::open(Box::new(files.clone())).unwrap();

    assert_eq!(report.upgraded_from, Some(17));
    assert_eq!(reopened.photo(id).unwrap().embedded_lens.as_ref().map(|lens| lens.source), Some(LensSource::Chosen));
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
}

#[test]
fn format_16_lens_stamps_survive_the_source_facts_upgrade() {
    let (catalog, _, _) = legacy_parts();
    let id = catalog.photos().next().unwrap().id;
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(16, &catalog, ""));
    let stamp = Op::SetLensChecked { id, checked: "1:old".into() };
    files.set(LOG, format!("{}\n", encode_record(3, &stamp)).into_bytes());

    let (_, reopened, report) = Journal::open(Box::new(files.clone())).unwrap();

    assert_eq!(report.upgraded_from, Some(16));
    assert_eq!(reopened.photo(id).unwrap().lens_checked, "1:old");
    assert_eq!(snapshot_version(&files), u64::from(VERSION));
}

#[test]
fn a_classifying_relink_is_saved_only_after_the_new_format_is_durable() {
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":15,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, catalog, report) = Journal::open(Box::new(blocked)).unwrap();
    assert!(report.upgraded_from.is_none());
    let id = catalog.photos().next().unwrap().id;
    let op = Op::Batch {
        ops: vec![Op::Relink {
            id,
            file_name: "raw.dng".into(),
            source: Source::File { path: "/raw.dng".into() },
            format: Some("DNG".into()),
            kind: Some(MediaKind::Raw),
        }],
    };
    let before = files.get(LOG);
    assert!(journal.append(std::slice::from_ref(&op)).is_err());
    assert_eq!(files.get(LOG), before);
    assert!(journal.append(&[Op::SetRating { id, rating: 5 }]).is_ok(), "older operations remain writable");
    drop(journal);

    let (mut journal, mut base, _) = Journal::open(Box::new(files.clone())).unwrap();
    base.apply(op.clone()).unwrap();
    journal.append(&[op]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(reopened.photo(id).unwrap(), base.photo(id).unwrap());
}

/// Given a library left at format 21 (its snapshot can't be written yet), when a film note or a smart album rule on a
/// film field is journaled, then the append is refused until the snapshot is durable (a format-21 build would drop the
/// note, and ignore the rule so the album widened), and an ordinary metadata change still saves.
#[test]
fn film_fields_wait_for_the_format_22_snapshot() {
    use crate::{Album, AlbumId, Filter, Rule, RuleSet};
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(21, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, catalog, report) = Journal::open(Box::new(blocked)).unwrap();
    assert!(report.upgraded_from.is_none());
    let id = catalog.photos().next().unwrap().id;
    let mut film = catalog.photo(id).unwrap().meta.clone();
    film.film_lens = "SMC 50mm f/2".into();
    let rule = |field: &str| {
        let rule_set = RuleSet {
            rules: vec![Rule::Group {
                group: RuleSet { rules: vec![Rule::Field { field: field.into(), op: "contains".into(), value: "x".into() }], ..Default::default() },
            }],
            ..Default::default()
        };
        Filter { rule_set: Some(rule_set), ..Default::default() }
    };
    let refused = [
        Op::SetMeta { id, meta: Box::new(film) },
        Op::Batch { ops: vec![Op::SetAlbumRules { id: AlbumId(1), rules: Box::new(rule("filmStock")) }] },
        Op::SetAlbumRules { id: AlbumId(1), rules: Box::new(Filter { film_camera: Some("k1000".into()), ..Default::default() }) },
        Op::AddAlbum { album: Album { smart: Some(Box::new(rule("filmLens"))), ..Album::new(AlbumId(2), "Film") } },
    ];
    let before = files.get(LOG);
    for op in &refused {
        assert!(journal.append(std::slice::from_ref(op)).is_err(), "{op:?}");
    }
    assert_eq!(files.get(LOG), before);
    // A saved filter preset or a smart album is tried against the upgrade first when it names a film field.
    assert!(journal.needs_snapshot_for_filter(&rule("filmStock")));
    assert!(journal.needs_snapshot_for_filter(&Filter { film_lens: Some("50mm".into()), ..Default::default() }));
    assert!(!journal.needs_snapshot_for_filter(&rule("camera")));
    let plain = Op::SetMeta { id, meta: Box::new(catalog.photo(id).unwrap().meta.clone()) };
    journal.append(&[plain, Op::SetAlbumRules { id: AlbumId(1), rules: Box::new(rule("camera")) }]).unwrap();
}

/// A country code is held by the library alone, and a format-30 build drops it on replay: while the library is still in
/// that format an edit that keeps one waits for the upgrade, and once it is journaled the snapshot refuses that build.
#[test]
fn country_codes_wait_for_the_format_32_snapshot() {
    let (base, _, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(30, &base, ""));
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, catalog, _) = Journal::open(Box::new(blocked)).unwrap();
    let mut photo = (**catalog.photos().next().unwrap()).clone();
    let id = photo.id;
    let plain = Op::SetMeta { id, meta: Box::new(photo.meta.clone()) };
    photo.meta.country_code = "FR".into();
    let coded = Op::SetMeta { id, meta: Box::new(photo.meta.clone()) };
    assert!(journal.append(&[Op::Batch { ops: vec![coded.clone()] }]).is_err());
    assert!(journal.append(&[Op::SetCountryCode { id, code: "FR".into() }]).is_err());
    assert!(journal.append(&[Op::AddPhoto { photo: Box::new(photo) }]).is_err());
    journal.append(&[plain]).unwrap();
    drop(journal);

    let (mut journal, _, report) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(report.upgraded_from, Some(30));
    assert!(snapshot_version(&files) > 30, "a format-30 build refuses the library");
    journal.append(&[coded]).unwrap();
    drop(journal);
    let (mut journal, mut reopened, _) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(reopened.photo(id).unwrap().meta.country_code, "FR");
    // a change of the code alone has its own op, with an exact inverse, and replays
    let mut meta = reopened.photo(id).unwrap().meta.clone();
    meta.country_code = "DE".into();
    let alone = Op::set_meta(reopened.photo(id).unwrap(), meta.clone());
    assert_eq!(alone, Op::SetCountryCode { id, code: "DE".into() });
    assert_eq!(reopened.apply(alone.clone()).unwrap(), Op::SetCountryCode { id, code: "FR".into() });
    meta.city = "Berlin".into();
    assert!(matches!(Op::set_meta(reopened.photo(id).unwrap(), meta), Op::SetMeta { .. }), "with other text it is a metadata change");
    journal.append(&[alone]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(reopened.photo(id).unwrap().meta.country_code, "DE");
}

// ---- an upgrade keeps what it replaces

/// Review of #4216: while a library is still in an older format, an edit that holds History's marked Import step is
/// logged under a tag no older build knows, so a build from format 15 to 21 refuses the library instead of reading the
/// step without its marker. This build reads it back with the marker.
#[test]
fn a_marked_history_step_is_logged_so_an_older_build_refuses_it() {
    let files = MemStore::new();
    let (base, _, _) = legacy_parts();
    let old_snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":19,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
    files.set(SNAPSHOT, old_snap.as_bytes().to_vec());
    let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut catalog, _) = Journal::open(Box::new(store)).unwrap();
    let seq = journal.seq();
    let id = catalog.photos().next().unwrap().id;
    let step = HistoryStep { label: IMPORT_STEP.into(), settings: std::sync::Arc::new(DevelopSettings::default()), start: true, control: None };
    let marked = Op::Batch { ops: vec![Op::PushHistory { id, step }] };
    catalog.apply(marked.clone()).unwrap();
    journal.append(std::slice::from_ref(&marked)).unwrap();
    let log = String::from_utf8(files.get(LOG).unwrap()).unwrap();
    let line = log.lines().last().unwrap();
    assert_eq!(journal::decode_record(line), Some((seq + 1, marked.clone())), "this build reads it");
    // A build from format 15 to 21 reads the body as an Op, else as a pinned denoiser change.
    let body = line.split_once(",\"op\":").unwrap().1.strip_suffix('}').unwrap();
    let tag = serde_json::from_str::<serde_json::Value>(body).unwrap()["op"].clone();
    assert!(serde_json::from_str::<Op>(body).is_err() && tag != "pinnedDenoise", "an older build can't read it: {tag}");

    let crashed = MemStore::new();
    crashed.set(SNAPSHOT, old_snap.into_bytes());
    crashed.set(LOG, log.into_bytes());
    let (_, reopened, _) = Journal::open(Box::new(crashed)).unwrap();
    assert!(reopened.photo(id).unwrap().history.last().is_some_and(|h| h.start), "the replayed step keeps its marker");
}

/// A store whose writes of some files fail.
pub(crate) struct Refusing {
    pub(crate) files: MemStore,
    pub(crate) refuse: fn(&str) -> bool,
}

impl Store for Refusing {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if (self.refuse)(name) {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)
    }
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<u64> {
        if (self.refuse)(name) {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_new_with(name, fill)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn remove(&mut self, name: &str) -> std::io::Result<()> {
        self.files.remove(name)
    }
    fn describe(&self) -> String {
        "refusing".into()
    }
}

/// A format 6 library (the fixture) in a store.
fn v6_library() -> (MemStore, Vec<u8>, Vec<u8>) {
    let (snap, log) = fixture(6).unwrap();
    let m = MemStore::new();
    m.set(SNAPSHOT, snap.as_bytes().to_vec());
    m.set(LOG, log.as_bytes().to_vec());
    (m, snap.as_bytes().to_vec(), log.as_bytes().to_vec())
}

/// Given a library in an older format, when it is opened (which rewrites it in this build's
/// format, and older builds can't read that), then the files it was are kept beside it, byte for
/// byte, under names that say their format and the change they end at; the report names them;
/// and put back under their own names they are the library as it was.
#[test]
fn an_upgrade_keeps_the_files_it_replaces() {
    let (m, snap, log) = v6_library();
    let (_, upgraded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.upgraded_from, Some(6));
    assert_eq!(r.kept, ["catalog.snap.v6-8", "catalog.log.v6-8"]);
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap.clone()), Some(log.clone())));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));

    // the way back: the kept files under their own names
    let back = MemStore::new();
    back.set(SNAPSHOT, m.get("catalog.snap.v6-8").unwrap());
    back.set(LOG, m.get("catalog.log.v6-8").unwrap());
    assert_eq!(snapshot_version(&back), 6);
    let (_, mut as_it_was, _) = Journal::open(Box::new(back)).unwrap();
    as_it_was.revision = upgraded.revision;
    assert_eq!(as_it_was, upgraded);
}

/// Given a library that is in this build's format already, or a new one, when it is opened,
/// then nothing is kept: there is nothing an older build could have read.
#[test]
fn nothing_is_kept_without_an_upgrade() {
    let m = MemStore::new();
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.created && r.kept.is_empty());
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.kept.is_empty() && r.upgraded_from.is_none());
    assert_eq!(m.files.lock().unwrap().keys().collect::<Vec<_>>(), [SNAPSHOT]);
}

/// Given a library from before snapshots (only a log), when it is opened, then the log is kept
/// (as format 0: there was no number yet) and no snapshot is made up for it.
#[test]
fn an_upgrade_of_a_log_only_library_keeps_the_log() {
    let mut c = Catalog::new();
    let op = photo(&mut c);
    let log = format!("{}\n", encode_record(1, &op)).into_bytes();
    let m = MemStore::new();
    m.set(LOG, log.clone());
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((r.upgraded_from, r.kept.as_slice()), (Some(0), ["catalog.log.v0-1".to_string()].as_slice()));
    assert_eq!(m.get("catalog.log.v0-1"), Some(log));
    assert_eq!(m.get("catalog.snap.v0-1"), None);
}

/// Given an older library whose files can't be kept (the disk is full), when it is opened, then
/// it is not upgraded without its way back: it opens as it is, with its files as they were and
/// nothing half kept, and is upgraded once there is room.
#[test]
fn a_library_that_cannot_be_kept_is_not_upgraded() {
    let (m, snap, log) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name.starts_with("catalog.log.v") };
    let (_, c, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!((c.photos().count(), r.upgraded_from, r.kept.len()), (3, None, 0));
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap), Some(log)));
    assert_eq!(m.files.lock().unwrap().keys().collect::<Vec<_>>(), [LOG, SNAPSHOT], "nothing half kept");

    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((c.photos().count(), r.upgraded_from, r.kept.len()), (3, Some(6), 2));
}

/// Given an older library on disk whose files can't be kept (the staging name of the second is taken by a directory,
/// so the first was written and must be removed again), when it is opened, then it is not upgraded, and no copy or
/// half-written staging file of the files it tried to keep is left lying about in the library's folder.
#[test]
fn a_library_on_disk_that_cannot_be_kept_leaves_nothing_lying_about() {
    let dir = std::env::temp_dir().join(format!("lc-keep-fails-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("catalog.log.v6-8.tmp")).unwrap();
    let (snap, log) = fixture(6).unwrap();
    std::fs::write(dir.join(SNAPSHOT), snap).unwrap();
    std::fs::write(dir.join(LOG), log).unwrap();

    let (_, c, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert_eq!((c.photos().count(), r.upgraded_from, r.kept.len()), (3, None, 0));
    let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, [LOG, "catalog.log.v6-8.tmp", SNAPSHOT], "nothing but the library and the name that was taken");
    assert_eq!(std::fs::read(dir.join(SNAPSHOT)).unwrap(), snap.as_bytes());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Older builds would show all image formats if the library failed to upgrade in place.
#[test]
fn jpeg_smart_albums_wait_for_a_current_snapshot() {
    let (base, _, _) = legacy_parts();
    for version in [20, 25, 27, 28] {
        let files = MemStore::new();
        files.set(SNAPSHOT, snap_at(version, &base, ""));
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let (mut journal, mut c, _) = Journal::open(Box::new(store)).unwrap();
        let mut album = Album::new(c.alloc_album_id(), "JPEG only");
        let id = album.id;
        let rules = Box::new(Filter { jpeg_only: true, ..Default::default() });
        album.smart = Some(rules.clone());
        let before = files.get(LOG);
        let add = Op::AddAlbum { album };
        assert!(journal.append(std::slice::from_ref(&add)).is_err(), "format {version}");
        assert!(journal.append(&[Op::SetAlbumRules { id, rules }]).is_err());
        assert_eq!(files.get(LOG), before);
        drop(journal);

        let (mut journal, _, upgrade) = Journal::open(Box::new(files.clone())).unwrap();
        assert_eq!(upgrade.upgraded_from, Some(version));
        journal.append(&[add]).unwrap();
        drop(journal);
        let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
        assert!(reopened.album(id).unwrap().smart.as_ref().unwrap().jpeg_only);
    }
}

/// A format 18 reader would accept these records but treat the smart album as unfiltered.
#[test]
fn missing_metadata_smart_albums_wait_for_a_current_snapshot() {
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(18, &base, ""));
    files.set(LOG, log.into_bytes());
    let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, mut c, _) = Journal::open(Box::new(store)).unwrap();
    let mut album = Album::new(c.alloc_album_id(), "No caption");
    let id = album.id;
    let rules = Box::new(Filter { missing: Some("caption".into()), ..Default::default() });
    album.smart = Some(rules.clone());
    let add = Op::AddAlbum { album };
    let change = Op::Batch { ops: vec![Op::SetAlbumRules { id, rules }] };
    let before = files.get(LOG);
    assert!(journal.append(std::slice::from_ref(&add)).is_err());
    assert!(journal.append(&[change]).is_err());
    assert_eq!(files.get(LOG), before);
    drop(journal);

    let (mut journal, _, upgrade) = Journal::open(Box::new(files.clone())).unwrap();
    assert_eq!(upgrade.upgraded_from, Some(18));
    journal.append(&[add]).unwrap();
    drop(journal);
    let (_, reopened, _) = Journal::open(Box::new(files)).unwrap();
    assert_eq!(reopened.album(id).unwrap().smart.as_ref().unwrap().missing.as_deref(), Some("caption"));
}

#[test]
fn nested_missing_rules_wait_for_the_upgrade_but_older_rules_still_append() {
    let (base, log, _) = legacy_parts();
    let grouped = |field: &str, value: &str| -> Box<Filter> {
        serde_json::from_value(serde_json::json!({"ruleSet":{"rules":[
            {"group":{"match":"none","rules":[{"field":field, "op":"is", "value":value}]}}
        ]}}))
        .unwrap()
    };
    for version in 18..=20 {
        let files = MemStore::new();
        files.set(SNAPSHOT, snap_at(version, &base, ""));
        files.set(LOG, log.as_bytes().to_vec());
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let (mut journal, mut c, _) = Journal::open(Box::new(store)).unwrap();
        let id = c.alloc_album_id();
        let mut album = Album::new(id, "With caption");
        album.smart = Some(grouped("missing", "caption"));
        let before = files.get(LOG);
        assert!(journal.append(&[Op::AddAlbum { album: album.clone() }]).is_err(), "format {version}");
        assert_eq!(files.get(LOG), before);
        album.smart = Some(grouped("flag", "pick"));
        journal.append(&[Op::AddAlbum { album }]).unwrap();
        let before = files.get(LOG);
        let edit = Op::SetAlbumRules { id, rules: grouped("missing", "caption") };
        assert!(journal.append(&[Op::Batch { ops: vec![edit] }]).is_err(), "format {version}");
        assert_eq!(files.get(LOG), before);
    }

    // A reader that understands missing metadata can still read these rules,
    // even while the snapshot for JPEG-only filters is blocked.
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(21, &base, ""));
    let store = Refusing { files, refuse: |name| name == SNAPSHOT };
    let (mut journal, mut c, _) = Journal::open(Box::new(store)).unwrap();
    let mut album = Album::new(c.alloc_album_id(), "With caption");
    album.smart = Some(grouped("missing", "caption"));
    journal.append(&[Op::AddAlbum { album }]).unwrap();
}

/// Given an older library whose upgrade can't be written, when it is opened, then it opens as it
/// was, with no copy of it left lying about: there is nothing to go back from.
#[test]
fn a_failed_upgrade_leaves_no_copy() {
    let (m, snap, log) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT };
    let (_, c, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!((c.photos().count(), r.upgraded_from, r.kept.len()), (3, None, 0));
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap), Some(log)));
    assert_eq!(m.files.lock().unwrap().keys().collect::<Vec<_>>(), [LOG, SNAPSHOT]);
}

/// Given an older library whose upgrade is written but whose log then can't be emptied, when it
/// is opened, then it is upgraded all the same (the log's changes are in the snapshot, and are
/// passed over when it is read), and the files it was are kept: its way back is not thrown away
/// because something failed after the upgrade.
#[test]
fn an_upgrade_that_is_written_keeps_its_copies_whatever_fails_after() {
    let (m, snap, log) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name == LOG };
    let (_, c, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!((c.photos().count(), r.upgraded_from), (3, Some(6)));
    assert_eq!(r.kept, ["catalog.snap.v6-8", "catalog.log.v6-8"]);
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap), Some(log.clone())));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    // the log it could not empty is all in the snapshot
    assert_eq!(m.get(LOG), Some(log));
    let (_, mut again, r) = Journal::open(Box::new(m)).unwrap();
    again.revision = c.revision;
    assert_eq!((again, r.replayed, r.upgraded_from), (c, 0, None));
}

/// Given an older library whose log is damaged, when it is opened (which saves what could be
/// read in this build's format), then that is an upgrade like any other: the snapshot it was is
/// kept beside the damaged log.
#[test]
fn a_damaged_older_library_keeps_its_snapshot() {
    let (m, snap, log) = v6_library();
    // a record in the middle that is not what was written, with good ones after it
    let mut lines: Vec<String> = String::from_utf8(log).unwrap().lines().map(str::to_string).collect();
    lines[1] = lines[1].replacen("\"crc\":", "\"crc\":1", 1);
    let damaged = format!("{}\n", lines.join("\n")).into_bytes();
    m.set(LOG, damaged.clone());
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    let kept_log = r.damaged.clone().expect("damaged");
    assert_eq!((r.upgraded_from, r.kept.as_slice()), (Some(6), ["catalog.snap.v6-4".to_string()].as_slice()), "{r:?}");
    assert_eq!((m.get("catalog.snap.v6-4"), m.get(&kept_log)), (Some(snap), Some(damaged)));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

const EARLIER_COPIES: [&str; 3] = ["catalog.snap.v6-4", "catalog.log.damaged-4", "catalog.log.damaged-4-2"];

fn damaged_v6_with_earlier_copies() -> (MemStore, Vec<u8>, Vec<u8>) {
    let (m, snap, log) = v6_library();
    let mut lines: Vec<String> = String::from_utf8(log).unwrap().lines().map(str::to_string).collect();
    lines[1] = lines[1].replacen("\"crc\":", "\"crc\":1", 1);
    let damaged = format!("{}\n", lines.join("\n")).into_bytes();
    m.set(LOG, damaged.clone());
    for name in EARLIER_COPIES {
        m.set(name, b"earlier copy".to_vec());
    }
    (m, snap, damaged)
}

/// Given an older library whose log is damaged, when the upgrade is written but the damaged log
/// can't be replaced, then the library is refused (working in it would add changes after the
/// damage, where the next open would not read them). The refusal names the two files kept for
/// this upgrade even when their suffixes differ. It opens, repaired, once the log can be written.
/// The pairing stays on disk after a clean reopen, when there is no upgrade or damage report.
#[test]
fn a_damaged_older_library_is_not_worked_in_with_its_damaged_log_in_place() {
    let (m, snap, damaged) = damaged_v6_with_earlier_copies();
    let kept_snap = "catalog.snap.v6-4-2";
    let kept_log = "catalog.log.damaged-4-3";
    let pair = format!("{kept_snap}.with-{kept_log}.txt");
    let names = format!("{kept_snap}\n{kept_log}\n");
    let store = Refusing { files: m.clone(), refuse: |name| name == LOG };
    let e = Journal::open(Box::new(store)).err().expect("refused");
    assert!(matches!(&e, CatalogError::Io(why) if why.contains("damaged log") && why.contains(kept_snap) && why.contains(kept_log)), "{e}");
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    assert_eq!((m.get(kept_snap), m.get(kept_log)), (Some(snap.clone()), Some(damaged.clone())), "its way back stays");
    assert_eq!(m.get(&pair).as_deref(), Some(names.as_bytes()));

    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(c.photos().count(), 3);
    assert!(r.damaged.is_some() && m.get(LOG).unwrap().is_empty(), "{r:?}");

    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.damaged.is_none() && r.upgraded_from.is_none() && r.kept.is_empty(), "{r:?}");
    assert_eq!(m.get(&pair).as_deref(), Some(names.as_bytes()));
    assert_eq!((m.get(kept_snap), m.get(kept_log)), (Some(snap), Some(damaged)), "its way back stays");
    for name in EARLIER_COPIES {
        assert_eq!(m.get(name).as_deref(), Some(b"earlier copy".as_slice()), "{name}");
    }
}

/// An upgrade that fails before replacing the active snapshot leaves its pairing usable.
#[test]
fn a_damaged_upgrade_reuses_its_pairing_after_the_snapshot_write_fails() {
    let (m, snap, damaged) = damaged_v6_with_earlier_copies();
    let kept_snap = "catalog.snap.v6-4-2";
    let kept_log = "catalog.log.damaged-4-3";
    let pair = format!("{kept_snap}.with-{kept_log}.txt");
    let names = format!("{kept_snap}\n{kept_log}\n");
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT };
    assert!(Journal::open(Box::new(store)).is_err());
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap.clone()), Some(damaged.clone())));
    assert_eq!((m.get(kept_snap), m.get(kept_log)), (Some(snap), Some(damaged)));
    assert_eq!(m.get(&pair).as_deref(), Some(names.as_bytes()));

    let store = Refusing { files: m.clone(), refuse: |name| name.ends_with(".txt") };
    let (_, _, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(r.upgraded_from, Some(6));
    assert_eq!(r.kept, [kept_snap]);
    assert_eq!(r.damaged.as_deref(), Some(kept_log));
    assert_eq!(m.get(&pair).as_deref(), Some(names.as_bytes()));
}

/// Given an older library whose upgrade fails in a way that leaves it unknown whether it was
/// written (the snapshot can't be read afterwards), then the files it was are kept: the way
/// back is given up only when the library is known to be as it was. When recovering a damaged
/// log, the refusal names the kept files even when their suffixes differ.
#[test]
fn an_upgrade_that_cannot_be_checked_keeps_its_copies() {
    /// Fails the write of the snapshot, and every read of it after that.
    struct Blind {
        files: MemStore,
        failed: bool,
    }
    impl Store for Blind {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            if self.failed && name == SNAPSHOT {
                return Err(std::io::Error::other("unreadable"));
            }
            self.files.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            if name == SNAPSHOT {
                self.failed = true;
                return Err(std::io::Error::other("the share went away"));
            }
            self.files.write_atomic(name, data)
        }
        fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<u64> {
            self.files.write_new_with(name, fill)
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.files.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.files.truncate(name, len)
        }
        fn remove(&mut self, name: &str) -> std::io::Result<()> {
            self.files.remove(name)
        }
        fn describe(&self) -> String {
            "blind".into()
        }
    }
    let (m, snap, log) = v6_library();
    let e = Journal::open(Box::new(Blind { files: m.clone(), failed: false })).err().expect("refused");
    assert!(matches!(&e, CatalogError::Io(why) if why.contains("can't be told")), "{e}");
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap), Some(log)));

    let (m, snap, damaged) = damaged_v6_with_earlier_copies();
    let kept_snap = "catalog.snap.v6-4-2";
    let kept_log = "catalog.log.damaged-4-3";
    let e = Journal::open(Box::new(Blind { files: m.clone(), failed: false })).err().expect("refused");
    let CatalogError::Io(why) = e else { panic!("{e}") };
    assert!(why.contains("could not verify whether the upgrade"), "{why}");
    assert!(why.contains(&format!("\"{kept_snap}\"")) && why.contains(&format!("\"{kept_log}\"")), "{why}");
    assert_eq!((m.get(kept_snap), m.get(kept_log)), (Some(snap), Some(damaged)));
    for name in EARLIER_COPIES {
        assert_eq!(m.get(name).as_deref(), Some(b"earlier copy".as_slice()), "{name}");
    }
}

/// Given an older library that was not upgraded at open (its files can't be kept), when a later
/// snapshot would upgrade it (a compaction, or closing), then that snapshot is not written: the
/// library stays as it was, with nothing half kept, and is never upgraded without its way back.
#[test]
fn a_library_that_could_not_be_kept_is_not_upgraded_by_a_later_snapshot_either() {
    let (m, snap, log) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name.starts_with("catalog.log.v") };
    let (mut j, mut c, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(r.upgraded_from, None);
    assert!(j.snapshot_mut(&mut c).is_err(), "closing");
    assert!(j.snapshot_in_background_mut(&mut c).is_err(), "a compaction");
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap), Some(log)));
    assert_eq!(m.files.lock().unwrap().keys().collect::<Vec<_>>(), [LOG, SNAPSHOT], "nothing half kept");
}

/// Given an older library whose upgrade could not be written at open (a full disk), when a later
/// snapshot is written (the disk has room again), then the files it was are kept first, as the
/// open would have kept them, and the library is upgraded.
#[test]
fn a_library_left_in_its_old_format_keeps_its_files_when_a_later_snapshot_upgrades_it() {
    static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    let (m, snap, log) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT && FULL.load(std::sync::atomic::Ordering::SeqCst) };
    let (mut j, mut c, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!((r.upgraded_from, r.kept.len()), (None, 0));
    assert!(j.snapshot_mut(&mut c).is_err(), "still full");
    assert_eq!(m.files.lock().unwrap().keys().collect::<Vec<_>>(), [LOG, "catalog.log.v6-8", SNAPSHOT, "catalog.snap.v6-8"], "kept, not upgraded");
    FULL.store(false, std::sync::atomic::Ordering::SeqCst);
    j.snapshot_mut(&mut c).unwrap();
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap), Some(log)));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// Given an older library whose log is damaged and whose snapshot can't be kept, when it is
/// opened, then it is refused and left as it was (it is not repaired without its way back).
#[test]
fn a_damaged_older_library_whose_snapshot_cannot_be_kept_is_refused() {
    let (m, snap, log) = v6_library();
    let mut lines: Vec<String> = String::from_utf8(log).unwrap().lines().map(str::to_string).collect();
    lines[1] = lines[1].replacen("\"crc\":", "\"crc\":1", 1);
    let damaged = format!("{}\n", lines.join("\n")).into_bytes();
    m.set(LOG, damaged.clone());
    let store = Refusing { files: m.clone(), refuse: |name| name.starts_with("catalog.snap.v") };
    let e = Journal::open(Box::new(store)).err().expect("refused");
    assert!(matches!(&e, CatalogError::Io(why) if why.contains("can't be kept")), "{e}");
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap), Some(damaged)));
}

/// Given an older library that was not upgraded at open (its files can't be kept), when a later
/// snapshot upgrades it, then the files that snapshot kept are told once, after it is written
/// (not before, not for a snapshot that failed, and the open's report has none).
#[test]
fn the_files_a_later_snapshot_keeps_are_told_once_it_is_written() {
    static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    let (m, _, _) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT && FULL.load(std::sync::atomic::Ordering::SeqCst) };
    let (mut j, mut c, r) = Journal::open(Box::new(store)).unwrap();
    assert!(r.kept.is_empty());
    assert!(j.snapshot_mut(&mut c).is_err(), "still full");
    assert!(j.take_kept().is_empty(), "kept for a snapshot that is not written: nothing to tell yet");
    FULL.store(false, std::sync::atomic::Ordering::SeqCst);
    j.snapshot_mut(&mut c).unwrap();
    assert_eq!(j.take_kept(), ["catalog.snap.v6-8", "catalog.log.v6-8"]);
    assert!(j.take_kept().is_empty(), "once");
}

/// Given a library opened in its old format (its upgrade could not be written) that is then
/// changed, in this build's ops, before any snapshot is tried, when a later snapshot upgrades it,
/// then the files kept are the library as it was at open, under the names the open would have
/// given them: not the log as it is now, and nothing piles up. (An older build can read them
/// whatever was appended since.)
#[test]
fn files_kept_by_a_later_snapshot_are_the_library_as_it_was_at_open() {
    static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    let (m, snap, log) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT && FULL.load(std::sync::atomic::Ordering::SeqCst) };
    let (mut j, mut c, _) = Journal::open(Box::new(store)).unwrap();
    j.append(&[Op::SetLabelName { label: ColorLabel::ALL[0], name: Some("x".into()) }]).unwrap();
    assert!(m.get(LOG).unwrap().len() > log.len(), "the log has grown");
    assert!(j.snapshot_mut(&mut c).is_err(), "still full");
    FULL.store(false, std::sync::atomic::Ordering::SeqCst);
    j.snapshot_mut(&mut c).unwrap();
    assert_eq!(j.take_kept(), ["catalog.snap.v6-8", "catalog.log.v6-8"]);
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap), Some(log)));
    let files = m.files.lock().unwrap();
    assert_eq!(files.keys().filter(|k| k.contains(".v6-")).count(), 2, "{:?}", files.keys());
}

/// Given a library left in its old format whose snapshot is in this build's format already (a
/// write that landed and reported a failure, before anything was kept), when snapshots are
/// written, then each of them works: the upgrade is done, with nothing to keep (the old files
/// are gone from under that name), and nothing is refused until the library is reopened.
#[test]
fn a_snapshot_that_landed_is_the_upgrade_done() {
    static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    let (m, _, log) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT && FULL.load(std::sync::atomic::Ordering::SeqCst) };
    let (mut j, mut c, _) = Journal::open(Box::new(store)).unwrap();
    FULL.store(false, std::sync::atomic::Ordering::SeqCst);
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":{VERSION},\"seq\":8,\"catalog\":{}}}\n", c.to_snapshot()).into_bytes());
    j.snapshot_mut(&mut c).unwrap();
    j.snapshot_mut(&mut c).unwrap();
    assert!(j.take_kept().is_empty());
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    assert!(!m.files.lock().unwrap().keys().any(|k| k.contains(".v6-")), "nothing kept from a snapshot that is not the old one");
    let _ = log;
}

enum SnapshotWrite {
    Refuse,
    LoseReply,
    Succeed,
}

struct Landing {
    files: MemStore,
    next_snapshot: Arc<Mutex<SnapshotWrite>>,
}

impl Store for Landing {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name != SNAPSHOT {
            return self.files.write_atomic(name, data);
        }
        let mut write = self.next_snapshot.lock().unwrap();
        match *write {
            SnapshotWrite::Refuse => Err(std::io::Error::other("disk full")),
            SnapshotWrite::LoseReply => {
                self.files.write_atomic(name, data)?;
                *write = SnapshotWrite::Succeed;
                Err(std::io::Error::other("the share went away"))
            }
            SnapshotWrite::Succeed => self.files.write_atomic(name, data),
        }
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn remove(&mut self, name: &str) -> std::io::Result<()> {
        self.files.remove(name)
    }
    fn describe(&self) -> String {
        "landing".into()
    }
}

/// Given a library left in its old format, when a snapshot lands after its files were kept but
/// reports a failure, and the snapshot is tried again, then the retry goes through, and the files
/// told are the old library, not the snapshot that is there now.
#[test]
fn a_snapshot_that_landed_after_its_files_were_kept_is_tried_again() {
    let (m, snap, log) = v6_library();
    let next_snapshot = Arc::new(Mutex::new(SnapshotWrite::Refuse));
    let store = Landing { files: m.clone(), next_snapshot: next_snapshot.clone() };
    let (mut j, mut c, _) = Journal::open(Box::new(store)).unwrap();
    *next_snapshot.lock().unwrap() = SnapshotWrite::LoseReply;
    assert!(j.snapshot_mut(&mut c).is_err(), "landed, and said it did not");
    assert_eq!(snapshot_version(&m), u64::from(VERSION), "it did land");
    // the upgrade landed: its way back is told now, not only after a later snapshot succeeds
    assert_eq!(j.take_kept(), ["catalog.snap.v6-8", "catalog.log.v6-8"]);
    j.snapshot_mut(&mut c).unwrap();
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap), Some(log)), "the old library, not the snapshot that landed");
    assert!(j.take_kept().is_empty(), "told once");
}

#[test]
fn a_copy_repair_that_landed_despite_an_error_blocks_appends_until_retry() {
    let mut c = Catalog::new();
    let missing = c.alloc_photo_id();
    let id = c.alloc_photo_id();
    let mut copy = Photo::new(id, Source::File { path: "/p/orig.jpg".into() }, "orig.jpg", "JPEG", 4, 3, "2026-01-01");
    copy.copy_of = Some(missing);
    copy.copy_name = Some("Copy 1".into());
    c.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();

    let files = MemStore::new();
    let version = VERSION - 1;
    let defaults = &crate::stored::base().0;
    let snapshot =
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":{version},\"seq\":0,\"defaults\":{defaults},\"catalog\":{}}}\n", c.to_snapshot());
    files.set(SNAPSHOT, snapshot.into_bytes());
    let next_snapshot = Arc::new(Mutex::new(SnapshotWrite::Refuse));
    let store = Landing { files: files.clone(), next_snapshot: next_snapshot.clone() };
    let (mut j, mut live, report) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(report.upgraded_from, None);
    assert_eq!(snapshot_version(&files), u64::from(version));
    assert_eq!(live.photo(id).unwrap().copy_of, Some(missing));
    assert!(live.photo(missing).is_none());
    let rate = Op::SetRating { id, rating: 4 };
    live.apply(rate.clone()).unwrap();
    j.append(&[rate]).unwrap();
    let before_append = files.get(LOG);

    *next_snapshot.lock().unwrap() = SnapshotWrite::LoseReply;
    assert!(j.snapshot_mut(&mut live).is_err());
    assert_eq!(snapshot_version(&files), u64::from(VERSION), "it did land");
    assert_eq!(live.photo(id).unwrap().copy_of, Some(missing));
    let edit = Op::SetRating { id, rating: 5 };
    assert!(j.needs_snapshot_for(std::slice::from_ref(&edit)));
    assert!(j.append(std::slice::from_ref(&edit)).is_err(), "the live copy relationships are still unverified");
    assert_eq!(files.get(LOG), before_append);
    assert!(j.repaired_copy_owners().is_empty());
    let before_retry = files.files.lock().unwrap().clone();
    assert!(j.snapshot(&live).is_err());
    assert!(j.snapshot_with_unlogged(&live, 0).is_err());
    assert!(j.snapshot_in_background(&live).is_err());
    assert_eq!(*files.files.lock().unwrap(), before_retry);

    j.snapshot_mut(&mut live).unwrap();
    assert_eq!(j.repaired_copy_owners().get(&missing), Some(&id));
    let promoted = live.photo(id).unwrap();
    assert_eq!((promoted.copy_of, promoted.copy_name.as_deref()), (None, None));
    live.apply(edit.clone()).unwrap();
    j.append(&[edit]).unwrap();
    drop(j);

    let (_, reopened, report) = Journal::open(Box::new(files)).unwrap();
    assert!(report.repaired.is_empty());
    assert_eq!(reopened.photo(id), live.photo(id));
}

/// Given a library left in its old format whose upgrade in the background lands but reports a failure, on a drive that then
/// takes long to read, when the window polls it, then the poll does not wait for that read, which is the snapshot's own
/// thread's to make; once it is done the failure is returned, and the files kept are told (review of #6905).
#[test]
fn polling_a_failed_background_upgrade_never_reads_the_drive() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};
    use std::thread::ThreadId;
    use std::time::{Duration, Instant};

    const LIMIT: Duration = Duration::from_secs(20);

    #[derive(Clone)]
    struct SlowToRead {
        files: MemStore,
        caller: ThreadId,
        /// The snapshot is written, and says it was not.
        lands: Arc<AtomicBool>,
        failed: Arc<AtomicBool>,
        /// The threads that read the snapshot after that. All but the caller's wait for `released`.
        readers: Arc<Mutex<Vec<ThreadId>>>,
        released: Arc<AtomicBool>,
    }
    impl Store for SlowToRead {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            if name == SNAPSHOT && self.failed.load(SeqCst) {
                let reader = std::thread::current().id();
                self.readers.lock().unwrap().push(reader);
                let t0 = Instant::now();
                while reader != self.caller && !self.released.load(SeqCst) && t0.elapsed() < LIMIT {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            self.files.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            if name != SNAPSHOT {
                return self.files.write_atomic(name, data);
            }
            if self.lands.load(SeqCst) {
                self.files.write_atomic(name, data)?;
                self.failed.store(true, SeqCst);
            }
            Err(std::io::Error::other("the share went away"))
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.files.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.files.truncate(name, len)
        }
        fn remove(&mut self, name: &str) -> std::io::Result<()> {
            self.files.remove(name)
        }
        fn describe(&self) -> String {
            "slow to read".into()
        }
        fn background_writer(&self) -> Option<Box<dyn Store>> {
            Some(Box::new(self.clone()))
        }
    }

    // A deferred copy repair is synchronous. Use a library with no orphans to exercise the worker.
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(6, &base, ""));
    files.set(LOG, log.into_bytes());
    let caller = std::thread::current().id();
    let store =
        SlowToRead { files: files.clone(), caller, lands: Arc::default(), failed: Arc::default(), readers: Arc::default(), released: Arc::default() };
    let (mut j, c, r) = Journal::open(Box::new(store.clone())).unwrap();
    assert_eq!(r.upgraded_from, None, "left in its old format");
    store.lands.store(true, SeqCst);
    j.snapshot_in_background(&c).unwrap();
    let t0 = Instant::now();
    while store.readers.lock().unwrap().is_empty() && !j.snapshot_written() {
        assert!(t0.elapsed() < LIMIT, "the snapshot never failed");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!j.snapshot_written(), "the snapshot's own thread looks what is on the drive, and is held");
    assert!(!j.poll().unwrap(), "nothing to finish yet, and nothing waited for");
    assert!(j.upgrade_running() && j.take_kept().is_empty());
    store.released.store(true, SeqCst);
    let t0 = Instant::now();
    while !j.snapshot_written() {
        assert!(t0.elapsed() < LIMIT, "the snapshot's thread never ended");
        std::thread::sleep(Duration::from_millis(1));
    }
    let failed = j.poll().unwrap_err();
    assert!(failed.to_string().contains("the share went away"), "{failed}");
    assert!(!store.readers.lock().unwrap().contains(&caller), "polling reads nothing");
    assert_eq!(snapshot_version(&files), u64::from(VERSION), "it did land");
    assert_eq!(j.take_kept(), ["catalog.snap.v6-3", "catalog.log.v6-3"]);
}

/// Given a library left in its old format whose snapshot failed after its files were kept, when
/// the snapshot is tried again (a compaction retries as the log grows), then the files are not
/// copied again: a large library is not written out in full at every retry.
#[test]
fn files_kept_for_a_failed_snapshot_are_not_written_again_on_a_retry() {
    static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    let (m, _, _) = v6_library();
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT && FULL.load(std::sync::atomic::Ordering::SeqCst) };
    let (mut j, mut c, _) = Journal::open(Box::new(store)).unwrap();
    assert!(j.snapshot_mut(&mut c).is_err());
    m.set("catalog.snap.v6-8", b"marker".to_vec());
    assert!(j.snapshot_mut(&mut c).is_err(), "still full");
    assert_eq!(m.get("catalog.snap.v6-8"), Some(b"marker".to_vec()), "not written again");
    FULL.store(false, std::sync::atomic::Ordering::SeqCst);
    j.snapshot_mut(&mut c).unwrap();
    assert_eq!(j.take_kept(), ["catalog.snap.v6-8", "catalog.log.v6-8"]);
}

/// Given a library restored from an older backup that reaches the same format and change as a set
/// kept before (other bytes under the same names), when it is upgraded, then the set kept before is
/// left as it was, and the new files are kept beside it, both under names ending `-2`.
#[test]
fn files_kept_before_are_never_overwritten() {
    let (m, snap, log) = v6_library();
    m.set("catalog.snap.v6-8", b"an earlier snapshot".to_vec());
    m.set("catalog.log.v6-8", b"an earlier log".to_vec());
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((r.upgraded_from, r.kept.as_slice()), (Some(6), ["catalog.snap.v6-8-2".to_string(), "catalog.log.v6-8-2".to_string()].as_slice()));
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(b"an earlier snapshot".to_vec()), Some(b"an earlier log".to_vec())));
    assert_eq!((m.get("catalog.snap.v6-8-2"), m.get("catalog.log.v6-8-2")), (Some(snap), Some(log)));
}

/// Given that set and a copy of it with the same name taken too, when the library is upgraded, then the next free name is used.
#[test]
fn the_next_free_name_is_used_when_several_are_taken() {
    let (m, snap, _) = v6_library();
    for name in ["catalog.snap.v6-8", "catalog.snap.v6-8-2"] {
        m.set(name, name.as_bytes().to_vec());
    }
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.kept, ["catalog.snap.v6-8-3", "catalog.log.v6-8-3"]);
    assert_eq!(m.get("catalog.snap.v6-8-3"), Some(snap));
}

/// Given kept files that are there already, byte for byte the same (an earlier open of this very library), when it is
/// opened, then they are the copy: nothing is written under another name.
#[test]
fn kept_files_that_are_there_already_are_reused() {
    let (m, snap, log) = v6_library();
    m.set("catalog.snap.v6-8", snap);
    m.set("catalog.log.v6-8", log);
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.kept, ["catalog.snap.v6-8", "catalog.log.v6-8"]);
    assert!(!m.files.lock().unwrap().keys().any(|k| k.ends_with("-2")));
}

/// Given a set kept before whose snapshot is this very one but whose log holds other bytes, when the library is
/// upgraded, then both files of the new set take the next name, and the set kept before is left as it was.
#[test]
fn a_set_with_the_same_snapshot_and_another_log_is_not_reused_in_part() {
    let (m, snap, log) = v6_library();
    m.set("catalog.snap.v6-8", snap.clone());
    m.set("catalog.log.v6-8", b"another log".to_vec());
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.kept, ["catalog.snap.v6-8-2", "catalog.log.v6-8-2"]);
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap.clone()), Some(b"another log".to_vec())));
    assert_eq!((m.get("catalog.snap.v6-8-2"), m.get("catalog.log.v6-8-2")), (Some(snap), Some(log)));
}

/// Given a hundred sets kept before under every name the upgrade may take, when the library is opened, then it is not
/// upgraded, nothing is written and nothing is removed: an upgrade that can't keep its files is not done.
#[test]
fn an_upgrade_is_refused_when_a_hundred_kept_sets_are_in_the_way() {
    let (m, snap, log) = v6_library();
    m.set("catalog.snap.v6-8", b"earlier".to_vec());
    for copy in 2..=100 {
        m.set(&format!("catalog.snap.v6-8-{copy}"), b"earlier".to_vec());
    }
    let before = m.files.lock().unwrap().clone();
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((r.upgraded_from, r.kept.len()), (None, 0));
    assert_eq!(*m.files.lock().unwrap(), before, "nothing written or removed");
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap), Some(log)));
}

/// Given kept files that were there before and an upgrade that is then not written (a full disk), when the library is
/// opened, then they stay: only what this open wrote is removed again.
#[test]
fn an_upgrade_that_is_not_written_removes_only_what_it_kept() {
    let (m, snap, log) = v6_library();
    m.set("catalog.snap.v6-8", snap.clone());
    m.set("catalog.log.v6-8", log.clone());
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT };
    let (_, _, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!((r.upgraded_from, r.kept.len()), (None, 0));
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(snap), Some(log)), "kept before, and still there");
    assert_eq!(snapshot_version(&m), 6);

    // and a different set that was in the way, with the new one not written whole
    let (m, snap, log) = v6_library();
    m.set("catalog.snap.v6-8", b"earlier".to_vec());
    m.set("catalog.log.v6-8", b"earlier".to_vec());
    let store = Refusing { files: m.clone(), refuse: |name| name.starts_with("catalog.log.v") };
    let (_, _, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!((r.upgraded_from, r.kept.len()), (None, 0));
    assert_eq!((m.get("catalog.snap.v6-8"), m.get("catalog.log.v6-8")), (Some(b"earlier".to_vec()), Some(b"earlier".to_vec())));
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap), Some(log)));
    assert_eq!(m.files.lock().unwrap().keys().collect::<Vec<_>>(), [LOG, "catalog.log.v6-8", SNAPSHOT, "catalog.snap.v6-8"], "nothing half kept");
}

/// Given a store that writes a kept file and then reports a failure (a network share that dropped its answer), when an
/// older library is opened, then it is not upgraded, and the file that landed is not left behind.
#[test]
fn a_kept_file_that_landed_despite_an_error_is_removed() {
    struct Dropped(MemStore);
    impl Store for Dropped {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.0.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.0.write_atomic(name, data)?;
            if name.starts_with("catalog.log.v") {
                return Err(std::io::Error::other("the share went away"));
            }
            Ok(())
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.0.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.0.truncate(name, len)
        }
        fn remove(&mut self, name: &str) -> std::io::Result<()> {
            self.0.remove(name)
        }
        fn describe(&self) -> String {
            "dropped".into()
        }
    }
    let (m, snap, log) = v6_library();
    let (_, c, r) = Journal::open(Box::new(Dropped(m.clone()))).unwrap();
    assert_eq!((c.photos().count(), r.upgraded_from, r.kept.len()), (3, None, 0));
    assert_eq!((m.get(SNAPSHOT), m.get(LOG)), (Some(snap), Some(log)));
    assert_eq!(m.files.lock().unwrap().keys().collect::<Vec<_>>(), [LOG, SNAPSHOT], "nothing left of the kept set");
}

/// Given a store that keeps no replaced files (the browser's), when an older library is opened, then the report says so
/// (so a damaged log set aside beside it isn't presented as half of a copy of the library as it was).
#[test]
fn the_report_says_whether_the_store_keeps_files() {
    struct Browser(MemStore);
    impl Store for Browser {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.0.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.0.write_atomic(name, data)
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.0.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.0.truncate(name, len)
        }
        fn keeps_replaced_formats(&self) -> bool {
            false
        }
        fn describe(&self) -> String {
            "browser".into()
        }
    }
    let (m, _, _) = v6_library();
    let (_, _, r) = Journal::open(Box::new(Browser(m.clone()))).unwrap();
    assert!(!r.kept_files && r.kept.is_empty() && r.upgraded_from == Some(6), "{r:?}");
    let (m, _, _) = v6_library();
    let (_, _, r) = Journal::open(Box::new(m)).unwrap();
    assert!(r.kept_files);
}

/// A lens profile chosen by hand (#1049) is a value of `EmbeddedLens.source` that builds before format 17 can't read:
/// a library from one is upgraded (its files kept, so the older build refuses the new one as newer instead of
/// misreading it), and the chosen profile is there when the library is opened again.
#[test]
fn a_library_before_chosen_lens_profiles_is_upgraded() {
    use lightcraft_develop::{EmbeddedLens, LensSource};
    for older in [15, 16] {
        let (base, _, _) = legacy_parts();
        let m = MemStore::new();
        m.set(
            SNAPSHOT,
            format!("{{\"format\":\"lightcraft-catalog\",\"version\":{older},\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes(),
        );
        let (mut j, c, r) = Journal::open(Box::new(m.clone())).unwrap();
        assert_eq!(r.upgraded_from, Some(older), "v{older}");
        assert!(!r.kept.is_empty(), "v{older}: the files it was are kept");
        let id = c.photos().next().unwrap().id;
        j.append(&[Op::SetEmbeddedLens { id, lens: Some(Box::new(EmbeddedLens { source: LensSource::Chosen, ..Default::default() })) }]).unwrap();
        drop(j);
        let (_, c, _) = Journal::open(Box::new(m)).unwrap();
        assert_eq!(c.photo(id).unwrap().embedded_lens.as_ref().map(|l| l.source), Some(LensSource::Chosen), "v{older}");
    }
}

/// Given a library left at an older format because its upgrade could not be written, when a source fact is appended, then
/// it is refused below format 18 (an older build would drop it) and accepted at 18 (which records and replays it).
#[test]
fn source_facts_are_refused_only_below_format_18() {
    for (version, accepted) in [(17, false), (18, true)] {
        let (catalog, _, _) = legacy_parts();
        let id = catalog.photos().next().unwrap().id;
        let files = MemStore::new();
        files.set(SNAPSHOT, snap_at(version, &catalog, ""));
        let store = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
        let (mut journal, _, _) = Journal::open(Box::new(store)).unwrap();
        let fact = Op::SetSourceWb { id, wb: None, relative: None };
        assert_eq!(journal.append(&[fact]).is_ok(), accepted, "left at format {version}");
    }
}

/// Given a library left at format 21, when a smart album's text holds a film search token (`film:portra`, a constraint here
/// and plain text to a format-21 build), then the append is refused; a quoted phrase and an ordinary search are literal text
/// in both and save, whether the op sets an album's rules or adds a smart album inside a batch.
#[test]
fn film_search_tokens_wait_for_the_format_22_snapshot() {
    use crate::{Album, AlbumId, Filter};
    let (base, log, _) = legacy_parts();
    let files = MemStore::new();
    files.set(SNAPSHOT, snap_at(21, &base, ""));
    files.set(LOG, log.into_bytes());
    let blocked = Refusing { files: files.clone(), refuse: |name| name == SNAPSHOT };
    let (mut journal, _, _) = Journal::open(Box::new(blocked)).unwrap();
    let text = |t: &str| Filter { text: t.into(), ..Default::default() };
    for (search, accepted) in [
        ("film:portra", false),
        ("rating:3 filmlens:\"smc 50\"", false),
        ("filmstoc\u{212A}:portra", false),
        ("\"film:portra\"", true),
        ("portra 400", true),
    ] {
        let set = Op::SetAlbumRules { id: AlbumId(1), rules: Box::new(text(search)) };
        let add = Op::AddAlbum { album: Album { smart: Some(Box::new(text(search))), ..Album::new(AlbumId(2), "Film") } };
        for op in [set, Op::Batch { ops: vec![add] }] {
            assert_eq!(journal.append(&[op]).is_ok(), accepted, "{search:?}");
        }
    }
}

/// Issue #2690: a library from before deletion dates opens with its Recently Deleted as it was, with no
/// date made up for it, and keeps the dates of what is deleted from then on, in the log and the snapshot.
#[test]
fn a_library_from_before_deletion_dates_opens_undated_and_keeps_new_dates() {
    let (mut base, _, _) = legacy_parts();
    let ids: Vec<PhotoId> = base.photos().map(|p| p.id).collect();
    base.apply(Op::SetDeleted { id: ids[0], deleted: true, deleted_at: None }).unwrap();
    assert!(!base.to_snapshot().contains("deleted_at"), "what an older build wrote has no such field");
    let m = MemStore::new();
    m.set(SNAPSHOT, snap_at(34, &base, ""));
    m.set(LOG, format!("{}\n", encode_record(3, &Op::SetDeleted { id: ids[1], deleted: true, deleted_at: None })).into_bytes());

    let (mut j, mut c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.upgraded_from, Some(34));
    assert!(ids.iter().all(|id| c.photo(*id).is_some_and(|p| p.deleted && p.deleted_at.is_none())));

    let restore = Op::SetDeleted { id: ids[1], deleted: false, deleted_at: None };
    c.apply(restore.clone()).unwrap();
    let delete = c.delete_op(ids[1], "2026-03-01T10:00:00");
    c.apply(delete.clone()).unwrap();
    j.append(&[restore, delete]).unwrap();
    drop(j);
    let dates = |c: &Catalog| ids.iter().map(|id| c.photo(*id).unwrap().deleted_at.clone()).collect::<Vec<_>>();
    let written = vec![None, Some("2026-03-01T10:00:00".to_string())];
    let (mut j, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((r.replayed, dates(&c)), (2, written.clone()), "from the log");
    j.snapshot(&c).unwrap();
    drop(j);
    // the stored name, so that renaming the field can't silently drop the dates of saved libraries
    let stored = String::from_utf8(m.get(SNAPSHOT).unwrap()).unwrap();
    assert!(stored.contains(r#""deleted_at":"2026-03-01T10:00:00""#), "{stored}");
    let (_, c, r) = Journal::open(Box::new(m)).unwrap();
    assert_eq!((r.replayed, dates(&c)), (0, written), "from the snapshot");
}
