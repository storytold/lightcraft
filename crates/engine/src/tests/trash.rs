//! Moving photos' files to the Trash (`photo.trashFiles`, and `library.emptyRecentlyDeleted`
//! with `files: "trash"`): the one place where taking a photo out of the library also touches its
//! file. Delete, Delete Permanently, the default Empty Recently Deleted and Remove Folder from
//! Library leave files on disk. Most tests drive the plan and the work the way the commands do; the last ones the
//! commands themselves.
//!
//! The tests use a Trash of their own (a folder in a scratch directory): none of them puts
//! anything in the real one.
//!
//! Scenarios:
//! - Given a photo with a file and an XMP sidecar, when its files are moved to the Trash, then
//!   the photo is out of the library (not in Recently Deleted either) and both files are in the
//!   Trash, as one undo step; undo puts the files back where they were and the photo back with
//!   its rating; redo moves them to the Trash again.
//! - Photos in Recently Deleted go the same way.
//! - Given two photos of the library that are one file (a copy), then the file stays while one
//!   of them is in the library and goes with the last.
//! - Given a raw and a JPEG that share one sidecar (`IMG.xmp`), then the sidecar stays with the
//!   one that stays.
//! - Given a disk without a Trash, then its photos stay in the library and are named in the
//!   answer; only when erasing is asked for are their files erased, and then undo brings the photos
//!   back as missing.
//! - A file that can't be moved to the Trash stays, with its photo, and the answer says why;
//!   the others go.
//! - A photo whose file is already gone leaves the library; nothing is moved.
//! - Undo when a file is no longer in the Trash, or when something else is now at its place:
//!   the photo comes back, nothing is overwritten, and the answer says what could not be put back.
//! - Photos only browsed in Local are not touched; photos without a file just leave the library.
//! - A name many folders share costs no file checks: only the photos in the file's own folder
//!   (and that folder reached through a link) can be the same file; before a file is erased,
//!   links from any cataloged path are checked.
//! - Given a raw and a JPEG that both go, beside a video that keeps their shared sidecar, then
//!   the sidecar is counted as left once.
//! - Given nothing can go, but one photo is on a disk without a Trash, then that is not an error:
//!   it is named, and the photo that failed is listed beside it.
//! - Undo when another file took the trashed file's name in the Trash: it is not put back.
//! - A Trash whose folder name is not valid text works the same.
//! - Photos on a disk the system says has no Trash are named before any file there is touched;
//!   when erasing was asked for, one real attempt per folder confirms it first.
//! - Given two photos that are one file on a disk without a Trash, then erasing the file needs
//!   every one of them to be allowed: while one that may not be erased stays, so does the file;
//!   and when all are allowed, or the work is stopped after the file went, all of them leave.
//! - Redo after the photo's file was replaced by another: the other file is left alone, now and
//!   at the next redo; when only its sidecar was rewritten, redo takes both.
//! - Two spellings of one sidecar that is left behind are counted once.
//! - Given a photo whose file the availability cache has as gone, when an undo puts the file back,
//!   then it is there at once; an undo that could not put it back leaves the answer alone.
//! - Given two photos that are one file, one reached through a linked folder, when the work is
//!   stopped right after the file went, then both leave; two names of one file that are hard links
//!   differing in letter case are two entries, and both go to the Trash.
//! - Given two photos of one file whose first attempt at the Trash fails, then the first stays
//!   with its file and the second leaves without taking it.
//! - Given a folder link that is retargeted to a disk with a Trash after a file there was erased,
//!   then the next file goes to the Trash instead of being erased.
//! - Given a photo elsewhere that is a link leading through the file to erase, then the file
//!   stays; an independent file of that name, or a link to the same target that does not pass
//!   through the file, does not keep it.
//! - A sidecar whose name is not text is not taken for one that is, however many photos go.
//! - Given a photo whose file was changed in the library while the files moved, then it stays
//!   with its new file and its old files are put back; the other photos still leave, and undo
//!   brings them back.
//! - Redo after the original was replaced leaves its sidecar too, until the original can go;
//!   after another file with the sidecar's stem was added beside, the original goes and the sidecar
//!   stays; a raw and a JPEG that share a sidecar take it again when both go.
//! - A cancelled job keeps the photos it did not reach; a job that ends in another library, or
//!   on a photo that changed, puts the files back.
//! - Renaming and Undo wait while files move; a second job waits for the first.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::Session;
use crate::rename::{MoveFs, RealFs};
use crate::trash::{Bin, BinError, TrashHere};
use crate::trash_job::TrashPlan;

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-trash-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("photos")).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        // its real path: on macOS `temp_dir()` is under the `/var` → `/private/var` link, and a
        // folder's real path is what the link checks compare
        Scratch(std::fs::canonicalize(&dir).unwrap())
    }
    fn file(&self, rel: &str, contents: &str) -> String {
        let p = self.0.join("photos").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, contents).unwrap();
        p.to_string_lossy().to_string()
    }
    fn at(&self, rel: &str) -> String {
        self.0.join("photos").join(rel).to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Whether `path` has a part named `part` (a folder of that name on the way).
fn under(path: &Path, part: &str) -> bool {
    path.components().any(|c| c.as_os_str() == part)
}

/// A Trash that is a folder: files moved to it get a numbered name. Paths through a `nas` folder
/// are on a disk without a Trash (which the disk says before anything moves); paths through a
/// `locked` folder or naming a `locked` file can't be moved.
#[derive(Default)]
struct FolderBin {
    dir: PathBuf,
    next: Mutex<u32>,
    /// While set, nothing can be moved to it.
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A Trash can become available after the first run on a NAS.
    available_on_nas: bool,
    /// Every path offered to [`Bin::trash`], in order.
    calls: Mutex<Vec<PathBuf>>,
}

impl Bin for FolderBin {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        self.calls.lock().unwrap().push(path.to_path_buf());
        if under(path, "nas") && !self.available_on_nas {
            return Err(BinError::NoTrash);
        }
        if path.file_stem().is_some_and(|s| s == "locked") || under(path, "locked") {
            return Err(BinError::Failed("the file is locked".into()));
        }
        if self.closed.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(BinError::Failed("the Trash is not there".into()));
        }
        let mut n = self.next.lock().unwrap();
        *n += 1;
        let to = self.dir.join(format!("{}-{}", *n, path.file_name().unwrap().to_string_lossy()));
        std::fs::rename(path, &to).map_err(|e| BinError::Failed(e.to_string()))?;
        Ok(Some(to))
    }

    fn trash_here(&self, folder: &Path) -> TrashHere {
        if under(folder, "nas") && !self.available_on_nas { TrashHere::No } else { TrashHere::Unknown }
    }
}

fn bin(dir: &Scratch) -> Arc<FolderBin> {
    Arc::new(FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() })
}

fn session(dir: &Scratch) -> Session {
    let mut s = Session::new();
    s.trash = bin(dir);
    s
}

fn add(s: &mut Session, path: &str) -> u64 {
    let id = s.catalog.alloc_photo_id();
    let name = Path::new(path).file_name().unwrap().to_string_lossy().to_string();
    let p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id.0
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn in_bin(dir: &Scratch) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir.0.join("bin")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

fn has(s: &Session, id: u64) -> bool {
    s.catalog.photo(PhotoId(id)).is_some()
}

/// (Photo commands want a selection to be enabled, whatever `ids` says.)
fn run(s: &mut Session, command: &str, ids: &[u64], more: Value) -> crate::Result<Value> {
    select(s, ids);
    let mut params = json!({"ids": ids});
    if let (Some(p), Some(m)) = (params.as_object_mut(), more.as_object()) {
        p.extend(m.clone());
    }
    s.execute(command, &params)
}

fn try_trash(s: &mut Session, ids: &[u64]) -> crate::Result<Value> {
    job(s, ids, &[], &RealFs)
}

fn trash(s: &mut Session, ids: &[u64]) -> Value {
    try_trash(s, ids).unwrap()
}

/// Move Files to Trash, with the files of disks that have no Trash allowed to be erased.
fn try_erasing(s: &mut Session, ids: &[u64]) -> crate::Result<Value> {
    job(s, ids, ids, &RealFs)
}

fn select(s: &mut Session, ids: &[u64]) {
    s.selection.ids = ids.iter().map(|i| PhotoId(*i)).collect();
    s.selection.active = s.selection.ids.first().copied();
}

#[test]
fn a_photo_s_file_and_sidecar_go_to_the_trash_and_undo_puts_them_back() {
    let dir = Scratch::new("basic");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    select(&mut s, &[ia]);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let steps = s.undo.len();
    let r = trash(&mut s, &[ia]);
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(2)), "{r}");
    assert!(!has(&s, ia) && has(&s, ib), "out of the library, not in Recently Deleted");
    assert!(!exists(&a) && !exists(&sidecar) && exists(&b));
    assert_eq!(in_bin(&dir), vec!["1-a.jpg", "2-a.xmp"]);
    assert_eq!(s.undo.len(), steps + 1, "one step");
    assert_eq!(s.undo.last().unwrap().label, "Move Photo's Files to Trash");
    // undo: the files where they were, the photo as it was
    let undone = s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(undone["undone"], "Move Photo's Files to Trash");
    assert!(exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty());
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
    assert_eq!(s.catalog.photo(PhotoId(ia)).unwrap().rating, 4);
    assert!(!s.catalog.photo(PhotoId(ia)).unwrap().deleted);
    let history = (s.undo.len(), s.redo.len());
    let err = s.execute("edit.redo", &json!({(crate::REDO_WITHOUT_TRASH): true})).unwrap_err().to_string();
    assert!(err.contains("--allow-trash-files"), "{err}");
    assert_eq!((s.undo.len(), s.redo.len()), history);
    assert!(has(&s, ia) && exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty());
    // redo: to the Trash again; undo once more brings them back again
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!has(&s, ia) && !exists(&a) && !exists(&sidecar));
    assert_eq!(in_bin(&dir).len(), 2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ia) && exists(&a) && exists(&sidecar));
}

#[test]
fn undo_and_redo_can_leave_the_files_to_a_worker_that_reports_back() {
    let dir = Scratch::new("apart");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    trash(&mut s, &[ia]);
    assert!(!exists(&a) && !exists(&sidecar));
    // undo: the photo is back at once; its files are not, and the commands that move files wait
    let (undone, files) = s.execute_trash_history_apart("edit.undo", &json!({}));
    undone.unwrap();
    let files = files.expect("the file work is handed over");
    assert!(has(&s, ia) && !exists(&a) && !exists(&sidecar), "the files wait for the worker");
    assert!(s.trash_busy());
    let e = s.execute("edit.redo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("being moved to the Trash"), "{e}");
    select(&mut s, &[ib]);
    let e = s.execute("photo.rename", &json!({"template": "x-{name}"})).unwrap_err().to_string();
    assert!(e.contains("being moved to the Trash"), "{e}");
    let done = std::thread::spawn(move || files.run()).join().unwrap();
    assert!(exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty());
    assert!(s.trash_busy(), "the lease is held until the session has recorded the result");
    assert_eq!(done.finish(&mut s), None, "nothing to say");
    assert!(!s.trash_busy());
    // redo: the same way, and the reversed step was stored, so an undo can follow
    let (redone, files) = s.execute_trash_history_apart("edit.redo", &json!({}));
    redone.unwrap();
    let files = files.expect("the file work of a redo is handed over too");
    assert!(!has(&s, ia) && exists(&a) && exists(&sidecar));
    files.run().finish(&mut s);
    assert!(!exists(&a) && !exists(&sidecar) && in_bin(&dir).len() == 2 && has(&s, ib));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ia) && exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty());
}

#[test]
fn an_edit_made_while_the_files_come_back_does_not_lose_the_step_it_follows() {
    let dir = Scratch::new("apart-edit");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    trash(&mut s, &[ia]);
    let (undone, files) = s.execute_trash_history_apart("edit.undo", &json!({}));
    undone.unwrap();
    let files = files.unwrap();
    // a new edit clears the redo history, which holds the waiting entry
    select(&mut s, &[ia]);
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    assert!(s.redo.is_empty());
    files.run().finish(&mut s);
    assert!(exists(&a) && !s.trash_busy());
    assert!(s.redo.is_empty() && s.undo.last().is_some_and(|e| e.trash.is_none()));
}

#[test]
fn several_photos_go_as_one_step() {
    let dir = Scratch::new("several");
    let paths: Vec<String> = (1..=3).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let ids: Vec<u64> = paths.iter().map(|p| add(&mut s, p)).collect();
    select(&mut s, &[ids[0], ids[2]]);
    let steps = s.undo.len();
    let r = trash(&mut s, &[ids[0], ids[2]]);
    assert_eq!(r["removed"], 2);
    assert!(!exists(&paths[0]) && exists(&paths[1]) && !exists(&paths[2]));
    assert_eq!(s.undo.len(), steps + 1);
    assert_eq!(s.undo.last().unwrap().label, "Move 2 Photos' Files to Trash");
    assert_eq!(s.selection.active, Some(PhotoId(ids[1])), "the photo left is the one selected");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(paths.iter().all(|p| exists(p)));
}

#[test]
fn photos_in_recently_deleted_go_too() {
    let dir = Scratch::new("deleted");
    let paths: Vec<String> = (1..=3).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let ids: Vec<u64> = paths.iter().map(|p| add(&mut s, p)).collect();
    run(&mut s, "photo.delete", &ids, json!({})).unwrap();
    assert!(paths.iter().all(|p| exists(p)), "Delete touches no file");
    trash(&mut s, &[ids[0]]);
    assert!(!has(&s, ids[0]) && !exists(&paths[0]) && exists(&paths[1]));
    let steps = s.undo.len();
    trash(&mut s, &[ids[1], ids[2]]);
    assert!(!exists(&paths[1]) && !exists(&paths[2]));
    assert_eq!(s.undo.len(), steps + 1);
    // undo: back in Recently Deleted, files back
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&paths[1]) && s.catalog.photo(PhotoId(ids[1])).unwrap().deleted);
}

