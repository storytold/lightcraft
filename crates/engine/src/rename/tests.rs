use super::*;
use std::cell::RefCell;

/// Windows has no file id in std: two spellings of one file are the same file whichever is
/// asked about first (a save after a partial rename saw `Trip.XMP` as a collision with the
/// known `Trip.xmp`), and only the spelling on disk is listed.
#[cfg(windows)]
#[test]
fn same_file_spellings_are_symmetric_on_windows() {
    let dir = std::env::temp_dir().join(format!("lc-same-file-spelling-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (real, alias, other) = (dir.join("Trip.xmp"), dir.join("Trip.XMP"), dir.join("other.xmp"));
    std::fs::write(&real, b"packet").unwrap();
    std::fs::write(&other, b"packet").unwrap();
    assert!(RealFs.same_file(&real, &alias) && RealFs.same_file(&alias, &real));
    assert!(!RealFs.same_file(&real, &other) && !RealFs.same_file(&other, &alias));
    assert!(RealFs.listed(&real) && !RealFs.listed(&alias));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The cross-volume move's check compares files chunk by chunk: equal files across several
/// chunks, a difference in the last chunk, different lengths, a missing file.
#[test]
fn same_contents_compares_in_chunks() {
    let dir = std::env::temp_dir().join(format!("lc-same-contents-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let big: Vec<u8> = (0..(2usize << 20) + 123).map(|i| (i % 251) as u8).collect();
    let (a, b) = (dir.join("a"), dir.join("b"));
    std::fs::write(&a, &big).unwrap();
    std::fs::write(&b, &big).unwrap();
    assert!(same_contents(&a, &b).unwrap());
    let mut other = big.clone();
    *other.last_mut().unwrap() ^= 1;
    std::fs::write(&b, &other).unwrap();
    assert!(!same_contents(&a, &b).unwrap());
    std::fs::write(&b, &big[..big.len() - 1]).unwrap();
    assert!(!same_contents(&a, &b).unwrap());
    std::fs::write(&a, b"").unwrap();
    std::fs::write(&b, b"").unwrap();
    assert!(same_contents(&a, &b).unwrap());
    assert!(same_contents(&a, &dir.join("missing")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A model volume: files by path with contents; case-insensitive (default APFS/NTFS) or
/// case-sensitive (Linux, case-sensitive APFS). `fail` makes renames from a matching source fail.
pub(crate) struct FakeFs {
    pub ci: bool,
    pub files: RefCell<Vec<(String, Vec<u8>)>>,
    pub fail: RefCell<Vec<String>>,
    /// Renames made so far, and the numbers (from 0) of the ones that fail: a failure at a given moment, which a
    /// source path alone cannot name (a file moved back is renamed from the path it was first moved from).
    pub renames: std::cell::Cell<usize>,
    pub fail_renames: RefCell<Vec<usize>>,
    appear_after_rename: RefCell<Option<(String, Vec<u8>)>>,
}

impl FakeFs {
    pub fn new(ci: bool, files: &[(&str, &str)]) -> FakeFs {
        FakeFs {
            ci,
            files: RefCell::new(files.iter().map(|(p, c)| (p.to_string(), c.as_bytes().to_vec())).collect()),
            fail: RefCell::new(Vec::new()),
            renames: std::cell::Cell::new(0),
            fail_renames: RefCell::new(Vec::new()),
            appear_after_rename: RefCell::new(None),
        }
    }
    /// The model volume spells paths with `/`; the code under test joins them with the host's separator.
    fn norm(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }
    fn idx(&self, p: &Path) -> Option<usize> {
        let p = Self::norm(p);
        self.files.borrow().iter().position(|(f, _)| {
            let f = f.replace('\\', "/");
            if self.ci { folded_path(&f) == folded_path(&p) } else { f == p }
        })
    }
    fn rename_entry(&self, a: &Path, b: &Path, respell: bool) -> std::io::Result<()> {
        let nth = self.renames.get();
        self.renames.set(nth + 1);
        if self.fail_renames.borrow().contains(&nth) || self.fail.borrow().iter().any(|f| Self::norm(a).contains(&f.replace('\\', "/"))) {
            return Err(std::io::Error::other("injected failure"));
        }
        if self.exists(b) && !(respell && self.same_file(a, b)) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
        }
        let i = self.idx(a).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))?;
        self.files.borrow_mut()[i].0 = Self::norm(b);
        if let Some(file) = self.appear_after_rename.take() {
            self.files.borrow_mut().push(file);
        }
        Ok(())
    }
    /// The listing: (exact path, contents), sorted.
    pub fn listing(&self) -> Vec<(String, String)> {
        let mut v: Vec<_> = self.files.borrow().iter().map(|(p, c)| (p.replace('\\', "/"), String::from_utf8_lossy(c).to_string())).collect();
        v.sort();
        v
    }
}

impl MoveFs for FakeFs {
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        let i = self.idx(path).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such packet"))?;
        self.files.borrow().get(i).map(|(_, bytes)| PacketVersion::of(bytes)).ok_or_else(|| std::io::Error::other("packet disappeared"))
    }
    fn exists(&self, p: &Path) -> bool {
        self.idx(p).is_some()
    }
    fn is_file(&self, p: &Path) -> bool {
        self.exists(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.idx(a).is_some() && self.idx(a) == self.idx(b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.rename_entry(a, b, false)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.rename_entry(a, b, true)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.fail.borrow().iter().any(|f| Self::norm(a).contains(&f.replace('\\', "/"))) {
            return Err(std::io::Error::other("injected failure"));
        }
        if self.exists(b) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
        }
        let i = self.idx(a).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))?;
        let c = self.files.borrow()[i].1.clone();
        self.files.borrow_mut().push((Self::norm(b), c));
        Ok(())
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        let i = self.idx(p).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))?;
        self.files.borrow_mut().remove(i);
        Ok(())
    }
    fn listed(&self, p: &Path) -> bool {
        let p = Self::norm(p);
        self.files.borrow().iter().any(|(f, _)| f.replace('\\', "/") == p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        let stem = Self::norm(&sidecar.with_extension(""));
        self.files.borrow().iter().map(|(f, _)| f.clone()).find(|f| {
            let p = Path::new(f);
            Self::norm(&p.with_extension("")) == stem && !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"))
        })
    }
}

fn file_photo(id: u64, path: &str) -> Photo {
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    // the host's separator, so `dir.join(name)` in the planner spells the same path the same way
    let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
    Photo::new(PhotoId(id), Source::File { path }, &name, "JPG", 1, 1, "2026-01-01T00:00:00")
}

/// Compare the unfinished operation and every observed packet after partial progress.
/// Companion order is incidental; paths and recorded content versions are exact.
pub(crate) fn assert_repair_packets(actual: &SidecarMove, unfinished: &SidecarMove, packets: &[(PathBuf, &[u8])]) {
    let mut expected = unfinished.clone();
    expected.companions =
        packets.iter().map(|(path, bytes)| RetainedPacket { path: path.clone(), version: Some(PacketVersion::of(bytes)) }).collect();
    let mut actual = actual.clone();
    actual.companions.sort_by(|a, b| a.path.cmp(&b.path));
    expected.companions.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(actual, expected);
}

#[test]
fn folder_moves_repair_retained_sidecars_before_changing_paths() {
    for command in ["folder.rename", "folder.move"] {
        for queue in ["pending", "undo", "redo"] {
            for (naming, copied) in [(SidecarNaming::Stem, false), (SidecarNaming::Full, false), (SidecarNaming::Stem, true)] {
                let root = crate::tests_xmp::temp_dir("folder-sidecar-repair");
                let from = root.join("Trip");
                std::fs::create_dir_all(&from).unwrap();
                let photo = from.join("b.jpg");
                std::fs::write(&photo, b"Photo bytes").unwrap();
                let old_sidecar = crate::sidecar::sidecar_path(&from.join("a.jpg").to_string_lossy(), naming);
                let sidecar = crate::sidecar::sidecar_path(&photo.to_string_lossy(), naming);
                std::fs::write(&old_sidecar, b"Retained edits").unwrap();
                // An ordinary occupied destination must block repair without replacing its bytes.
                std::fs::write(&sidecar, b"Other edits").unwrap();
                let mut s = Session::new();
                s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &photo.to_string_lossy())) }).unwrap();
                if copied {
                    let sibling = from.join("a.raw");
                    std::fs::write(&sibling, b"Shared original").unwrap();
                    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, &sibling.to_string_lossy())) }).unwrap();
                }
                s.commit("Rating", Op::SetRating { id: PhotoId(1), rating: 3 }).unwrap();
                if queue == "redo" {
                    s.undo_step().unwrap();
                }
                let repair = SidecarMove {
                    from: old_sidecar.clone(),
                    to: sidecar.clone(),
                    copied,
                    owned_stem: false,
                    companions: vec![RetainedPacket { path: old_sidecar.clone(), version: Some(RealFs.packet_version(&old_sidecar).unwrap()) }],
                    reads: Vec::new(),
                };
                match queue {
                    "undo" => s.undo.last_mut().unwrap().retry_sidecars.push(repair),
                    "redo" => s.redo.last_mut().unwrap().retry_sidecars.push(repair),
                    _ => s.pending_sidecar_repairs.push(repair),
                }
                let params = if command == "folder.rename" {
                    serde_json::json!({"path": from, "name": "Holiday"})
                } else {
                    serde_json::json!({"path": from, "into": root.join("Archive")})
                };
                let to = if command == "folder.rename" { root.join("Holiday") } else { root.join("Archive").join("Trip") };
                let before = s.catalog.to_snapshot();
                let history = (s.undo.len(), s.redo.len());
                assert!(s.execute(command, &params).is_err());
                assert!(from.is_dir() && !to.exists());
                assert_eq!(s.catalog.to_snapshot(), before);
                assert_eq!((s.undo.len(), s.redo.len()), history);
                assert_eq!(std::fs::read(&old_sidecar).unwrap(), b"Retained edits");
                assert_eq!(std::fs::read(&sidecar).unwrap(), b"Other edits");
                std::fs::remove_file(&sidecar).unwrap();
                s.execute(command, &params).unwrap();
                assert!(s.pending_sidecar_repairs.is_empty());
                assert!(s.undo.iter().chain(&s.redo).all(|e| e.retry_sidecars.is_empty()));
                let moved_sidecar = to.join(sidecar.file_name().unwrap());
                assert_eq!(std::fs::read(&moved_sidecar).unwrap(), b"Retained edits");
                assert_eq!(to.join(old_sidecar.file_name().unwrap()).exists(), copied);
                for (step, current) in [("edit.undo", &from), ("edit.redo", &to)] {
                    s.execute(step, &serde_json::json!({})).unwrap();
                    assert_eq!(
                        s.catalog.photo(PhotoId(1)).unwrap().source,
                        Source::File { path: current.join("b.jpg").to_string_lossy().into_owned() }
                    );
                    assert_eq!(std::fs::read(current.join(sidecar.file_name().unwrap())).unwrap(), b"Retained edits");
                    assert_eq!(current.join(old_sidecar.file_name().unwrap()).exists(), copied);
                }
                // Explicit IDs choose targets after the command's selection gate.
                s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
                s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "Latest"})).unwrap();
                s.execute("edit.undo", &serde_json::json!({})).unwrap();
                assert!(to.join("b.jpg").is_file());
                assert_eq!(std::fs::read(&moved_sidecar).unwrap(), b"Retained edits");
                s.execute("edit.redo", &serde_json::json!({})).unwrap();
                assert!(to.join("Latest.jpg").is_file());
                let final_sidecar = crate::sidecar::sidecar_path(&to.join("Latest.jpg").to_string_lossy(), naming);
                assert_eq!(std::fs::read(final_sidecar).unwrap(), b"Retained edits");
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn mixed_separator_noop_rename_preserves_files_catalog_and_undo() {
    let fs = FakeFs::new(true, &[("N:/photos/IMG.jpg", "image"), ("N:/photos/IMG.xmp", "edits"), ("N:/photos/other.jpg", "other")]);
    // Any attempt to move the unchanged photo (including rollback) must fail.
    fs.fail.borrow_mut().push("IMG".into());
    let mut s = Session::new();
    // spelled with `/` on purpose (not `file_photo`, which uses the host's separator)
    for (id, path) in [(1, "N:/photos/IMG.jpg"), (2, "N:/photos/other.jpg")] {
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let photo = Photo::new(PhotoId(id), Source::File { path: path.into() }, &name, "JPG", 1, 1, "2026-01-01T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let before = fs.listing();
    let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "{name}", 1);
    assert_ne!(plans[0].from_path, plans[0].to_path, "fixture exercises different separator spelling");
    assert_eq!(s.apply_rename_with(&fs, &plans).unwrap(), 0);
    assert_eq!(fs.listing(), before);
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: "N:/photos/IMG.jpg".into() });
    assert!(s.undo.is_empty());
    move_file_with(&fs, "N:/photos/IMG.jpg", "N:/photos\\IMG.jpg").unwrap();
    let separator_only = Op::SetFile { id: PhotoId(1), file_name: "IMG.jpg".into(), source: Source::File { path: "N:/photos\\IMG.jpg".into() } };
    assert!(s.file_moves(&separator_only).is_empty());

    // A batch may combine that no-op with a genuine rename, without touching IMG or its sidecar.
    let mut batch = plans;
    batch.extend(s.plan_rename_with(&fs, &[PhotoId(2)], "renamed", 1));
    assert_eq!(s.apply_rename_with(&fs, &batch).unwrap(), 1);
    assert_eq!(
        fs.listing(),
        vec![
            ("N:/photos/IMG.jpg".into(), "image".into()),
            ("N:/photos/IMG.xmp".into(), "edits".into()),
            ("N:/photos/renamed.jpg".into(), "other".into())
        ]
    );
    let undo = &s.undo.last().unwrap().op;
    let moves = s.file_moves(undo);
    assert_eq!(moves.len(), 1);
    assert_eq!(Path::new(&moves[0].1), Path::new("N:/photos/other.jpg"));
    move_all(&fs, &moves).unwrap();
    s.catalog.apply(undo.clone()).unwrap();
    assert_eq!(fs.listing(), before);
}

/// Issue #95: a case-only rename is a real change on a case-insensitive volume and never
/// replaces a different file that differs only by case on a case-sensitive one.
#[test]
fn case_only_renames_never_replace_another_file() {
    // case-sensitive: IMG_1.JPG and img_1.JPG are two photos
    let fs = FakeFs::new(false, &[("/p/IMG_1.JPG", "first"), ("/p/img_1.JPG", "second"), ("/p/IMG_1.xmp", "sc1"), ("/p/img_1.xmp", "sc2")]);
    assert!(move_file_with(&fs, "/p/IMG_1.JPG", "/p/img_1.JPG").unwrap_err().message.contains("already exists"));
    assert_eq!(fs.listing().len(), 4);
    assert!(fs.listing().contains(&("/p/img_1.JPG".into(), "second".into())));
    // the planner picks a free name instead
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/IMG_1.JPG")) }).unwrap();
    let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "img_1", 1);
    assert_eq!(plans[0].to, "img_1-1.JPG");
    move_file_with(&fs, "/p/IMG_1.JPG", plans[0].to_path.as_deref().unwrap()).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/img_1-1.JPG".into(), "first".into()),
            ("/p/img_1-1.xmp".into(), "sc1".into()),
            ("/p/img_1.JPG".into(), "second".into()),
            ("/p/img_1.xmp".into(), "sc2".into())
        ]
    );
    // case-sensitive, target free: a plain rename
    let fs = FakeFs::new(false, &[("/p/IMG_2.JPG", "x")]);
    move_file_with(&fs, "/p/IMG_2.JPG", "/p/img_2.JPG").unwrap();
    assert_eq!(fs.listing(), vec![("/p/img_2.JPG".into(), "x".into())]);

    // case-insensitive: the "existing" target is the photo itself → renamed in one step
    let fs = FakeFs::new(true, &[("/p/IMG_1.JPG", "first"), ("/p/IMG_1.xmp", "sc1")]);
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/IMG_1.JPG")) }).unwrap();
    let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "img_1", 1);
    assert_eq!(plans[0].to, "img_1.JPG", "not a collision with itself");
    move_file_with(&fs, "/p/IMG_1.JPG", "/p/img_1.JPG").unwrap();
    assert_eq!(fs.listing(), vec![("/p/img_1.JPG".into(), "first".into()), ("/p/img_1.xmp".into(), "sc1".into())]);
    // case-insensitive, another file under another name: still a collision
    let fs = FakeFs::new(true, &[("/p/A.JPG", "a"), ("/p/b.JPG", "b")]);
    assert!(move_file_with(&fs, "/p/A.JPG", "/p/B.JPG").is_err());
}

/// On a case-insensitive volume (Windows, macOS) `a.XMP` answers for `a.xmp`: a renamed
/// photo's sidecars keep the spelling they have on disk, and a failure on the real spelling
/// is the one reported and queued.
#[test]
fn case_insensitive_renames_keep_each_sidecars_spelling() {
    let fs = FakeFs::new(true, &[("/p/a.jpg", "A"), ("/p/a.xmp", "stem"), ("/p/a.jpg.XMP", "full"), ("/p/b.jpg", "B"), ("/p/b.Xmp", "mixed")]);
    move_file_with(&fs, "/p/a.jpg", "/p/c.jpg").unwrap();
    move_file_with(&fs, "/p/b.jpg", "/p/d.jpg").unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/c.jpg".into(), "A".into()),
            ("/p/c.jpg.XMP".into(), "full".into()),
            ("/p/c.xmp".into(), "stem".into()),
            ("/p/d.Xmp".into(), "mixed".into()),
            ("/p/d.jpg".into(), "B".into()),
        ]
    );
    // the move of the sidecar's real spelling is the one attempted (and here fails): the photo
    // goes back and nothing changed
    let before = fs.listing();
    *fs.fail.borrow_mut() = vec!["/p/c.xmp".into()];
    let e = move_file_with(&fs, "/p/c.jpg", "/p/a.jpg").unwrap_err();
    assert!(e.message.replace('\\', "/").contains("rename /p/c.xmp: injected failure"), "{e}");
    assert!(!e.moved && e.pending_sidecars.is_empty());
    assert_eq!(fs.listing(), before);
}

/// Issue #105: a rollback that fails is reported, and the library follows the files that kept
/// their new names (an undoable partial rename), so nothing goes missing.
#[test]
fn failed_rollbacks_are_reported_and_followed() {
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/a.xmp", "As"), ("/p/b.jpg", "B"), ("/p/c.jpg", "C")]);
    let mut s = Session::new();
    for (i, f) in ["/p/a.jpg", "/p/b.jpg", "/p/c.jpg"].iter().enumerate() {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(i as u64 + 1, f)) }).unwrap();
    }
    let ids = [PhotoId(1), PhotoId(2), PhotoId(3)];
    let plans = s.plan_rename_with(&fs, &ids, "Trip-{seq}", 1);
    // c can't be renamed (the share went away), and neither can Trip-1 be moved back
    fs.fail.borrow_mut().extend(["c.jpg".to_string(), "Trip-1".to_string()]);
    let err = s.apply_rename_with(&fs, &plans).unwrap_err().to_string().replace('\\', "/");
    assert!(err.contains("rename /p/c.jpg"), "{err}");
    assert!(err.contains("/p/Trip-1.jpg could not be moved back"), "{err}");
    assert!(err.contains("/p/a.jpg → /p/Trip-1.jpg"), "lists what stayed renamed: {err}");
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/Trip-1.jpg".into(), "A".into()),
            ("/p/Trip-1.xmp".into(), "As".into()),
            ("/p/b.jpg".into(), "B".into()),
            ("/p/c.jpg".into(), "C".into())
        ]
    );
    // the catalog matches the disk
    let path = |s: &Session, id: u64| match &s.catalog.photo(PhotoId(id)).unwrap().source {
        Source::File { path } => path.replace('\\', "/"),
        Source::Demo { .. } => String::new(),
    };
    assert_eq!(path(&s, 1), "/p/Trip-1.jpg");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().file_name, "Trip-1.jpg");
    assert_eq!((path(&s, 2), path(&s, 3)), ("/p/b.jpg".into(), "/p/c.jpg".into()));
    assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Rename 1 Photo (partly)"));

    // a sidecar that won't move, and a file that won't go back: the file keeps its new name
    // with the sidecars that did move, and says so
    let fs = FakeFs::new(false, &[("/p/d.jpg", "D"), ("/p/d.xmp", "Ds"), ("/p/d.jpg.xmp", "Df")]);
    fs.fail.borrow_mut().extend(["d.jpg.xmp".to_string(), "/p/e.jpg".to_string()]);
    let e = move_file_with(&fs, "/p/d.jpg", "/p/e.jpg").unwrap_err();
    assert!(e.moved, "{e}");
    assert!(e.message.replace('\\', "/").contains("it is now /p/e.jpg with its sidecar /p/e.xmp"), "{e}");
    assert_eq!(fs.listing(), vec![("/p/d.jpg.xmp".into(), "Df".into()), ("/p/e.jpg".into(), "D".into()), ("/p/e.xmp".into(), "Ds".into())]);
    // … and when the file does go back, its sidecars follow it
    let fs = FakeFs::new(false, &[("/p/d.jpg", "D"), ("/p/d.xmp", "Ds"), ("/p/d.jpg.xmp", "Df")]);
    fs.fail.borrow_mut().push("d.jpg.xmp".to_string());
    let e = move_file_with(&fs, "/p/d.jpg", "/p/e.jpg").unwrap_err();
    assert!(!e.moved);
    assert_eq!(fs.listing().len(), 3);
    assert!(fs.listing().iter().all(|(p, _)| p.starts_with("/p/d.")));
}

