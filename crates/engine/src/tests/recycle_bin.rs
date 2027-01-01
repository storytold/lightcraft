//! The real Recycle Bin of this Windows user. Each test moves small files of its own and takes them
//! out again, so nothing is left there.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_recycle::{BinStatus, Error};
use serde_json::json;

use super::trash::{add, exists, has, in_bin, run, session, trash};
use crate::Session;
use crate::trash::{Bin, BinError, FileMark, Scratch, SystemBin, TrashHere, TrashStep, Whereabouts, recycle_error, trash_here_for_drive};
use crate::trash_job::TrashPlan;

/// A folder of the test's own, removed at the end, and what the test put into the Recycle Bin with it.
struct Folder(PathBuf, RefCell<Vec<PathBuf>>);

impl Folder {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lc-recycle-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir, RefCell::default())
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// `path` in the Recycle Bin, and where. `None`: this disk has none, so there is nothing to test.
    fn recycled(&self, path: &Path) -> Option<PathBuf> {
        match SystemBin.trash(path) {
            Ok(at) => {
                let at = at.expect("Windows says where the file is");
                self.1.borrow_mut().push(at.clone());
                Some(at)
            }
            Err(BinError::NoTrash) => {
                lightcraft_testkit::skip!(System, "the temporary folder's disk has no Recycle Bin");
                None
            }
            Err(e) => panic!("{e:?}"),
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // (what a failed check left in the bin; its own names, given by Windows, are used once)
        for at in self.1.get_mut() {
            let _ = std::fs::remove_file(at.as_path()).or_else(|_| std::fs::remove_dir_all(at.as_path()));
            let _ = lightcraft_recycle::remove_note(at);
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The files the bin keeps for one item: the file itself, and Explorer's note about it.
fn kept_for(at: &Path) -> Vec<PathBuf> {
    let id = at.file_name().unwrap().to_str().unwrap()[2..].to_owned();
    std::fs::read_dir(at.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.get(2..) == Some(&id)))
        .collect()
}

#[test]
fn a_file_goes_to_the_recycle_bin_and_comes_back() {
    let folder = Folder::new("round");
    // (a second one of the same name: the bin holds both)
    let photo = folder.file("Ünï 日本 & 1.nef", "first");
    let Some(first) = folder.recycled(&photo) else { return };
    assert!(!photo.exists() && first.exists());
    folder.file("Ünï 日本 & 1.nef", "second");
    let second = folder.recycled(&photo).unwrap();
    assert_ne!(first, second);
    assert_eq!(kept_for(&first).len(), 2, "the file and Explorer's note: {:?}", kept_for(&first));

    // a file that is at the place by now is not replaced
    folder.file("Ünï 日本 & 1.nef", "newer");
    SystemBin.put_back(&first, &photo).unwrap_err();
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "newer");
    assert_eq!(kept_for(&first).len(), 2, "still in the bin, as Explorer lists it");

    // the folder was left empty and is gone: it is made again
    std::fs::remove_file(&photo).unwrap();
    std::fs::remove_dir(&folder.0).unwrap();
    SystemBin.put_back(&first, &photo).unwrap();
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "first");
    SystemBin.put_back(&second, &folder.0.join("2.nef")).unwrap();
    assert!(kept_for(&first).is_empty() && kept_for(&second).is_empty(), "no note of a file that isn't there");
}

/// In the Recycle Bin a file has the bin's access rights, which keep the other people on the computer out. Put back, it has
/// those of its folder again, and its own.
#[test]
fn a_file_put_back_has_the_access_rights_it_had() {
    let icacls = |path: &Path, more: &[&str]| {
        let said = std::process::Command::new("icacls").arg(path).args(more).output().unwrap();
        assert!(said.status.success(), "{said:?}");
        String::from_utf8_lossy(&said.stdout).into_owned()
    };
    for own_only in [false, true] {
        let folder = Folder::new(if own_only { "own-rights" } else { "folder-rights" });
        // (everyone with an account may read what is in the folder, and the system's LOCAL SERVICE this file)
        icacls(&folder.0, &["/grant", "*S-1-5-32-545:(OI)(CI)R"]);
        let photo = folder.file("1.nef", "photo");
        icacls(&photo, &["/grant", "*S-1-5-19:R"]);
        if own_only {
            icacls(&photo, &["/inheritance:d"]);
            icacls(&photo, &["/remove:g", "*S-1-5-32-545"]);
        }
        let before = icacls(&photo, &[]);
        let Some(at) = folder.recycled(&photo) else { return };
        SystemBin.put_back(&at, &photo).unwrap();
        assert_eq!(icacls(&photo, &[]), before, "only its own: {own_only}");
    }
}