#[test]
fn a_file_two_photos_share_stays_until_the_last_of_them_goes() {
    let dir = Scratch::new("shared");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let (one, two) = (add(&mut s, &a), add(&mut s, &a));
    let r = trash(&mut s, &[one]);
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(!has(&s, one) && has(&s, two) && exists(&a), "the other photo still uses the file");
    let r = trash(&mut s, &[two]);
    assert_eq!(r["trashed"], 1);
    assert!(!exists(&a));
    // both at once: the file goes once
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, one) && has(&s, two) && exists(&a));
    let r = trash(&mut s, &[one, two]);
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(2), Some(1)), "{r}");
    assert!(!exists(&a));
}

#[test]
fn a_sidecar_shared_by_a_raw_and_a_jpeg_stays_with_the_one_that_stays() {
    let dir = Scratch::new("pair");
    let (raw, jpg) = (dir.file("IMG_1.dng", "R"), dir.file("IMG_1.jpg", "J"));
    let (shared, own) = (dir.file("IMG_1.xmp", "<xmp/>"), dir.file("IMG_1.jpg.xmp", "<own/>"));
    let mut s = session(&dir);
    let (ir, ij) = (add(&mut s, &raw), add(&mut s, &jpg));
    trash(&mut s, &[ij]);
    assert!(!exists(&jpg) && !exists(&own), "the JPEG and the sidecar that is its alone");
    assert!(exists(&raw) && exists(&shared), "the raw keeps the sidecar they shared");
    trash(&mut s, &[ir]);
    assert!(!exists(&raw) && !exists(&shared), "with the last of them the sidecar goes");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&raw) && exists(&shared));
}

#[test]
fn photos_on_a_disk_without_a_trash_stay_unless_their_files_may_be_erased() {
    let dir = Scratch::new("far-disk");
    let (near, far) = (dir.file("a.jpg", "A"), dir.file("nas/b.jpg", "B"));
    let far_sidecar = dir.file("nas/b.xmp", "<xmp/>");
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &near), add(&mut s, &far));
    let r = trash(&mut s, &[ia, ib]);
    assert_eq!(r["removed"], 1);
    assert_eq!(r["noTrash"], json!([ib]), "named, so the question can be asked about them");
    assert!(has(&s, ib) && exists(&far) && exists(&far_sidecar), "it stays, file and all");
    assert!(!has(&s, ia) && !exists(&near));
    // asked for by name only: erased for good
    let steps = s.undo.len();
    let r = try_erasing(&mut s, &[ib]).unwrap();
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(1), Some(0)), "{r}");
    assert!(!has(&s, ib) && !exists(&far));
    // only what was asked about is erased: the photo's own file. Its sidecar stays, and is counted
    assert!(exists(&far_sidecar));
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
    assert_eq!(in_bin(&dir), vec!["1-a.jpg"], "nothing of it is in the Trash");
    assert_eq!(s.undo.len(), steps + 1);
    assert_eq!(s.undo.last().unwrap().label, "Erase Photo's Files");
    // undo brings the photo back (its edits and metadata are kept); the file stays gone
    let undone = s.execute("edit.undo", &json!({})).unwrap()["undone"].as_str().unwrap().to_string();
    assert!(has(&s, ib) && !exists(&far));
    assert!(undone.contains("erased"), "undo says the file is not coming back: {undone}");
}

#[test]
fn a_file_that_can_t_go_to_the_trash_stays_with_its_photo_and_the_answer_says_why() {
    let dir = Scratch::new("stuck");
    let (ok, locked) = (dir.file("a.jpg", "A"), dir.file("locked.jpg", "L"));
    let mut s = session(&dir);
    let (ia, il) = (add(&mut s, &ok), add(&mut s, &locked));
    let r = trash(&mut s, &[il, ia]);
    assert_eq!(r["removed"], 1);
    assert_eq!(r["failed"][0]["id"], il);
    assert!(r["failed"][0]["why"].as_str().unwrap().contains("locked"), "{r}");
    assert!(has(&s, il) && exists(&locked) && !has(&s, ia) && !exists(&ok));
    // nothing could go: an error that says why, and nothing recorded to undo
    let steps = s.undo.len();
    let e = try_trash(&mut s, &[il]).unwrap_err().to_string();
    assert!(e.contains("locked"), "{e}");
    assert_eq!(s.undo.len(), steps);
    // …and erasing is never the answer to that: erasing is for disks without a Trash only
    assert!(try_erasing(&mut s, &[il]).is_err());
    assert!(exists(&locked));
}

#[test]
fn a_photo_whose_file_is_gone_leaves_the_library_and_nothing_is_moved() {
    let dir = Scratch::new("missing");
    let mut s = session(&dir);
    let gone = add(&mut s, &dir.at("gone.jpg"));
    let r = trash(&mut s, &[gone]);
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["missing"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(!has(&s, gone) && in_bin(&dir).is_empty());
}

#[test]
fn undo_never_overwrites_and_says_what_could_not_be_put_back() {
    let dir = Scratch::new("undo");
    let (a, b, c) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"), dir.file("c.jpg", "C"));
    let mut s = session(&dir);
    let ids = [add(&mut s, &a), add(&mut s, &b), add(&mut s, &c)];
    trash(&mut s, &ids);
    // the Trash was emptied of one, and something else is now where another was
    std::fs::remove_file(dir.0.join("bin/1-a.jpg")).unwrap();
    std::fs::write(&b, "NEW").unwrap();
    let undone = s.execute("edit.undo", &json!({})).unwrap()["undone"].as_str().unwrap().to_string();
    assert!(ids.iter().all(|id| has(&s, *id)), "the photos are back in the library");
    assert!(exists(&c) && !exists(&a));
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "NEW", "what is there now is not replaced");
    assert!(dir.0.join("bin/2-b.jpg").exists(), "and the trashed file is still in the Trash");
    assert!(undone.contains("2 files could not be put back"), "{undone}");
    // redo takes away what undo put back (and the photos); what never came back is not touched
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(ids.iter().all(|id| !has(&s, *id)));
    assert!(!exists(&c));
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "NEW", "a file that is not the photo's own stays");
}

#[test]
fn a_slider_drag_open_on_the_photo_is_its_own_step_before_the_photo_leaves() {
    let dir = Scratch::new("drag");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    select(&mut s, &[id]);
    let shadows = |s: &Session| s.develop_of(PhotoId(id)).unwrap().light.shadows;
    let before = shadows(&s);
    s.begin_interaction("Shadows").unwrap();
    let mut d = (*s.develop_of(PhotoId(id)).unwrap()).clone();
    d.light.shadows = 40.0;
    s.set_develop(PhotoId(id), d, "Shadows").unwrap();
    let steps = s.undo.len();
    trash(&mut s, &[id]);
    assert_eq!(s.undo.len(), steps + 2, "the drag, then the move");
    // undo: the file back, the photo with what was dragged; once more: as it was before the drag
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&a) && has(&s, id));
    assert_eq!(shadows(&s), 40.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(shadows(&s), before);
}

#[test]
fn a_slider_drag_on_a_photo_that_stays_goes_on_while_the_others_leave() {
    let dir = Scratch::new("drag-stays");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let (leaves, stays) = (add(&mut s, &a), add(&mut s, &b));
    select(&mut s, &[stays]);
    s.begin_interaction("Shadows").unwrap();
    let mut d = (*s.develop_of(PhotoId(stays)).unwrap()).clone();
    d.light.shadows = 40.0;
    s.set_develop(PhotoId(stays), d, "Shadows").unwrap();
    let steps = s.undo.len();
    trash(&mut s, &[leaves]);
    assert_eq!(s.undo.len(), steps + 1, "the drag is not ended: its photo does not leave");
    assert!(s.interaction.is_some(), "the drag goes on");
}

#[test]
fn browsed_photos_are_left_alone_and_photos_without_a_file_just_leave() {
    let dir = Scratch::new("local");
    let local_path = dir.file("local.jpg", "L");
    let mut s = session(&dir);
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: local_path.clone() }, "local.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.local = true;
    s.commit("Browse", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let e = try_trash(&mut s, &[id.0]).unwrap_err().to_string();
    assert!(e.contains("My Photos"), "{e}");
    assert!(exists(&local_path) && has(&s, id.0));
    // a photo that is no file (a demo scene)
    let demo = s.catalog.alloc_photo_id();
    let p = Photo::new(demo, Source::Demo { scene: 1 }, "demo.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = trash(&mut s, &[demo.0]);
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(0)));
    // a photo that is not there
    let e = try_trash(&mut s, &[4242]).unwrap_err().to_string();
    assert!(e.contains("4242"), "{e}");
    assert!(exists(&local_path));
}

// ---- What an independent review found

#[test]
fn a_sidecar_stays_while_anything_beside_it_or_in_the_library_may_use_it() {
    let dir = Scratch::new("sidecar-owner");
    // a video beside the JPEG, which the library does not import: the stem sidecar may be its
    let (jpg, _mov, shared) = (dir.file("clip/IMG_1.jpg", "J"), dir.file("clip/IMG_1.mov", "V"), dir.file("clip/IMG_1.xmp", "<xmp/>"));
    // a raw of the library whose file is not there now (its disk is away), beside another JPEG
    let (jpg2, shared2) = (dir.file("away/IMG_2.jpg", "J"), dir.file("away/IMG_2.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let (ij, ij2) = (add(&mut s, &jpg), add(&mut s, &jpg2));
    let raw_gone = add(&mut s, &dir.at("away/IMG_2.dng"));
    let r = trash(&mut s, &[ij, ij2]);
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(2), Some(2)), "the two JPEGs, no sidecar: {r}");
    assert!(exists(&shared), "the video's sidecar stays");
    assert!(exists(&shared2), "the sidecar of a photo that stays in the library stays, though its file is away");
    assert!(has(&s, raw_gone));
    assert_eq!(r["sidecarsLeft"], 2, "{r}");
}

#[test]
fn photos_whose_folder_can_t_be_reached_stay_in_the_library() {
    let dir = Scratch::new("offline");
    let near = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let (ia, far) = (add(&mut s, &near), add(&mut s, &dir.at("unplugged/b.jpg")));
    // the folder is not there (a disk that is away): nothing says the file is gone for good
    let r = trash(&mut s, &[ia, far]);
    assert_eq!((r["removed"].as_u64(), r["missing"].as_u64()), (Some(1), Some(0)), "{r}");
    assert!(has(&s, far), "it stays in the library");
    assert!(r["failed"][0]["why"].as_str().unwrap().contains("can't be reached"), "{r}");
    // a file gone from a folder that is there is missing, as before
    std::fs::create_dir_all(dir.0.join("photos/unplugged")).unwrap();
    let r = trash(&mut s, &[far]);
    assert_eq!((r["removed"].as_u64(), r["missing"].as_u64()), (Some(1), Some(1)), "{r}");
}

#[test]
fn a_path_that_is_a_folder_is_never_moved() {
    let dir = Scratch::new("folder-path");
    let inside = dir.file("album/keep.jpg", "K");
    let mut s = session(&dir);
    let id = add(&mut s, &dir.at("album"));
    let e = try_trash(&mut s, &[id]).unwrap_err().to_string();
    assert!(e.contains("not a file"), "{e}");
    assert!(exists(&inside) && has(&s, id) && in_bin(&dir).is_empty());
}