#[test]
fn pending_sidecars_preserve_shared_copies_and_do_not_repeat_case_aliases() {
    // These are synthetic volume semantics; no host driver or OS runtime is involved.
    for ci in [false, true] {
        let fs = FakeFs::new(ci, &[("/p/a.CR3", "Raw"), ("/p/a.JPG", "Jpeg"), ("/p/a.XMP", "Shared edits"), ("/p/a.CR3.XMP", "Raw edits")]);
        fs.fail.borrow_mut().extend(["/p/a.XMP".into(), "/p/b.CR3".into()]);
        let mut error = move_file_with(&fs, "/p/a.CR3", "/p/b.CR3").unwrap_err();
        assert!(error.moved);
        assert_eq!(error.pending_sidecars.len(), 2);
        assert!(error.pending_sidecars[0].copied);
        assert!(!error.pending_sidecars[1].copied);
        fs.fail.borrow_mut().clear();
        retry_sidecars(&fs, &mut error.pending_sidecars, &mut Vec::new()).unwrap();
        assert!(error.pending_sidecars.is_empty());
        assert_eq!(
            fs.listing(),
            vec![
                ("/p/a.JPG".into(), "Jpeg".into()),
                ("/p/a.XMP".into(), "Shared edits".into()),
                ("/p/b.CR3".into(), "Raw".into()),
                ("/p/b.CR3.XMP".into(), "Raw edits".into()),
                ("/p/b.XMP".into(), "Shared edits".into()),
            ]
        );
    }
}

/// Issue #92 (comment): renaming one of `IMG_1.CR3` + `IMG_1.JPG` copies their shared
/// `IMG_1.xmp` instead of taking it away from the other; the last one renamed takes it.
#[test]
fn shared_stem_sidecar_is_copied_not_taken() {
    let fs = FakeFs::new(false, &[("/p/IMG_1.CR3", "raw"), ("/p/IMG_1.JPG", "jpg"), ("/p/IMG_1.xmp", "shared"), ("/p/IMG_1.CR3.xmp", "own")]);
    move_file_with(&fs, "/p/IMG_1.CR3", "/p/Trip_1.CR3").unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/IMG_1.JPG".into(), "jpg".into()),
            ("/p/IMG_1.xmp".into(), "shared".into()),
            ("/p/Trip_1.CR3".into(), "raw".into()),
            ("/p/Trip_1.CR3.xmp".into(), "own".into()),
            ("/p/Trip_1.xmp".into(), "shared".into()),
        ]
    );
    // the JPEG is the last one using it: it moves
    move_file_with(&fs, "/p/IMG_1.JPG", "/p/Trip_2.JPG").unwrap();
    assert!(fs.listing().contains(&("/p/Trip_2.xmp".into(), "shared".into())));
    assert!(!fs.exists(Path::new("/p/IMG_1.xmp")));
    // a failure after the copy removes the copy and keeps the original
    let fs = FakeFs::new(false, &[("/p/A.CR3", "raw"), ("/p/A.JPG", "jpg"), ("/p/A.xmp", "shared"), ("/p/A.CR3.xmp", "own")]);
    fs.fail.borrow_mut().push("A.CR3.xmp".into());
    assert!(move_file_with(&fs, "/p/A.CR3", "/p/B.CR3").is_err());
    assert_eq!(fs.listing().len(), 4);
    assert!(fs.listing().contains(&("/p/A.xmp".into(), "shared".into())) && !fs.exists(Path::new("/p/B.xmp")));
}

/// Issue #4713 on the file-system level: a stem sidecar the library gives the moving file stays
/// its own through a failure and a retry (moved, never copied beside the file of the same stem
/// left behind), and a stem sidecar the other file owns is neither moved nor tracked.
#[test]
fn shared_stem_owner_moves_its_sidecar_even_on_retry() {
    let files = [("/p/a.jpg", "Jpeg"), ("/p/a.tif", "Tiff"), ("/p/a.xmp", "Jpeg edits"), ("/p/a.tif.xmp", "Tiff edits")];
    let fs = FakeFs::new(false, &files);
    // the stem sidecar fails, and so does moving the photo back: the sidecar is left to a retry
    fs.fail.borrow_mut().extend(["/p/a.xmp".into(), "/p/b.jpg".into()]);
    let mut error = move_file_shared(&fs, "/p/a.jpg", "/p/b.jpg", StemShare::Owner).unwrap_err();
    assert!(error.moved);
    assert_eq!(error.pending_sidecars.len(), 1);
    assert!(!error.pending_sidecars[0].copied);
    fs.fail.borrow_mut().clear();
    retry_sidecars(&fs, &mut error.pending_sidecars, &mut Vec::new()).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.tif".into(), "Tiff".into()),
            ("/p/a.tif.xmp".into(), "Tiff edits".into()),
            ("/p/b.jpg".into(), "Jpeg".into()),
            ("/p/b.xmp".into(), "Jpeg edits".into()),
        ]
    );
    let fs = FakeFs::new(false, &files);
    move_file_shared(&fs, "/p/a.tif", "/p/b.tif", StemShare::Sibling).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.jpg".into(), "Jpeg".into()),
            ("/p/a.xmp".into(), "Jpeg edits".into()),
            ("/p/b.tif".into(), "Tiff".into()),
            ("/p/b.tif.xmp".into(), "Tiff edits".into()),
        ]
    );
}

/// Every file under `root` with its contents, by path relative to `root`.
fn files_under(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((rel, String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned()));
            }
        }
    }
    out.sort();
    out
}

/// Issue #4713: of two catalogued files sharing a stem, the stem sidecar (`IMG_1.xmp`) goes only
/// with the file that owns it (a raw first, then the file name). Renaming or moving the other file
/// takes only its own `<file>.xmp` and no copy of the owner's packet; renaming the owner takes the
/// stem sidecar along instead of leaving a copy for the other file to read. Undo and redo too.
#[test]
fn shared_stem_sidecar_follows_only_its_owner() {
    let f = |a: &str, b: &str| (a.to_string(), b.to_string());
    // (owner, other, owner is a raw): in the raw pair the owner is not the first by file name
    for (owner, other, raw) in [("IMG_1.jpg", "IMG_1.tif", false), ("IMG_1.NEF", "IMG_1.JPG", true)] {
        let (owner_ext, other_ext) = (owner.rsplit_once('.').unwrap().1, other.rsplit_once('.').unwrap().1);
        for case in ["rename other", "rename owner", "rename both", "move other", "move owner"] {
            let root = crate::tests_xmp::temp_dir("shared-stem-owner");
            let (src, dst) = (root.join("src"), root.join("dst"));
            std::fs::create_dir_all(&src).unwrap();
            std::fs::create_dir_all(&dst).unwrap();
            std::fs::write(src.join(owner), b"owner photo").unwrap();
            std::fs::write(src.join(other), b"other photo").unwrap();
            std::fs::write(src.join("IMG_1.xmp"), b"owner edits").unwrap();
            std::fs::write(src.join(format!("{other}.xmp")), b"other edits").unwrap();
            let mut s = Session::new();
            let mut owner_photo = file_photo(1, &src.join(owner).to_string_lossy());
            if raw {
                owner_photo.kind = lightcraft_catalog::MediaKind::Raw;
            }
            s.catalog.apply(Op::AddPhoto { photo: Box::new(owner_photo) }).unwrap();
            s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, &src.join(other).to_string_lossy())) }).unwrap();
            // the sidecars as Save Metadata to File names them: the stem one is the owner's
            assert_eq!(s.sidecar_naming(PhotoId(1)), SidecarNaming::Stem);
            assert_eq!(s.sidecar_naming(PhotoId(2)), SidecarNaming::Full);
            let before = files_under(&root);
            let (id, command, params) = match case {
                "rename other" => (2, "photo.rename", serde_json::json!({"ids": [2], "template": "Keeper"})),
                "rename owner" => (1, "photo.rename", serde_json::json!({"ids": [1], "template": "Keeper"})),
                "rename both" => (1, "photo.rename", serde_json::json!({"ids": [1, 2], "template": "Keeper"})),
                "move other" => (2, "photo.moveToFolder", serde_json::json!({"ids": [2], "folder": dst})),
                _ => (1, "photo.moveToFolder", serde_json::json!({"ids": [1], "folder": dst})),
            };
            let mut after = match case {
                "rename other" => vec![
                    f(&format!("src/{owner}"), "owner photo"),
                    f("src/IMG_1.xmp", "owner edits"),
                    f(&format!("src/Keeper.{other_ext}"), "other photo"),
                    f(&format!("src/Keeper.{other_ext}.xmp"), "other edits"),
                ],
                "rename owner" => vec![
                    f(&format!("src/{other}"), "other photo"),
                    f(&format!("src/{other}.xmp"), "other edits"),
                    f(&format!("src/Keeper.{owner_ext}"), "owner photo"),
                    f("src/Keeper.xmp", "owner edits"),
                ],
                "rename both" => vec![
                    f(&format!("src/Keeper.{other_ext}"), "other photo"),
                    f(&format!("src/Keeper.{other_ext}.xmp"), "other edits"),
                    f(&format!("src/Keeper.{owner_ext}"), "owner photo"),
                    f("src/Keeper.xmp", "owner edits"),
                ],
                "move other" => vec![
                    f(&format!("dst/{other}"), "other photo"),
                    f(&format!("dst/{other}.xmp"), "other edits"),
                    f(&format!("src/{owner}"), "owner photo"),
                    f("src/IMG_1.xmp", "owner edits"),
                ],
                _ => vec![
                    f(&format!("dst/{owner}"), "owner photo"),
                    f("dst/IMG_1.xmp", "owner edits"),
                    f(&format!("src/{other}"), "other photo"),
                    f(&format!("src/{other}.xmp"), "other edits"),
                ],
            };
            after.sort();
            s.execute("library.select", &serde_json::json!({"ids": params["ids"], "active": id})).unwrap();
            s.execute(command, &params).unwrap();
            assert_eq!(files_under(&root), after, "{case} of {owner} + {other}");
            s.execute("edit.undo", &serde_json::json!({})).unwrap();
            assert_eq!(files_under(&root), before, "undo {case} of {owner} + {other}");
            s.execute("edit.redo", &serde_json::json!({})).unwrap();
            assert_eq!(files_under(&root), after, "redo {case} of {owner} + {other}");
            std::fs::remove_dir_all(&root).unwrap();
        }
    }
}