/// A sync program can put another file at the path after LightCraft looked at the photo's file and before the shell does:
/// the shell would take that one for it.
#[test]
fn a_file_put_in_the_place_of_the_one_meant_is_not_recycled() {
    let folder = Folder::new("replaced");
    let (photo, aside) = (folder.file("1.nef", "photo"), folder.0.join("aside.nef"));
    let said = lightcraft_recycle::recycle_through(&photo, |name, before| {
        std::fs::rename(&photo, &aside).unwrap();
        folder.file("1.nef", "another");
        lightcraft_recycle::on_its_thread(name, before)
    });
    if said == Err(Error::NoBin) {
        lightcraft_testkit::skip!(System, "the temporary folder's disk has no Recycle Bin");
        return;
    }
    folder.1.borrow_mut().extend(said.clone().ok());
    assert!(
        matches!(said, Err(Error::Lost(ref why)) if why.contains("nothing was moved") && !why.contains("Look for it in the Recycle Bin")),
        "{said:?}"
    );
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "another");
    assert_eq!(std::fs::read_to_string(&aside).unwrap(), "photo");
}

/// The real Recycle Bin, but a folder with a file in it takes the photo's place between LightCraft's look at the photo's
/// file and the shell's. It keeps what the move answered.
#[derive(Default)]
struct FolderTakesThePlace(Mutex<Option<Result<PathBuf, Error>>>);

impl Bin for FolderTakesThePlace {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        let said = lightcraft_recycle::recycle_through(path, |name, before| {
            std::fs::rename(path, path.with_file_name("aside.nef")).unwrap();
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("keep.txt"), "keep").unwrap();
            lightcraft_recycle::on_its_thread(name, before)
        });
        *self.0.lock().unwrap() = Some(said.clone());
        said.map(Some).map_err(recycle_error)
    }
}

fn add_photo(s: &mut Session, path: &Path) -> lightcraft_catalog::PhotoId {
    let id = s.catalog.alloc_photo_id();
    let source = Source::File { path: path.to_string_lossy().into_owned() };
    let added = Photo::new(id, source, "1.nef", "NEF", 60, 40, "2026-01-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(added) }).unwrap();
    id
}

/// A folder synchronization can leave forward slashes in the root of a recorded Windows path.
#[test]
fn a_photo_with_forward_slashes_in_its_path_can_be_recycled_undone_and_redone() {
    let folder = Folder::new("mixed-separators");
    let photo = folder.file("1.nef", "photo");
    let root = folder.0.to_str().unwrap();
    let root = if let Some(unc) = root.strip_prefix(r"\\?\UNC\") {
        format!("//{}", unc.replace('\\', "/"))
    } else {
        root.strip_prefix(r"\\?\").unwrap_or(root).replace('\\', "/")
    };
    let recorded = PathBuf::from(format!(r"{root}\1.nef"));
    assert_eq!(std::fs::read_to_string(&recorded).unwrap(), "photo");
    let mut s = Session::new();
    let id = add_photo(&mut s, &recorded);
    assert!(matches!(&s.catalog.photo(id).unwrap().source, Source::File { path } if path == recorded.to_str().unwrap()));
    let result = s.execute("photo.trashFiles", &json!({"ids": [id.0]})).unwrap();
    if result["noTrash"] == json!([id.0]) {
        lightcraft_testkit::skip!(System, "the temporary folder's disk has no Recycle Bin");
        return;
    }
    let check_recycled = |s: &Session| {
        let Some(TrashStep::PutBack(taken)) = s.undo.last().and_then(|entry| entry.trash.as_ref()) else {
            panic!("expected a Trash undo step");
        };
        let Whereabouts::At { path, .. } = &taken[0].original.now else { panic!("expected a known Recycle Bin location") };
        folder.1.borrow_mut().push(path.clone());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "photo");
        assert!(!photo.exists() && s.catalog.photo(id).is_none());
    };
    assert_eq!(result["trashed"], 1, "{result}");
    check_recycled(&s);

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "photo");
    assert!(s.catalog.photo(id).is_some());
    s.execute("edit.redo", &json!({})).unwrap();
    check_recycled(&s);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "photo");
    assert!(s.catalog.photo(id).is_some());
}