#[test]
fn a_file_a_browsed_photo_or_another_spelling_of_its_path_still_uses_stays() {
    let dir = Scratch::new("same-file");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let lib = add(&mut s, &a);
    // the same file again, browsed in Local, and named in the same call
    let local = s.catalog.alloc_photo_id();
    let mut p = Photo::new(local, Source::File { path: a.clone() }, "a.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.local = true;
    s.commit("Browse", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = trash(&mut s, &[lib, local.0, local.0]);
    assert_eq!(
        (r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64(), r["skipped"].as_u64()),
        (Some(1), Some(0), Some(1), Some(1)),
        "{r}"
    );
    assert!(exists(&a) && has(&s, local.0) && !has(&s, lib));
    // a photo recorded through a link to its folder is trashed while a photo of the same file at
    // its real path stays: one file, whatever the two paths say. (The other way round is not
    // guarded: the file goes to the Trash, from where Undo brings it back.)
    #[cfg(unix)]
    {
        let b = dir.file("real/b.jpg", "B");
        std::os::unix::fs::symlink(dir.0.join("photos/real"), dir.0.join("photos/link")).unwrap();
        let (_stays, through_link) = (add(&mut s, &b), add(&mut s, &dir.at("link/b.jpg")));
        let r = trash(&mut s, &[through_link]);
        assert_eq!((r["trashed"].as_u64(), r["shared"].as_u64()), (Some(0), Some(1)), "{r}");
        assert!(exists(&b) && !has(&s, through_link));
    }
}

/// Runs Move Files to Trash the way the app does, step by step, with `fs` for the file checks.
fn job(s: &mut Session, ids: &[u64], erase: &[u64], fs: &dyn MoveFs) -> crate::Result<Value> {
    let ids: Vec<PhotoId> = ids.iter().map(|i| PhotoId(*i)).collect();
    let mut plan = TrashPlan::new(s, &ids, "photo.trashFiles")?;
    let never = AtomicBool::new(false);
    let survey = plan.survey(&never, None);
    plan.resolve(s, &survey)?;
    let erase: HashSet<PhotoId> = erase.iter().map(|i| PhotoId(*i)).collect();
    plan.work(survey, &erase, &never, None, fs).finish(s, "photo.trashFiles")
}

/// The disk, counting the checks asked of it.
#[derive(Default)]
struct Counting {
    same_file: AtomicUsize,
    is_file: AtomicUsize,
}

impl MoveFs for Counting {
    fn exists(&self, p: &Path) -> bool {
        RealFs.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.is_file.fetch_add(1, Ordering::Relaxed);
        RealFs.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.same_file.fetch_add(1, Ordering::Relaxed);
        RealFs.same_file(a, b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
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
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        RealFs.stem_sibling(sidecar)
    }
}

/// The freeze of issue #1158: 161 photos compared with every photo of the same name in a big
/// library took about 26,000 file checks on a network share. Photos of that name in other
/// folders are not the file (a link to its own folder aside), so none is asked about.
#[test]
fn a_name_shared_with_photos_in_other_folders_costs_no_file_checks() {
    let dir = Scratch::new("common-name");
    let gone = dir.file("a/10.jpg", "x");
    let mut s = session(&dir);
    let id = add(&mut s, &gone);
    let others: Vec<String> = (0..50).map(|i| dir.file(&format!("o{i}/10.jpg"), "x")).collect();
    for o in &others {
        add(&mut s, o);
    }
    let counting = Counting::default();
    let r = job(&mut s, &[id], &[], &counting).unwrap();
    assert_eq!((r["trashed"].as_u64(), r["shared"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!(counting.same_file.load(Ordering::Relaxed), 0);
    assert!(!exists(&gone) && others.iter().all(|o| exists(o)));
}

#[cfg(unix)]
#[test]
fn erasing_checks_photos_of_the_same_name_reached_through_a_link() {
    let dir = Scratch::new("erase-link");
    let b = dir.file("nas/real/b.jpg", "B");
    std::fs::create_dir_all(dir.0.join("photos/elsewhere")).unwrap();
    std::os::unix::fs::symlink(dir.0.join("photos/nas/real"), dir.0.join("photos/elsewhere/link")).unwrap();
    let mut s = session(&dir);
    let (gone, stays) = (add(&mut s, &b), add(&mut s, &dir.at("elsewhere/link/b.jpg")));
    let r = try_erasing(&mut s, &[gone]).unwrap();
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64(), r["shared"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(exists(&b) && has(&s, stays), "the photo that stays still has its file");
}

#[test]
fn photos_on_a_disk_without_a_trash_are_not_touched_before_the_question() {
    const C: &str = "photo.trashFiles";
    let never = AtomicBool::new(false);
    let nas_calls = |bin: &FolderBin| bin.calls.lock().unwrap().iter().filter(|p| under(p, "nas")).count();
    // Without permission to erase, the file is never offered to the Trash.
    let dir = Scratch::new("ask-first");
    let (far, near) = (dir.file("nas/a.jpg", "A"), dir.file("b.jpg", "B"));
    let first_bin = bin(&dir);
    let mut s = Session::new();
    s.trash = first_bin.clone();
    let (ifar, inear) = (add(&mut s, &far), add(&mut s, &near));
    let mut plan = TrashPlan::new(&s, &[PhotoId(ifar), PhotoId(inear)], C).unwrap();
    let survey = plan.survey(&never, None);
    assert_eq!(survey.no_trash_ids(&plan), vec![ifar], "known before anything moves");
    plan.resolve(&s, &survey).unwrap();
    let r = plan.work(survey, &HashSet::new(), &never, None, &RealFs).finish(&mut s, C).unwrap();
    assert_eq!(nas_calls(&first_bin), 0, "{:?}", first_bin.calls.lock().unwrap());
    assert_eq!(r["noTrash"], json!([ifar]), "{r}");
    assert!(exists(&far) && has(&s, ifar) && !exists(&near) && !has(&s, inear));
    // erasing: one attempt for the folder confirms it has no Trash, then the file is erased
    let dir = Scratch::new("ask-first-erase");
    let (far, near) = (dir.file("nas/a.jpg", "A"), dir.file("b.jpg", "B"));
    let second_bin = bin(&dir);
    let mut s = Session::new();
    s.trash = second_bin.clone();
    let (ifar, inear) = (add(&mut s, &far), add(&mut s, &near));
    let r = job(&mut s, &[ifar, inear], &[ifar], &RealFs).unwrap();
    assert_eq!((r["trashed"].as_u64(), r["erased"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!(nas_calls(&second_bin), 1);
    assert!(!exists(&far) && !exists(&near));
    // one step brings both photos back: the trashed file too, the erased one shown as missing
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ifar) && has(&s, inear) && exists(&near) && !exists(&far));
}

#[test]
fn a_cancelled_job_keeps_the_photos_it_did_not_reach() {
    let dir = Scratch::new("cancelled");
    let paths: Vec<String> = (1..=3).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let mut ids: Vec<PhotoId> = paths.iter().map(|p| PhotoId(add(&mut s, p))).collect();
    let demo = s.catalog.alloc_photo_id();
    let photo = Photo::new(demo, Source::Demo { scene: 1 }, "demo.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    ids.push(demo);
    let steps = s.undo.len();
    let mut plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let stop = AtomicBool::new(false);
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    stop.store(true, Ordering::Relaxed);
    let r = plan.work(survey, &HashSet::new(), &stop, None, &RealFs).finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["removed"].as_u64(), r["stopped"].as_u64()), (Some(0), Some(ids.len() as u64)), "{r}");
    assert!(paths.iter().all(|p| exists(p)) && ids.iter().all(|id| has(&s, id.0)));
    assert_eq!(s.undo.len(), steps, "no step to undo");
}

#[test]
fn a_job_finished_in_another_library_puts_the_files_back() {
    let dir = Scratch::new("other-library");
    let paths: Vec<String> = (1..=2).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let ids: Vec<PhotoId> = paths.iter().map(|p| PhotoId(add(&mut s, p))).collect();
    let never = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &never, None, &RealFs);
    assert!(paths.iter().all(|p| !exists(p)), "the files moved");
    let mut other = Session::new();
    other.media.availability.run_in_background(Arc::new(|| {}));
    cache_missing(&s, &paths);
    cache_missing(&other, &paths);
    let e = work.finish(&mut other, "photo.trashFiles").unwrap_err().to_string();
    assert!(e.contains("they were put back"), "{e}");
    assert!(paths.iter().all(|p| exists(p)) && in_bin(&dir).is_empty());
    assert!(paths.iter().all(|p| !s.media.availability.is_gone(p) && other.media.availability.is_gone(p)));
}

#[test]
fn a_photo_changed_while_its_file_moved_gets_its_file_back() {
    let dir = Scratch::new("changed");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    // a photo whose file is gone (it would just leave), found again meanwhile (Find Missing)
    let gone = add(&mut s, &dir.at("gone.jpg"));
    let never = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &[PhotoId(ia), PhotoId(ib), PhotoId(gone)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &never, None, &RealFs);
    // meanwhile the photos were pointed at other files
    s.commit("Relink", Op::SetFile { id: PhotoId(ia), file_name: "z.jpg".into(), source: Source::File { path: dir.at("z.jpg") } }).unwrap();
    let found = dir.file("found/gone.jpg", "G");
    s.commit(
        "Relink",
        Op::Relink { id: PhotoId(gone), file_name: "gone.jpg".into(), source: Source::File { path: found.clone() }, format: None, kind: None },
    )
    .unwrap();
    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["removed"].as_u64(), r["missing"].as_u64()), (Some(1), Some(0)), "the found photo stays and is not counted as gone: {r}");
    assert!(has(&s, ia) && exists(&a), "it stays, and its file is back");
    assert!(has(&s, gone) && exists(&found));
    assert!(!has(&s, ib) && !exists(&b));
    assert!(r["failed"][0]["why"].as_str().unwrap().contains("changed in the library"), "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(2), "{r}");
}

#[test]
fn a_new_file_at_an_emptied_path_does_not_cost_the_trashed_file_its_undo_record() {
    let dir = Scratch::new("written-over");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let never = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &never, None, &RealFs);
    assert!(!exists(&a), "the run emptied the path");
    // meanwhile something wrote a new file there and added a photo of it (a denoise or a merge
    // output: the commands that name a file after a photo wait for the run)
    std::fs::write(&a, "NEW").unwrap();
    let other = add(&mut s, &a);
    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!(
        (r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64()),
        (Some(1), Some(1), Some(0)),
        "the file could not come back: {r}"
    );
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "NEW", "the new file is never replaced");
    assert!(has(&s, other) && !has(&s, ia));
    assert!(dir.0.join("bin/1-a.jpg").exists());
    let undone = s.execute("edit.undo", &json!({})).unwrap()["undone"].as_str().unwrap().to_string();
    assert!(has(&s, ia));
    assert!(undone.contains("1 file could not be put back"), "the undo step still holds the trashed file: {undone}");
    assert!(dir.0.join("bin/1-a.jpg").exists());
}

#[test]
fn a_file_that_cannot_come_back_keeps_its_sidecar_in_the_trash_with_it() {
    let dir = Scratch::new("written-over-sidecar");
    let (a, side) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let never = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &never, None, &RealFs);
    assert!(!exists(&a) && !exists(&side));
    std::fs::write(&a, "NEW").unwrap();
    let other = add(&mut s, &a);
    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["trashed"].as_u64(), r["shared"].as_u64()), (Some(2), Some(0)), "{r}");
    assert!(!exists(&side), "the sidecar is not put back beside a file that is not the photo's: {r}");
    assert_eq!(in_bin(&dir), vec!["1-a.jpg", "2-a.xmp"]);
    assert!(has(&s, other));
    let undone = s.execute("edit.undo", &json!({})).unwrap()["undone"].as_str().unwrap().to_string();
    assert!(undone.contains("1 file could not be put back"), "{undone}");
    assert!(exists(&side), "undo puts the sidecar back: it is its own file's step");
}

#[test]
fn a_file_a_photo_added_meanwhile_uses_goes_back_with_its_sidecar() {
    let dir = Scratch::new("added-meanwhile");
    let (a, side) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let never = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &never, None, &RealFs);
    let other = add(&mut s, &a);
    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(has(&s, other) && !has(&s, ia));
    assert!(exists(&a) && exists(&side) && in_bin(&dir).is_empty());
}

#[test]
fn a_shared_original_stays_when_undo_retries_its_sidecar_and_redo_runs() {
    let dir = Scratch::new("shared-sidecar-retry");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "old"));
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &a));
    let never = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work_real(survey, &HashSet::new(), &never, None);
    let shared = add(&mut s, &a);
    std::fs::write(&sidecar, "new").unwrap();

    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["trashed"].as_u64(), r["shared"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(r["failed"][0]["why"].as_str().unwrap().contains("1 file could not be put back"), "{r}");
    assert!(exists(&a) && has(&s, shared));
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "new");
    std::fs::remove_file(&sidecar).unwrap();

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "old");
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(exists(&a) && exists(&sidecar) && has(&s, shared));
    assert!(!has(&s, id.0) && in_bin(&dir).is_empty());
}

#[test]
fn sidecars_of_many_photos_in_one_folder_go_with_them() {
    let dir = Scratch::new("many-sidecars");
    let mut s = session(&dir);
    let mut ids = Vec::new();
    let mut sidecars = Vec::new();
    for i in 0..9 {
        ids.push(add(&mut s, &dir.file(&format!("f/p{i}.jpg"), "x")));
        sidecars.push(dir.file(&format!("f/p{i}.{}", if i == 8 { "XMP" } else { "xmp" }), "<xmp/>"));
    }
    // a raw and a JPEG of the library that share one sidecar, both going
    ids.push(add(&mut s, &dir.file("f/IMG_1.cr2", "R")));
    ids.push(add(&mut s, &dir.file("f/IMG_1.jpg", "J")));
    sidecars.push(dir.file("f/IMG_1.xmp", "<xmp/>"));
    // a JPEG whose stem sidecar may be the DNG's beside it (not in the library)
    ids.push(add(&mut s, &dir.file("f/shared.jpg", "S")));
    let (dng, shared) = (dir.file("f/shared.dng", "D"), dir.file("f/shared.xmp", "<xmp/>"));
    let counting = Counting::default();
    let r = job(&mut s, &ids, &[], &counting).unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["sidecarsLeft"].as_u64()), (Some(12), Some(22), Some(1)), "{r}");
    assert!(sidecars.iter().all(|p| !exists(p)), "each sidecar went once");
    assert!(exists(&shared) && exists(&dng));
    assert_eq!(counting.is_file.load(Ordering::Relaxed), 0, "the folder was listed, not probed per photo");
    assert!(in_bin(&dir).iter().any(|name| name.ends_with("-p8.XMP")), "the exact spelling goes to the Trash");
    // and they all come back
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(sidecars.iter().all(|p| exists(p)));
}

#[test]
fn commands_that_move_files_or_undo_wait_for_a_trash_job() {
    let dir = Scratch::new("wait");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    select(&mut s, &[ib]);
    // something to redo
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let rename = json!({"template": "x-{name}"});
    let photos = dir.0.join("photos").to_string_lossy().to_string();
    let bin_dir = dir.0.join("bin").to_string_lossy().to_string();
    let commands = [
        ("photo.rename", rename.clone()),
        ("edit.undo", json!({})),
        ("edit.redo", json!({})),
        ("folder.rename", json!({"path": photos, "name": "renamed"})),
        ("folder.move", json!({"path": photos, "into": bin_dir})),
        ("photo.moveToFolder", json!({"folder": bin_dir, "ids": [ib]})),
        ("photo.convertToDng", json!({"ids": [ib]})),
        ("photo.relink", json!({"id": ib, "path": a})),
        ("library.findMissing", json!({"found": [], "missing": [], "ambiguous": []})),
        ("library.findMissing", json!({"folder": dir.at("absent")})),
        // (a copy made while a run works would share a file that run is about to erase)
        ("photo.virtualCopy", json!({"ids": [ib]})),
        // (a new file named for the photo may be written where a file of the run was)
        ("photo.duplicate", json!({"ids": [ib]})),
        ("photo.editExternal", json!({"ids": [ib]})),
    ];
    for (command, params) in &commands {
        let e = s.execute(command, params).unwrap_err().to_string();
        assert!(e.contains("being moved to the Trash"), "{command}: {e}");
    }
    let stacks = (s.undo.len(), s.redo.len());
    assert!(s.undo_step().is_err());
    assert!(s.redo_step().is_err());
    assert_eq!((s.undo.len(), s.redo.len()), stacks);
    assert!(exists(&a) && exists(&b));
    drop(plan);
    s.execute("photo.rename", &rename).unwrap();
    assert!(!exists(&b), "renamed");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&b));
}

