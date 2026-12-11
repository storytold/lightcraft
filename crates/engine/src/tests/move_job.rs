//! Moving photos to another folder as a job the app runs off the UI thread (`move_job`), and the
//! record of a move in progress (`move_intent`):
//!
//! * the activity row shows how far it has got;
//! * while a move runs, nothing else moves files or opens another library, and the moving photos'
//!   sidecars are written once they arrive, at the new place;
//! * the checks that read the disk refuse on the worker, before anything moves;
//! * a worker that dies leaves the library following the files that had arrived;
//! * a record is on disk before the first file moves, and gone once the library is saved.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::Session;
use crate::rename::{MoveFs, RealFs};

/// A scratch folder with a library, `local/` and `share/`, gone with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-movejob-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("local")).unwrap();
        std::fs::create_dir_all(dir.join("share")).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().to_string()
    }
    fn library(&self) -> PathBuf {
        self.0.join("library")
    }
    fn records(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.library().join("moves"))
            .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect())
            .unwrap_or_default()
    }
}

/// What the frame loop does once the catalog log's thread has written what it was handed: the
/// settled move records go.
fn settled(s: &mut Session) {
    s.flush_log().unwrap();
    s.persist_if_dirty();
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(dir: &Scratch) -> Session {
    let mut s = Session::new();
    s.open_library(dir.library(), false).unwrap();
    s
}

/// A photo file `path` in the library (journaled, so it survives a reopen).
fn add(s: &mut Session, path: &str, body: &str) -> PhotoId {
    std::fs::write(path, body).unwrap();
    let id = s.catalog.alloc_photo_id();
    let name = Path::new(path).file_name().unwrap().to_string_lossy().to_string();
    let p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.execute_fn("test.add", |s| {
        s.commit("Add", Op::AddPhoto { photo: Box::new(p) })?;
        Ok(Value::Null)
    })
    .unwrap();
    id
}

fn file_of(s: &Session, id: PhotoId) -> String {
    match &s.catalog.photo(id).unwrap().source {
        Source::File { path } => path.clone(),
        _ => panic!("not a file"),
    }
}

#[test]
fn the_activity_row_shows_progress_and_the_move_is_one_undo_step() {
    let dir = Scratch::new("progress");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    std::fs::write(dir.path("local/a.xmp"), "<edits/>").unwrap();
    let b = add(&mut s, &dir.path("local/b.jpg"), "B");
    let steps = s.undo.len();
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0, b.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    let row = s.activity.list().into_iter().find(|t| t.kind == "move").unwrap();
    assert_eq!((row.label.as_str(), row.done, row.total, row.cancellable), ("Moving photos", 0, 2, false));
    // the files move while the session isn't asked for anything; the row has caught up when they are done
    let out = work.run();
    let row = s.activity.list().into_iter().find(|t| t.kind == "move").unwrap();
    assert_eq!((row.done, row.total, row.detail.as_str()), (2, 2, "b.jpg"));
    // the library only follows when the session finishes the move
    assert_eq!(file_of(&s, a), dir.path("local/a.jpg"));
    let r = s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(r, json!({"moved": 2, "files": 2, "folder": dir.path("share"), "skipped": []}));
    assert_eq!(file_of(&s, a), dir.path("share/a.jpg"));
    assert_eq!(file_of(&s, b), dir.path("share/b.jpg"));
    assert!(Path::new(&dir.path("share/a.xmp")).is_file() && !Path::new(&dir.path("local/a.xmp")).exists(), "the sidecar goes along");
    assert!(s.activity.list().is_empty(), "the row is gone");
    assert!(!s.move_running());
    assert_eq!(s.undo.len(), steps + 1);
    assert_eq!(s.undo.last().unwrap().label, "Move 2 Photos to “share”");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(file_of(&s, a), dir.path("local/a.jpg"));
    assert!(Path::new(&dir.path("local/a.xmp")).is_file() && Path::new(&dir.path("local/b.jpg")).is_file());
}

#[test]
fn a_running_move_holds_back_other_file_moves_and_another_library() {
    let dir = Scratch::new("busy");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let b = add(&mut s, &dir.path("local/b.jpg"), "B");
    // a step that moved files, to undo while the next move runs
    s.execute("photo.moveToFolder", &json!({"ids": [b.0], "folder": dir.path("share")})).unwrap();
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    assert!(s.move_running());
    let busy = |r: crate::Result<Value>| {
        let e = r.unwrap_err().to_string();
        assert!(e.contains("being moved"), "{e}");
    };
    busy(s.execute("photo.moveToFolder", &json!({"ids": [b.0], "folder": dir.path("local")})));
    s.selection = crate::Selection::single(b);
    busy(s.execute("photo.rename", &json!({"ids": [b.0], "template": "renamed"})));
    busy(s.execute("folder.rename", &json!({"path": dir.path("share"), "name": "nas"})));
    busy(s.execute("edit.undo", &json!({})));
    let other = dir.0.join("other-library");
    let e = Session::open_library(&mut s, &other, false).map(|_| ()).unwrap_err().to_string();
    assert!(e.contains("being moved"), "{e}");
    // a switch checks before it closes anything: refused there, the library stays open as it is
    let e = s.check_library(&other).unwrap_err().to_string();
    assert!(e.contains("being moved"), "{e}");
    // an edit that moves no file still goes
    s.execute("photo.rate", &json!({"ids": [b.0], "rating": 3})).unwrap();
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    // and once it's over, all of it works again
    s.execute("edit.undo", &json!({})).unwrap();
    s.open_library(&other, false).unwrap();
}

/// Undoing the import of a photo whose file is on its way to another folder is a catalog-only step
/// (no file to move), but it would leave the move's finish with no photo to point at the new place.
#[test]
fn undoing_the_import_of_a_moving_photo_waits_for_the_move() {
    let dir = Scratch::new("busy-remove");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    let e = s.execute("edit.undo", &json!({})).unwrap_err().to_string();
    assert_eq!(e, "1 photo is being moved to another folder: wait for the move to finish");
    assert!(s.catalog.photo(a).is_some(), "the photo stays while its file moves");
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(file_of(&s, a), dir.path("share/a.jpg"));
    // once the move is over, the steps undo in turn: the move, then the import
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(file_of(&s, a), dir.path("local/a.jpg"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(a).is_none());
}

/// The same for undoing a relink (Convert to DNG, Find Missing Photos): it would point the photo
/// back at the old file while its current one is on its way to another folder.
#[test]
fn undoing_a_relink_of_a_moving_photo_waits_for_the_move() {
    let dir = Scratch::new("busy-relink");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    std::fs::write(dir.path("local/a2.jpg"), "A2").unwrap();
    let to = dir.path("local/a2.jpg");
    s.execute_fn("test.relink", |s| {
        s.commit("Relink", crate::cmd::missing::relink_op(a, &to))?;
        Ok(Value::Null)
    })
    .unwrap();
    assert_eq!(file_of(&s, a), to);
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    let e = s.execute("edit.undo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("being moved"), "{e}");
    assert_eq!(file_of(&s, a), to, "the photo keeps pointing at the file that moves");
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(file_of(&s, a), dir.path("share/a2.jpg"));
}

/// A photo whose file is on its way to another folder is refused everything that would take it out
/// of the library or point it at another file; the library keeps it where the move's finish looks.
/// Run with the move in flight, then let it finish and check it still followed the file.
fn moving_one(tag: &str) -> (Scratch, Session, PhotoId, crate::move_job::MoveWork, crate::move_job::MoveFinish) {
    let dir = Scratch::new(tag);
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    (dir, s, a, work, finish)
}

fn finish_and_check(s: &mut Session, dir: &Scratch, a: PhotoId, work: crate::move_job::MoveWork, finish: crate::move_job::MoveFinish) {
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(file_of(s, a), dir.path("share/a.jpg"), "the library followed the file");
}

#[test]
fn delete_permanently_waits_for_the_move_of_the_photos_it_would_remove() {
    let dir = Scratch::new("busy-delete");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let b = add(&mut s, &dir.path("local/b.jpg"), "B");
    let c = add(&mut s, &dir.path("local/c.jpg"), "C");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0, b.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    s.selection = crate::Selection::single(a);
    let steps = s.undo.len();
    let err = s.execute("photo.deletePermanently", &json!({"ids": [a.0]})).unwrap_err();
    assert_eq!(err.kind(), crate::ErrorKind::MoveInProgress, "{err}");
    let e = err.to_string();
    assert_eq!(e, "1 photo is being moved to another folder: wait for the move to finish");
    // a batch is refused as a whole when any of its photos moves, and says how many
    let e = s.execute("photo.deletePermanently", &json!({"ids": [a.0, b.0, c.0]})).unwrap_err().to_string();
    assert_eq!(e, "2 photos are being moved to another folder: wait for the move to finish");
    assert!([a, b, c].iter().all(|id| s.catalog.photo(*id).is_some()), "nothing was removed");
    assert_eq!(s.undo.len(), steps);
    // a photo that stays is not held back
    s.execute("photo.deletePermanently", &json!({"ids": [c.0]})).unwrap();
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(file_of(&s, a), dir.path("share/a.jpg"));
    s.execute("photo.deletePermanently", &json!({"ids": [a.0]})).unwrap();
    assert!(s.catalog.photo(a).is_none(), "once the move is over it goes");
}

#[test]
fn empty_recently_deleted_waits_for_the_move_of_a_trashed_photo() {
    let (dir, mut s, a, work, finish) = moving_one("busy-empty");
    // the photo is put in Recently Deleted while its file moves: that detaches nothing
    s.selection = crate::Selection::single(a);
    s.execute("photo.delete", &json!({"ids": [a.0]})).unwrap();
    let e = s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap_err().to_string();
    assert_eq!(e, "1 photo is being moved to another folder: wait for the move to finish");
    assert!(s.catalog.photo(a).is_some());
    finish_and_check(&mut s, &dir, a, work, finish);
    s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap();
    assert!(s.catalog.photo(a).is_none());
}

#[test]
fn the_imports_purge_of_a_trashed_photo_waits_for_its_move() {
    let dir = Scratch::new("busy-purge");
    let mut s = open(&dir);
    let path = dir.path("local/a.png");
    let img =
        lightcraft_raster::Rgba8 { width: 24, height: 16, data: (0..24 * 16).map(|i| [(i % 24 * 9) as u8, (i / 24 * 11) as u8, 7, 255]).collect() };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let imported = s.execute("library.import", &json!({"paths": [path]})).unwrap();
    let a = PhotoId(imported["imported"][0].as_u64().unwrap());
    s.execute("photo.delete", &json!({"ids": [a.0]})).unwrap();
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    // importing the same file as new would delete the trashed record its file belongs to
    let e = s.execute("library.import", &json!({"paths": [path], "onDeleted": "fresh"})).unwrap_err().to_string();
    assert_eq!(e, "1 photo is being moved to another folder: wait for the move to finish");
    assert!(s.catalog.photo(a).is_some_and(|p| p.deleted), "the trashed record stays");
    assert_eq!(s.catalog.len(), 1, "and nothing was added");
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(file_of(&s, a), dir.path("share/a.png"));
}

#[test]
fn convert_to_dng_waits_for_the_move_of_the_raw() {
    let dir = Scratch::new("busy-convert");
    let mut s = open(&dir);
    let path = dir.path("local/a.arw");
    std::fs::write(&path, "RAW").unwrap();
    let a = s.catalog.alloc_photo_id();
    let mut p = Photo::new(a, Source::File { path: path.clone() }, "a.arw", "ARW", 60, 40, "2026-01-01T10:00:00");
    p.kind = lightcraft_catalog::MediaKind::Raw;
    s.execute_fn("test.add", |s| {
        s.commit("Add", Op::AddPhoto { photo: Box::new(p) })?;
        Ok(Value::Null)
    })
    .unwrap();
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    s.selection = crate::Selection::single(a);
    let e = s.execute("photo.convertToDng", &json!({"ids": [a.0]})).unwrap_err().to_string();
    assert!(e.contains("1 photo is being moved to another folder"), "{e}");
    assert!(!Path::new(&dir.path("local/a.dng")).exists(), "no DNG was written beside the moving file");
    assert_eq!(file_of(&s, a), dir.path("local/a.arw"));
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(file_of(&s, a), dir.path("share/a.arw"));
}

#[test]
fn find_missing_and_locate_wait_for_the_move_of_the_photos_they_would_relink() {
    let (dir, mut s, a, work, finish) = moving_one("busy-find");
    std::fs::write(dir.path("local/a2.jpg"), "A2").unwrap();
    let from = dir.path("local/a.jpg");
    let to = dir.path("local/a2.jpg");
    let found = json!({"found": [{"id": a.0, "from": from, "to": to, "by": "name"}], "missing": 0, "ambiguous": []});
    let e = s.execute("library.findMissing", &found).unwrap_err().to_string();
    assert_eq!(e, "1 photo is being moved to another folder: wait for the move to finish");
    let e = s.execute("photo.relink", &json!({"id": a.0, "path": to})).unwrap_err().to_string();
    assert_eq!(e, "1 photo is being moved to another folder: wait for the move to finish");
    assert_eq!(file_of(&s, a), from, "the photo keeps pointing at the file that moves");
    finish_and_check(&mut s, &dir, a, work, finish);
}

#[test]
fn a_running_move_refuses_opening_before_touching_the_target() {
    let dir = Scratch::new("busy-open");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    // a target that doesn't exist yet: refused without creating its folder or lock file
    let missing = dir.0.join("not-yet");
    let e = s.open_library(&missing, false).map(|_| ()).unwrap_err().to_string();
    assert!(e.contains("being moved"), "{e}");
    assert!(!missing.exists(), "the refused open left nothing behind");
    // a target another holder has locked: the move is what's reported, not the lock
    let held = dir.0.join("held");
    let _lock = {
        let mut other = Session::new();
        other.open_library(&held, false).unwrap();
        other
    };
    let e = s.open_library(&held, false).map(|_| ()).unwrap_err().to_string();
    assert!(e.contains("being moved"), "{e}");
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
}

#[test]
fn a_moving_photos_sidecar_is_written_once_it_arrives_where_it_arrives() {
    let dir = Scratch::new("sidecar");
    let mut s = open(&dir);
    s.xmp.auto_write = true;
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    s.selection = crate::Selection::single(a);
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 4})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().rating, 4, "the edit is kept");
    assert!(!Path::new(&dir.path("local/a.xmp")).exists(), "nothing is written behind the moving file");
    assert_eq!(s.unsaved_sidecars(), 0, "held for the move, not a failed write to warn about");
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    let xmp = std::fs::read_to_string(dir.path("share/a.xmp")).expect("written at the new place");
    assert!(xmp.contains("xmp:Rating=\"4\"") || xmp.contains("<xmp:Rating>4</xmp:Rating>"), "{xmp}");
    assert!(!Path::new(&dir.path("local/a.xmp")).exists());
    assert_eq!(s.unsaved_sidecars(), 0);
}

