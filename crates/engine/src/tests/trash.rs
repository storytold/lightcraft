//! Moving photos' files to the Trash (`photo.trashFiles`, and `library.emptyRecentlyDeleted`
//! with `files: "trash"`). By default, taking photos out of the library leaves their files in
//! place. Most tests drive the plan and the work directly. The last group exercises the commands.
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
//! - Move and erase check catalog paths and symbolic-link hops regardless of their names.
//!   Same-name files in unrelated folders need no pairwise file identity checks.
//! - Given a raw and a JPEG that both go, beside a video that keeps their shared sidecar, then
//!   the sidecar is counted as left once.
//! - Given nothing can go, but one photo is on a disk without a Trash, then that is not an error:
//!   it is named, and the photo that failed is listed beside it.
//! - Undo when another file took the trashed file's name in the Trash: it is not put back.
//! - A Trash whose folder name is not valid text works the same.
//! - Photos on a disk the system says has no Trash are named before any file there is touched;
//!   when erasing was asked for, a real attempt confirms it first.
//! - A cancelled job keeps the photos it did not reach; a job that ends in another library, or
//!   on a photo that changed, puts the files back.
//! - Renaming and Undo wait while files move; a second job waits for the first.
//! - Given two photos that are one file on a disk without a Trash, then erasing the file needs
//!   every one of them to be allowed: while one that may not be erased stays, so does the file;
//!   and when all are allowed, or the work is stopped after the file went, all of them leave.
//! - Redo after the photo's file was replaced by another: the other file is left alone, now and
//!   at the next redo; when only its sidecar was rewritten, redo takes both.
//! - Sidecars are moved and counted by directory entry, including hard links with case-variant names.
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
//! - A different library refuses the handoff even when the photo records match.
//! - When a changed record or refused commit leaves a file in the Trash, recovery can retry
//!   that file while the files already restored stay in place.
//! - Undo and compensation wait for the original destination folder to return.
//! - A new edit can discard redo while leaving failed file restores available for retry.
//! - Redo after the original was replaced leaves its sidecar too, until the original can go;
//!   after another file with the sidecar's stem was added beside, the original goes and the sidecar
//!   stays; a raw and a JPEG that share a sidecar take it again when both go.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use lightcraft_catalog::{CatalogError, Op, Photo, PhotoId, Source, Stack};
use serde_json::{Value, json};

use crate::Session;
use crate::rename::{MoveFs, RealFs};
use crate::trash::{Bin, BinError, Scratch, TrashHere};
use crate::trash_job::{FileMarks, TrashPlan};

impl Scratch {
    pub(super) fn new(tag: &str) -> Self {
        let mut dir = Scratch::claim(tag);
        // On macOS `temp_dir()` can be reached through the `/var` symlink.
        dir.0 = dir.0.canonicalize().unwrap();
        std::fs::create_dir(dir.0.join("photos")).unwrap();
        std::fs::create_dir(dir.0.join("bin")).unwrap();
        dir
    }

    pub(super) fn file(&self, rel: &str, contents: &str) -> String {
        let p = self.0.join("photos").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, contents).unwrap();
        p.to_string_lossy().to_string()
    }
    pub(super) fn at(&self, rel: &str) -> String {
        self.0.join("photos").join(rel).to_string_lossy().to_string()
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
    /// Every path offered to [`Bin::trash`], in order.
    calls: Mutex<Vec<PathBuf>>,
    /// How many bytes it says it holds. Paths through an `other` folder are on a disk with its own.
    largest: Option<u64>,
    /// It says so only when it has a file, as one that was never used.
    unused: bool,
}

impl Bin for FolderBin {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        self.calls.lock().unwrap().push(path.to_path_buf());
        if under(path, "nas") {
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
        if under(folder, "nas") { TrashHere::No } else { TrashHere::Unknown }
    }

    fn capacity(&self, folder: &Path) -> Option<(String, u64)> {
        if self.unused && !exists_in(&self.dir) {
            return None;
        }
        Some((if under(folder, "other") { "other" } else { "this" }.into(), self.largest?))
    }
}

fn bin(dir: &Scratch) -> Arc<FolderBin> {
    Arc::new(FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() })
}

pub(super) fn session(dir: &Scratch) -> Session {
    let mut s = Session::new();
    s.trash = bin(dir);
    s
}

pub(super) fn add(s: &mut Session, path: &str) -> u64 {
    let id = s.catalog.alloc_photo_id();
    let name = Path::new(path).file_name().unwrap().to_string_lossy().to_string();
    let p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id.0
}

pub(super) fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

pub(super) fn in_bin(dir: &Scratch) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir.0.join("bin")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

pub(super) fn has(s: &Session, id: u64) -> bool {
    s.catalog.photo(PhotoId(id)).is_some()
}

/// (Photo commands want a selection to be enabled, whatever `ids` says.)
pub(super) fn run(s: &mut Session, command: &str, ids: &[u64], more: Value) -> crate::Result<Value> {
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

pub(super) fn trash(s: &mut Session, ids: &[u64]) -> Value {
    try_trash(s, ids).unwrap()
}

/// Move Files to Trash, with the files of disks that have no Trash allowed to be erased.
fn try_erasing(s: &mut Session, ids: &[u64]) -> crate::Result<Value> {
    const C: &str = "photo.trashFiles";
    let ids: Vec<_> = ids.iter().copied().map(PhotoId).collect();
    let plan = TrashPlan::new(s, &ids, C)?;
    let cancel = AtomicBool::new(false);
    let survey = plan.survey(&cancel, None);
    let erase = survey.no_trash_ids().collect();
    plan.work(s, survey, &erase, &cancel, None)?.finish(s, C).result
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
    // redo: to the Trash again; undo once more brings them back again
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!has(&s, ia) && !exists(&a) && !exists(&sidecar));
    assert_eq!(in_bin(&dir).len(), 2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ia) && exists(&a) && exists(&sidecar));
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

fn exists_in(bin: &Path) -> bool {
    std::fs::read_dir(bin).is_ok_and(|mut files| files.next().is_some())
}

/// How many bytes the files in the test's Trash have, without those named `except`.
fn bytes_in_bin(dir: &Scratch, except: &str) -> u64 {
    in_bin(dir).iter().filter(|name| !name.ends_with(except)).map(|name| dir.0.join("bin").join(name).metadata().unwrap().len()).sum()
}

/// Windows erases the oldest files of a full Recycle Bin, which would be the first ones of the same move.
#[test]
fn a_move_puts_no_more_in_the_recycle_bin_than_it_holds() {
    const LARGEST: u64 = 10;
    let dir = Scratch::new("bin-size");
    let (locked, a, b, c) = (dir.file("locked.jpg", "12345678"), dir.file("a.jpg", "1234"), dir.file("b.jpg", "1234"), dir.file("c.jpg", "123"));
    let (a_xmp, b_xmp) = (dir.file("a.xmp", "123"), dir.file("b.xmp", "123"));
    let d = dir.file("other/d.jpg", "12345678");
    let mut s = session(&dir);
    s.trash = Arc::new(FolderBin { dir: dir.0.join("bin"), largest: Some(LARGEST), ..FolderBin::default() });
    let ids: Vec<u64> = [&locked, &a, &b, &c, &d].into_iter().map(|p| add(&mut s, p)).collect();
    let r = trash(&mut s, &ids);
    let failed: Vec<_> = r["failed"].as_array().unwrap().iter().map(|f| f["id"].as_u64().unwrap()).collect();
    assert_eq!(failed, [ids[0], ids[2]], "{r}");
    assert!(bytes_in_bin(&dir, "-d.jpg") <= LARGEST, "{:?}", in_bin(&dir));
    assert!(has(&s, ids[2]) && exists(&b) && exists(&b_xmp), "a photo that doesn't fit stays, and its sidecar with it");
    assert!(!exists(&a) && !exists(&a_xmp) && !exists(&c), "there was room: the file that could not move took none");
    assert!(!exists(&d), "another disk has its own bin");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!([&a, &a_xmp, &c, &d].into_iter().all(|p| exists(p)));
}

/// Windows can note the size of a Recycle Bin that was never used with the first file it gets.
#[test]
fn the_first_file_of_an_unused_recycle_bin_counts() {
    const LARGEST: u64 = 10;
    let dir = Scratch::new("bin-unused");
    let (a, b) = (dir.file("a.jpg", "123456"), dir.file("b.jpg", "123456"));
    let mut s = session(&dir);
    s.trash = Arc::new(FolderBin { dir: dir.0.join("bin"), largest: Some(LARGEST), unused: true, ..FolderBin::default() });
    let ids = [add(&mut s, &a), add(&mut s, &b)];
    trash(&mut s, &ids);
    assert!(!exists(&a) && exists(&b), "{:?}", in_bin(&dir));
}

