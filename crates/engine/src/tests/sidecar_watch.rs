//! Re-reading sidecars other apps change while the app runs (issue #3175): `library.sidecarScan`.

use std::path::Path;

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::xmp::{rating_sidecar, temp_dir, write_png};
use crate::Session;

/// A library of one photo `a.png` in a new folder, the preference as given, and the first scan done (it
/// only records what is there).
fn watched(tag: &str, on: bool) -> (Session, std::path::PathBuf, PhotoId) {
    let src = temp_dir(tag);
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"rereadChanged": on})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let r = scan(&mut s, 0.0);
    assert_eq!(r["updated"], json!([]), "{r}");
    (s, src, id)
}

fn scan(s: &mut Session, at: f64) -> Value {
    s.execute("library.sidecarScan", &json!({"at": at})).unwrap()
}

/// Give `path` a modification time of `secs` after the epoch (file systems stamp writes at their own
/// granularity; the scan compares what the file says).
fn stamp(path: &Path, secs: u64) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
}

fn rating(s: &Session, id: PhotoId) -> u8 {
    s.catalog.photo(id).unwrap().rating
}

/// Another app's change is read once, after it has held still for the settle time, as one undo step, and the
/// sidecar is not written back even with auto-write on.
#[test]
fn a_changed_sidecar_is_reread_once() {
    let (mut s, src, id) = watched("sw-changed", true);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let sidecar = src.join("a.xmp");
    let foreign = rating_sidecar(4);
    std::fs::write(&sidecar, &foreign).unwrap();
    stamp(&sidecar, 1_000);
    let undo = s.undo.len();

    let r = scan(&mut s, 10.0);
    assert_eq!((r["updated"].clone(), r["waiting"].clone()), (json!([]), json!(1)), "noticed, not yet read: {r}");
    assert_eq!(scan(&mut s, 12.5)["updated"], json!([]), "held for 2.5 s only");
    assert_eq!(rating(&s, id), 0);
    let r = scan(&mut s, 13.0);
    assert_eq!(r["updated"], json!([id.0]), "{r}");
    assert_eq!(rating(&s, id), 4);
    assert_eq!(s.undo.len(), undo + 1, "one step");
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), foreign, "not written back");
    for at in [14.0, 30.0] {
        let r = scan(&mut s, at);
        assert_eq!((r["updated"].clone(), r["waiting"].clone()), (json!([]), json!(0)), "{r}");
    }
    assert_eq!(s.undo.len(), undo + 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar copied in two steps (a partial file, then the complete one) is read once, when complete and
/// still; the partial one is never read.
#[test]
fn a_sidecar_written_in_two_steps_is_read_once_when_stable() {
    let (mut s, src, id) = watched("sw-two-steps", true);
    let sidecar = src.join("a.xmp");
    let full = rating_sidecar(5);
    std::fs::write(&sidecar, &full[..full.len() / 2]).unwrap();
    stamp(&sidecar, 1_000);
    assert_eq!(scan(&mut s, 10.0)["updated"], json!([]));
    // the second step lands 2 s later: the settle time starts over
    std::fs::write(&sidecar, &full).unwrap();
    stamp(&sidecar, 1_002);
    assert_eq!(scan(&mut s, 12.0)["updated"], json!([]));
    assert_eq!(scan(&mut s, 14.0)["updated"], json!([]), "2 s since the complete file");
    assert_eq!(rating(&s, id), 0, "the partial file was not read");
    let undo = s.undo.len();
    assert_eq!(scan(&mut s, 15.5)["updated"], json!([id.0]));
    assert_eq!(rating(&s, id), 5);
    assert_eq!(scan(&mut s, 30.0)["updated"], json!([]));
    assert_eq!(s.undo.len(), undo + 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// A temp file renamed over the sidecar looks like any other change of its (size, mtime).
#[test]
fn a_sidecar_renamed_into_place_is_read() {
    let (mut s, src, id) = watched("sw-rename", true);
    std::fs::write(src.join("a.xmp.tmp"), rating_sidecar(2)).unwrap();
    assert_eq!(scan(&mut s, 5.0)["updated"], json!([]), "a temp file is not a sidecar");
    std::fs::rename(src.join("a.xmp.tmp"), src.join("a.xmp")).unwrap();
    scan(&mut s, 10.0);
    assert_eq!(scan(&mut s, 13.0)["updated"], json!([id.0]));
    assert_eq!(rating(&s, id), 2);
    let _ = std::fs::remove_dir_all(&src);
}

/// LightCraft's own automatic writes are not read back.
#[test]
fn its_own_sidecar_writes_are_ignored() {
    let (mut s, src, id) = watched("sw-own", true);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
    assert!(src.join("a.xmp").is_file());
    let undo = s.undo.len();
    for at in [10.0, 20.0, 30.0] {
        let r = scan(&mut s, at);
        assert_eq!((r["updated"].clone(), r["unchanged"].clone(), r["waiting"].clone()), (json!([]), json!(0), json!(0)), "{r}");
    }
    assert_eq!(s.undo.len(), undo);
    // a later write by the other app is still noticed
    std::fs::write(src.join("a.xmp"), rating_sidecar(1)).unwrap();
    stamp(&src.join("a.xmp"), 5_000);
    scan(&mut s, 40.0);
    assert_eq!(scan(&mut s, 44.0)["updated"], json!([id.0]));
    assert_eq!(rating(&s, id), 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar that was only touched (its content gives the settings the photo has) is looked at but changes
/// nothing: no undo step.
#[test]
fn a_touched_sidecar_changes_nothing() {
    let (mut s, src, id) = watched("sw-touch", true);
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    scan(&mut s, 1.0);
    let undo = s.undo.len();
    stamp(&src.join("a.xmp"), 9_000);
    scan(&mut s, 10.0);
    let r = scan(&mut s, 14.0);
    assert_eq!((r["updated"].clone(), r["unchanged"].clone()), (json!([]), json!(1)), "{r}");
    assert_eq!(s.undo.len(), undo, "nothing committed");
    let _ = std::fs::remove_dir_all(&src);
}

/// With the preference off the scan does nothing and nothing is followed.
#[test]
fn nothing_is_watched_with_the_setting_off() {
    let (mut s, src, id) = watched("sw-off", false);
    assert!(s.sidecar_watch_folders().is_empty());
    std::fs::write(src.join("a.xmp"), rating_sidecar(4)).unwrap();
    let undo = s.undo.len();
    for at in [10.0, 20.0] {
        assert_eq!(scan(&mut s, at), json!({"updated": [], "unchanged": 0, "failed": [], "skipped": [], "waiting": 0}));
    }
    assert_eq!((rating(&s, id), s.undo.len()), (0, undo));
    // turning it on starts from what is there now: the old sidecar is not an "other app's change"
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    assert_eq!(s.sidecar_watch_folders(), vec![src.to_string_lossy().to_string()]);
    scan(&mut s, 30.0);
    assert_eq!(scan(&mut s, 40.0)["updated"], json!([]));
    assert_eq!(rating(&s, id), 0);
    let _ = std::fs::remove_dir_all(&src);
}

/// A photo whose own automatic write is still waiting is left alone (and said once); it is read when the
/// wait is over.
#[test]
fn a_photo_with_a_pending_write_is_skipped() {
    let (mut s, src, id) = watched("sw-pending", true);
    s.unsaved_sidecars.insert(id);
    std::fs::write(src.join("a.xmp"), rating_sidecar(4)).unwrap();
    stamp(&src.join("a.xmp"), 1_000);
    scan(&mut s, 10.0);
    let r = scan(&mut s, 14.0);
    assert_eq!((r["updated"].clone(), r["skipped"].clone()), (json!([]), json!([id.0])), "{r}");
    assert_eq!(rating(&s, id), 0, "neither side overwritten");
    let r = scan(&mut s, 18.0);
    assert_eq!((r["updated"].clone(), r["skipped"].clone()), (json!([]), json!([])), "said once: {r}");
    s.unsaved_sidecars.clear();
    assert_eq!(scan(&mut s, 22.0)["updated"], json!([id.0]));
    assert_eq!(rating(&s, id), 4);
    let _ = std::fs::remove_dir_all(&src);
}

/// The scan takes a listing from the caller (a worker thread) like `library.autoImportScan`.
#[test]
fn the_scan_takes_the_listing_from_the_caller() {
    let (mut s, src, id) = watched("sw-listing", true);
    let sidecar = src.join("a.xmp");
    std::fs::write(&sidecar, rating_sidecar(3)).unwrap();
    let listing = json!([[sidecar.to_string_lossy(), 100, 7_000_000]]);
    s.execute("library.sidecarScan", &json!({"listing": listing, "at": 10.0})).unwrap();
    let r = s.execute("library.sidecarScan", &json!({"listing": listing, "at": 14.0})).unwrap();
    assert_eq!(r["updated"], json!([id.0]), "{r}");
    assert_eq!(rating(&s, id), 3);
    let _ = std::fs::remove_dir_all(&src);
}

/// The preference is part of the XMP preferences (saved with the library); off by default.
#[test]
fn the_preference_is_an_xmp_preference() {
    let mut s = Session::new();
    assert_eq!(s.execute("library.xmpPreferences", &json!({})).unwrap()["rereadChanged"], json!(false));
    let r = s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    assert_eq!((r["rereadChanged"].clone(), r["autoWrite"].clone()), (json!(true), json!(false)));
    assert!(s.xmp.reread_changed);
}

/// Scans until nothing is waiting any more, as the app's ticks do, from `from` on.
fn settle(s: &mut Session, from: f64) -> Vec<Value> {
    (0..4).map(|i| scan(s, from + 4.0 * f64::from(i))).collect()
}

fn nothing_read(scans: &[Value]) -> bool {
    scans.iter().all(|r| r["updated"] == json!([]) && r["unchanged"] == json!(0) && r["failed"] == json!([]))
}

/// A photo with a sidecar that is older than its edit (auto-write off: the rating was never written).
fn edited_after_its_sidecar(tag: &str) -> (Session, std::path::PathBuf, PhotoId) {
    let (mut s, src, id) = watched(tag, true);
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
    assert!(src.join("a.xmp").is_file());
    (s, src, id)
}

/// Renaming a photo (and undoing it) moves its sidecar with it: that is LightCraft's own work, not another
/// app's change, so the older packet doesn't replace an edit that was never written.
#[test]
fn a_sidecar_moved_with_its_renamed_photo_is_not_read_back() {
    let (mut s, src, id) = edited_after_its_sidecar("sw-renamed");
    s.execute("photo.rename", &json!({"ids": [id.0], "template": "b"})).unwrap();
    assert!(src.join("b.xmp").is_file() && !src.join("a.xmp").exists());
    let scans = settle(&mut s, 10.0);
    assert!(nothing_read(&scans), "{scans:?}");
    assert_eq!(rating(&s, id), 3);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(src.join("a.xmp").is_file());
    let scans = settle(&mut s, 30.0);
    assert!(nothing_read(&scans), "undo: {scans:?}");
    assert_eq!(rating(&s, id), 3);
    let _ = std::fs::remove_dir_all(&src);
}

/// The same for a folder renamed on disk.
#[test]
fn a_sidecar_moved_with_its_renamed_folder_is_not_read_back() {
    let (mut s, src, id) = edited_after_its_sidecar("sw-folder");
    let to = src.with_file_name(format!("{}-renamed", src.file_name().unwrap().to_string_lossy()));
    let _ = std::fs::remove_dir_all(&to);
    s.execute("folder.rename", &json!({"path": src.to_string_lossy(), "name": to.file_name().unwrap().to_string_lossy()})).unwrap();
    assert!(to.join("a.xmp").is_file());
    let scans = settle(&mut s, 10.0);
    assert!(nothing_read(&scans), "{scans:?}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(src.join("a.xmp").is_file());
    let scans = settle(&mut s, 30.0);
    assert!(nothing_read(&scans), "undo: {scans:?}");
    assert_eq!(rating(&s, id), 3);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&to);
}

/// A photo imported while the watch runs has its sidecar read by the import; the scan doesn't read it again
/// over what was edited in the meantime.
#[test]
fn a_sidecar_the_import_read_is_not_read_again() {
    let src = temp_dir("sw-import");
    write_png(&src.join("a.png"), 1);
    std::fs::write(src.join("a.xmp"), rating_sidecar(2)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    scan(&mut s, 0.0);
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    assert_eq!(rating(&s, id), 2, "read by the import");
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 5})).unwrap();
    let scans = settle(&mut s, 10.0);
    assert!(nothing_read(&scans), "{scans:?}");
    assert_eq!(rating(&s, id), 5);
    let _ = std::fs::remove_dir_all(&src);
}

/// A listing taken before LightCraft's own write (a worker thread lists, the write lands, the old listing
/// arrives) must not make the next listing look like a new file: neither an empty one nor one that shows an
/// older version of the sidecar. The write is the only one, so nothing can re-record its fingerprint.
#[test]
fn an_old_listing_does_not_make_an_own_write_look_new() {
    let (mut s, src, id) = watched("sw-stale", true);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
    let sidecar = src.join("a.xmp");
    let scan_with = |s: &mut Session, listing: &Value, at: f64| s.execute("library.sidecarScan", &json!({"listing": listing, "at": at})).unwrap();
    // the old listings (made before the write): no sidecar, then an older one
    assert!(nothing_read(&[scan_with(&mut s, &json!([]), 1.0)]));
    assert!(nothing_read(&[scan_with(&mut s, &json!([[sidecar.to_string_lossy(), 10, 5_000_000]]), 2.0)]));
    // from then on the listings show what was written, through the settle time and beyond
    let md = std::fs::metadata(&sidecar).unwrap();
    let mtime = md.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64;
    let after = json!([[sidecar.to_string_lossy(), md.len(), mtime]]);
    let scans: Vec<Value> = [4.0, 8.0, 12.0, 16.0].iter().map(|at| scan_with(&mut s, &after, *at)).collect();
    assert!(nothing_read(&scans), "{scans:?}");
    assert_eq!(rating(&s, id), 3);
    let _ = std::fs::remove_dir_all(&src);
}

/// Turning the setting off and on again starts from what is there, even when no scan ran while it was off.
#[test]
fn turning_the_setting_off_and_on_starts_from_what_is_there() {
    let (mut s, src, id) = watched("sw-toggle", true);
    s.execute("library.xmpPreferences", &json!({"rereadChanged": false})).unwrap();
    std::fs::write(src.join("a.xmp"), rating_sidecar(4)).unwrap();
    stamp(&src.join("a.xmp"), 1_000);
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    let scans = settle(&mut s, 10.0);
    assert!(nothing_read(&scans), "{scans:?}");
    assert_eq!(rating(&s, id), 0);
    let _ = std::fs::remove_dir_all(&src);
}

/// A folder that goes away for longer than the listings are held (a share that drops out) and comes back with
/// the same sidecar has nothing new; a different one still settles and is read.
#[test]
fn a_folder_that_was_away_and_returns_unchanged_is_not_news() {
    let (mut s, src, id) = edited_after_its_sidecar("sw-outage");
    let sidecar = src.join("a.xmp");
    let listing = |s: &Path| {
        let md = std::fs::metadata(s).unwrap();
        let mtime = md.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64;
        json!([[s.to_string_lossy(), md.len(), mtime]])
    };
    let scan_with = |s: &mut Session, listing: &Value, at: f64| s.execute("library.sidecarScan", &json!({"listing": listing, "at": at})).unwrap();
    let back = listing(&sidecar);
    let scans: Vec<Value> = [10.0, 20.0, 30.0].iter().map(|at| scan_with(&mut s, &json!([]), *at)).collect();
    assert!(nothing_read(&scans), "{scans:?}");
    let scans: Vec<Value> = [40.0, 44.0, 48.0].iter().map(|at| scan_with(&mut s, &back, *at)).collect();
    assert!(nothing_read(&scans), "{scans:?}");
    assert_eq!(rating(&s, id), 3, "the unwritten edit is kept");
    // another app's change after the outage is read
    std::fs::write(&sidecar, rating_sidecar(5)).unwrap();
    stamp(&sidecar, 7_000);
    let changed = listing(&sidecar);
    scan_with(&mut s, &changed, 60.0);
    assert_eq!(scan_with(&mut s, &changed, 64.0)["updated"], json!([id.0]));
    assert_eq!(rating(&s, id), 5);
    let _ = std::fs::remove_dir_all(&src);
}

/// A read that fails (here a file that can't be opened for a moment) is not "dealt with": the same (size, mtime)
/// is tried again later, and once readable it is read.
#[cfg(unix)]
#[test]
fn a_failed_read_is_tried_again() {
    let (mut s, src, id) = watched("sw-retry", true);
    let sidecar = src.join("a.xmp");
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(&sidecar, rating_sidecar(4)).unwrap();
    stamp(&sidecar, 1_000);
    std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o000)).unwrap();
    scan(&mut s, 10.0);
    let r = scan(&mut s, 14.0);
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
    // readable now, with the fingerprint it had
    std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut updated = false;
    for at in [15.0, 30.0, 60.0, 120.0] {
        updated |= scan(&mut s, at)["updated"] == json!([id.0]);
    }
    assert!(updated, "never read");
    assert_eq!(rating(&s, id), 4);
    let _ = std::fs::remove_dir_all(&src);
}

/// Photos whose own write is waiting use none of the per-scan limit: a changed sidecar after many of them is read.
#[test]
fn held_photos_do_not_use_up_the_scan_limit() {
    let src = temp_dir("sw-limit");
    for i in 0..66 {
        write_png(&src.join(format!("p{i:02}.png")), i as u8 + 1);
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    scan(&mut s, 0.0);
    let mut ids: Vec<(String, PhotoId)> = s.catalog.photos().map(|p| (p.file_name.clone(), p.id)).collect();
    ids.sort();
    assert_eq!(ids.len(), 66);
    for (name, id) in &ids {
        let sidecar = src.join(name).with_extension("xmp");
        std::fs::write(&sidecar, rating_sidecar(4)).unwrap();
        stamp(&sidecar, 1_000);
        if name < &ids[64].0 {
            s.unsaved_sidecars.insert(*id);
        }
    }
    scan(&mut s, 10.0);
    let r = scan(&mut s, 14.0);
    assert_eq!(r["skipped"].as_array().map(Vec::len), Some(64), "said once: {r}");
    assert_eq!(r["updated"], json!([ids[64].1.0, ids[65].1.0]), "{r}");
    assert_eq!(scan(&mut s, 18.0)["skipped"], json!([]));
    let _ = std::fs::remove_dir_all(&src);
}

/// A raw `a.CR3` and a `a.JPG` of one folder: the raw owns `a.xmp`, the JPEG reads `a.JPG.xmp`.
fn raw_and_jpeg(tag: &str) -> (Session, std::path::PathBuf, PhotoId, PhotoId) {
    use lightcraft_catalog::{Op, Photo, Source};
    let src = temp_dir(tag);
    let mut s = Session::new().with_fs();
    let mut ids = Vec::new();
    for (name, raw) in [("a.CR3", true), ("a.JPG", false)] {
        std::fs::write(src.join(name), b"").unwrap();
        let id = s.catalog.alloc_photo_id();
        let path = src.join(name).to_string_lossy().to_string();
        let mut p = Photo::new(id, Source::File { path }, name, "X", 6, 4, "2026-01-01");
        if raw {
            p.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id);
    }
    // the JPEG has a packet of its own
    std::fs::write(src.join("a.JPG.xmp"), rating_sidecar(2)).unwrap();
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    scan(&mut s, 0.0);
    (s, src, ids[0], ids[1])
}

/// A change to the sidecar the raw owns goes to the raw only: the JPEG would read its own, older packet.
#[test]
fn a_changed_stem_sidecar_is_read_by_its_owner_only() {
    let (mut s, src, raw, jpeg) = raw_and_jpeg("sw-owner");
    std::fs::write(src.join("a.xmp"), rating_sidecar(4)).unwrap();
    stamp(&src.join("a.xmp"), 1_000);
    scan(&mut s, 10.0);
    let r = scan(&mut s, 14.0);
    assert_eq!((r["updated"].clone(), r["failed"].clone()), (json!([raw.0]), json!([])), "{r}");
    assert_eq!((rating(&s, raw), rating(&s, jpeg)), (4, 0));
    let _ = std::fs::remove_dir_all(&src);
}

/// Importing `a.JPG` beside the raw that owns `a.xmp` does not make that sidecar LightCraft's own.
#[test]
fn placing_a_photo_does_not_acknowledge_a_sidecar_its_sibling_owns() {
    let (mut s, src, raw, jpeg) = raw_and_jpeg("sw-sibling");
    std::fs::write(src.join("a.xmp"), rating_sidecar(4)).unwrap();
    stamp(&src.join("a.xmp"), 1_000);
    s.note_own_sidecars_of_photos(&[jpeg.0]);
    scan(&mut s, 10.0);
    assert_eq!(scan(&mut s, 14.0)["updated"], json!([raw.0]));
    assert_eq!(rating(&s, raw), 4);
    let _ = std::fs::remove_dir_all(&src);
}

/// Opening another library starts the watch over: the sidecars of the last one's folders are not the new one's.
#[test]
fn opening_a_library_starts_the_watch_over() {
    let a = temp_dir("sw-lib-a");
    write_png(&a.join("a.png"), 1);
    let b = temp_dir("sw-lib-b");
    write_png(&b.join("b.png"), 1);
    let lib_a = temp_dir("sw-lib-a-data");
    let lib_b = temp_dir("sw-lib-b-data");
    let mut s = Session::new().with_fs();
    s.open_library(&lib_b, false).unwrap();
    s.close_library().unwrap();
    std::fs::write(lib_b.join("prefs.json"), r#"{"xmp": {"rereadChanged": true}}"#).unwrap();
    s.open_library(&lib_a, false).unwrap();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    scan(&mut s, 0.0);
    s.open_library(&lib_b, false).unwrap();
    assert!(s.xmp.reread_changed);
    s.execute("library.import", &json!({"paths": [b.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    std::fs::write(b.join("b.xmp"), rating_sidecar(4)).unwrap();
    stamp(&b.join("b.xmp"), 1_000);
    let scans = settle(&mut s, 10.0);
    assert!(nothing_read(&scans), "{scans:?}");
    assert_eq!(rating(&s, id), 0);
    for d in [a, b, lib_a, lib_b] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A rename that stops half way leaves the sidecars of the files that did move at their new paths: LightCraft's
/// own work, not another app's change.
#[test]
fn the_sidecars_of_a_partly_failed_rename_are_not_read_back() {
    use crate::rename::{MoveFs, RealFs};
    /// Real files, but renames of the named files fail.
    struct Failing(&'static [&'static str]);
    impl MoveFs for Failing {
        fn exists(&self, p: &Path) -> bool {
            RealFs.exists(p)
        }
        fn is_file(&self, p: &Path) -> bool {
            RealFs.is_file(p)
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            RealFs.same_file(a, b)
        }
        fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            if a.file_name().is_some_and(|n| self.0.iter().any(|f| n == *f)) {
                return Err(std::io::Error::other("injected failure"));
            }
            RealFs.rename_no_replace(a, b)
        }
        fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.respell(a, b)
        }
        fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.copy_no_replace(a, b)
        }
        fn remove_file(&self, p: &Path) -> std::io::Result<()> {
            RealFs.remove_file(p)
        }
        fn stem_sibling(&self, p: &Path) -> Option<String> {
            RealFs.stem_sibling(p)
        }
    }
    let (mut s, src, id) = edited_after_its_sidecar("sw-partly");
    write_png(&src.join("b.png"), 2);
    s.execute("library.import", &json!({"paths": [src.join("b.png").to_string_lossy()]})).unwrap();
    let other = s.catalog.photos().map(|p| p.id).find(|i| *i != id).unwrap();
    scan(&mut s, 1.0);
    // b can't be renamed, and a can't be moved back
    let plans = s.plan_rename_with(&RealFs, &[id, other], "Trip-{seq}", 1);
    let e = s.apply_rename_with(&Failing(&["b.png", "Trip-1.png"]), &plans).unwrap_err();
    assert!(src.join("Trip-1.xmp").is_file() && !src.join("a.xmp").exists(), "{e}");
    let scans = settle(&mut s, 10.0);
    assert!(nothing_read(&scans), "{scans:?}");
    assert_eq!(rating(&s, id), 3);
    let _ = std::fs::remove_dir_all(&src);
}

/// A library saved before the preference existed opens with it off (every field of the XMP preferences
/// has a default), and keeps what it did save.
#[test]
fn a_library_saved_before_the_preference_opens_with_it_off() {
    let lib = temp_dir("sw-old-prefs");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.close_library().unwrap();
    }
    std::fs::write(lib.join("prefs.json"), r#"{"xmp": {"autoWrite": true, "naming": "full"}}"#).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.take_library_warnings().is_empty());
    assert!(!s.xmp.reread_changed, "off for a library that never had the setting");
    assert!(s.xmp.auto_write, "what the library did save is kept");
    assert_eq!(s.execute("library.xmpPreferences", &json!({})).unwrap()["rereadChanged"], json!(false));
    drop(s);
    // a prefs.json without an xmp section at all
    std::fs::write(lib.join("prefs.json"), "{}").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.xmp, crate::sidecar::XmpPrefs::default());
    // and the setting round-trips once it is on
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.xmp.reread_changed);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A listing under an earlier watch must be recognisable: the generation changes whenever the watch starts over
/// (the preference toggled, a library opened), not when nothing is reset. (The UI keeps it with the library
/// generation when it admits a scan and drops the completion if it changed; that callback runs on a worker
/// thread's completion and is not driven here.)
#[test]
fn the_watch_generation_changes_when_the_watch_starts_over() {
    let (mut s, src, _) = watched("sw-gen", true);
    let g = s.sidecar_watch_generation();
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    assert_eq!(s.sidecar_watch_generation(), g, "nothing was reset");
    s.execute("library.xmpPreferences", &json!({"rereadChanged": false})).unwrap();
    let off = s.sidecar_watch_generation();
    assert_ne!(off, g);
    s.execute("library.xmpPreferences", &json!({"rereadChanged": true})).unwrap();
    assert_ne!(s.sidecar_watch_generation(), off);
    let on = s.sidecar_watch_generation();
    let lib = temp_dir("sw-gen-lib");
    s.open_library(&lib, false).unwrap();
    assert_ne!(s.sidecar_watch_generation(), on);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A call refused for another field changes nothing, the watch included: it starts over only when the
/// preference is actually committed.
#[test]
fn a_refused_preferences_call_leaves_the_watch_alone() {
    let (mut s, src, _) = watched("sw-refused", true);
    let g = s.sidecar_watch_generation();
    assert!(s.execute("library.xmpPreferences", &json!({"rereadChanged": false, "naming": "sideways"})).is_err());
    assert!(s.xmp.reread_changed, "the preference is as it was");
    assert_eq!(s.sidecar_watch_generation(), g, "the watch was not reset");
    let _ = std::fs::remove_dir_all(&src);
}

/// A path-scoped repair retry applies only the repairs that touch its paths: the target of another, still waiting
/// repair holds a file of another app, not LightCraft's own, so that file is still read when it changes.
#[test]
fn an_unapplied_repair_target_is_not_marked_as_our_own() {
    use crate::rename::{RealFs, SidecarMove};
    let (mut s, src, _) = watched("sw-unapplied", true);
    write_png(&src.join("b.png"), 2);
    s.execute("library.import", &json!({"paths": [src.join("b.png").to_string_lossy()]})).unwrap();
    let other = s.catalog.photos().map(|p| p.id).find(|i| s.catalog.photo(*i).unwrap().file_name.starts_with('b')).unwrap();
    scan(&mut s, 1.0);
    std::fs::write(src.join("b.xmp"), rating_sidecar(4)).unwrap();
    stamp(&src.join("b.xmp"), 1_000);
    s.pending_sidecar_repairs.push(SidecarMove::planned(src.join("gone.xmp"), src.join("b.xmp")));
    s.repair_sidecars_for_paths(&[src.join("a.xmp")], &RealFs).unwrap();
    assert_eq!(s.pending_sidecar_repairs.len(), 1, "not applied");
    let scans = settle(&mut s, 10.0);
    assert!(scans.iter().any(|r| r["updated"] == json!([other.0])), "{scans:?}");
    assert_eq!(rating(&s, other), 4);
    let _ = std::fs::remove_dir_all(&src);
}

/// An unhandled version that was first seen, vanished from the listings and comes back has not been seen to hold
/// still since: settling starts again at its return.
#[test]
fn a_changed_sidecar_that_returns_after_an_outage_settles_again() {
    let (mut s, src, id) = edited_after_its_sidecar("sw-return");
    let sidecar = src.join("a.xmp");
    std::fs::write(&sidecar, rating_sidecar(5)).unwrap();
    stamp(&sidecar, 7_000);
    let md = std::fs::metadata(&sidecar).unwrap();
    let mtime = md.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64;
    let listing = json!([[sidecar.to_string_lossy(), md.len(), mtime]]);
    let scan_with = |s: &mut Session, l: &Value, at: f64| s.execute("library.sidecarScan", &json!({"listing": l, "at": at})).unwrap();
    assert_eq!(scan_with(&mut s, &listing, 1.0)["waiting"], json!(1));
    for at in [2.0, 10.0] {
        scan_with(&mut s, &json!([]), at);
    }
    let r = scan_with(&mut s, &listing, 19.0);
    assert_eq!((r["updated"].clone(), r["waiting"].clone()), (json!([]), json!(1)), "{r}");
    assert_eq!(rating(&s, id), 3);
    assert_eq!(scan_with(&mut s, &listing, 22.0)["updated"], json!([id.0]));
    assert_eq!(rating(&s, id), 5);
    let _ = std::fs::remove_dir_all(&src);
}

/// A scan planned and read, not committed yet: what the app has while its worker reads the photos' files.
fn read_ahead(s: &mut Session, at: f64) -> (crate::sidecar::watch::SidecarScan, Vec<crate::cmd::xmp::ReadFiles>) {
    let listing = crate::sidecar::watch::list_sidecars(&s.sidecar_watch_folders());
    let scan = s.plan_sidecar_scan(&listing, at).unwrap();
    let files = scan.read_files(crate::cmd::xmp::read_probe(s).as_ref());
    (scan, files)
}

/// The app reads the photos' files on a worker. A photo edited meanwhile keeps the edit, and its sidecar is not dealt
/// with: it is read again later.
#[test]
fn an_edit_made_while_the_files_are_read_is_kept() {
    let (mut s, src, id) = watched("sw-edited-meanwhile", true);
    std::fs::write(src.join("a.xmp"), rating_sidecar(4)).unwrap();
    scan(&mut s, 10.0);
    let (planned, files) = read_ahead(&mut s, 14.0);
    assert!(!planned.is_empty());
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 2})).unwrap();
    let r = s.execute_fn("library.sidecarScan", |s| s.finish_sidecar_scan(planned, files)).unwrap();
    assert_eq!((r["updated"].clone(), r["failed"].as_array().map(Vec::len)), (json!([]), Some(1)), "{r}");
    assert_eq!(rating(&s, id), 2, "the edit stays");
    assert_eq!(scan(&mut s, 60.0)["updated"], json!([id.0]), "the sidecar still counts as changed");
    let _ = std::fs::remove_dir_all(&src);
}

/// A scan the app drops (an import started while the files were read) has dealt with nothing: the next one finds the
/// sidecar again.
#[test]
fn a_dropped_scan_is_found_again() {
    let (mut s, src, id) = watched("sw-dropped", true);
    std::fs::write(src.join("a.xmp"), rating_sidecar(4)).unwrap();
    scan(&mut s, 10.0);
    let (planned, files) = read_ahead(&mut s, 14.0);
    assert!(!planned.is_empty());
    drop((planned, files));
    assert_eq!(rating(&s, id), 0);
    assert_eq!(scan(&mut s, 17.0)["updated"], json!([id.0]));
    assert_eq!(rating(&s, id), 4);
    let _ = std::fs::remove_dir_all(&src);
}