#[test]
fn a_move_whose_worker_dies_is_followed_and_its_held_sidecars_are_written() {
    let dir = Scratch::new("abandon");
    let mut s = open(&dir);
    s.xmp.auto_write = true;
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let b = add(&mut s, &dir.path("local/b.jpg"), "B");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0, b.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    s.selection = crate::Selection::single(a);
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 5})).unwrap();
    // the worker died after the first file, with the second half-copied: no outcome reaches the session
    std::fs::rename(dir.path("local/a.jpg"), dir.path("share/a.jpg")).unwrap();
    std::fs::write(dir.path("share/b.jpg"), "B (partial)").unwrap();
    drop(work);
    let r = s.execute_fn("photo.moveToFolder", |s| finish.abandon(s)).unwrap();
    assert_eq!(r, json!({"moved": 1, "files": 1, "folder": dir.path("share"), "skipped": []}));
    assert_eq!(file_of(&s, a), dir.path("share/a.jpg"), "the library follows the file that arrived");
    assert_eq!(file_of(&s, b), dir.path("local/b.jpg"), "and leaves the one that did not");
    let xmp = std::fs::read_to_string(dir.path("share/a.xmp")).expect("the held sidecar is written where the photo is");
    assert!(xmp.contains("xmp:Rating=\"5\"") || xmp.contains("<xmp:Rating>5</xmp:Rating>"), "{xmp}");
    assert!(!s.move_running() && s.activity.list().is_empty());
}