/// Issue #4713: undo and redo move a stem sidecar as the rename did, even when the library ranks
/// the new name's stem differently. `a.jpg` owns `a.xmp` beside `a.tif` and is renamed to `b.jpg`
/// beside the raw `b.dng`, which would own `b.xmp`: the packet goes to `b.jpg.xmp`, and undo takes it back to `a.xmp`.
#[test]
fn undo_moves_the_stem_sidecar_as_the_rename_did() {
    let root = crate::tests_xmp::temp_dir("stem-share-undo");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "jpeg edits"), ("a.tif.xmp", "tiff edits"), ("b.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, &root.join("a.tif").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(3, &root.join("b.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    let after = files_under(&root);
    // the stem sidecar of b is the raw's to own: the JPEG's packet goes under the JPEG's own name
    assert!(after.contains(&("b.jpg.xmp".to_string(), "jpeg edits".to_string())), "{after:?}");
    assert!(!after.iter().any(|(name, _)| name == "a.xmp" || name == "b.xmp"), "{after:?}");
    for _ in 0..2 {
        s.execute("edit.undo", &serde_json::json!({})).unwrap();
        assert_eq!(files_under(&root), before);
        s.execute("edit.redo", &serde_json::json!({})).unwrap();
        assert_eq!(files_under(&root), after);
    }
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713 and #92: a photo alone with its stem in the library, renamed beside a raw of the new name while an
/// uncatalogued file on disk (`a.tif`) still reads the stem sidecar, copies the packet under its own name instead
/// of taking `a.xmp` away from that file.
#[test]
fn a_lone_photo_renamed_beside_a_raw_leaves_the_stem_sidecar_to_an_uncatalogued_file() {
    let root = crate::tests_xmp::temp_dir("stem-share-lone-disk-sibling");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "shared edits"), ("b.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(2, &root.join("b.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    let after = files_under(&root);
    assert!(after.contains(&("b.jpg.xmp".to_string(), "shared edits".to_string())), "{after:?}");
    assert!(after.contains(&("a.xmp".to_string(), "shared edits".to_string())), "a.tif keeps its sidecar: {after:?}");
    std::fs::remove_dir_all(&root).unwrap();
}

/// A catalogued `a.jpg` and `b.dng`, an uncatalogued `a.tif` and the stem sidecar `a.xmp` they share, renamed `a.jpg` → `b.jpg`.
fn lone_photo_renamed_beside_a_raw(name: &str) -> (PathBuf, Session) {
    let root = crate::tests_xmp::temp_dir(name);
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "shared edits"), ("b.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(2, &root.join("b.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    (root, s)
}

/// Undoing a rename that copied the stem sidecar takes the copy away again, leaves the stem sidecar to the file that
/// still reads it, and a redo copies afresh.
#[test]
fn undoing_a_copied_stem_sidecar_removes_the_copy() {
    let (root, mut s) = lone_photo_renamed_beside_a_raw("stem-share-lone-undo-copy");
    assert!(root.join("b.jpg.xmp").is_file());
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(root.join("a.jpg").is_file() && !root.join("b.jpg").exists());
    assert!(!root.join("b.jpg.xmp").exists(), "the copy is gone: {:?}", files_under(&root));
    assert_eq!(std::fs::read_to_string(root.join("a.xmp")).unwrap(), "shared edits");
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert!(root.join("b.jpg.xmp").is_file() && root.join("a.xmp").is_file());
    std::fs::remove_dir_all(&root).unwrap();
}

/// A copy that was written to after the rename holds the photo's own edits: undo keeps it, and the stem sidecar.
#[test]
fn undoing_a_copied_stem_sidecar_keeps_a_changed_copy() {
    let (root, mut s) = lone_photo_renamed_beside_a_raw("stem-share-lone-undo-changed");
    std::fs::write(root.join("b.jpg.xmp"), "newer edits").unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(root.join("a.jpg").is_file());
    assert_eq!(std::fs::read_to_string(root.join("b.jpg.xmp")).unwrap(), "newer edits");
    assert_eq!(std::fs::read_to_string(root.join("a.xmp")).unwrap(), "shared edits");
    std::fs::remove_dir_all(&root).unwrap();
}

/// A batch that fails after the copy rolls it back too: no copy is left at the destination.
#[test]
fn a_failed_batch_rolls_back_a_copied_stem_sidecar() {
    let root = crate::tests_xmp::temp_dir("stem-share-lone-rollback-copy");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "shared edits"), ("b.dng", "raw"), ("x.jpg", "x"), ("c.jpg", "taken")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let path = |n: &str| root.join(n).to_string_lossy().into_owned();
    let moves = [(path("a.jpg"), path("b.jpg")), (path("x.jpg"), path("c.jpg"))];
    let shares = StemShares::from([(share_key(&moves[0].0, &moves[0].1), StemShare::DemotedAlone)]);
    let before = files_under(&root);
    assert!(move_all_shared(&RealFs, &moves, &shares).is_err());
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: a packet that went under its photo's own name when the photo was renamed beside a raw stays with
/// the photo when it is renamed again (`a.jpg` → `b.jpg` beside `b.dng` → `c.jpg`), and undo takes it back step by step.
#[test]
fn a_demoted_packet_stays_with_its_photo_on_the_next_rename() {
    let root = crate::tests_xmp::temp_dir("stem-share-demoted-twice");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "jpeg edits"), ("a.tif.xmp", "tiff edits"), ("b.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, &root.join("a.tif").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(3, &root.join("b.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    let middle = files_under(&root);
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "c"})).unwrap();
    let after = files_under(&root);
    assert!(after.iter().any(|(_, bytes)| bytes == "jpeg edits"), "the JPEG's packet is still beside it: {after:?}");
    assert!(
        after.iter().filter(|(name, _)| name.starts_with("c.")).any(|(_, bytes)| bytes == "jpeg edits"),
        "the packet moved with the photo to c: {after:?}"
    );
    assert!(!after.iter().any(|(name, _)| name.starts_with("b.") && name != "b.dng"), "nothing of the JPEG's is left at b: {after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), middle);
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), middle);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: a photo alone with its stem, renamed beside a raw of the new name, gets its stem
/// sidecar back on undo, although the library now ranks it below that raw.
#[test]
fn undo_returns_a_lone_photos_stem_sidecar_from_beside_a_raw() {
    let root = crate::tests_xmp::temp_dir("stem-share-undo-alone");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.xmp", "jpeg edits"), ("b.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(2, &root.join("b.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("b.jpg.xmp")).unwrap(), "jpeg edits");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(root.join("a.jpg").is_file());
    assert_eq!(std::fs::read_to_string(root.join("a.xmp")).unwrap(), "jpeg edits");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: two renames of one photo merged into one undo step move it once, from its last
/// name to its first; that move treats the stem sidecar as the first rename did, also when a raw
/// of the last name now ranks above it.
#[test]
fn a_merged_undo_step_moves_the_stem_sidecar_as_the_first_rename_did() {
    let root = crate::tests_xmp::temp_dir("stem-share-merged");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "jpeg edits"), ("a.tif.xmp", "tiff edits"), ("c.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, &root.join("a.tif").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(3, &root.join("c.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "c"})).unwrap();
    s.merge_undo(2, "Rename Photo");
    let after = files_under(&root);
    assert!(after.contains(&("c.jpg.xmp".to_string(), "jpeg edits".to_string())), "{after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), after);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: in a merged undo step, each photo's single move takes the decision of its own
/// first rename, also when another photo's rename in the merged steps used the same two paths.
#[test]
fn a_merged_undo_step_takes_each_photos_own_first_decision() {
    let root = crate::tests_xmp::temp_dir("stem-share-merged-two-photos");
    for (name, bytes) in
        [("a.jpg", "a jpeg"), ("a.tif", "tiff"), ("a.xmp", "a edits"), ("a.tif.xmp", "tiff edits"), ("b.jpg", "b jpeg"), ("b.dng", "raw")]
    {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    for (id, name) in [(1, "a.jpg"), (2, "a.tif"), (3, "b.jpg"), (4, "b.dng")] {
        let mut p = file_photo(id, &root.join(name).to_string_lossy());
        if name.ends_with(".dng") {
            p.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let before = files_under(&root);
    // photo 1: a.jpg → c.jpg (owner of a.xmp); photo 3: b.jpg → a.jpg (b.dng owns b's stem);
    // photo 3: a.jpg → e.jpg; photo 1: c.jpg → b.jpg (alone)
    for (id, template) in [(1, "c"), (3, "a"), (3, "e"), (1, "b")] {
        s.execute("library.select", &serde_json::json!({"ids": [id], "active": id})).unwrap();
        s.execute("photo.rename", &serde_json::json!({"ids": [id], "template": template})).unwrap();
    }
    s.merge_undo(4, "Rename Photos");
    assert!(files_under(&root).contains(&("b.jpg.xmp".to_string(), "a edits".to_string())));
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: a merged undo step merged again (three renames of one photo) still moves the
/// stem sidecar as the first rename did.
#[test]
fn a_twice_merged_undo_step_moves_the_stem_sidecar_as_the_first_rename_did() {
    let root = crate::tests_xmp::temp_dir("stem-share-merged-twice");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "jpeg edits"), ("a.tif.xmp", "tiff edits"), ("d.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    for (id, name) in [(1, "a.jpg"), (2, "a.tif"), (3, "d.dng")] {
        let mut p = file_photo(id, &root.join(name).to_string_lossy());
        if name.ends_with(".dng") {
            p.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    for template in ["b", "c"] {
        s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": template})).unwrap();
    }
    s.merge_undo(2, "Rename Photo");
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "d"})).unwrap();
    s.merge_undo(2, "Rename Photo");
    assert!(files_under(&root).contains(&("d.jpg.xmp".to_string(), "jpeg edits".to_string())));
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: a merged step that brought the photo back where it was (a → b → a) decided
/// nothing; merged again with a real move, the real move's decision is the one undo uses.
#[test]
fn a_round_trip_merged_step_does_not_hide_the_later_decision() {
    let root = crate::tests_xmp::temp_dir("stem-share-merged-round-trip");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "jpeg edits"), ("a.tif.xmp", "tiff edits"), ("c.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    for (id, name) in [(1, "a.jpg"), (2, "a.tif"), (3, "c.dng")] {
        let mut p = file_photo(id, &root.join(name).to_string_lossy());
        if name.ends_with(".dng") {
            p.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    for template in ["b", "a"] {
        s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": template})).unwrap();
    }
    s.merge_undo(2, "Rename Photo");
    assert_eq!(files_under(&root), before);
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "c"})).unwrap();
    s.merge_undo(2, "Rename Photo");
    // (c.dng owns the stem sidecar of c: the packet goes under the JPEG's own name)
    assert!(files_under(&root).contains(&("c.jpg.xmp".to_string(), "jpeg edits".to_string())));
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: two renames merged into one undo step, the first an owner's plain move and the
/// second a demotion beside a raw, undo as the demotion did: the raw's own `c.xmp` stays.
#[test]
fn a_merged_undo_step_keeps_a_later_demotion() {
    let root = crate::tests_xmp::temp_dir("stem-share-merged-demotion");
    for (name, bytes) in
        [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("b.tif", "tiff b"), ("a.xmp", "jpeg edits"), ("c.dng", "raw"), ("c.xmp", "raw edits")]
    {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    for (id, name) in [(1, "a.jpg"), (2, "a.tif"), (3, "b.tif"), (4, "c.dng")] {
        let mut p = file_photo(id, &root.join(name).to_string_lossy());
        if name.ends_with(".dng") {
            p.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    for template in ["b", "c"] {
        s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": template})).unwrap();
    }
    s.merge_undo(2, "Rename Photo");
    let after = files_under(&root);
    assert!(after.contains(&("c.jpg.xmp".to_string(), "jpeg edits".to_string())), "{after:?}");
    assert!(after.contains(&("c.xmp".to_string(), "raw edits".to_string())), "{after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), after);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: a demoted file that has a stem sidecar and its own `<file>.xmp` would send both to one name:
/// the move is refused, and nothing is moved or reported as done.
#[test]
fn a_demotion_with_two_packets_is_refused_before_anything_moves() {
    let fs = FakeFs::new(false, &[("/p/a.jpg", "Jpeg"), ("/p/a.tif", "Tiff"), ("/p/a.xmp", "stem packet"), ("/p/a.jpg.xmp", "own packet")]);
    let before = fs.listing();
    let error = move_file_shared(&fs, "/p/a.jpg", "/p/b.jpg", StemShare::Demoted).unwrap_err();
    assert!(!error.moved && error.pending_sidecars.is_empty());
    assert_eq!(fs.listing(), before);
}

/// Issue #4713: an extensionless file demoted to an extensionless name would put its packet at `b.xmp`, the stem
/// sidecar of the file that owns that stem: refused before anything moves.
#[test]
fn a_demotion_to_an_extensionless_name_is_refused() {
    let fs = FakeFs::new(false, &[("/p/a", "Image"), ("/p/a.xmp", "packet"), ("/p/b.dng", "Raw")]);
    let before = fs.listing();
    let error = move_file_shared(&fs, "/p/a", "/p/b", StemShare::Demoted).unwrap_err();
    assert!(!error.moved && error.pending_sidecars.is_empty());
    assert_eq!(fs.listing(), before);
}

/// Issue #4713: an extensionless file's own sidecar path is its stem sidecar path, so a sibling move (the file does
/// not own the stem packet) leaves `a.xmp` where it is instead of taking the owner's packet along.
#[test]
fn a_sibling_move_of_an_extensionless_file_leaves_the_stem_packet() {
    let fs = FakeFs::new(false, &[("/p/a", "Image"), ("/p/a.xmp", "owner's packet"), ("/p/a.dng", "Raw")]);
    move_file_shared(&fs, "/p/a", "/p/b", StemShare::Sibling).unwrap();
    let after = fs.listing();
    assert!(after.iter().any(|(path, _)| path == "/p/a.xmp"), "{after:?}");
    assert!(after.iter().all(|(path, _)| !path.starts_with("/p/b.")), "{after:?}");
}

/// Issue #4713: a merged chain (a → t, b → a, t → b) can decide both a → b and b → a; each keeps its own share.
#[test]
fn overlaying_both_directions_of_a_move_keeps_both_decisions() {
    let decided: StemShares = [(share_key("/p/a", "/p/b"), StemShare::Owner), (share_key("/p/b", "/p/a"), StemShare::Sibling)].into();
    let mut shares = StemShares::new();
    overlay_shares(&mut shares, &decided);
    assert_eq!(share_of(&shares, "/p/a", "/p/b"), Some(StemShare::Owner));
    assert_eq!(share_of(&shares, "/p/b", "/p/a"), Some(StemShare::Sibling));
}

/// Issue #4713: on a case-insensitive volume one packet answers to `a.XMP` and `a.xmp`; that is one packet, not
/// two colliding ones, and it goes along once.
#[test]
fn a_demotion_with_one_packet_in_two_spellings_goes_ahead() {
    let fs = FakeFs::new(true, &[("/p/a", "Image"), ("/p/a.XMP", "packet")]);
    move_file_shared(&fs, "/p/a", "/p/b.jpg", StemShare::Demoted).unwrap();
    let after = fs.listing();
    assert!(after.iter().all(|(path, _)| !path.starts_with("/p/a.")), "{after:?}");
    assert_eq!(after.iter().filter(|(_, content)| content == "packet").count(), 1, "{after:?}");
}

/// Issue #4713: a lone file (no catalogued file of its stem) with a stem packet, renamed beside a raw that owns
/// the stem sidecar of the new name, leaves that sidecar to the raw and takes its packet under its own name.
#[test]
fn a_lone_file_with_a_stem_packet_is_demoted_beside_a_raw() {
    let root = crate::tests_xmp::temp_dir("stem-share-lone-demotion");
    for (name, bytes) in [("b.jpg", "jpeg"), ("b.xmp", "jpeg edits"), ("c.dng", "raw"), ("c.xmp", "raw edits")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    for (id, name) in [(1, "b.jpg"), (2, "c.dng")] {
        let mut p = file_photo(id, &root.join(name).to_string_lossy());
        if name.ends_with(".dng") {
            p.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "c"})).unwrap();
    let after = files_under(&root);
    assert!(after.contains(&("c.jpg.xmp".to_string(), "jpeg edits".to_string())), "{after:?}");
    assert!(after.contains(&("c.xmp".to_string(), "raw edits".to_string())), "{after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #92 with #4713: a lone library file renamed beside a raw takes its stem packet under its own name, but a
/// stem sidecar another file on disk (`a.tif`, not in the library) still shares is copied, not taken away.
#[test]
fn a_lone_file_copies_a_stem_packet_a_disk_sibling_shares_when_demoted() {
    let root = crate::tests_xmp::temp_dir("stem-share-lone-copy");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.xmp", "shared edits"), ("b.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(2, &root.join("b.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    let after = files_under(&root);
    assert!(after.contains(&("a.xmp".to_string(), "shared edits".to_string())), "the disk sibling keeps its sidecar: {after:?}");
    assert!(after.contains(&("b.jpg.xmp".to_string(), "shared edits".to_string())), "{after:?}");
    assert!(!after.iter().any(|(name, _)| name == "b.xmp"), "the raw's stem sidecar is not written: {after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(root.join("a.jpg").is_file());
    assert!(!root.join("b.jpg").exists());
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: two renames merged into one undo step, the first an owner's move of its own packet and the
/// second beside a raw whose stem sidecar it cannot take (nothing to demote), undo as the steps did: the
/// raw keeps its `c.xmp` and the JPEG gets its own packet back.
#[test]
fn a_merged_undo_step_keeps_a_later_sibling_step() {
    let root = crate::tests_xmp::temp_dir("stem-share-merged-sibling");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.jpg.xmp", "jpeg edits"), ("c.dng", "raw"), ("c.xmp", "raw edits")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    for (id, name) in [(1, "a.jpg"), (2, "a.tif"), (3, "c.dng")] {
        let mut p = file_photo(id, &root.join(name).to_string_lossy());
        if name.ends_with(".dng") {
            p.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    for template in ["b", "c"] {
        s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": template})).unwrap();
    }
    s.merge_undo(2, "Rename Photo");
    let after = files_under(&root);
    assert!(after.contains(&("c.xmp".to_string(), "raw edits".to_string())), "{after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: undo of a demotion puts back only a packet the rename took from the stem name: a photo whose
/// only packet is its own `<file>.xmp` keeps it under that name through rename and undo, and no `a.xmp`
/// appears for the other file of the stem to read.
#[test]
fn undo_leaves_an_own_packet_under_its_own_name() {
    let root = crate::tests_xmp::temp_dir("stem-share-own-packet");
    for (name, bytes) in [("a.jpg", "jpeg"), ("a.tif", "tiff"), ("a.jpg.xmp", "jpeg edits"), ("b.dng", "raw")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &root.join("a.jpg").to_string_lossy())) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, &root.join("a.tif").to_string_lossy())) }).unwrap();
    let mut raw = file_photo(3, &root.join("b.dng").to_string_lossy());
    raw.kind = lightcraft_catalog::MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap();
    let after = files_under(&root);
    assert!(after.contains(&("b.jpg.xmp".to_string(), "jpeg edits".to_string())), "{after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), after);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: each move of a batch keeps its own stem share, also when its destination is the
/// source of another move (`a.jpg` → `c.jpg`, then `b.jpg` → `a.jpg`).
#[test]
fn a_move_into_another_moves_source_keeps_its_own_stem_share() {
    let fs = FakeFs::new(
        false,
        &[("/p/a.jpg", "A"), ("/p/a.tif", "T"), ("/p/a.xmp", "A edits"), ("/p/b.jpg", "B"), ("/p/b.dng", "R"), ("/p/b.xmp", "R edits")],
    );
    let moves = vec![("/p/a.jpg".to_string(), "/p/c.jpg".to_string()), ("/p/b.jpg".to_string(), "/p/a.jpg".to_string())];
    let shares: StemShares = [(share_key("/p/a.jpg", "/p/c.jpg"), StemShare::Owner), (share_key("/p/b.jpg", "/p/a.jpg"), StemShare::Sibling)].into();
    move_all_shared(&fs, &moves, &shares).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.jpg".into(), "B".into()),
            ("/p/a.tif".into(), "T".into()),
            ("/p/b.dng".into(), "R".into()),
            ("/p/b.xmp".into(), "R edits".into()),
            ("/p/c.jpg".into(), "A".into()),
            ("/p/c.xmp".into(), "A edits".into()),
        ]
    );
}

/// The disk, except that renames from the paths in `renames` and removals of the paths in `removes` fail.
struct Refuse {
    renames: Vec<PathBuf>,
    removes: Vec<PathBuf>,
}

impl MoveFs for Refuse {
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
        if self.renames.iter().any(|p| p == a) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "injected failure"));
        }
        RealFs.rename_no_replace(a, b)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.renames.iter().any(|p| p == a) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "injected failure"));
        }
        RealFs.respell(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        RealFs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        if self.removes.iter().any(|r| r == p) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "injected failure"));
        }
        RealFs.remove_file(p)
    }
    fn stem_sibling(&self, p: &Path) -> Option<String> {
        RealFs.stem_sibling(p)
    }
}

/// A library of generated files in a new temporary folder: each `(name, contents, catalogued as)` is written, and those
/// with a kind are added to the library in order (ids from 1).
fn generated_library(tag: &str, files: &[(&str, &str, Option<lightcraft_catalog::MediaKind>)]) -> (PathBuf, Session) {
    let root = crate::tests_xmp::temp_dir(tag);
    let mut s = Session::new();
    let mut id = 0;
    for (name, bytes, kind) in files {
        std::fs::write(root.join(name), bytes).unwrap();
        if let Some(kind) = kind {
            id += 1;
            let mut p = file_photo(id, &root.join(name).to_string_lossy());
            p.kind = *kind;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
    }
    (root, s)
}

fn rename_one(s: &mut Session, id: u64, template: &str) {
    s.execute("library.select", &serde_json::json!({"ids": [id], "active": id})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [id], "template": template})).unwrap();
}

/// `a.jpg` beside the raw `a.dng`, which owns `a.xmp`, renamed to `b` (it leaves the raw's packet), given a packet of its
/// own at `b.xmp` there, then renamed to `c` beside the raw `c.dng` (the packet goes under the JPEG's own name).
fn sibling_then_demoting_renames(tag: &str) -> (PathBuf, Session) {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        tag,
        &[("a.jpg", "jpeg", Some(Image)), ("a.dng", "raw a", Some(Raw)), ("a.xmp", "raw a edits", None), ("c.dng", "raw c", Some(Raw))],
    );
    rename_one(&mut s, 1, "b");
    std::fs::write(root.join("b.xmp"), "jpeg edits").unwrap();
    rename_one(&mut s, 1, "c");
    let after = files_under(&root);
    assert!(after.contains(&("c.jpg.xmp".to_string(), "jpeg edits".to_string())), "{after:?}");
    (root, s)
}

/// Issue #4713: a Sibling rename followed by a demoting one can't be undone by one move (the JPEG's packet went back to
/// `b.xmp`, which one move from `c.jpg` to `a.jpg` can't reach, and `a.xmp` is the raw's). Merging the two undo steps
/// keeps them apart, and undoing them ends where undoing them one by one does: the raw keeps its packet.
#[test]
fn a_merged_sibling_then_demoting_rename_undoes_as_the_separate_steps_do() {
    let (separate_root, mut separate) = sibling_then_demoting_renames("stem-merge-sibling-demoted-separate");
    for _ in 0..2 {
        separate.execute("edit.undo", &serde_json::json!({})).unwrap();
    }
    let expected = files_under(&separate_root);
    assert!(expected.contains(&("a.xmp".to_string(), "raw a edits".to_string())), "{expected:?}");
    assert!(expected.contains(&("b.xmp".to_string(), "jpeg edits".to_string())), "{expected:?}");

    let (root, mut s) = sibling_then_demoting_renames("stem-merge-sibling-demoted-merged");
    let steps = s.undo.len();
    s.merge_undo(2, "Rename Photo");
    assert_eq!(s.undo.len(), steps, "one move can't stand for the two steps");
    while !s.undo.is_empty() {
        s.execute("edit.undo", &serde_json::json!({})).unwrap();
    }
    assert_eq!(files_under(&root), expected);
    std::fs::remove_dir_all(&separate_root).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: renaming the owner of a pair's stem sidecar and then the other photo, merged into one undo step, moves
/// each photo's packet with that photo only: undo and redo end where the steps one by one do.
#[test]
fn a_merged_undo_step_of_a_pair_moves_each_packet_with_its_own_photo() {
    use lightcraft_catalog::MediaKind::Image;
    let files = [("a.jpg", "jpeg", Some(Image)), ("a.tif", "tiff", Some(Image)), ("a.xmp", "jpeg edits", None), ("a.tif.xmp", "tiff edits", None)];
    let (root, mut s) = generated_library("stem-merge-mixed-owners", &files);
    let before = files_under(&root);
    rename_one(&mut s, 1, "b");
    rename_one(&mut s, 2, "b");
    let after = files_under(&root);
    assert!(after.contains(&("b.xmp".to_string(), "jpeg edits".to_string())), "{after:?}");
    assert!(after.contains(&("b.tif.xmp".to_string(), "tiff edits".to_string())), "{after:?}");
    s.merge_undo(2, "Rename Photos");
    assert_eq!(s.undo.len(), 1);
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), after);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Undoing a rename that copied the stem sidecar, when the copy can't be removed, fails as a whole: the photo, its copy
/// and the stem sidecar stay where the rename left them, the step stays to undo, and undoing it again works.
#[test]
fn an_undo_whose_stem_copy_cannot_be_removed_is_taken_back_whole() {
    let (root, mut s) = lone_photo_renamed_beside_a_raw("stem-share-uncopy-refused");
    let renamed = files_under(&root);
    assert!(renamed.contains(&("b.jpg.xmp".to_string(), "shared edits".to_string())), "{renamed:?}");
    let refuse = Refuse { renames: Vec::new(), removes: vec![root.join("b.jpg.xmp")] };
    let error = s.undo_step_with(&refuse).unwrap_err().to_string();
    assert!(error.contains("could not be removed"), "{error}");
    assert_eq!(files_under(&root), renamed);
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: root.join("b.jpg").to_string_lossy().into_owned() });
    assert_eq!((s.undo.len(), s.redo.len()), (1, 0), "the step is still there to undo");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(root.join("a.jpg").is_file() && !root.join("b.jpg.xmp").exists());
    assert_eq!(std::fs::read_to_string(root.join("a.xmp")).unwrap(), "shared edits");
    std::fs::remove_dir_all(&root).unwrap();
}

/// The move back of a copied stem sidecar (`b.jpg` → `a.jpg`, `b.jpg.xmp` the copy of `a.xmp`) whose other sidecar fails:
/// taken back whole, the copy stays with the file; when the file can't go back either, it stays at the new name beside
/// the stem sidecar, and the copy it no longer needs goes, while the sidecar that failed is left to a retry.
#[test]
fn a_failed_move_back_of_a_copied_stem_sidecar_keeps_the_copy_only_with_its_file() {
    let files = [("/p/b.jpg", "Jpeg"), ("/p/b.jpg.xmp", "shared"), ("/p/b.jpg.XMP", "own"), ("/p/a.xmp", "shared"), ("/p/a.tif", "Tiff")];
    let fs = FakeFs::new(false, &files);
    let before = fs.listing();
    fs.fail.borrow_mut().push("/p/b.jpg.XMP".into());
    let error = move_file_shared(&fs, "/p/b.jpg", "/p/a.jpg", StemShare::UncopiedAlone).unwrap_err();
    assert!(!error.moved && error.pending_sidecars.is_empty(), "{error:?}");
    assert_eq!(fs.listing(), before);

    let fs = FakeFs::new(false, &files);
    fs.fail.borrow_mut().extend(["/p/b.jpg.XMP".into(), "/p/a.jpg".into()]);
    let error = move_file_shared(&fs, "/p/b.jpg", "/p/a.jpg", StemShare::UncopiedAlone).unwrap_err();
    assert!(error.moved, "{error:?}");
    assert_eq!(error.pending_sidecars.len(), 1, "{error:?}");
    let after = fs.listing();
    assert!(after.contains(&("/p/a.jpg".into(), "Jpeg".into())) && after.contains(&("/p/a.xmp".into(), "shared".into())), "{after:?}");
    assert!(!after.iter().any(|(path, _)| path == "/p/b.jpg.xmp"), "the copy is gone: {after:?}");
}

/// `a.jpg`, owner of `a.xmp` beside `a.tif`, renamed to `b.jpg` beside the raw `b.dng`: the packet goes to `b.jpg.xmp`, and
/// undo takes it back to `a.xmp` only by the rename's own decision (the library now has the JPEG beside the raw).
fn demoting_pair(tag: &str) -> (PathBuf, Session) {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    generated_library(
        tag,
        &[
            ("a.jpg", "jpeg", Some(Image)),
            ("a.tif", "tiff", Some(Image)),
            ("a.xmp", "jpeg edits", None),
            ("a.tif.xmp", "tiff edits", None),
            ("b.dng", "raw", Some(Raw)),
            ("x.jpg", "x", Some(Image)),
        ],
    )
}