/// A sidecar can have grown since Undo put it back.
#[test]
fn a_redo_puts_no_more_in_the_recycle_bin_than_it_holds() {
    const LARGEST: u64 = 10;
    let dir = Scratch::new("bin-size-redo");
    let (a, b, a_xmp) = (dir.file("a.jpg", "1234"), dir.file("b.jpg", "1234"), dir.file("a.xmp", "1"));
    let mut s = session(&dir);
    s.trash = Arc::new(FolderBin { dir: dir.0.join("bin"), largest: Some(LARGEST), ..FolderBin::default() });
    let ids = [add(&mut s, &a), add(&mut s, &b)];
    trash(&mut s, &ids);
    assert!(!exists(&a) && !exists(&a_xmp) && !exists(&b));
    s.execute("edit.undo", &json!({})).unwrap();
    std::fs::write(&a_xmp, "12345").unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!exists(&a) && !exists(&a_xmp) && exists(&b), "{:?}", in_bin(&dir));
    assert!(bytes_in_bin(&dir, "-none") <= LARGEST, "{:?}", in_bin(&dir));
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
    // its real path stays: one file, whatever the two paths say.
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
    let plan = TrashPlan::new(s, &ids, "photo.trashFiles")?;
    let never = AtomicBool::new(false);
    let survey = plan.survey(&never, None);
    let erase: HashSet<PhotoId> = erase.iter().map(|i| PhotoId(*i)).collect();
    plan.work_with_fs(s, survey, &erase, &never, None, fs)?.finish(s, "photo.trashFiles").result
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
    let gone = PhotoId(add(&mut s, &b));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[gone], "photo.trashFiles").unwrap();
    let survey = plan.survey(&cancel, None);
    let stays = add(&mut s, &dir.at("elsewhere/link/b.jpg"));
    let r = plan.work(&s, survey, &HashSet::from([gone]), &cancel, None).unwrap().finish(&mut s, "photo.trashFiles").result.unwrap();
    assert_eq!((r["removed"].as_u64(), r["erased"].as_u64(), r["shared"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(exists(&b) && has(&s, stays), "the photo that stays still has its file");
}

#[test]
fn work_keeps_an_original_and_a_sidecar_for_owners_added_after_the_survey() {
    let dir = Scratch::new("new-owners");
    let (a, b, sidecar) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"), dir.file("b.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ids = [PhotoId(add(&mut s, &a)), PhotoId(add(&mut s, &b))];
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&cancel, None);
    let (original_owner, sidecar_owner) = (add(&mut s, &a), add(&mut s, &dir.at("b.dng")));
    let r = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap().finish(&mut s, "photo.trashFiles").result.unwrap();
    assert_eq!(r["shared"], 1, "{r}");
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
    assert!(exists(&a) && !exists(&b) && exists(&sidecar));
    assert!(has(&s, original_owner) && has(&s, sidecar_owner));
}

#[test]
fn photos_on_a_disk_without_a_trash_are_not_touched_before_the_question() {
    const C: &str = "photo.trashFiles";
    let never = AtomicBool::new(false);
    let nas_calls = |bin: &FolderBin| bin.calls.lock().unwrap().iter().filter(|p| under(p, "nas")).count();
    // Without consent, the file is reported before the Trash is asked to take it.
    let dir = Scratch::new("ask-first");
    let (far, near) = (dir.file("nas/a.jpg", "A"), dir.file("b.jpg", "B"));
    let first_bin = bin(&dir);
    let mut s = Session::new();
    s.trash = first_bin.clone();
    let (ifar, inear) = (add(&mut s, &far), add(&mut s, &near));
    let plan = TrashPlan::new(&s, &[PhotoId(ifar), PhotoId(inear)], C).unwrap();
    let survey = plan.survey(&never, None);
    assert_eq!(survey.no_trash_ids().collect::<Vec<_>>(), vec![PhotoId(ifar)], "known before anything moves");
    let r = plan.work(&s, survey, &HashSet::new(), &never, None).unwrap().finish(&mut s, C).result.unwrap();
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
fn photos_on_a_disk_without_a_trash_are_listed_in_plan_order() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("plan-order");
    let paths: Vec<String> = (0..12).map(|i| dir.file(&format!("nas/p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let mut ids: Vec<PhotoId> = paths.iter().map(|p| PhotoId(add(&mut s, p))).collect();
    // (an order that is neither the photos' numbers nor a path's)
    ids.reverse();
    ids.rotate_left(5);
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&never, None);
    assert_eq!(survey.no_trash_ids().collect::<Vec<_>>(), ids);
    // the survey that remembers the files the run did not erase keeps the order too
    let finish = plan.work(&s, survey, &HashSet::new(), &never, None).unwrap().finish(&mut s, C);
    assert_eq!(finish.retry_survey.no_trash_ids().collect::<Vec<_>>(), ids);
}

#[test]
fn a_cancelled_job_keeps_the_photos_it_did_not_reach() {
    let dir = Scratch::new("cancelled");
    let paths: Vec<String> = (1..=3).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let ids: Vec<PhotoId> = paths.iter().map(|p| PhotoId(add(&mut s, p))).collect();
    let steps = s.undo.len();
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let stop = AtomicBool::new(false);
    let survey = plan.survey(&stop, None);
    stop.store(true, Ordering::Relaxed);
    let r = plan.resolve(&s, survey).unwrap().work_real(&stop, None).finish(&mut s, "photo.trashFiles").result.unwrap();
    assert_eq!((r["removed"].as_u64(), r["stopped"].as_u64()), (Some(0), Some(3)), "{r}");
    assert!(paths.iter().all(|p| exists(p)) && ids.iter().all(|id| has(&s, id.0)));
    assert_eq!(s.undo.len(), steps, "no step to undo");
}

#[test]
fn resolved_trash_work_stops_when_the_library_changes() {
    use std::sync::mpsc::{Sender, channel};

    struct PauseAfterFirst {
        inner: Arc<FolderBin>,
        pause: Mutex<Option<Sender<Sender<()>>>>,
    }

    impl Bin for PauseAfterFirst {
        fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
            let moved = self.inner.trash(path)?;
            if let Some(pause) = self.pause.lock().unwrap().take() {
                let (resume, wait) = channel();
                pause.send(resume).unwrap();
                wait.recv().unwrap();
            }
            Ok(moved)
        }
    }

    let dir = Scratch::new("switch-during-trash");
    let mut s = session(&dir).with_fs();
    s.open_library(dir.0.join("first"), false).unwrap();
    let (pause, paused) = channel();
    s.trash = Arc::new(PauseAfterFirst { inner: bin(&dir), pause: Mutex::new(Some(pause)) });
    let ids = ["a", "b"].map(|stem| {
        dir.file(&format!("{stem}.xmp"), "metadata");
        PhotoId(add(&mut s, &dir.file(&format!("{stem}.jpg"), "photo")))
    });
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&cancel, None);
    let resolved = plan.resolve(&s, survey).unwrap();
    let worker = std::thread::spawn(move || resolved.work_real(&cancel, None));
    let resume = paused.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    s.open_library(dir.0.join("second"), false).unwrap();
    resume.send(()).unwrap();
    let work = worker.join().unwrap();
    assert_eq!(work.stopped(), 1);
    assert_eq!(in_bin(&dir).len(), 1);
    assert!(exists(&dir.at("a.xmp")) && exists(&dir.at("b.xmp")));
    assert!(work.finish(&mut s, "photo.trashFiles").result.is_err());
    assert!(exists(&dir.at("a.jpg")) && exists(&dir.at("b.jpg")) && in_bin(&dir).is_empty());
}

#[test]
fn abandoned_trash_work_holds_the_library_lock_until_put_back() {
    let dir = Scratch::new("trash-lock");
    let library = dir.0.join("library");
    let path = dir.file("photo.jpg", "A");
    let mut s = session(&dir).with_fs();
    s.open_library(&library, false).unwrap();
    let id = PhotoId(add(&mut s, &path));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
    drop(s);

    let mut next = Session::new().with_fs();
    assert!(!exists(&path));
    assert!(matches!(next.open_library(&library, false), Err(crate::EngineError::LibraryInUse(_))));
    drop(work);
    next.open_library(&library, false).unwrap();
    assert!(exists(&path));
}

#[test]
fn a_job_finished_in_another_library_keeps_a_sidecar_away_from_a_file_that_took_its_original_s_place() {
    let dir = Scratch::new("other-library-replaced");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    std::fs::write(&a, "another file").unwrap();
    s.library_identity = Arc::new(());
    let mut finish = work.finish(&mut s, "photo.trashFiles");
    assert!(finish.result.is_err());
    assert!(!exists(&sidecar), "the sidecar is not put beside a file that is not its original");
    assert_eq!(finish.recovery.pending(), 2, "both wait in the Trash");
    std::fs::remove_file(&a).unwrap();

    let next = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let error = finish.recovery.retry(&s).unwrap();
    assert!(error.contains("library.retryTrashRestores") && error.contains("files are being moved to the Trash"), "{error}");
    assert_eq!(finish.recovery.pending(), 2);
    assert!(!exists(&a) && !exists(&sidecar));
    drop(next);

    assert_eq!(finish.recovery.retry(&s), None);
    assert_eq!(finish.recovery.pending(), 0);
    assert!(exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty());
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
}

#[test]
fn a_job_finished_in_another_library_puts_the_files_back() {
    let dir = Scratch::new("other-library");
    let paths: Vec<String> = (1..=2).map(|i| dir.file(&format!("p{i}.jpg"), "x")).collect();
    let mut s = session(&dir);
    let ids: Vec<PhotoId> = paths.iter().map(|p| PhotoId(add(&mut s, p))).collect();
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    assert!(paths.iter().all(|p| !exists(p)), "the files moved");
    s.library_identity = Arc::new(());
    let e = work.finish(&mut s, "photo.trashFiles").result.unwrap_err().to_string();
    assert!(e.contains("library changed"), "{e}");
    assert!(paths.iter().all(|p| exists(p)) && in_bin(&dir).is_empty());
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
    let plan = TrashPlan::new(&s, &[PhotoId(ia), PhotoId(ib), PhotoId(gone)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    // meanwhile the photos were pointed at other files
    s.commit("Relink", Op::SetFile { id: PhotoId(ia), file_name: "z.jpg".into(), source: Source::File { path: dir.at("z.jpg") } }).unwrap();
    let found = dir.file("found/gone.jpg", "G");
    s.commit(
        "Relink",
        Op::Relink { id: PhotoId(gone), file_name: "gone.jpg".into(), source: Source::File { path: found.clone() }, format: None, kind: None },
    )
    .unwrap();
    let r = work.finish(&mut s, "photo.trashFiles").result.unwrap();
    assert_eq!((r["removed"].as_u64(), r["missing"].as_u64()), (Some(1), Some(0)), "the found photo stays and is not counted as gone: {r}");
    assert!(has(&s, ia) && exists(&a), "it stays, and its file is back");
    assert!(has(&s, gone) && exists(&found));
    assert!(!has(&s, ib) && !exists(&b));
    assert!(r["failed"][0]["why"].as_str().unwrap().contains("changed in the library"), "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(2), "{r}");
}

#[test]
fn a_new_file_at_an_emptied_path_keeps_the_trashed_file_available_for_recovery() {
    let dir = Scratch::new("written-over");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    assert!(!exists(&a), "the run emptied the path");
    // meanwhile something wrote a new file there and added a photo of it (a denoise or a merge
    // output: the commands that name a file after a photo wait for the run)
    std::fs::write(&a, "NEW").unwrap();
    let other = add(&mut s, &a);
    let mut finished = work.finish(&mut s, "photo.trashFiles");
    let r = finished.result.unwrap();
    assert_eq!(
        (r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64()),
        (Some(1), Some(0), Some(0)),
        "the file could not come back: {r}"
    );
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "NEW", "the new file is never replaced");
    assert!(has(&s, other) && !has(&s, ia));
    assert!(dir.0.join("bin/1-a.jpg").exists());
    assert_eq!(finished.recovery.pending(), 1);
    std::fs::remove_file(&a).unwrap();
    assert!(finished.recovery.retry(&s).is_none());
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
}

#[test]
fn a_file_that_cannot_come_back_keeps_its_sidecar_in_the_trash_with_it() {
    let dir = Scratch::new("written-over-sidecar");
    let (a, side) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    assert!(!exists(&a) && !exists(&side));
    std::fs::write(&a, "NEW").unwrap();
    let other = add(&mut s, &a);
    let mut finished = work.finish(&mut s, "photo.trashFiles");
    let r = finished.result.unwrap();
    assert_eq!((r["trashed"].as_u64(), r["shared"].as_u64()), (Some(0), Some(0)), "{r}");
    assert!(!exists(&side), "the sidecar is not put back beside a file that is not the photo's: {r}");
    assert_eq!(in_bin(&dir), vec!["1-a.jpg", "2-a.xmp"]);
    assert!(has(&s, other));
    assert_eq!(finished.recovery.pending(), 2);
    assert!(finished.recovery.retry(&s).is_some());
    assert!(!exists(&side));
    std::fs::remove_file(&a).unwrap();
    assert!(finished.recovery.retry(&s).is_none());
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
    assert_eq!(std::fs::read_to_string(&side).unwrap(), "<xmp/>");
}

#[test]
fn a_file_a_photo_added_meanwhile_uses_goes_back_with_its_sidecar() {
    let dir = Scratch::new("added-meanwhile");
    let (a, side) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    let other = add(&mut s, &a);
    let r = work.finish(&mut s, "photo.trashFiles").result.unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["shared"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert!(has(&s, other) && !has(&s, ia));
    assert!(exists(&a) && exists(&side) && in_bin(&dir).is_empty());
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
    // An actual alternate spelling only matches on a folder that resolves it under the probe name.
    let mixed = dir.file("f/p8.jpg.XmP", "<xmp/>");
    let matches = exists(&dir.at("f/p8.jpg.xmp"));
    std::fs::create_dir(dir.at("f/p0.mov")).unwrap();
    std::fs::create_dir(dir.at("f/p1.jpg.xmp")).unwrap();
    let counting = Counting::default();
    let r = job(&mut s, &ids, &[], &counting).unwrap();
    assert_eq!(r["removed"], 12, "{r}");
    assert_eq!(r["trashed"], 22 + u64::from(matches), "{r}");
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
    assert_eq!(exists(&mixed), !matches);
    assert!(Path::new(&dir.at("f/p1.jpg.xmp")).is_dir());
    assert!(sidecars.iter().all(|p| !exists(p)), "each sidecar went once");
    assert!(exists(&shared) && exists(&dng));
    assert_eq!(counting.is_file.load(Ordering::Relaxed), 0, "the folder was listed, not probed per photo");
    // and they all come back
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(sidecars.iter().all(|p| exists(p)));
    assert!(std::fs::read_dir(dir.at("f")).unwrap().any(|entry| entry.unwrap().file_name() == "p8.jpg.XmP"));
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
    assert!(s.undo_step().unwrap_err().to_string().contains("being moved to the Trash"));
    assert!(s.redo_step().unwrap_err().to_string().contains("being moved to the Trash"));
    let rename = json!({"template": "x-{name}"});
    let photos = dir.0.join("photos").to_string_lossy().to_string();
    let bin_dir = dir.0.join("bin").to_string_lossy().to_string();
    let commands = [
        ("photo.rename", rename.clone()),
        ("edit.undo", json!({})),
        ("edit.redo", json!({})),
        ("library.retryTrashRestores", json!({})),
        // (a photo restored while a run works could be taken out again by it)
        ("photo.restore", json!({"ids": [ib]})),
        ("folder.rename", json!({"path": photos, "name": "renamed"})),
        ("folder.move", json!({"path": photos, "into": bin_dir})),
        ("photo.moveToFolder", json!({"folder": bin_dir, "ids": [ib]})),
        ("photo.convertToDng", json!({"ids": [ib]})),
        ("photo.relink", json!({"id": ib, "path": a})),
        // (the commands that relink what they find are refused the same way)
        ("library.findMissing", json!({"found": []})),
        ("library.findMissingOnOtherDrives", json!({"paths": [], "hash": false})),
        // (a copy made while a run works would share a file that run is about to erase)
        ("photo.virtualCopy", json!({"ids": [ib]})),
        // (a new file named for the photo may be written where a file of the run was)
        ("photo.duplicate", json!({"ids": [ib]})),
        ("photo.editExternal", json!({"ids": [ib]})),
    ];
    for (command, params) in &commands {
        let e = s.execute(command, params).unwrap_err().to_string();
        assert!(e.contains("being moved to the Trash"), "{command}: {e}");
        // (a refusal, not a retry that failed)
        assert!(!e.contains("still pending"), "{command}: {e}");
    }
    assert!(exists(&a) && exists(&b));
    drop(plan);
    s.execute("photo.rename", &rename).unwrap();
    assert!(!exists(&b), "renamed");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&b));
}

#[test]
fn a_work_dropped_without_finish_puts_its_files_back_and_frees_the_lease() {
    let dir = Scratch::new("dropped");
    let a = dir.file("a.jpg", "A");
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let never = AtomicBool::new(false);
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    assert!(!exists(&a) && !exists(&sidecar), "the files are in the Trash while the work waits");
    assert!(TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").is_err(), "and the lease is held");
    // (the job's result was never collected: the app quit, or its thread panicked)
    drop(work);
    assert!(exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty(), "back where they were");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
    assert!(has(&s, ia), "the photo never left the library");
    assert!(TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").is_ok(), "the lease is free again");
}

#[test]
fn a_retry_after_switching_libraries_waits_for_the_original_library_lock() {
    let dir = Scratch::new("retry-library-lock");
    let library = dir.0.join("first");
    let path = dir.file("a.jpg", "original");
    let mut s = session(&dir).with_fs();
    s.open_library(&library, false).unwrap();
    let id = PhotoId(add(&mut s, &path));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
    s.open_library(dir.0.join("second"), false).unwrap();
    std::fs::write(&path, "replacement").unwrap();
    let mut recovery = work.finish(&mut s, "photo.trashFiles").recovery;
    std::fs::remove_file(&path).unwrap();

    let mut successor = session(&dir).with_fs();
    successor.open_library(&library, false).unwrap();
    assert!(recovery.retry(&s).is_some());
    assert_eq!(recovery.pending(), 1);
    assert!(!exists(&path));
    drop(successor);
    assert!(recovery.retry(&s).is_none());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
}

#[test]
fn abandoned_trash_work_keeps_blocked_restores_for_retry() {
    let dir = Scratch::new("abandoned");
    let (path, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"));
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &path));
    let plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let cancel = AtomicBool::new(false);
    let survey = plan.survey(&cancel, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
    std::fs::write(&path, "replacement").unwrap();
    drop(work);
    assert_eq!(s.pending_trash_restores(), 2);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "replacement");
    assert!(!exists(&sidecar));
    std::fs::remove_file(&path).unwrap();
    s.execute("library.retryTrashRestores", &json!({})).unwrap();
    assert_eq!(s.pending_trash_restores(), 0);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "A");
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "XMP");
}

/// A Trash that does not say where it put the original (the sidecars it does say).
struct OriginalWithoutPlace(FolderBin);

impl Bin for OriginalWithoutPlace {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        let at = self.0.trash(path)?;
        Ok(at.filter(|_| path.extension().is_some_and(|x| x == "xmp")))
    }
}

#[test]
fn a_dropped_work_whose_original_has_no_known_place_leaves_no_pending_sidecar() {
    let dir = Scratch::new("no-place");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = Session::new();
    s.trash = Arc::new(OriginalWithoutPlace(FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }));
    let ia = add(&mut s, &a);
    let plan = TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").unwrap();
    let never = AtomicBool::new(false);
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    assert!(!exists(&a) && !exists(&sidecar));
    drop(work);
    // nothing a retry could release: both stay in the Trash for the person to put back from there
    assert_eq!(s.pending_trash_restores(), 0);
    assert_eq!(in_bin(&dir).len(), 2);
    assert!(s.execute("library.retryTrashRestores", &json!({})).is_ok());
    assert!(TrashPlan::new(&s, &[PhotoId(ia)], "photo.trashFiles").is_ok(), "the lease is free again");
}

