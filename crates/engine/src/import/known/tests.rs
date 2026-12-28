//! The rule of [`super::KnownFiles`] on its own: one file is one file, however it is reached, and nothing more is
//! asked of the disk for a file with a single name.

use std::sync::Arc;

use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source};

use super::{CantTell, FileIdentity, KnownFiles, Unread, one_file};
use crate::tests::TestDir;

/// A file system standing in for mounts in every test, on every platform, read by [`FileIdentity::of`]: a path through a
/// folder named `alias-of-<name>` reaches the file at the same path through the folder `<name>` beside it (a second
/// mount of that folder: another path, one link, the same file), a file under a folder named `no-identity` has no
/// identity (it can't be looked at), and a path under `web/` is a browser-stored original of a host without a file
/// system. `None`: the path is an ordinary one.
pub(super) fn stand_in(path: &str) -> Option<Result<FileIdentity, Unread>> {
    let path = std::path::Path::new(path);
    if path.components().any(|c| c.as_os_str() == "no-identity") {
        return Some(Err(Unread::Unreadable));
    }
    if path.starts_with("web") {
        return Some(Err(Unread::NoFileSystem));
    }
    let mut reached = std::path::PathBuf::new();
    let mut aliased = false;
    for c in path.components() {
        match c.as_os_str().to_str().and_then(|n| n.strip_prefix("alias-of-")) {
            Some(name) => {
                reached.push(name);
                aliased = true;
            }
            None => reached.push(c.as_os_str()),
        }
    }
    aliased.then(|| FileIdentity::read(&reached.to_string_lossy()))
}

