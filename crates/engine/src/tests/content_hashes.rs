//! Upgrading photos catalogued by their older content hash to SHA-256 (`library.upgradeContentHashes`,
//! `contentHashes.pump`; issue #5232): a SHA-256 only for the content on record, what the photo has renamed and not
//! made again, files that are not there left as they are, an upgrade cut short picked up again, batches committed
//! without undo steps, and the activity row. Temp dirs only.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::import_move::write_png;
use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-sha256-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A library of `n` photos imported from files in `dir`, as an older version catalogued them: known by the older
/// hash of their files, and no SHA-256.
fn older_library(dir: &Path, n: u8) -> Session {
    for i in 0..n {
        write_png(&dir.join(format!("{i:03}.png")), i);
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    make_older(&mut s);
    s
}

/// Put every photo back on the older hash of its file.
pub(super) fn make_older(s: &mut Session) {
    // (a virtual copy has its original's file)
    let older = |p: &Photo| {
        let Source::File { path } = &p.source else { return None };
        let hash = lightcraft_preview::hash_bytes(&std::fs::read(path).ok()?).to_string();
        Some(Op::SetHashes { id: p.id, content_hash: Some(hash), sha256: None })
    };
    let ops: Vec<Op> = s.catalog.photos().filter_map(|p| older(p)).collect();
    s.apply_digests(ops);
}

fn at(s: &Session, path: &Path) -> PhotoId {
    let path = path.to_string_lossy();
    s.catalog.photos().find(|p| p.copy_of.is_none() && matches!(&p.source, Source::File { path: q } if *q == path)).map(|p| p.id).unwrap()
}

/// What photo `id` is known by: (older hash, SHA-256).
fn known(s: &Session, id: PhotoId) -> (Option<String>, Option<String>) {
    let p = s.catalog.photo(id).unwrap();
    (p.content_hash.clone(), p.sha256.clone())
}

fn sha256_of(path: &Path) -> Option<String> {
    Some(lightcraft_preview::content_id(&std::fs::read(path).unwrap(), false).sha256)
}

fn run(s: &mut Session) -> Value {
    s.execute("library.upgradeContentHashes", &json!({"wait": true})).unwrap()
}

fn counts(r: &Value) -> (Option<u64>, Option<u64>, usize, Option<u64>) {
    (r["upgraded"].as_u64(), r["alreadyDone"].as_u64(), r["skipped"].as_array().map_or(0, Vec::len), r["remaining"].as_u64())
}

fn reasons(r: &Value) -> Vec<(u64, String)> {
    let mut v: Vec<(u64, String)> =
        r["skipped"].as_array().unwrap().iter().map(|e| (e["id"].as_u64().unwrap(), e["reason"].as_str().unwrap().to_string())).collect();
    v.sort();
    v
}

/// Given a library catalogued on the older hash, with a virtual copy, when it is upgraded, then every photo is known
/// by the SHA-256 of its file alone and named after it, nothing is left to undo or to do, and files that come in are
/// no longer read for their older hash.
#[test]
fn photos_are_upgraded_to_the_sha256_of_their_files() {
    let dir = temp_dir("fill");
    let mut s = older_library(&dir, 3);
    let first = at(&s, &dir.join("000.png"));
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [first.0]})).unwrap()["ids"][0].as_u64().unwrap());
    make_older(&mut s);
    let steps = s.undo.len();
    assert_eq!(s.execute("library.info", &json!({})).unwrap()["onOlderContentHash"], 4);
    assert!(s.older_hash_wanted(), "files that come in are matched with these photos by the older hash");

    let r = run(&mut s);
    assert_eq!(counts(&r), (Some(4), Some(0), 0, Some(0)), "{r}");
    for i in 0..3 {
        let file = dir.join(format!("{i:03}.png"));
        let id = at(&s, &file);
        assert_eq!(known(&s, id), (None, sha256_of(&file)));
        assert_eq!(Some(crate::media::content_key(s.catalog.photo(id).unwrap())), sha256_of(&file));
    }
    assert_eq!(known(&s, copy), known(&s, first));
    assert_eq!(s.undo.len(), steps, "bookkeeping: no undo step");
    assert_eq!(s.execute("library.info", &json!({})).unwrap()["onOlderContentHash"], 0);
    assert!(!s.older_hash_wanted());
    // the library is on SHA-256: a file read for an import has no older hash taken, and its photo none on record
    write_png(&dir.join("more").join("new.png"), 9);
    let new = dir.join("more").join("new.png").to_string_lossy().to_string();
    let probed = crate::import::probe_paths(&s, std::slice::from_ref(&new)).pop().unwrap().unwrap();
    assert_eq!((probed.content_hash, probed.sha256), (None, sha256_of(&dir.join("more").join("new.png"))));
    let r = s.execute("library.import", &json!({"paths": [new]})).unwrap();
    assert_eq!(known(&s, PhotoId(r["imported"][0].as_u64().unwrap())), (None, sha256_of(&dir.join("more").join("new.png"))));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(counts(&run(&mut s)), (Some(0), Some(4), 0, Some(0)), "nothing left");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a DNG converted from a raw while the library was on the older hash, so the raw is on record by that hash,