#[test]
fn permanent_catalog_deletions_wait_for_the_trash_lease() {
    let dir = Scratch::new("catalog-delete-lease");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    run(&mut s, "photo.delete", &[ib], json!({})).unwrap();
    select(&mut s, &[ia]);
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let steps = s.undo.len();

    for (command, params) in [
        ("photo.deletePermanently", json!({"ids": [ia]})),
        ("library.emptyRecentlyDeleted", json!({})),
        ("library.emptyRecentlyDeleted", json!({"files": "keep"})),
    ] {
        let error = s.execute(command, &params).unwrap_err().to_string();
        assert!(error.contains("being moved to the Trash"), "{command}: {error}");
    }
    assert!(has(&s, ia) && s.catalog.photo(PhotoId(ib)).unwrap().deleted);
    assert_eq!(s.undo.len(), steps);

    drop(plan);
    s.execute("photo.deletePermanently", &json!({"ids": [ia]})).unwrap();
    s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap();
    assert!(!has(&s, ia) && !has(&s, ib));
    assert!(exists(&a) && exists(&b) && in_bin(&dir).is_empty());
}

#[test]
fn a_work_dropped_without_finish_puts_its_files_back_and_frees_the_lease() {
    let dir = Scratch::new("dropped");
    let a = dir.file("a.jpg", "A");
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let ia = add(&mut s, &a);
    let mut plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let never = AtomicBool::new(false);
    let survey = plan.survey(&never, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &never, None, &RealFs);
    assert!(!exists(&a) && !exists(&sidecar), "the files are in the Trash while the work waits");
    assert!(TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").is_err(), "and the lease is held");
    cache_missing(&s, std::slice::from_ref(&a));
    // (the job's result was never collected: the app quit, or its thread panicked)
    drop(work);
    assert!(exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty(), "back where they were");
    assert!(!s.media.availability.is_gone(&a));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
    assert!(has(&s, ia), "the photo never left the library");
    assert!(TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").is_ok(), "the lease is free again");
}

#[test]
fn a_work_on_the_real_disk_says_what_it_did_not_reach_and_puts_its_files_back_when_told_to() {
    let dir = Scratch::new("put-back");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let ids = [PhotoId(add(&mut s, &a)), PhotoId(add(&mut s, &b))];
    let stop = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work_real(survey, &HashSet::new(), &stop, None);
    assert_eq!(work.stopped(), 0);
    assert!(!exists(&a) && !exists(&b) && !exists(&sidecar), "everything is in the Trash");
    cache_missing(&s, &[a.clone(), b.clone()]);
    assert_eq!(work.put_back(), None, "and comes back without a note");
    assert!(exists(&a) && exists(&b) && exists(&sidecar) && in_bin(&dir).is_empty());
    assert!(!s.media.availability.is_gone(&a) && !s.media.availability.is_gone(&b));
    assert!(ids.iter().all(|id| has(&s, id.0)), "no photo left the library");
    assert!(TrashPlan::new(&s, &ids, "photo.trashFiles").is_ok(), "the lease is free again");
    // stopped before the work: every photo is one it did not reach
    let mut plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    stop.store(true, Ordering::Relaxed);
    assert_eq!(plan.work_real(survey, &HashSet::new(), &stop, None).stopped(), 2);
    assert!(exists(&a) && exists(&b));
}

#[test]
fn a_second_job_is_refused_while_one_holds_the_lease() {
    let dir = Scratch::new("lease");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    let first = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let second = TrashPlan::new(&s, &[PhotoId(ib)], "photo.trashFiles");
    assert!(second.err().is_some_and(|e| e.to_string().contains("already being moved")));
    let e = run(&mut s, "photo.trashFiles", &[ib], json!({})).unwrap_err().to_string();
    assert!(e.contains("already being moved"), "{e}");
    assert!(exists(&b));
    drop(first);
    trash(&mut s, &[ib]);
    assert!(!exists(&b));
}

#[test]
fn a_file_that_did_not_come_back_is_tried_again_at_the_next_undo() {
    let dir = Scratch::new("retry");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let ids = [add(&mut s, &a), add(&mut s, &b)];
    trash(&mut s, &ids);
    // something is in a's place for now
    std::fs::write(&a, "IN THE WAY").unwrap();
    let undone = s.execute("edit.undo", &json!({})).unwrap()["undone"].as_str().unwrap().to_string();
    assert!(undone.contains("1 file could not be put back"), "{undone}");
    assert!(exists(&b));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "IN THE WAY", "redo leaves what is not the photo's");
    // the way is clear now: the next undo brings a back too
    std::fs::remove_file(&a).unwrap();
    let undone = s.execute("edit.undo", &json!({})).unwrap()["undone"].as_str().unwrap().to_string();
    assert_eq!(undone, "Move 2 Photos' Files to Trash", "nothing left to say");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
    assert!(exists(&b) && in_bin(&dir).is_empty());
}

#[test]
fn a_trash_step_is_never_folded_into_another_undo_step() {
    let dir = Scratch::new("merge");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    let other = add(&mut s, &dir.file("b.jpg", "B"));
    trash(&mut s, &[id]);
    select(&mut s, &[other]);
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    let steps = s.undo.len();
    // (what a background import does with the steps made while it ran)
    s.merge_undo(2, "Add Photos");
    assert_eq!(s.undo.len(), steps, "left as they were");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, id) && exists(&a), "undo still brings the file back");
}

#[test]
fn redo_never_erases_and_duplicate_ids_are_one_photo() {
    let dir = Scratch::new("redo-far-disk");
    let far = dir.file("nas/b.jpg", "B");
    let mut s = session(&dir);
    let id = add(&mut s, &far);
    try_erasing(&mut s, &[id, id]).unwrap();
    assert!(!exists(&far));
    s.execute("edit.undo", &json!({})).unwrap();
    // the person put a file there again (from a backup)
    std::fs::write(&far, "RESTORED").unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!has(&s, id));
    assert_eq!(std::fs::read_to_string(&far).unwrap(), "RESTORED", "redo touches no file it did not put back itself");
}

// ---- What the check of those fixes found

#[test]
fn a_sidecar_named_for_the_whole_file_stays_when_it_may_be_another_file_s() {
    let dir = Scratch::new("whole-name");
    // IMG_1.heic.xmp is IMG_1.heic's by its whole name and IMG_1.heic.jpg's by its stem
    let (heic, jpg, xmp) = (dir.file("a/IMG_1.heic", "H"), dir.file("a/IMG_1.heic.jpg", "J"), dir.file("a/IMG_1.heic.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let (ih, ij) = (add(&mut s, &heic), add(&mut s, &jpg));
    let r = trash(&mut s, &[ih]);
    assert_eq!((r["trashed"].as_u64(), r["sidecarsLeft"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(exists(&xmp) && exists(&jpg) && !exists(&heic));
    s.execute("edit.undo", &json!({})).unwrap();
    // …and the other way round
    let r = trash(&mut s, &[ij]);
    assert_eq!((r["trashed"].as_u64(), r["sidecarsLeft"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(exists(&xmp) && exists(&heic) && !exists(&jpg));
    // with the last of them it goes
    let r = trash(&mut s, &[ih]);
    assert_eq!(r["trashed"], 2, "{r}");
    assert!(!exists(&xmp));
}

#[cfg(unix)]
#[test]
fn a_file_that_can_t_be_looked_at_is_not_taken_for_gone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("no-access");
    let a = dir.file("closed/a.jpg", "A");
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    let folder = dir.0.join("photos/closed");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
    // restored even if the test panics, so the scratch folder can be removed
    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _restore = Restore(folder.clone());
    // running as root ignores permissions: nothing to check there
    if std::fs::metadata(&a).is_ok() {
        lightcraft_testkit::skip!(System, "a folder with no permissions can still be read (running as root)");
        return;
    }
    let r = try_trash(&mut s, &[id]);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    let e = r.unwrap_err().to_string();
    assert!(e.contains("can't be read"), "{e}");
    assert!(has(&s, id) && exists(&a), "the photo stays: nothing says its file is gone");
}

#[test]
fn a_file_a_redo_could_not_take_is_taken_at_the_next_redo() {
    let dir = Scratch::new("redo-again");
    let a = dir.file("a.jpg", "A");
    let mut s = Session::new();
    let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    s.trash = Arc::new(FolderBin { dir: dir.0.join("bin"), closed: closed.clone(), ..FolderBin::default() });
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    s.execute("edit.undo", &json!({})).unwrap();
    // the Trash can't take it at this redo: it says so, and the file stays
    closed.store(true, std::sync::atomic::Ordering::Relaxed);
    let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
    assert!(redone.contains("1 file could not be moved to the Trash"), "{redone}");
    assert!(exists(&a) && !has(&s, id));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&a) && has(&s, id));
    // the next redo takes it, as the first one meant to
    closed.store(false, std::sync::atomic::Ordering::Relaxed);
    let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
    assert_eq!(redone, "Move Photo's Files to Trash");
    assert!(!exists(&a) && !has(&s, id));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&a) && in_bin(&dir).is_empty());
}

#[test]
fn a_sidecar_two_photos_leave_behind_is_counted_once() {
    let dir = Scratch::new("left-once");
    let (raw, jpg) = (dir.file("IMG_1.dng", "R"), dir.file("IMG_1.jpg", "J"));
    let (_mov, shared) = (dir.file("IMG_1.mov", "V"), dir.file("IMG_1.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ids = [add(&mut s, &raw), add(&mut s, &jpg)];
    let r = trash(&mut s, &ids);
    assert_eq!(r["removed"], 2, "{r}");
    assert!(exists(&shared), "the video may use it");
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
}

#[test]
fn nothing_going_is_no_error_when_a_photo_is_named_for_a_disk_without_a_trash() {
    for locked_first in [false, true] {
        let dir = Scratch::new(if locked_first { "nothing-a" } else { "nothing-b" });
        let (far, locked) = (dir.file("nas/b.jpg", "B"), dir.file("locked.jpg", "L"));
        let mut s = session(&dir);
        let (ib, il) = (add(&mut s, &far), add(&mut s, &locked));
        let steps = s.undo.len();
        let r = trash(&mut s, &if locked_first { [il, ib] } else { [ib, il] });
        assert_eq!(r["removed"], 0, "{r}");
        assert_eq!(r["noTrash"], json!([ib]), "{r}");
        assert_eq!(r["failed"][0]["id"], il, "{r}");
        assert!(has(&s, ib) && has(&s, il) && exists(&far) && exists(&locked));
        assert_eq!(s.undo.len(), steps, "nothing to undo");
    }
}

#[test]
fn undo_does_not_put_back_another_file_that_took_the_name_in_the_trash() {
    let dir = Scratch::new("swapped");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    trash(&mut s, &[ia]);
    // the Trash was emptied, and a different file got the same name there
    let name = dir.0.join("bin/1-a.jpg");
    std::fs::remove_file(&name).unwrap();
    std::fs::write(&name, "SOMETHING ELSE").unwrap();
    let undone = s.execute("edit.undo", &json!({})).unwrap()["undone"].as_str().unwrap().to_string();
    assert!(has(&s, ia), "the photo is back in the library");
    assert!(!exists(&a), "its file is not");
    assert_eq!(std::fs::read_to_string(&name).unwrap(), "SOMETHING ELSE", "the other file is still in the Trash");
    assert!(undone.contains("could not be put back"), "{undone}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_trash_folder_whose_name_is_not_text_still_takes_files_and_gives_them_back() {
    use std::os::unix::ffi::OsStringExt;
    let dir = Scratch::new("bytes");
    let odd = dir.0.join(std::ffi::OsString::from_vec(vec![b'b', 0xff, b'n']));
    std::fs::create_dir_all(&odd).unwrap();
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = Session::new();
    s.trash = Arc::new(FolderBin { dir: odd, ..FolderBin::default() });
    let ia = add(&mut s, &a);
    let r = trash(&mut s, &[ia]);
    assert_eq!(r["trashed"], 2, "{r}");
    assert!(!exists(&a) && !exists(&sidecar));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ia) && exists(&a) && exists(&sidecar));
    // redo, then undo again
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!has(&s, ia) && !exists(&a) && !exists(&sidecar));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ia) && exists(&a) && exists(&sidecar));
}

#[test]
fn a_file_another_photo_that_may_not_be_erased_uses_is_not_erased() {
    for allowed_first in [true, false] {
        let dir = Scratch::new(if allowed_first { "erase-one-a" } else { "erase-one-b" });
        let file = dir.file("nas/a.jpg", "A");
        let mut s = session(&dir);
        let (one, two) = (add(&mut s, &file), add(&mut s, &file));
        let (allowed, other) = if allowed_first { (one, two) } else { (two, one) };
        let r = job(&mut s, &[one, two], &[allowed], &RealFs).unwrap();
        assert_eq!((r["removed"].as_u64(), r["shared"].as_u64(), r["erased"].as_u64()), (Some(1), Some(1), Some(0)), "{r}");
        assert!(exists(&file), "the other photo still uses the file");
        assert!(!has(&s, allowed) && has(&s, other));
        assert_eq!(r["noTrash"], json!([other]), "{r}");
    }
}

#[test]
fn a_file_all_the_photos_that_use_it_may_erase_is_erased_once() {
    let dir = Scratch::new("erase-both");
    let file = dir.file("nas/a.jpg", "A");
    let mut s = session(&dir);
    let (one, two) = (add(&mut s, &file), add(&mut s, &file));
    let r = job(&mut s, &[one, two], &[one, two], &RealFs).unwrap();
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64()), (Some(2), Some(1)), "{r}");
    assert!(!exists(&file) && !has(&s, one) && !has(&s, two));
}

/// A Trash that stops the work when a file is erased.
struct CancelOnErase {
    inner: FolderBin,
    cancel: Arc<AtomicBool>,
}

impl Bin for CancelOnErase {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        self.inner.trash(path)
    }
    fn trash_here(&self, folder: &Path) -> TrashHere {
        self.inner.trash_here(folder)
    }
    fn erase(&self, path: &Path) -> std::io::Result<()> {
        let erased = std::fs::remove_file(path);
        self.cancel.store(true, Ordering::Relaxed);
        erased
    }
}