#[test]
fn a_work_on_the_real_disk_says_what_it_did_not_reach_and_puts_its_files_back_when_told_to() {
    let dir = Scratch::new("put-back");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    let ids = [PhotoId(add(&mut s, &a)), PhotoId(add(&mut s, &b))];
    let stop = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&stop, None);
    let resolved = plan.resolve(&s, survey).unwrap();
    let work = std::thread::spawn(move || resolved.work_real(&AtomicBool::new(false), None)).join().unwrap();
    assert_eq!(work.stopped(), 0);
    assert!(!exists(&a) && !exists(&b) && !exists(&sidecar), "everything is in the Trash");
    assert_eq!(work.put_back(&mut s), None, "and comes back without a note");
    assert!(exists(&a) && exists(&b) && exists(&sidecar) && in_bin(&dir).is_empty());
    assert!(ids.iter().all(|id| has(&s, id.0)), "no photo left the library");
    assert!(TrashPlan::new(&s, &ids, "photo.trashFiles").is_ok(), "the lease is free again");
    // stopped before the work: every photo is one it did not reach
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&stop, None);
    stop.store(true, Ordering::Relaxed);
    assert_eq!(plan.resolve(&s, survey).unwrap().work_real(&stop, None).stopped(), 2);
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
fn a_commit_keeps_failed_undo_restores_for_a_file_only_retry() {
    for save_history in [false, true] {
        let dir = Scratch::new("retry-after-commit");
        let (photo, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"));
        let mut s = session(&dir);
        let id = add(&mut s, &photo);
        trash(&mut s, &[id]);
        std::fs::write(&photo, "IN THE WAY").unwrap();
        let undone = s.undo_step().unwrap();
        assert!(undone.contains("1 file could not be put back"), "{undone}");
        assert!(has(&s, id) && exists(&sidecar));

        let before = save_history.then(|| s.before_step());
        let added = add(&mut s, &dir.file("b.jpg", "B"));
        if let Some(before) = before {
            s.step_kept(before);
        }
        assert!(s.redo.is_empty());
        assert_eq!(s.pending_trash_restores(), 1);
        assert!(s.execute("library.retryTrashRestores", &json!({})).is_err());
        assert_eq!(s.pending_trash_restores(), 1);
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "IN THE WAY");

        std::fs::remove_file(&photo).unwrap();
        std::fs::write(&sidecar, "EDITED").unwrap();
        let history = s.undo.len();
        assert_eq!(s.execute("library.retryTrashRestores", &json!({})).unwrap()["restored"], 1);
        assert_eq!(s.pending_trash_restores(), 0);
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "A");
        assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "EDITED");
        assert!(has(&s, id) && has(&s, added) && in_bin(&dir).is_empty());
        assert_eq!(s.undo.len(), history);
        assert!(s.redo.is_empty());
    }
}

#[test]
fn retrying_a_sidecar_from_discarded_undo_checks_the_original_restored_by_undo() {
    let dir = Scratch::new("retry-sidecar-after-undo");
    let (photo, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"));
    let genuine = dir.at("genuine.jpg");
    let mut s = session(&dir);
    let id = add(&mut s, &photo);
    trash(&mut s, &[id]);
    std::fs::write(&sidecar, "IN THE WAY").unwrap();
    s.undo_step().unwrap();
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "A");
    std::fs::rename(&photo, &genuine).unwrap();
    std::fs::write(&photo, "A").unwrap();

    // Discard redo with the replacement already in place. The original's mark came from Undo.
    add(&mut s, &dir.file("other.jpg", "B"));
    std::fs::remove_file(&sidecar).unwrap();
    assert_eq!(s.pending_trash_restores(), 1);
    let error = s.execute("library.retryTrashRestores", &json!({})).unwrap_err().to_string();
    assert!(error.contains(&photo) && error.contains("missing, changed or unverifiable"), "{error}");
    assert_eq!(s.pending_trash_restores(), 1);
    assert!(!exists(&sidecar));

    std::fs::remove_file(&photo).unwrap();
    std::fs::rename(&genuine, &photo).unwrap();
    assert_eq!(s.execute("library.retryTrashRestores", &json!({})).unwrap()["restored"], 1);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "XMP");
    assert!(in_bin(&dir).is_empty());
}

#[test]
fn partial_trash_undo_and_redo_keep_known_locations_for_file_recovery() {
    for redo in [false, true] {
        let dir = Scratch::new("partial-trash-history");
        let (photo, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"));
        let mut s = session(&dir);
        let id = add(&mut s, &photo);
        let members = ["b.jpg", "c.jpg"].map(|name| PhotoId(add(&mut s, &dir.file(name, name))));
        let stack = s.catalog.alloc_stack_id();
        s.commit("Stack", Op::AddStack { stack: Stack { id: stack, photos: members.to_vec(), collapsed: false } }).unwrap();
        trash(&mut s, &[id]);
        std::fs::write(&photo, "IN THE WAY").unwrap();
        if redo {
            s.undo_step().unwrap();
            assert!(exists(&sidecar));
        }
        let in_trash = in_bin(&dir);

        // The catalog rollback tries to restore the stack before bringing its member back.
        let history = if redo { &mut s.redo } else { &mut s.undo };
        let entry = history.last_mut().unwrap();
        entry.op = Op::Batch {
            ops: vec![entry.op.clone(), Op::RemovePhoto { id: members[0] }, Op::RemoveStack { id: stack }, Op::RemovePhoto { id: PhotoId(9_999) }],
        };
        let err = if redo { s.redo_step() } else { s.undo_step() }.unwrap_err();
        assert!(matches!(err, crate::EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{err}");
        assert!(s.catalog.stack(stack).is_none());
        assert_eq!(s.pending_trash_restores(), in_trash.len());

        // Reversing the partial catalog change leaves the files and their recovery alone.
        if redo { s.undo_step() } else { s.redo_step() }.unwrap();
        assert!(s.catalog.stack(stack).is_some());
        assert_eq!(has(&s, id), redo);
        assert_eq!(in_bin(&dir), in_trash);
        assert_eq!(exists(&sidecar), redo);

        let error = s.retry_trash_restores().unwrap().unwrap();
        assert_eq!(s.pending_trash_restores(), if redo { 1 } else { 2 });
        assert_eq!(in_bin(&dir), in_trash);
        assert_eq!(exists(&sidecar), redo);
        if !redo {
            assert!(error.contains(&photo) && error.contains("missing, changed or unverifiable"), "{error}");
        }
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "IN THE WAY");
        std::fs::remove_file(&photo).unwrap();
        assert!(s.retry_trash_restores().unwrap().is_none());
        assert_eq!(s.pending_trash_restores(), 0);
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "A");
        assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "XMP");
        assert_eq!(has(&s, id), redo);
        assert!(in_bin(&dir).is_empty());
    }
}

#[test]
fn take_back_leaves_trash_steps_available_for_undo() {
    let dir = Scratch::new("take-back-trash");
    let photo = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let id = add(&mut s, &photo);
    let before = s.before_step();
    trash(&mut s, &[id]);
    let step = s.committed_step(&before).unwrap();
    let log = s.pending_log.len();

    let err = s.take_back(step, before).unwrap_err();
    assert!(err.to_string().contains("Use Undo"), "{err}");
    assert_eq!(s.pending_log.len(), log);
    assert!(!has(&s, id) && !exists(&photo));

    s.undo_step().unwrap();
    assert!(has(&s, id) && in_bin(&dir).is_empty());
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "A");
}

#[test]
fn undo_waits_for_the_original_directory_after_its_path_is_reused() {
    let dir = Scratch::new("undo-replaced-folder");
    let (photo, sidecar) = (dir.file("original/a.jpg", "A"), dir.file("original/a.xmp", "XMP"));
    let mut s = session(&dir);
    let id = add(&mut s, &photo);
    trash(&mut s, &[id]);
    std::fs::rename(dir.at("original"), dir.at("aside")).unwrap();
    std::fs::create_dir(dir.at("original")).unwrap();

    let undone = s.undo_step().unwrap();
    assert!(undone.contains("2 files could not be put back") && undone.contains("original folder changed"), "{undone}");
    assert!(has(&s, id) && !exists(&photo) && !exists(&sidecar));
    assert_eq!(in_bin(&dir).len(), 2);

    s.redo_step().unwrap();
    std::fs::remove_dir(dir.at("original")).unwrap();
    std::fs::rename(dir.at("aside"), dir.at("original")).unwrap();
    s.undo_step().unwrap();
    assert!(has(&s, id) && exists(&photo) && exists(&sidecar) && in_bin(&dir).is_empty());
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

/// A Trash that loses the files with an extension the nth time it is asked for one: gone from its folder, and it can't
/// say where to.
struct Loses(FolderBin, &'static str, usize);

impl Bin for Loses {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        let at = self.0.trash(path)?;
        let asked = self.0.calls.lock().unwrap().iter().filter(|p| *p == path).count();
        if asked == self.2 && path.extension().is_some_and(|x| x == self.1) { Err(BinError::Lost("look in the Recycle Bin".into())) } else { Ok(at) }
    }
}

/// A session whose Trash is a [`Loses`].
fn losing(dir: &Scratch, extension: &'static str, nth: usize) -> Session {
    let mut s = Session::new();
    s.trash = Arc::new(Loses(FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, extension, nth));
    s
}

/// Undo or redo, and what it said.
fn step(s: &mut Session, command: &str) -> String {
    s.execute(command, &json!({})).unwrap()[if command == "edit.undo" { "undone" } else { "redone" }].as_str().unwrap().to_string()
}

/// A redo whose move takes the file away without saying where (Windows can) doesn't say that the file stayed: it tells
/// where to look for it, and so does the undo, until the file is back.
#[test]
fn a_file_a_redo_loses_is_not_said_to_be_where_it_was() {
    let dir = Scratch::new("redo-loses");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = losing(&dir, "jpg", 2);
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&a) && exists(&sidecar));
    let redone = step(&mut s, "edit.redo");
    assert!(redone.contains("1 file is gone from its folder (look in the Recycle Bin)") && !redone.contains("where it was"), "{redone}");
    assert!(!exists(&a) && !exists(&sidecar) && !has(&s, id));
    let undone = step(&mut s, "edit.undo");
    assert!(undone.contains("1 file is gone from its folder (look in the Recycle Bin)"), "{undone}");
    assert!(!exists(&a) && exists(&sidecar) && has(&s, id), "the sidecar came back");
    // found and put back by hand: nothing more to say, and it isn't taken again
    let lost = in_bin(&dir).into_iter().find(|name| name.ends_with("a.jpg")).unwrap();
    std::fs::rename(dir.0.join("bin").join(lost), &a).unwrap();
    for command in ["edit.redo", "edit.undo"] {
        let said = step(&mut s, command);
        assert!(!said.contains("gone") && !said.contains("lost") && exists(&a), "{said}");
    }
    // another file under its name is not taken for it
    std::fs::remove_file(&a).unwrap();
    dir.file("a.jpg", "another");
    step(&mut s, "edit.redo");
    let undone = step(&mut s, "edit.undo");
    assert!(undone.contains("1 file was lost, and the file under its name now may be another one (look in the Recycle Bin)"), "{undone}");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "another");
}

/// An original that the move itself loses: its photos stay, for the person to locate it, and the answer doesn't say that
/// nothing changed. What was known of the file is forgotten.
#[test]
fn an_original_the_trash_loses_keeps_its_photos_and_is_not_said_to_be_unchanged() {
    let dir = Scratch::new("first-loses");
    let (locked, a, sidecar) = (dir.file("locked.jpg", "L"), dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = losing(&dir, "jpg", 1);
    let ids = [add(&mut s, &locked), add(&mut s, &a), add(&mut s, &a)];
    s.media.availability.found(&a);
    let said = try_trash(&mut s, &ids).unwrap_err().to_string();
    assert!(said.contains("look in the Recycle Bin") && !said.contains("nothing was changed"), "{said}");
    assert!(!exists(&a) && exists(&sidecar) && exists(&locked));
    assert!(ids.iter().all(|id| has(&s, *id)), "both photos of the lost file stay too");
    assert_ne!(s.media.availability.known(&a), Some(true), "it isn't there any more");
}

/// The window shows the first reason only: a lost file's comes before that of a file that stayed, whether or not other
/// photos left.
#[test]
fn a_lost_file_is_told_of_before_one_that_stayed() {
    for (other, leaves) in [("b.png", 1), ("nas/b.png", 0)] {
        let dir = Scratch::new(&format!("lost-first-{leaves}"));
        let (locked, a, b) = (dir.file("locked.jpg", "L"), dir.file("a.jpg", "A"), dir.file(other, "B"));
        let mut s = losing(&dir, "jpg", 1);
        let ids = [&locked, &a, &b].map(|file| add(&mut s, file));
        let r = trash(&mut s, &ids);
        assert_eq!(r["removed"], leaves, "{r}");
        let failed: Vec<_> = r["failed"].as_array().unwrap().iter().map(|f| f["id"].as_u64().unwrap()).collect();
        assert_eq!(failed, [ids[1], ids[0]], "{r}");
    }
}

/// Another library was opened meanwhile: what the Trash lost does not come back, and the note says so.
#[test]
fn putting_back_says_which_file_is_lost() {
    let dir = Scratch::new("lost-put-back");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.png", "B"));
    let mut s = losing(&dir, "jpg", 1);
    let ids = [PhotoId(add(&mut s, &a)), PhotoId(add(&mut s, &b))];
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    let note = work.put_back(&mut s).unwrap_or_default();
    assert!(note.contains("look in the Recycle Bin"), "{note}");
    assert!(!exists(&a) && exists(&b), "the other one is back");
}

/// A sidecar that the move loses is neither in the Trash nor left in its folder: the answer names it, and so does undo.
#[test]
fn a_sidecar_the_trash_loses_is_told_of() {
    let dir = Scratch::new("sidecar-lost");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    let mut s = losing(&dir, "xmp", 1);
    let id = add(&mut s, &a);
    let r = trash(&mut s, &[id]);
    assert_eq!((&r["removed"], &r["trashed"], &r["sidecarsLeft"]), (&json!(1), &json!(1), &json!(0)), "{r}");
    assert_eq!(r["sidecarsLost"], json!([{"path": sidecar, "why": "look in the Recycle Bin"}]), "{r}");
    let undone = step(&mut s, "edit.undo");
    assert!(undone.contains("1 file is gone from its folder (look in the Recycle Bin)"), "{undone}");
    assert!(exists(&a) && !exists(&sidecar) && has(&s, id));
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
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    let erase: HashSet<PhotoId> = ids.iter().copied().collect();
    let r = plan.work(&s, survey, &erase, &cancel, None).unwrap().finish(&mut s, C).result.unwrap();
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
    fn trash_here(&self, folder: &Path) -> TrashHere {
        self.inner.trash_here(folder)
    }
    fn erase(&self, path: &Path) -> std::io::Result<()> {
        if self.asked.swap(true, Ordering::Relaxed) { std::fs::remove_file(path) } else { Err(std::io::Error::other("busy")) }
    }
}

struct UnknownTrash(FolderBin);

impl Bin for UnknownTrash {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        self.0.trash(path)
    }
}