/// when the library is upgraded, then the record still says the DNG came from the raw, and files that come in are
/// still read for the older hash so that the raw is recognised.
#[test]
fn an_upgrade_keeps_the_record_of_the_raw_a_dng_was_converted_from() {
    let dir = temp_dir("dng-origin");
    let mut s = older_library(&dir, 1);
    let id = at(&s, &dir.join("000.png"));
    let raw = lightcraft_preview::hash_bytes(b"the raw that was converted").to_string();
    let output = known(&s, id).0.unwrap();
    s.catalog.apply(Op::SetDngOrigin { id, origin: Some(Box::new((raw.clone(), output))) }).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().imported_raw_hash(), Some(raw.as_str()));

    assert_eq!(counts(&run(&mut s)), (Some(1), Some(0), 0, Some(0)));
    assert_eq!(s.catalog.photo(id).unwrap().imported_raw_hash(), Some(raw.as_str()));
    assert!(s.older_hash_wanted(), "the raw is known by nothing else");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given photos whose files were edited since they were catalogued (one to another size, one to the same size), when
/// the library is upgraded, then they stay as they are and are said to have changed, a later run does not read them
/// again unless asked for by name, and Reload from Disk gives them the new content, known by its SHA-256.
#[test]
fn a_file_that_is_not_the_content_on_record_is_not_upgraded() {
    let dir = temp_dir("changed");
    let mut s = older_library(&dir, 3);
    let (resized, rewritten, kept) = (dir.join("000.png"), dir.join("001.png"), dir.join("002.png"));
    std::fs::write(&resized, b"another file altogether").unwrap();
    let mut bytes = std::fs::read(&rewritten).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&rewritten, &bytes).unwrap();
    let (a, b) = (at(&s, &resized), at(&s, &rewritten));
    let was = (known(&s, a), known(&s, b));

    let r = run(&mut s);
    assert_eq!(counts(&r), (Some(1), Some(0), 2, Some(2)), "{r}");
    let mut changed = vec![(a.0, "changed".to_string()), (b.0, "changed".to_string())];
    changed.sort();
    assert_eq!(reasons(&r), changed);
    assert_eq!(known(&s, at(&s, &kept)), (None, sha256_of(&kept)));
    assert_eq!((known(&s, a), known(&s, b)), was, "what is on record stays");
    let again = s.execute("contentHashes.pump", &json!({})).unwrap();
    assert_eq!(again["active"], false, "not read again by itself");
    assert_eq!(reasons(&run(&mut s)), changed, "and still told");
    // asked for by name, it is read again; Reload takes the content the file has now
    let r = s.execute("library.upgradeContentHashes", &json!({"wait": true, "ids": [b.0]})).unwrap();
    assert_eq!((counts(&r).0, reasons(&r)), (Some(0), vec![(b.0, "changed".to_string())]), "{r}");
    s.execute("photo.reload", &json!({"ids": [b.0]})).unwrap();
    assert_eq!(known(&s, b), (None, sha256_of(&rewritten)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given photos whose files can't be read now (gone, on a disk that isn't connected), a photo only browsed in Local
/// and one with nothing on record, when the library is upgraded, then it ends without an error, says why each stays,
/// never gives one a SHA-256 it did not read, makes nothing where the disk would be, and upgrades a file that is back.
#[test]
fn photos_whose_files_are_not_there_stay_on_the_older_hash() {
    let dir = temp_dir("skip");
    let mut s = older_library(&dir, 2);
    let (gone, there) = (dir.join("000.png"), dir.join("001.png"));
    std::fs::remove_file(&gone).unwrap();
    // (a disk that isn't connected: a place under the systems' mount folders that does not exist)
    let disk =
        if cfg!(windows) { format!("Q:\\lc-sha256-{}", std::process::id()) } else { format!("/Volumes/lc-sha256-absent-{}", std::process::id()) };
    let mut add = |source: Source, name: &str, hash: Option<&str>, local: bool| {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, source, name, "JPEG", 6, 4, "2026-01-01");
        (p.content_hash, p.local, p.file_size) = (hash.map(str::to_string), local, 8);
        s.apply_digests(vec![Op::AddPhoto { photo: Box::new(p) }]);
        id
    };
    let away = add(Source::File { path: format!("{disk}/pics/a.jpg") }, "a.jpg", Some("h1"), false);
    std::fs::create_dir_all(dir.join("browsed")).unwrap();
    std::fs::copy(&there, dir.join("browsed/b.png")).unwrap();
    let browsed = add(Source::File { path: dir.join("browsed/b.png").to_string_lossy().into() }, "b.png", Some("h2"), true);
    std::fs::copy(&there, dir.join("unhashed.png")).unwrap();
    let unhashed = add(Source::File { path: dir.join("unhashed.png").to_string_lossy().into() }, "unhashed.png", None, false);
    let gone_id = at(&s, &gone);

    let r = run(&mut s);
    assert_eq!(counts(&r), (Some(1), Some(0), 2, Some(2)), "{r}");
    let mut why = vec![(gone_id.0, "missing".to_string()), (away.0, "offline".to_string())];
    why.sort();
    assert_eq!(reasons(&r), why);
    assert_eq!(r["cancelled"], false, "{r}");
    assert_eq!(known(&s, at(&s, &there)), (None, sha256_of(&there)));
    for id in [gone_id, away, browsed, unhashed] {
        assert_eq!(known(&s, id).1, None);
    }
    assert!(s.older_hash_wanted(), "files that come in are still matched with the photos left");
    assert!(!Path::new(&disk).exists(), "nothing is made where the disk would be");
    // the file that was gone is back: it is upgraded the next time
    write_png(&gone, 0);
    let r = run(&mut s);
    assert_eq!((counts(&r), reasons(&r)), ((Some(1), Some(1), 1, Some(1)), vec![(away.0, "offline".to_string())]), "{r}");
    assert_eq!(known(&s, gone_id), (None, sha256_of(&gone)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a library with photos left, when the app's pump runs, then the job starts by itself with a row in the
/// activity stack (n of N files, cancellable) and reads nothing while paused; cancelled, the row goes away and what
/// was not read is upgraded by the next run.
#[test]
fn the_job_starts_by_itself_pauses_cancels_and_goes_on_later() {
    let dir = temp_dir("row");
    let mut s = older_library(&dir, 30);
    let v = s.execute("contentHashes.pump", &json!({"pace": "pause"})).unwrap();
    assert_eq!(v["active"], true, "{v}");
    let rows = s.activity.list();
    let row = rows.iter().find(|t| t.kind == "contentHashes").expect("an activity row");
    assert_eq!((row.total, row.cancellable), (30, true));
    let r = s.execute("library.upgradeContentHashes", &json!({})).unwrap();
    assert_eq!((r["running"].as_bool(), r["remaining"].as_u64()), (Some(true), Some(30)), "already running: nothing new starts");
    std::thread::sleep(Duration::from_millis(200));
    let v = s.execute("contentHashes.pump", &json!({"pace": "pause"})).unwrap();
    assert_eq!(v["running"]["done"], 0, "paused: nothing read");
    s.activity.cancel(row.id).unwrap();
    let v = s.execute("contentHashes.pump", &json!({"pace": "pause"})).unwrap();
    assert_eq!((v["active"].as_bool(), v["last"]["cancelled"].as_bool()), (Some(false), Some(true)), "{v}");
    assert!(s.activity.list().iter().all(|t| t.kind != "contentHashes"), "the row is gone");
    assert!(s.catalog.photos().all(|p| p.sha256.is_none()));
    // stopped for this opening of the library: the pump does not start it again
    assert_eq!(s.execute("contentHashes.pump", &json!({})).unwrap()["active"], false);

    // asked for, it goes on from the photos left, at the app's pace (one file at a time while the user is around)
    assert_eq!(s.execute("library.upgradeContentHashes", &json!({})).unwrap()["running"], true);
    let started = Instant::now();
    let mut pace = "light";
    while s.execute("contentHashes.pump", &json!({"pace": pace})).unwrap()["active"] == true {
        assert!(started.elapsed() < Duration::from_secs(30), "the job never ended");
        std::thread::sleep(Duration::from_millis(5));
        pace = "normal";
    }
    assert!(s.catalog.photos().all(|p| p.sha256.is_some() && p.content_hash.is_none()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library on disk of `n` photos on the older hash, each with a Smart Preview (a stand-in file under its name)
/// and a cached thumbnail. Returns the photos with what their Smart Preview holds.
fn library_with_products(dir: &Path, n: u8) -> (Session, Vec<(PhotoId, Vec<u8>)>) {
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("library"), false).unwrap();
    for i in 0..n {
        write_png(&dir.join(format!("pics/{i:03}.png")), i);
    }
    s.execute("library.import", &json!({"paths": [dir.join("pics").to_string_lossy()]})).unwrap();
    s.execute_fn("test.older", |s| {
        make_older(s);
        Ok(Value::Null)
    })
    .unwrap();
    let smart = s.media.smart_dir.clone().expect("a library on disk has a Smart Previews folder");
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    let mut made = Vec::new();
    for id in ids {
        let p = s.catalog.photo(id).unwrap().clone();
        let path = crate::smart::sharded_file_path(&smart, &p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let holds = format!("the Smart Preview of {}", p.file_name).into_bytes();
        std::fs::write(&path, &holds).unwrap();
        let (cache, key) = s.thumb_job(id, 256).unwrap().cache.unwrap();
        cache.put(key, std::sync::Arc::new(lightcraft_raster::Rgba8::new(8, 8)));
        made.push((id, holds));
    }
    (s, made)
}

fn smart_preview(s: &Session, id: PhotoId) -> Option<Vec<u8>> {
    let dir = s.media.smart_dir.clone()?;
    std::fs::read(crate::smart::file_path(&dir, s.catalog.photo(id)?)).ok()
}

fn smart_previews_on_disk(s: &Session) -> usize {
    fn count(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |d| {
            d.flatten()
                .map(|e| if e.path().is_dir() { count(&e.path()) } else { usize::from(e.path().extension().is_some_and(|x| x == "lcsp")) })
                .sum()
        })
    }
    s.media.smart_dir.as_deref().map_or(0, count)
}

/// Given a library on disk whose photos have cached thumbnails, when it is upgraded, then each photo's thumbnail is
/// found in the disk cache under the key the photo asks for now.
///
/// A thumbnail's key also holds the camera profiles and lens database this process has loaded
/// (`camera_profiles::cache_key`), which other tests change while this one runs; a pass during which that changed
/// says nothing about the upgrade, and is made again.
#[test]
fn an_upgrade_renames_the_thumbnails_a_photo_has() {
    for pass in 0..20 {
        let dir = temp_dir(&format!("thumbs{pass}"));
        let loaded = crate::camera_profiles::cache_key();
        let (mut s, made) = library_with_products(&dir, 6);
        run(&mut s);
        let found = made.iter().all(|(id, _)| {
            let (cache, key) = s.thumb_job(*id, 256).unwrap().cache.unwrap();
            known(&s, *id).0.is_none() && cache.disk().is_some_and(|d| d.get(key).is_some())
        });
        let steady = crate::camera_profiles::cache_key() == loaded;
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        if steady {
            assert!(found, "every upgraded photo's thumbnail is in the disk cache under its key");
            return;
        }
    }
    panic!("what the process has loaded changed during every pass");
}

/// Given a library on disk whose photos have Smart Previews and cached thumbnails, when it is upgraded, then each
/// photo's Smart Preview is the file it was (found under the photo's new name, the old name gone) and no
/// thumbnail is rendered; the journal grows by a few writes, not some per photo; and
/// opened again, the library is upgraded, with nothing left to do.
#[test]
fn an_upgrade_renames_what_a_photo_has_and_makes_nothing_again() {
    let dir = temp_dir("disk");
    let (mut s, made) = library_with_products(&dir, 20);
    std::fs::write(dir.join("pics").join("007.png"), b"edited since").unwrap();
    let changed = at(&s, &dir.join("pics").join("007.png"));
    let written = |s: &Session| s.library.as_ref().unwrap().journal().seq();
    let (before, files) = (written(&s), smart_previews_on_disk(&s));
    let r = run(&mut s);
    assert_eq!(counts(&r), (Some(19), Some(0), 1, Some(1)), "{r}");
    assert!(written(&s) > before && written(&s) - before < 19, "{} journal writes for 19 photos", written(&s) - before);
    let disk_writes = s.media.rendered.disk().map(|d| d.writes.load(std::sync::atomic::Ordering::Relaxed));
    for (id, holds) in &made {
        assert_eq!(smart_preview(&s, *id).as_ref(), Some(holds), "the Smart Preview it had");
    }
    assert_eq!(smart_previews_on_disk(&s), files, "renamed: no second file is left for a photo");
    assert_eq!(s.media.rendered.disk().map(|d| d.writes.load(std::sync::atomic::Ordering::Relaxed)), disk_writes, "nothing was rendered");
    s.close_library().unwrap();
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(dir.join("library"), false).unwrap();
    assert_eq!(s.catalog.photos().filter(|p| p.sha256.is_some() && p.content_hash.is_none()).count(), 19);
    assert_eq!(s.execute("contentHashes.pump", &json!({})).unwrap()["active"], false, "the changed file is not read at every opening");
    assert_eq!(reasons(&run(&mut s)), vec![(changed.0, "changed".to_string())]);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given an upgrade cut short where a crash could cut it (after the new names are made, or after the older hash is
/// cleared), then at each point every photo's Smart Preview is found under the name its record asks for; and the
/// next run finishes the photos left halfway without reading their files (they are gone here), leaving one Smart
/// Preview a photo.
#[test]
fn an_upgrade_cut_short_loses_nothing_and_is_finished_by_the_next_run() {
    for cut_after in [3u8, 4] {
        let dir = temp_dir(&format!("cut{cut_after}"));
        let (mut s, made) = library_with_products(&dir, 4);
        let files = smart_previews_on_disk(&s);
        s.content_hashes.cut_after = cut_after;
        run(&mut s);
        for (id, holds) in &made {
            assert_eq!(smart_preview(&s, *id).as_ref(), Some(holds), "cut after step {cut_after}");
            let (older, sha256) = known(&s, *id);
            assert!(sha256.is_some() && older.is_some() == (cut_after == 3), "cut after step {cut_after}");
        }
        s.content_hashes.cut_after = 0;
        std::fs::remove_dir_all(dir.join("pics")).unwrap();
        let r = run(&mut s);
        assert_eq!(counts(&r).3, Some(0), "{r}");
        for (id, holds) in &made {
            assert_eq!(smart_preview(&s, *id).as_ref(), Some(holds));
            assert_eq!(known(&s, *id).0, None);
        }
        if cut_after == 3 {
            assert_eq!(counts(&r).0, Some(4), "{r}");
            assert_eq!(smart_previews_on_disk(&s), files, "the old names are gone");
        }
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Given two photos with the same content on the older hash, one of whose files can't be read, when the other is
/// upgraded, then the Smart Preview they share is still there for the one left on the older hash.
#[test]
fn a_photo_left_on_the_older_hash_keeps_what_it_shares_with_an_upgraded_one() {
    let dir = temp_dir("shared");
    let (mut s, made) = library_with_products(&dir, 1);
    let (id, holds) = &made[0];
    let twin = s.catalog.alloc_photo_id();
    let mut p = Photo::new(twin, Source::File { path: dir.join("gone/twin.png").to_string_lossy().into() }, "twin.png", "PNG", 6, 4, "2026-01-01");
    p.content_hash = s.catalog.photo(*id).unwrap().content_hash.clone();
    s.apply_digests(vec![Op::AddPhoto { photo: Box::new(p) }]);
    let r = run(&mut s);
    assert_eq!((counts(&r), reasons(&r)), ((Some(1), Some(0), 1, Some(1)), vec![(twin.0, "missing".to_string())]), "{r}");
    assert_eq!(smart_preview(&s, *id).as_ref(), Some(holds));
    assert_eq!(smart_preview(&s, twin).as_ref(), Some(holds), "still under the name the photo left behind asks for");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a library on disk whose upgrade the user stopped, when it is opened again, then the job does not start by
/// itself; when the command is run, it does, and it starts by itself again at the next opening.
#[test]
fn an_upgrade_the_user_stopped_stays_stopped_until_asked_for() {
    let dir = temp_dir("sticky");
    let (mut s, _) = library_with_products(&dir, 12);
    assert_eq!(s.execute("contentHashes.pump", &json!({"pace": "pause"})).unwrap()["active"], true);
    let row = s.activity.list().into_iter().find(|t| t.kind == "contentHashes").unwrap();
    assert!(s.activity.running_cancellable().is_empty(), "quitting does not ask about it");
    s.activity.cancel(row.id).unwrap();
    assert_eq!(s.execute("contentHashes.pump", &json!({"pace": "pause"})).unwrap()["active"], false);
    s.close_library().unwrap();
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(dir.join("library"), false).unwrap();
    assert_eq!(s.execute("contentHashes.pump", &json!({})).unwrap()["active"], false, "stopped by the user: not started again");
    assert_eq!(s.execute("library.info", &json!({})).unwrap()["onOlderContentHash"], 12);
    // asked for, it runs; and stopped no more, an upgrade cut short is taken up at the next opening
    s.content_hashes.cut_after = 3;
    run(&mut s);
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("library"), false).unwrap();
    let started = Instant::now();
    while s.execute("contentHashes.pump", &json!({})).unwrap()["active"] == true {
        assert!(started.elapsed() < Duration::from_secs(30), "the job never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(s.execute("library.info", &json!({})).unwrap()["onOlderContentHash"], 0);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a run that left photos as they are, when the job is pumped while idle, then the answer (made on every frame)
/// says only that nothing is running: the run's list of photos is not made again for it.
#[test]
fn an_idle_pump_does_not_repeat_the_last_runs_list() {
    let dir = temp_dir("idle-pump");
    let mut s = older_library(&dir, 2);
    std::fs::remove_file(dir.join("000.png")).unwrap();
    assert_eq!(counts(&run(&mut s)).2, 1);
    assert_eq!(s.execute("contentHashes.pump", &json!({})).unwrap(), json!({"active": false, "running": null}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a run that is upgrading one photo, when another is asked for, then the answer is not that run's: without
/// `wait` the command says it is busy, and with it the photo asked for is upgraded once the run has ended.
#[test]
fn asking_for_other_photos_than_the_running_job_has_upgrades_them() {
    let dir = temp_dir("scope");
    let mut s = older_library(&dir, 2);
    let (a, b) = (at(&s, &dir.join("000.png")), at(&s, &dir.join("001.png")));
    // (a paused job stays running until something waits for it)
    s.content_hashes.pace = crate::focus_scan::Pace::Pause;
    s.execute("library.upgradeContentHashes", &json!({"ids": [a.0]})).unwrap();
    assert_eq!(s.execute("library.upgradeContentHashes", &json!({"ids": [a.0]})).unwrap()["running"], true, "covered");
    let busy = s.execute("library.upgradeContentHashes", &json!({"ids": [b.0]})).unwrap_err();
    assert!(busy.to_string().contains("running"), "{busy}");

    let r = s.execute("library.upgradeContentHashes", &json!({"wait": true, "ids": [b.0]})).unwrap();
    assert_eq!(counts(&r), (Some(1), Some(0), 0, Some(0)), "{r}");
    assert_eq!(known(&s, b), (None, sha256_of(&dir.join("001.png"))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a photo whose Smart Preview's new name is taken by an empty file (a write cut short), when the library is
/// upgraded, then the photo's preview is the one it had: the old one is not removed in favour of the empty file.
#[test]
fn an_upgrade_does_not_trust_a_broken_preview_at_the_new_name() {
    let dir = temp_dir("broken-preview");
    let (mut s, made) = library_with_products(&dir, 1);
    let (id, holds) = &made[0];
    let mut upgraded = (**s.catalog.photo(*id).unwrap()).clone();
    (upgraded.content_hash, upgraded.sha256) = (None, sha256_of(&dir.join("pics").join("000.png")));
    let new = crate::smart::sharded_file_path(&s.media.smart_dir.clone().unwrap(), &upgraded);
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::write(&new, b"").unwrap();

    assert_eq!(counts(&run(&mut s)).0, Some(1));
    assert_eq!(smart_preview(&s, *id).as_ref(), Some(holds));
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The catalog and the Smart Previews of the library at `lib` as they are on disk now, copied to `to`: what a
/// computer that stopped at this moment would find.
fn crash_copy(lib: &Path, to: &Path) {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let (from, to) = (entry.path(), to.join(entry.file_name()));
            if from.is_dir() { copy(&from, &to) } else { std::fs::copy(&from, &to).map(|_| ()).unwrap() }
        }
    }
    std::fs::create_dir_all(to).unwrap();
    for name in ["catalog.snap", "catalog.log"] {
        if lib.join(name).exists() {
            std::fs::copy(lib.join(name), to.join(name)).unwrap();
        }
    }
    copy(&crate::smart::dir(lib), &crate::smart::dir(to));
}

/// Given an upgrade that has removed the old names, when the computer stops before the command that ran it has
/// saved anything more, then the catalog on disk asks for every photo's Smart Preview under a name it has.
#[test]
fn a_crash_right_after_the_old_names_are_removed_finds_every_smart_preview() {
    let dir = temp_dir("crash");
    let (mut s, made) = library_with_products(&dir, 4);
    s.flush_log().unwrap();
    let (lib, crashed) = (dir.join("library"), dir.join("crashed"));
    s.execute_fn("test.upgrade", |s| {
        crate::content_hashes::run(s, &json!({"wait": true}))?;
        crash_copy(&lib, &crashed);
        Ok(Value::Null)
    })
    .unwrap();
    s.close_library().unwrap();
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(&crashed, false).unwrap();
    for (id, holds) in &made {
        assert_eq!(smart_preview(&s, *id).as_ref(), Some(holds), "known by {:?}", known(&s, *id));
    }
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a photo and its virtual copy on the older hash, when the upgrade is asked for the photo alone, then the
/// copy, which has the same file, is upgraded with it, and a photo of another file is not.
#[test]
fn a_photo_asked_for_is_upgraded_with_the_virtual_copies_of_its_file() {
    let dir = temp_dir("family");
    let mut s = older_library(&dir, 2);
    let (first, other) = (at(&s, &dir.join("000.png")), at(&s, &dir.join("001.png")));
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [first.0]})).unwrap()["ids"][0].as_u64().unwrap());
    make_older(&mut s);
    s.execute("library.upgradeContentHashes", &json!({"wait": true, "ids": [first.0]})).unwrap();
    assert_eq!(known(&s, first), (None, sha256_of(&dir.join("000.png"))));
    assert_eq!(known(&s, copy), known(&s, first));
    assert!(known(&s, other).0.is_some(), "not asked for");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a raw on the older hash whose Smart Preview is kept under the name made from its content alone (as an
/// older release named it), sharded or flat, when the library is upgraded, then the preview is still among the
/// files the photo's record asks for, and is the only one.
#[test]
fn an_upgrade_renames_a_raws_smart_preview_kept_under_its_older_name() {
    for flat in [false, true] {
        let dir = temp_dir(&format!("content-only-{flat}"));
        let file = dir.join("sensor.dng");
        std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(dir.join("library"), false).unwrap();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        s.execute_fn("test.older", |s| {
            make_older(s);
            Ok(Value::Null)
        })
        .unwrap();
        let id = at(&s, &file);
        let smart = s.media.smart_dir.clone().unwrap();
        let name =
            format!("{:032x}.lcsp", lightcraft_preview::Hasher128::new().str(&crate::media::content_key(s.catalog.photo(id).unwrap())).finish().0);
        let kept = if flat { smart.join(&name) } else { smart.join(&name[..2]).join(&name) };
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, b"the Smart Preview an older release made").unwrap();
        let found = |s: &Session| {
            let asked = crate::smart::PreviewPath::new(&smart, s.catalog.photo(id).unwrap()).candidates();
            asked.into_iter().find_map(|path| std::fs::read(path).ok())
        };
        assert!(found(&s).is_some(), "flat: {flat}");

        assert_eq!(counts(&run(&mut s)).0, Some(1));
        assert_eq!(found(&s).as_deref(), Some(&b"the Smart Preview an older release made"[..]), "flat: {flat}");
        assert_eq!(smart_previews_on_disk(&s), 1, "flat: {flat}");
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