#[test]
fn checks_that_read_the_disk_refuse_on_the_worker_before_anything_moves() {
    let dir = Scratch::new("refuse");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let b = add(&mut s, &dir.path("local/b.jpg"), "B");
    // the name is taken after the move was planned: the worker sees it
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0, b.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    std::fs::write(dir.path("share/b.jpg"), "someone else's").unwrap();
    let out = work.run();
    let e = s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap_err().to_string();
    assert!(e.contains("b.jpg is already in “share”") && e.contains("Nothing was moved"), "{e}");
    assert_eq!(file_of(&s, a), dir.path("local/a.jpg"));
    assert!(Path::new(&dir.path("local/a.jpg")).is_file() && !Path::new(&dir.path("share/a.jpg")).exists());
    assert_eq!(std::fs::read_to_string(dir.path("share/b.jpg")).unwrap(), "someone else's");
    assert!(dir.records().is_empty(), "no record for a move that never began");
    assert!(!s.move_running());
}

#[test]
fn held_sidecars_are_not_written_when_auto_write_was_switched_off_during_the_move() {
    let dir = Scratch::new("autowrite-off");
    let mut s = open(&dir);
    s.xmp.auto_write = true;
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    s.selection = crate::Selection::single(a);
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 4})).unwrap();
    s.xmp.auto_write = false;
    let out = work.run();
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert!(!Path::new(&dir.path("share/a.xmp")).exists() && !Path::new(&dir.path("local/a.xmp")).exists());
    assert_eq!(s.unsaved_sidecars(), 0);
}