/// Issue #4713: a rename batch whose second move fails and whose first can't be moved back leaves an undo step for what
/// stayed; that step keeps the batch's decisions, so its undo takes the demoted packet back to the stem sidecar.
#[test]
fn the_undo_step_of_a_partly_applied_rename_keeps_its_stem_decisions() {
    let (root, mut s) = demoting_pair("stem-share-partly-applied");
    let before = files_under(&root);
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    let plan =
        |id: u64, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: Some(path(from)), to_path: Some(path(to)) };
    let refuse = Refuse { renames: vec![root.join("x.jpg"), root.join("b.jpg")], removes: Vec::new() };
    assert!(s.apply_rename_with(&refuse, &[plan(1, "a.jpg", "b.jpg"), plan(4, "x.jpg", "y.jpg")]).is_err());
    let partly = files_under(&root);
    assert!(partly.contains(&("b.jpg.xmp".to_string(), "jpeg edits".to_string())), "{partly:?}");
    assert_eq!(s.undo.len(), 1, "the library follows the file that stayed");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4713: when an undo or redo fails part-way in the catalog, what is left of it (the step that finishes the
/// rollback) keeps the step's decisions, so the file it moves back takes the demoted packet back to the stem sidecar
/// although the library now has the JPEG beside the raw. (A real catalog failure that leaves a file to move is one that
/// can't be finished either, so the failure is made here.)
#[test]
fn what_is_left_of_a_partial_step_keeps_its_stem_decisions() {
    let (root, mut s) = demoting_pair("stem-share-partial-step");
    let before = files_under(&root);
    rename_one(&mut s, 1, "b");
    let mut step = s.undo.pop().unwrap();
    assert!(!step.stem_shares.is_empty());
    let error = EngineError::Catalog(CatalogError::PartlyApplied {
        cause: Box::new(CatalogError::Invalid("injected failure".into())),
        remaining: Box::new(step.op.clone()),
    });
    let rest = s.rest_of_partial_step(&mut step, &error).unwrap();
    assert_eq!(rest.stem_shares, step.stem_shares);
    s.undo.push(rest);
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Given a folder that can't be listed, two spellings of one file are one entry, unless the file has another hard
/// link: then the folder could hold both. Another file is never the same entry, however alike the two are.
#[test]
fn a_file_without_other_links_is_one_entry_in_a_folder_that_cannot_be_listed() -> std::io::Result<()> {
    let dir = crate::tests::TestDir::new("respell-unlisted");
    let (a, b) = (dir.join("IMG_1.JPG"), dir.join("img_1.jpg"));
    std::fs::write(&a, b"photo")?;
    if !b.exists() {
        lightcraft_testkit::skip!(System, "the temporary folder tells letter case apart");
        return Ok(());
    }
    let refused = || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    let alone = super::fs::two_entries(refused(), &a, &b);
    let twin = dir.join("twin.jpg");
    std::fs::write(&twin, b"photo")?;
    let modified = std::fs::metadata(&a)?.modified()?;
    std::fs::File::options().write(true).open(&twin)?.set_times(std::fs::FileTimes::new().set_modified(modified))?;
    let another = super::fs::two_entries(refused(), &a, &twin);
    std::fs::hard_link(&a, dir.join("other.jpg"))?;
    let linked = super::fs::two_entries(refused(), &a, &b);
    assert_eq!((alone, another, linked), (false, true, true));
    Ok(())
}

/// Issue #95 on the real disk, whichever kind of volume the temp folder is on.
#[test]
fn case_only_rename_on_disk() {
    let dir = std::env::temp_dir().join(format!("lc-rename-case-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (upper, lower) = (dir.join("IMG_1.JPG"), dir.join("img_1.JPG"));
    std::fs::write(&upper, b"first").unwrap();
    let case_sensitive = !lower.exists();
    let p = |q: &Path| q.to_string_lossy().to_string();
    if case_sensitive {
        std::fs::write(&lower, b"second").unwrap();
        assert!(move_file(&p(&upper), &p(&lower)).is_err());
        assert_eq!(std::fs::read(&lower).unwrap(), b"second");
        assert_eq!(std::fs::read(&upper).unwrap(), b"first");
    } else {
        move_file(&p(&upper), &p(&lower)).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(names, vec!["img_1.JPG".to_string()]);
        assert_eq!(std::fs::read(&lower).unwrap(), b"first");
    }
    // a plain rename never replaces
    std::fs::write(dir.join("other.JPG"), b"other").unwrap();
    assert!(move_file(&p(&dir.join("other.JPG")), &p(&lower)).is_err());
    assert_eq!(std::fs::read(dir.join("other.JPG")).unwrap(), b"other");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The automation help and the command descriptions list every token, with the examples
/// craft-naming computes (the token engine's own tests are in craft-naming).
#[test]
fn token_help_json_and_command_descriptions_list_every_token() {
    let json = token_help_json();
    assert_eq!(json["tokens"].as_array().unwrap().len(), TOKENS.len());
    assert_eq!(json["tokens"][0]["example"], "IMG_0042");
    // the command descriptions that list the tokens list all of them
    for id in ["photo.rename", "photo.renamePreview", "library.import"] {
        let spec = crate::cmd::command_specs().iter().find(|c| c.id == id).unwrap();
        for t in TOKENS.iter().filter(|t| !t.tag.contains(':')) {
            assert!(spec.params.contains(t.tag), "{id} does not mention {}", t.tag);
        }
    }
}

/// Each photo field reaches its token: the folder of a file source (none for a demo photo), the
/// capture time with the import time as fallback, the metadata and the rating.
#[test]
fn photo_fields_reach_their_tokens() {
    let path = std::path::Path::new("shoots").join("2026-09 Coast").join("DSC_0815.NEF");
    let mut p = Photo::new(PhotoId(1), Source::File { path: path.to_string_lossy().into() }, "DSC_0815.NEF", "NEF", 1, 1, "2026-01-01T00:00:00");
    p.captured = Some("2026-09-30T14:05:09".into());
    p.meta.camera = "Model X/2".into();
    p.meta.lens = "24-70mm F2.8".into();
    p.meta.iso = Some(400);
    p.meta.title = "Sunset: beach".into();
    p.meta.creator = "A. Person".into();
    p.rating = 4;
    assert_eq!(expand("{folder}_{num}_{date}", &p, 1), "2026-09 Coast_0815_20260930.NEF");
    assert_eq!(expand("{camera} {title}", &p, 1), "Model X-2 Sunset- beach.NEF");
    assert_eq!(expand("{rating}star-{iso}-{lens}-{creator}", &p, 1), "4star-400-24-70mm F2.8-A. Person.NEF");
    assert_eq!(expand_folder("{date:%Y}/{camera}", &p, 1), vec!["2026", "Model X-2"]);
    // the camera as Info names it, not the file's company name with the maker said twice
    (p.meta.make, p.meta.camera) = ("NIKON CORPORATION".into(), "NIKON CORPORATION NIKON Z 8".into());
    assert_eq!(expand("{camera}_{num}", &p, 1), "Nikon Z 8_0815.NEF");
    assert_eq!(expand_folder("{camera}", &p, 1), vec!["Nikon Z 8"]);
    // no capture time: the import time; a demo photo has no folder
    p.captured = None;
    p.source = Source::Demo { scene: 0 };
    assert_eq!(expand_tokens("{folder}{date}", &p, 7, 3), "20260101");
    assert_eq!(expand_tokens("{seq}", &p, 7, 3), "007", "a bare {{seq}} is padded to the caller's width");
}

/// Many photos wanting one name take its suffixes in order without each starting over at the bare name.
#[test]
fn photos_sharing_a_target_name_do_not_rescan_the_suffixes_already_claimed() {
    let photos: Vec<std::sync::Arc<Photo>> = (0..300)
        .map(|i| {
            std::sync::Arc::new(Photo::new(
                PhotoId(i + 1),
                Source::File { path: format!("/lib/src{i}.jpg") },
                &format!("src{i}.jpg"),
                "JPEG",
                0,
                0,
                "2024-01-01T00:00:00Z",
            ))
        })
        .collect();
    let checks = std::cell::Cell::new(0usize);
    let plans = plan::plan_rename_core(
        &photos,
        "same",
        1,
        &|_| {
            checks.set(checks.get() + 1);
            false
        },
        &|_, _| false,
    );
    let mut names: Vec<&str> = plans.iter().map(|p| p.to.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 300);
    assert!(checks.get() <= 3 * 300, "{} disk checks", checks.get());
}

#[test]
fn arriving_raw_cannot_take_a_jpegs_existing_stem_packet() {
    let root = crate::tests_xmp::temp_dir("arriving-raw-stem");
    for (name, bytes) in [("a.dng", "raw"), ("b.jpg", "jpeg"), ("b.xmp", "jpeg edits")] {
        std::fs::write(root.join(name), bytes).unwrap();
    }
    let mut s = Session::new();
    for (id, name) in [(1, "a.dng"), (2, "b.jpg")] {
        let mut photo = file_photo(id, &root.join(name).to_string_lossy());
        if id == 1 {
            photo.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids":[1],"active":1})).unwrap();
    let error = s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap_err();
    assert!(error.to_string().contains("another photo's XMP sidecar"), "{error}");
    assert_eq!(files_under(&root), before);
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().file_name, "a.dng");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn tiff_renamed_beside_a_jpeg_keeps_its_packet_across_undo_and_redo() {
    for existing in [false, true] {
        let root = crate::tests_xmp::temp_dir(if existing { "tiff-beside-edited-jpeg" } else { "tiff-beside-jpeg" });
        for (name, bytes) in [("a.tif", "tiff"), ("a.xmp", "tiff edits"), ("b.jpg", "jpeg")] {
            std::fs::write(root.join(name), bytes).unwrap();
        }
        if existing {
            std::fs::write(root.join("b.xmp"), "jpeg edits").unwrap();
        }
        let mut s = Session::new();
        for (id, name) in [(1, "a.tif"), (2, "b.jpg")] {
            s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(id, &root.join(name).to_string_lossy())) }).unwrap();
        }
        let before = files_under(&root);
        s.execute("library.select", &serde_json::json!({"ids":[1],"active":1})).unwrap();
        s.execute("photo.rename", &serde_json::json!({"ids":[1],"template":"b"})).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("b.tif.xmp")).unwrap(), "tiff edits");
        assert_eq!(std::fs::read_to_string(root.join("b.xmp")).ok().as_deref(), existing.then_some("jpeg edits"));
        assert!(!root.join("a.xmp").exists());
        let after = files_under(&root);
        s.execute("edit.undo", &serde_json::json!({})).unwrap();
        assert_eq!(files_under(&root), before);
        s.execute("edit.redo", &serde_json::json!({})).unwrap();
        assert_eq!(files_under(&root), after);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn an_arriving_raw_can_follow_a_departing_stem_owner_in_a_batch() {
    for blocked in [false, true] {
        let root = crate::tests_xmp::temp_dir(if blocked { "departing-stem-blocked" } else { "departing-stem-free" });
        let mut s = Session::new();
        for (id, name, title) in [(1, "b.dng", "c"), (2, "a.cr3", "b"), (3, "b.jpg", "")] {
            std::fs::write(root.join(name), name).unwrap();
            let mut p = file_photo(id, &root.join(name).to_string_lossy());
            if id != 3 {
                p.kind = lightcraft_catalog::MediaKind::Raw;
            }
            p.meta.title = title.into();
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        std::fs::write(root.join("b.xmp"), "DNG edits").unwrap();
        if blocked {
            std::fs::write(root.join("c.xmp"), "existing packet").unwrap();
        }
        let before = files_under(&root);
        s.execute("library.select", &serde_json::json!({"ids":[1,2],"active":1})).unwrap();
        let result = s.execute("photo.rename", &serde_json::json!({"ids":[1,2],"template":"{title}"}));
        if blocked {
            // (the departing DNG can't take its packet to `c`, so the batch stops there: issue #4718)
            let error = result.unwrap_err().to_string();
            assert!(error.contains("c.xmp"), "{error}");
            assert_eq!(files_under(&root), before);
        } else {
            result.unwrap();
            assert!(root.join("c.dng").is_file() && root.join("b.cr3").is_file());
            assert!(!root.join("b.xmp").exists());
            assert_eq!(std::fs::read(root.join("c.xmp")).unwrap(), b"DNG edits");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn rejected_batch_leaves_unrelated_destination_packets_alone() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "rename-unrelated-rollback",
        &[
            ("x.jpg", "X", Some(Image)),
            ("a.dng", "A", Some(Raw)),
            ("b.jpg", "B", Some(Image)),
            ("b.xmp", "B edits", None),
            ("y.xmp", "unrelated stem", None),
            ("y.jpg.xmp", "unrelated full name", None),
        ],
    );
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: Some(path(from)), to_path: Some(path(to)) };
    let before = files_under(&root);
    let error = s.apply_rename_with(&RealFs, &[plan(1, "x.jpg", "y.jpg"), plan(2, "a.dng", "b.dng")]).unwrap_err();
    assert!(error.to_string().contains("another photo's XMP sidecar"), "{error}");
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_departing_raw_never_takes_a_packet_delivered_earlier_in_the_batch() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "rename-delivered-stem",
        &[("a.cr3", "A", Some(Raw)), ("b.dng", "B", Some(Raw)), ("b.jpg", "J", Some(Image)), ("z.jpg", "Z", Some(Image)), ("a.xmp", "A edits", None)],
    );
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: Some(path(from)), to_path: Some(path(to)) };
    let plans = [plan(1, "a.cr3", "b.cr3"), plan(2, "b.dng", "c.dng"), plan(4, "z.jpg", "last.jpg")];
    let before = files_under(&root);
    for refused_packet in ["c.xmp", "b.xmp"] {
        let fs = Refuse { renames: vec![root.join("z.jpg"), root.join(refused_packet)], removes: Vec::new() };
        assert!(s.apply_rename_with(&fs, &plans).is_err());
        if refused_packet == "b.xmp" {
            assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), b"A edits");
            assert!(!root.join("a.xmp").exists());
        }
        s.repair_sidecars_with(&RealFs).unwrap();
        assert_eq!(files_under(&root), before);
    }
    s.apply_rename_with(&RealFs, &plans).unwrap();
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), b"A edits");
    assert!(!root.join("c.xmp").exists());
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_batch_without_a_delivery_keeps_the_raws_new_packet_on_undo() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "rename-no-packet-delivered",
        &[("x.dng", "X raw", Some(Raw)), ("x.jpg", "X jpeg", Some(Image)), ("b.cr3", "B raw", Some(Raw))],
    );
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: Some(path(from)), to_path: Some(path(to)) };
    s.apply_rename_with(&RealFs, &[plan(2, "x.jpg", "b.jpg"), plan(3, "b.cr3", "c.cr3")]).unwrap();
    std::fs::write(root.join("c.xmp"), "external RAW edits").unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), b"external RAW edits");
    assert!(!root.join("c.xmp").exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn undo_names_the_new_jpeg_sidecar_and_retries_after_it_is_renamed() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library("undo-new-packet", &[("a.dng", "raw", Some(Raw)), ("a.jpg", "jpeg", Some(Image))]);
    rename_one(&mut s, 1, "c");
    s.execute("photo.saveMetadataToFile", &serde_json::json!({"ids": [2]})).unwrap();
    let stem = root.join("a.xmp");
    let full = root.join("a.jpg.xmp");
    let edits = std::fs::read(&stem).unwrap();
    let before = files_under(&root);

    let error = s.execute("edit.undo", &serde_json::json!({})).unwrap_err().to_string();
    assert!(error.contains("a.xmp") && error.contains("a.jpg.xmp"), "{error}");
    assert_eq!(files_under(&root), before);
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().file_name, "c.dng");

    std::fs::rename(&stem, &full).unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().file_name, "a.dng");
    assert_eq!(std::fs::read(root.join("a.dng")).unwrap(), b"raw");
    assert_eq!(std::fs::read(&full).unwrap(), edits);
    assert_eq!(s.sidecar_lookup(PhotoId(2)).find(&root.join("a.jpg").to_string_lossy()), Some(full));
    assert!(!stem.exists() && !root.join("c.dng").exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn redo_checks_for_a_new_packet_at_a_shared_destination() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library("redo-new-packet", &[("a.dng", "raw", Some(Raw)), ("b.jpg", "jpeg", Some(Image))]);
    rename_one(&mut s, 1, "b");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    std::fs::write(root.join("b.XMP"), b"new JPEG edits").unwrap();
    std::fs::write(root.join("b.jpg.xmp"), b"earlier JPEG edits").unwrap();
    let before = files_under(&root);
    let error = s.execute("edit.redo", &serde_json::json!({})).unwrap_err().to_string();
    assert!(error.contains("another photo's XMP sidecar"), "{error}");
    assert!(error.contains("b.XMP") && error.contains("outside this folder"), "{error}");
    assert_eq!(files_under(&root), before);
    std::fs::rename(root.join("b.XMP"), root.join("saved.xmp")).unwrap();
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert!(root.join("b.dng").is_file());
    assert_eq!(std::fs::read(root.join("b.jpg.xmp")).unwrap(), b"earlier JPEG edits");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn redo_takes_the_raws_own_packet_saved_after_it_arrived_beside_a_jpeg() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library("redo-own-packet", &[("a.dng", "raw", Some(Raw)), ("b.jpg", "jpeg", Some(Image))]);
    rename_one(&mut s, 1, "b");
    // The RAW owns the stem sidecar at its new name: this is its own packet, written after the rename.
    s.execute("photo.saveMetadataToFile", &serde_json::json!({"ids": [1]})).unwrap();
    let edits = std::fs::read(root.join("b.xmp")).unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(std::fs::read(root.join("a.xmp")).unwrap(), edits);
    assert!(!root.join("b.xmp").exists(), "the packet must not stay behind at the JPEG's name");
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert!(root.join("b.dng").is_file());
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), edits);
    assert!(!root.join("b.jpg.xmp").exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn redo_accepts_the_raws_own_copied_packet_left_at_the_jpegs_name_beside_an_uncatalogued_file() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "redo-copied-packet",
        &[("a.dng", "raw", Some(Raw)), ("b.jpg", "jpeg", Some(Image)), ("a.jpg", "other", None), ("a.xmp", "raw edits", None)],
    );
    rename_one(&mut s, 1, "b");
    // The uncatalogued JPEG still reads `a.xmp`, so the packet was copied and the copy stays at `b` after Undo.
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), b"raw edits");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(root.join("a.dng").is_file());
    s.execute("edit.redo", &serde_json::json!({})).unwrap();
    assert!(root.join("b.dng").is_file());
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), b"raw edits");
    assert!(!root.join("b.jpg.xmp").exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn undo_leaves_the_packet_of_a_file_that_now_ranks_first_at_the_raws_new_name() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library("undo-higher-ranked", &[("a.dng", "raw", Some(Raw)), ("b.jpg", "jpeg", Some(Image))]);
    rename_one(&mut s, 1, "b");
    // Another RAW whose name sorts first joins the stem and saves its own packet while the step is on the stack.
    let mut other = file_photo(3, &root.join("b.cr3").to_string_lossy());
    other.kind = Raw;
    std::fs::write(root.join("b.cr3"), "cr3").unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(other) }).unwrap();
    s.execute("photo.saveMetadataToFile", &serde_json::json!({"ids": [3]})).unwrap();
    let edits = std::fs::read(root.join("b.xmp")).unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(root.join("a.dng").is_file());
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), edits);
    assert!(!root.join("a.xmp").exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn rolling_back_a_move_onto_the_same_path_is_not_a_stuck_file() {
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/b.jpg", "B"), ("/p/c.jpg", "C")]);
    fs.fail.borrow_mut().push("/p/c.jpg".into());
    let moves = [("/p/a.jpg".into(), "/p/a.jpg".into()), ("/p/b.jpg".into(), "/p/b.jpg".into()), ("/p/c.jpg".into(), "/p/y.jpg".into())];
    let error = move_all(&fs, &moves).unwrap_err();
    assert!(error.stuck.is_empty(), "{error:?}");
    assert!(!error.message.contains("could not be moved back"), "{}", error.message);
}

#[test]
fn a_sidecar_repair_checks_only_its_own_photos_packets_after_a_batch_gets_stuck() {
    let fs =
        FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/a.xmp", "A edits"), ("/p/b.jpg", "B"), ("/p/b.xmp", "B stem"), ("/p/b.jpg.xmp", "B edits")]);
    let moves = [("/p/a.jpg".into(), "/p/x.jpg".into()), ("/p/b.jpg".into(), "/p/y.jpg".into())];
    // Both photos stay at the new paths. Only B's full-name sidecar still needs to move.
    fs.fail.borrow_mut().extend(["/p/b.jpg.xmp".into(), "/p/y.jpg".into(), "/p/x.jpg".into()]);
    let mut error = move_all(&fs, &moves).unwrap_err();
    assert!(moves.iter().all(|m| error.stuck.contains(m)));
    fs.fail.borrow_mut().clear();
    let a = fs.idx(Path::new("/p/x.xmp")).unwrap();
    let b = fs.idx(Path::new("/p/y.xmp")).unwrap();
    fs.files.borrow_mut()[a].1 = b"A edited later".to_vec();
    fs.files.borrow_mut()[b].1 = b"B edited later".to_vec();
    let before = fs.listing();
    assert!(retry_sidecars(&fs, &mut error.pending_sidecars, &mut Vec::new()).is_err());
    assert_eq!(fs.listing(), before);
    fs.files.borrow_mut()[b].1 = b"B stem".to_vec();
    retry_sidecars(&fs, &mut error.pending_sidecars, &mut Vec::new()).unwrap();
    assert!(error.pending_sidecars.is_empty());
    assert!(!fs.exists(Path::new("/p/b.jpg.xmp")));
    assert_eq!(fs.packet_version(Path::new("/p/y.jpg.xmp")).unwrap(), PacketVersion::of(b"B edits"));
    assert_eq!(fs.packet_version(Path::new("/p/x.xmp")).unwrap(), PacketVersion::of(b"A edited later"));
}

/// Issue #4718: a different `.xmp` that no photo of the library has, sitting at the new name, refuses Rename Photos and
/// Move to Folder: the photo's own packet would stay behind, and the photo would read the other one.
#[test]
fn a_stray_packet_at_the_destination_refuses_rename_and_move() {
    use lightcraft_catalog::MediaKind::Image;
    for command in ["photo.rename", "photo.moveToFolder"] {
        let tag = if command == "photo.rename" { "stray-packet-rename" } else { "stray-packet-move" };
        let (root, mut s) = generated_library(tag, &[("a.jpg", "jpeg", Some(Image)), ("a.xmp", "own edits", None)]);
        let dir = root.join("dst");
        std::fs::create_dir_all(&dir).unwrap();
        let (params, stray, moved) = if command == "photo.rename" {
            (serde_json::json!({"ids": [1], "template": "b"}), root.join("b.xmp"), root.join("b.xmp"))
        } else {
            (serde_json::json!({"ids": [1], "folder": dir}), dir.join("a.xmp"), dir.join("a.xmp"))
        };
        std::fs::write(&stray, "stray edits").unwrap();
        let before = files_under(&root);
        let source = s.catalog.photo(PhotoId(1)).unwrap().source.clone();
        s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
        let error = s.execute(command, &params).unwrap_err().to_string();
        assert!(error.contains(&*stray.to_string_lossy()), "{error}");
        assert!(error.contains(&*root.join("a.xmp").to_string_lossy()), "{error}");
        assert_eq!(files_under(&root), before);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, source);
        std::fs::rename(&stray, root.join("aside.txt")).unwrap();
        s.execute(command, &params).unwrap();
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "own edits");
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn a_packet_appearing_during_the_move_rolls_the_photo_back() {
    let fs = FakeFs::new(false, &[("/a.jpg", "image"), ("/a.xmp", "original")]);
    fs.appear_after_rename.replace(Some(("/b.xmp".into(), b"other".to_vec())));
    let moves = [("/a.jpg".into(), "/b.jpg".into())];
    let error = move_all_guarded(&fs, &moves, &StemShares::new(), &HashMap::new(), &HashSet::new(), OccupiedPackets::Refuse(SidecarNaming::Stem))
        .unwrap_err();
    assert!(error.message.contains("b.xmp"));
    assert_eq!(fs.listing(), [("/a.jpg".into(), "image".into()), ("/a.xmp".into(), "original".into()), ("/b.xmp".into(), "other".into())]);
}

#[test]
fn a_higher_priority_sidecar_cannot_hide_the_moved_packet() {
    use lightcraft_catalog::MediaKind::Image;
    for (naming, own, stray) in [(SidecarNaming::Stem, "a.XMP", "b.xmp"), (SidecarNaming::Full, "a.xmp", "b.jpg.xmp")] {
        let (root, mut s) = generated_library("shadowed-packet", &[("a.jpg", "jpeg", Some(Image)), (own, "edits", None), (stray, "other", None)]);
        s.xmp.naming = naming;
        let before = files_under(&root);
        s.execute("library.select", &serde_json::json!({"ids":[1],"active":1})).unwrap();
        let error = s.execute("photo.rename", &serde_json::json!({"ids":[1],"template":"b"})).unwrap_err();
        assert!(error.to_string().contains(stray), "{error}");
        assert_eq!(files_under(&root), before);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn full_naming_never_advises_removing_another_photos_packet() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    for batch in [false, true] {
        let (root, mut s) = generated_library(
            "full-conflict",
            &[("a.jpg", "J", Some(Image)), ("b.cr3", "R", Some(Raw)), ("a.xmp", "J edits", None), ("b.xmp", "R edits", None)],
        );
        s.xmp.naming = SidecarNaming::Full;
        let before = files_under(&root);
        let ids = if batch { vec![1, 2] } else { vec![1] };
        s.execute("library.select", &serde_json::json!({"ids":ids,"active":1})).unwrap();
        let error = s.execute("photo.rename", &serde_json::json!({"ids":ids,"template":if batch {"c"} else {"b"}})).unwrap_err().to_string();
        assert!(error.contains(if batch { "Two selected photos" } else { "b.xmp" }), "{error}");
        assert!(!error.contains("safe place"), "{error}");
        assert_eq!(files_under(&root), before);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn undo_does_not_count_a_departing_photo_as_sharing_the_packet() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    for raw_first in [false, true] {
        let mut files = [("a.jpg", "J", Some(Image)), ("b.cr3", "R", Some(Raw)), ("b.xmp", "edits", None)];
        if raw_first {
            files.swap(0, 1);
        }
        let (root, mut s) = generated_library("undo-departing-sibling", &files);
        s.execute("library.select", &serde_json::json!({"ids":[1,2],"active":1})).unwrap();
        s.execute("photo.rename", &serde_json::json!({"ids":[1,2],"template":"c"})).unwrap();
        std::fs::write(root.join("b.xmp"), "other").unwrap();
        let before = files_under(&root);
        assert!(s.execute("edit.undo", &serde_json::json!({})).is_err());
        assert_eq!(files_under(&root), before);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn an_extensionless_photo_has_one_shared_packet_on_undo() {
    use lightcraft_catalog::MediaKind::Image;
    let (root, mut s) = generated_library("extensionless-copy", &[("a", "image", Some(Image)), ("a.tif", "T", None), ("a.xmp", "original", None)]);
    let plan = RenamePlan {
        id: 1,
        from: "a".into(),
        to: "b".into(),
        from_path: Some(root.join("a").to_string_lossy().into_owned()),
        to_path: Some(root.join("b").to_string_lossy().into_owned()),
    };
    s.apply_rename_with(&RealFs, &[plan]).unwrap();
    std::fs::write(root.join("b.xmp"), "edited").unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(std::fs::read(root.join("a.xmp")).unwrap(), b"original");
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), b"edited");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_full_name_packet_waits_for_a_departing_stem_packet() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "full-name-departure",
        &[("a.jpg", "A", Some(Image)), ("b.jpg.dng", "B", Some(Raw)), ("a.jpg.xmp", "A edits", None), ("b.jpg.xmp", "B edits", None)],
    );
    s.xmp.naming = SidecarNaming::Full;
    let before = files_under(&root);
    let path = |name: &str| Some(root.join(name).to_string_lossy().into_owned());
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: path(from), to_path: path(to) };
    s.apply_rename_with(&RealFs, &[plan(1, "a.jpg", "b.jpg"), plan(2, "b.jpg.dng", "c.dng")]).unwrap();
    assert_eq!(std::fs::read(root.join("b.jpg.xmp")).unwrap(), b"A edits");
    assert_eq!(std::fs::read(root.join("c.xmp")).unwrap(), b"B edits");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(root).unwrap();
}

/// Issue #4718: a move waits only for a name it needs. `a.jpg` takes `a.xmp` to `b.xmp`; the full-name spelling `b.jpg.xmp`
/// that the second move vacates is no concern of it, and the second move needs `a.xmp` free.
#[test]
fn a_move_does_not_wait_for_a_destination_spelling_it_does_not_use() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "unused-spelling-departure",
        &[("a.jpg", "A", Some(Image)), ("b.jpg.dng", "B", Some(Raw)), ("a.xmp", "A edits", None), ("b.jpg.xmp", "B edits", None)],
    );
    s.xmp.naming = SidecarNaming::Stem;
    let before = files_under(&root);
    let path = |name: &str| Some(root.join(name).to_string_lossy().into_owned());
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: path(from), to_path: path(to) };
    s.apply_rename_with(&RealFs, &[plan(1, "a.jpg", "b.jpg"), plan(2, "b.jpg.dng", "a.dng")]).unwrap();
    assert_eq!(std::fs::read(root.join("b.xmp")).unwrap(), b"A edits");
    assert_eq!(std::fs::read(root.join("a.xmp")).unwrap(), b"B edits");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(root).unwrap();
}