#[test]
fn a_stop_after_a_file_was_erased_lets_the_other_photos_of_that_file_leave() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("erase-stop");
    let file = dir.file("nas/a.jpg", "A");
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = Session::new();
    s.trash = Arc::new(CancelOnErase { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, cancel: cancel.clone() });
    let (one, two) = (add(&mut s, &file), add(&mut s, &file));
    let ids = [PhotoId(one), PhotoId(two)];
    let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    plan.resolve(&s, &survey).unwrap();
    let erase: HashSet<PhotoId> = ids.iter().copied().collect();
    let r = plan.work(survey, &erase, &cancel, None, &RealFs).finish(&mut s, C).unwrap();
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64(), r["stopped"].as_u64()), (Some(2), Some(1), Some(0)), "{r}");
    assert!(!exists(&file) && !has(&s, one) && !has(&s, two));
}

/// A Trash that can't erase a file the first time it is asked.
struct EraseFailsOnce {
    inner: FolderBin,
    asked: AtomicBool,
}

impl Bin for EraseFailsOnce {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        self.inner.trash(path)
    }
    fn erase(&self, path: &Path) -> std::io::Result<()> {
        if self.asked.swap(true, Ordering::Relaxed) { std::fs::remove_file(path) } else { Err(std::io::Error::other("busy")) }
    }
}

#[test]
fn a_file_that_stayed_with_its_photo_is_not_erased_for_another_photo_of_it() {
    let dir = Scratch::new("erase-failed");
    let file = dir.file("nas/a.jpg", "A");
    let mut s = Session::new();
    s.trash = Arc::new(EraseFailsOnce { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, asked: AtomicBool::new(false) });
    let (one, two) = (add(&mut s, &file), add(&mut s, &file));
    let r = job(&mut s, &[one, two], &[one, two], &RealFs).unwrap();
    assert_eq!(r["failed"][0]["id"], one, "{r}");
    assert!(has(&s, one) && !has(&s, two) && exists(&file), "the photo that stayed still has its file: {r}");
}

#[test]
fn redo_leaves_a_different_file_put_at_the_photo_s_place() {
    let dir = Scratch::new("redo-swapped");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    s.execute("edit.undo", &json!({})).unwrap();
    // another file, not the photo's, is at its place now
    std::fs::remove_file(&a).unwrap();
    std::fs::write(&a, "ANOTHER FILE ENTIRELY").unwrap();
    for _ in 0..2 {
        let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
        assert!(redone.contains("could not be moved to the Trash"), "{redone}");
        assert!(!has(&s, id));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "ANOTHER FILE ENTIRELY");
        assert!(in_bin(&dir).is_empty(), "{:?}", in_bin(&dir));
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(has(&s, id));
    }
}

#[test]
fn redo_takes_a_file_whose_sidecar_was_rewritten_since_undo() {
    let dir = Scratch::new("redo-sidecar");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    s.execute("edit.undo", &json!({})).unwrap();
    std::fs::write(&sidecar, "<xmp>rewritten by another app</xmp>").unwrap();
    let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
    assert_eq!(redone, "Move Photo's Files to Trash");
    assert!(!has(&s, id) && !exists(&a) && !exists(&sidecar));
    assert_eq!(in_bin(&dir).len(), 2);
}

#[cfg(unix)]
#[test]
fn a_sidecar_left_behind_under_two_spellings_is_counted_once() {
    let dir = Scratch::new("left-spellings");
    let (raw, jpg) = (dir.file("IMG_1.dng", "R"), dir.file("img_1.jpg", "J"));
    let (_mov, shared) = (dir.file("IMG_1.mov", "V"), dir.file("IMG_1.xmp", "<xmp/>"));
    // the same file under another spelling (a disk that ignores case has it already)
    if let Err(e) = std::fs::hard_link(&shared, dir.at("img_1.xmp")) {
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists, "{e}");
    }
    let mut s = session(&dir);
    let ids = [add(&mut s, &raw), add(&mut s, &jpg)];
    let r = trash(&mut s, &ids);
    assert_eq!(r["removed"], 2, "{r}");
    assert!(exists(&shared), "the video may use it");
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
}

/// Waits (up to a deadline, no fixed sleeps) until `cond` holds.
fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn cache_missing(s: &Session, paths: &[String]) {
    assert!(s.media.availability.sweep(paths.to_vec()));
    wait_for("the sweep", || paths.iter().all(|path| s.media.availability.is_gone(path)));
}

#[test]
fn an_undo_that_puts_a_file_back_says_so_to_the_availability_cache() {
    let dir = Scratch::new("avail");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    // the sweep finds the file gone
    cache_missing(&s, std::slice::from_ref(&a));
    // an undo that can't put it back leaves that alone
    std::fs::write(&a, "IN THE WAY").unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.media.availability.is_gone(&a), "nothing was put back");
    s.execute("edit.redo", &json!({})).unwrap();
    std::fs::remove_file(&a).unwrap();
    let before = s.media.availability.gone_generation();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&a));
    assert!(!s.media.availability.is_gone(&a), "the file is there now, whatever the sweep said");
    assert_ne!(s.media.availability.gone_generation(), before, "what the grid shows is redrawn");
}

#[cfg(unix)]
#[test]
fn undo_restores_a_dangling_symlink_and_reports_its_photo_missing() {
    let dir = Scratch::new("undo-dangling-link");
    let target = dir.file("target.jpg", "A");
    std::fs::create_dir(dir.at("real")).unwrap();
    std::os::unix::fs::symlink(dir.at("real"), dir.at("linked")).unwrap();
    let origin = dir.at("real/a.jpg");
    let linked = dir.at("linked/a.jpg");
    std::os::unix::fs::symlink(&target, &origin).unwrap();
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    s.media.availability.found(&linked);
    let id = add(&mut s, &linked);
    assert_eq!(trash(&mut s, &[id])["trashed"], 1);
    std::fs::remove_file(&target).unwrap();
    cache_missing(&s, std::slice::from_ref(&origin));

    assert_eq!(s.execute("edit.undo", &json!({})).unwrap()["undone"], "Move Photo's Files to Trash");
    assert!(has(&s, id));
    assert_eq!(std::fs::read_link(&linked).unwrap(), PathBuf::from(target));
    assert!(s.media.availability.is_gone(&origin));
    assert!(s.media.availability.is_offline(&linked));

    assert_eq!(s.execute("edit.redo", &json!({})).unwrap()["redone"], "Move Photo's Files to Trash");
    assert!(!has(&s, id) && std::fs::symlink_metadata(&linked).is_err());
    assert_eq!(in_bin(&dir).len(), 1);
}

/// A Trash that stops the work after a chosen file went to it.
struct CancelOnTrash {
    inner: FolderBin,
    cancel: Arc<AtomicBool>,
    after: u32,
}

impl Bin for CancelOnTrash {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        let moved = self.inner.trash(path);
        if *self.inner.next.lock().unwrap() == self.after {
            self.cancel.store(true, Ordering::Relaxed);
        }
        moved
    }
}

#[test]
fn a_stop_during_file_moves_leaves_and_counts_the_remaining_sidecars() {
    const C: &str = "photo.trashFiles";
    for after in [1, 2] {
        let dir = Scratch::new(if after == 1 { "stop-before-sidecars" } else { "stop-during-sidecars" });
        let original = dir.file("a.jpg", "A");
        let stem = dir.file("a.xmp", "stem");
        let full = dir.file("a.jpg.xmp", "full");
        let cancel = Arc::new(AtomicBool::new(false));
        let mut s = session(&dir);
        s.trash = Arc::new(CancelOnTrash { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, cancel: cancel.clone(), after });
        let id = PhotoId(add(&mut s, &original));
        let mut plan = TrashPlan::new(&s, &[id], C).unwrap();
        let survey = plan.survey(&cancel, None);
        plan.resolve(&s, &survey).unwrap();
        let r = plan.work_real(survey, &HashSet::new(), &cancel, None).finish(&mut s, C).unwrap();
        let left = [stem, full].iter().filter(|path| exists(path)).count();
        assert_eq!(left, (3 - after) as usize, "{r}");
        assert_eq!(r["sidecarsLeft"].as_u64(), Some(left as u64), "{r}");
        assert_eq!(r["trashed"].as_u64(), Some(after.into()), "{r}");
        assert!(!exists(&original) && !has(&s, id.0));
    }
}

#[cfg(unix)]
#[test]
fn a_stop_right_after_a_file_went_lets_its_other_spelling_leave_with_it() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("stop-link");
    let real = dir.file("real/b.jpg", "B");
    std::os::unix::fs::symlink(dir.0.join("photos/real"), dir.0.join("photos/link")).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = Session::new();
    s.trash = Arc::new(CancelOnTrash { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, cancel: cancel.clone(), after: 1 });
    s.media.availability.run_in_background(Arc::new(|| {}));
    let linked = dir.at("link/b.jpg");
    let (one, two) = (add(&mut s, &real), add(&mut s, &linked));
    let ids = [PhotoId(one), PhotoId(two)];
    let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    plan.resolve(&s, &survey).unwrap();
    let r = plan.work(survey, &HashSet::new(), &cancel, None, &RealFs).finish(&mut s, C).unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["stopped"].as_u64()), (Some(2), Some(1), Some(0)), "{r}");
    assert!(!has(&s, one) && !has(&s, two) && !exists(&real));
    cache_missing(&s, &[real.clone(), linked.clone()]);
    std::fs::write(&real, "IN THE WAY").unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.media.availability.is_gone(&real) && s.media.availability.is_gone(&linked));
    s.execute("edit.redo", &json!({})).unwrap();
    std::fs::remove_file(&real).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&real) && exists(&linked) && in_bin(&dir).is_empty());
    assert!(!s.media.availability.is_gone(&real) && !s.media.availability.is_gone(&linked));
}

#[cfg(target_os = "linux")]
#[test]
fn a_distinct_file_differing_only_in_case_does_not_bring_a_trashed_file_back() {
    let dir = Scratch::new("distinct-case");
    let (upper, lower) = (dir.file("IMG.jpg", "A"), dir.file("img.jpg", "B"));
    let mut s = session(&dir);
    let (one, two) = (add(&mut s, &upper), add(&mut s, &lower));
    let _ = trash(&mut s, &[one]);
    assert!(!exists(&upper) && exists(&lower));
    assert!(!has(&s, one) && has(&s, two));
}

#[cfg(target_os = "linux")]
#[test]
fn two_names_of_one_file_that_differ_in_letter_case_are_both_moved() {
    let dir = Scratch::new("hard-links");
    let (upper, lower) = (dir.file("IMG.jpg", "A"), dir.at("img.JPG"));
    std::fs::hard_link(&upper, &lower).unwrap();
    let mut s = session(&dir);
    let (one, two) = (add(&mut s, &upper), add(&mut s, &lower));
    let r = trash(&mut s, &[one, two]);
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64()), (Some(2), Some(2), Some(0)), "{r}");
    assert!(!exists(&upper) && !exists(&lower) && !has(&s, one) && !has(&s, two));
    assert_eq!(in_bin(&dir).len(), 2, "each entry went to the Trash");
}

/// A Trash that can't take a file the first time it is asked.
struct TrashFailsOnce {
    inner: FolderBin,
    asked: AtomicBool,
}

impl Bin for TrashFailsOnce {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        if self.asked.swap(true, Ordering::Relaxed) { self.inner.trash(path) } else { Err(BinError::Failed("busy".into())) }
    }
}

#[test]
fn a_file_that_could_not_go_to_the_trash_stays_with_its_photo_and_not_for_another_photo_of_it() {
    let dir = Scratch::new("trash-failed");
    let file = dir.file("a.jpg", "A");
    let mut s = Session::new();
    s.trash = Arc::new(TrashFailsOnce { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, asked: AtomicBool::new(false) });
    let (one, two) = (add(&mut s, &file), add(&mut s, &file));
    let r = trash(&mut s, &[one, two]);
    assert_eq!(r["failed"][0]["id"], one, "{r}");
    assert_eq!((r["removed"].as_u64(), r["shared"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(1), Some(0)), "{r}");
    assert!(has(&s, one) && !has(&s, two) && exists(&file), "the photo that stayed still has its file");
    assert!(in_bin(&dir).is_empty());
}

/// A disk without a Trash, reached through the link `photos/link`: the folder it leads to has no
/// Trash while it leads to `nas`. Erasing a file there turns the link to `to`.
#[cfg(unix)]
struct Retargeting {
    inner: FolderBin,
    link: PathBuf,
    to: PathBuf,
}

#[cfg(unix)]
impl Retargeting {
    fn without_trash(path: &Path) -> bool {
        std::fs::canonicalize(path).ok().is_some_and(|c| under(&c, "nas"))
    }
}

#[cfg(unix)]
impl Bin for Retargeting {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        if Retargeting::without_trash(path) { Err(BinError::NoTrash) } else { self.inner.trash(path) }
    }
    fn trash_here(&self, folder: &Path) -> TrashHere {
        if Retargeting::without_trash(folder) { TrashHere::No } else { TrashHere::Unknown }
    }
    fn erase(&self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)?;
        std::fs::remove_file(&self.link)?;
        std::os::unix::fs::symlink(&self.to, &self.link)
    }
}

#[cfg(unix)]
#[test]
fn a_folder_that_is_on_another_disk_by_now_is_not_erased_from() {
    let dir = Scratch::new("retarget");
    let (nas_a, nas_b) = (dir.file("nas/a.jpg", "A"), dir.file("nas/b.jpg", "B"));
    let disk_b = dir.file("disk/b.jpg", "B ON ANOTHER DISK");
    std::os::unix::fs::symlink(dir.0.join("photos/nas"), dir.0.join("photos/link")).unwrap();
    let mut s = Session::new();
    s.trash = Arc::new(Retargeting {
        inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() },
        link: dir.0.join("photos/link"),
        to: dir.0.join("photos/disk"),
    });
    let (ia, ib) = (add(&mut s, &dir.at("link/a.jpg")), add(&mut s, &dir.at("link/b.jpg")));
    // the first file is erased; the link then leads to a disk with a Trash, for the second
    let r = try_erasing(&mut s, &[ia, ib]).unwrap();
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64(), r["trashed"].as_u64()), (Some(2), Some(1), Some(1)), "{r}");
    assert!(!exists(&nas_a) && exists(&nas_b), "only what was erased on the disk without a Trash is gone");
    assert!(!exists(&disk_b), "the file on the disk with a Trash went there");
    assert_eq!(in_bin(&dir), vec!["1-b.jpg"], "it is in the Trash, not erased");
}