#[test]
fn an_unexpected_no_trash_requires_consent_for_the_ids_reported_by_the_attempt() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("unknown-trash");
    let (asked, unasked) = (dir.file("nas/a.jpg", "A"), dir.file("nas/b.jpg", "B"));
    let mut s = Session::new();
    s.trash = Arc::new(UnknownTrash(FolderBin::default()));
    let (one, two) = (PhotoId(add(&mut s, &asked)), PhotoId(add(&mut s, &unasked)));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[one], C).unwrap();
    let survey = plan.survey(&cancel, None);
    assert!(survey.no_trash_ids().next().is_none());
    let consent = HashSet::from([one, two]);
    let first = plan.work(&s, survey, &consent, &cancel, None).unwrap().finish(&mut s, C);
    assert_eq!(first.result.unwrap()["noTrash"], json!([one.0]));
    assert!(exists(&asked) && has(&s, one.0));
    assert_eq!(first.retry_survey.no_trash_ids().collect::<Vec<_>>(), [one]);

    let retry = TrashPlan::new(&s, &[one, two], C).unwrap();
    let r = retry.work(&s, first.retry_survey, &consent, &cancel, None).unwrap().finish(&mut s, C).result.unwrap();
    assert_eq!(r["erased"], 1, "{r}");
    assert_eq!(r["noTrash"], json!([two.0]), "{r}");
    assert!(!exists(&asked) && !has(&s, one.0));
    assert!(exists(&unasked) && has(&s, two.0));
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
fn sidecars_left_behind_are_counted_by_directory_entry() {
    let dir = Scratch::new("left-spellings");
    let (raw, jpg) = (dir.file("IMG_1.dng", "R"), dir.file("img_1.jpg", "J"));
    let (_mov, shared) = (dir.file("IMG_1.mov", "V"), dir.file("IMG_1.xmp", "<xmp/>"));
    let another_entry = match std::fs::hard_link(&shared, dir.at("img_1.xmp")) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(e) => panic!("{e}"),
    };
    let mut s = session(&dir);
    let ids = [add(&mut s, &raw), add(&mut s, &jpg)];
    let r = trash(&mut s, &ids);
    assert_eq!(r["removed"], 2, "{r}");
    assert!(exists(&shared), "the video may use it");
    assert_eq!(r["sidecarsLeft"], 1 + u64::from(another_entry), "{r}");
}

/// Waits (up to a deadline, no fixed sleeps) until `cond` holds.
fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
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
    assert!(s.media.availability.sweep(vec![a.clone()]));
    wait_for("the sweep", || s.media.availability.is_gone(&a));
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

#[test]
fn a_dropped_work_says_to_the_availability_cache_that_its_files_are_back() {
    let dir = Scratch::new("avail-dropped");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let id = PhotoId(add(&mut s, &a));
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&never, None);
    // the sweep finds the file gone while the work holds it
    assert!(s.media.availability.sweep(vec![a.clone()]));
    wait_for("the sweep", || s.media.availability.is_gone(&a));
    let before = s.media.availability.gone_generation();
    drop(work);
    assert!(exists(&a));
    assert!(!s.media.availability.is_gone(&a), "the file is there now, whatever the sweep said");
    assert_ne!(s.media.availability.gone_generation(), before, "what the grid shows is redrawn");
}

#[cfg(unix)]
#[test]
fn undo_refreshes_only_selected_aliases_that_still_lead_to_the_restored_entry() {
    let dir = Scratch::new("avail-alias");
    let original = dir.file("real/a.jpg", "A");
    let alternate = dir.file("elsewhere/a.jpg", "OTHER");
    for link in ["kept", "retargeted"] {
        std::os::unix::fs::symlink(dir.0.join("photos/real"), dir.at(link)).unwrap();
    }
    let (kept, retargeted) = (dir.at("kept/a.jpg"), dir.at("retargeted/a.jpg"));
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let paths = [original, kept, retargeted];
    let ids = paths.each_ref().map(|p| add(&mut s, p));
    let r = trash(&mut s, &ids);
    assert_eq!(r["trashed"], 1, "{r}");
    s.media.availability.sweep(paths.to_vec());
    wait_for("all paths to be found gone", || paths.iter().all(|p| s.media.availability.is_gone(p)));
    std::fs::write(&paths[0], "IN THE WAY").unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(paths.iter().all(|p| s.media.availability.is_gone(p)));
    s.execute("edit.redo", &json!({})).unwrap();
    std::fs::remove_file(&paths[0]).unwrap();
    std::fs::remove_file(dir.at("retargeted")).unwrap();
    std::os::unix::fs::symlink(Path::new(&alternate).parent().unwrap(), dir.at("retargeted")).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.media.availability.is_gone(&paths[0]));
    assert!(!s.media.availability.is_gone(&paths[1]));
    assert!(s.media.availability.is_gone(&paths[2]));
}

#[cfg(unix)]
#[test]
fn undo_restores_a_dangling_symlink_without_saying_its_original_or_alias_is_present() {
    let dir = Scratch::new("dangling-undo");
    let target = dir.file("target.jpg", "A");
    std::fs::create_dir(dir.at("real")).unwrap();
    let paths = [dir.at("real/a.jpg"), dir.at("alias/a.jpg")];
    std::os::unix::fs::symlink(&target, &paths[0]).unwrap();
    std::os::unix::fs::symlink(dir.at("real"), dir.at("alias")).unwrap();
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let ids = paths.each_ref().map(|p| add(&mut s, p));
    assert_eq!(trash(&mut s, &ids)["trashed"], 1);
    std::fs::remove_file(&target).unwrap();
    assert!(s.media.availability.sweep(paths.to_vec()));
    wait_for("both paths to be found gone", || paths.iter().all(|p| s.media.availability.is_gone(p)));

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(ids.iter().all(|id| has(&s, *id)));
    assert_eq!(std::fs::read_link(&paths[0]).unwrap(), Path::new(&target));
    assert!(paths.iter().all(|p| s.media.availability.is_gone(p)));
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(std::fs::symlink_metadata(&paths[0]).is_err());
    assert_eq!(in_bin(&dir).len(), 1);
}

/// A Trash that stops the work when a file went to it.
#[cfg(unix)]
struct CancelOnTrash {
    inner: FolderBin,
    cancel: Arc<AtomicBool>,
}

#[cfg(unix)]
impl Bin for CancelOnTrash {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        let moved = self.inner.trash(path);
        self.cancel.store(true, Ordering::Relaxed);
        moved
    }
}

#[cfg(unix)]
#[test]
fn a_stop_after_a_failed_move_returns_the_failure_and_the_photos_left_to_process() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("stop-after-failure");
    let (locked, next) = (dir.file("locked.jpg", "L"), dir.file("next.jpg", "N"));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = Session::new();
    s.trash = Arc::new(CancelOnTrash { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, cancel: cancel.clone() });
    let ids = [PhotoId(add(&mut s, &locked)), PhotoId(add(&mut s, &next))];
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&cancel, None);
    let r = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap().finish(&mut s, C).result.unwrap();
    assert_eq!(r["stopped"], 1, "{r}");
    assert_eq!(r["failed"][0]["id"], ids[0].0, "{r}");
    assert_eq!(r["removed"], 0, "{r}");
    assert!(ids.iter().all(|id| has(&s, id.0)) && exists(&locked) && exists(&next));
}

#[cfg(unix)]
#[test]
fn a_stop_after_moving_the_link_leaves_its_target_in_place() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("stop-after-link");
    let target = dir.file("target.jpg", "A");
    let link = dir.at("link.jpg");
    std::os::unix::fs::symlink("target.jpg", &link).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = Session::new();
    s.trash = Arc::new(CancelOnTrash { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, cancel: cancel.clone() });
    let (target_id, link_id) = (PhotoId(add(&mut s, &target)), PhotoId(add(&mut s, &link)));
    let plan = TrashPlan::new(&s, &[target_id, link_id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let r = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap().finish(&mut s, C).result.unwrap();
    assert_eq!(r["stopped"], 1, "{r}");
    assert_eq!(r["trashed"], 1, "{r}");
    assert!(has(&s, target_id.0) && exists(&target));
    assert!(!has(&s, link_id.0) && std::fs::symlink_metadata(&link).is_err());
}

#[cfg(unix)]
#[test]
fn a_stop_right_after_a_file_went_lets_its_other_spelling_leave_with_it() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("stop-link");
    let real = dir.file("real/b.jpg", "B");
    let sidecar = dir.file("real/b.xmp", "<xmp/>");
    std::os::unix::fs::symlink(dir.0.join("photos/real"), dir.0.join("photos/link")).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = Session::new();
    s.trash = Arc::new(CancelOnTrash { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, cancel: cancel.clone() });
    let (one, two) = (add(&mut s, &real), add(&mut s, &dir.at("link/b.jpg")));
    let ids = [PhotoId(one), PhotoId(two)];
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    let r = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap().finish(&mut s, C).result.unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64(), r["stopped"].as_u64()), (Some(2), Some(1), Some(0)), "{r}");
    assert!(!has(&s, one) && !has(&s, two) && !exists(&real));
    assert!(exists(&sidecar));
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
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

#[cfg(unix)]
#[test]
fn probing_and_listing_take_each_sidecar_entry_under_its_exact_name() {
    for num_photos in [1, 9] {
        let dir = Scratch::new("sidecar-entries");
        let upper = dir.file("p0.XMP", "XMP");
        let lower = dir.at("p0.xmp");
        let names = match std::fs::hard_link(&upper, &lower) {
            Ok(()) => vec!["p0.XMP", "p0.xmp"],
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => vec!["p0.XMP"],
            Err(e) => panic!("{e}"),
        };
        let mut s = session(&dir);
        let ids: Vec<_> = (0..num_photos).map(|i| add(&mut s, &dir.file(&format!("p{i}.jpg"), "J"))).collect();
        let r = trash(&mut s, &ids);
        assert_eq!(r["sidecarsLeft"], 0, "{r}");
        assert_eq!(in_bin(&dir).len(), ids.len() + names.len());
        assert!(!exists(&upper) && !exists(&lower));

        s.execute("edit.undo", &json!({})).unwrap();
        assert!(in_bin(&dir).is_empty());
        let mut restored: Vec<_> = std::fs::read_dir(dir.0.join("photos"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.to_ascii_lowercase().ends_with(".xmp"))
            .collect();
        restored.sort();
        assert_eq!(restored, names);
    }
}

#[test]
fn sidecars_under_every_spelling_that_is_read_go_with_their_file_and_come_back() {
    let dir = Scratch::new("sidecar-spellings");
    let photo = dir.file("IMG_1.CR3", "R");
    let sidecars = [dir.file("IMG_1.Xmp", "<xmp/>"), dir.file("IMG_1.cr3.xmp", "<xmp/>")];
    let mut s = session(&dir);
    let id = add(&mut s, &photo);
    let r = trash(&mut s, &[id]);
    assert_eq!((r["trashed"].as_u64(), r["sidecarsLeft"].as_u64()), (Some(3), Some(0)), "{r}");
    assert!(!exists(&photo) && sidecars.iter().all(|p| !exists(p)));
    s.execute("edit.undo", &json!({})).unwrap();
    let names: HashSet<_> = std::fs::read_dir(dir.at("")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(["IMG_1.CR3", "IMG_1.Xmp", "IMG_1.cr3.xmp"].iter().all(|n| names.contains(*n)), "{names:?}");
}

#[test]
fn a_file_replaced_since_the_person_was_shown_it_stays_with_its_photo() {
    let dir = Scratch::new("marked");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    let marks = FileMarks::read([(PhotoId(ia), Path::new(&a)), (PhotoId(ib), Path::new(&b))], || false);
    std::fs::write(&a, "another picture").unwrap();
    let never = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[PhotoId(ia), PhotoId(ib)], "photo.trashFiles").unwrap();
    let survey = plan.survey(&never, None);
    let work = plan.resolve(&s, survey).unwrap().only_as_marked(marks).work_real(&never, None);
    let r = s.finish_trash(work, "photo.trashFiles").unwrap();
    assert_eq!((r["removed"].as_u64(), r["failed"][0]["id"].as_u64()), (Some(1), Some(ia)), "{r}");
    assert!(has(&s, ia) && exists(&a));
    assert!(!has(&s, ib) && !exists(&b));
}

#[test]
fn undo_and_redo_can_leave_the_files_to_a_worker_that_reports_back() {
    let dir = Scratch::new("apart");
    let (a, b) = (dir.file("a.jpg", "A"), dir.file("b.jpg", "B"));
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &a), add(&mut s, &b));
    trash(&mut s, &[ia]);
    // undo: the photo is back at once; its files are not, and the commands that move files wait
    let (undone, files) = s.execute_trash_history_apart("edit.undo", &json!({}));
    undone.unwrap();
    let files = files.expect("the file work is handed over");
    assert!(has(&s, ia) && !exists(&a) && !exists(&sidecar), "the files wait for the worker");
    assert!(s.trash_busy());
    let e = s.execute("edit.redo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("being moved to the Trash"), "{e}");
    let done = std::thread::spawn(move || files.run()).join().unwrap();
    assert!(exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty());
    assert!(s.trash_busy(), "the lease is held until the session has recorded the result");
    assert_eq!(done.finish(&mut s), None, "nothing to say");
    assert!(!s.trash_busy());
    // redo: the same way, and the reversing step is stored, so an undo can follow
    let (redone, files) = s.execute_trash_history_apart("edit.redo", &json!({}));
    redone.unwrap();
    let files = files.expect("the file work of a redo is handed over too");
    assert!(!has(&s, ia) && exists(&a) && exists(&sidecar));
    assert_eq!(files.run().finish(&mut s), None);
    assert!(!exists(&a) && !exists(&sidecar) && has(&s, ib));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, ia) && exists(&a) && exists(&sidecar) && in_bin(&dir).is_empty());
}

#[test]
fn a_file_that_can_t_come_back_after_its_undo_step_was_discarded_is_kept_for_a_retry() {
    let dir = Scratch::new("apart-discarded");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let ia = add(&mut s, &a);
    trash(&mut s, &[ia]);
    let (undone, files) = s.execute_trash_history_apart("edit.undo", &json!({}));
    undone.unwrap();
    let files = files.unwrap();
    // a new edit discards the redo history, which holds the waiting entry
    select(&mut s, &[ia]);
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    std::fs::write(&a, "in the way").unwrap();
    assert!(files.run().finish(&mut s).is_some(), "it says what did not come back");
    assert!(!s.trash_busy());
    assert_eq!(s.pending_trash_restores(), 1);
    std::fs::remove_file(&a).unwrap();
    assert_eq!(s.retry_trash_restores().unwrap(), None);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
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
fn a_retargeted_folder_with_no_trash_needs_new_erase_consent_for_every_file() {
    let dir = Scratch::new("retarget-nas");
    let old = dir.file("nas/old/a.jpg", "OLD");
    let (a, b) = (dir.file("nas/new/a.jpg", "A"), dir.file("nas/new/b.jpg", "B"));
    let link = dir.at("link");
    std::os::unix::fs::symlink(dir.at("nas/old"), &link).unwrap();
    let mut s = session(&dir);
    s.trash = Arc::new(Retargeting {
        inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() },
        link: PathBuf::from(&link),
        to: PathBuf::from(dir.at("nas/new")),
    });
    let ids = [PhotoId(add(&mut s, &dir.at("link/a.jpg"))), PhotoId(add(&mut s, &dir.at("link/b.jpg")))];
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, "photo.trashFiles").unwrap();
    let survey = plan.survey(&cancel, None);
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(dir.at("nas/new"), &link).unwrap();
    let r = plan.work(&s, survey, &HashSet::from(ids), &cancel, None).unwrap().finish(&mut s, "photo.trashFiles").result.unwrap();
    assert_eq!(r["noTrash"], json!([ids[0].0, ids[1].0]), "{r}");
    assert_eq!(r["erased"], 0, "{r}");
    assert!(exists(&old) && exists(&a) && exists(&b));
}