/// Issue #4718: a photo with no packet of its own, arriving at the stem a photo with a packet leaves in the same batch, goes
/// after it. Arriving first, it would share the stem, and the packet would be copied and left for it to read.
#[test]
fn a_photo_without_a_packet_waits_for_the_photo_leaving_its_stem() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) =
        generated_library("packetless-arrival", &[("x.jpg", "J", Some(Image)), ("1.dng", "R", Some(Raw)), ("1.xmp", "R edits", None)]);
    s.xmp.naming = SidecarNaming::Stem;
    let before = files_under(&root);
    let path = |name: &str| Some(root.join(name).to_string_lossy().into_owned());
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: path(from), to_path: path(to) };
    s.apply_rename_with(&RealFs, &[plan(1, "x.jpg", "1.jpg"), plan(2, "1.dng", "2.dng")]).unwrap();
    assert_eq!(std::fs::read(root.join("2.xmp")).unwrap(), b"R edits");
    assert!(!root.join("1.xmp").exists());
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_departing_full_name_packet_does_not_add_an_unused_stem_dependency() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "unused-stem-alias",
        &[
            ("a.dng", "RAW", Some(Raw)),
            ("b.jpg", "JPEG", Some(Image)),
            ("a.dng.xmp", "RAW edits", None),
            ("b.jpg.xmp", "JPEG edits", None),
            ("b.xmp", "JPEG stem edits", None),
        ],
    );
    s.xmp.naming = SidecarNaming::Full;
    let before = files_under(&root);
    let path = |name: &str| Some(root.join(name).to_string_lossy().into_owned());
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: path(from), to_path: path(to) };
    s.apply_rename_with(&RealFs, &[plan(1, "a.dng", "b.jpg.dng"), plan(2, "b.jpg", "a.dng.jpg")]).unwrap();
    assert_eq!(std::fs::read(root.join("b.jpg.dng.xmp")).unwrap(), b"RAW edits");
    assert_eq!(std::fs::read(root.join("a.dng.jpg.xmp")).unwrap(), b"JPEG edits");
    assert_eq!(std::fs::read(root.join("a.dng.xmp")).unwrap(), b"JPEG stem edits");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_identical_packet_must_wait_for_its_departing_owner() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) = generated_library(
        "identical-departing",
        &[("a.cr3", "A", Some(Raw)), ("b.dng", "B", Some(Raw)), ("b.jpg", "J", Some(Image)), ("a.xmp", "edits", None), ("b.xmp", "edits", None)],
    );
    let path = |name: &str| Some(root.join(name).to_string_lossy().into_owned());
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: path(from), to_path: path(to) };
    s.apply_rename_with(&RealFs, &[plan(1, "a.cr3", "b.cr3"), plan(2, "b.dng", "c.dng")]).unwrap();
    for name in ["b.xmp", "c.xmp"] {
        assert_eq!(std::fs::read(root.join(name)).unwrap(), b"edits");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_identical_packet_at_the_destination_does_not_block_a_rename() {
    use lightcraft_catalog::MediaKind::Image;
    let (root, mut s) = generated_library("identical-packet", &[("a.jpg", "jpeg", Some(Image)), ("a.xmp", "edits", None), ("b.xmp", "edits", None)]);
    rename_one(&mut s, 1, "b");
    assert!(root.join("b.jpg").is_file());
    assert_eq!(std::fs::read_to_string(root.join("b.xmp")).unwrap(), "edits");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4718: the packet at a destination that a later move of the batch takes away doesn't block the earlier one.
#[test]
fn a_batch_waits_for_the_departing_photo_to_take_its_packet() {
    use lightcraft_catalog::MediaKind::Raw;
    let (root, mut s) = generated_library(
        "batch-departing-packet",
        &[("a.cr3", "A", Some(Raw)), ("b.dng", "B", Some(Raw)), ("a.xmp", "A edits", None), ("b.xmp", "B edits", None)],
    );
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: Some(path(from)), to_path: Some(path(to)) };
    let original = files_under(&root);
    s.apply_rename_with(&RealFs, &[plan(1, "a.cr3", "b.cr3"), plan(2, "b.dng", "c.dng")]).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("b.xmp")).unwrap(), "A edits");
    assert_eq!(std::fs::read_to_string(root.join("c.xmp")).unwrap(), "B edits");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), original);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4718: undo doesn't leave the packet behind either, when another one has appeared at the old name.
#[test]
fn undo_refuses_to_leave_the_packet_beside_a_stray_one() {
    use lightcraft_catalog::MediaKind::Image;
    let (root, mut s) = generated_library("undo-stray-packet", &[("a.tif", "tiff", Some(Image)), ("a.xmp", "own edits", None)]);
    let original = files_under(&root);
    rename_one(&mut s, 1, "b");
    std::fs::create_dir(root.join("b.jpg")).unwrap(); // a directory cannot share the source packet
    std::fs::write(root.join("a.xmp"), "stray edits").unwrap();
    let before = files_under(&root);
    let error = s.execute("edit.undo", &serde_json::json!({})).unwrap_err().to_string();
    assert!(error.contains("a.xmp"), "{error}");
    // an undo has a fixed destination: the way out is to move the file in the way aside
    assert!(!error.contains("different name"), "{error}");
    assert!(error.contains("safe place") && error.contains("Undo"), "{error}");
    assert_eq!(files_under(&root), before);
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().file_name, "b.tif");
    std::fs::remove_dir(root.join("b.jpg")).unwrap();
    std::fs::remove_file(root.join("a.xmp")).unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), original);
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #4718: the JPEG of a raw+JPEG pair, a sibling of its stem at the old name, is the only photo of its stem at the new
/// one, and reads a stray stem packet there before its own: it is refused as a JPEG with no raw beside it is.
#[test]
fn a_sibling_renamed_to_a_stem_of_its_own_is_refused_beside_a_stray_packet() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    for (tag, catalogued_raw, refused) in [("sibling-stray-packet", false, true), ("sibling-owned-packet", true, false)] {
        let mut files =
            vec![("a.cr3", "raw", Some(Raw)), ("a.jpg", "jpeg", Some(Image)), ("a.jpg.xmp", "jpeg edits", None), ("b.xmp", "other", None)];
        if catalogued_raw {
            // a raw of the new stem owns b.xmp: the JPEG reads its own packet there
            files.push(("b.cr3", "raw b", Some(Raw)));
        }
        let (root, mut s) = generated_library(tag, &files);
        s.xmp.naming = SidecarNaming::Stem;
        let before = files_under(&root);
        s.execute("library.select", &serde_json::json!({"ids": [2], "active": 2})).unwrap();
        let result = s.execute("photo.rename", &serde_json::json!({"ids": [2], "template": "b"}));
        if refused {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("b.xmp") && error.contains("a.jpg.xmp"), "{error}");
            assert_eq!(files_under(&root), before);
            assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().file_name, "a.jpg");
        } else {
            result.unwrap();
            assert_eq!(std::fs::read_to_string(root.join("b.jpg.xmp")).unwrap(), "jpeg edits");
            assert_eq!(std::fs::read_to_string(root.join("b.xmp")).unwrap(), "other");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}

/// Issue #4718: a stem packet another file shares exempts undo only when that packet is the one involved. Here the
/// photo's own packet goes back to its stem name, which nothing shares.
#[test]
fn undo_refuses_a_stray_stem_packet_though_the_new_stem_is_shared() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    let (root, mut s) =
        generated_library("undo-stray-shared-stem", &[("a.jpg", "jpeg", Some(Image)), ("a.xmp", "own edits", None), ("b.cr3", "raw", Some(Raw))]);
    let original = files_under(&root);
    rename_one(&mut s, 1, "b");
    std::fs::write(root.join("a.xmp"), "stray edits").unwrap();
    let before = files_under(&root);
    let error = s.execute("edit.undo", &serde_json::json!({})).unwrap_err().to_string();
    assert!(error.contains("a.xmp"), "{error}");
    assert_eq!(files_under(&root), before);
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().file_name, "b.jpg");
    std::fs::remove_file(root.join("a.xmp")).unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), original);
    std::fs::remove_dir_all(&root).unwrap();
}

/// `a.cr3` and `b.dng`, each with its stem packet, and the plans that rename them to `b.cr3` and `c.dng`: the arriving
/// move waits for the departing one, so they complete in the reverse of plan order.
fn departing_packet_batch(tag: &str) -> (PathBuf, Session, Vec<RenamePlan>) {
    use lightcraft_catalog::MediaKind::Raw;
    let (root, s) =
        generated_library(tag, &[("a.cr3", "A", Some(Raw)), ("b.dng", "B", Some(Raw)), ("a.xmp", "A edits", None), ("b.xmp", "B edits", None)]);
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    let plan = |id, from: &str, to: &str| RenamePlan { id, from: from.into(), to: to.into(), from_path: Some(path(from)), to_path: Some(path(to)) };
    let plans = vec![plan(1, "a.cr3", "b.cr3"), plan(2, "b.dng", "c.dng")];
    (root, s, plans)
}

fn names(s: &Session) -> Vec<String> {
    s.catalog.photos().map(|p| p.file_name.clone()).collect()
}

/// Issue #4718: a batch the catalog rejects moves the files back in the reverse of the order they moved in.
#[test]
fn a_rejected_batch_returns_each_packet_to_its_photo() {
    for shared in [false, true] {
        let (root, mut s, mut plans) = departing_packet_batch(if shared { "rejected-departing-shared-packet" } else { "rejected-departing-packet" });
        if shared {
            // An uncatalogued sibling keeps a.xmp in place, so the forward move copies it to b.xmp.
            std::fs::write(root.join("a.jpg"), "JPEG").unwrap();
        }
        let (files, catalog) = (files_under(&root), names(&s));
        // the catalog refuses an empty file name, after the files moved
        plans[1].to = String::new();
        assert!(matches!(s.apply_rename_with(&RealFs, &plans), Err(EngineError::Catalog(_))));
        assert_eq!(files_under(&root), files);
        assert_eq!(names(&s), catalog);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

/// A batch the catalog rejects, whose files can't all be moved back: `a.jpg` stays at `b.jpg`, with its sidecar as
/// `b.jpg.xmp` because `b.xmp` would be `b.cr3`'s, and the library still knows it as the one that was read (review of #6787).
#[test]
fn a_file_that_a_rejected_batch_leaves_moved_has_still_read_its_sidecar() {
    let fs = FakeFs::new(false, &[("p/a.jpg", "A"), ("p/a.xmp", "A edits"), ("p/b.cr3", "B"), ("p/c.jpg", "C")]);
    let path = |name: &str| Path::new("p").join(name).to_string_lossy().into_owned();
    let mut s = Session::new();
    for (id, name) in [(1, "a.jpg"), (2, "b.cr3"), (3, "c.jpg")] {
        let mut photo = file_photo(id, &path(name));
        if name == "b.cr3" {
            photo.kind = lightcraft_catalog::MediaKind::Raw;
        }
        photo.sidecar_read_profile = Some(if id == 1 { ".xmp/lc.color".into() } else { String::new() });
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let plan = |id, from: &str, to: &str, name: &str| RenamePlan {
        id,
        from: from.into(),
        to: name.into(),
        from_path: Some(path(from)),
        to_path: Some(path(to)),
    };
    let ending = |s: &Session| {
        let photo = s.catalog.photo(PhotoId(1)).unwrap();
        crate::sidecar::sidecar_read(photo).and_then(|(_, ending)| ending).and_then(|ending| ending.beside(photo.library_file().unwrap()))
    };
    assert_eq!(ending(&s), Some(PathBuf::from(path("a.xmp"))));
    // (the way back starts at `b.jpg`; the catalog refuses the empty name)
    fs.fail.borrow_mut().push("p/b.jpg".into());
    s.apply_rename_with(&fs, &[plan(1, "a.jpg", "b.jpg", "b.jpg"), plan(3, "c.jpg", "d.jpg", "")]).unwrap_err();
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().library_file(), Some(path("b.jpg").as_str()));
    assert!(fs.exists(Path::new(&path("b.jpg.xmp"))), "{:?}", fs.listing());
    assert_eq!(ending(&s), Some(PathBuf::from(path("b.jpg.xmp"))));
}

/// Issue #4718: the same for an undo the catalog rejects.
#[test]
fn a_rejected_undo_returns_each_packet_to_its_photo() {
    let (root, mut s, plans) = departing_packet_batch("rejected-undo-departing-packet");
    s.apply_rename_with(&RealFs, &plans).unwrap();
    let (files, catalog) = (files_under(&root), names(&s));
    let blank = Op::SetFile { id: PhotoId(1), file_name: String::new(), source: Source::File { path: plans[0].from_path.clone().unwrap() } };
    match &mut s.undo.last_mut().unwrap().op {
        Op::Batch { ops } => ops.push(blank),
        op => panic!("not a batch: {op:?}"),
    }
    s.execute("edit.undo", &serde_json::json!({})).unwrap_err();
    assert_eq!(files_under(&root), files);
    assert_eq!(names(&s), catalog);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn catalog_rejection_refuses_copy_removal_if_either_packet_changed_or_disappeared() {
    for (packet, missing) in [("a.xmp", false), ("b.xmp", false), ("a.xmp", true), ("b.xmp", true)] {
        let fs = FakeFs::new(false, &[("p/a.jpg", "photo"), ("p/a.tif", "sibling"), ("p/a.xmp", "original")]);
        let [from, to] = ["a.jpg", "b.jpg"].map(|name| Path::new("p").join(name).to_string_lossy().into_owned());
        let id = PhotoId(1);
        let mut s = Session::new();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &from)) }).unwrap();
        let moves = [(from, to.clone())];
        let completed =
            move_all_guarded(&fs, &moves, &StemShares::new(), &HashMap::new(), &HashSet::new(), OccupiedPackets::Refuse(SidecarNaming::Stem))
                .unwrap();
        let path = Path::new("p").join(packet);
        if missing {
            fs.remove_file(&path).unwrap();
        } else {
            let index = fs.idx(&path).unwrap();
            fs.files.borrow_mut()[index].1 = b"updated".to_vec();
        }
        let before = fs.listing();
        let source = Source::File { path: to.clone() };
        let rejected = s.commit("Rename", Op::SetFile { id, file_name: String::new(), source: source.clone() });
        assert!(matches!(rejected, Err(EngineError::Catalog(_))));
        let error = s.move_back_after_rejection(&fs, completed, vec![(id, &to, "")], &HashMap::new(), true).0.unwrap_err();
        let reason = if missing { "no such packet" } else { "changed" };
        assert!(error.message.contains(packet) && error.message.contains(reason), "{error:?}");
        assert_eq!(fs.listing(), before);
        assert_eq!(s.catalog.photo(id).unwrap().source, source);
    }
}

/// Issue #7550: on a case-sensitive volume, Rename Photos and Move to Folder must carry every
/// sidecar spelling that `sidecar_candidates` reads (`.Xmp` and recased photo extensions like
/// `a.cr3.xmp` beside `a.CR3`), keeping each spelling across Undo and Redo.
#[test]
fn rename_and_move_carry_titlecase_and_recased_extension_sidecars() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    for command in ["photo.rename", "photo.moveToFolder"] {
        let tag = if command == "photo.rename" { "7550-rename" } else { "7550-move" };
        let (root, mut s) = generated_library(
            tag,
            &[
                ("a.jpg", "jpeg", Some(Image)),
                ("a.Xmp", "titlecase stem", None),
                ("raw.CR3", "raw", Some(Raw)),
                ("raw.cr3.xmp", "lower ext full", None),
                ("raw2.CR3", "raw2", Some(Raw)),
                ("raw2.cr3.Xmp", "lower ext titlecase", None),
                ("shot.jpg", "jpeg2", Some(Image)),
                ("shot.JPG.Xmp", "upper ext titlecase", None),
            ],
        );
        let dst = root.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let before = files_under(&root);
        let (params, expected_dir, expected_names) = if command == "photo.rename" {
            (
                serde_json::json!({"ids": [1, 2, 3, 4], "template": "Trip_{seq}"}),
                root.clone(),
                [
                    ("Trip_1.jpg", "jpeg"),
                    ("Trip_1.Xmp", "titlecase stem"),
                    ("Trip_2.CR3", "raw"),
                    ("Trip_2.cr3.xmp", "lower ext full"),
                    ("Trip_3.CR3", "raw2"),
                    ("Trip_3.cr3.Xmp", "lower ext titlecase"),
                    ("Trip_4.jpg", "jpeg2"),
                    ("Trip_4.JPG.Xmp", "upper ext titlecase"),
                ],
            )
        } else {
            (
                serde_json::json!({"ids": [1, 2, 3, 4], "folder": dst}),
                dst.clone(),
                [
                    ("a.jpg", "jpeg"),
                    ("a.Xmp", "titlecase stem"),
                    ("raw.CR3", "raw"),
                    ("raw.cr3.xmp", "lower ext full"),
                    ("raw2.CR3", "raw2"),
                    ("raw2.cr3.Xmp", "lower ext titlecase"),
                    ("shot.jpg", "jpeg2"),
                    ("shot.JPG.Xmp", "upper ext titlecase"),
                ],
            )
        };
        s.execute("library.select", &serde_json::json!({"ids": [1, 2, 3, 4], "active": 1})).unwrap();
        s.execute(command, &params).unwrap();
        let mut expected: Vec<(String, String)> = expected_names.iter().map(|(n, c)| ((*n).to_string(), (*c).to_string())).collect();
        expected.sort();
        assert_eq!(files_under(&expected_dir), expected, "{command} must carry all sidecar spellings");
        if command == "photo.moveToFolder" {
            assert!(files_under(&root).iter().all(|(p, _)| p.starts_with("dst/")), "no sidecar left behind in source: {:?}", files_under(&root));
        }
        // Consumers (`find_sidecar`) locate the carried sidecars at the destination.
        // Use `same_file` so case-insensitive hosts (where `find_sidecar` returns the default
        // candidate spelling) still verify it resolves to the exact moved file; `files_under`
        // above already pins the exact on-disk casing.
        for (photo_idx, sidecar_idx, naming) in [(0, 1, SidecarNaming::Stem), (2, 3, SidecarNaming::Full), (4, 5, SidecarNaming::Full)] {
            let photo = expected_dir.join(expected_names[photo_idx].0);
            let expected_sc = expected_dir.join(expected_names[sidecar_idx].0);
            let found = crate::sidecar::find_sidecar(&photo.to_string_lossy(), naming).expect("carried sidecar found");
            assert!(RealFs.same_file(&found, &expected_sc), "found {found:?}, expected {expected_sc:?}");
        }
        // Undo restores the exact original files and spellings; Redo re-applies cleanly.
        s.execute("edit.undo", &serde_json::json!({})).unwrap();
        assert_eq!(files_under(&root), before, "{command} undo");
        if command == "photo.moveToFolder" {
            assert!(files_under(&dst).is_empty(), "{command} undo empties dst");
        }
        s.execute("edit.redo", &serde_json::json!({})).unwrap();
        assert_eq!(files_under(&expected_dir), expected, "{command} redo");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Coexisting case-variant full sidecars beside one photo on a case-sensitive volume both move
    // and return cleanly without colliding.
    let fs = FakeFs::new(false, &[("/p/raw.CR3", "raw"), ("/p/raw.cr3.xmp", "lower"), ("/p/raw.cr3.Xmp", "title")]);
    move_file_with(&fs, "/p/raw.CR3", "/p/Trip.CR3").unwrap();
    assert_eq!(
        fs.listing(),
        vec![("/p/Trip.CR3".into(), "raw".into()), ("/p/Trip.cr3.Xmp".into(), "title".into()), ("/p/Trip.cr3.xmp".into(), "lower".into())]
    );
}