/// The same with a folder, which would go with all that is in it. The photo stays in the library.
#[test]
fn a_folder_put_in_the_place_of_the_file_meant_is_not_recycled() {
    let folder = Folder::new("replaced-by-folder");
    let photo = folder.file("1.nef", "photo");
    let bin = Arc::new(FolderTakesThePlace::default());
    let mut s = Session::new();
    s.trash = bin.clone();
    let id = add_photo(&mut s, &photo);
    s.selection.ids = vec![id];
    s.selection.active = Some(id);
    let answer = s.execute("photo.trashFiles", &json!({"ids": [id.0]}));
    let said = bin.0.lock().unwrap().take().expect("the photo's file was offered to the Recycle Bin");
    if said == Err(Error::NoBin) {
        lightcraft_testkit::skip!(System, "the temporary folder's disk has no Recycle Bin");
        return;
    }
    folder.1.borrow_mut().extend(said.clone().ok());
    assert!(
        matches!(said, Err(Error::Lost(ref why)) if why.contains("nothing was moved") && !why.contains("Look for it in the Recycle Bin")),
        "{said:?}"
    );
    assert!(photo.is_dir(), "the folder is still there");
    assert_eq!(std::fs::read_to_string(photo.join("keep.txt")).unwrap(), "keep");
    assert!(s.catalog.photo(id).is_some(), "the photo stays in the library");
    let why = answer.expect_err("nothing was moved").to_string();
    assert!(why.contains("nothing was moved"), "{why}");
}

/// What the shell says is held against the file that was at the path when it was asked. (The shell's part is played here,
/// with nothing put in the bin.)
#[test]
fn only_the_file_meant_counts_as_recycled() {
    let folder = Folder::new("said");
    let [photo, other, aside, moved] = ["1.nef", "2.nef", "aside.nef", "moved.nef"].map(|name| folder.0.join(name));
    let recycle = |replaced: bool, taken: bool, says_where: bool| {
        folder.file("1.nef", "photo");
        folder.file("2.nef", "another");
        lightcraft_recycle::recycle_through(&photo, |name, _| {
            if replaced {
                std::fs::rename(name, &aside).unwrap();
                std::fs::rename(&other, name).unwrap();
            }
            if taken {
                std::fs::rename(name, &moved).unwrap();
            }
            Ok(says_where.then(|| moved.clone()))
        })
    };
    let itself = recycle(false, true, true);
    if itself == Err(Error::NoBin) {
        lightcraft_testkit::skip!(System, "the temporary folder's disk has no Recycle Bin");
        return;
    }
    assert_eq!(itself, Ok(moved.clone()));
    let another = recycle(true, true, true);
    assert!(matches!(another, Err(Error::Lost(_))), "another file was moved: {another:?}");
    assert_eq!(std::fs::read_to_string(&moved).unwrap(), "another", "it stays where the shell put it");
    let nowhere = recycle(true, false, false);
    assert!(matches!(nowhere, Err(Error::Lost(_))), "another file has its name: {nowhere:?}");
    let stayed = recycle(false, false, false);
    assert!(matches!(stayed, Err(Error::Failed(_))), "it is still there: {stayed:?}");
}