#[cfg(unix)]
#[test]
fn erasing_a_file_keeps_it_for_a_link_elsewhere_that_leads_through_it() {
    let dir = Scratch::new("links-through");
    let (keeps, plain, entry) = (dir.file("nas/one/b.jpg", "B"), dir.file("nas/two/b.jpg", "B"), dir.file("nas/three/t/b.jpg", "T"));
    // a link elsewhere to the very file; an independent file of that name; a link to the same
    // target as another link of it that does not pass through the entry that is erased
    std::fs::create_dir_all(dir.0.join("photos/other/one")).unwrap();
    std::fs::create_dir_all(dir.0.join("photos/other/three")).unwrap();
    std::os::unix::fs::symlink(&keeps, dir.at("other/one/b.jpg")).unwrap();
    let independent = dir.file("third/b.jpg", "I");
    std::os::unix::fs::symlink(&entry, dir.at("other/three/b.jpg")).unwrap();
    let through = dir.0.join("photos/nas/three/b.jpg");
    std::os::unix::fs::symlink(&entry, &through).unwrap();
    let mut s = session(&dir);
    let (link, _independent, _to_target) =
        (add(&mut s, &dir.at("other/one/b.jpg")), add(&mut s, &independent), add(&mut s, &dir.at("other/three/b.jpg")));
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
fn erasing_keeps_an_entry_used_by_differently_named_links() {
    let dir = Scratch::new("erase-renamed-links");
    let direct = dir.file("nas/direct.jpg", "D");
    let final_hop = dir.file("nas/target.jpg", "T");
    std::os::unix::fs::symlink("direct.jpg", dir.at("nas/near.jpg")).unwrap();
    std::os::unix::fs::symlink("target.jpg", dir.at("nas/intermediate.jpg")).unwrap();
    std::os::unix::fs::symlink("nas/intermediate.jpg", dir.at("far.jpg")).unwrap();
    let mut s = session(&dir);
    let ids = [add(&mut s, &direct), add(&mut s, &final_hop)];
    let keepers = [add(&mut s, &dir.at("nas/near.jpg")), add(&mut s, &dir.at("far.jpg"))];

    let r = try_erasing(&mut s, &ids).unwrap();
    assert_eq!(r["shared"], 2, "{r}");
    assert_eq!(r["erased"], 0, "{r}");
    assert!(ids.iter().all(|id| !has(&s, *id)));
    assert!(keepers.iter().all(|id| has(&s, *id)));
    assert!(exists(&dir.at("nas/near.jpg")) && exists(&dir.at("far.jpg")));
}

#[cfg(unix)]
#[test]
fn moving_keeps_an_entry_used_by_a_differently_named_link_chain() {
    let dir = Scratch::new("trash-renamed-links");
    let target = dir.file("album/a.jpg", "A");
    let unrelated = dir.file("other/a.jpg", "B");
    std::os::unix::fs::symlink("a.jpg", dir.at("album/intermediate.jpg")).unwrap();
    let alias = dir.at("alias.jpg");
    std::os::unix::fs::symlink("album/intermediate.jpg", &alias).unwrap();
    let mut s = session(&dir);
    let keeper = add(&mut s, &alias);
    let ids = [add(&mut s, &target), add(&mut s, &unrelated)];

    let r = trash(&mut s, &ids);
    assert_eq!(r["shared"], 1, "{r}");
    assert_eq!(r["trashed"], 1, "{r}");
    assert!(has(&s, keeper) && exists(&alias) && !exists(&unrelated));
}

#[cfg(unix)]
#[test]
fn selected_link_chains_go_before_their_targets_in_either_selection_order() {
    for erase in [false, true] {
        for target_first in [false, true] {
            let dir = Scratch::new("selected-chain");
            let folder = if erase { "nas" } else { "album" };
            let target = dir.file(&format!("{folder}/target.jpg"), "A");
            let middle = dir.at(&format!("{folder}/middle.jpg"));
            let start = dir.at(&format!("{folder}/start.jpg"));
            std::os::unix::fs::symlink("target.jpg", &middle).unwrap();
            std::os::unix::fs::symlink("middle.jpg", &start).unwrap();
            let mut s = session(&dir);
            let mut ids = [add(&mut s, &start), add(&mut s, &middle), add(&mut s, &target)];
            if target_first {
                ids.reverse();
            }
            let r = if erase { try_erasing(&mut s, &ids).unwrap() } else { trash(&mut s, &ids) };
            assert_eq!(r[if erase { "erased" } else { "trashed" }], 3, "{r}");
            assert!(ids.iter().all(|id| !has(&s, *id)));
            assert!([&start, &middle, &target].iter().all(|path| std::fs::symlink_metadata(path).is_err()));
            if !erase {
                s.execute("edit.undo", &json!({})).unwrap();
                assert_eq!(std::fs::read_to_string(&start).unwrap(), "A");
                assert!(ids.iter().all(|id| has(&s, *id)));
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_selected_symlink_that_stays_without_consent_keeps_its_selected_target() {
    let dir = Scratch::new("unapproved-link");
    let target = dir.file("nas/target.jpg", "A");
    let link = dir.at("nas/link.jpg");
    std::os::unix::fs::symlink("target.jpg", &link).unwrap();
    let mut s = session(&dir);
    let (target_id, link_id) = (add(&mut s, &target), add(&mut s, &link));
    let r = job(&mut s, &[target_id, link_id], &[target_id], &RealFs).unwrap();
    assert_eq!(r["shared"], 1, "{r}");
    assert_eq!(r["noTrash"], json!([link_id]), "{r}");
    assert!(!has(&s, target_id) && has(&s, link_id));
    assert!(exists(&link) && exists(&target));
}

#[cfg(unix)]
#[test]
fn an_owner_added_after_work_can_use_a_chain_of_moved_entries() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("late-linked-owner");
    let target = dir.file("a.jpg", "A");
    let other = dir.file("b.jpg", "B");
    let link = dir.at("link.jpg");
    std::os::unix::fs::symlink("a.jpg", &link).unwrap();
    let mut s = session(&dir);
    let ids = [PhotoId(add(&mut s, &link)), PhotoId(add(&mut s, &target)), PhotoId(add(&mut s, &other))];
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
    assert_eq!(in_bin(&dir).len(), 3);

    let alias = dir.at("new.jpg");
    std::os::unix::fs::symlink("link.jpg", &alias).unwrap();
    let keeper = add(&mut s, &alias);
    let r = work.finish(&mut s, C).result.unwrap();
    assert_eq!(r["shared"], 2, "{r}");
    assert_eq!(r["trashed"], 1, "{r}");
    assert!(has(&s, keeper) && exists(&alias) && !exists(&other));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&other) && in_bin(&dir).is_empty());
}

#[test]
fn a_photo_relinked_after_work_keeps_its_sidecar() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("late-sidecar-owner");
    let photo = dir.file("a.jpg", "A");
    let sidecar = dir.file("a.xmp", "<xmp/>");
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &photo));
    let keeper = PhotoId(add(&mut s, &dir.at("b.dng")));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
    assert!(!exists(&sidecar));

    s.commit(
        "Relink",
        Op::Relink { id: keeper, file_name: "a.dng".into(), source: Source::File { path: dir.at("a.dng") }, format: None, kind: None },
    )
    .unwrap();
    let r = work.finish(&mut s, C).result.unwrap();
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
    assert_eq!(r["trashed"], 1, "{r}");
    assert!(has(&s, keeper.0) && exists(&sidecar) && !exists(&photo));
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
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    let work = plan.work(&s, survey, &HashSet::new(), &AtomicBool::new(false), None).unwrap();
    assert!(!exists(&a) && !exists(&sidecar), "the files moved");
    // another command links the photo to another file before the work is committed
    s.commit(
        "Relink",
        Op::Relink { id: PhotoId(ia), file_name: "n.jpg".into(), source: Source::File { path: new.clone() }, format: None, kind: None },
    )
    .unwrap();
    let r = work.finish(&mut s, C).result.unwrap();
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
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    let work = plan.work(&s, survey, &HashSet::new(), &AtomicBool::new(false), None).unwrap();
    s.commit(
        "Relink",
        Op::Relink { id: PhotoId(one), file_name: "n.jpg".into(), source: Source::File { path: new.clone() }, format: None, kind: None },
    )
    .unwrap();
    let r = work.finish(&mut s, C).result.unwrap();
    assert_eq!((r["removed"].as_u64(), r["trashed"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(has(&s, one) && !has(&s, two) && !exists(&shared), "the file stays in the Trash with the photo that left");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, two) && exists(&shared));
}

#[test]
fn trash_handoffs_require_the_original_library_even_with_matching_records() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("trash-handoffs");
    let path = dir.file("a.jpg", "A");
    let mut source = session(&dir);
    let mut other = session(&dir);
    let id = PhotoId(add(&mut source, &path));
    assert_eq!(id.0, add(&mut other, &path));
    let cancel = AtomicBool::new(false);

    source.media.availability.run_in_background(Arc::new(|| {}));
    let plan = TrashPlan::new(&source, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    assert!(plan.work(&other, survey, &HashSet::new(), &cancel, None).is_err());
    assert!(exists(&path) && in_bin(&dir).is_empty());

    let plan = TrashPlan::new(&source, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&source, survey, &HashSet::new(), &cancel, None).unwrap();
    other.media.availability.run_in_background(Arc::new(|| {}));
    assert!(source.media.availability.sweep(vec![path.clone()]));
    assert!(other.media.availability.sweep(vec![path.clone()]));
    wait_for("both libraries' sweeps", || source.media.availability.is_gone(&path) && other.media.availability.is_gone(&path));
    let history = other.undo.len();
    let finished = work.finish(&mut other, C);

    assert!(finished.result.is_err());
    assert_eq!(finished.recovery.pending(), 0);
    assert!(exists(&path) && in_bin(&dir).is_empty());
    assert!(has(&source, id.0) && has(&other, id.0));
    assert_eq!(other.undo.len(), history);
    assert!(!source.media.availability.is_gone(&path));
    assert!(other.media.availability.is_gone(&path));
}

#[test]
fn compensation_retries_only_files_it_could_not_put_back() {
    const C: &str = "photo.trashFiles";
    for refuse_commit in [false, true] {
        let dir = Scratch::new("restore-retry");
        let (photo, sidecar, replacement) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"), dir.file("b.jpg", "B"));
        let mut s = session(&dir);
        let id = PhotoId(add(&mut s, &photo));
        let cancel = AtomicBool::new(false);
        let plan = TrashPlan::new(&s, &[id], C).unwrap();
        let survey = plan.survey(&cancel, None);
        let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();

        if refuse_commit {
            // A malformed folder can arrive with photo members. Changing it while leaving a
            // member in it is refused by the catalog's SetAlbumPhotos.
            let keep = PhotoId(add(&mut s, &replacement));
            let mut folder = lightcraft_catalog::Album::new(s.catalog.alloc_album_id(), "Folder");
            folder.folder = true;
            folder.photos = vec![id, keep];
            s.commit("Add malformed folder", Op::AddAlbum { album: folder }).unwrap();
        } else {
            s.commit("Relink", Op::Relink { id, file_name: "b.jpg".into(), source: Source::File { path: replacement }, format: None, kind: None })
                .unwrap();
        }
        std::fs::write(&photo, "IN THE WAY").unwrap();
        let mut finished = work.finish(&mut s, C);
        let error = finished.result.unwrap_err().to_string();
        assert!(error.contains("could not be put back"), "{error}");
        assert!(!error.contains("nothing was changed"), "{error}");
        assert_eq!(finished.recovery.pending(), 2);
        assert!(has(&s, id.0) && !exists(&sidecar));
        assert!(finished.recovery.retry(&s).is_some());
        assert_eq!(finished.recovery.pending(), 2);
        assert!(!exists(&sidecar));
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "IN THE WAY");

        std::fs::remove_file(&photo).unwrap();
        assert!(finished.recovery.retry(&s).is_none());
        assert_eq!(finished.recovery.pending(), 0);
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "A");
        assert!(exists(&sidecar) && in_bin(&dir).is_empty());
    }
}

#[test]
fn compensation_retries_a_blocked_sidecar_only_beside_its_genuine_original() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("retry-compensated-sidecar");
    let (photo, sidecar, replacement) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"), dir.file("b.jpg", "B"));
    let genuine = dir.at("genuine.jpg");
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &photo));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
    s.commit("Relink", Op::Relink { id, file_name: "b.jpg".into(), source: Source::File { path: replacement }, format: None, kind: None }).unwrap();
    std::fs::write(&sidecar, "IN THE WAY").unwrap();

    let mut finished = work.finish(&mut s, C);
    assert!(finished.result.is_err());
    assert_eq!(finished.recovery.pending(), 1);
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "A");
    std::fs::rename(&photo, &genuine).unwrap();
    std::fs::remove_file(&sidecar).unwrap();

    let error = finished.recovery.retry(&s).unwrap();
    assert!(error.contains(&photo) && error.contains("missing, changed or unverifiable"), "{error}");
    assert_eq!(finished.recovery.pending(), 1);
    assert!(!exists(&sidecar));

    std::fs::rename(&genuine, &photo).unwrap();
    assert!(finished.recovery.retry(&s).is_none());
    assert_eq!(finished.recovery.pending(), 0);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "XMP");
    assert!(in_bin(&dir).is_empty());
}