/// Issue #7550: PacketGuard, stem displacement, and demotion/undo copy cleanup must also cover
/// `.Xmp` and recased full-name sidecars on case-sensitive volumes.
#[test]
fn case_variant_sidecar_conflicts_and_demotion_are_guarded() {
    use lightcraft_catalog::MediaKind::{Image, Raw};
    // 1. Direct collision on `.Xmp` and shadowing by higher-priority `.xmp` / `b.CR3.xmp`
    //    verified both on an exact case-sensitive model volume and on the host filesystem.
    for (naming, photo, own, stray) in [
        (SidecarNaming::Stem, "a.jpg", "a.Xmp", "b.Xmp"),
        (SidecarNaming::Stem, "a.jpg", "a.Xmp", "b.xmp"),
        (SidecarNaming::Full, "a.CR3", "a.cr3.xmp", "b.CR3.xmp"),
        (SidecarNaming::Full, "a.CR3", "a.cr3.xmp", "b.cr3.xmp"),
    ] {
        let ext = Path::new(photo).extension().unwrap().to_str().unwrap();
        let fs = FakeFs::new(false, &[(&format!("/p/{photo}"), "img"), (&format!("/p/{own}"), "own edits"), (&format!("/p/{stray}"), "other edits")]);
        let before_model = fs.listing();
        let moves = [(format!("/p/{photo}"), format!("/p/b.{ext}"))];
        let error =
            move_all_guarded(&fs, &moves, &StemShares::new(), &HashMap::new(), &HashSet::new(), OccupiedPackets::Refuse(naming)).unwrap_err().message;
        assert!(error.contains(stray), "case-sensitive model expected {stray} in error: {error}");
        assert_eq!(fs.listing(), before_model, "nothing moves on conflict");

        let kind = if photo.ends_with(".CR3") { Raw } else { Image };
        let (root, mut s) = generated_library("7550-guard", &[(photo, "img", Some(kind)), (own, "own edits", None), (stray, "other edits", None)]);
        s.xmp.naming = naming;
        let before = files_under(&root);
        s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
        let error = s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap_err().to_string();
        let other_case = if stray == stray.to_lowercase() { stray.to_uppercase() } else { stray.to_lowercase() };
        let case_sensitive = !RealFs.same_file(&root.join(stray), &root.join(other_case));
        if case_sensitive {
            assert!(error.contains(stray), "expected {stray} in error: {error}");
        } else {
            assert!(error.to_lowercase().contains(&stray.to_lowercase()), "expected {stray} (case-folded) in error: {error}");
        }
        assert_eq!(files_under(&root), before, "nothing moves on conflict");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // 2. Arriving RAW cannot steal a JPEG's existing `.Xmp` stem sidecar.
    let (root, mut s) =
        generated_library("7550-displace", &[("a.dng", "raw", Some(Raw)), ("b.jpg", "jpeg", Some(Image)), ("b.Xmp", "jpeg edits", None)]);
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    let error = s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "b"})).unwrap_err().to_string();
    assert!(error.contains("another photo's XMP sidecar") && error.contains("b.Xmp"), "{error}");
    assert_eq!(files_under(&root), before);
    std::fs::remove_dir_all(&root).unwrap();

    // 3. Lone photo with `.Xmp` demoted beside a RAW keeps its `.Xmp` spelling as `<file>.Xmp`,
    //    and when an uncatalogued sibling shares `a.Xmp`, Undo removes the unchanged copy.
    let (root, mut s) = generated_library(
        "7550-demote-copy",
        &[("a.jpg", "jpeg", Some(Image)), ("a.tif", "uncatalogued", None), ("a.Xmp", "shared edits", None), ("c.dng", "raw", Some(Raw))],
    );
    let before = files_under(&root);
    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "c"})).unwrap();
    let after = files_under(&root);
    assert!(after.contains(&("c.jpg.Xmp".into(), "shared edits".into())), "{after:?}");
    assert!(after.contains(&("a.Xmp".into(), "shared edits".into())), "shared stem stays with sibling: {after:?}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(files_under(&root), before, "undo removes the unchanged c.jpg.Xmp copy");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Issue #7550: on a case-insensitive volume, recognized variants (`.Xmp`, recased photo extension)
/// keep their listed spelling while a default spelling is never rewritten into a recased one, and
/// undoing a copied demotion (`UncopiedAlone`) deduplicates aliases rather than removing twice.
#[test]
fn case_insensitive_volume_preserves_xmp_titlecase_and_recased_extension() {
    let fs = FakeFs::new(
        true,
        &[
            ("/p/a.jpg", "A"),
            ("/p/a.Xmp", "title"),
            ("/p/r.CR3", "R"),
            ("/p/r.cr3.xmp", "lower-ext"),
            ("/p/t.CR3", "T"),
            ("/p/t.CR3.xmp", "exact-ext"),
            ("/p/m.jpg", "M"),
            ("/p/m.xMp", "unlisted-mixed"),
        ],
    );
    move_file_with(&fs, "/p/a.jpg", "/p/b.jpg").unwrap();
    move_file_with(&fs, "/p/r.CR3", "/p/s.CR3").unwrap();
    move_file_with(&fs, "/p/t.CR3", "/p/u.CR3").unwrap();
    move_file_with(&fs, "/p/m.jpg", "/p/n.jpg").unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/b.Xmp".into(), "title".into()),
            ("/p/b.jpg".into(), "A".into()),
            ("/p/n.jpg".into(), "M".into()),
            ("/p/n.xmp".into(), "unlisted-mixed".into()),
            ("/p/s.CR3".into(), "R".into()),
            ("/p/s.cr3.xmp".into(), "lower-ext".into()),
            ("/p/u.CR3".into(), "T".into()),
            ("/p/u.CR3.xmp".into(), "exact-ext".into()),
        ]
    );

    // DemotedAlone -> UncopiedAlone round-trip on a case-insensitive volume with `.Xmp` and `.XMP`.
    for xmp_ext in ["Xmp", "XMP"] {
        let stem = format!("/p/a.{xmp_ext}");
        let copied = format!("/p/c.jpg.{xmp_ext}");
        let fs = FakeFs::new(true, &[("/p/a.jpg", "J"), ("/p/a.tif", "S"), (&stem, "shared"), ("/p/c.dng", "R")]);
        let before = fs.listing();
        move_file_shared(&fs, "/p/a.jpg", "/p/c.jpg", StemShare::DemotedAlone).unwrap();
        assert!(fs.listing().contains(&(copied, "shared".into())), "{:?}", fs.listing());
        assert!(fs.listing().contains(&(stem, "shared".into())), "{:?}", fs.listing());
        move_file_shared(&fs, "/p/c.jpg", "/p/a.jpg", StemShare::UncopiedAlone).unwrap();
        assert_eq!(fs.listing(), before, "undo removes the copied .{xmp_ext} once without alias error");
    }
}

/// Issue #7550 follow-up: on a case-sensitive volume, `a.jpg` and `a.JPG` can be two distinct
/// photos; moving `a.jpg` must not take `a.JPG`'s exact-name sidecar (`a.JPG.xmp` / `.Xmp` /
/// `.XMP`). On a case-insensitive volume, `a.JPG` resolves to `a.jpg` itself (`same_file`), so
/// `a.JPG.xmp` still moves with `a.jpg`.
#[test]
fn case_sensitive_move_does_not_take_another_photos_exact_sidecar() {
    // 1. Distinct `a.jpg` and `a.JPG` in one folder: moving `a.jpg` moves only `a.jpg.xmp` and
    //    leaves `a.JPG`'s sidecars (`.xmp`, `.Xmp`, `.XMP`) untouched beside `a.JPG`.
    let fs = FakeFs::new(
        false,
        &[
            ("/p/a.jpg", "lower-photo"),
            ("/p/a.JPG", "upper-photo"),
            ("/p/a.jpg.xmp", "lower-edits"),
            ("/p/a.JPG.xmp", "upper-edits"),
            ("/p/a.JPG.Xmp", "upper-title"),
            ("/p/a.JPG.XMP", "upper-upper"),
        ],
    );
    move_all_guarded(
        &fs,
        &[("/p/a.jpg".into(), "/p/b.jpg".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.JPG".into(), "upper-photo".into()),
            ("/p/a.JPG.XMP".into(), "upper-upper".into()),
            ("/p/a.JPG.Xmp".into(), "upper-title".into()),
            ("/p/a.JPG.xmp".into(), "upper-edits".into()),
            ("/p/b.jpg".into(), "lower-photo".into()),
            ("/p/b.jpg.xmp".into(), "lower-edits".into()),
        ]
    );

    // 2. When `a.jpg` has no sidecar of its own, moving it still leaves `a.JPG.xmp` with `a.JPG`.
    let fs = FakeFs::new(false, &[("/p/a.jpg", "lower-photo"), ("/p/a.JPG", "upper-photo"), ("/p/a.JPG.xmp", "upper-edits")]);
    move_file_with(&fs, "/p/a.jpg", "/p/b.jpg").unwrap();
    assert_eq!(
        fs.listing(),
        vec![("/p/a.JPG".into(), "upper-photo".into()), ("/p/a.JPG.xmp".into(), "upper-edits".into()), ("/p/b.jpg".into(), "lower-photo".into()),]
    );

    // 3. Mixed-case `a.Jpg` beside both `a.jpg` and `a.JPG` moves only `a.Jpg.xmp`.
    let fs = FakeFs::new(
        false,
        &[
            ("/p/a.Jpg", "mixed-photo"),
            ("/p/a.jpg", "lower-photo"),
            ("/p/a.JPG", "upper-photo"),
            ("/p/a.Jpg.xmp", "mixed-edits"),
            ("/p/a.jpg.xmp", "lower-edits"),
            ("/p/a.JPG.xmp", "upper-edits"),
        ],
    );
    move_file_with(&fs, "/p/a.Jpg", "/p/b.Jpg").unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.JPG".into(), "upper-photo".into()),
            ("/p/a.JPG.xmp".into(), "upper-edits".into()),
            ("/p/a.jpg".into(), "lower-photo".into()),
            ("/p/a.jpg.xmp".into(), "lower-edits".into()),
            ("/p/b.Jpg".into(), "mixed-photo".into()),
            ("/p/b.Jpg.xmp".into(), "mixed-edits".into()),
        ]
    );

    // 4. Moving both `a.jpg` and `a.JPG` in one batch keeps each photo paired with its own sidecar
    //    even when `a.jpg` runs first and has no sidecar of its own.
    let fs = FakeFs::new(false, &[("/src/a.jpg", "lower-photo"), ("/src/a.JPG", "upper-photo"), ("/src/a.JPG.xmp", "upper-edits")]);
    move_all_guarded(
        &fs,
        &[("/src/a.jpg".into(), "/dst/a.jpg".into()), ("/src/a.JPG".into(), "/dst/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/dst/a.JPG".into(), "upper-photo".into()),
            ("/dst/a.JPG.xmp".into(), "upper-edits".into()),
            ("/dst/a.jpg".into(), "lower-photo".into()),
        ]
    );

    // 5. Full Session rename consumer (both photos catalogued) + `chain_share` full-packet check:
    //    renaming `a.jpg` leaves `a.JPG.xmp` with `a.JPG`, and `chain_share` does not treat
    //    `end.JPG.xmp` as a full sidecar belonging to `end.jpg`.
    let fs = FakeFs::new(
        false,
        &[("/p/a.jpg", "lower-photo"), ("/p/a.JPG", "upper-photo"), ("/p/a.jpg.xmp", "lower-edits"), ("/p/a.JPG.xmp", "upper-edits")],
    );
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/a.jpg")) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, "/p/a.JPG")) }).unwrap();
    let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "renamed", 1);
    assert_eq!(s.apply_rename_with(&fs, &plans).unwrap(), 1);
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.JPG".into(), "upper-photo".into()),
            ("/p/a.JPG.xmp".into(), "upper-edits".into()),
            ("/p/renamed.jpg".into(), "lower-photo".into()),
            ("/p/renamed.jpg.xmp".into(), "lower-edits".into()),
        ]
    );
    let chain_fs = FakeFs::new(false, &[("/p/end.jpg", "lower-photo"), ("/p/end.JPG", "upper-photo"), ("/p/end.JPG.xmp", "upper-edits")]);
    assert_eq!(
        chain_share(&chain_fs, "/p/start.jpg", &[("/p/mid.jpg".into(), StemShare::Promoted), ("/p/end.jpg".into(), StemShare::Owner)]),
        Some(Some(StemShare::Promoted)),
        "chain_share must not treat another photo's exact sidecar as a picked-up full packet"
    );

    // 6. Case-insensitive volume: `a.JPG` is the same file as `a.jpg`, so `a.JPG.xmp` still moves.
    let fs = FakeFs::new(true, &[("/p/a.jpg", "photo"), ("/p/a.JPG.xmp", "recased-edits")]);
    move_file_with(&fs, "/p/a.jpg", "/p/b.jpg").unwrap();
    assert_eq!(fs.listing(), vec![("/p/b.JPG.xmp".into(), "recased-edits".into()), ("/p/b.jpg".into(), "photo".into())]);
}

/// Issue #7550 follow-up v2: moving a photo with a recased full-name sidecar (such as
/// `/src/a.JPG.xmp` beside `/src/a.jpg`) must refuse before changing any files when another photo
/// at the destination owns that exact name (`/dst/a.JPG`), while still allowing case-insensitive
/// aliases of the moving photo itself and moves where the destination owner departs in the same
/// batch.
#[test]
fn recased_sidecar_move_refuses_destination_owned_by_other_photo() {
    // 1. Single move to a destination containing `/dst/a.JPG`: refused under Full and Stem naming
    //    and direct `move_file_with`, leaving every file untouched.
    for naming in [SidecarNaming::Full, SidecarNaming::Stem] {
        let fs = FakeFs::new(false, &[("/src/a.jpg", "src-photo"), ("/src/a.JPG.xmp", "src-edits"), ("/dst/a.JPG", "dst-photo")]);
        let before = fs.listing();
        let err = move_all_guarded(
            &fs,
            &[("/src/a.jpg".into(), "/dst/a.jpg".into())],
            &StemShares::new(),
            &HashMap::new(),
            &HashSet::new(),
            OccupiedPackets::Refuse(naming),
        )
        .unwrap_err();
        assert!(err.stuck.is_empty() && err.pending_sidecars.is_empty(), "{naming:?}: {err:?}");
        assert_eq!(fs.listing(), before, "{naming:?}: conflicting move must not alter files");
    }
    let fs = FakeFs::new(false, &[("/src/a.jpg", "src-photo"), ("/src/a.JPG.Xmp", "src-edits"), ("/dst/a.JPG", "dst-photo")]);
    let before = fs.listing();
    assert!(move_file_with(&fs, "/src/a.jpg", "/dst/a.jpg").is_err());
    assert_eq!(fs.listing(), before);

    // Also applies to lowercased recased sidecars (`raw.cr3.xmp` beside `raw.CR3` moving next to `raw.cr3`).
    let fs = FakeFs::new(false, &[("/src/raw.CR3", "raw-photo"), ("/src/raw.cr3.xmp", "raw-edits"), ("/dst/raw.cr3", "lower-photo")]);
    let before = fs.listing();
    assert!(
        move_all_guarded(
            &fs,
            &[("/src/raw.CR3".into(), "/dst/raw.CR3".into())],
            &StemShares::new(),
            &HashMap::new(),
            &HashSet::new(),
            OccupiedPackets::Refuse(SidecarNaming::Full),
        )
        .is_err()
    );
    assert_eq!(fs.listing(), before);

    // 2. Undo (`RefuseUnlessCopied`) also refuses if `/src/a.JPG` arrived before undoing back to `/src/a.jpg`.
    let fs = FakeFs::new(false, &[("/dst/a.jpg", "moved-photo"), ("/dst/a.JPG.xmp", "moved-edits"), ("/src/a.JPG", "new-photo")]);
    let before = fs.listing();
    assert!(
        move_all_guarded(
            &fs,
            &[("/dst/a.jpg".into(), "/src/a.jpg".into())],
            &StemShares::new(),
            &HashMap::new(),
            &HashSet::new(),
            OccupiedPackets::RefuseUnlessCopied(SidecarNaming::Full),
        )
        .is_err()
    );
    assert_eq!(fs.listing(), before);

    // 3. Batch where another photo moves to `/dst/a.JPG` in either order: refused before leaving anything moved.
    for moves in [
        vec![("/src/a.jpg".into(), "/dst/a.jpg".into()), ("/src/b.JPG".into(), "/dst/a.JPG".into())],
        vec![("/src/b.JPG".into(), "/dst/a.JPG".into()), ("/src/a.jpg".into(), "/dst/a.jpg".into())],
    ] {
        let fs = FakeFs::new(false, &[("/src/a.jpg", "a-photo"), ("/src/a.JPG.xmp", "a-edits"), ("/src/b.JPG", "b-photo")]);
        let before = fs.listing();
        let err = move_all_guarded(&fs, &moves, &StemShares::new(), &HashMap::new(), &HashSet::new(), OccupiedPackets::Refuse(SidecarNaming::Full))
            .unwrap_err();
        assert!(err.stuck.is_empty(), "{moves:?}: {err:?}");
        assert_eq!(fs.listing(), before, "{moves:?}: batch must roll back cleanly");
    }

    // 4. Batch where `/dst/a.JPG` departs to `/archive/a.JPG`: the move waits for it and succeeds.
    let fs = FakeFs::new(false, &[("/src/a.jpg", "a-photo"), ("/src/a.JPG.xmp", "a-edits"), ("/dst/a.JPG", "leaving-photo")]);
    move_all_guarded(
        &fs,
        &[("/src/a.jpg".into(), "/dst/a.jpg".into()), ("/dst/a.JPG".into(), "/archive/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(
        fs.listing(),
        vec![("/archive/a.JPG".into(), "leaving-photo".into()), ("/dst/a.JPG.xmp".into(), "a-edits".into()), ("/dst/a.jpg".into(), "a-photo".into()),]
    );

    // Batch where `/p/b.JPG` moves to `/p/a.JPG` while `/p/a.jpg` (+ `/p/a.JPG.xmp`) leaves for
    // `/p/c.jpg`: `/p/b.JPG` waits for `/p/a.JPG.xmp` to depart so it does not steal it.
    let fs = FakeFs::new(false, &[("/p/a.jpg", "a-photo"), ("/p/a.JPG.xmp", "a-edits"), ("/p/b.JPG", "b-photo")]);
    move_all_guarded(
        &fs,
        &[("/p/b.JPG".into(), "/p/a.JPG".into()), ("/p/a.jpg".into(), "/p/c.jpg".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(
        fs.listing(),
        vec![("/p/a.JPG".into(), "b-photo".into()), ("/p/c.JPG.xmp".into(), "a-edits".into()), ("/p/c.jpg".into(), "a-photo".into())]
    );

    // Same-folded-path departure (`a.jpg -> A.jpg`) while `b.JPG -> a.JPG`: `b.JPG` still waits
    // for `a.JPG.xmp` to move to `A.JPG.xmp` rather than stealing it.
    for moves in [
        vec![("/p/b.JPG".into(), "/p/a.JPG".into()), ("/p/a.jpg".into(), "/p/A.jpg".into())],
        vec![("/p/a.jpg".into(), "/p/A.jpg".into()), ("/p/b.JPG".into(), "/p/a.JPG".into())],
    ] {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "a-photo"), ("/p/a.JPG.xmp", "a-edits"), ("/p/b.JPG", "b-photo")]);
        move_all_guarded(&fs, &moves, &StemShares::new(), &HashMap::new(), &HashSet::new(), OccupiedPackets::Refuse(SidecarNaming::Full)).unwrap();
        assert_eq!(
            fs.listing(),
            vec![("/p/A.JPG.xmp".into(), "a-edits".into()), ("/p/A.jpg".into(), "a-photo".into()), ("/p/a.JPG".into(), "b-photo".into())],
            "{moves:?}"
        );
    }

    // Same-folded-path collision (`a.jpg -> a.Jpg` keeps `a.JPG.xmp` while `b.JPG -> a.JPG`):
    // refused cleanly in both batch orders with zero sidecar theft.
    for moves in [
        vec![("/p/b.JPG".into(), "/p/a.JPG".into()), ("/p/a.jpg".into(), "/p/a.Jpg".into())],
        vec![("/p/a.jpg".into(), "/p/a.Jpg".into()), ("/p/b.JPG".into(), "/p/a.JPG".into())],
    ] {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "a-photo"), ("/p/a.JPG.xmp", "a-edits"), ("/p/b.JPG", "b-photo")]);
        let before = fs.listing();
        let err = move_all_guarded(&fs, &moves, &StemShares::new(), &HashMap::new(), &HashSet::new(), OccupiedPackets::Refuse(SidecarNaming::Full))
            .unwrap_err();
        assert!(err.stuck.is_empty(), "{moves:?}: {err:?}");
        assert_eq!(fs.listing(), before, "{moves:?}");
    }

    // Cycle `[a.jpg -> b.jpg, b.JPG -> a.JPG]` in either order where `a.jpg` carries `a.JPG.xmp`: refused cleanly.
    for moves in [
        vec![("/p/a.jpg".into(), "/p/b.jpg".into()), ("/p/b.JPG".into(), "/p/a.JPG".into())],
        vec![("/p/b.JPG".into(), "/p/a.JPG".into()), ("/p/a.jpg".into(), "/p/b.jpg".into())],
    ] {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "a-photo"), ("/p/a.JPG.xmp", "a-edits"), ("/p/b.JPG", "b-photo")]);
        let before = fs.listing();
        let err = move_all_guarded(&fs, &moves, &StemShares::new(), &HashMap::new(), &HashSet::new(), OccupiedPackets::Refuse(SidecarNaming::Full))
            .unwrap_err();
        assert!(err.stuck.is_empty(), "{moves:?}: {err:?}");
        assert_eq!(fs.listing(), before, "{moves:?}");
    }

    // 5. Nearby allowed cases: case-insensitive same-folder respell and renaming the photo itself to `.JPG`.
    let fs = FakeFs::new(true, &[("/p/a.jpg", "photo"), ("/p/a.JPG.xmp", "recased-edits")]);
    move_all_guarded(
        &fs,
        &[("/p/a.jpg".into(), "/p/A.jpg".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(fs.listing(), vec![("/p/A.JPG.xmp".into(), "recased-edits".into()), ("/p/A.jpg".into(), "photo".into())]);

    let fs = FakeFs::new(false, &[("/src/a.jpg", "photo"), ("/src/a.JPG.xmp", "recased-edits")]);
    move_all_guarded(
        &fs,
        &[("/src/a.jpg".into(), "/dst/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(fs.listing(), vec![("/dst/a.JPG".into(), "photo".into()), ("/dst/a.JPG.xmp".into(), "recased-edits".into())]);
}

/// Issue #7550 follow-up v2: `Session` consumers (`apply_file_plans` on a deterministic
/// case-sensitive model volume, plus real-disk `photo.moveToFolder`) refuse placing a recased
/// full-name sidecar under another photo's exact name without altering files or catalog paths.
#[test]
fn recased_sidecar_move_to_folder_refuses_destination_owned_by_other_photo() {
    let fs = FakeFs::new(false, &[("/src/a.jpg", "src-photo"), ("/src/a.JPG.xmp", "src-edits"), ("/dst/a.JPG", "dst-photo")]);
    let before = fs.listing();
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    let src_model = "/src/a.jpg".replace('/', std::path::MAIN_SEPARATOR_STR);
    let dst_model = "/dst/a.jpg".replace('/', std::path::MAIN_SEPARATOR_STR);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/src/a.jpg")) }).unwrap();
    let plan = RenamePlan { id: 1, from: "a.jpg".into(), to: "a.jpg".into(), from_path: Some(src_model.clone()), to_path: Some(dst_model) };
    let err = s.apply_file_plans(&fs, &[plan], &|_| "Move 1 Photo".into()).unwrap_err().to_string();
    assert!(err.contains("another photo's name"), "expected destination-owner refusal, got: {err}");
    assert_eq!(fs.listing(), before);
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: src_model });

    let root = crate::tests::TestDir::new("7550-dst-owner");
    let (src, dst) = (root.join("src"), root.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let (src_photo, src_xmp, dst_other) = (src.join("a.jpg"), src.join("a.JPG.xmp"), dst.join("a.JPG"));
    std::fs::write(&src_photo, b"src-photo").unwrap();
    std::fs::write(&src_xmp, b"src-edits").unwrap();
    std::fs::write(&dst_other, b"dst-photo").unwrap();
    let before = files_under(&root);
    let case_sensitive = !dst.join("a.jpg").exists();
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &src_photo.to_string_lossy())) }).unwrap();
    let err = s.execute("photo.moveToFolder", &serde_json::json!({"ids": [1], "folder": dst})).unwrap_err().to_string();
    if case_sensitive {
        assert!(err.contains("another photo's name"), "expected destination-owner refusal on case-sensitive disk, got: {err}");
    }
    assert_eq!(files_under(&root), before, "moveToFolder refusal must leave all files intact");
}