#[cfg(unix)]
#[test]
fn a_folder_link_retargeted_after_the_original_moves_keeps_both_sidecars() {
    struct RetargetAfterMove {
        inner: Arc<FolderBin>,
        link: PathBuf,
        to: PathBuf,
    }

    impl Bin for RetargetAfterMove {
        fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
            let at = self.inner.trash(path)?;
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::remove_file(&self.link).unwrap();
                std::os::unix::fs::symlink(&self.to, &self.link).unwrap();
            }
            Ok(at)
        }
    }

    for (tag, redo) in [("retarget-sidecar", false), ("retarget-sidecar-redo", true)] {
        let dir = Scratch::new(tag);
        let original = dir.file("original/a.jpg", "A");
        let old_sidecar = dir.file("original/a.xmp", "old");
        let other_sidecar = dir.file("other/a.xmp", "other");
        let link = dir.0.join("photos/link");
        std::os::unix::fs::symlink(dir.0.join("photos/original"), &link).unwrap();
        let mut s = session(&dir);
        let id = add(&mut s, &dir.at("link/a.jpg"));
        let inner = bin(&dir);
        if redo {
            s.trash = inner.clone();
            let r = trash(&mut s, &[id]);
            assert_eq!(r["trashed"], 2, "{r}");
            s.execute("edit.undo", &json!({})).unwrap();
        }
        s.trash = Arc::new(RetargetAfterMove { inner, link, to: dir.0.join("photos/other") });
        if redo {
            let result = s.execute("edit.redo", &json!({})).unwrap();
            assert!(result["redone"].as_str().unwrap().contains("1 file could not be moved"), "{result}");
        } else {
            let r = trash(&mut s, &[id]);
            assert_eq!(r["sidecarsLeft"], 1, "{r}");
        }
        assert!(!exists(&original) && !has(&s, id));
        assert_eq!(std::fs::read_to_string(&old_sidecar).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&other_sidecar).unwrap(), "other");
        assert_eq!(in_bin(&dir).len(), 1);
    }
}

#[cfg(unix)]
#[test]
fn a_retargeted_catalog_folder_does_not_redirect_rollback_undo_or_redo() {
    const C: &str = "photo.trashFiles";
    for rollback in [false, true] {
        let dir = Scratch::new(if rollback { "retarget-rollback" } else { "retarget-undo" });
        let original = dir.file("original/a.jpg", "A");
        let sidecar = dir.file("original/a.xmp", "old");
        dir.file("other/unrelated.jpg", "B");
        let link = dir.0.join("photos/link");
        std::os::unix::fs::symlink(dir.0.join("photos/original"), &link).unwrap();
        let linked = dir.at("link/a.jpg");
        let linked_sidecar = dir.at("link/a.xmp");
        let mut s = session(&dir);
        s.media.availability.run_in_background(Arc::new(|| {}));
        let id = PhotoId(add(&mut s, &linked));
        let mut plan = TrashPlan::new(&s, &[id], C).unwrap();
        let stop = AtomicBool::new(false);
        let survey = plan.survey(&stop, None);
        plan.resolve(&s, &survey).unwrap();
        let work = plan.work_real(survey, &HashSet::new(), &stop, None);
        cache_missing(&s, &[original.clone(), sidecar.clone(), linked.clone(), linked_sidecar.clone()]);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(dir.0.join("photos/other"), &link).unwrap();

        if rollback {
            assert_eq!(work.put_back(), None);
        } else {
            let r = work.finish(&mut s, C).unwrap();
            assert_eq!(r["trashed"], 2, "{r}");
            s.execute("edit.undo", &json!({})).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "A");
        assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "old");
        assert!(!exists(&linked) && !exists(&linked_sidecar));
        assert!(s.media.availability.is_gone(&linked) && s.media.availability.is_gone(&linked_sidecar));
        assert!(!s.media.availability.is_gone(&original) && !s.media.availability.is_gone(&sidecar));

        if !rollback {
            std::fs::write(&linked, "NEW").unwrap();
            std::fs::write(&linked_sidecar, "unchanged").unwrap();
            s.execute("edit.redo", &json!({})).unwrap();
            assert!(!exists(&original) && !exists(&sidecar));
            assert_eq!(std::fs::read_to_string(&linked).unwrap(), "NEW");
            assert_eq!(std::fs::read_to_string(&linked_sidecar).unwrap(), "unchanged");
            assert_eq!(in_bin(&dir).len(), 2);
        }
    }
}