/// The disk, checking that the move's record is in the library before the first file moves.
struct Recorded<'a> {
    dir: &'a Scratch,
    /// What the record names (a file name).
    needle: &'static str,
    seen: Cell<bool>,
}

impl MoveFs for Recorded<'_> {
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
        if !self.seen.get() {
            let records = self.dir.records();
            assert_eq!(records.len(), 1, "the record is written before the first file moves");
            let text = std::fs::read_to_string(&records[0]).unwrap();
            assert!(text.contains(self.needle), "{text}");
            self.seen.set(true);
        }
        RealFs.rename_no_replace(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        RealFs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        RealFs.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        RealFs.stem_sibling(sidecar)
    }
}

#[test]
fn the_record_is_on_disk_before_the_first_file_moves_and_gone_once_saved() {
    let dir = Scratch::new("record");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    let fs = Recorded { dir: &dir, needle: "share", seen: Cell::new(false) };
    let out = work.run_with(&fs);
    assert!(fs.seen.get());
    s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    settled(&mut s);
    assert!(dir.records().is_empty(), "{:?}", dir.records());
}

/// A move whose record can't be written moves nothing: without the record, a stop part-way would
/// leave files no one can find.
#[test]
fn a_move_that_cannot_note_itself_moves_nothing() {
    let dir = Scratch::new("record-refused");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    // a file where the records' folder goes
    std::fs::write(dir.library().join("moves"), "in the way").unwrap();
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    let out = work.run();
    let err = s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap_err().to_string();
    assert!(err.contains("nothing was moved"), "{err}");
    assert!(Path::new(&dir.path("local/a.jpg")).is_file() && !Path::new(&dir.path("share/a.jpg")).exists());
    assert_eq!(file_of(&s, a), dir.path("local/a.jpg"));
}