#[test]
fn a_new_sidecar_owner_leaves_the_original_with_undo_while_recovery_waits_for_it() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("retry-new-owner-sidecar");
    let (photo, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"));
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &photo));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
    let owner = add(&mut s, &dir.file("a.dng", "DNG"));
    std::fs::write(&sidecar, "IN THE WAY").unwrap();

    let finished = work.finish(&mut s, C);
    assert_eq!(finished.result.unwrap()["pendingRestores"], 1);
    s.keep_trash_recovery(finished.recovery);
    assert!(has(&s, owner) && !has(&s, id.0));
    assert!(!exists(&photo));
    std::fs::remove_file(&sidecar).unwrap();
    std::fs::write(&photo, "REPLACEMENT").unwrap();

    let error = s.execute("library.retryTrashRestores", &json!({})).unwrap_err().to_string();
    assert!(error.contains(&photo) && error.contains("missing, changed or unverifiable"), "{error}");
    assert_eq!(s.pending_trash_restores(), 1);
    assert!(!exists(&sidecar));
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "REPLACEMENT");

    std::fs::remove_file(&photo).unwrap();
    s.undo_step().unwrap();
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "A");
    assert_eq!(s.execute("library.retryTrashRestores", &json!({})).unwrap()["restored"], 1);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "XMP");
    assert!(in_bin(&dir).is_empty());
}

#[cfg(unix)]
#[test]
fn compensation_waits_for_a_retargeted_parent_link_to_point_back() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("compensate-retargeted-folder");
    let photo = dir.file("original/a.jpg", "A");
    let sidecar = dir.file("original/a.xmp", "XMP");
    let replacement = dir.file("other/b.jpg", "B");
    let link = dir.at("alias");
    std::os::unix::fs::symlink(dir.at("original"), &link).unwrap();
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &dir.at("alias/a.jpg")));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
    s.commit("Relink", Op::Relink { id, file_name: "b.jpg".into(), source: Source::File { path: replacement }, format: None, kind: None }).unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(dir.at("other"), &link).unwrap();

    let mut finished = work.finish(&mut s, C);
    let error = finished.result.unwrap_err().to_string();
    assert!(error.contains("original folder changed"), "{error}");
    assert_eq!(finished.recovery.pending(), 2);
    assert!(!exists(&dir.at("other/a.jpg")) && !exists(&dir.at("other/a.xmp")));

    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(dir.at("original"), &link).unwrap();
    assert!(finished.recovery.retry(&s).is_none());
    assert!(exists(&photo) && exists(&sidecar) && in_bin(&dir).is_empty());
}

#[test]
fn partial_trash_commit_replays_only_the_files_of_photos_that_left() {
    const C: &str = "photo.trashFiles";
    for blocked in [false, true] {
        let dir = Scratch::new("partial-trash");
        let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "XMP"));
        let (b, shared) = (dir.file("b.jpg", "B"), dir.file("shared.jpg", "S"));
        let mut s = session(&dir);
        let [ia, ib, first, second] = [&a, &b, &shared, &shared].map(|p| PhotoId(add(&mut s, p)));
        let cancel = AtomicBool::new(false);
        let plan = TrashPlan::new(&s, &[ia, ib, first, second], C).unwrap();
        let survey = plan.survey(&cancel, None);
        let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
        assert_eq!(in_bin(&dir).len(), 4);
        if blocked {
            std::fs::write(&a, "IN THE WAY").unwrap();
        }

        let finished = work.finish_with_commit(&mut s, C, |s, label, op| {
            // Inject a batch failure whose rollback restored b and the second shared photo.
            // AddPhoto can only fail for a duplicate today, so inject the remaining photo
            // removals at the commit boundary with the same catalog and undo state.
            let Op::Batch { ops } = op else { panic!("expected a deletion batch") };
            let ops = ops.into_iter().filter(|op| matches!(op, Op::RemovePhoto { id } if [ia, first].contains(id))).collect();
            s.commit(label, Op::Batch { ops })?;
            Err(CatalogError::PartlyApplied {
                cause: Box::new(CatalogError::Invalid("injected batch failure".into())),
                remaining: Box::new(s.undo.last().unwrap().op.clone()),
            }
            .into())
        });
        let error = finished.result.unwrap_err();
        assert!(matches!(&error, crate::EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{error}");
        assert_eq!(error.to_string().contains("could not be put back"), blocked, "{error}");
        assert_eq!(finished.recovery.pending(), 0, "the undo entry owns the outstanding put-back");
        assert!(!has(&s, ia.0) && !has(&s, first.0));
        assert!(has(&s, ib.0) && has(&s, second.0));
        assert!(exists(&b) && exists(&shared));
        assert_eq!(exists(&sidecar), !blocked);
        if blocked {
            assert!(error.to_string().contains("1 file left in the Trash"), "{error}");
            assert!(in_bin(&dir).iter().any(|name| name.ends_with("-a.xmp")));
            assert_eq!(std::fs::read_to_string(&a).unwrap(), "IN THE WAY");
            std::fs::remove_file(&a).unwrap();
        }

        s.execute("edit.undo", &json!({})).unwrap();
        assert!(has(&s, ia.0) && has(&s, first.0));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "A");
        assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "XMP");
        assert!(in_bin(&dir).is_empty());
        s.execute("edit.redo", &json!({})).unwrap();
        assert!(!has(&s, ia.0) && !has(&s, first.0));
        assert!(has(&s, ib.0) && has(&s, second.0));
        assert!(!exists(&a) && !exists(&sidecar));
        assert!(exists(&b) && exists(&shared));
        assert_eq!(in_bin(&dir).len(), 2);
    }
}

#[test]
fn invalid_membership_is_rejected_before_an_irreversible_erase() {
    let dir = Scratch::new("erase-membership");
    let path = dir.file("nas/original.jpg", "A");
    let mut s = session(&dir);
    let id = add(&mut s, &path);
    let locked = add(&mut s, &dir.file("locked.jpg", "B"));
    let mut folder = lightcraft_catalog::Album::new(s.catalog.alloc_album_id(), "Folder");
    folder.folder = true;
    folder.photos = vec![PhotoId(id), PhotoId(locked)];
    s.commit("Add malformed folder", Op::AddAlbum { album: folder }).unwrap();

    let error = run(&mut s, "photo.trashFiles", &[id, locked], json!({"noTrash": "delete"})).unwrap_err();
    assert!(error.to_string().contains("album"), "{error}");
    assert!(has(&s, id) && has(&s, locked));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "A");
}

#[test]
fn a_rejected_catalog_commit_identifies_the_erased_original() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("erase-commit-failure");
    let path = dir.file("nas/lost.jpg", "A");
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &path));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::from([id]), &cancel, None).unwrap();
    let finished = work.finish_with_commit(&mut s, C, |_, _, _| Err(crate::EngineError::Other("commit rejected".into())));
    let error = finished.result.unwrap_err().to_string();
    assert!(has(&s, id.0) && !exists(&path));
    assert!(error.contains("commit rejected") && error.contains("lost.jpg") && error.contains(&format!("photo {}", id.0)), "{error}");
    let report = s.execute("library.lastFailedTrashCommit", &json!({})).unwrap();
    assert_eq!(report, json!([{"id": id.0, "path": path, "recordRemoved": false}]));
}

#[test]
fn a_failed_album_rollback_does_not_give_history_files_of_restored_photos() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("partial-album-rollback");
    let path = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &path));
    let mut folder = lightcraft_catalog::Album::new(s.catalog.alloc_album_id(), "Folder");
    folder.folder = true;
    folder.photos = vec![id];
    s.commit("Add malformed folder", Op::AddAlbum { album: folder }).unwrap();
    let history = s.undo.len();
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
    let finished = work.finish_with_commit(&mut s, C, |s, label, op| {
        let Op::Batch { mut ops } = op else { panic!("expected a deletion batch") };
        // The missing photo rejects the batch after the deletion. Rollback restores the
        // deleted photo, then refuses to restore the malformed folder's membership.
        ops.push(Op::RemovePhoto { id: PhotoId(id.0 + 1) });
        s.commit(label, Op::Batch { ops })
    });

    assert!(matches!(finished.result, Err(crate::EngineError::Catalog(CatalogError::PartlyApplied { .. }))));
    assert_eq!(s.undo.len(), history + 1);
    assert!(s.undo.last().unwrap().trash.is_none());
    assert_eq!(finished.recovery.pending(), 0);
    assert!(has(&s, id.0) && exists(&path) && in_bin(&dir).is_empty());
}

#[test]
fn sidecars_left_by_an_erase_are_reported_when_the_relinked_record_stays() {
    let dir = Scratch::new("relinked-after-erase");
    let (a, sidecar, replacement) = (dir.file("nas/a.jpg", "A"), dir.file("nas/a.xmp", "<xmp/>"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let id = PhotoId(add(&mut s, &a));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::from([id]), &cancel, None).unwrap();
    s.commit("Relink", Op::Relink { id, file_name: "b.jpg".into(), source: Source::File { path: replacement }, format: None, kind: None }).unwrap();
    let r = work.finish(&mut s, "photo.trashFiles").result.unwrap();
    assert_eq!(r["removed"], 0, "{r}");
    assert_eq!(r["erased"], 1, "{r}");
    assert_eq!(r["sidecarsLeft"], 1, "{r}");
    assert!(!exists(&a) && exists(&sidecar));
}

#[test]
fn a_directory_with_the_matching_stem_cannot_keep_a_sidecar() {
    let dir = Scratch::new("not-sidecar-owners");
    let (a, sidecar) = (dir.file("a.jpg", "A"), dir.file("a.xmp", "<xmp/>"));
    std::fs::create_dir(dir.at("a.mov")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.at("missing"), dir.at("a.wav")).unwrap();
    let mut s = session(&dir);
    let id = add(&mut s, &a);
    let r = trash(&mut s, &[id]);
    assert_eq!(r["trashed"], 2, "{r}");
    assert!(!exists(&sidecar) && Path::new(&dir.at("a.mov")).is_dir());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exists(&sidecar));
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!exists(&sidecar));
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

/// A disk that ignores letter case in its checks, over the real one: `X.xmp` is a file when
/// `X.XMP` is the entry's name.
struct FoldingFs;

impl FoldingFs {
    /// The entry of `p`'s folder that `p` names, in any letter case.
    fn entry(p: &Path) -> Option<PathBuf> {
        let (folder, name) = (p.parent()?, p.file_name()?.to_string_lossy().to_lowercase());
        std::fs::read_dir(folder).ok()?.flatten().find(|e| e.file_name().to_string_lossy().to_lowercase() == name).map(|e| e.path())
    }
}

impl MoveFs for FoldingFs {
    fn exists(&self, p: &Path) -> bool {
        Self::entry(p).is_some()
    }
    fn is_file(&self, p: &Path) -> bool {
        Self::entry(p).is_some_and(|e| e.is_file())
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        match (Self::entry(a), Self::entry(b)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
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

#[test]
fn a_sidecar_of_a_few_photos_goes_and_comes_back_under_its_exact_name_on_a_disk_that_ignores_case() {
    let dir = Scratch::new("few-case");
    let photo = dir.file("IMG_1.jpg", "J");
    let sidecar = dir.file("IMG_1.XMP", "<xmp/>");
    let mut s = session(&dir);
    let id = add(&mut s, &photo);
    let r = job(&mut s, &[id], &[], &FoldingFs).unwrap();
    assert_eq!((r["trashed"].as_u64(), r["sidecarsLeft"].as_u64()), (Some(2), Some(0)), "{r}");
    assert!(!exists(&photo) && !exists(&sidecar));
    assert!(in_bin(&dir).iter().any(|n| n.ends_with("-IMG_1.XMP")), "{:?}", in_bin(&dir));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(std::fs::read_dir(dir.at("")).unwrap().any(|e| e.unwrap().file_name() == "IMG_1.XMP"));
}

/// A Trash that stops the work when a file can't be moved to it.
struct CancelOnFailure {
    inner: FolderBin,
    cancel: Arc<AtomicBool>,
}

impl Bin for CancelOnFailure {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        let moved = self.inner.trash(path);
        if moved.is_err() {
            self.cancel.store(true, Ordering::Relaxed);
        }
        moved
    }
}

#[test]
fn a_stop_after_a_photo_failed_with_nothing_removed_reports_the_failed_and_the_stopped() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("stop-failed");
    let (locked, other) = (dir.file("locked.jpg", "L"), dir.file("b.jpg", "B"));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = Session::new();
    s.trash = Arc::new(CancelOnFailure { inner: FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }, cancel: cancel.clone() });
    let (il, io) = (add(&mut s, &locked), add(&mut s, &other));
    let plan = TrashPlan::new(&s, &[PhotoId(il), PhotoId(io)], C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    let r = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap().finish(&mut s, C).result.unwrap();
    assert_eq!((r["removed"].as_u64(), r["stopped"].as_u64(), r["failed"].as_array().map(Vec::len)), (Some(0), Some(1), Some(1)), "{r}");
    assert!(has(&s, il) && has(&s, io) && exists(&locked) && exists(&other));
}

#[test]
fn photos_on_a_disk_without_a_trash_whose_files_would_not_be_erased_leave_without_consent() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("no-trash-no-erase");
    let (there, kept) = (dir.file("nas/there.jpg", "T"), dir.file("nas/kept.jpg", "K"));
    let gone = dir.at("nas/gone.jpg");
    let nas_bin = bin(&dir);
    let mut s = Session::new();
    s.trash = nas_bin.clone();
    let (ithere, igone, ikept) = (add(&mut s, &there), add(&mut s, &gone), add(&mut s, &kept));
    // another photo that stays uses the file of `kept`
    let stays = add(&mut s, &kept);
    let ids = [PhotoId(ithere), PhotoId(igone), PhotoId(ikept)];
    // the question is about the one file that would be erased
    let plan = TrashPlan::new(&s, &ids, C).unwrap();
    let survey = plan.survey(&AtomicBool::new(false), None);
    assert_eq!(survey.no_trash_ids().collect::<Vec<_>>(), [PhotoId(ithere)]);
    // (the plan holds the lease until it is dropped)
    drop(plan);
    // and so is the answer of the work, which never offers a file without consent to the Trash
    let r = job(&mut s, &[ithere, igone, ikept], &[], &RealFs).unwrap();
    assert_eq!(r["noTrash"], json!([ithere]), "{r}");
    assert_eq!((r["missing"].as_u64(), r["shared"].as_u64(), r["removed"].as_u64()), (Some(1), Some(1), Some(2)), "{r}");
    assert!(has(&s, ithere) && !has(&s, igone) && !has(&s, ikept) && has(&s, stays));
    assert!(exists(&there) && exists(&kept));
    assert!(nas_bin.calls.lock().unwrap().is_empty(), "{:?}", nas_bin.calls.lock().unwrap());
}

#[test]
fn a_redo_says_to_the_availability_cache_that_the_file_is_gone_from_its_place() {
    let dir = Scratch::new("avail-redo");
    let a = dir.file("a.jpg", "A");
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let id = add(&mut s, &a);
    trash(&mut s, &[id]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.media.availability.exists(&a), Some(true), "the undo put it back");
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!exists(&a));
    assert_ne!(s.media.availability.exists(&a), Some(true), "what was cached before the file went is not believed");
}