#[cfg(unix)]
#[test]
fn erasing_a_file_keeps_it_for_a_link_elsewhere_that_leads_through_it() {
    let dir = Scratch::new("links-through");
    let (keeps, plain, entry) = (dir.file("nas/one/b.jpg", "B"), dir.file("nas/two/b.jpg", "B"), dir.file("nas/three/t/b.jpg", "T"));
    // A differently named link reaches the file through an intermediate link. Another link
    // reaches the same target as the selected symlink through an independent directory entry.
    std::fs::create_dir_all(dir.0.join("photos/other/one")).unwrap();
    std::fs::create_dir_all(dir.0.join("photos/other/three")).unwrap();
    std::os::unix::fs::symlink(&keeps, dir.at("other/one/hop.jpg")).unwrap();
    std::os::unix::fs::symlink("hop.jpg", dir.at("other/one/alias.jpg")).unwrap();
    let independent = dir.file("third/b.jpg", "I");
    std::os::unix::fs::symlink(&entry, dir.at("other/three/b.jpg")).unwrap();
    let through = dir.0.join("photos/nas/three/b.jpg");
    std::os::unix::fs::symlink(&entry, &through).unwrap();
    let mut s = session(&dir);
    let (link, _independent, _to_target) =
        (add(&mut s, &dir.at("other/one/alias.jpg")), add(&mut s, &independent), add(&mut s, &dir.at("other/three/b.jpg")));
    let (first, second, third) = (add(&mut s, &keeps), add(&mut s, &plain), add(&mut s, &through.to_string_lossy()));
    // the file a link elsewhere leads to stays, and so does the link's photo
    let r = try_erasing(&mut s, &[first]).unwrap();
    assert_eq!((r["removed"].as_u64(), r["shared"].as_u64(), r["erased"].as_u64()), (Some(1), Some(1), Some(0)), "{r}");
    assert!(exists(&keeps) && has(&s, link) && !has(&s, first));
    // an independent file of that name does not keep another
    let r = try_erasing(&mut s, &[second]).unwrap();
    assert_eq!((r["removed"].as_u64(), r["shared"].as_u64(), r["erased"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(!exists(&plain));
    // nor does a link that leads to the same target without passing through the entry
    let r = try_erasing(&mut s, &[third]).unwrap();
    assert_eq!((r["removed"].as_u64(), r["shared"].as_u64(), r["erased"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(std::fs::symlink_metadata(&through).is_err() && exists(&entry), "the link went, its target did not");
}

#[cfg(unix)]
#[test]
fn a_selected_photo_without_erase_approval_keeps_the_file_its_folder_now_reaches() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("erase-unapproved-retarget");
    let old = dir.file("nas/old/a.jpg", "OLD");
    let original = dir.file("nas/current/a.jpg", "A");
    let link = dir.at("nas/link");
    std::os::unix::fs::symlink(dir.at("nas/old"), &link).unwrap();
    let mut s = session(&dir);
    let approved = add(&mut s, &original);
    let unapproved = add(&mut s, &dir.at("nas/link/a.jpg"));
    let mut plan = TrashPlan::new(&s, &[PhotoId(approved), PhotoId(unapproved)], C).unwrap();
    let stop = AtomicBool::new(false);
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(dir.at("nas/current"), &link).unwrap();

    let r = plan.work_real(survey, &HashSet::from([PhotoId(approved)]), &stop, None).finish(&mut s, C).unwrap();
    assert_eq!((r["erased"].as_u64(), r["shared"].as_u64()), (Some(0), Some(1)), "{r}");
    assert!(has(&s, unapproved) && !has(&s, approved));
    assert_eq!(std::fs::read_to_string(dir.at("nas/link/a.jpg")).unwrap(), "A");
    assert!(exists(&old));
}

#[cfg(unix)]
#[test]
fn a_link_cycle_allows_an_unrelated_erase_and_can_later_protect_an_original() {
    let dir = Scratch::new("erase-link-cycle");
    let first = dir.file("nas/first.jpg", "FIRST");
    let original = dir.file("nas/original.jpg", "A");
    let alias = dir.at("cycle/alias.jpg");
    let hop = dir.at("cycle/hop.jpg");
    std::fs::create_dir_all(dir.at("cycle")).unwrap();
    std::os::unix::fs::symlink("hop.jpg", &alias).unwrap();
    std::os::unix::fs::symlink("alias.jpg", &hop).unwrap();
    let mut s = session(&dir);
    s.trash = Arc::new(Retargeting { inner: FolderBin::default(), link: PathBuf::from(hop), to: PathBuf::from(&original) });
    let ids = [add(&mut s, &first), add(&mut s, &original)];
    let survivor = add(&mut s, &alias);
    // a folder that loops back on itself: one photo recorded in it, one linked into it
    let looped = dir.at("looped");
    std::os::unix::fs::symlink("looped", &looped).unwrap();
    let inside = add(&mut s, &format!("{looped}/inside.jpg"));
    let link = dir.at("cycle/into-loop.jpg");
    std::os::unix::fs::symlink(format!("{looped}/target.jpg"), &link).unwrap();
    let linked = add(&mut s, &link);

    let r = try_erasing(&mut s, &ids).unwrap();
    assert_eq!((r["erased"].as_u64(), r["shared"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(!exists(&first) && exists(&original) && has(&s, survivor));
    assert!(has(&s, inside) && has(&s, linked));
    assert_eq!(std::fs::read_to_string(&alias).unwrap(), "A");
}

#[cfg(unix)]
#[test]
fn successive_erases_reuse_ordinary_entries_in_an_unchanged_folder() {
    use crate::trash_job::DEPENDENCY_ENTRY_READS;

    let dir = Scratch::new("erase-unchanged-folder");
    let mut s = session(&dir);
    let ids = ["a", "b", "c"].map(|name| add(&mut s, &dir.file(&format!("nas/{name}.jpg"), "erase")));
    let survivors: Vec<_> = (0..32).map(|i| add(&mut s, &dir.file(&format!("other/{i}.jpg"), "keep"))).collect();

    DEPENDENCY_ENTRY_READS.set(Some((PathBuf::from(dir.at("other")), 0)));
    let r = try_erasing(&mut s, &ids).unwrap();
    let (_, reads) = DEPENDENCY_ENTRY_READS.take().unwrap();
    assert_eq!(r["erased"], ids.len(), "{r}");
    assert!(survivors.iter().all(|id| has(&s, *id)));
    assert_eq!(reads, survivors.len(), "once per survivor across the whole job");
}

#[cfg(unix)]
#[test]
fn replacing_a_regular_file_with_a_link_after_the_first_erase_protects_its_target() {
    let dir = Scratch::new("erase-new-link");
    let first = dir.file("nas/first.jpg", "FIRST");
    let original = dir.file("nas/a.jpg", "A");
    let dependent = dir.file("other/regular.jpg", "OLD");
    let mut s = session(&dir);
    s.trash = Arc::new(Retargeting { inner: FolderBin::default(), link: PathBuf::from(&dependent), to: PathBuf::from(&original) });
    let ids = [add(&mut s, &first), add(&mut s, &original)];
    let survivor = add(&mut s, &dependent);
    let r = try_erasing(&mut s, &ids).unwrap();
    assert_eq!(r["erased"], 1, "{r}");
    assert!(!exists(&first) && has(&s, survivor));
    assert_eq!(std::fs::read_to_string(&dependent).unwrap(), "A");
}

#[cfg(unix)]
#[test]
fn a_link_retargeted_after_the_first_erase_can_keep_the_next_original() {
    for folder_link in [true, false] {
        let dir = Scratch::new(if folder_link { "erase-folder-link" } else { "erase-file-link" });
        let first = dir.file("nas/first.jpg", "FIRST");
        let original = dir.file("nas/a.jpg", "A");
        let old = dir.file("other/a.jpg", "OLD");
        let link = dir.at("link");
        let dependent = if folder_link { dir.at("link/a.jpg") } else { dir.at("alias.jpg") };
        let (from, to) = if folder_link {
            (dir.at("other"), dir.at("nas"))
        } else {
            // Retarget an intermediate link whose path the catalog does not store.
            std::os::unix::fs::symlink(&link, &dependent).unwrap();
            (old, original.clone())
        };
        std::os::unix::fs::symlink(from, &link).unwrap();
        let mut s = session(&dir);
        s.trash = Arc::new(Retargeting { inner: FolderBin::default(), link: PathBuf::from(link), to: PathBuf::from(to) });
        let first_id = add(&mut s, &first);
        let original_id = add(&mut s, &original);
        let dependent_id = add(&mut s, &dependent);

        let r = try_erasing(&mut s, &[first_id, original_id]).unwrap();
        assert_eq!((r["erased"].as_u64(), r["shared"].as_u64()), (Some(1), Some(1)), "{r}");
        assert!(!exists(&first) && !has(&s, first_id));
        assert!(exists(&original) && has(&s, dependent_id));
        assert_eq!(std::fs::read_to_string(&dependent).unwrap(), "A");
    }
}

#[cfg(unix)]
#[test]
fn a_selected_link_keeps_an_intermediate_entry_until_the_link_has_moved() {
    for link_first in [false, true] {
        let dir = Scratch::new(if link_first { "erase-dependency-cleared" } else { "erase-dependency-kept" });
        let unrelated = dir.file("nas/unrelated.jpg", "U");
        let original = dir.file("nas/original.jpg", "A");
        let hop = dir.at("nas/hop.jpg");
        let link = dir.at("nas/link.jpg");
        std::os::unix::fs::symlink("original.jpg", &hop).unwrap();
        std::os::unix::fs::symlink("hop.jpg", &link).unwrap();
        let mut s = session(&dir);
        let first = add(&mut s, &unrelated);
        let target = add(&mut s, &hop);
        let dependent = add(&mut s, &link);
        // The unrelated erase builds the index before either of the linked entries goes.
        let ids = if link_first { [first, dependent, target] } else { [first, target, dependent] };
        let r = try_erasing(&mut s, &ids).unwrap();
        assert_eq!(r["erased"], if link_first { 3 } else { 2 }, "{r}");
        assert_eq!(exists(&hop), !link_first);
        assert!(exists(&original));
        assert!(std::fs::symlink_metadata(&link).is_err());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_independent_hardlink_and_its_symlink_survive_erasing_the_other_name() {
    let dir = Scratch::new("erase-hardlink");
    let original = dir.file("nas/IMG.jpg", "A");
    let hardlink = dir.at("nas/img.JPG");
    let symlink = dir.at("alias.jpg");
    std::fs::hard_link(&original, &hardlink).unwrap();
    std::os::unix::fs::symlink(&hardlink, &symlink).unwrap();
    let mut s = session(&dir);
    let (original_id, hardlink_id, symlink_id) = (add(&mut s, &original), add(&mut s, &hardlink), add(&mut s, &symlink));
    let r = try_erasing(&mut s, &[original_id]).unwrap();
    assert_eq!(r["erased"], 1, "{r}");
    assert!(!exists(&original) && !has(&s, original_id));
    assert!(exists(&hardlink) && has(&s, hardlink_id));
    assert_eq!(std::fs::read_to_string(symlink).unwrap(), "A");
    assert!(has(&s, symlink_id));
}

#[cfg(target_os = "linux")]
#[test]
fn a_sidecar_whose_name_is_not_text_is_not_taken_for_one_that_is() {
    use std::os::unix::ffi::OsStringExt;
    let dir = Scratch::new("not-text");
    let mut s = session(&dir);
    let mut ids: Vec<u64> = (0..7).map(|i| add(&mut s, &dir.file(&format!("f/p{i}.jpg"), "x"))).collect();
    // the 8th photo has U+FFFD in its name: a sidecar with the byte 0xFF there reads the same lossy
    ids.push(add(&mut s, &dir.file("f/p\u{FFFD}.jpg", "x")));
    let odd = dir.0.join("photos/f").join(std::ffi::OsString::from_vec(b"p\xFF.xmp".to_vec()));
    std::fs::write(&odd, "<xmp/>").unwrap();
    let r = trash(&mut s, &ids);
    assert_eq!(r["removed"], 8, "{r}");
    assert!(std::fs::symlink_metadata(&odd).is_ok(), "it is another file's: it stays where it is");
    assert_eq!(in_bin(&dir).len(), 8, "{:?}", in_bin(&dir));
}

#[test]
fn a_photo_relinked_while_the_files_moved_stays_with_its_new_file() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("relinked");
    let (a, sidecar, b) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"), dir.file("b.jpg", "B"));
    let new = dir.file("n.jpg", "N");
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    let ids = [PhotoId(ia), PhotoId(ib)];
    let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &AtomicBool::new(false), None, &RealFs);
    assert!(!exists(&a) && !exists(&sidecar), "the files moved");
    // another command links the photo to another file before the work is committed
    s.commit(
        "Relink",
        Op::Relink { id: PhotoId(ia), file_name: "n.jpg".into(), source: Source::File { path: new.clone() }, format: None, kind: None },
    )
    .unwrap();
    let r = work.finish(&mut s, C).unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!(r["failed"][0]["id"], ia, "{r}");
    assert!(r["failed"][0]["why"].as_str().unwrap().contains("changed in the library"), "{r}");
    assert!(has(&s, ia) && !has(&s, ib), "only the photo that was not touched leaves");
    assert!(exists(&a) && exists(&sidecar) && exists(&new), "the old files are back, the new one never moved");
    assert!(!exists(&b));
    // undo brings the other photo back, and its file
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ib) && exists(&b) && exists(&a) && in_bin(&dir).is_empty());
    // two photos of one file, the first relinked: the second takes the file along
    let shared = dir.file("s.jpg", "S");
    let (one, two) = (add(&mut s, &shared), add(&mut s, &shared));
    let ids = [PhotoId(one), PhotoId(two)];
    let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work(survey, &HashSet::new(), &AtomicBool::new(false), None, &RealFs);
    s.commit(
        "Relink",
        Op::Relink { id: PhotoId(one), file_name: "n.jpg".into(), source: Source::File { path: new.clone() }, format: None, kind: None },
    )
    .unwrap();
    let r = work.finish(&mut s, C).unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(has(&s, one) && !has(&s, two) && !exists(&shared), "the file stays in the Trash with the photo that left");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, two) && exists(&shared));
}

#[test]
fn a_failed_rollback_counts_the_file_that_stayed_in_the_trash() {
    const C: &str = "photo.trashFiles";
    for relink in [false, true] {
        let dir = Scratch::new(if relink { "blocked-relink-rollback" } else { "blocked-delete-rollback" });
        let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"));
        let mut s = session(&dir);
        s.media.availability.run_in_background(Arc::new(|| {}));
        let id = PhotoId(add(&mut s, &a));
        let mut ids = vec![id];
        if relink {
            ids.push(PhotoId(add(&mut s, &dir.file("b.jpg", "B"))));
        }
        let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
        let never = AtomicBool::new(false);
        let survey = plan.survey(&never, None);
        plan.resolve(&s, &survey).unwrap();
        let work = plan.work_real(survey, &HashSet::new(), &never, None);
        cache_missing(&s, &[a.clone(), sidecar.clone()]);
        std::fs::write(&a, "NEW").unwrap();
        if relink {
            let new = dir.file("new.jpg", "N");
            s.commit("Relink", Op::SetFile { id, file_name: "new.jpg".into(), source: Source::File { path: new } }).unwrap();
        } else {
            let op = s.catalog.delete_photos_permanently_ops(&[id]);
            s.commit("Delete", op).unwrap();
        }
        let r = work.finish(&mut s, C).unwrap();
        assert_eq!(r["removed"].as_u64(), Some(u64::from(relink)), "{r}");
        assert_eq!(r["trashed"].as_u64(), Some(in_bin(&dir).len() as u64), "{r}");
        assert_eq!(r["failed"][0]["id"], id.0, "{r}");
        assert!(r["failed"][0]["why"].as_str().unwrap().contains("1 file could not be put back"), "{r}");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "NEW");
        assert!(exists(&sidecar));
        assert!(s.media.availability.is_gone(&a) && !s.media.availability.is_gone(&sidecar));
    }
}

#[test]
fn rollback_reports_originals_lost_from_the_trash_without_counting_them_as_trashed() {
    const C: &str = "photo.trashFiles";
    for swapped in [false, true] {
        let dir = Scratch::new(if swapped { "swapped-rollback" } else { "emptied-rollback" });
        let a = dir.file("a.jpg", "A");
        let sidecar = dir.file("a.xmp", "XMP");
        let mut s = session(&dir);
        let id = PhotoId(add(&mut s, &a));
        let mut plan = TrashPlan::new(&s, &[id], C).unwrap();
        let stop = AtomicBool::new(false);
        let survey = plan.survey(&stop, None);
        plan.resolve(&s, &survey).unwrap();
        let work = plan.work_real(survey, &HashSet::new(), &stop, None);
        let trashed = dir.0.join("bin/1-a.jpg");
        std::fs::remove_file(&trashed).unwrap();
        if swapped {
            std::fs::write(&trashed, "unrelated").unwrap();
        }
        s.commit("Delete", s.catalog.delete_photos_permanently_ops(&[id])).unwrap();

        let r = work.finish(&mut s, C).unwrap();
        assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(0), Some(0)), "{r}");
        assert!(r["failed"][0]["why"].as_str().unwrap().contains("1 file could not be put back"), "{r}");
        assert!(!exists(&a) && exists(&sidecar));
        if swapped {
            assert_eq!(std::fs::read_to_string(trashed).unwrap(), "unrelated");
        }
    }
}

#[test]
fn redo_leaves_the_sidecar_of_a_replaced_original_until_the_original_can_go() {
    let dir = Scratch::new("redo-replaced");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let aside = dir.at("a.aside");
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    s.execute("edit.undo", &json!({})).unwrap();
    // another file is at the original's place
    std::fs::rename(&a, &aside).unwrap();
    std::fs::write(&a, "ANOTHER FILE ENTIRELY").unwrap();
    let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
    assert!(redone.contains("2 files could not be moved to the Trash and stay where they were"), "{redone}");
    assert!(exists(&sidecar) && in_bin(&dir).is_empty(), "its sidecar stays with it");
    // the original is back as it was: now both go
    s.execute("edit.undo", &json!({})).unwrap();
    std::fs::remove_file(&a).unwrap();
    std::fs::rename(&aside, &a).unwrap();
    let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
    assert_eq!(redone, "Move Photo's Files to Trash");
    assert!(!exists(&a) && !exists(&sidecar));
    assert_eq!(in_bin(&dir).len(), 2);
}

#[test]
fn redo_leaves_a_sidecar_that_another_file_beside_it_may_use() {
    let dir = Scratch::new("redo-beside");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    s.execute("edit.undo", &json!({})).unwrap();
    // a video of the same stem came to the folder meanwhile: the stem sidecar may be its
    let video = dir.file("a.mov", "V");
    let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
    assert!(redone.contains("1 sidecar stays: another file may use it"), "{redone}");
    assert!(!has(&s, id) && !exists(&a), "the original went");
    assert!(exists(&sidecar) && exists(&video));
    assert_eq!(in_bin(&dir).len(), 1);
}

#[test]
fn a_sidecar_a_raw_and_a_jpeg_shared_goes_again_when_both_go_again() {
    let dir = Scratch::new("redo-pair");
    let (raw, jpg, shared) = (dir.file("IMG_1.dng", "R"), dir.file("IMG_1.jpg", "J"), dir.file("IMG_1.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ids = [add(&mut s, &raw), add(&mut s, &jpg)];
    let r = trash(&mut s, &ids);
    assert_eq!(r["trashed"], 3, "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&raw) && exists(&jpg) && exists(&shared));
    let redone = s.execute("edit.redo", &json!({})).unwrap()["redone"].as_str().unwrap().to_string();
    assert_eq!(redone, "Move 2 Photos' Files to Trash", "nothing left behind");
    assert!(!exists(&raw) && !exists(&jpg) && !exists(&shared));
    assert_eq!(in_bin(&dir).len(), 3);
}

// ---- The commands

#[test]
fn the_selection_is_what_goes_without_ids_and_ids_win_when_given() {
    let dir = Scratch::new("selection");
    let paths: Vec<String> = (1..=3).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let ids: Vec<u64> = paths.iter().map(|p| add(&mut s, p)).collect();
    select(&mut s, &[ids[0], ids[2]]);
    let steps = s.undo.len();
    let r = s.execute("photo.trashFiles", &json!({})).unwrap();
    assert_eq!(r["removed"], 2);
    assert!(!exists(&paths[0]) && exists(&paths[1]) && !exists(&paths[2]));
    assert_eq!(s.undo.len(), steps + 1);
    assert_eq!(s.undo.last().unwrap().label, "Move 2 Photos' Files to Trash");
    assert_eq!(s.selection.active, Some(PhotoId(ids[1])), "the photo left is the one selected");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(paths.iter().all(|p| exists(p)));
    // named photos go whatever is selected
    select(&mut s, &[ids[0]]);
    let r = s.execute("photo.trashFiles", &json!({"ids": [ids[1]]})).unwrap();
    assert_eq!(r["removed"], 1);
    assert!(exists(&paths[0]) && !exists(&paths[1]));
}

#[test]
fn everything_in_recently_deleted_goes_at_once_and_undo_brings_it_back_there() {
    let dir = Scratch::new("deleted-all");
    let paths: Vec<String> = (1..=3).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let ids: Vec<u64> = paths.iter().map(|p| add(&mut s, p)).collect();
    run(&mut s, "photo.delete", &ids, json!({})).unwrap();
    assert!(paths.iter().all(|p| exists(p)), "Delete touches no file");
    trash(&mut s, &[ids[0]]);
    let steps = s.undo.len();
    let r = s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash"})).unwrap();
    assert_eq!((r["deleted"].as_u64(), r["trashed"].as_u64()), (Some(2), Some(2)), "{r}");
    assert!(!exists(&paths[1]) && !exists(&paths[2]));
    assert_eq!(s.undo.len(), steps + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&paths[1]) && s.catalog.photo(PhotoId(ids[1])).unwrap().deleted);
    assert!(s.execute("library.emptyRecentlyDeleted", &json!({"files": "shred"})).is_err());
    assert!(exists(&paths[1]), "a refused answer moves nothing");
}

#[test]
fn the_other_ways_out_of_the_library_still_leave_every_file() {
    let dir = Scratch::new("untouched");
    let paths: Vec<String> = (1..=4).map(|i| dir.file(&format!("d{i}/p.jpg"), "x")).collect();
    let mut s = session(&dir);
    let ids: Vec<u64> = paths.iter().map(|p| add(&mut s, p)).collect();
    run(&mut s, "photo.delete", &[ids[0], ids[1], ids[2]], json!({})).unwrap();
    run(&mut s, "photo.deletePermanently", &[ids[0]], json!({})).unwrap();
    s.execute("library.emptyRecentlyDeleted", &json!({})).unwrap();
    s.execute("library.removeFolder", &json!({"path": dir.at("d4")})).unwrap();
    assert!(paths.iter().all(|p| exists(p)), "no file was touched");
    assert!(in_bin(&dir).is_empty());
}

#[test]
fn erasing_is_asked_for_by_name_and_only_for_disks_without_a_trash() {
    let dir = Scratch::new("no-trash-param");
    let (far, locked) = (dir.file("nas/b.jpg", "B"), dir.file("locked.jpg", "L"));
    let mut s = session(&dir);
    let (ib, il) = (add(&mut s, &far), add(&mut s, &locked));
    // nothing asked: the photo and its file stay, and the answer names the photo
    let r = run(&mut s, "photo.trashFiles", &[ib], json!({})).unwrap();
    assert_eq!((r["removed"].as_u64(), r["noTrash"].clone()), (Some(0), json!([ib])), "{r}");
    assert!(has(&s, ib) && exists(&far));
    // an answer that is neither keep nor delete moves nothing
    assert!(run(&mut s, "photo.trashFiles", &[ib], json!({"noTrash": "shred"})).is_err());
    assert!(has(&s, ib) && exists(&far));
    let r = run(&mut s, "photo.trashFiles", &[ib], json!({"noTrash": "delete"})).unwrap();
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(!has(&s, ib) && !exists(&far));
    // a file the Trash can't take is never erased instead
    assert!(run(&mut s, "photo.trashFiles", &[il], json!({"noTrash": "delete"})).is_err());
    assert!(exists(&locked) && has(&s, il));
}

#[test]
fn empty_recently_deleted_takes_the_same_answer_about_disks_without_a_trash() {
    let dir = Scratch::new("empty-no-trash");
    let (near, far) = (dir.file("a.jpg", "A"), dir.file("nas/b.jpg", "B"));
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &near), add(&mut s, &far));
    // a bad answer is an error whatever Recently Deleted holds
    assert!(s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash", "noTrash": "shred"})).is_err());
    run(&mut s, "photo.delete", &[ia, ib], json!({})).unwrap();
    assert!(s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash", "noTrash": "shred"})).is_err());
    // …also when the files are to stay: nothing is taken out of the library on a guess
    assert!(s.execute("library.emptyRecentlyDeleted", &json!({"noTrash": "shred"})).is_err());
    assert!(exists(&near) && exists(&far) && has(&s, ia) && has(&s, ib));
    // by default the photo on the disk without a Trash stays, in Recently Deleted, with its file
    let r = s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash"})).unwrap();
    assert_eq!((r["deleted"].as_u64(), r["noTrash"].clone()), (Some(1), json!([ib])), "{r}");
    assert!(!has(&s, ia) && has(&s, ib) && exists(&far));
    // asked for by name, its file is erased
    let r = s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash", "noTrash": "delete"})).unwrap();
    assert_eq!((r["deleted"].as_u64(), r["erased"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(!has(&s, ib) && !exists(&far));
}

#[test]
fn the_photos_named_must_be_there_and_a_browsed_photo_is_refused() {
    let dir = Scratch::new("ids");
    let local_path = dir.file("local.jpg", "L");
    let mut s = session(&dir);
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: local_path.clone() }, "local.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    p.local = true;
    s.commit("Browse", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let e = run(&mut s, "photo.trashFiles", &[id.0], json!({})).unwrap_err().to_string();
    assert!(e.contains("My Photos"), "{e}");
    // an empty list is an error and does not fall back to the selection; a photo that is not there
    select(&mut s, &[id.0]);
    let e = s.execute("photo.trashFiles", &json!({"ids": []})).unwrap_err().to_string();
    assert!(e.contains("no photos"), "{e}");
    let e = s.execute("photo.trashFiles", &json!({"ids": [4242]})).unwrap_err().to_string();
    assert!(e.contains("4242"), "{e}");
    assert!(s.execute("photo.trashFiles", &json!({"ids": "all"})).is_err());
    assert!(s.execute("photo.trashFiles", &json!({"ids": [1.5]})).is_err());
    assert!(exists(&local_path) && has(&s, id.0));
}

#[test]
fn a_fresh_import_cannot_replace_the_record_being_erased() {
    let dir = Scratch::new("import-during-erase");
    let path = dir.file("nas/a.jpg", "original");
    let mut s = session(&dir);
    let old = PhotoId(add(&mut s, &path));
    s.commit("Delete", Op::SetDeleted { id: old, deleted: true }).unwrap();
    let plan = TrashPlan::new(&s, &[old], "photo.trashFiles").unwrap();
    let new = s.catalog.alloc_photo_id();
    let photo = Photo::new(new, Source::File { path: path.clone() }, "a.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    let batch = Op::Batch { ops: vec![s.catalog.delete_photos_permanently_ops(&[old]), Op::AddPhoto { photo: Box::new(photo) }] };
    assert!(s.commit("Import", batch.clone()).is_err());
    assert!(has(&s, old.0) && !has(&s, new.0) && exists(&path));
    drop(plan);
    s.commit("Import", batch).unwrap();
    assert!(!has(&s, old.0) && has(&s, new.0));
}

#[test]
fn a_deferred_confirmation_leaves_a_replacement_even_when_trash_is_now_available() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("deferred-replacement");
    let changed = dir.file("nas/a.jpg", "original");
    let unchanged = dir.file("nas/b.jpg", "unchanged");
    let mut s = session(&dir);
    let (a, b) = (PhotoId(add(&mut s, &changed)), PhotoId(add(&mut s, &unchanged)));
    let ids = [a, b];
    let stop = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    let mut work = plan.work_real(survey, &HashSet::new(), &stop, None);
    let originals = work.take_pending();
    assert_eq!(work.finish(&mut s, C).unwrap()["noTrash"], json!([a.0, b.0]));

    std::fs::rename(&changed, dir.at("old.jpg")).unwrap();
    std::fs::write(&changed, "replacement with different size").unwrap();
    let bin = Arc::new(FolderBin { dir: dir.0.join("bin"), available_on_nas: true, ..FolderBin::default() });
    s.trash = bin.clone();
    let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
    let mut survey = plan.survey(&stop, None);
    survey.use_originals(originals);
    plan.resolve(&s, &survey).unwrap();
    let r = plan.work_real(survey, &HashSet::from(ids), &stop, None).finish(&mut s, C).unwrap();
    assert_eq!(r["failed"][0]["id"], a.0, "{r}");
    assert_eq!(r["trashed"], 1, "{r}");
    assert_eq!(*bin.calls.lock().unwrap(), vec![PathBuf::from(&unchanged)]);
    assert_eq!(std::fs::read_to_string(changed).unwrap(), "replacement with different size");
    assert!(has(&s, a.0) && !has(&s, b.0) && !exists(&unchanged));
}

#[test]
fn erase_refuses_a_replacement_at_the_surveyed_path() {
    let dir = Scratch::new("changed-original");
    let path = dir.file("nas/a.jpg", "original");
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &path));
    let mut plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let stop = AtomicBool::new(false);
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    std::fs::rename(&path, dir.at("old.jpg")).unwrap();
    std::fs::write(&path, "new").unwrap();
    let work = plan.work_real(survey, &HashSet::from([id]), &stop, None);
    assert!(work.finish(&mut s, "photo.trashFiles").is_err());
    assert!(has(&s, id.0));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new");
}

#[cfg(target_os = "linux")]
#[test]
fn a_new_case_variant_does_not_restore_a_different_original() {
    let dir = Scratch::new("new-case-variant");
    let upper = dir.file("IMG.jpg", "original");
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &upper));
    let mut plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let stop = AtomicBool::new(false);
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work_real(survey, &HashSet::new(), &stop, None);
    let lower = dir.file("img.jpg", "different");
    let other = add(&mut s, &lower);
    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!(r["shared"], 0);
    assert!(!exists(&upper) && exists(&lower) && has(&s, other));
}

#[test]
fn approved_erase_keeps_its_library_open_until_finish() {
    let dir = Scratch::new("approved-erase");
    let mut s = session(&dir);
    s.open_library(dir.0.join("library"), false).unwrap();
    let next = dir.0.join("next");
    let path = dir.file("nas/a.jpg", "original");
    let id = PhotoId(add(&mut s, &path));
    let stop = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    plan.protect_erase();
    assert!(s.open_library(&next, false).is_err() && s.close_library().is_err());
    let work = plan.work_real(survey, &HashSet::from([id]), &stop, None);
    assert!(!exists(&path));
    assert!(s.open_library(&next, false).is_err() && s.close_library().is_err());
    work.finish(&mut s, "photo.trashFiles").unwrap();
    assert!(!has(&s, id.0));
    s.open_library(&next, false).unwrap();
}

#[test]
fn a_new_missing_case_variant_keeps_an_original_only_on_a_case_insensitive_disk() {
    let dir = Scratch::new("new-case-alias");
    let upper = dir.file("IMG.jpg", "original");
    let lower = dir.at("img.jpg");
    let is_alias = exists(&lower);
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &upper));
    let mut plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let stop = AtomicBool::new(false);
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work_real(survey, &HashSet::new(), &stop, None);
    let other = add(&mut s, &lower);
    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["shared"].as_u64(), r["trashed"].as_u64()), (Some(u64::from(is_alias)), Some(u64::from(!is_alias))), "{r}");
    assert_eq!(exists(&upper), is_alias);
    assert!(has(&s, other) && !has(&s, id.0));
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_second_move_after_an_alias_probe_keeps_all_photos_of_the_original() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("failed-case-probe");
    let original = dir.file("IMG.jpg", "original");
    let sidecar = dir.file("IMG.xmp", "sidecar");
    let blocked = dir.file("IMG.jpg.xmp", "old sidecar");
    let lower = dir.at("img.jpg");
    assert!(!exists(&lower));
    let bin = bin(&dir);
    let mut s = Session::new();
    s.trash = bin.clone();
    let ids = [PhotoId(add(&mut s, &original)), PhotoId(add(&mut s, &original))];
    let stop = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work_real(survey, &HashSet::new(), &stop, None);
    assert_eq!(in_bin(&dir).len(), 3);
    let other = add(&mut s, &lower);
    let before = s.undo.len();
    std::fs::write(&blocked, "new sidecar").unwrap();
    bin.closed.store(true, Ordering::Relaxed);

    let r = work.finish(&mut s, C).unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64()), (Some(0), Some(1), Some(0)), "{r}");
    let why = r["failed"][0]["why"].as_str().unwrap();
    assert!(why.contains("could not be moved to the Trash again") && why.contains("1 file could not be put back"), "{r}");
    assert!(ids.iter().all(|id| has(&s, id.0)) && has(&s, other));
    assert_eq!(s.undo.len(), before);
    assert_eq!(std::fs::read_to_string(&original).unwrap(), "original");
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "sidecar");
    assert_eq!(std::fs::read_to_string(&blocked).unwrap(), "new sidecar");
    let left = in_bin(&dir);
    assert_eq!(left.len(), 1);
    assert!(left[0].ends_with("IMG.jpg.xmp"));
}