/// Deterministic model of a case-sensitive volume where a set of distinct directory entries share
/// one inode (`same_file == true`, while `same_entry == false` because both names are listed).
struct HardLinkModel {
    fs: FakeFs,
    linked: Vec<String>,
}

impl MoveFs for HardLinkModel {
    fn exists(&self, p: &Path) -> bool {
        self.fs.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.fs.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        if self.fs.same_file(a, b) {
            return true;
        }
        let (na, nb) = (FakeFs::norm(a), FakeFs::norm(b));
        self.fs.exists(a) && self.fs.exists(b) && self.linked.contains(&na) && self.linked.contains(&nb)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.rename_no_replace(a, b)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.respell(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        self.fs.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        self.fs.stem_sibling(sidecar)
    }
    fn listed(&self, p: &Path) -> bool {
        self.fs.listed(p)
    }
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        let prefix = format!("{}/", FakeFs::norm(dir));
        let names: Vec<_> =
            self.fs.listing().into_iter().filter_map(|(p, _)| p.strip_prefix(&prefix).filter(|n| !n.contains('/')).map(Into::into)).collect();
        (names.len() <= budget).then_some(names)
    }
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        self.fs.packet_version(path)
    }
}

/// Issue #7550 follow-up v2: deterministic cross-platform coverage that `StemShare::UncopiedAlone`
/// removes every hard-linked sidecar copy (same inode, distinct directory entries) both directly
/// and through `ListedSources`.
#[test]
fn uncopied_alone_removes_hard_linked_sidecar_copies_in_model_volume() {
    let model = HardLinkModel {
        fs: FakeFs::new(
            false,
            &[
                ("/p/a.raw", "R"),
                ("/p/a.XMP", "shared"),
                ("/p/a.xmp", "shared"),
                ("/p/c.jpg", "J"),
                ("/p/c.jpg.XMP", "shared"),
                ("/p/c.jpg.xmp", "shared"),
                ("/p/c.JPG.xmp", "shared"),
            ],
        ),
        linked: vec!["/p/c.jpg.XMP".into(), "/p/c.jpg.xmp".into(), "/p/c.JPG.xmp".into()],
    };
    assert!(model.same_file(Path::new("/p/c.jpg.XMP"), Path::new("/p/c.jpg.xmp")));
    assert!(!model.same_entry(Path::new("/p/c.jpg.XMP"), Path::new("/p/c.jpg.xmp")));
    assert!(model.same_file(Path::new("/p/c.jpg.XMP"), Path::new("/p/c.JPG.xmp")));
    assert!(!model.same_entry(Path::new("/p/c.jpg.XMP"), Path::new("/p/c.JPG.xmp")));

    move_file_shared(&model, "/p/c.jpg", "/p/a.jpg", StemShare::UncopiedAlone).unwrap();
    assert_eq!(
        model.fs.listing(),
        vec![
            ("/p/a.XMP".into(), "shared".into()),
            ("/p/a.jpg".into(), "J".into()),
            ("/p/a.raw".into(), "R".into()),
            ("/p/a.xmp".into(), "shared".into())
        ],
        "all hard-linked sidecar copies must be removed"
    );

    let mut files: Vec<(String, String)> = vec![
        ("/p/a.raw".into(), "R".into()),
        ("/p/a.XMP".into(), "shared".into()),
        ("/p/a.xmp".into(), "shared".into()),
        ("/p/c.jpg".into(), "J".into()),
        ("/p/c.jpg.XMP".into(), "shared".into()),
        ("/p/c.jpg.xmp".into(), "shared".into()),
    ];
    let mut moves = vec![("/p/c.jpg".to_string(), "/p/a.jpg".to_string())];
    for i in 0..super::fs::LIST_FOLDER_AT {
        let src = format!("/p/extra_{i:02}.jpg");
        let dst = format!("/p/moved_{i:02}.jpg");
        files.push((src.clone(), "P".into()));
        moves.push((src, dst));
    }
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let model = HardLinkModel { fs: FakeFs::new(false, &refs), linked: vec!["/p/c.jpg.XMP".into(), "/p/c.jpg.xmp".into()] };
    let listed_check = ListedSources::new(&model, &moves);
    assert!(!listed_check.same_entry(Path::new("/p/c.jpg.XMP"), Path::new("/p/c.jpg.xmp")));
    let mut shares = StemShares::new();
    shares.insert(share_key(&moves[0].0, &moves[0].1), StemShare::UncopiedAlone);
    move_all_guarded(&model, &moves, &shares, &HashMap::new(), &HashSet::new(), OccupiedPackets::RefuseUnlessCopied(SidecarNaming::Stem)).unwrap();
    assert!(!model.exists(Path::new("/p/c.jpg.XMP")) && !model.exists(Path::new("/p/c.jpg.xmp")));
    assert!(model.is_file(Path::new("/p/a.jpg")) && model.is_file(Path::new("/p/a.XMP")) && model.is_file(Path::new("/p/a.xmp")));
}

/// Issue #7550 follow-up v2: on a case-sensitive Unix volume, two hard-linked directory entries
/// (`c.jpg.XMP` and `c.jpg.xmp`) share one inode (`same_file == true`) but are distinct entries.
/// Undoing a `DemotedAlone` copy (`StemShare::UncopiedAlone`) must remove both copies rather than
/// dropping the second entry as an alias and leaving it behind.
#[cfg(unix)]
#[test]
fn uncopied_alone_removes_hard_linked_sidecar_copies_on_case_sensitive_volume() {
    let base = crate::tests::TestDir::new("7550-hardlink-uncopy");
    let probe = base.join("case-probe.XMP");
    std::fs::write(&probe, b"p").unwrap();
    let case_sensitive = !base.join("case-probe.xmp").exists();
    std::fs::remove_file(&probe).unwrap();
    if !case_sensitive {
        lightcraft_testkit::skip!(System, "the temporary folder folds letter case");
        return;
    }

    let direct = base.join("direct");
    std::fs::create_dir_all(&direct).unwrap();
    let p = |name: &str| direct.join(name);
    std::fs::write(p("a.raw"), b"R").unwrap();
    std::fs::write(p("a.XMP"), b"shared").unwrap();
    std::fs::write(p("a.xmp"), b"shared").unwrap();
    std::fs::write(p("c.jpg"), b"J").unwrap();
    std::fs::write(p("c.jpg.XMP"), b"shared").unwrap();
    std::fs::hard_link(p("c.jpg.XMP"), p("c.jpg.xmp")).unwrap();
    std::fs::hard_link(p("c.jpg.XMP"), p("c.JPG.xmp")).unwrap();
    assert!(RealFs.same_file(&p("c.jpg.XMP"), &p("c.jpg.xmp")));
    assert!(RealFs.same_file(&p("c.jpg.XMP"), &p("c.JPG.xmp")));

    let c_jpg = p("c.jpg").to_string_lossy().into_owned();
    let a_jpg = p("a.jpg").to_string_lossy().into_owned();
    move_file_shared(&RealFs, &c_jpg, &a_jpg, StemShare::UncopiedAlone).unwrap();

    let mut names: Vec<String> = std::fs::read_dir(&direct).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, vec!["a.XMP", "a.jpg", "a.raw", "a.xmp"], "all hard-linked sidecar copies must be removed");

    // Also through `ListedSources` (batch with >= `LIST_FOLDER_AT` photos leaving the folder).
    let listed = base.join("listed");
    std::fs::create_dir_all(&listed).unwrap();
    let p = |name: &str| listed.join(name);
    std::fs::write(p("a.raw"), b"R").unwrap();
    std::fs::write(p("a.XMP"), b"shared").unwrap();
    std::fs::write(p("a.xmp"), b"shared").unwrap();
    std::fs::write(p("c.jpg"), b"J").unwrap();
    std::fs::write(p("c.jpg.XMP"), b"shared").unwrap();
    std::fs::hard_link(p("c.jpg.XMP"), p("c.jpg.xmp")).unwrap();
    let mut moves = vec![(p("c.jpg").to_string_lossy().into_owned(), p("a.jpg").to_string_lossy().into_owned())];
    for i in 0..super::fs::LIST_FOLDER_AT {
        let src = p(&format!("extra_{i:02}.jpg"));
        let dst = p(&format!("moved_{i:02}.jpg"));
        std::fs::write(&src, b"P").unwrap();
        moves.push((src.to_string_lossy().into_owned(), dst.to_string_lossy().into_owned()));
    }
    let mut shares = StemShares::new();
    shares.insert(share_key(&moves[0].0, &moves[0].1), StemShare::UncopiedAlone);
    move_all_guarded(&RealFs, &moves, &shares, &HashMap::new(), &HashSet::new(), OccupiedPackets::RefuseUnlessCopied(SidecarNaming::Stem)).unwrap();
    assert!(!p("c.jpg.XMP").exists() && !p("c.jpg.xmp").exists(), "ListedSources must remove both hard-linked copies");
    assert!(p("a.jpg").is_file() && p("a.XMP").is_file() && p("a.xmp").is_file());
}

/// Deterministic wrapper around [`FakeFs`] that also implements [`MoveFs::list_dir`] and counts
/// listings, so tests can exercise [`ListedSources`] deterministically across all platforms.
struct ListedModel {
    fs: FakeFs,
    listings: std::cell::Cell<usize>,
}

impl ListedModel {
    fn new(ci: bool, files: &[(&str, &str)]) -> Self {
        Self { fs: FakeFs::new(ci, files), listings: std::cell::Cell::new(0) }
    }
}

impl MoveFs for ListedModel {
    fn exists(&self, p: &Path) -> bool {
        self.fs.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.fs.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.fs.same_file(a, b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.rename_no_replace(a, b)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.respell(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        self.fs.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        self.fs.stem_sibling(sidecar)
    }
    fn listed(&self, p: &Path) -> bool {
        self.fs.listed(p)
    }
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        self.listings.set(self.listings.get() + 1);
        let prefix = format!("{}/", FakeFs::norm(dir));
        let names: Vec<_> =
            self.fs.listing().into_iter().filter_map(|(p, _)| p.strip_prefix(&prefix).filter(|n| !n.contains('/')).map(Into::into)).collect();
        (names.len() <= budget).then_some(names)
    }
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        self.fs.packet_version(path)
    }
}

/// Issue #7550 follow-up v5: moving `a.jpg` and `a.JPG.xmp` into an empty folder on a
/// case-sensitive volume and then adding a distinct `a.JPG` outside the app must refuse Undo
/// before moving any files (both via the catalog path and through `ListedSources` directory
/// listings) instead of silently reassigning `a.JPG.xmp` to the newcomer.
#[test]
fn undo_refuses_when_newcomer_claims_carried_recased_sidecar() {
    let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);

    // 1. Catalog path on deterministic case-sensitive FakeFs (single photo, Full and Stem naming).
    for naming in [SidecarNaming::Full, SidecarNaming::Stem] {
        let fs = FakeFs::new(false, &[("/src/a.jpg", "orig-photo"), ("/src/a.JPG.xmp", "orig-edits")]);
        let mut s = Session::new();
        s.xmp.naming = naming;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/src/a.jpg")) }).unwrap();
        let plan =
            RenamePlan { id: 1, from: "a.jpg".into(), to: "a.jpg".into(), from_path: Some(sep("/src/a.jpg")), to_path: Some(sep("/dst/a.jpg")) };
        assert_eq!(s.apply_file_plans(&fs, &[plan], &|_| "Move 1 Photo".into()).unwrap(), 1);
        assert_eq!(fs.listing(), vec![("/dst/a.JPG.xmp".into(), "orig-edits".into()), ("/dst/a.jpg".into(), "orig-photo".into())]);

        // Add a distinct `a.JPG` in `/dst` outside the app.
        fs.files.borrow_mut().push(("/dst/a.JPG".into(), b"newcomer".to_vec()));
        let before_undo = fs.listing();
        let renames_before = fs.renames.get();
        let err = s.undo_step_with(&fs).unwrap_err().to_string();
        assert!(err.contains("another photo"), "{naming:?}: expected ownership conflict error, got: {err}");
        assert_eq!(fs.renames.get(), renames_before, "{naming:?}: Undo must refuse before moving anything");
        assert_eq!(fs.listing(), before_undo, "{naming:?}: files must stay untouched");
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: sep("/dst/a.jpg") });
        assert_eq!((s.undo.len(), s.redo.len()), (1, 0), "{naming:?}: Undo step must remain queued");

        // Removing the newcomer unblocks Undo and returns both photo and sidecar.
        fs.remove_file(Path::new("/dst/a.JPG")).unwrap();
        s.undo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), vec![("/src/a.JPG.xmp".into(), "orig-edits".into()), ("/src/a.jpg".into(), "orig-photo".into())]);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: sep("/src/a.jpg") });

        // Adding a newcomer at `/src/a.JPG` similarly refuses Redo before moving anything.
        fs.files.borrow_mut().push(("/src/a.JPG".into(), b"src-newcomer".to_vec()));
        let before_redo = fs.listing();
        let renames_before_redo = fs.renames.get();
        let err = s.redo_step_with(&fs).unwrap_err().to_string();
        assert!(err.contains("another photo"), "{naming:?}: expected Redo ownership conflict, got: {err}");
        assert_eq!(fs.renames.get(), renames_before_redo, "{naming:?}: Redo must refuse before moving anything");
        assert_eq!(fs.listing(), before_redo);
        assert_eq!((s.undo.len(), s.redo.len()), (0, 1));

        // Removing `/src/a.JPG` lets Redo succeed cleanly.
        fs.remove_file(Path::new("/src/a.JPG")).unwrap();
        s.redo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), vec![("/dst/a.JPG.xmp".into(), "orig-edits".into()), ("/dst/a.jpg".into(), "orig-photo".into())]);
    }

    // 2. Lowercased recased sidecar (`raw.cr3.xmp` beside `raw.CR3`) also refuses Undo when `raw.cr3` arrives.
    let fs = FakeFs::new(false, &[("/src/raw.CR3", "raw-photo"), ("/src/raw.cr3.xmp", "raw-edits")]);
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/src/raw.CR3")) }).unwrap();
    let plan =
        RenamePlan { id: 1, from: "raw.CR3".into(), to: "raw.CR3".into(), from_path: Some(sep("/src/raw.CR3")), to_path: Some(sep("/dst/raw.CR3")) };
    s.apply_file_plans(&fs, &[plan], &|_| "Move 1 Photo".into()).unwrap();
    fs.files.borrow_mut().push(("/dst/raw.cr3".into(), b"newcomer-raw".to_vec()));
    let renames_before = fs.renames.get();
    assert!(s.undo_step_with(&fs).is_err());
    assert_eq!(fs.renames.get(), renames_before);

    // 3. Negative control: when the forward move carried NO `a.JPG.xmp`, adding `a.JPG` + `a.JPG.xmp`
    //    outside the app later must NOT block Undo (the sidecar belongs to the newcomer).
    let fs = FakeFs::new(false, &[("/src/a.jpg", "orig-photo")]);
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/src/a.jpg")) }).unwrap();
    let plan = RenamePlan { id: 1, from: "a.jpg".into(), to: "a.jpg".into(), from_path: Some(sep("/src/a.jpg")), to_path: Some(sep("/dst/a.jpg")) };
    s.apply_file_plans(&fs, &[plan], &|_| "Move 1 Photo".into()).unwrap();
    fs.files.borrow_mut().push(("/dst/a.JPG".into(), b"newcomer".to_vec()));
    fs.files.borrow_mut().push(("/dst/a.JPG.xmp".into(), b"newcomer-edits".to_vec()));
    s.undo_step_with(&fs).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/dst/a.JPG".into(), "newcomer".into()),
            ("/dst/a.JPG.xmp".into(), "newcomer-edits".into()),
            ("/src/a.jpg".into(), "orig-photo".into()),
        ]
    );

    // 4. Case-insensitive volume: moving `a.jpg` + `a.JPG.xmp` -> `/dst/` and undoing/redoing
    //    must not falsely flag `a.JPG` as a distinct newcomer (`same_entry == true`).
    let fs = FakeFs::new(true, &[("/src/a.jpg", "ci-photo"), ("/src/a.JPG.xmp", "ci-edits")]);
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/src/a.jpg")) }).unwrap();
    let plan = RenamePlan { id: 1, from: "a.jpg".into(), to: "a.jpg".into(), from_path: Some(sep("/src/a.jpg")), to_path: Some(sep("/dst/a.jpg")) };
    s.apply_file_plans(&fs, &[plan], &|_| "Move 1 Photo".into()).unwrap();
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), vec![("/src/a.JPG.xmp".into(), "ci-edits".into()), ("/src/a.jpg".into(), "ci-photo".into())]);
    s.redo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), vec![("/dst/a.JPG.xmp".into(), "ci-edits".into()), ("/dst/a.jpg".into(), "ci-photo".into())]);
}