#[test]
fn a_reported_destination_must_be_a_file_with_the_original_id() {
    let folder = Folder::new("unverified-location");
    let photo = folder.file("1.nef", "photo");
    let directory = folder.0.join("directory");
    std::fs::create_dir(&directory).unwrap();
    let candidate = folder.file("candidate.nef", "candidate");
    for (at, unreadable) in [(&directory, false), (&candidate, true), (&candidate, false)] {
        let said = lightcraft_recycle::recycle_with(
            &photo,
            None,
            |_| BinStatus::Available { largest: None },
            |_, before| {
                assert!(before.is_some(), "the source has an ID");
                Ok(Some(at.clone()))
            },
            |at| {
                if unreadable {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                let mut entry = lightcraft_recycle::file_entry(at)?;
                entry.number = None;
                Ok(entry)
            },
        );
        assert!(matches!(said, Err(Error::Lost(why)) if why.contains("Look for it in the Recycle Bin")));
    }
}

#[test]
fn the_entry_is_captured_before_probing_the_bin() {
    let folder = Folder::new("preflight-swap");
    let photo = folder.file("1.nef", "photo");
    let aside = folder.0.join("aside.nef");
    let said = lightcraft_recycle::recycle_with(
        &photo,
        None,
        |_| {
            std::fs::rename(&photo, &aside).unwrap();
            folder.file("1.nef", "replacement");
            BinStatus::Available { largest: None }
        },
        |_, _| panic!("a replacement reached the shell"),
        lightcraft_recycle::file_entry,
    );
    assert!(matches!(said, Err(Error::Lost(why)) if why.contains("nothing was moved")));
    assert_eq!(std::fs::read_to_string(&photo).unwrap(), "replacement");
    assert_eq!(std::fs::read_to_string(&aside).unwrap(), "photo");
}

/// Swap the source after the engine has checked it but before Windows opens it.
struct BeforeOpen {
    temporarily_missing: bool,
    moved: Mutex<Option<PathBuf>>,
}

impl Bin for BeforeOpen {
    fn trash(&self, _: &Path) -> Result<Option<PathBuf>, BinError> {
        panic!("the engine must supply its checked mark");
    }

    fn trash_checked(&self, path: &Path, expected: Option<&FileMark>) -> Result<Option<(PathBuf, Option<FileMark>)>, BinError> {
        let aside = path.with_file_name("aside.nef");
        std::fs::rename(path, &aside).unwrap();
        if !self.temporarily_missing {
            std::fs::write(path, "replacement").unwrap();
        }
        let result = SystemBin.trash_checked(path, expected);
        if let Ok(Some((at, _))) = &result {
            *self.moved.lock().unwrap() = Some(at.clone());
        }
        if self.temporarily_missing {
            std::fs::rename(&aside, path).unwrap();
        }
        result
    }
}

#[test]
fn a_replaced_or_temporarily_missing_entry_does_not_move() {
    for temporarily_missing in [false, true] {
        let folder = Folder::new("engine-expected");
        let photo = folder.file("1.nef", "photo");
        let mut s = Session::new();
        let id = add_photo(&mut s, &photo);
        let bin = Arc::new(BeforeOpen { temporarily_missing, moved: Mutex::default() });
        s.trash = bin.clone();
        let result = s.execute("photo.trashFiles", &json!({"id": id.0}));
        folder.1.borrow_mut().extend(bin.moved.lock().unwrap().take());
        let why = result.unwrap_err().to_string();
        assert!(why.contains("nothing was moved"), "{why}");
        assert!(s.catalog.photo(id).is_some());
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), if temporarily_missing { "photo" } else { "replacement" });
    }
}

struct IndeterminateBin {
    survey: Option<bool>,
    erases: AtomicUsize,
}

impl Bin for IndeterminateBin {
    fn trash_here(&self, _: &Path) -> TrashHere {
        trash_here_for_drive(self.survey)
    }

    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        lightcraft_recycle::recycle_with(
            path,
            None,
            |_| if path.file_name().is_some_and(|name| name == "known.nef") { BinStatus::Unavailable } else { BinStatus::Unknown },
            |_, _| panic!("the shell was called without a verified Recycle Bin"),
            lightcraft_recycle::file_entry,
        )
        .map(|(at, _)| Some(at))
        .map_err(recycle_error)
    }

    fn erase(&self, path: &Path) -> std::io::Result<()> {
        self.erases.fetch_add(1, Ordering::Relaxed);
        std::fs::remove_file(path)
    }
}

#[test]
fn an_indeterminate_drive_cannot_authorize_erasing() {
    for survey in [None, Some(false)] {
        let folder = Folder::new("unknown-drive");
        let photo = folder.file("1.nef", "photo");
        let mut s = Session::new();
        let id = add_photo(&mut s, &photo);
        let bin = Arc::new(IndeterminateBin { survey, erases: AtomicUsize::new(0) });
        s.trash = bin.clone();
        let plan = crate::trash_job::TrashPlan::new(&s, &[id], "photo.trashFiles").unwrap();
        let surveyed = plan.survey(&std::sync::atomic::AtomicBool::new(false), None);
        drop(plan);
        assert_eq!(surveyed.no_trash_ids().collect::<Vec<_>>(), if survey.is_none() { vec![] } else { vec![id] });
        let why = s.execute("photo.trashFiles", &json!({"id": id.0, "noTrash": "delete"})).unwrap_err().to_string();
        assert!(why.contains("could not identify the drive"), "{why}");
        assert_eq!(bin.erases.load(Ordering::Relaxed), 0);
        assert!(s.catalog.photo(id).is_some() && photo.is_file());
    }
}