#[cfg(unix)]
#[test]
fn a_new_alias_through_another_directory_keeps_the_original_and_sidecar() {
    let dir = Scratch::new("new-linked-alias");
    let original = dir.file("original/a.jpg", "A");
    let sidecar = dir.file("original/a.xmp", "XMP");
    std::os::unix::fs::symlink(dir.0.join("photos/original"), dir.at("link")).unwrap();
    let linked = dir.at("link/a.jpg");
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let id = PhotoId(add(&mut s, &original));
    let mut plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let stop = AtomicBool::new(false);
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work_real(survey, &HashSet::new(), &stop, None);
    let other = add(&mut s, &linked);
    cache_missing(&s, std::slice::from_ref(&linked));
    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["shared"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(0)), "{r}");
    assert!(has(&s, other) && !has(&s, id.0) && exists(&sidecar));
    assert_eq!(std::fs::read_to_string(&linked).unwrap(), "A");
    assert!(!s.media.availability.is_gone(&linked));
}

#[cfg(unix)]
#[test]
fn expired_trash_history_checks_only_new_or_relinked_file_sources() {
    use lightcraft_catalog::Aspects;

    use crate::trash_job::changed_file_ids;

    let dir = Scratch::new("expired-trash-history");
    let original = dir.file("original/a.jpg", "A");
    let old_path = dir.file("elsewhere/old.jpg", "B");
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &original));
    let relinked = PhotoId(add(&mut s, &old_path));
    let unrelated = PhotoId(add(&mut s, &dir.at("offline/unrelated.jpg")));
    let before: Vec<_> = s.catalog.photos().cloned().collect();
    let revision = s.catalog.revision;
    let stop = AtomicBool::new(false);
    let mut plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let survey = plan.survey(&stop, None);
    plan.resolve(&s, &survey).unwrap();
    let work = plan.work_real(survey, &HashSet::new(), &stop, None);
    assert!(!exists(&original));

    let linked = dir.at("elsewhere/different-name.jpg");
    std::os::unix::fs::symlink(&original, &linked).unwrap();
    s.commit("Relink", Op::SetFile { id: relinked, file_name: "different-name.jpg".into(), source: Source::File { path: linked.clone() } }).unwrap();
    let another_link = dir.at("elsewhere/added.jpg");
    std::os::unix::fs::symlink(&original, &another_link).unwrap();
    let added = PhotoId(add(&mut s, &another_link));

    // Enough photo edits to evict the file changes, while the unrelated file source stays the same.
    s.catalog.apply(Op::Batch { ops: vec![Op::SetRating { id: unrelated, rating: 3 }; 9_000] }).unwrap();
    assert!(s.catalog.photos_changed_since(revision, Aspects::FILE).is_none());
    assert_eq!(changed_file_ids(&s.catalog, revision, &before).into_iter().collect::<HashSet<_>>(), HashSet::from([relinked, added]));

    let r = work.finish(&mut s, "photo.trashFiles").unwrap();
    assert_eq!((r["shared"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!(std::fs::read_to_string(&linked).unwrap(), "A");
    assert!(!has(&s, id.0) && has(&s, relinked.0) && has(&s, added.0));
}