#[test]
fn a_rename_and_its_undo_note_their_files_before_the_first_moves() {
    let dir = Scratch::new("rename-record");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let plan = crate::rename::RenamePlan {
        id: a.0,
        from: "a.jpg".into(),
        to: "b.jpg".into(),
        from_path: Some(dir.path("local/a.jpg")),
        to_path: Some(dir.path("local/b.jpg")),
    };
    let fs = Recorded { dir: &dir, needle: "b.jpg", seen: Cell::new(false) };
    s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &[plan])?}))).unwrap();
    assert!(fs.seen.get(), "the rename moved a file with no record");
    settled(&mut s);
    assert!(dir.records().is_empty(), "{:?}", dir.records());
    // the Undo moves the file back, noted the same way
    let fs = Recorded { dir: &dir, needle: "a.jpg", seen: Cell::new(false) };
    s.execute_fn("edit.undo", |s| Ok(json!({"label": s.undo_step_with(&fs)?}))).unwrap();
    assert!(fs.seen.get(), "the Undo moved a file with no record");
    assert_eq!(file_of(&s, a), dir.path("local/a.jpg"));
    settled(&mut s);
    assert!(dir.records().is_empty(), "{:?}", dir.records());
}

#[test]
fn a_worker_that_dies_leaves_its_record_where_it_is() {
    let dir = Scratch::new("died-record");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (work, finish) = crate::move_job::start(&mut s, &json!({"ids": [a.0], "folder": dir.path("share")})).unwrap().job().unwrap();
    // the files moved, then the worker died before saying so: no outcome reaches the session
    drop(work.run());
    s.execute_fn("photo.moveToFolder", |s| finish.abandon(s)).unwrap();
    assert_eq!(file_of(&s, a), dir.path("share/a.jpg"), "the library follows the file that arrived");
    assert_eq!(dir.records().len(), 1, "the record stays: nothing has said what the move came to");
}