#[test]
fn an_earlier_no_bin_result_does_not_authorize_a_later_erasure() {
    let folder = Folder::new("changed-drive-result");
    let known = folder.file("known.nef", "photo");
    let unknown = folder.file("unknown.nef", "photo");
    let mut s = Session::new();
    let first = add_photo(&mut s, &known);
    let second = add_photo(&mut s, &unknown);
    let bin = Arc::new(IndeterminateBin { survey: Some(false), erases: AtomicUsize::new(0) });
    s.trash = bin.clone();
    let result = s.execute("photo.trashFiles", &json!({"ids": [first.0, second.0], "noTrash": "delete"})).unwrap();
    assert_eq!(result["erased"], 1, "{result}");
    assert_eq!(result["failed"][0]["id"], second.0, "{result}");
    assert!(result["failed"][0]["why"].as_str().is_some_and(|why| why.contains("could not identify the drive")), "{result}");
    assert_eq!(bin.erases.load(Ordering::Relaxed), 1);
    assert!(!known.exists() && unknown.is_file());
}

/// The shell deletes a file that is larger than the bin for good, saying it went well.
#[test]
fn a_file_too_large_for_the_recycle_bin_stays() {
    let folder = Folder::new("large");
    let small = folder.file("small.nef", "x");
    let Some(at) = folder.recycled(&small) else { return };
    SystemBin.put_back(&at, &small).unwrap();
    let movie = folder.file("movie.mov", "");
    // sparse, so it takes no room: far more than a bin takes on any disk it can be on
    let sparse = std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&movie).output();
    let sized = sparse.is_ok_and(|o| o.status.success()) && std::fs::OpenOptions::new().write(true).open(&movie).unwrap().set_len(15 << 40).is_ok();
    if !sized {
        lightcraft_testkit::skip!(System, "the temporary folder's disk can't hold a sparse file");
        return;
    }
    // (Windows asks before it deletes such a file: this must not wait for an answer)
    let (said, answer) = mpsc::channel();
    let asked = movie.clone();
    std::thread::spawn(move || said.send(SystemBin.trash(&asked)));
    let answer = answer.recv_timeout(Duration::from_secs(60)).expect("refused without a question");
    assert!(matches!(&answer, Err(BinError::Failed(_))), "only this file, not the disk's others: {answer:?}");
    assert!(movie.exists());
}

/// The shell would take the file with the shortened name for it.
#[test]
fn a_file_whose_name_ends_in_a_dot_is_not_taken_for_its_neighbour() {
    let folder = Folder::new("dot");
    let neighbour = folder.file("1.nef", "x");
    let dotted = folder.0.canonicalize().unwrap().join("1.nef.");
    std::fs::write(&dotted, "y").unwrap();
    assert!(matches!(SystemBin.trash(&dotted), Err(BinError::Failed(_))));
    assert!(neighbour.exists() && dotted.exists());
    std::fs::remove_file(&dotted).unwrap();
}

