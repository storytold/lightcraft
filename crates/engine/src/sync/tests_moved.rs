//! Synchronize Folder follows a missing photo's file to where it is now by its content: by the photo's SHA-256
//! where the library has one (issue #5232), by its hash where it has none.
use super::*;

/// Given two missing photos with one hash, one with its SHA-256 on record and one catalogued before digests were
/// kept, and two files with that hash, when the moved files are matched, then the photo with a digest claims the
/// file that has it, whichever file comes first, and the other photo the file left, by the hash.
#[test]
fn a_moved_file_is_claimed_by_the_sha256_on_record() {
    let digest = |c: char| c.to_string().repeat(64);
    let mut cat = Catalog::new();
    let mut add = |id: u64, name: &str, sha256: Option<String>| {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("/f/old/{name}") }, name, "JPEG", 6, 4, "2026-01-01");
        (p.content_hash, p.sha256) = (Some("h1".into()), sha256);
        cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        FolderPhoto { id, path: format!("/f/old/{name}") }
    };
    let missing = [add(1, "a.jpg", Some(digest('a'))), add(2, "b.jpg", None)];
    let found = |path: &str, sha256: String| {
        let info = ProbeInfo { content_hash: Some("h1".into()), sha256: Some(sha256), ..Default::default() };
        (ImportCandidate { path: path.into(), ..Default::default() }, (path.to_string(), info))
    };
    // (the file that is not a's comes first: by the hash alone it would be taken for a's)
    let (other, its) = (found("/f/new/1.jpg", digest('b')), found("/f/new/2.jpg", digest('a')));
    let probes: HashMap<String, ProbeInfo> = [other.1.clone(), its.1.clone()].into_iter().collect();
    let moved = match_moved(&missing, &[other.0.clone(), its.0.clone()], &probes, &cat);
    assert_eq!(moved.get("/f/old/a.jpg").map(String::as_str), Some("/f/new/2.jpg"));
    assert_eq!(moved.get("/f/old/b.jpg").map(String::as_str), Some("/f/new/1.jpg"), "no digest on record: by the hash, as before");
    // alone with the file that is not its own, the photo with a digest stays missing
    let moved = match_moved(&missing[..1], &[other.0], &[other.1].into_iter().collect(), &cat);
    assert!(moved.is_empty(), "{moved:?}");
}