#[test]
fn a_new_owner_reaching_the_file_by_another_spelling_is_not_missing_once_the_file_is_put_back() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("avail-owner");
    let real = dir.file("real/a.jpg", "A");
    let mut s = session(&dir);
    s.media.availability.run_in_background(Arc::new(|| {}));
    let id = PhotoId(add(&mut s, &real));
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::new(&s, &[id], C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(&s, survey, &HashSet::new(), &cancel, None).unwrap();
    // a photo that reaches the moved file by another spelling of its folder comes while the file is away,
    // and is found missing
    let alias = dir.at("real/../real/a.jpg");
    let owner = add(&mut s, &alias);
    assert!(s.media.availability.sweep(vec![alias.clone()]));
    wait_for("the sweep", || s.media.availability.is_gone(&alias));
    let r = work.finish(&mut s, C).result.unwrap();
    // the photo leaves, its file stays with the new owner
    assert_eq!((r["removed"].as_u64(), r["shared"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(exists(&real) && has(&s, owner) && !has(&s, id.0));
    assert_eq!(s.media.availability.exists(&real), Some(true), "the put-back refreshed the original path");
    assert!(!s.media.availability.is_gone(&alias), "the file is back, and this photo reaches it");
}

// ---- The commands

#[test]
fn both_trash_commands_invalidate_cached_originals_and_their_aliases() {
    for recently_deleted in [false, true] {
        let dir = Scratch::new("avail-trash");
        let moved = dir.file("photoset/a.jpg", "A");
        let aliases = [dir.at("photoset/./a.jpg"), dir.at("photoset/../photoset/a.jpg")];
        let erased = dir.file("nas/b.jpg", "B");
        let kept = dir.file("locked.jpg", "L");
        let paths = [&moved, &aliases[0], &aliases[1], &erased, &kept];
        let mut s = session(&dir);
        let ids: Vec<_> = paths.iter().map(|path| add(&mut s, path)).collect();
        s.media.availability.run_in_background(Arc::new(|| {}));
        s.files_found(&paths.map(|path| PathBuf::from(path.as_str())));
        assert!(paths.iter().all(|path| s.media.availability.exists(path) == Some(true)));

        let r = if recently_deleted {
            run(&mut s, "photo.delete", &ids, json!({})).unwrap();
            s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash", "noTrash": "delete"})).unwrap()
        } else {
            run(&mut s, "photo.trashFiles", &ids, json!({"noTrash": "delete"})).unwrap()
        };
        assert_eq!(r["removed"], 4, "{r}");
        assert_eq!(r["trashed"], 1, "{r}");
        assert_eq!(r["erased"], 1, "{r}");
        for path in &paths[..4] {
            assert!(!exists(path));
            assert_ne!(s.media.availability.exists(path), Some(true), "{path}");
        }
        assert_eq!(s.media.availability.exists(&kept), Some(true));
    }
}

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
    const C: &str = "library.emptyRecentlyDeleted";
    let dir = Scratch::new("empty-no-trash");
    let (near, far) = (dir.file("a.jpg", "A"), dir.file("nas/b.jpg", "B"));
    let mut s = session(&dir);
    let (ia, ib) = (add(&mut s, &near), add(&mut s, &far));
    // a bad answer is an error whatever Recently Deleted holds
    for params in [json!([]), json!({"file": "trash"}), json!({"files": "trash", "noTrash": "shred"})] {
        assert!(s.execute(C, &params).is_err(), "{params}");
    }
    run(&mut s, "photo.delete", &[ia, ib], json!({})).unwrap();
    // …also when the files are to stay: nothing is taken out of the library on a guess
    for params in [json!([]), json!({"file": "trash"}), json!({"files": "trash", "noTrash": "shred"}), json!({"noTrash": "shred"})] {
        assert!(s.execute(C, &params).is_err(), "{params}");
    }
    assert!(exists(&near) && exists(&far) && has(&s, ia) && has(&s, ib));
    // by default the photo on the disk without a Trash stays, in Recently Deleted, with its file
    let r = s.execute(C, &json!({"files": "trash"})).unwrap();
    assert_eq!((r["deleted"].as_u64(), r["noTrash"].clone()), (Some(1), json!([ib])), "{r}");
    assert!(!has(&s, ia) && has(&s, ib) && exists(&far));
    // asked for by name, its file is erased
    let r = s.execute(C, &json!({"files": "trash", "noTrash": "delete"})).unwrap();
    assert_eq!((r["deleted"].as_u64(), r["erased"].as_u64()), (Some(1), Some(1)), "{r}");
    assert!(!has(&s, ib) && !exists(&far));
}

#[test]
fn trash_files_rejects_unreported_ids_and_invalid_retry_tokens() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("photo-retry-scope");
    let (far, near) = (dir.file("nas/a.jpg", "A"), dir.file("b.jpg", "B"));
    let mut s = session(&dir);
    let (a, b) = (add(&mut s, &far), add(&mut s, &near));
    let report = s.execute(C, &json!({"id": a})).unwrap();
    assert_eq!(report["noTrash"], json!([a]));
    let token = report["retryOf"].as_str().unwrap();

    for params in [
        json!({"ids": [a, b], "noTrash": "delete", "retryOf": token}),
        json!({"id": a, "retryOf": token}),
        json!({"id": a, "noTrash": "delete", "retryOf": "unknown"}),
        json!({"id": a, "noTrash": "delete", "retryOf": ""}),
        json!({"id": a, "noTrash": "delete", "retryOf": 1}),
    ] {
        let error = s.execute(C, &params).unwrap_err().to_string();
        assert!(error.contains("retryOf"), "{params}: {error}");
        assert!(has(&s, a) && has(&s, b) && exists(&far) && exists(&near), "{params}");
    }
    let retry = json!({"id": a, "noTrash": "delete", "retryOf": token});
    std::fs::rename(&far, dir.at("nas/saved.jpg")).unwrap();
    std::fs::write(&far, "REPLACEMENT").unwrap();
    let changed = s.execute(C, &retry).unwrap();
    assert_eq!(changed["changedOriginals"], json!([a]), "{changed}");
    assert_eq!(changed["noTrash"], json!([a]), "{changed}");
    assert!(has(&s, a) && exists(&far));
    let fresh = changed["retryOf"].as_str().unwrap();
    assert_ne!(token, fresh);
    assert!(s.execute(C, &retry).unwrap_err().to_string().contains("retryOf"));

    let accepted = json!({"id": a, "noTrash": "delete", "retryOf": fresh});
    let result = s.execute(C, &accepted).unwrap();
    assert_eq!(result["erased"], 1, "{result}");
    assert!(result.get("retryOf").is_none(), "{result}");
    assert!(!has(&s, a) && !exists(&far));
    assert!(s.execute(C, &accepted).unwrap_err().to_string().contains("retryOf"));
    assert!(has(&s, b) && exists(&near));
}

#[test]
fn a_null_retry_of_is_the_same_as_none() {
    let dir = Scratch::new("null-retry-of");
    let far = dir.file("nas/a.jpg", "A");
    let mut s = session(&dir);
    let a = add(&mut s, &far);
    let first = s.execute("photo.trashFiles", &json!({"id": a, "retryOf": null})).unwrap();
    assert_eq!(first["noTrash"], json!([a]), "{first}");
    assert!(has(&s, a) && exists(&far));
    let bulk = json!({"files": "trash", "retryOf": null, "noTrash": null});
    run(&mut s, "photo.delete", &[a], json!({})).unwrap();
    let r = s.execute("library.emptyRecentlyDeleted", &bulk).unwrap();
    assert_eq!(r["noTrash"], json!([a]), "{r}");
    assert!(exists(&far));
}

#[test]
fn empty_recently_deleted_retries_only_reported_photos_still_in_the_bin() {
    const C: &str = "library.emptyRecentlyDeleted";
    let dir = Scratch::new("bulk-retry-scope");
    let (first, restored, later) = (dir.file("nas/a.jpg", "A"), dir.file("nas/b.jpg", "B"), dir.file("nas/c.jpg", "C"));
    let mut s = session(&dir);
    let (a, b, c) = (add(&mut s, &first), add(&mut s, &restored), add(&mut s, &later));
    run(&mut s, "photo.delete", &[a, b], json!({})).unwrap();
    let report = s.execute(C, &json!({"files": "trash"})).unwrap();
    assert_eq!(report["noTrash"].as_array().unwrap().len(), 2, "{report}");
    let token = report["retryOf"].as_str().unwrap();
    run(&mut s, "photo.restore", &[b], json!({})).unwrap();
    run(&mut s, "photo.delete", &[c], json!({})).unwrap();

    for params in [
        json!({"noTrash": "delete", "retryOf": token}),
        json!({"files": "trash", "noTrash": "delete", "retryOf": []}),
        json!({"files": "trash", "noTrash": "delete", "retryOf": "unknown"}),
    ] {
        let error = s.execute(C, &params).unwrap_err().to_string();
        assert!(error.contains("retryOf"), "{params}: {error}");
        assert!(has(&s, a) && has(&s, b) && has(&s, c) && exists(&first) && exists(&restored) && exists(&later));
    }

    let retry = json!({"files": "trash", "noTrash": "delete", "retryOf": token});
    let result = s.execute(C, &retry).unwrap();
    assert_eq!(result["deleted"], 1, "{result}");
    assert_eq!(result["erased"], 1, "{result}");
    assert!(!has(&s, a) && !exists(&first));
    assert!(has(&s, b) && exists(&restored));
    assert!(s.execute(C, &retry).unwrap_err().to_string().contains("retryOf"));
    assert!(s.catalog.photo(PhotoId(c)).unwrap().deleted && exists(&later));

    let direct = s.execute(C, &json!({"files": "trash", "noTrash": "delete"})).unwrap();
    assert_eq!(direct["erased"], 1, "{direct}");
    assert!(!has(&s, c) && !exists(&later));
    assert!(s.execute(C, &retry).unwrap_err().to_string().contains("retryOf"), "even when the bin is empty");
}

#[test]
fn an_overlapping_report_expires_the_old_report_for_both_commands() {
    const PHOTO: &str = "photo.trashFiles";
    const BULK: &str = "library.emptyRecentlyDeleted";
    let dir = Scratch::new("overlapping-reports");
    let (first, second) = (dir.file("nas/a.jpg", "ORIGINAL"), dir.file("nas/b.jpg", "B"));
    let mut s = session(&dir);
    let (a, b) = (add(&mut s, &first), add(&mut s, &second));
    run(&mut s, "photo.delete", &[a, b], json!({})).unwrap();
    let old = s.execute(BULK, &json!({"files": "trash"})).unwrap();
    let old_token = old["retryOf"].as_str().unwrap();

    std::fs::rename(&first, dir.at("nas/saved.jpg")).unwrap();
    std::fs::write(&first, "REPLACEMENT").unwrap();
    let new = s.execute(PHOTO, &json!({"id": a})).unwrap();
    let new_token = new["retryOf"].as_str().unwrap();
    assert_ne!(new_token, old_token);

    for id in [a, b] {
        let params = json!({"id": id, "noTrash": "delete", "retryOf": old_token});
        assert!(s.execute(PHOTO, &params).unwrap_err().to_string().contains("retryOf"));
    }
    let params = json!({"files": "trash", "noTrash": "delete", "retryOf": old_token});
    assert!(s.execute(BULK, &params).unwrap_err().to_string().contains("retryOf"));
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "REPLACEMENT");
    assert!(has(&s, a) && has(&s, b) && exists(&second));

    let result = s.execute(BULK, &json!({"files": "trash", "noTrash": "delete", "retryOf": new_token})).unwrap();
    assert_eq!(result["erased"], 1, "{result}");
    assert!(!has(&s, a) && !exists(&first));
    assert!(has(&s, b) && exists(&second));
}

#[test]
fn merging_reports_prunes_candidates_for_photos_removed_elsewhere() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("prune-reports");
    let (first, second) = (dir.file("nas/a.jpg", "A"), dir.file("nas/b.jpg", "B"));
    let mut s = session(&dir);
    let (a, b) = (add(&mut s, &first), add(&mut s, &second));
    let old = s.execute(C, &json!({"id": a})).unwrap();
    let token = old["retryOf"].as_str().unwrap();
    run(&mut s, "photo.deletePermanently", &[a], json!({})).unwrap();
    assert!(!has(&s, a) && exists(&first));

    let other = s.execute(C, &json!({"id": b})).unwrap();
    assert_eq!(other["noTrash"], json!([b]));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(has(&s, a));
    let retry = json!({"id": a, "noTrash": "delete", "retryOf": token});
    assert!(s.execute(C, &retry).unwrap_err().to_string().contains("retryOf"));
    assert!(has(&s, a) && exists(&first));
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
fn a_trash_command_retry_only_erases_files_the_previous_attempt_could_identify() {
    let dir = Scratch::new("unknown-trash-command");
    let (asked, unasked) = (dir.file("nas/a.jpg", "A"), dir.file("nas/b.jpg", "B"));
    let mut s = Session::new();
    s.trash = Arc::new(UnknownTrash(FolderBin::default()));
    let (one, two) = (add(&mut s, &asked), add(&mut s, &unasked));

    let first = s.execute("photo.trashFiles", &json!({"ids": [one], "noTrash": "delete"})).unwrap();
    assert_eq!(first["noTrash"], json!([one]));
    assert!(exists(&asked) && has(&s, one));

    let retry = s.execute("photo.trashFiles", &json!({"ids": [one, two], "noTrash": "delete"})).unwrap();
    assert_eq!(retry["noTrash"], json!([two]));
    assert_eq!(retry["erased"], 1);
    assert!(!exists(&asked) && !has(&s, one));
    assert!(exists(&unasked) && has(&s, two));
}

#[test]
fn retrying_erase_requires_fresh_consent_after_a_photo_is_relinked() {
    const C: &str = "photo.trashFiles";
    let dir = Scratch::new("fresh-erase-survey");
    let (old, current) = (dir.file("nas/old/a.jpg", "OLD"), dir.file("nas/current/a.jpg", "CURRENT"));
    let mut s = session(&dir);
    let id = add(&mut s, &old);
    let first = s.execute(C, &json!({"ids": [id]})).unwrap();
    assert_eq!(first["noTrash"], json!([id]));
    s.commit(
        "Relink",
        Op::Relink { id: PhotoId(id), file_name: "a.jpg".into(), source: Source::File { path: current.clone() }, format: None, kind: None },
    )
    .unwrap();

    let retry = s.execute(C, &json!({"ids": [id], "noTrash": "delete"})).unwrap();
    assert_eq!(retry["noTrash"], json!([id]), "{retry}");
    assert_eq!(retry["changedOriginals"], json!([id]), "{retry}");
    assert_eq!(retry["erased"], 0, "{retry}");
    assert!(exists(&old) && exists(&current) && has(&s, id));

    let confirmed = s.execute(C, &json!({"ids": [id], "noTrash": "delete"})).unwrap();
    assert_eq!(confirmed["erased"], 1, "{confirmed}");
    assert!(exists(&old) && !exists(&current) && !has(&s, id));
}

