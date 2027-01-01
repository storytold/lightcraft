//! The real Recycle Bin of this Windows user. Each test moves small files of its own and takes them
//! out again, so nothing is left there.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, Source};
use lightcraft_recycle::Error;
use serde_json::json;

use crate::Session;
use crate::trash::{Bin, BinError, SystemBin};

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
    assert!(matches!(said, Err(Error::Replaced(_))), "{said:?}");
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
        said.map(Some).map_err(|e| match e {
            Error::NoBin => BinError::NoTrash,
            Error::Failed(why) | Error::Replaced(why) => BinError::Failed(why),
            Error::Lost(why) => BinError::Lost(why),
        })
    }
}

/// The same with a folder, which would go with all that is in it. The photo stays in the library.
#[test]
fn a_folder_put_in_the_place_of_the_file_meant_is_not_recycled() {
    let folder = Folder::new("replaced-by-folder");
    let photo = folder.file("1.nef", "photo");
    let bin = Arc::new(FolderTakesThePlace::default());
    let mut s = Session::new();
    s.trash = bin.clone();
    let id = s.catalog.alloc_photo_id();
    let source = Source::File { path: photo.to_string_lossy().into_owned() };
    let added = Photo::new(id, source, "1.nef", "NEF", 60, 40, "2026-01-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(added) }).unwrap();
    s.selection.ids = vec![id];
    s.selection.active = Some(id);
    let answer = s.execute("photo.trashFiles", &json!({"ids": [id.0]}));
    let said = bin.0.lock().unwrap().take().expect("the photo's file was offered to the Recycle Bin");
    if said == Err(Error::NoBin) {
        lightcraft_testkit::skip!(System, "the temporary folder's disk has no Recycle Bin");
        return;
    }
    folder.1.borrow_mut().extend(said.clone().ok());
    assert!(matches!(said, Err(Error::Replaced(_))), "{said:?}");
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
fn a_folder_does_not_go_to_the_recycle_bin() {
    let folder = Folder::new("folder");
    assert!(matches!(SystemBin.trash(&folder.0), Err(BinError::Failed(_))));
    assert!(folder.0.exists());
}
