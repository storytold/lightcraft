//! Issue #5232: a photo's content is known by the SHA-256 of its file, and that says whether a file is the photo's.
//! A photo catalogued before it was kept is known by its older hash, and compared by that with files, whose older
//! hash is taken only while the library has such photos. Temp dirs only.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use super::import_move::write_png;
use crate::Session;
use crate::media::ProbeInfo;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-content-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn content(path: &Path) -> lightcraft_preview::ContentId {
    lightcraft_preview::content_id(&std::fs::read(path).unwrap(), true)
}

fn older(c: &lightcraft_preview::ContentId) -> Option<String> {
    c.legacy.map(|h| h.to_string())
}

fn digest(c: char) -> String {
    c.to_string().repeat(64)
}

/// A session whose library has a photo with hash `h1` and digest `a…`, and one with hash `h2` and no digest (it was
/// catalogued before digests were kept). Files are probed by name: `same` has the first photo's content, `forged`
/// its hash with another digest, `old` the second photo's hash, and any other a content of its own.
fn library_with_a_forgery(dir: &Path) -> (Session, PhotoId, PhotoId) {
    let mut s = Session::new();
    let mut add = |name: &str, hash: &str, sha256: Option<String>| {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/lib/{name}") }, name, "JPEG", 6, 4, "2026-01-01");
        (p.content_hash, p.sha256, p.file_size) = (Some(hash.into()), sha256, 8);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let (with, without) = (add("a.jpg", "h1", Some(digest('a'))), add("b.jpg", "h2", None));
    s.media.file_probe = Some(Arc::new(|path: &str| {
        let stem = Path::new(path).file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let (hash, sha256) = match stem.as_str() {
            "same" => ("h1".to_string(), digest('a')),
            "forged" => ("h1".to_string(), digest('b')),
            "old" => ("h2".to_string(), digest('c')),
            other => (format!("hash-of-{other}"), digest('d')),
        };
        Ok(ProbeInfo {
            format: "JPEG".into(),
            width: 6,
            height: 4,
            file_size: 8,
            content_hash: Some(hash),
            sha256: Some(sha256),
            ..Default::default()
        })
    }));
    for name in ["same.jpg", "forged.jpg", "old.jpg"] {
        std::fs::write(dir.join(name), name).unwrap();
    }
    (s, with, without)
}

/// Given a library photo whose SHA-256 is on record, when a folder holds a copy of its file and a file made to have
/// its hash, then the copy is a duplicate and the other file is not; and a file with the hash of a photo that has no
/// digest on record is a duplicate, as before. The scan says what the import then does.
#[test]
fn a_file_with_a_photos_hash_and_another_sha256_is_not_its_duplicate() {
    let dir = temp_dir("forged");
    let (mut s, with, without) = library_with_a_forgery(&dir);
    let folder = dir.to_string_lossy().to_string();
    let found = crate::import::scan(&mut s, std::slice::from_ref(&folder));
    let of = |name: &str| found.iter().find(|c| c.name == name).map(|c| (c.duplicate.as_deref(), c.existing)).unwrap();
    assert_eq!(of("same.jpg"), (Some("content"), Some(with.0)));
    assert_eq!(of("forged.jpg"), (None, None), "another file, whatever its hash");
    assert_eq!(of("old.jpg"), (Some("content"), Some(without.0)), "no digest on record: by the hash, as before");

    let report = crate::import::import(&mut s, std::slice::from_ref(&folder), crate::import::ImportMode::Add).unwrap();
    let mut duplicates: Vec<(String, Option<u64>)> =
        report.duplicates.iter().map(|d| (Path::new(&d.path).file_name().unwrap().to_string_lossy().to_string(), d.existing)).collect();
    duplicates.sort();
    assert_eq!(duplicates, vec![("old.jpg".to_string(), Some(without.0)), ("same.jpg".to_string(), Some(with.0))]);
    let [imported] = report.imported.as_slice() else { panic!("{report:?}") };
    let forged = s.catalog.photo(PhotoId(*imported)).unwrap();
    // (a new photo is known by its SHA-256 alone: the older hash was taken only to compare it)
    assert_eq!((forged.file_name.as_str(), forged.content_hash.as_deref(), forged.sha256.clone()), ("forged.jpg", None, Some(digest('b'))));
    // a second copy of each is a duplicate of its own: of the photo with its digest
    for (name, of) in [("same.jpg", with.0), ("forged.jpg", *imported)] {
        std::fs::create_dir_all(dir.join("again")).unwrap();
        std::fs::write(dir.join("again").join(name), name).unwrap();
        let again =
            crate::import::import(&mut s, &[dir.join("again").join(name).to_string_lossy().to_string()], crate::import::ImportMode::Add).unwrap();
        assert_eq!(again.duplicates.iter().map(|d| d.existing).collect::<Vec<_>>(), vec![Some(of)], "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a library photo catalogued before digests were kept, when an import skips a file with its hash as a
/// duplicate, then the photo gets no SHA-256 from it: that file is not the photo's own, and one made to have the
/// photo's hash would put its digest on the photo's record. Only a read of the photo's own file gives it one.
#[test]
fn a_duplicate_read_by_an_import_gives_the_photo_no_sha256() {
    let dir = temp_dir("duplicate");
    let (mut s, with, without) = library_with_a_forgery(&dir);
    std::fs::remove_file(dir.join("forged.jpg")).unwrap();
    let report = crate::import::import(&mut s, &[dir.to_string_lossy().to_string()], crate::import::ImportMode::Add).unwrap();
    assert!(report.imported.is_empty() && report.duplicates.len() == 2, "{report:?}");
    assert_eq!(s.catalog.photo(without).unwrap().sha256, None);
    assert_eq!(s.catalog.photo(with).unwrap().sha256, Some(digest('a')));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a library with no photo on the older hash, when a file is imported, then its older hash is not taken at
/// all, the photo is known by the SHA-256 of its bytes alone, and what is made from it is named after that.
#[test]
fn a_new_photo_is_known_by_its_sha256_alone() {
    let dir = temp_dir("import");
    write_png(&dir.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    let file = dir.join("a.png").to_string_lossy().to_string();
    let probed = crate::import::probe_paths(&s, std::slice::from_ref(&file)).pop().unwrap().unwrap();
    assert_eq!(probed.content_hash, None, "nothing to compare it with: not computed");
    let report = crate::import::import(&mut s, &[dir.to_string_lossy().to_string()], crate::import::ImportMode::Add).unwrap();
    let p = s.catalog.photo(PhotoId(report.imported[0])).unwrap();
    assert_eq!((p.content_hash.clone(), p.sha256.clone()), (None, Some(content(&dir.join("a.png")).sha256)));
    assert_eq!(Some(crate::media::content_key(p)), p.sha256);
    assert!(!s.older_hash_wanted());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a library that still has a photo on the older hash, when files are imported, then their older hash is
/// taken with the SHA-256, the copy of that photo's file is its duplicate, and the new photo is still known by
/// its SHA-256 alone.
#[test]
fn files_are_matched_with_photos_on_the_older_hash_while_there_are_any() {
    let dir = temp_dir("older");
    write_png(&dir.join("lib").join("a.png"), 1);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("lib").to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    // (as an older version catalogued it)
    let was = older(&content(&dir.join("lib").join("a.png")));
    s.apply_digests(vec![Op::SetHashes { id, content_hash: was, sha256: None }]);
    assert!(s.older_hash_wanted());
    std::fs::create_dir_all(dir.join("in")).unwrap();
    std::fs::copy(dir.join("lib").join("a.png"), dir.join("in").join("copy.png")).unwrap();
    write_png(&dir.join("in").join("new.png"), 2);
    let report = crate::import::import(&mut s, &[dir.join("in").to_string_lossy().to_string()], crate::import::ImportMode::Add).unwrap();
    assert_eq!(report.duplicates.iter().map(|d| d.existing).collect::<Vec<_>>(), vec![Some(id.0)]);
    let [new] = report.imported.as_slice() else { panic!("{report:?}") };
    let new = s.catalog.photo(PhotoId(*new)).unwrap();
    assert!(new.content_hash.is_none() && new.sha256.is_some());
    assert_eq!(s.catalog.photo(id).unwrap().sha256, None, "a duplicate's read is not a read of the photo's own file");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a photo catalogued before digests were kept, when Reload reads its unchanged file, then the photo gets its
/// SHA-256 and is not reported as reloaded; when the file then changes, Reload gives it the new content's SHA-256
/// and drops the older hash, and undo brings back what it was known by.
#[test]
fn reload_fills_the_sha256_of_an_unchanged_file_and_follows_a_changed_one() {
    let dir = temp_dir("reload");
    let file = dir.join("a.png");
    write_png(&file, 1);
    let mut s = Session::new().with_fs();
    // (the command selects what it imported)
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let first = content(&file);
    // (as an older version catalogued it)
    s.apply_digests(vec![Op::SetHashes { id, content_hash: older(&first), sha256: None }]);
    let r = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["reloaded"], json!([]), "the file is as it was");
    let now = |s: &Session| s.catalog.photo(id).map(|p| (p.content_hash.clone(), p.sha256.clone())).unwrap();
    // (it keeps the older hash, which what it has is named after, until the upgrade renames that)
    assert_eq!(now(&s), (older(&first), Some(first.sha256.clone())));
    write_png(&file, 2);
    let second = content(&file);
    assert_ne!(first, second);
    let r = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["reloaded"], json!([id.0]));
    assert_eq!(now(&s), (None, Some(second.sha256)), "another content: known by its SHA-256 alone");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(now(&s), (older(&first), Some(first.sha256)), "the content undo brings back, as it was known");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a photo with a digest on record, when its file has the same hash and another digest, then Reload takes it
/// for a changed file; and a probe that takes no digest leaves the one on record with the content it is of.
#[test]
fn a_file_with_the_hash_on_record_and_another_sha256_has_changed() {
    let mut p = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 6, 4, "2026-01-01");
    (p.content_hash, p.sha256, p.file_size) = (Some("h1".into()), Some(digest('a')), 8);
    let probe = |hash: &str, sha256: Option<String>, file_size: u64| ProbeInfo {
        format: "JPEG".into(),
        width: 6,
        height: 4,
        file_size,
        content_hash: Some(hash.into()),
        sha256,
        ..Default::default()
    };
    let op = |info: ProbeInfo| crate::cmd::convert::content_op(p.id, &p, &info);
    assert_eq!(op(probe("h1", Some(digest('a')), 8)), None, "the file on record");
    assert_eq!(op(probe("h1", None, 8)), None, "no digest taken: by the hash, as before");
    assert!(
        matches!(op(probe("h1", Some(digest('b')), 8)), Some(Op::SetContent { sha256, content_hash: None, .. }) if sha256 == Some(digest('b'))),
        "another content, known by its SHA-256 alone"
    );
    assert!(matches!(op(probe("h1", None, 9)), Some(Op::SetContent { sha256, .. }) if sha256 == Some(digest('a'))), "still that content's digest");
    assert!(matches!(op(probe("h2", None, 8)), Some(Op::SetContent { sha256: None, .. })), "never another content's digest");
    // a photo known by its SHA-256 alone and a file read without one: nothing says they differ but the size
    p.content_hash = None;
    let op = |info: ProbeInfo| crate::cmd::convert::content_op(p.id, &p, &info);
    assert!(op(probe("h9", Some(digest('a')), 8)).is_none(), "by the SHA-256, whatever older hash the file has");
    assert!(op(probe("h9", Some(digest('b')), 8)).is_some());
}

/// Given a missing photo whose file was renamed, when Find Missing Photos looks through a folder, then the file with
/// the photo's content is found by its SHA-256 where the library has one (and not when the digest on record is
/// another file's), and by its hash where the library has none.
#[test]
fn find_missing_takes_the_sha256_on_record_over_the_hash() {
    use crate::cmd::missing::{FindCandidate, FindSnapshot, plan_find_missing};
    let dir = temp_dir("missing");
    let renamed = dir.join("found").join("renamed.png");
    write_png(&renamed, 3);
    let read = content(&renamed);
    let folder = dir.join("found").to_string_lossy().to_string();
    let lost_as = |sha256: Option<String>, with_older: bool| FindCandidate {
        id: PhotoId(1),
        path: dir.join("gone").join("orig.png").to_string_lossy().to_string(),
        size: std::fs::metadata(&renamed).unwrap().len(),
        hash: older(&read).filter(|_| with_older),
        sha256,
        captured: None,
    };
    let lost = |sha256: Option<String>| lost_as(sha256, true);
    let found =
        |c: FindCandidate| plan_find_missing(&FindSnapshot::of(vec![c]), &folder).unwrap().found.into_iter().map(|f| f.to).collect::<Vec<_>>();
    let it = vec![renamed.to_string_lossy().to_string()];
    assert_eq!(found(lost(Some(read.sha256.clone()))), it);
    assert_eq!(found(lost(None)), it, "no digest on record: by the hash, as before");
    assert_eq!(found(lost(Some(digest('e')))), Vec::<String>::new(), "the hash of the photo's file, and another file");
    assert_eq!(found(lost_as(Some(read.sha256.clone()), false)), it, "a photo known by its SHA-256 alone");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given an import whose view of the library was taken while a photo was known by its older hash, when the upgrade
/// gives that photo its SHA-256 before the import reads its files, then a copy of the photo's file is still its
/// duplicate: the import takes the older hash for as long as it compares with that view.
#[test]
fn an_upgrade_during_an_import_does_not_make_it_import_a_photo_twice() {
    let dir = temp_dir("upgrade-mid-import");
    let original = dir.join("original").join("a.png");
    write_png(&original, 5);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.apply_digests(vec![Op::SetHashes { id, content_hash: older(&content(&original)), sha256: None }]);
    let copy = dir.join("incoming").join("copy.png");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::copy(&original, &copy).unwrap();

    let opts = crate::import::ImportOptions::default();
    let mut job = crate::import::ImportJob::new(&mut s, opts.clone()).unwrap();
    s.execute("library.upgradeContentHashes", &json!({"wait": true})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, None);
    let batch = job.prepare(&[copy.to_string_lossy().to_string()], &std::sync::atomic::AtomicBool::new(false));
    let report = crate::import::commit_prepared(&mut s, &opts, job.now(), batch).unwrap();
    assert_eq!((report.imported.len(), report.duplicates.len()), (0, 1), "{report:?}");
    assert_eq!(s.catalog.photos().count(), 1);
    // once the import is gone, files that come in are read for the SHA-256 alone again
    drop(job);
    let probed = crate::import::probe_paths(&s, &[copy.to_string_lossy().to_string()]).pop().unwrap().unwrap();
    assert_eq!(probed.content_hash, None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library photo known by `hashes` (older hash, SHA-256) of its file, and a copy of that file which was only
/// browsed, its record knowing it by `browsed`. Returns the session and the copy's path.
fn library_with_a_browsed_copy(
    tag: &str,
    photo: fn(&Path) -> (Option<String>, Option<String>),
    browsed: fn(&Path) -> (Option<String>, Option<String>),
) -> (Session, PathBuf, String) {
    let dir = temp_dir(tag);
    let original = dir.join("original").join("a.png");
    write_png(&original, 5);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let copy = dir.join("incoming").join("copy.png");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::copy(&original, &copy).unwrap();
    let copy = copy.to_string_lossy().to_string();
    let r = s.execute("library.import", &json!({"paths": [copy], "local": true})).unwrap();
    let local = PhotoId(r["imported"][0].as_u64().unwrap());
    let set = |id, (content_hash, sha256)| Op::SetHashes { id, content_hash, sha256 };
    s.apply_digests(vec![set(id, photo(&original)), set(local, browsed(&original))]);
    (s, dir, copy)
}

fn by_older_hash(file: &Path) -> (Option<String>, Option<String>) {
    (older(&content(file)), None)
}

fn by_sha256(file: &Path) -> (Option<String>, Option<String>) {
    (None, Some(content(file).sha256))
}

/// Given a copy of a library photo's file that was only browsed, its record and the photo known by different
/// hashes (the photo still by the older one and the record by the SHA-256, or the record kept from before SHA-256s
/// and the photo upgraded since), when the copy is imported, then it is offered as, and found to be, the photo's
/// duplicate: the library gets no second photo of it.
#[test]
fn a_browsed_copy_known_by_another_hash_than_its_photo_is_still_its_duplicate() {
    for (tag, photo, browsed) in
        [("browsed-sha256", by_older_hash as fn(&Path) -> _, by_sha256 as fn(&Path) -> _), ("browsed-older", by_sha256, by_older_hash)]
    {
        let (mut s, dir, copy) = library_with_a_browsed_copy(tag, photo, browsed);
        let scan = s.execute("library.importPreview", &json!({"paths": [copy]})).unwrap();
        assert_eq!(scan["candidates"][0]["duplicate"], "content", "{tag}: {scan}");
        let r = s.execute("library.import", &json!({"paths": [copy]})).unwrap();
        assert_eq!(s.catalog.photos().filter(|p| !p.local).count(), 1, "{tag}: {r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