#[test]
fn a_catalog_path_that_windows_would_shorten_keeps_both_files_and_the_photo() {
    for (name, shortened) in
        [("1.nef.", "1.nef"), ("1.nef ", "1.nef"), (r"Photos.\Trip\1.nef", r"Photos\Trip\1.nef"), (r"Photos \Trip\1.nef", r"Photos\Trip\1.nef")]
    {
        let folder = Folder::new("shortened-catalog-path");
        let root = folder.0.canonicalize().unwrap();
        let original = root.join(name);
        let neighbour = root.join(shortened);
        for (path, text) in [(&original, "original"), (&neighbour, "neighbour")] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let long = original.to_str().unwrap();
        let recorded = if let Some(unc) = long.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{unc}"))
        } else {
            PathBuf::from(long.strip_prefix(r"\\?\").unwrap())
        };
        for catalogue_neighbour in [false, true] {
            let mut s = Session::new();
            let id = add_photo(&mut s, &recorded);
            if catalogue_neighbour {
                add_photo(&mut s, &folder.0.join(shortened));
            }
            let answer = s.execute("photo.trashFiles", &json!({"ids": [id.0]}));
            if let Some(TrashStep::PutBack(taken)) = s.undo.last().and_then(|entry| entry.trash.as_ref()) {
                for group in taken {
                    if let Whereabouts::At { path, .. } = &group.original.now {
                        folder.1.borrow_mut().push(path.clone());
                    }
                }
            }
            assert_eq!(std::fs::read_to_string(&original).unwrap(), "original");
            assert_eq!(std::fs::read_to_string(&neighbour).unwrap(), "neighbour");
            assert!(s.catalog.photo(id).is_some());
            let why = answer.expect_err("the ambiguous path must be refused").to_string();
            assert!(why.contains("Windows would shorten"), "{why}");
        }
        std::fs::remove_file(&original).unwrap();
    }
}

fn ordinary_trash_test_path(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") { format!(r"\\{unc}") } else { path.strip_prefix(r"\\?\").unwrap_or(path).to_owned() }
}

fn add_spaced_junction(dir: &Scratch, target: &str) {
    use std::os::windows::process::CommandExt;

    let link = dir.at("alias");
    let target = ordinary_trash_test_path(&dir.at(target));
    let ordinary_link = ordinary_trash_test_path(&link);
    let output = std::process::Command::new("cmd").arg("/C").raw_arg(format!(r#"mklink /J "{ordinary_link}" "{target}""#)).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    std::fs::rename(&link, dir.at("alias ")).unwrap();
    assert!(!exists(&link));
}

#[test]
fn a_photo_that_stays_protects_the_file_windows_opens_for_its_path() {
    const C: &str = "photo.trashFiles";
    #[derive(Clone, Copy)]
    enum Owner {
        Unselected,
        Refused,
        AddedDuringMove,
    }
    for (owner, erase) in [(Owner::Unselected, false), (Owner::Refused, false), (Owner::AddedDuringMove, false), (Owner::Unselected, true)] {
        let folder = if erase { "nas" } else { "shoot" };
        for alias in [format!(r"{folder}.\1.jpg"), format!(r"{folder}\1.jpg."), format!(r"{folder}\1.jpg "), r"alias \1.jpg".into()] {
            let dir = Scratch::new("shortened-owner");
            let file = dir.file(&format!(r"{folder}\1.jpg"), "original");
            let sidecar = dir.file(&format!(r"{folder}\1.xmp"), "sidecar");
            if alias.starts_with(r"alias \") {
                add_spaced_junction(&dir, folder);
            }
            let alias = ordinary_trash_test_path(&dir.at(&alias));
            assert_eq!(std::fs::read_to_string(&alias).unwrap(), "original", "{alias:?}");
            let mut s = session(&dir);
            let original = add(&mut s, &file);
            let (owner, result) = if matches!(owner, Owner::AddedDuringMove) {
                let cancel = AtomicBool::new(false);
                let plan = TrashPlan::new(&s, &[PhotoId(original)], C).unwrap();
                let survey = plan.survey(&cancel, None);
                let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
                assert!(!exists(&file) && !exists(&sidecar), "the owner arrives after the move");
                let owner = add(&mut s, &alias);
                (owner, work.finish(&mut s, C).result.unwrap())
            } else {
                let id = add(&mut s, &alias);
                let ids = if matches!(owner, Owner::Refused) { vec![original, id] } else { vec![original] };
                let params = if erase { json!({"noTrash": "delete"}) } else { json!({}) };
                (id, run(&mut s, C, &ids, params).unwrap())
            };
            assert_eq!((result["removed"].as_u64(), result["shared"].as_u64()), (Some(1), Some(1)), "{alias:?}: {result}");
            assert_eq!(result["erased"], 0, "{result}");
            assert!(!has(&s, original) && has(&s, owner));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
            assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "sidecar");
            assert!(in_bin(&dir).is_empty());
        }
    }
}

#[test]
fn a_photo_with_a_shortened_path_keeps_the_sidecar_it_may_use() {
    const C: &str = "photo.trashFiles";
    for arrives_during_move in [false, true] {
        let dir = Scratch::new("shortened-sidecar-owner");
        let original = dir.file(r"shoot\1.jpg", "original");
        let sidecar = dir.file(r"shoot\1.xmp", "sidecar");
        // The potential owner is offline, so it is known only through the catalog.
        let owner = ordinary_trash_test_path(&dir.at(r"shoot.\1.dng."));
        let mut s = session(&dir);
        let original_id = add(&mut s, &original);
        let result = if arrives_during_move {
            let cancel = AtomicBool::new(false);
            let plan = TrashPlan::new(&s, &[PhotoId(original_id)], C).unwrap();
            let survey = plan.survey(&cancel, None);
            let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
            assert!(!exists(&sidecar), "the owner arrives after the sidecar has moved");
            add(&mut s, &owner);
            work.finish(&mut s, C).result.unwrap()
        } else {
            add(&mut s, &owner);
            trash(&mut s, &[original_id])
        };
        assert_eq!((result["trashed"].as_u64(), result["sidecarsLeft"].as_u64()), (Some(1), Some(1)), "{result}");
        assert!(!exists(&original));
        assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "sidecar");
    }
}

#[test]
fn a_staying_photo_keeps_the_sidecar_named_for_its_recorded_path() {
    const C: &str = "photo.trashFiles";
    for through_junction in [false, true] {
        for when in ["unselected", "refused", "added during move", "added before redo"] {
            let dir = Scratch::new("recorded-sidecar-owner");
            let original = dir.file(r"shoot\1.dng..jpg", "original");
            let sidecar = dir.file(r"shoot\1.dng..xmp", "sidecar");
            let owner = if through_junction {
                add_spaced_junction(&dir, "shoot");
                dir.at(r"alias \1.dng.")
            } else {
                dir.at(r"shoot\1.dng.")
            };
            let owner = ordinary_trash_test_path(&owner);
            assert_eq!(std::fs::read_to_string(format!("{owner}.xmp")).unwrap(), "sidecar");
            let mut s = session(&dir);
            let original_id = add(&mut s, &original);
            let owner_id = match when {
                "added during move" => {
                    let cancel = AtomicBool::new(false);
                    let plan = TrashPlan::new(&s, &[PhotoId(original_id)], C).unwrap();
                    let survey = plan.survey(&cancel, None);
                    let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
                    assert!(!exists(&sidecar), "the owner arrives after the sidecar has moved");
                    let id = add(&mut s, &owner);
                    let result = work.finish(&mut s, C).result.unwrap();
                    assert_eq!(result["sidecarsLeft"], 1, "{result}");
                    id
                }
                "added before redo" => {
                    let result = trash(&mut s, &[original_id]);
                    assert_eq!(result["trashed"], 2, "{result}");
                    s.execute("edit.undo", &json!({})).unwrap();
                    let id = s.catalog.alloc_photo_id();
                    let photo = Photo::new(id, Source::File { path: owner }, "1.dng.", "DNG", 60, 40, "2026-01-01T10:00:00");
                    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
                    if through_junction {
                        let (redone, files) = s.execute_trash_history_apart("edit.redo", &json!({}));
                        redone.unwrap();
                        let note = files.unwrap().run().finish(&mut s);
                        assert!(note.as_deref().is_some_and(|note| note.contains("1 sidecar stays")), "{note:?}");
                    } else {
                        s.execute("edit.redo", &json!({})).unwrap();
                    }
                    id.0
                }
                _ => {
                    let id = add(&mut s, &owner);
                    let ids = if when == "refused" { vec![original_id, id] } else { vec![original_id] };
                    let result = trash(&mut s, &ids);
                    assert_eq!(result["sidecarsLeft"], 1, "{when}: {result}");
                    if when == "refused" {
                        assert_eq!(result["failed"][0]["id"], id, "{result}");
                    }
                    id
                }
            };
            assert!(!has(&s, original_id) && has(&s, owner_id), "{when}");
            assert!(!exists(&original), "{when}");
            assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "sidecar", "{when}");
            assert_eq!(in_bin(&dir).len(), 1, "{when}");
        }
    }
}

#[test]
fn a_folder_does_not_go_to_the_recycle_bin() {
    let folder = Folder::new("folder");
    assert!(matches!(SystemBin.trash(&folder.0), Err(BinError::Failed(_))));
    assert!(folder.0.exists());
}