#[test]
fn the_library_says_whether_it_followed_the_files_that_could_not_go_back() {
    let dir = Scratch::new("unfollowed");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let (from, to) = (dir.path("local/a.jpg"), dir.path("share/a.jpg"));
    let stuck = || crate::rename::BatchMoveError { message: "stopped".into(), stuck: vec![(from.clone(), to.clone())], pending_sidecars: Vec::new() };
    let set_file = |id| Op::SetFile { id, file_name: "a.jpg".into(), source: Source::File { path: to.clone() } };
    // the photo is gone: the library can't point at the file, which stays at the new place (the record stays)
    let (message, _, followed) = s.follow_stuck(&set_file(PhotoId(9999)), stuck(), false);
    assert!(!followed, "{message}");
    assert!(message.contains("the library could not follow"), "{message}");
    let (_, _, followed) = s.follow_stuck(&set_file(a), stuck(), false);
    assert!(followed);
    assert_eq!(file_of(&s, a), to);
}

#[test]
fn a_settled_record_stays_while_the_library_has_changes_not_yet_saved() {
    let dir = Scratch::new("settled-unsaved");
    let mut s = open(&dir);
    add(&mut s, &dir.path("local/a.jpg"), "A");
    let record = crate::move_intent::write(&dir.library(), &[(dir.path("local/a.jpg"), dir.path("share/a.jpg"))]).unwrap();
    s.settle_moves(Some(record));
    // a save that is failing leaves changes queued: the record must outlive them
    s.pending_log.push(Op::Batch { ops: Vec::new() });
    s.clear_settled_moves();
    assert_eq!(dir.records().len(), 1, "the record goes only once the library has saved what follows the move");
    s.pending_log.clear();
    s.flush_log().unwrap();
    s.clear_settled_moves();
    assert!(dir.records().is_empty(), "{:?}", dir.records());
}

/// A save hands the catalog's records to the log's own thread, which syncs them a moment later: a
/// settled record stays until the thread says they are on disk, so a crash in between still finds
/// the files it names.
#[test]
fn a_settled_record_stays_until_the_log_thread_has_written_the_move() {
    let dir = Scratch::new("settled-unflushed");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    // (the record lives outside the library folder, which is replaced below)
    let record = crate::move_intent::write(Path::new(&dir.path("local")), &[(dir.path("local/a.jpg"), dir.path("share/a.jpg"))]).unwrap();
    let records = || std::fs::read_dir(dir.path("local/moves")).map(|d| d.count()).unwrap_or(0);
    s.settle_moves(Some(record));
    // another library at the path: the log's thread takes the change, then can't write it
    let lib = dir.library();
    std::fs::rename(&lib, lib.with_extension("away")).unwrap();
    std::fs::create_dir(&lib).unwrap();
    for (name, bytes) in [("catalog.snap", &b"their snapshot"[..]), ("catalog.log", b"their log\n"), ("catalog.lock.owner", b"their note")] {
        std::fs::write(lib.join(name), bytes).unwrap();
    }
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    // the thread says the write failed: what follows the move isn't on disk
    assert!(s.flush_log().is_err());
    assert_eq!(records(), 1, "the record goes only once the log's thread has written what follows the move");
    s.persist_if_dirty();
    assert!(s.flush_log().is_err());
    assert_eq!(records(), 1, "still nothing written");
    // the library's own folder is back: once the thread has written everything, the frame
    // loop's save removes the record
    std::fs::rename(&lib, lib.with_extension("theirs")).unwrap();
    std::fs::rename(lib.with_extension("away"), &lib).unwrap();
    s.flush_log().unwrap();
    s.persist_if_dirty();
    assert_eq!(records(), 0, "the log's thread wrote the move");
}