#[test]
fn retrying_erase_requires_fresh_consent_after_the_file_is_replaced() {
    for surveyed in [true, false] {
        let dir = Scratch::new(if surveyed { "erase-replaced-known" } else { "erase-replaced-unknown" });
        let file = dir.file("nas/a.jpg", "ORIGINAL");
        let mut s = session(&dir);
        if !surveyed {
            s.trash = Arc::new(UnknownTrash(FolderBin { dir: dir.0.join("bin"), ..FolderBin::default() }));
        }
        let id = add(&mut s, &file);
        let first = run(&mut s, "photo.trashFiles", &[id], json!({})).unwrap();
        assert_eq!(first["noTrash"], json!([id]), "{first}");

        let unrelated = add(&mut s, &dir.file("nas/unrelated.jpg", "UNRELATED"));
        let other = run(&mut s, "photo.trashFiles", &[unrelated], json!({})).unwrap();
        assert_eq!(other["noTrash"], json!([unrelated]), "{other}");
        let movable = add(&mut s, &dir.file("normal.jpg", "NORMAL"));
        let moved = run(&mut s, "photo.trashFiles", &[movable], json!({})).unwrap();
        assert_eq!(moved["trashed"], 1, "{moved}");

        let original = dir.at("nas/original.jpg");
        std::fs::rename(&file, &original).unwrap();
        std::fs::write(&file, "REPLACEMENT").unwrap();

        let retry = run(&mut s, "photo.trashFiles", &[id], json!({"noTrash": "delete"})).unwrap();
        assert_eq!(retry["noTrash"], json!([id]), "{retry}");
        assert_eq!(retry["changedOriginals"], json!([id]), "{retry}");
        assert_eq!(retry["erased"], 0, "{retry}");
        assert!(has(&s, id));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "REPLACEMENT");

        let confirmed = run(&mut s, "photo.trashFiles", &[id], json!({"noTrash": "delete"})).unwrap();
        assert_eq!(confirmed["erased"], 1, "{confirmed}");
        assert!(!exists(&file) && !has(&s, id));
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "ORIGINAL");
    }
}

#[test]
fn an_erase_failure_keeps_the_previously_reported_original() {
    let dir = Scratch::new("erase-retry-after-failure");
    let file = dir.file("nas/a.jpg", "ORIGINAL");
    let mut s = Session::new();
    s.trash = Arc::new(EraseFailsOnce { inner: FolderBin::default(), asked: AtomicBool::new(false) });
    let id = add(&mut s, &file);
    let first = run(&mut s, "photo.trashFiles", &[id], json!({})).unwrap();
    assert_eq!(first["noTrash"], json!([id]), "{first}");
    assert!(run(&mut s, "photo.trashFiles", &[id], json!({"noTrash": "delete"})).is_err());

    std::fs::rename(&file, dir.at("nas/original.jpg")).unwrap();
    std::fs::write(&file, "REPLACEMENT").unwrap();
    let retry = run(&mut s, "photo.trashFiles", &[id], json!({"noTrash": "delete"})).unwrap();
    assert_eq!(retry["noTrash"], json!([id]), "{retry}");
    assert_eq!(retry["changedOriginals"], json!([id]), "{retry}");
    assert!(has(&s, id));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "REPLACEMENT");
}

#[test]
fn a_new_library_does_not_inherit_erase_evidence_for_the_same_photo_id() {
    let dir = Scratch::new("erase-retry-new-library");
    let file = dir.file("nas/a.jpg", "ORIGINAL");
    let mut s = session(&dir);
    let id = add(&mut s, &file);
    let first = run(&mut s, "photo.trashFiles", &[id], json!({})).unwrap();
    assert_eq!(first["noTrash"], json!([id]), "{first}");
    let token = first["retryOf"].as_str().unwrap();

    let mut other = session(&dir);
    let other_id = add(&mut other, &file);
    assert_eq!(id, other_id);
    let report = other.execute("photo.trashFiles", &json!({"id": id})).unwrap();
    assert_ne!(report["retryOf"].as_str().unwrap(), token);
    let scoped = json!({"id": id, "noTrash": "delete", "retryOf": token});
    assert!(other.execute("photo.trashFiles", &scoped).unwrap_err().to_string().contains("retryOf"));

    s.library_identity = Arc::new(());
    assert!(s.execute("photo.trashFiles", &scoped).unwrap_err().to_string().contains("retryOf"));
    let original = dir.at("nas/original.jpg");
    std::fs::rename(&file, &original).unwrap();
    std::fs::write(&file, "NEW LIBRARY").unwrap();
    let result = run(&mut s, "photo.trashFiles", &[id], json!({"noTrash": "delete"})).unwrap();
    assert_eq!(result["erased"], 1, "{result}");
    assert!(!exists(&file) && exists(&original));
}

#[cfg(unix)]
#[test]
fn both_trash_commands_can_erase_two_hard_links_in_one_request() {
    for recently_deleted in [false, true] {
        let dir = Scratch::new("erase-hard-links");
        let one = dir.file("nas/a.jpg", "A");
        let two = dir.at("nas/b.jpg");
        std::fs::hard_link(&one, &two).unwrap();
        let mut s = session(&dir);
        let ids = [add(&mut s, &one), add(&mut s, &two)];

        let result = if recently_deleted {
            run(&mut s, "photo.delete", &ids, json!({})).unwrap();
            s.execute("library.emptyRecentlyDeleted", &json!({"files": "trash", "noTrash": "delete"})).unwrap()
        } else {
            run(&mut s, "photo.trashFiles", &ids, json!({"noTrash": "delete"})).unwrap()
        };
        assert_eq!(result["erased"], 2, "{result}");
        assert_eq!(result["removed"], 2, "{result}");
        assert!(!exists(&one) && !exists(&two));
    }
}

fn local_trash_report(s: &mut Session, ids: &[PhotoId]) -> Value {
    const C: &str = "photo.trashFiles";
    let cancel = AtomicBool::new(false);
    let plan = TrashPlan::including_local(s, ids, C).unwrap();
    let survey = plan.survey(&cancel, None);
    let work = plan.work(s, survey, &HashSet::new(), &cancel, None).unwrap();
    s.finish_trash(work, C).unwrap()
}

#[test]
fn library_retries_keep_local_report_scope_with_or_without_a_token() {
    for (tokenless, recently_deleted) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = Scratch::new("library-local-retry");
        let original = dir.file("nas/a.jpg", "ORIGINAL");
        let replacement = dir.file("other/b.jpg", "REPLACEMENT");
        let sidecar = dir.file("other/b.xmp", "XMP");
        let mut s = session(&dir);
        let id = add(&mut s, &original);
        let report = local_trash_report(&mut s, &[PhotoId(id)]);
        assert_eq!(report["noTrash"], json!([id]));
        if tokenless {
            // A fresh report returned by the library command keeps the Local provenance too.
            std::fs::write(&original, "replacement on a known no-Trash disk").unwrap();
            let renewed = run(&mut s, "photo.trashFiles", &[id], json!({"noTrash": "delete"})).unwrap();
            assert_eq!(renewed["changedOriginals"], json!([id]), "{renewed}");
            assert!(renewed["retryOf"].is_string() && exists(&original), "{renewed}");
        }
        s.commit(
            "Relink",
            Op::Relink { id: PhotoId(id), file_name: "b.jpg".into(), source: Source::File { path: replacement.clone() }, format: None, kind: None },
        )
        .unwrap();
        let (command, mut params) = if recently_deleted {
            run(&mut s, "photo.delete", &[id], json!({})).unwrap();
            ("library.emptyRecentlyDeleted", json!({"files": "trash", "noTrash": "delete"}))
        } else {
            ("photo.trashFiles", json!({"id": id, "noTrash": "delete"}))
        };
        if !tokenless {
            params["retryOf"] = report["retryOf"].clone();
        }
        let result = s.execute(command, &params).unwrap();
        assert_eq!(result["changedOriginals"], json!([id]), "{result}");
        assert!(result.get("retryOf").is_none(), "{result}");
        assert!(exists(&original) && exists(&replacement) && exists(&sidecar) && has(&s, id));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn moving_one_approved_hard_link_only_carries_forward_its_own_change() {
    struct AvailableTrash {
        dir: PathBuf,
        modify: Option<PathBuf>,
    }

    impl Bin for AvailableTrash {
        fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
            let to = self.dir.join(path.file_name().unwrap());
            std::fs::rename(path, &to).map_err(|e| BinError::Failed(e.to_string()))?;
            if let Some(other) = self.modify.as_ref().filter(|other| other.as_path() != path) {
                std::fs::write(other, "external modification").unwrap();
            }
            Ok(Some(to))
        }
    }

    for modify in [false, true] {
        let dir = Scratch::new("move-approved-hard-links");
        let first = dir.file("nas/a.jpg", "A");
        let second = dir.at("nas/b.jpg");
        std::fs::hard_link(&first, &second).unwrap();
        let mut s = session(&dir);
        let ids = [PhotoId(add(&mut s, &first)), PhotoId(add(&mut s, &second))];
        let report = local_trash_report(&mut s, &ids);
        s.trash = Arc::new(AvailableTrash { dir: dir.0.join("bin"), modify: modify.then(|| PathBuf::from(&second)) });

        let result = s.erase_after_local_trash(&ids, report["retryOf"].as_str().unwrap()).unwrap();
        assert!(!exists(&first) && !has(&s, ids[0].0), "{result}");
        if modify {
            assert_eq!(result["changedOriginals"], json!([ids[1].0]), "{result}");
            assert_eq!(std::fs::read_to_string(&second).unwrap(), "external modification");
            assert!(has(&s, ids[1].0));
        } else {
            assert_eq!(result["trashed"], 2, "{result}");
            assert_eq!(result["changedOriginals"], json!([]), "{result}");
            assert!(!exists(&second) && !has(&s, ids[1].0));
        }
    }
}

#[cfg(unix)]
#[test]
fn unlinking_one_hard_link_does_not_approve_a_replacement_for_another() {
    struct ReplaceAfterUnlink {
        bin: FolderBin,
        other: PathBuf,
    }

    impl Bin for ReplaceAfterUnlink {
        fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
            self.bin.trash(path)
        }

        fn trash_here(&self, folder: &Path) -> TrashHere {
            self.bin.trash_here(folder)
        }

        fn erase(&self, path: &Path) -> std::io::Result<()> {
            std::fs::remove_file(path)?;
            if path != self.other {
                std::fs::rename(&self.other, self.other.with_file_name("saved.jpg"))?;
                std::fs::write(&self.other, "A")?;
            }
            Ok(())
        }
    }

    let dir = Scratch::new("replace-hard-link");
    let first = dir.file("nas/a.jpg", "A");
    let second = dir.at("nas/b.jpg");
    std::fs::hard_link(&first, &second).unwrap();
    let mut s = Session::new();
    s.trash = Arc::new(ReplaceAfterUnlink { bin: FolderBin::default(), other: PathBuf::from(&second) });
    let ids = [add(&mut s, &first), add(&mut s, &second)];

    let result = run(&mut s, "photo.trashFiles", &ids, json!({"noTrash": "delete"})).unwrap();
    assert_eq!(result["erased"], 1, "{result}");
    assert_eq!(result["noTrash"], json!([ids[1]]), "{result}");
    assert_eq!(result["changedOriginals"], json!([ids[1]]), "{result}");
    assert!(!exists(&first) && exists(&second) && has(&s, ids[1]));
}

#[test]
fn removing_an_original_keeps_a_surviving_copys_drag_out_of_the_journal() {
    use lightcraft_catalog::{Journal, MemStore};

    for command in ["photo.deletePermanently", "library.emptyRecentlyDeleted", "photo.trashFiles"] {
        for drag_oldest in [false, true] {
            let dir = Scratch::new("drag-on-copy");
            let path = dir.file("shared.jpg", "A");
            let files = MemStore::new();
            let mut s = session(&dir);
            s.open_library_in(
                crate::library::LibraryStores {
                    dir: dir.0.clone(),
                    catalog: Box::new(files.clone()),
                    files: Box::new(MemStore::new()),
                    on_disk: false,
                },
                false,
            )
            .unwrap();
            let original = add(&mut s, &path);
            let mut make_copy = |name| {
                let result = run(&mut s, "photo.virtualCopy", &[original], json!({"name": name})).unwrap();
                result["ids"][0].as_u64().unwrap()
            };
            let oldest = make_copy("First");
            let younger = make_copy("Second");
            let dragged = if drag_oldest { oldest } else { younger };
            if command == "library.emptyRecentlyDeleted" {
                run(&mut s, "photo.delete", &[original], json!({})).unwrap();
            }
            let sidecar = Path::new(&path).with_extension("xmp");
            s.save_sidecar(PhotoId(original)).unwrap();
            let packet = std::fs::read(&sidecar).unwrap();
            s.xmp.auto_write = true;
            s.compact_library().unwrap();
            select(&mut s, &[dragged]);
            let id = PhotoId(dragged);
            let committed = s.develop_of(id).unwrap();
            s.begin_interaction("Shadows").unwrap();
            let mut preview = (*committed).clone();
            preview.light.shadows += 40.0;
            s.set_develop(id, preview.clone(), "Shadows").unwrap();
            let steps = s.undo.len();

            if command == "photo.trashFiles" {
                assert_eq!(trash(&mut s, &[original])["shared"], 1);
            } else {
                let params = if command == "photo.deletePermanently" { json!({"ids": [original]}) } else { json!({}) };
                s.execute(command, &params).unwrap();
            }
            assert_eq!(std::fs::read(&sidecar).unwrap(), packet);
            assert!(!has(&s, original) && exists(&path));
            assert_eq!(s.undo.len(), steps + 1);
            assert!(s.interaction.is_some());
            assert_eq!(*s.develop_of(id).unwrap(), preview);
            s.cancel_interaction().unwrap();
            assert_eq!(s.develop_of(id).unwrap(), committed);
            s.persist().unwrap();
            s.flush_log().unwrap();

            let (_, replayed, report) = Journal::open(Box::new(files)).unwrap();
            assert!(report.replayed > 0 && report.repaired.is_empty());
            assert!(replayed.photo(PhotoId(original)).is_none());
            assert_eq!(replayed.photo(PhotoId(oldest)).unwrap().copy_of, None);
            let second = replayed.photo(PhotoId(younger)).unwrap();
            assert_eq!((second.copy_of, second.copy_name.as_deref()), (Some(PhotoId(oldest)), Some("Second")));
            assert_eq!(replayed.photo(id).unwrap().develop, committed);
        }
    }
}
