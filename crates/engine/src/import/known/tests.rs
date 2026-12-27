//! The rule of [`super::KnownFiles`] on its own: one file is one file, however it is reached, and nothing more is
//! asked of the disk for a file with a single name.

use std::sync::Arc;

use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source};

use super::KnownFiles;
use crate::tests::TestDir;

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
    assert_eq!(known.same_file(&dotted, false, false).and_then(|f| f.record), Some(PhotoId(1)));
    // the same content in another file is not the same file, and a file is not another spelling of itself
    assert!(known.same_file(&s(&b), false, true).is_none());
    assert!(known.same_file(&s(&a), false, true).is_none());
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
    assert_eq!(known.same_file(&twice, false, false).and_then(|f| f.record), Some(PhotoId(1)), "the library's photo, not the earlier file");
    // a browsed record isn't the library's; an earlier file of the import stands for the file then
    let mut known = KnownFiles::new(Some(library(&[(&s(&a), true, false)])));
    known.note(&dotted);
    let same = known.same_file(&twice, false, false).unwrap();
    assert!(same.record.is_none() && same.path == dotted, "{same:?}");
    // a photo in Recently Deleted counts, unless Import as new replaces it
    let mut known = KnownFiles::new(Some(library(&[(&s(&a), false, true)])));
    assert_eq!(known.same_file(&dotted, false, false).and_then(|f| f.record), Some(PhotoId(1)));
    assert!(known.same_file(&dotted, true, false).is_none());
}

#[cfg(unix)]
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
        assert_eq!(known.same_file(&s(&link), false, thorough).and_then(|f| f.record), Some(PhotoId(1)), "thorough {thorough}");
        // an earlier file of this import under another name, met in either order
        known.note(&s(&first));
        assert_eq!(known.same_file(&s(&second), false, thorough).map(|f| f.path), Some(s(&first)), "thorough {thorough}");
        let mut known = KnownFiles::new(None);
        known.note(&s(&second));
        assert_eq!(known.same_file(&s(&first), false, thorough).map(|f| f.path), Some(s(&second)), "thorough {thorough}");
    }
    // A file system without identities can't tell a hard link from its target: it is taken for another file (the
    // documented limit), while the spellings of one name are still that file.
    let mut known = KnownFiles::new(Some(library(&[(&s(&photo), false, false)]))).without_identities();
    assert!(known.same_file(&s(&link), false, true).is_none());
    assert_eq!(known.same_file(&s(&lib.join(".").join("a.png")), false, true).and_then(|f| f.record), Some(PhotoId(1)));
}

#[cfg(unix)]
#[test]
fn a_hard_link_made_after_the_identities_were_read_is_still_found() {
    let dir = TestDir::new("known-late-link");
    let (a, b, c) = (dir.join("a.png"), dir.join("b.png"), dir.join("c.png"));
    std::fs::write(&a, b"one").unwrap();
    std::fs::hard_link(&a, &b).unwrap();
    let mut known = KnownFiles::new(None);
    known.note(&s(&a));
    assert!(known.same_file(&s(&b), false, false).is_some());
    // files noted after the first identity sweep are read at the next
    std::fs::write(&c, b"two").unwrap();
    known.note(&s(&c));
    let d = dir.join("d.png");
    std::fs::hard_link(&c, &d).unwrap();
    assert_eq!(known.same_file(&s(&d), false, false).map(|f| f.path), Some(s(&c)));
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
        assert!(known.same_file(&dotted, false, i % 2 == 0).is_some() == (i < 10), "{i}");
    }
    assert_eq!(known.identities_read(), 0, "only a file with more than one link asks for identities");
}