/// While the library's drive hangs, neither the frame loop nor a command waits for the log's
/// thread to get a settled move down (each wait could last a minute): the record stays, and goes
/// once the drive answers.
#[test]
fn a_hung_drive_keeps_the_record_without_freezing_the_frame_loop() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = Scratch::new("settled-hung");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    let record = crate::move_intent::write(Path::new(&dir.path("local")), &[(dir.path("local/a.jpg"), dir.path("share/a.jpg"))]).unwrap();
    let records = || std::fs::read_dir(dir.path("local/moves")).map(|d| d.count()).unwrap_or(0);
    // every write to the library's log blocks until the drive is let go
    let hung = Arc::new(AtomicBool::new(true));
    let h = Arc::clone(&hung);
    // a failing assertion lets the drive go too: dropping the session joins the log's thread
    struct LetGo(Arc<AtomicBool>);
    impl Drop for LetGo {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    lightcraft_catalog::fault::install(
        &dir.library(),
        Arc::new(move |_| {
            while h.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Ok(())
        }),
    );
    // (declared after the session, so dropped before it)
    let _let_go = LetGo(Arc::clone(&hung));
    s.settle_moves(Some(record));
    let started = std::time::Instant::now();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    for _ in 0..3 {
        s.persist_if_dirty();
    }
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    // (a wait for the thread would last until the drive is let go below: a minute's timeout)
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "the frame loop waited for the drive");
    assert_eq!(records(), 1, "the record stays while the move isn't written");
    hung.store(false, Ordering::SeqCst);
    s.flush_log().unwrap();
    s.persist_if_dirty();
    lightcraft_catalog::fault::remove(&dir.library());
    assert_eq!(records(), 0, "the record goes once the drive has the move");
}

#[test]
fn photos_in_skip_stay_put_while_the_rest_move_in_the_background() {
    let dir = Scratch::new("skip");
    let mut s = open(&dir);
    let a = add(&mut s, &dir.path("local/a.jpg"), "A");
    let b = add(&mut s, &dir.path("local/b.jpg"), "B");
    // b's name is taken in the folder: without `skip` it refuses the whole move
    std::fs::write(dir.path("share/b.jpg"), "other").unwrap();
    let Err(refused) = crate::move_job::start(&mut s, &json!({"ids": [a.0, b.0], "folder": dir.path("share")})) else {
        panic!("moved with a name taken")
    };
    let refused = refused.to_string();
    assert!(refused.contains("b.jpg") && refused.contains("already in"), "{refused}");
    let (work, finish) =
        crate::move_job::start(&mut s, &json!({"ids": [a.0, b.0], "folder": dir.path("share"), "skip": [b.0]})).unwrap().job().unwrap();
    let out = work.run();
    let r = s.execute_fn("photo.moveToFolder", |s| finish.finish(s, out)).unwrap();
    assert_eq!(r, json!({"moved": 1, "files": 1, "folder": dir.path("share"), "skipped": [{"id": b.0, "name": "b.jpg", "kind": "clash"}]}));
    assert_eq!(file_of(&s, a), dir.path("share/a.jpg"));
    assert_eq!(file_of(&s, b), dir.path("local/b.jpg"));
    assert_eq!(std::fs::read_to_string(dir.path("share/b.jpg")).unwrap(), "other", "the file in the folder is untouched");
}