/// Issue #7550 follow-up v5: exercise the same newcomer ownership conflict through `ListedSources`
/// directory listings and through the real-disk `photo.moveToFolder` / `edit.undo` / `edit.redo`
/// catalog path (single and `LIST_FOLDER_AT` batch).
#[test]
fn undo_refuses_when_newcomer_claims_carried_recased_sidecar_in_listed_and_catalog_moves() {
    let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);

    // 1. Directory listings path (`ListedSources` with >= `LIST_FOLDER_AT` photos) through `Session`:
    //    when a newcomer `a.JPG` arrives in `dst`, Undo must list `dst` and refuse BEFORE moving
    //    ANY photo in the batch. Use real empty directories so `unaliased_folders` identifies both
    //    folders on every OS while keeping the file contents deterministic in `ListedModel`.
    let listed_root = crate::tests::TestDir::new("7550-undo-listed-model");
    let (src_dir, dst_dir) = (listed_root.join("src"), listed_root.join("dst"));
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    let src_p = |name: &str| src_dir.join(name).to_string_lossy().replace('\\', "/");
    let dst_p = |name: &str| dst_dir.join(name).to_string_lossy().replace('\\', "/");
    let mut init_files: Vec<(String, String)> = vec![(src_p("a.jpg"), "orig-photo".into()), (src_p("a.JPG.xmp"), "orig-edits".into())];
    let mut plans = vec![RenamePlan {
        id: 1,
        from: "a.jpg".into(),
        to: "a.jpg".into(),
        from_path: Some(sep(&src_p("a.jpg"))),
        to_path: Some(sep(&dst_p("a.jpg"))),
    }];
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &src_p("a.jpg"))) }).unwrap();
    for i in 0..super::fs::LIST_FOLDER_AT {
        let id = (i + 2) as u64;
        let name = format!("p{i:02}.jpg");
        let src = src_p(&name);
        let dst = dst_p(&name);
        init_files.push((src.clone(), format!("photo-{i}")));
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(id, &src)) }).unwrap();
        plans.push(RenamePlan { id, from: name.clone(), to: name, from_path: Some(sep(&src)), to_path: Some(sep(&dst)) });
    }
    let refs: Vec<(&str, &str)> = init_files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let model = ListedModel::new(false, &refs);
    assert_eq!(s.apply_file_plans(&model, &plans, &|n| format!("Move {n} Photos")).unwrap(), plans.len());
    assert!(model.listings.get() >= 1, "forward batch must use ListedSources");
    model.fs.files.borrow_mut().push((dst_p("a.JPG"), b"newcomer".to_vec()));
    let before_undo = model.fs.listing();
    let listings_before = model.listings.get();
    let renames_before = model.fs.renames.get();
    let err = s.undo_step_with(&model).unwrap_err().to_string();
    assert!(err.contains("another photo"), "ListedSources Undo conflict error: {err}");
    assert!(model.listings.get() > listings_before, "Undo batch must exercise ListedSources directory listing");
    assert_eq!(model.fs.renames.get(), renames_before, "ListedSources Undo must refuse before moving any photo in the batch");
    assert_eq!(model.fs.listing(), before_undo);
    for pl in &plans {
        assert_eq!(s.catalog.photo(PhotoId(pl.id)).unwrap().source, Source::File { path: pl.to_path.clone().unwrap() });
    }
    model.fs.remove_file(Path::new(&dst_p("a.JPG"))).unwrap();
    s.undo_step_with(&model).unwrap();
    assert!(model.fs.is_file(Path::new(&src_p("a.jpg"))) && model.fs.is_file(Path::new(&src_p("a.JPG.xmp"))));
    assert!(!model.fs.exists(Path::new(&dst_p("a.jpg"))) && !model.fs.exists(Path::new(&dst_p("a.JPG.xmp"))));

    // 2. Real-disk `photo.moveToFolder` + `edit.undo` + `edit.redo` (single and ListedSources batch)
    //    on case-sensitive volumes.
    let root = crate::tests::TestDir::new("7550-undo-newcomer");
    let probe = root.join("case-probe.JPG");
    std::fs::write(&probe, b"p").unwrap();
    let case_sensitive = !root.join("case-probe.jpg").exists();
    std::fs::remove_file(&probe).unwrap();
    if case_sensitive {
        for batch_extra in [0usize, super::fs::LIST_FOLDER_AT] {
            let sub = root.join(format!("batch-{batch_extra}"));
            let (src, dst) = (sub.join("src"), sub.join("dst"));
            std::fs::create_dir_all(&src).unwrap();
            std::fs::create_dir_all(&dst).unwrap();
            std::fs::write(src.join("a.jpg"), b"orig-photo").unwrap();
            std::fs::write(src.join("a.JPG.xmp"), b"orig-edits").unwrap();
            let mut s = Session::new();
            s.xmp.naming = SidecarNaming::Full;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &src.join("a.jpg").to_string_lossy())) }).unwrap();
            let mut ids = vec![1u64];
            for i in 0..batch_extra {
                let id = (i + 2) as u64;
                let p = src.join(format!("p{i:02}.jpg"));
                std::fs::write(&p, format!("p-{i}")).unwrap();
                s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(id, &p.to_string_lossy())) }).unwrap();
                ids.push(id);
            }
            s.execute("photo.moveToFolder", &serde_json::json!({"ids": ids, "folder": dst})).unwrap();
            std::fs::write(dst.join("a.JPG"), b"newcomer").unwrap();
            let before_undo = files_under(&sub);
            let err = s.execute("edit.undo", &serde_json::json!({})).unwrap_err().to_string();
            assert!(err.contains("another photo"), "real-disk batch_extra={batch_extra}: {err}");
            assert_eq!(files_under(&sub), before_undo, "real-disk Undo refusal must leave all files untouched");
            assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: dst.join("a.jpg").to_string_lossy().into_owned() });

            std::fs::remove_file(dst.join("a.JPG")).unwrap();
            s.execute("edit.undo", &serde_json::json!({})).unwrap();
            assert!(src.join("a.jpg").is_file() && src.join("a.JPG.xmp").is_file());
            assert!(!dst.join("a.jpg").exists() && !dst.join("a.JPG.xmp").exists());
            s.execute("edit.redo", &serde_json::json!({})).unwrap();
            assert!(dst.join("a.jpg").is_file() && dst.join("a.JPG.xmp").is_file());
        }
    }
}

/// Issue #7550 follow-up v5: on a case-insensitive volume, a case-only rename (`a.jpg` -> `A.jpg`)
/// deduplicates aliases of the same directory entry so `a.JPG.xmp` keeps its listed extension
/// spelling (`A.JPG.xmp`) through Rename, Undo, and Redo (both directly and through
/// `ListedSources`), while distinct hard links on a case-sensitive volume are both retained.
#[test]
fn case_insensitive_case_only_rename_preserves_listed_recased_spelling_and_hard_links() {
    let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);

    // 1. Case-insensitive Session rename + Undo + Redo keeps `A.JPG.xmp` spelling.
    let fs = FakeFs::new(true, &[("/p/a.jpg", "photo"), ("/p/a.JPG.xmp", "recased-edits")]);
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/a.jpg")) }).unwrap();
    let plan = RenamePlan { id: 1, from: "a.jpg".into(), to: "A.jpg".into(), from_path: Some(sep("/p/a.jpg")), to_path: Some(sep("/p/A.jpg")) };
    s.apply_rename_with(&fs, &[plan]).unwrap();
    assert_eq!(fs.listing(), vec![("/p/A.JPG.xmp".into(), "recased-edits".into()), ("/p/A.jpg".into(), "photo".into())]);
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), vec![("/p/a.JPG.xmp".into(), "recased-edits".into()), ("/p/a.jpg".into(), "photo".into())]);
    s.redo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), vec![("/p/A.JPG.xmp".into(), "recased-edits".into()), ("/p/A.jpg".into(), "photo".into())]);

    // Also preserve `.Xmp` and lowercased `r.cr3.xmp` across case-only rename + Undo + Redo.
    let fs = FakeFs::new(true, &[("/p/a.jpg", "A"), ("/p/a.Xmp", "title"), ("/p/r.CR3", "R"), ("/p/r.cr3.xmp", "lower-ext")]);
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/a.jpg")) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, "/p/r.CR3")) }).unwrap();
    let plans = vec![
        RenamePlan { id: 1, from: "a.jpg".into(), to: "A.jpg".into(), from_path: Some(sep("/p/a.jpg")), to_path: Some(sep("/p/A.jpg")) },
        RenamePlan { id: 2, from: "r.CR3".into(), to: "R.CR3".into(), from_path: Some(sep("/p/r.CR3")), to_path: Some(sep("/p/R.CR3")) },
    ];
    s.apply_rename_with(&fs, &plans).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/A.Xmp".into(), "title".into()),
            ("/p/A.jpg".into(), "A".into()),
            ("/p/R.CR3".into(), "R".into()),
            ("/p/R.cr3.xmp".into(), "lower-ext".into())
        ]
    );
    s.undo_step_with(&fs).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.Xmp".into(), "title".into()),
            ("/p/a.jpg".into(), "A".into()),
            ("/p/r.CR3".into(), "R".into()),
            ("/p/r.cr3.xmp".into(), "lower-ext".into())
        ]
    );
    s.redo_step_with(&fs).unwrap();
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/A.Xmp".into(), "title".into()),
            ("/p/A.jpg".into(), "A".into()),
            ("/p/R.CR3".into(), "R".into()),
            ("/p/R.cr3.xmp".into(), "lower-ext".into())
        ]
    );

    // 2. Case-insensitive ListedSources batch (>= LIST_FOLDER_AT) preserves `A.JPG.xmp` through Undo/Redo.
    let mut files = vec![("/p/a.jpg".to_string(), "photo".to_string()), ("/p/a.JPG.xmp".to_string(), "recased-edits".to_string())];
    let mut plans =
        vec![RenamePlan { id: 1, from: "a.jpg".into(), to: "A.jpg".into(), from_path: Some(sep("/p/a.jpg")), to_path: Some(sep("/p/A.jpg")) }];
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/a.jpg")) }).unwrap();
    for i in 0..super::fs::LIST_FOLDER_AT {
        let id = (i + 2) as u64;
        let from = format!("/p/e{i:02}.jpg");
        let to = format!("/p/E{i:02}.jpg");
        files.push((from.clone(), format!("p-{i}")));
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(id, &from)) }).unwrap();
        plans.push(RenamePlan { id, from: format!("e{i:02}.jpg"), to: format!("E{i:02}.jpg"), from_path: Some(sep(&from)), to_path: Some(sep(&to)) });
    }
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let model = ListedModel::new(true, &refs);
    s.apply_rename_with(&model, &plans).unwrap();
    assert!(model.listings.get() >= 1);
    assert!(model.listed(Path::new("/p/A.JPG.xmp")) && !model.listed(Path::new("/p/A.jpg.xmp")), "{:?}", model.fs.listing());
    s.undo_step_with(&model).unwrap();
    assert!(model.listed(Path::new("/p/a.JPG.xmp")) && !model.listed(Path::new("/p/a.jpg.xmp")), "{:?}", model.fs.listing());
    s.redo_step_with(&model).unwrap();
    assert!(model.listed(Path::new("/p/A.JPG.xmp")) && !model.listed(Path::new("/p/A.jpg.xmp")), "{:?}", model.fs.listing());

    // 3. Distinct hard links (`a.JPG.xmp` and `a.jpg.xmp` sharing one inode on a case-sensitive volume)
    //    are BOTH retained and moved across Rename, Undo, and Redo (direct and ListedSources).
    let model = HardLinkModel {
        fs: FakeFs::new(false, &[("/p/a.jpg", "photo"), ("/p/a.JPG.xmp", "shared"), ("/p/a.jpg.xmp", "shared")]),
        linked: vec!["/p/a.JPG.xmp".into(), "/p/a.jpg.xmp".into(), "/p/A.JPG.xmp".into(), "/p/A.jpg.xmp".into()],
    };
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/a.jpg")) }).unwrap();
    let plan = RenamePlan { id: 1, from: "a.jpg".into(), to: "A.jpg".into(), from_path: Some(sep("/p/a.jpg")), to_path: Some(sep("/p/A.jpg")) };
    s.apply_rename_with(&model, &[plan]).unwrap();
    assert_eq!(
        model.fs.listing(),
        vec![("/p/A.JPG.xmp".into(), "shared".into()), ("/p/A.jpg".into(), "photo".into()), ("/p/A.jpg.xmp".into(), "shared".into())]
    );
    s.undo_step_with(&model).unwrap();
    assert_eq!(
        model.fs.listing(),
        vec![("/p/a.JPG.xmp".into(), "shared".into()), ("/p/a.jpg".into(), "photo".into()), ("/p/a.jpg.xmp".into(), "shared".into())]
    );
    s.redo_step_with(&model).unwrap();
    assert_eq!(
        model.fs.listing(),
        vec![("/p/A.JPG.xmp".into(), "shared".into()), ("/p/A.jpg".into(), "photo".into()), ("/p/A.jpg.xmp".into(), "shared".into())]
    );

    // Also through `ListedSources` (>= `LIST_FOLDER_AT` photos in one folder) with distinct hard links.
    let mut files = vec![
        ("/p/a.jpg".to_string(), "photo".to_string()),
        ("/p/a.JPG.xmp".to_string(), "shared".to_string()),
        ("/p/a.jpg.xmp".to_string(), "shared".to_string()),
    ];
    let mut plans =
        vec![RenamePlan { id: 1, from: "a.jpg".into(), to: "A.jpg".into(), from_path: Some(sep("/p/a.jpg")), to_path: Some(sep("/p/A.jpg")) }];
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/a.jpg")) }).unwrap();
    for i in 0..super::fs::LIST_FOLDER_AT {
        let id = (i + 2) as u64;
        let from = format!("/p/e{i:02}.jpg");
        let to = format!("/p/E{i:02}.jpg");
        files.push((from.clone(), format!("p-{i}")));
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(id, &from)) }).unwrap();
        plans.push(RenamePlan { id, from: format!("e{i:02}.jpg"), to: format!("E{i:02}.jpg"), from_path: Some(sep(&from)), to_path: Some(sep(&to)) });
    }
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let model = HardLinkModel {
        fs: FakeFs::new(false, &refs),
        linked: vec!["/p/a.JPG.xmp".into(), "/p/a.jpg.xmp".into(), "/p/A.JPG.xmp".into(), "/p/A.jpg.xmp".into()],
    };
    s.apply_rename_with(&model, &plans).unwrap();
    assert!(model.is_file(Path::new("/p/A.JPG.xmp")) && model.is_file(Path::new("/p/A.jpg.xmp")));
    s.undo_step_with(&model).unwrap();
    assert!(model.is_file(Path::new("/p/a.JPG.xmp")) && model.is_file(Path::new("/p/a.jpg.xmp")));
    s.redo_step_with(&model).unwrap();
    assert!(model.is_file(Path::new("/p/A.JPG.xmp")) && model.is_file(Path::new("/p/A.jpg.xmp")));
}

/// Issue #7550 staying-photo protection: a single move (or batch move) arriving at `/p/a.JPG`
/// must refuse when a staying photo (`/p/a.jpg` or `/p/a.Jpg`) recognizes an existing exact-name
/// full sidecar (`/p/a.JPG.xmp`, `.Xmp`, or `.XMP`) through a recased extension, while continuing
/// to allow the moving photo itself to change case, owners that leave earlier in the batch, and
/// orphan sidecars. Also verifies clean rollback and failed-rollback stranding for earlier batch
/// moves when a later move is refused by a staying owner.
#[test]
fn single_move_refuses_taking_staying_photos_recased_sidecar() {
    let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);

    // 1. Single rename `/p/x.JPG -> /p/a.JPG` while `/p/a.jpg` and `/p/a.JPG.xmp` stay in place:
    //    refused before moving anything under Refuse(Full), Refuse(Stem), RefuseUnlessCopied(Full),
    //    and Session::apply_rename_with.
    for occupied in [
        OccupiedPackets::Refuse(SidecarNaming::Full),
        OccupiedPackets::Refuse(SidecarNaming::Stem),
        OccupiedPackets::RefuseUnlessCopied(SidecarNaming::Full),
    ] {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "stay-photo"), ("/p/a.JPG.xmp", "stay-edits"), ("/p/x.JPG", "moving-photo")]);
        let before = fs.listing();
        let renames_before = fs.renames.get();
        let err = move_all_guarded(&fs, &[("/p/x.JPG".into(), "/p/a.JPG".into())], &StemShares::new(), &HashMap::new(), &HashSet::new(), occupied)
            .unwrap_err();
        assert!(err.stuck.is_empty() && err.pending_sidecars.is_empty(), "{occupied:?}: {err:?}");
        assert_eq!(fs.renames.get(), renames_before, "{occupied:?}: must refuse before moving anything");
        assert_eq!(fs.listing(), before, "{occupied:?}: no files may change");
    }

    // Through Session::apply_rename_with (real user command path).
    let fs = FakeFs::new(false, &[("/p/a.jpg", "stay-photo"), ("/p/a.JPG.xmp", "stay-edits"), ("/p/x.JPG", "moving-photo")]);
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/a.jpg")) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, "/p/x.JPG")) }).unwrap();
    let before = fs.listing();
    let plan = RenamePlan { id: 2, from: "x.JPG".into(), to: "a.JPG".into(), from_path: Some(sep("/p/x.JPG")), to_path: Some(sep("/p/a.JPG")) };
    assert!(s.apply_rename_with(&fs, &[plan]).is_err());
    assert_eq!(fs.listing(), before);
    assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().source, Source::File { path: sep("/p/x.JPG") });

    // 2. Title-case `.Xmp`, uppercase `.XMP`, and lowercased photo extension (`raw.cr3.xmp` beside `raw.CR3`).
    for (stay_photo, stay_sc, from, to) in [
        ("/p/a.jpg", "/p/a.JPG.Xmp", "/p/x.JPG", "/p/a.JPG"),
        ("/p/a.jpg", "/p/a.JPG.XMP", "/p/x.JPG", "/p/a.JPG"),
        ("/p/raw.CR3", "/p/raw.cr3.xmp", "/p/x.cr3", "/p/raw.cr3"),
    ] {
        let fs = FakeFs::new(false, &[(stay_photo, "stay"), (stay_sc, "edits"), (from, "moving")]);
        let before = fs.listing();
        let err = move_all_guarded(
            &fs,
            &[(from.into(), to.into())],
            &StemShares::new(),
            &HashMap::new(),
            &HashSet::new(),
            OccupiedPackets::Refuse(SidecarNaming::Full),
        )
        .unwrap_err();
        assert!(err.stuck.is_empty(), "{stay_sc}: {err:?}");
        assert_eq!(fs.listing(), before, "{stay_sc}: no files may change");
    }

    // 3. Mixed-case staying photo (`/p/a.Jpg` with `/p/a.JPG.xmp`) caught via directory listing.
    let model = ListedModel::new(false, &[("/p/a.Jpg", "stay-mixed"), ("/p/a.JPG.xmp", "mixed-edits"), ("/p/x.JPG", "moving")]);
    let before = model.fs.listing();
    let err = move_all_guarded(
        &model,
        &[("/p/x.JPG".into(), "/p/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap_err();
    assert!(err.stuck.is_empty(), "mixed-case staying photo: {err:?}");
    assert_eq!(model.fs.listing(), before);

    // 4. Nearby allowed cases:
    //    (a) Moving photo itself changes extension case (`/p/a.jpg -> /p/a.JPG`) while `/p/a.JPG.xmp` stays its own.
    let fs = FakeFs::new(false, &[("/p/a.jpg", "self-photo"), ("/p/a.JPG.xmp", "self-edits")]);
    move_all_guarded(
        &fs,
        &[("/p/a.jpg".into(), "/p/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(fs.listing(), vec![("/p/a.JPG".into(), "self-photo".into()), ("/p/a.JPG.xmp".into(), "self-edits".into())]);

    //    (b) Multi-move batch where `/p/a.jpg` departs to `/p/b.jpg` taking `/p/a.JPG.xmp`: `/p/x.JPG -> /p/a.JPG` succeeds.
    let fs = FakeFs::new(false, &[("/p/a.jpg", "a-photo"), ("/p/a.JPG.xmp", "a-edits"), ("/p/x.JPG", "x-photo")]);
    move_all_guarded(
        &fs,
        &[("/p/x.JPG".into(), "/p/a.JPG".into()), ("/p/a.jpg".into(), "/p/b.jpg".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(
        fs.listing(),
        vec![("/p/a.JPG".into(), "x-photo".into()), ("/p/b.JPG.xmp".into(), "a-edits".into()), ("/p/b.jpg".into(), "a-photo".into())]
    );

    //    (c) Orphan `/p/a.JPG.xmp` with no staying photo does not falsely block `/p/x.JPG -> /p/a.JPG`.
    let fs = FakeFs::new(false, &[("/p/a.JPG.xmp", "orphan"), ("/p/x.JPG", "x-photo")]);
    move_all_guarded(
        &fs,
        &[("/p/x.JPG".into(), "/p/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(fs.listing(), vec![("/p/a.JPG".into(), "x-photo".into()), ("/p/a.JPG.xmp".into(), "orphan".into())]);

    //    (d) Case-insensitive volume: self case-only rename succeeds; distinct photo collision refuses cleanly.
    let ci_self = FakeFs::new(true, &[("/p/a.jpg", "self-photo"), ("/p/a.JPG.xmp", "self-edits")]);
    move_all_guarded(
        &ci_self,
        &[("/p/a.jpg".into(), "/p/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap();
    assert_eq!(ci_self.listing(), vec![("/p/a.JPG".into(), "self-photo".into()), ("/p/a.JPG.xmp".into(), "self-edits".into())]);

    let ci_other = FakeFs::new(true, &[("/p/a.jpg", "stay-photo"), ("/p/a.JPG.xmp", "stay-edits"), ("/p/x.JPG", "moving-photo")]);
    let before = ci_other.listing();
    assert!(
        move_all_guarded(
            &ci_other,
            &[("/p/x.JPG".into(), "/p/a.JPG".into())],
            &StemShares::new(),
            &HashMap::new(),
            &HashSet::new(),
            OccupiedPackets::Refuse(SidecarNaming::Full),
        )
        .is_err()
    );
    assert_eq!(ci_other.listing(), before);

    // 5. Batch rollback when an earlier move succeeds and a later move is refused by a staying photo:
    //    (a) Clean rollback restores the earlier move and its sidecar and leaves the staying photo untouched.
    let fs = FakeFs::new(
        false,
        &[("/p/b.jpg", "b-photo"), ("/p/b.xmp", "b-edits"), ("/p/a.jpg", "stay-photo"), ("/p/a.JPG.xmp", "stay-edits"), ("/p/x.JPG", "moving-photo")],
    );
    let before = fs.listing();
    let err = move_all_guarded(
        &fs,
        &[("/p/b.jpg".into(), "/p/c.jpg".into()), ("/p/x.JPG".into(), "/p/a.JPG".into())],
        &StemShares::new(),
        &HashMap::new(),
        &HashSet::new(),
        OccupiedPackets::Refuse(SidecarNaming::Full),
    )
    .unwrap_err();
    assert!(err.stuck.is_empty() && err.pending_sidecars.is_empty(), "clean rollback: {err:?}");
    assert_eq!(fs.listing(), before);

    //    (b) Failed rollback of the earlier move strands only the earlier photo+sidecar while the
    //        refused move never touches disk or the staying photo's sidecar.
    let fs = FakeFs::new(
        false,
        &[("/p/b.jpg", "b-photo"), ("/p/b.xmp", "b-edits"), ("/p/a.jpg", "stay-photo"), ("/p/a.JPG.xmp", "stay-edits"), ("/p/x.JPG", "moving-photo")],
    );
    fs.fail.borrow_mut().push("/p/c.jpg".into());
    let mut s = Session::new();
    s.xmp.naming = SidecarNaming::Full;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/b.jpg")) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, "/p/a.jpg")) }).unwrap();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(3, "/p/x.JPG")) }).unwrap();
    let plans = vec![
        RenamePlan { id: 1, from: "b.jpg".into(), to: "c.jpg".into(), from_path: Some(sep("/p/b.jpg")), to_path: Some(sep("/p/c.jpg")) },
        RenamePlan { id: 3, from: "x.JPG".into(), to: "a.JPG".into(), from_path: Some(sep("/p/x.JPG")), to_path: Some(sep("/p/a.JPG")) },
    ];
    assert!(s.apply_rename_with(&fs, &plans).is_err());
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/a.JPG.xmp".into(), "stay-edits".into()),
            ("/p/a.jpg".into(), "stay-photo".into()),
            ("/p/c.jpg".into(), "b-photo".into()),
            ("/p/c.xmp".into(), "b-edits".into()),
            ("/p/x.JPG".into(), "moving-photo".into()),
        ]
    );
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: sep("/p/c.jpg") });
    assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().source, Source::File { path: sep("/p/a.jpg") });
    assert_eq!(s.catalog.photo(PhotoId(3)).unwrap().source, Source::File { path: sep("/p/x.JPG") });
}
