//! Moving photos to a folder on a NAS or network share (`photo.moveToFolder`, which dropping them
//! on a Folders row runs), where the share can go away between the move and its undo:
//!
//! * The share offline when Undo runs: Undo is refused with the reason and keeps the step;
//!   nothing is deleted, the library still points at the files where they are, and once the share
//!   is back the same Undo moves them home.
//! * The share read-only when Undo runs: the same.
//! * The connection lost partway through a move: the files already moved go back, the library is
//!   unchanged and no history step is left.
//! * One file the share can't give back during Undo: the files already brought back go out again,
//!   so every photo points at its file and the step can run once the share answers.
//! * Across devices (a share is another volume): the file is copied, checked and only then
//!   removed; the copy goes to a hidden name and takes the photo's name only once complete.
//! * A folder moved across devices (`folder.move`): the same, file by file, and Undo too; a link
//!   inside it refuses the move and leaves nothing behind.
//! * A share that spells accented names its own way: the library names the files as the share does.

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::Session;

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-share-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("local")).unwrap();
        std::fs::create_dir_all(dir.join("share")).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).components().collect::<std::path::PathBuf>().to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn add_file(s: &mut Session, path: &str, body: &str) -> PhotoId {
    std::fs::write(path, body).unwrap();
    let id = s.catalog.alloc_photo_id();
    let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy().to_string();
    let p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn file_of(s: &Session, id: PhotoId) -> String {
    match &s.catalog.photo(id).unwrap().source {
        Source::File { path } => path.clone(),
        _ => panic!("not a file"),
    }
}

/// Two photos on the local disk moved to the share.
fn moved_to_share(dir: &Scratch) -> (Session, PhotoId, PhotoId) {
    let mut s = Session::new();
    let a = add_file(&mut s, &dir.path("local/a.jpg"), "A");
    std::fs::write(dir.path("local/a.xmp"), "<edits/>").unwrap();
    let b = add_file(&mut s, &dir.path("local/b.jpg"), "B");
    let r = s.execute("photo.moveToFolder", &json!({"ids": [a.0, b.0], "folder": dir.path("share")})).unwrap();
    assert_eq!(r["moved"], 2);
    (s, a, b)
}

#[test]
fn undo_with_the_share_offline_is_refused_keeps_the_step_and_works_once_it_is_back() {
    let dir = Scratch::new("offline");
    let (mut s, a, b) = moved_to_share(&dir);
    let steps = s.undo.len();
    // the share goes offline: its folder is no longer there
    let away = dir.0.join("share-unmounted");
    std::fs::rename(dir.0.join("share"), &away).unwrap();
    let e = s.execute("edit.undo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("can't move the files back"), "says why: {e}");
    assert_eq!(s.undo.len(), steps, "the step stays, to undo once the share is back");
    // nothing deleted, nothing half-moved, and the library still points at the share
    assert!(away.join("a.jpg").is_file() && away.join("a.xmp").is_file() && away.join("b.jpg").is_file());
    assert!(!dir.0.join("local/a.jpg").exists() && !dir.0.join("local/b.jpg").exists());
    assert_eq!(file_of(&s, a), dir.path("share/a.jpg"));
    assert_eq!(file_of(&s, b), dir.path("share/b.jpg"));
    // the share is back: the same Undo moves them home, sidecar and all
    std::fs::rename(&away, dir.0.join("share")).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(std::fs::read_to_string(dir.path("local/a.jpg")).unwrap(), "A");
    assert!(dir.0.join("local/a.xmp").is_file() && dir.0.join("local/b.jpg").is_file());
    assert_eq!(file_of(&s, a), dir.path("local/a.jpg"));
    assert_eq!(file_of(&s, b), dir.path("local/b.jpg"));
}

#[cfg(unix)]
#[test]
fn undo_from_a_read_only_share_is_refused_and_deletes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("readonly");
    let (mut s, a, _) = moved_to_share(&dir);
    let steps = s.undo.len();
    std::fs::set_permissions(dir.0.join("share"), std::fs::Permissions::from_mode(0o555)).unwrap();
    // running as root ignores permissions: nothing to check there
    let root = std::fs::write(dir.0.join("share/probe"), "x").is_ok();
    if !root {
        assert!(s.execute("edit.undo", &json!({})).is_err());
        assert_eq!(s.undo.len(), steps, "the step stays");
        assert!(dir.0.join("share/a.jpg").is_file() && dir.0.join("share/b.jpg").is_file(), "nothing deleted");
        assert!(!dir.0.join("local/a.jpg").exists(), "no second copy left behind");
        assert_eq!(file_of(&s, a), dir.path("share/a.jpg"));
    }
    std::fs::set_permissions(dir.0.join("share"), std::fs::Permissions::from_mode(0o755)).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(dir.0.join("local/a.jpg").is_file());
}

/// The model volume spells paths with `/`; the code under test joins them with the host's separator.
fn host(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn model_session(fs_files: &[&str]) -> (Session, Vec<PhotoId>) {
    let mut s = Session::new();
    let ids = fs_files
        .iter()
        .map(|path| {
            let id = s.catalog.alloc_photo_id();
            let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy().to_string();
            let p = Photo::new(id, Source::File { path: host(path) }, &name, "JPEG", 1, 1, "2026-01-01T00:00:00");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            id
        })
        .collect();
    (s, ids)
}

fn plans(s: &Session, ids: &[PhotoId], into: &str) -> Vec<crate::rename::RenamePlan> {
    ids.iter()
        .map(|id| {
            let from = file_of(s, *id);
            let name = std::path::Path::new(&from).file_name().unwrap().to_string_lossy().to_string();
            crate::rename::RenamePlan {
                id: id.0,
                from: name.clone(),
                to: name.clone(),
                from_path: Some(from),
                to_path: Some(host(&format!("{into}/{name}"))),
            }
        })
        .collect()
}

/// Every photo points at a file the model volume holds (or, for `offline`, one it held).
fn assert_linked(s: &Session, fs: &crate::rename::tests::FakeFs, offline: &[&str]) {
    let files = fs.listing();
    for p in s.catalog.photos() {
        let Source::File { path } = &p.source else { continue };
        let path = path.replace('\\', "/");
        assert!(
            files.iter().any(|(f, _)| *f == path) || offline.contains(&path.as_str()),
            "photo {} points at {path}, which isn't there: {files:?}",
            p.id.0
        );
    }
}

#[test]
fn a_connection_lost_partway_through_a_move_puts_back_what_moved() {
    let fs = crate::rename::tests::FakeFs::new(false, &[("/local/a.jpg", "A"), ("/local/b.jpg", "B"), ("/local/c.jpg", "C")]);
    let (mut s, ids) = model_session(&["/local/a.jpg", "/local/b.jpg", "/local/c.jpg"]);
    let plans = plans(&s, &ids, "/share");
    // the share stops answering when the second file goes
    fs.fail.borrow_mut().push("/local/b.jpg".into());
    let steps = s.undo.len();
    assert!(s.apply_file_plans(&fs, &plans, &|_| "Move to Folder".into()).is_err());
    assert_eq!(
        fs.listing(),
        vec![("/local/a.jpg".into(), "A".into()), ("/local/b.jpg".into(), "B".into()), ("/local/c.jpg".into(), "C".into())],
        "all back home"
    );
    assert_eq!(s.undo.len(), steps, "no step for a move that didn't happen");
    assert_linked(&s, &fs, &[]);
}

#[test]
fn a_file_the_share_cannot_give_back_rolls_the_whole_undo_back() {
    let fs = crate::rename::tests::FakeFs::new(false, &[("/local/a.jpg", "A"), ("/local/b.jpg", "B")]);
    let (mut s, ids) = model_session(&["/local/a.jpg", "/local/b.jpg"]);
    let plans = plans(&s, &ids, "/share");
    s.apply_file_plans(&fs, &plans, &|_| "Move to Folder".into()).unwrap();
    assert_eq!(fs.listing(), vec![("/share/a.jpg".into(), "A".into()), ("/share/b.jpg".into(), "B".into())]);
    // b can't be read back: the share answers for a but not for b
    fs.fail.borrow_mut().push("/share/b.jpg".into());
    let e = s.undo_step_with(&fs).unwrap_err().to_string();
    assert!(e.contains("can't move the files back"), "{e}");
    // a came back before b failed: it went out again, so the step is whole and every photo
    // points at its file, none lost
    assert_linked(&s, &fs, &[]);
    let contents: Vec<String> = fs.listing().into_iter().map(|(_, c)| c).collect();
    assert_eq!(contents, vec!["A".to_string(), "B".to_string()], "both files still exist once: {:?}", fs.listing());
    // the share answers again: undoing whatever is left brings both home
    fs.fail.borrow_mut().clear();
    while s.undo_step_with(&fs).is_ok() && fs.listing().iter().any(|(p, _)| p.starts_with("/share")) {}
    assert_eq!(fs.listing(), vec![("/local/a.jpg".into(), "A".into()), ("/local/b.jpg".into(), "B".into())]);
    assert_linked(&s, &fs, &[]);
}

/// Where this machine has a second file system to write to (Linux's `/dev/shm`), a real move
/// across devices: copied, checked, the original removed, and Undo copies it back. Skipped where
/// there is none (a network share can't be mounted in a test).
#[test]
fn a_move_across_devices_copies_checks_and_removes_and_undoes_the_same_way() {
    let dir = Scratch::new("devices");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-other-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let mut s = Session::new();
    let body: String = (0..300_000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    let a = add_file(&mut s, &dir.path("local/a.jpg"), &body);
    let r = s.execute("photo.moveToFolder", &json!({"ids": [a.0], "folder": share.to_string_lossy()}));
    let moved =
        r.is_ok() && std::fs::read_to_string(share.join("a.jpg")).ok().as_deref() == Some(body.as_str()) && !dir.0.join("local/a.jpg").exists();
    let undone = moved
        && s.execute("edit.undo", &json!({})).is_ok()
        && std::fs::read_to_string(dir.0.join("local/a.jpg")).ok().as_deref() == Some(body.as_str());
    let gone_from_share = !share.join("a.jpg").exists();
    let _ = std::fs::remove_dir_all(&share);
    assert!(moved, "moved across devices: {r:?}");
    assert!(undone, "and back");
    assert!(gone_from_share, "no copy left on the other device");
}

/// A writable folder on another device than `here`, if there is one.
pub(super) fn other_device(here: &std::path::Path) -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = std::fs::metadata(here).ok()?.dev();
        // (macOS has no second file system at hand: name a mounted disk image there)
        let named = std::env::var_os("LIGHTCRAFT_TEST_OTHER_VOLUME").map(std::path::PathBuf::from);
        named
            .into_iter()
            .chain(["/dev/shm", "/run/shm"].map(std::path::PathBuf::from))
            .find(|p| {
                std::fs::metadata(p).is_ok_and(|m| m.dev() != dev)
                    && std::fs::write(p.join(format!(".lc-probe-{}", std::process::id())), b"x").is_ok()
            })
            .inspect(|p| {
                let _ = std::fs::remove_file(p.join(format!(".lc-probe-{}", std::process::id())));
            })
    }
    #[cfg(not(unix))]
    {
        let _ = here;
        None
    }
}

#[cfg(unix)]
#[test]
fn a_link_is_not_copied_as_its_target() {
    use crate::rename::MoveFs;
    let dir = Scratch::new("copy-link");
    std::fs::create_dir_all(dir.0.join("local")).unwrap();
    std::fs::create_dir_all(dir.0.join("share")).unwrap();
    std::fs::write(dir.0.join("local/private.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(dir.0.join("local/private.txt"), dir.0.join("local/photo.xmp")).unwrap();
    assert!(crate::rename::RealFs.copy_no_replace(&dir.0.join("local/photo.xmp"), &dir.0.join("share/photo.xmp")).is_err());
    assert!(!dir.0.join("share/photo.xmp").exists());
}

#[test]
fn the_copy_across_volumes_is_whole_or_absent_and_never_replaces() {
    use crate::rename::MoveFs;
    let dir = Scratch::new("copy");
    let body: Vec<u8> = (0..(3usize << 20) + 17).map(|i| (i % 251) as u8).collect();
    let (from, to) = (dir.0.join("local/big.raw"), dir.0.join("share/big.raw"));
    std::fs::write(&from, &body).unwrap();
    crate::rename::RealFs.copy_no_replace(&from, &to).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), body);
    // nothing left under a hidden name beside it
    let left: Vec<_> = std::fs::read_dir(dir.0.join("share")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, vec![std::ffi::OsString::from("big.raw")], "{left:?}");
    // a partial left by a copy the share cut off doesn't block the next copy
    let stale = dir.0.join(format!("share/.again.raw.lc-partial-{}-0", std::process::id()));
    std::fs::write(&stale, b"cut off").unwrap();
    crate::rename::RealFs.copy_no_replace(&from, &dir.0.join("share/again.raw")).unwrap();
    assert_eq!(std::fs::read(dir.0.join("share/again.raw")).unwrap(), body);
    std::fs::remove_file(&stale).unwrap();
    std::fs::remove_file(dir.0.join("share/again.raw")).unwrap();
    // a copy that can't start (its source unreadable) leaves nothing at all under the photo's name
    let gone = dir.0.join("local/missing.raw");
    assert!(crate::rename::RealFs.copy_no_replace(&gone, &dir.0.join("share/missing.raw")).is_err());
    assert!(!dir.0.join("share/missing.raw").exists());
    let left: Vec<_> = std::fs::read_dir(dir.0.join("share")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left.len(), 1, "no partial file left: {left:?}");
    // a name taken is never replaced, and what is there stays
    std::fs::write(&to, b"other").unwrap();
    assert!(crate::rename::RealFs.copy_no_replace(&from, &to).is_err());
    assert_eq!(std::fs::read(&to).unwrap(), b"other");
}

/// Some shares list `ä` as `a` and its accent, and soon don't know a file by the other spelling any more. The library
/// names a folder moved there as the share does, and after Undo as it did before.
#[test]
fn a_folder_moved_to_another_device_is_named_as_that_device_names_it() {
    let dir = Scratch::new("folder-spelling");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-spelling-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let mut s = Session::new();
    let trip = dir.0.join("local/B\u{e4}ume");
    let day = trip.join("\u{dc}bung");
    std::fs::create_dir_all(&day).unwrap();
    let files = [trip.join("a.jpg"), day.join("b.jpg"), day.join("\u{e4}.jpg")].map(|p| p.to_string_lossy().to_string());
    let ids = files.clone().map(|p| add_file(&mut s, &p, &p));
    s.commit("Made", s.catalog.folder_made_op(&day.to_string_lossy())).unwrap();
    s.execute("library.browse", &json!({"path": day.to_string_lossy()})).unwrap();
    // (paths are compared with the listing: this disk may find a file by either spelling)
    let listed = |root: &std::path::Path| tree(root).into_iter().map(|(p, _)| root.join(p).to_string_lossy().to_string()).collect::<Vec<_>>();
    let linked = |s: &Session| {
        let mut v = ids.map(|id| file_of(s, id)).to_vec();
        v.sort();
        v
    };
    let made = |s: &Session, p: &std::path::Path| s.catalog.folder_record(&p.to_string_lossy()).and_then(|r| r.made.clone());
    let chosen = |s: &Session| [Some(s.browse.as_ref().unwrap().path.clone()), s.filter.folder.clone()];
    let (before, made_before) = (linked(&s), made(&s, &day));

    crate::rename::DECOMPOSES.set(true);
    let moved = s.execute("folder.move", &json!({"path": trip.to_string_lossy(), "into": share.to_string_lossy()}));
    crate::rename::DECOMPOSES.set(false);
    let there = listed(&share);
    let day_there = there.get(1).map(|p| std::path::Path::new(p).with_file_name("")).unwrap_or_default();
    let on_share = (linked(&s), made(&s, &day_there), chosen(&s), names(&share).len(), trip.exists());
    let undone = s.execute("edit.undo", &json!({}));
    let back = (listed(&dir.0.join("local")), linked(&s), made(&s, &day), chosen(&s), names(&share).len());
    let _ = std::fs::remove_dir_all(&share);

    let (photos, made, chosen, entries, left) = on_share;
    let moved = moved.unwrap();
    assert!(!left && moved.get("originalKept").is_none(), "{moved}");
    assert_eq!(photos, there);
    assert!(!photos.iter().any(|p| p.contains('\u{e4}')), "the share has its own spelling: {photos:?}");
    let day = there[1].rsplit_once('/').unwrap().0.to_string();
    assert!(there[1].starts_with(moved["path"].as_str().unwrap()), "{moved}");
    assert_eq!((made, chosen), (Some(day.clone()), [Some(day.clone()), Some(day)]));
    assert_eq!(entries, 1, "nothing else is left on the share");
    undone.unwrap();
    let chosen_before = [made_before.clone(), made_before.clone()];
    assert_eq!(back, (before.clone(), before, made_before, chosen_before, 0));
}

/// What `f` gives with every drive spelling names as some shares do.
fn on_a_decomposing_drive<R>(f: impl FnOnce() -> R) -> R {
    crate::rename::DECOMPOSES.set(true);
    let r = f();
    crate::rename::DECOMPOSES.set(false);
    r
}

/// Photos moved into a folder on such a share are named as it lists them, and after Undo as before.
#[test]
fn photos_moved_to_a_share_are_named_as_it_names_them() {
    let dir = Scratch::new("photo-spelling");
    let mut s = Session::new();
    let (named, titled) = (add_file(&mut s, &dir.path("local/B\u{e4}r.jpg"), "A"), add_file(&mut s, &dir.path("local/\u{e9}.jpg"), "B"));
    std::fs::write(dir.path("local/B\u{e4}r.xmp"), "<edits/>").unwrap();
    s.commit("Title", Op::SetFile { id: titled, file_name: "Title".into(), source: Source::File { path: dir.path("local/\u{e9}.jpg") } }).unwrap();
    let share = dir.0.join("share");
    let state = |s: &Session| [named, titled].map(|id| (file_of(s, id), s.catalog.photo(id).unwrap().file_name.clone()));
    let before = state(&s);

    on_a_decomposing_drive(|| s.execute("photo.moveToFolder", &json!({"ids": [named.0, titled.0], "folder": dir.path("share")}))).unwrap();
    // (compared with the listing: this disk may find a file by either spelling)
    let mut listed = names(&share);
    listed.sort();
    assert_eq!(listed, ["Ba\u{308}r.jpg", "Ba\u{308}r.xmp", "e\u{301}.jpg"], "nothing else is left there");
    let on_share = |n: &str| share.join(n).to_string_lossy().to_string();
    assert_eq!(state(&s), [(on_share(&listed[0]), listed[0].clone()), (on_share(&listed[2]), "Title".into())]);

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(state(&s), before);
    let mut home = names(&dir.0.join("local"));
    home.sort();
    assert_eq!(home, ["B\u{e4}r.jpg", "B\u{e4}r.xmp", "\u{e9}.jpg"]);
}

/// Photos renamed on such a share are known by the names it lists, one that is taken there gets a number, and Undo
/// finds them.
#[test]
fn photos_renamed_on_a_share_are_named_as_it_names_them() {
    let dir = Scratch::new("rename-spelling");
    let share = dir.0.join("share");
    let mut s = Session::new();
    let ids = ["a.jpg", "b.jpg"].map(|n| add_file(&mut s, &dir.path(&format!("share/{n}")), n));
    std::fs::write(share.join("Ba\u{308}r-1.jpg"), "another").unwrap();
    s.selection = crate::Selection { ids: ids.to_vec(), active: Some(ids[0]) };
    let before = ids.map(|id| file_of(&s, id));

    on_a_decomposing_drive(|| s.execute("photo.rename", &json!({"ids": ids.map(|i| i.0), "template": "B\u{e4}r-{seq}"}))).unwrap();
    let mut listed = names(&share);
    listed.sort();
    assert_eq!(listed, ["Ba\u{308}r-1-1.jpg", "Ba\u{308}r-1.jpg", "Ba\u{308}r-2.jpg"], "nothing else is left there");
    let named = |n: &str| (share.join(n).to_string_lossy().to_string(), n.to_string());
    let state = ids.map(|id| (file_of(&s, id), s.catalog.photo(id).unwrap().file_name.clone()));
    assert_eq!(state, [named(&listed[0]), named(&listed[2])]);
    assert_eq!(std::fs::read(share.join(&listed[1])).unwrap(), b"another");

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(ids.map(|id| file_of(&s, id)), before);
    assert!(before.iter().all(|p| std::path::Path::new(p).is_file()));
}

/// A folder made or renamed on such a share is known by the name the share lists, so Undo finds it too.
#[test]
fn a_folder_made_or_renamed_on_a_share_is_named_as_the_share_names_it() {
    let dir = Scratch::new("made-spelling");
    let share = dir.0.join("share");
    let mut s = Session::new();
    let only = |at: &std::path::Path| {
        let listed = names(at);
        assert_eq!(listed.len(), 1, "nothing else is left there: {listed:?}");
        at.join(&listed[0]).to_string_lossy().to_string()
    };
    let made = on_a_decomposing_drive(|| s.execute("folder.create", &json!({"parent": dir.path("share"), "name": "\u{dc}bung"}))).unwrap();
    let there = only(&share);
    assert!(there.ends_with("U\u{308}bung"), "the share has its own spelling: {there}");
    assert_eq!(made["path"], there.as_str());
    assert_eq!(s.catalog.folder_record(&there).and_then(|r| r.made.clone()), Some(there.clone()));

    let inside = |folder: &str| std::path::Path::new(folder).join("a.jpg").to_string_lossy().to_string();
    let id = add_file(&mut s, &inside(&there), "A");
    let renamed = on_a_decomposing_drive(|| s.execute("folder.rename", &json!({"path": there, "name": "B\u{e4}ume"}))).unwrap();
    let now = only(&share);
    assert!(now.ends_with("Ba\u{308}ume"), "the share has its own spelling: {now}");
    assert_eq!(renamed["path"], now.as_str());
    assert_eq!(file_of(&s, id), inside(&now));

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((only(&share), file_of(&s, id)), (there.clone(), inside(&there)));
    std::fs::remove_file(inside(&there)).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(names(&share).is_empty(), "the folder made there is gone again");
}

/// What `dir` holds, as (path relative to `dir`, contents) for its files, sorted; hidden names too.
fn tree(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &std::path::Path, at: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(at).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.push((p.strip_prefix(root).unwrap().to_string_lossy().to_string(), std::fs::read(&p).unwrap_or_default()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// What `dir` holds itself, hidden and empty folders too.
fn names(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect()
}

/// A folder moved to another device (a NAS on another drive) can't be renamed there: its files
/// are copied, checked and only then removed, and Undo brings it back the same way.
#[test]
fn a_folder_moves_across_devices_and_back() {
    let dir = Scratch::new("folder-devices");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let mut s = Session::new();
    let trip = dir.0.join("local/trip");
    std::fs::create_dir_all(trip.join("day 2")).unwrap();
    let body: String = (0..300_000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    let a = add_file(&mut s, &dir.path("local/trip/a.jpg"), &body);
    let b = add_file(&mut s, &dir.path("local/trip/day 2/b.jpg"), "B");
    std::fs::write(trip.join("a.xmp"), b"sidecar").unwrap();
    let before = tree(&trip);
    let r = s.execute("folder.move", &json!({"path": trip.to_string_lossy(), "into": share.to_string_lossy()}));
    let moved = share.join("trip");
    let (after, there, gone, linked) = (tree(&moved), names(&share), !trip.exists(), file_of(&s, b) == moved.join("day 2/b.jpg").to_string_lossy());
    let undone = r.is_ok() && s.execute("edit.undo", &json!({})).is_ok();
    let (back, share_left) = (tree(&trip), names(&share));
    let _ = std::fs::remove_dir_all(&share);
    assert!(r.is_ok(), "moved across devices: {r:?}");
    assert_eq!(after, before, "every file arrived whole");
    assert_eq!(there, ["trip"], "nothing else (no hidden partial copy) on the share");
    assert!(gone, "the original folder is gone");
    assert!(linked, "the photos point at the moved files");
    assert!(undone, "and back");
    assert_eq!(back, before);
    assert_eq!(file_of(&s, a), dir.path("local/trip/a.jpg"));
    assert!(share_left.is_empty(), "no copy left on the other device: {share_left:?}");
}

/// A link inside a folder moved to another device isn't copied as its target: the move is refused,
/// the folder stays as it was and nothing is left on the other device.
#[cfg(unix)]
#[test]
fn a_folder_with_a_link_in_it_is_not_moved_across_devices() {
    let dir = Scratch::new("folder-devices-link");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-folder-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let mut s = Session::new();
    let trip = dir.0.join("local/trip");
    std::fs::create_dir_all(trip.join("sub")).unwrap();
    let a = add_file(&mut s, &dir.path("local/trip/a.jpg"), "A");
    std::fs::write(dir.0.join("local/private.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(dir.0.join("local/private.txt"), trip.join("sub/z.xmp")).unwrap();
    let before = tree(&trip);
    let r = s.execute("folder.move", &json!({"path": trip.to_string_lossy(), "into": share.to_string_lossy()}));
    let share_left = tree(&share);
    let _ = std::fs::remove_dir_all(&share);
    assert!(r.is_err(), "refused: {r:?}");
    assert_eq!(tree(&trip), before, "the folder is as it was");
    assert!(share_left.is_empty(), "nothing left on the other device: {share_left:?}");
    assert_eq!(file_of(&s, a), dir.path("local/trip/a.jpg"));
}

/// A link to a folder moved to another device: the link can't go there, and copying through it would
/// remove the files of the folder it points at. Refused, with the folder it points at untouched.
#[cfg(unix)]
#[test]
fn a_link_to_a_folder_is_not_moved_across_devices_through_it() {
    let dir = Scratch::new("folder-devices-link-source");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-link-source-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let mut s = Session::new();
    let target = dir.0.join("local/target");
    std::fs::create_dir_all(&target).unwrap();
    add_file(&mut s, &dir.path("local/target/a.jpg"), "A");
    let link = dir.0.join("local/trip");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let before = tree(&target);
    let r = s.execute("folder.move", &json!({"path": link.to_string_lossy(), "into": share.to_string_lossy()}));
    let share_left = tree(&share);
    let _ = std::fs::remove_dir_all(&share);
    assert!(r.is_err(), "refused: {r:?}");
    assert_eq!(tree(&target), before, "the folder the link points at keeps its files");
    assert!(std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()), "the link stays");
    assert!(share_left.is_empty(), "nothing left on the other device: {share_left:?}");
}

/// The move in steps, as the app does it: an edit saved to the folder while it is copied refuses the move, which leaves
/// the edit where it is and no copy. The photos point at the originals until `apply`, and an original whose copy went
/// missing before it was removed stays: it is the last one.
#[test]
fn a_folder_copied_in_steps_keeps_what_changed_and_what_lost_its_copy() {
    use std::sync::atomic::AtomicBool;
    let dir = Scratch::new("folder-steps");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-steps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let mut s = Session::new();
    std::fs::create_dir_all(dir.0.join("local/trip")).unwrap();
    let a = add_file(&mut s, &dir.path("local/trip/a.jpg"), "A");
    add_file(&mut s, &dir.path("local/trip/b.jpg"), "B");
    let p = json!({"path": dir.path("local/trip"), "into": share.to_string_lossy()});
    let never = AtomicBool::new(false);
    let edit = dir.0.join("local/trip/a.xmp");
    let plan = |s: &mut Session| crate::cmd::FolderCopy::plan(s, &p).unwrap().expect("another drive");
    let refused = plan(&mut s).run(&never, &|_, _, _| std::fs::write(&edit, b"edit").unwrap()).map(|_| ());
    let (no_copy, edited) = (names(&share).is_empty(), edit.exists());
    let mut copied = plan(&mut s).run(&never, &|_, _, _| {}).unwrap();
    let before = file_of(&s, a);
    let (_, originals) = copied.apply(&mut s).unwrap();
    let linked = file_of(&s, a);
    std::fs::remove_file(share.join("trip/b.jpg")).unwrap();
    let kept = originals.remove();
    let left = tree(&dir.0.join("local/trip"));
    let _ = std::fs::remove_dir_all(&share);
    assert!(refused.is_err_and(|e| e.contains("a.xmp")));
    assert!(no_copy && edited, "the stale copy is gone, the edit is kept");
    assert_eq!(before, dir.path("local/trip/a.jpg"));
    assert_eq!(linked, share.join("trip/a.jpg").to_string_lossy());
    assert!(kept.is_some_and(|why| why.contains("b.jpg")), "says what was kept");
    assert_eq!(left, [("b.jpg".to_string(), b"B".to_vec())], "only the original without a copy is left");
}

/// Undo that can't remove what it copied back says so: here the folder on the other device takes no changes.
#[cfg(unix)]
#[test]
fn undo_across_devices_says_what_it_left_behind() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("undo-left");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-undo-left-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let mut s = Session::new();
    std::fs::create_dir_all(dir.0.join("local/trip")).unwrap();
    let a = add_file(&mut s, &dir.path("local/trip/a.jpg"), "A");
    s.execute("folder.move", &json!({"path": dir.path("local/trip"), "into": share.to_string_lossy()})).unwrap();
    let mode = |p: std::path::PathBuf, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    mode(share.join("trip"), 0o500).unwrap();
    let undone = s.execute("edit.undo", &json!({}));
    if share.join("trip").exists() {
        mode(share.join("trip"), 0o700).unwrap();
    }
    let _ = mode(dir.0.join("local/trip"), 0o700);
    let left = share.join("trip/a.jpg").exists();
    let _ = std::fs::remove_dir_all(&share);
    let said = undone.unwrap()["undone"].as_str().unwrap().to_string();
    assert_eq!(file_of(&s, a), dir.path("local/trip/a.jpg"));
    // (root writes to a read-only folder all the same)
    assert_eq!(left, said.contains("kept"), "{said}");
}

/// Two photos in `local/trip` in one stack, and a catalog batch that the catalog can only take in part: the photo
/// goes, then its stack, then an op fails, and putting the stack back needs the photo, which comes later.
fn torn_folder_session(dir: &Scratch) -> (Session, Op) {
    let mut s = Session::new();
    std::fs::create_dir_all(dir.0.join("local/trip")).unwrap();
    let a = add_file(&mut s, &dir.path("local/trip/a.jpg"), "A");
    let b = add_file(&mut s, &dir.path("local/trip/b.jpg"), "B");
    let stack = s.catalog.alloc_stack_id();
    let group = lightcraft_catalog::Stack { id: stack, photos: vec![a, b], collapsed: false };
    s.commit("Stack", Op::AddStack { stack: group }).unwrap();
    let torn = Op::Batch { ops: vec![Op::RemovePhoto { id: a }, Op::RemoveStack { id: stack }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] };
    (s, torn)
}

/// A folder move to another device that the catalog takes only in part keeps the folder in both places (some photos
/// point at the copy, the others at the originals). Its undo can't move the folder back onto the originals: it takes
/// the catalog back and then removes the copy.
#[test]
fn a_partly_applied_folder_move_across_devices_can_be_undone() {
    let dir = Scratch::new("folder-devices-partly");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-partly-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let (mut s, torn) = torn_folder_session(&dir);
    let (from, to) = (dir.path("local/trip"), share.join("trip").to_string_lossy().to_string());
    let before = (s.catalog.to_snapshot(), tree(&dir.0.join("local/trip")));
    let change = crate::cmd::browse::rename_folder_on_disk(&from, &to, &[]).unwrap();
    let folder = crate::FolderMove { from: to.clone(), to: from.clone(), on_disk: true };
    let e = s.commit_with_folder("Move Folder", torn, folder).unwrap_err();
    crate::cmd::browse::keep_both(&mut s, change);
    let both = std::path::Path::new(&from).is_dir() && std::path::Path::new(&to).is_dir();
    let undone = s.execute("edit.undo", &json!({}));
    let (after, copy_left) = ((s.catalog.to_snapshot(), tree(&dir.0.join("local/trip"))), std::path::Path::new(&to).exists());
    let _ = std::fs::remove_dir_all(&share);
    assert!(matches!(e, crate::EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { .. })), "{e:?}");
    assert!(both, "the originals and the copy both stay while the step is partly applied");
    assert!(undone.is_ok(), "the undo isn't refused because the originals are still there: {undone:?}");
    assert!(after == before, "the catalog and the folder are as they were");
    assert!(!copy_left, "the copy is removed once the catalog is back");
}

/// An undo that copies a folder to another device and that the catalog takes only in part keeps the copy: some
/// photos point at it. Taking back what is left of the step points them at the originals, and only then is the copy
/// removed.
#[test]
fn a_partly_applied_undo_across_devices_keeps_the_copy_until_taken_back() {
    let dir = Scratch::new("undo-devices-partly");
    let Some(other) = other_device(&dir.0) else { return };
    let share = other.join(format!("lc-share-undo-partly-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&share);
    std::fs::create_dir_all(&share).unwrap();
    let (mut s, torn) = torn_folder_session(&dir);
    let (from, to) = (dir.path("local/trip"), share.join("trip").to_string_lossy().to_string());
    let before = (s.catalog.to_snapshot(), tree(&dir.0.join("local/trip")));
    let folder = Some(crate::FolderMove { from: from.clone(), to: to.clone(), on_disk: true });
    s.undo.push(crate::UndoEntry {
        label: "Move Folder".into(),
        op: torn,
        folder,
        retry_inverse: Vec::new(),
        retry_sidecars: Vec::new(),
        copies: None,
        stem_shares: Default::default(),
        album_selection: None,
        trash: None,
        sort: None,
        preserve_faces: None,
        leave_sidecars: false,
        masks_in_place: None,
    });
    let e = s.execute("edit.undo", &json!({}));
    let kept = tree(&share.join("trip"));
    let taken_back = s.execute("edit.redo", &json!({}));
    let (after, copy_left) = ((s.catalog.to_snapshot(), tree(&dir.0.join("local/trip"))), share.join("trip").exists());
    let _ = std::fs::remove_dir_all(&share);
    assert!(matches!(e, Err(crate::EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { .. }))), "{e:?}");
    assert_eq!(kept, before.1, "the copy some photos point at stays");
    assert!(taken_back.is_ok(), "{taken_back:?}");
    assert!(after == before, "the catalog and the folder are as they were");
    assert!(!copy_left, "the copy is removed once the photos point at the originals");
}

#[cfg(target_os = "linux")]
#[test]
fn two_case_distinct_links_are_not_a_respelling() {
    let dir = Scratch::new("two-links");
    let a = dir.path("local/a.jpg");
    let b = dir.path("local/A.jpg");
    std::fs::write(&a, "A").unwrap();
    std::fs::hard_link(&a, &b).unwrap();
    assert!(crate::rename::move_file(&a, &b).is_err());
    for path in [a, b] {
        assert_eq!(std::fs::read_to_string(path).unwrap(), "A");
    }
}