/// A library with one photo record per `(path, local, deleted)`, ids from 1.
fn library(records: &[(&str, bool, bool)]) -> Arc<Catalog> {
    let mut cat = Catalog::new();
    for (i, (path, local, deleted)) in records.iter().enumerate() {
        let id = PhotoId(i as u64 + 1);
        let mut p = Photo::new(id, Source::File { path: (*path).to_owned() }, "a.png", "PNG", 4, 4, "");
        p.local = *local;
        p.deleted = *deleted;
        cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    Arc::new(cat)
}

fn s(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn another_spelling_of_a_known_file_is_that_file_and_another_file_is_not() {
    let dir = TestDir::new("known-spelling");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    std::fs::write(&a, b"one").unwrap();
    std::fs::write(&b, b"one").unwrap();
    let mut known = KnownFiles::new(Some(library(&[(&s(&a), false, false)])));
    let dotted = s(&dir.join(".").join("a.png"));
    assert_eq!(known.same_file(&dotted, false, false).unwrap().and_then(|f| f.record), Some(PhotoId(1)));
    // the same content in another file is not the same file, and a file is not another spelling of itself
    assert_eq!(known.same_file(&s(&b), false, true), Ok(None));
    assert_eq!(known.same_file(&s(&a), false, true), Ok(None));
}

#[test]
fn a_photo_in_the_library_stands_before_an_earlier_file_and_a_browsed_or_replaced_one_does_not_count() {
    let dir = TestDir::new("known-rank");
    let a = dir.join("a.png");
    std::fs::write(&a, b"one").unwrap();
    let dotted = s(&dir.join(".").join("a.png"));
    let twice = s(&dir.join(".").join(".").join("a.png"));
    let mut known = KnownFiles::new(Some(library(&[(&s(&a), false, false)])));
    known.note(&dotted);
    assert_eq!(known.same_file(&twice, false, false).unwrap().and_then(|f| f.record), Some(PhotoId(1)), "the library's photo, not the earlier file");
    // a browsed record isn't the library's; an earlier file of the import stands for the file then
    let mut known = KnownFiles::new(Some(library(&[(&s(&a), true, false)])));
    known.note(&dotted);
    let same = known.same_file(&twice, false, false).unwrap().unwrap();
    assert!(same.record.is_none() && same.path == dotted, "{same:?}");
    // a photo in Recently Deleted counts, unless Import as new replaces it
    let mut known = KnownFiles::new(Some(library(&[(&s(&a), false, true)])));
    assert_eq!(known.same_file(&dotted, false, false).unwrap().and_then(|f| f.record), Some(PhotoId(1)));
    assert_eq!(known.same_file(&dotted, true, false), Ok(None));
}

#[test]
fn a_hard_link_is_the_file_it_links_under_any_name_and_not_on_a_volume_without_identities() {
    let dir = TestDir::new("known-hard-link");
    let (lib, earlier) = (dir.join("lib"), dir.join("card"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&earlier).unwrap();
    let (photo, link) = (lib.join("a.png"), earlier.join("h.png"));
    std::fs::write(&photo, b"one").unwrap();
    std::fs::hard_link(&photo, &link).unwrap();
    let (first, second) = (earlier.join("x.png"), dir.join("y.png"));
    std::fs::write(&first, b"two").unwrap();
    std::fs::hard_link(&first, &second).unwrap();
    for thorough in [false, true] {
        let mut known = KnownFiles::new(Some(library(&[(&s(&photo), false, false)])));
        // a library photo's file under another name, in another folder
        assert_eq!(known.same_file(&s(&link), false, thorough).unwrap().and_then(|f| f.record), Some(PhotoId(1)), "thorough {thorough}");
        // an earlier file of this import under another name, met in either order
        known.note(&s(&first));
        assert_eq!(known.same_file(&s(&second), false, thorough).unwrap().map(|f| f.path), Some(s(&first)), "thorough {thorough}");
        let mut known = KnownFiles::new(None);
        known.note(&s(&second));
        assert_eq!(known.same_file(&s(&first), false, thorough).unwrap().map(|f| f.path), Some(s(&second)), "thorough {thorough}");
    }
    assert_eq!(one_file(&link, &photo), Some(true));
    // A file system without identities can't tell a hard link from its target: where it counts (thorough) that is
    // said, so the caller keeps every file; a label takes it for another file. The spellings of one name are still
    // that file.
    let mut known = KnownFiles::new(Some(library(&[(&s(&photo), false, false)]))).without_identities();
    assert_eq!(known.same_file(&s(&link), false, true), Err(CantTell));
    assert_eq!(known.same_file(&s(&link), false, false), Ok(None));
    assert_eq!(known.same_file(&s(&lib.join(".").join("a.png")), false, true).unwrap().and_then(|f| f.record), Some(PhotoId(1)));
}

#[test]
fn a_hard_link_made_after_the_identities_were_read_is_still_found() {
    let dir = TestDir::new("known-late-link");
    let (a, b, c) = (dir.join("a.png"), dir.join("b.png"), dir.join("c.png"));
    std::fs::write(&a, b"one").unwrap();
    std::fs::hard_link(&a, &b).unwrap();
    let mut known = KnownFiles::new(None);
    known.note(&s(&a));
    assert!(known.same_file(&s(&b), false, false).unwrap().is_some());
    // files noted after the first identity sweep are read at the next
    std::fs::write(&c, b"two").unwrap();
    known.note(&s(&c));
    let d = dir.join("d.png");
    std::fs::hard_link(&c, &d).unwrap();
    assert_eq!(known.same_file(&s(&d), false, false).unwrap().map(|f| f.path), Some(s(&c)));
}

#[test]
fn a_file_with_one_name_reads_no_identities() {
    let dir = TestDir::new("known-one-link");
    let files: Vec<String> = (0..20)
        .map(|i| {
            let p = dir.join(format!("f{i}.png"));
            std::fs::write(&p, format!("{i}")).unwrap();
            s(&p)
        })
        .collect();
    let mut known = KnownFiles::new(Some(library(&[(&files[0], false, false)])));
    for f in &files[1..10] {
        known.note(f);
    }
    for i in 0..files.len() {
        let dotted = s(&dir.join(".").join(format!("f{i}.png")));
        assert!(known.same_file(&dotted, false, false).unwrap().is_some() == (i < 10), "{i}");
    }
    assert_eq!(known.identities_read(), 0, "a label asks for identities only of a file with more than one link");
    // where a miss would make a second photo or remove a file, identities are compared whatever the link count: the
    // asked file's each time, every known file's once
    for i in 0..files.len() {
        let dotted = s(&dir.join(".").join(format!("f{i}.png")));
        assert!(known.same_file(&dotted, false, true).unwrap().is_some() == (i < 10), "{i}");
    }
    assert_eq!(known.identities_read(), 20 + 10, "{}", known.identities_read());
}

/// One file reached through two mounts of its folder has one link and two paths no spelling joins (a bind mount, a share
/// by name and by address). Where a miss would make a second photo of it or remove it, it is that file; a label may
/// miss it (the import's thorough lookup refuses a tick on it). Stood in by [`stand_in`], so it runs everywhere.
#[test]
fn another_mount_of_a_file_with_one_link_is_that_file_where_it_counts() {
    let dir = TestDir::new("known-mount");
    let (lib, alias) = (dir.join("lib"), dir.join("alias-of-lib"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&alias).unwrap();
    let (photo, other) = (lib.join("a.png"), alias.join("a.png"));
    std::fs::write(&photo, b"one").unwrap();
    std::fs::write(&other, b"one").unwrap();
    assert!(!lightcraft_catalog::safe_file::has_multiple_links(&other), "one link");
    let mut known = KnownFiles::new(Some(library(&[(&s(&photo), false, false)])));
    assert_eq!(known.same_file(&s(&other), false, false), Ok(None), "a label may miss it");
    assert_eq!(known.same_file(&s(&other), false, true).unwrap().and_then(|f| f.record), Some(PhotoId(1)));
    assert_eq!(one_file(&other, &photo), Some(true), "after the save too");
    // an earlier file of the import, in either order
    let mut known = KnownFiles::new(None);
    known.note(&s(&photo));
    assert_eq!(known.same_file(&s(&other), false, true).unwrap().map(|f| f.path), Some(s(&photo)));
    // another file of that folder is another file
    let b = alias.join("b.png");
    std::fs::write(lib.join("b.png"), b"one").unwrap();
    std::fs::write(&b, b"one").unwrap();
    assert_eq!(known.same_file(&s(&b), false, true), Ok(None));
    assert_eq!(one_file(&b, &photo), Some(false));
}

/// A file whose identity can't be read can't be told from the files known where it counts: said as `CantTell`, so a
/// Move keeps it and a tick is not followed. A label and a file found by its path need no identity.
#[test]
fn a_file_without_an_identity_cant_be_told_apart_where_it_counts() {
    let dir = TestDir::new("known-no-identity");
    let (lib, card) = (dir.join("lib"), dir.join("no-identity"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&card).unwrap();
    let (photo, file) = (lib.join("a.png"), card.join("a.png"));
    std::fs::write(&photo, b"one").unwrap();
    std::fs::write(&file, b"one").unwrap();
    let mut known = KnownFiles::new(Some(library(&[(&s(&photo), false, false)])));
    assert_eq!(known.same_file(&s(&file), false, true), Err(CantTell));
    assert_eq!(known.same_file(&s(&file), false, false), Ok(None));
    assert_eq!(one_file(&file, &photo), None);
    assert_eq!(one_file(&file, &card.join(".").join("a.png")), Some(true), "its own spelling");
}

/// The real thing where the test can mount (Linux, with the right to): a bind mount of the library's folder.
#[cfg(target_os = "linux")]
#[test]
fn a_bind_mount_of_a_library_folder_reaches_the_same_file() {
    let dir = TestDir::new("known-bind-mount");
    let (lib, mnt) = (dir.join("lib"), dir.join("mnt"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&mnt).unwrap();
    let photo = lib.join("a.png");
    std::fs::write(&photo, b"one").unwrap();
    let mounted = std::process::Command::new("mount").arg("--bind").arg(&lib).arg(&mnt).output().is_ok_and(|o| o.status.success());
    if !mounted {
        eprintln!("skipped: no right to mount here");
        return;
    }
    struct Unmount(std::path::PathBuf);
    impl Drop for Unmount {
        fn drop(&mut self) {
            let _ = std::process::Command::new("umount").arg(&self.0).output();
        }
    }
    let _unmount = Unmount(mnt.clone());
    let other = mnt.join("a.png");
    assert!(!lightcraft_catalog::safe_file::has_multiple_links(&other), "one link");
    let mut known = KnownFiles::new(Some(library(&[(&s(&photo), false, false)])));
    assert_eq!(known.same_file(&s(&other), false, true).unwrap().and_then(|f| f.record), Some(PhotoId(1)));
    assert_eq!(one_file(&other, &photo), Some(true));
}

/// Two names of one content in browser storage (the web build: no file system, `web/<hash>/<name>`) are two files:
/// told by their logical paths, not "can't tell", so a tick on the second is followed. Its own path is still itself.
#[test]
fn a_browser_stored_original_is_told_by_its_logical_path() {
    let (stored, other) = ("web/abc/a.png", "web/abc/b.png");
    let mut known = KnownFiles::new(Some(library(&[(stored, false, false)])));
    assert_eq!(known.same_file(other, false, true), Ok(None), "another name is another file");
    assert_eq!(known.find(stored, true).unwrap().into_iter().filter_map(|f| f.record).collect::<Vec<_>>(), vec![PhotoId(1)]);
    assert_eq!(FileIdentity::of(other), Some(FileIdentity::Logical(other.to_owned())));
    // an earlier file of this import with that logical path is that file
    let mut known = KnownFiles::new(None);
    known.note(other);
    assert_eq!(known.find(other, true).unwrap().len(), 1);
}

/// A Move source whose library record (a browsed one included) can't be looked at (a folder on its way lost its
/// permission) may be that record's file: can't tell, so the Move keeps it. A record whose file is not there at all
/// is no file at hand and changes nothing.
#[test]
fn a_record_whose_file_cant_be_looked_at_makes_a_thorough_lookup_cant_tell() {
    let dir = TestDir::new("known-unreadable-record");
    let (lib, hidden) = (dir.join("lib"), dir.join("no-identity"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&hidden).unwrap();
    let source = lib.join("a.png");
    std::fs::write(&source, b"one").unwrap();
    std::fs::write(hidden.join("a.png"), b"one").unwrap();
    for local in [true, false] {
        let mut known = KnownFiles::new(Some(library(&[(&s(&hidden.join("a.png")), local, false)])));
        assert_eq!(known.find(&s(&source), true), Err(CantTell), "local {local}");
        assert_eq!(known.find(&s(&source), false), Ok(Vec::new()), "a label asks no identity");
    }
    let mut known = KnownFiles::new(Some(library(&[(&s(&dir.join("gone").join("a.png")), true, false)])));
    assert_eq!(known.find(&s(&source), true), Ok(Vec::new()), "a missing record's file is not this one");
}

/// A library with one photo record per `(path, file size)`, ids from 1.
fn library_sized(records: &[(&str, u64)]) -> Arc<Catalog> {
    let mut cat = Catalog::new();
    for (i, (path, size)) in records.iter().enumerate() {
        let mut p = Photo::new(PhotoId(i as u64 + 1), Source::File { path: (*path).to_owned() }, "a.png", "PNG", 4, 4, "");
        p.file_size = *size;
        cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    Arc::new(cat)
}

/// A record whose file can't be looked at counts against an asked file only when it could be that file: the size the
/// library has for it is the asked file's, or unknown, or the file names are the same (case aside). An unrelated one
/// (another name and another size) leaves the lookup as it was.
#[test]
fn an_unreadable_record_counts_only_when_it_could_be_the_asked_file() {
    let dir = TestDir::new("known-unreadable-which");
    let (lib, hidden) = (dir.join("lib"), dir.join("no-identity"));
    std::fs::create_dir_all(&lib).unwrap();
    let source = lib.join("IMG_0001.png");
    std::fs::write(&source, b"seven b").unwrap();
    let asked = std::fs::metadata(&source).unwrap().len();
    let other = s(&hidden.join("DSC_9999.nef"));
    for (record, size, cant_tell) in [
        (other.clone(), asked + 1, false),
        (other.clone(), asked - 1, false),
        (other.clone(), asked, true),
        (other.clone(), 0, true),
        (s(&hidden.join("img_0001.PNG")), asked + 1, true),
    ] {
        let mut known = KnownFiles::new(Some(library_sized(&[(&record, size)])));
        let want = if cant_tell { Err(CantTell) } else { Ok(Vec::new()) };
        assert_eq!(known.find(&s(&source), true), want, "{record} of size {size}, the asked file's {asked}");
    }
    // nor do many unrelated ones
    let many: Vec<(String, u64)> = (0..50).map(|i| (s(&hidden.join(format!("o{i}.nef"))), asked + 1 + i)).collect();
    let refs: Vec<(&str, u64)> = many.iter().map(|(p, n)| (p.as_str(), *n)).collect();
    let mut known = KnownFiles::new(Some(library_sized(&refs)));
    assert_eq!(known.find(&s(&source), true), Ok(Vec::new()));
}
