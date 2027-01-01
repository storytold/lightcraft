//! Filesystem history and retained XMP repair regressions.

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::{Selection, Session};

fn select(s: &mut Session, ids: &[u64], active: u64) {
    s.execute("library.select", &json!({"ids": ids, "active": active})).unwrap();
}

fn memory_library(store: &lightcraft_catalog::MemStore) -> Session {
    let mut s = Session::new();
    s.open_library_in(
        crate::library::LibraryStores {
            dir: "history-regression".into(),
            catalog: Box::new(store.clone()),
            files: Box::new(lightcraft_catalog::MemStore::new()),
            on_disk: false,
        },
        false,
    )
    .unwrap();
    s
}

fn file_history_step(s: &mut Session, fs: &dyn crate::rename::MoveFs, redo: bool) -> crate::Result<serde_json::Value> {
    s.execute_fn(if redo { "edit.redo" } else { "edit.undo" }, |s| {
        let label = if redo { s.redo_step_with(fs)? } else { s.undo_step_with(fs)? };
        Ok(json!({"label": label}))
    })
}

/// The model volume spells paths with `/`; the code under test joins them with the host's separator.
fn slash(path: &str) -> String {
    path.replace('\\', "/")
}

fn file_source(s: &Session, id: u64) -> String {
    let Source::File { path } = &s.catalog.photo(PhotoId(id)).unwrap().source else { panic!("synthetic file fixture") };
    slash(path)
}

fn assert_file_catalog_and_journal(s: &Session, fs: &crate::rename::tests::FakeFs, store: &lightcraft_catalog::MemStore) {
    let files = fs.listing();
    for photo in s.catalog.photos() {
        let Source::File { path } = &photo.source else { panic!("synthetic file fixture") };
        assert!(files.iter().any(|(file, _)| *file == slash(path)), "photo {} points to missing {path}: {files:?}", photo.id.0);
        assert_eq!(std::path::Path::new(path).file_name().unwrap().to_string_lossy(), photo.file_name.as_str());
    }
    let replayed = memory_library(store);
    assert_eq!(replayed.catalog.to_snapshot(), s.catalog.to_snapshot());
}

fn sidecar_history_fixture(redo: bool) -> (Session, crate::rename::tests::FakeFs, lightcraft_catalog::MemStore) {
    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = crate::rename::tests::FakeFs::new(
        false,
        &[
            ("/p/a.jpg", "Photo"),
            ("/p/a.XMP", "Upper stem edits"),
            ("/p/a.xmp", "Lower stem edits"),
            ("/p/a.jpg.XMP", "Upper full-name edits"),
            ("/p/a.jpg.xmp", "Lower full-name edits"),
            ("/p/other.jpg", "Other"),
        ],
    );
    for (i, path) in ["/p/a.jpg", "/p/other.jpg"].iter().enumerate() {
        let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy();
        let photo = Photo::new(PhotoId(i as u64 + 1), Source::File { path: (*path).into() }, &name, "JPEG", 16, 16, "");
        s.commit("Synthetic File", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    s.persist().unwrap();
    s.undo.clear();
    select(&mut s, &[1], 1);
    let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "Trip", 1);
    s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap();
    if redo {
        file_history_step(&mut s, &fs, false).unwrap();
    }
    select(&mut s, &[2], 2);
    (s, fs, store)
}

fn sidecar_history_entry(s: &Session, redo: bool) -> &crate::UndoEntry {
    if redo { s.redo.last().unwrap() } else { s.undo.last().unwrap() }
}

#[test]
fn merged_renames_coalesce_physical_moves_and_keep_retry_inverses_and_journal() {
    use crate::rename::tests::FakeFs;
    use crate::sidecar::{SidecarNaming, sidecar_path};

    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = FakeFs::new(false, &[("/p/a.jpg", "Photo"), ("/p/a.xmp", "Edits"), ("/p/other.jpg", "Other")]);
    for (id, path) in [(1, "/p/a.jpg"), (2, "/p/other.jpg")] {
        let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy();
        let photo = Photo::new(PhotoId(id), Source::File { path: path.into() }, &name, "JPEG", 16, 16, "");
        s.commit("Synthetic File", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    select(&mut s, &[1], 1);
    let copy = s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap();
    s.undo.clear();
    let before = fs.listing();
    for name in ["middle", "final"] {
        let plans = s.plan_rename_with(&fs, &[PhotoId(1)], name, 1);
        s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap();
        assert_file_catalog_and_journal(&s, &fs, &store);
    }
    let renamed = fs.listing();
    s.merge_undo(2, "Rename Twice");
    assert_eq!(s.undo.len(), 1);
    let moves: Vec<_> = s.file_moves(&s.undo.last().unwrap().op).iter().map(|(from, to)| (slash(from), slash(to))).collect();
    assert_eq!(moves, vec![("/p/final.jpg".to_string(), "/p/a.jpg".to_string())]);
    // First exercise the ordinary merged step, before any corrective paths exist.
    for redo in [false, true] {
        file_history_step(&mut s, &fs, redo).unwrap();
        assert_eq!(fs.listing(), if redo { renamed.clone() } else { before.clone() });
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, s.catalog.photo(PhotoId(copy)).unwrap().source);
        assert_file_catalog_and_journal(&s, &fs, &store);
    }
    for redo in [false, true, false] {
        select(&mut s, &[2], 2);
        let entry = if redo { s.redo.last().unwrap() } else { s.undo.last().unwrap() };
        let moves = s.file_moves(&entry.op);
        assert_eq!(moves.len(), 1, "virtual copies must share the final physical move");
        let (from, to) = &moves[0];
        let sidecar = sidecar_path(from, SidecarNaming::Stem).to_string_lossy().into_owned();
        *fs.fail.borrow_mut() = vec![sidecar, to.clone()];
        let history = (s.undo.len(), s.redo.len());
        assert!(file_history_step(&mut s, &fs, redo).is_err());
        assert_eq!((s.undo.len(), s.redo.len()), history);
        assert_eq!(s.selection, Selection::single(PhotoId(2)));
        assert_file_catalog_and_journal(&s, &fs, &store);
        fs.fail.borrow_mut().clear();
        file_history_step(&mut s, &fs, redo).unwrap();
        assert_eq!(fs.listing(), if redo { renamed.clone() } else { before.clone() });
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, s.catalog.photo(PhotoId(copy)).unwrap().source);
        assert_file_catalog_and_journal(&s, &fs, &store);
    }
}

#[test]
fn partial_file_history_failures_retry_without_losing_either_inverse_or_journal() {
    use crate::rename::tests::FakeFs;

    for redo in [false, true] {
        let store = lightcraft_catalog::MemStore::new();
        let mut s = memory_library(&store);
        let fs = FakeFs::new(
            false,
            &[
                ("/p/a.jpg", "A"),
                ("/p/a.xmp", "A edits"),
                ("/p/b.jpg", "B"),
                ("/p/b.xmp", "B edits"),
                ("/p/c.jpg", "C"),
                ("/p/c.xmp", "C edits"),
                ("/p/other.jpg", "Other"),
            ],
        );
        let ops = ["/p/a.jpg", "/p/b.jpg", "/p/c.jpg", "/p/other.jpg"]
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy();
                let photo = Photo::new(PhotoId(i as u64 + 1), Source::File { path: (*path).into() }, &name, "JPEG", 16, 16, "");
                Op::AddPhoto { photo: Box::new(photo) }
            })
            .collect();
        s.commit("Synthetic Files", Op::Batch { ops }).unwrap();
        // A virtual copy shares B's physical file and must follow every partial correction too.
        let mut copy = (**s.catalog.photo(PhotoId(2)).unwrap()).clone();
        copy.id = PhotoId(5);
        copy.copy_of = Some(PhotoId(2));
        s.commit("Synthetic Copy", Op::AddPhoto { photo: Box::new(copy) }).unwrap();
        s.persist().unwrap();
        s.undo.clear();
        select(&mut s, &[1, 2, 3], 1);
        let before = fs.listing();
        let plans = s.plan_rename_with(&fs, &[PhotoId(1), PhotoId(2), PhotoId(3)], "Trip-{seq}", 1);
        s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap();
        let renamed = fs.listing();
        if redo {
            file_history_step(&mut s, &fs, false).unwrap();
        }
        select(&mut s, &[4], 4);
        // Two bounded failures leave a different file moved on each attempt. A subsequent
        // failure with no moves must keep those corrections; a final retry round-trips them.
        for attempt in 0..2 {
            let entry = if redo { s.redo.last().unwrap() } else { s.undo.last().unwrap() };
            let moves = s.file_moves(&entry.op);
            assert_eq!(moves.len(), 3 - attempt);
            *fs.fail.borrow_mut() = vec![moves[1].0.clone(), moves[0].1.clone()];
            let history = (s.undo.len(), s.redo.len());
            let error = file_history_step(&mut s, &fs, redo).unwrap_err().to_string();
            assert!(error.contains("could not be moved back"), "{error}");
            assert_eq!((s.undo.len(), s.redo.len()), history);
            assert_eq!(s.selection, Selection::single(PhotoId(4)));
            assert_file_catalog_and_journal(&s, &fs, &store);
        }
        let entry = if redo { s.redo.last().unwrap() } else { s.undo.last().unwrap() };
        let moves = s.file_moves(&entry.op);
        assert_eq!(moves.len(), 1);
        *fs.fail.borrow_mut() = vec![moves[0].0.clone()];
        let unchanged = fs.listing();
        let history = (s.undo.len(), s.redo.len());
        assert!(file_history_step(&mut s, &fs, redo).is_err());
        assert_eq!(fs.listing(), unchanged);
        assert_eq!((s.undo.len(), s.redo.len()), history);
        assert_eq!(s.selection, Selection::single(PhotoId(4)));
        assert_file_catalog_and_journal(&s, &fs, &store);
        fs.fail.borrow_mut().clear();
        file_history_step(&mut s, &fs, redo).unwrap();
        assert_eq!(fs.listing(), if redo { renamed.clone() } else { before.clone() });
        assert_file_catalog_and_journal(&s, &fs, &store);
        file_history_step(&mut s, &fs, !redo).unwrap();
        assert_eq!(fs.listing(), if redo { before.clone() } else { renamed.clone() });
        assert_file_catalog_and_journal(&s, &fs, &store);
        file_history_step(&mut s, &fs, redo).unwrap();
        assert_eq!(fs.listing(), if redo { renamed } else { before });
        assert_file_catalog_and_journal(&s, &fs, &store);
    }
}

#[test]
fn history_retries_both_sidecar_styles_after_following_a_photo_with_failed_rollback() {
    use crate::rename::MoveFs;
    use crate::sidecar::{SidecarNaming, sidecar_path};

    for redo in [false, true] {
        for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
            let (mut s, fs, store) = sidecar_history_fixture(redo);
            let moves = s.file_moves(&sidecar_history_entry(&s, redo).op);
            assert_eq!(moves.len(), 1);
            let (from, to) = &moves[0];
            let from = from.clone();
            let to = to.clone();
            let before = fs.listing();
            let failing = sidecar_path(&from, naming).with_extension("XMP");
            *fs.fail.borrow_mut() = vec![failing.to_string_lossy().into_owned(), to.clone()];
            let history = (s.undo.len(), s.redo.len());
            let error = file_history_step(&mut s, &fs, redo).unwrap_err().to_string();
            assert!(error.contains("could not be moved back"), "{error}");
            assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: to.clone() });
            assert!(s.file_moves(&sidecar_history_entry(&s, redo).op).is_empty(), "the photo already followed its destination");
            let expected_pending = if naming == SidecarNaming::Stem { 4 } else { 2 };
            assert_eq!(sidecar_history_entry(&s, redo).retry_sidecars.len(), expected_pending);
            assert_file_catalog_and_journal(&s, &fs, &store);

            // Repeating the same XMP failure must not turn the empty photo move list into success.
            *fs.fail.borrow_mut() = vec![failing.to_string_lossy().into_owned()];
            let partial = fs.listing();
            let error = file_history_step(&mut s, &fs, redo).unwrap_err().to_string();
            assert!(error.contains("injected failure"), "{error}");
            assert_eq!(fs.listing(), partial);
            assert_eq!((s.undo.len(), s.redo.len()), history);
            assert_eq!(s.selection, Selection::single(PhotoId(2)));
            assert_eq!(sidecar_history_entry(&s, redo).retry_sidecars.len(), expected_pending);
            assert_file_catalog_and_journal(&s, &fs, &store);

            // Make progress, then fail at the other full-name spelling. Completed sidecars
            // must not be retried (their old names no longer exist).
            let last = sidecar_history_entry(&s, redo).retry_sidecars.last().unwrap().clone();
            *fs.fail.borrow_mut() = vec![last.from.to_string_lossy().into_owned()];
            assert!(file_history_step(&mut s, &fs, redo).is_err());
            assert_eq!(sidecar_history_entry(&s, redo).retry_sidecars.len(), 1);
            assert_eq!((s.undo.len(), s.redo.len()), history);
            assert_eq!(s.selection, Selection::single(PhotoId(2)));
            assert_file_catalog_and_journal(&s, &fs, &store);

            // A new destination collision stays an error and never replaces unrelated bytes.
            fs.fail.borrow_mut().clear();
            fs.files.borrow_mut().push((last.to.to_string_lossy().into_owned(), b"Unrelated edits".to_vec()));
            let occupied = fs.listing();
            assert!(file_history_step(&mut s, &fs, redo).is_err());
            assert_eq!(fs.listing(), occupied);
            assert_eq!((s.undo.len(), s.redo.len()), history);
            assert_eq!(sidecar_history_entry(&s, redo).retry_sidecars.len(), 1);
            assert_file_catalog_and_journal(&s, &fs, &store);
            fs.remove_file(&last.to).unwrap();

            file_history_step(&mut s, &fs, redo).unwrap();
            let mut after = before
                .iter()
                .map(|(path, bytes)| (path.replace(slash(&from).trim_end_matches(".jpg"), slash(&to).trim_end_matches(".jpg")), bytes.clone()))
                .collect::<Vec<_>>();
            after.sort();
            assert_eq!(fs.listing(), after);
            assert_file_catalog_and_journal(&s, &fs, &store);
            file_history_step(&mut s, &fs, !redo).unwrap();
            assert_eq!(fs.listing(), before);
            assert_file_catalog_and_journal(&s, &fs, &store);
            file_history_step(&mut s, &fs, redo).unwrap();
            assert_eq!(fs.listing(), after);
            assert_file_catalog_and_journal(&s, &fs, &store);
        }
    }
}

#[test]
fn history_repairs_a_sidecar_whose_rollback_failed_before_retrying_the_photo() {
    use crate::sidecar::{SidecarNaming, sidecar_path};

    for redo in [false, true] {
        let (mut s, fs, store) = sidecar_history_fixture(redo);
        let moves = s.file_moves(&sidecar_history_entry(&s, redo).op);
        let (from, to) = &moves[0];
        let from = from.clone();
        let to = to.clone();
        let before = fs.listing();
        // The stem sidecars move first; full-name failure rolls the photo back, but the
        // first stem sidecar cannot return. The catalog has not changed this time.
        let failed_full = sidecar_path(&from, SidecarNaming::Full).with_extension("XMP");
        let stranded = sidecar_path(&to, SidecarNaming::Stem).with_extension("XMP");
        *fs.fail.borrow_mut() = vec![failed_full.to_string_lossy().into_owned(), stranded.to_string_lossy().into_owned()];
        let history = (s.undo.len(), s.redo.len());
        let error = file_history_step(&mut s, &fs, redo).unwrap_err().to_string();
        assert!(error.contains("sidecar") && error.contains("could not be moved back"), "{error}");
        let entry = sidecar_history_entry(&s, redo);
        assert_eq!(entry.retry_sidecars.len(), 1);
        assert!(entry.retry_inverse.is_empty());
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: from });
        assert_file_catalog_and_journal(&s, &fs, &store);
        let partial = fs.listing();
        *fs.fail.borrow_mut() = vec![stranded.to_string_lossy().into_owned()];
        assert!(file_history_step(&mut s, &fs, redo).is_err());
        assert_eq!(fs.listing(), partial);
        assert_eq!((s.undo.len(), s.redo.len()), history);
        assert_eq!(s.selection, Selection::single(PhotoId(2)));
        fs.fail.borrow_mut().clear();
        file_history_step(&mut s, &fs, redo).unwrap();
        assert_file_catalog_and_journal(&s, &fs, &store);
        file_history_step(&mut s, &fs, !redo).unwrap();
        assert_eq!(fs.listing(), before);
        assert_file_catalog_and_journal(&s, &fs, &store);
    }
}

#[test]
fn initial_partial_rename_keeps_sidecar_repairs_for_noop_retry_and_history() {
    use crate::rename::tests::FakeFs;
    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = FakeFs::new(false, &[("/p/a.jpg", "Photo"), ("/p/a.xmp", "Stem edits"), ("/p/a.jpg.xmp", "Full edits")]);
    let photo = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 16, 16, "");
    s.commit("Synthetic File", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.persist().unwrap();
    s.undo.clear();
    select(&mut s, &[1], 1);
    let before = fs.listing();
    let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "Trip", 1);
    *fs.fail.borrow_mut() = vec!["/p/a.xmp".into(), "/p/Trip.jpg".into()];
    assert!(s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).is_err());
    assert_eq!(file_source(&s, 1), "/p/Trip.jpg");
    assert_eq!(s.undo.len(), 1);
    assert_eq!(s.undo.last().unwrap().retry_sidecars.len(), 2);
    assert_file_catalog_and_journal(&s, &fs, &store);
    let retry = s.plan_rename_with(&fs, &[PhotoId(1)], "Trip", 1);
    assert_eq!(retry[0].from_path, retry[0].to_path, "the physical photo already has the requested name");
    *fs.fail.borrow_mut() = vec!["/p/a.xmp".into()];
    let partial = fs.listing();
    assert!(s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &retry)?}))).is_err());
    assert_eq!(fs.listing(), partial);
    assert_eq!(s.undo.last().unwrap().retry_sidecars.len(), 2, "a failed no-op retry must keep its repair queue");
    fs.fail.borrow_mut().clear();
    assert_eq!(s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &retry)?}))).unwrap()["renamed"], 0);
    assert!(s.undo.last().unwrap().retry_sidecars.is_empty());
    assert_eq!(s.undo.len(), 1, "a repaired no-op retry adds no empty rename step");
    let after = fs.listing();
    assert_eq!(
        after,
        vec![("/p/Trip.jpg".into(), "Photo".into()), ("/p/Trip.jpg.xmp".into(), "Full edits".into()), ("/p/Trip.xmp".into(), "Stem edits".into())]
    );
    assert_file_catalog_and_journal(&s, &fs, &store);
    file_history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.listing(), before);
    file_history_step(&mut s, &fs, true).unwrap();
    assert_eq!(fs.listing(), after);
    assert_file_catalog_and_journal(&s, &fs, &store);
}

#[test]
fn initial_sidecar_rollback_failure_keeps_a_repair_only_history_step() {
    use crate::rename::tests::FakeFs;
    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = FakeFs::new(false, &[("/p/a.jpg", "Photo"), ("/p/a.XMP", "Stem edits"), ("/p/a.jpg.XMP", "Full edits")]);
    let photo = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 16, 16, "");
    s.commit("Synthetic File", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.persist().unwrap();
    s.undo.clear();
    select(&mut s, &[1], 1);
    let before = fs.listing();
    let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "Trip", 1);
    *fs.fail.borrow_mut() = vec!["/p/a.jpg.XMP".into(), "/p/Trip.XMP".into()];
    assert!(s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).is_err());
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: "/p/a.jpg".into() });
    assert_eq!(s.undo.len(), 1);
    assert_eq!(s.undo.last().unwrap().retry_sidecars.len(), 1);
    assert_file_catalog_and_journal(&s, &fs, &store);
    let partial = fs.listing();
    *fs.fail.borrow_mut() = vec!["/p/Trip.XMP".into()];
    assert!(file_history_step(&mut s, &fs, false).is_err());
    assert_eq!(fs.listing(), partial);
    assert_eq!(s.undo.last().unwrap().retry_sidecars.len(), 1);
    fs.fail.borrow_mut().clear();
    file_history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.listing(), before);
    assert_file_catalog_and_journal(&s, &fs, &store);
    file_history_step(&mut s, &fs, true).unwrap();
    assert_eq!(fs.listing(), before, "redo of the repair-only step must not rename healthy files");
    assert_file_catalog_and_journal(&s, &fs, &store);
}

#[test]
fn discarded_file_history_keeps_sidecar_repairs_without_stale_catalog_inverses() {
    use crate::rename::MoveFs;
    use crate::sidecar::{SidecarNaming, sidecar_path};

    for redo in [false, true] {
        for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
            let (mut s, fs, store) = sidecar_history_fixture(redo);
            let moves = s.file_moves(&sidecar_history_entry(&s, redo).op);
            let (from, to) = moves[0].clone();
            let failing = sidecar_path(&from, naming).with_extension("XMP");
            *fs.fail.borrow_mut() = vec![failing.to_string_lossy().into_owned(), to.clone()];
            assert!(file_history_step(&mut s, &fs, redo).is_err());
            let pending = sidecar_history_entry(&s, redo).retry_sidecars.clone();
            assert!(!sidecar_history_entry(&s, redo).retry_inverse.is_empty());
            // A new edit discards Redo. Enough edits also evict an unresolved Undo entry.
            for i in 0..if redo { 1 } else { 1000 } {
                s.execute("photo.rate", &json!({"ids": [2], "rating": i % 5 + 1})).unwrap();
            }
            assert!(s.redo.is_empty());
            assert_eq!(s.pending_sidecar_repairs, pending);
            assert!(s.undo.iter().all(|e| e.retry_inverse.is_empty() && e.retry_sidecars.is_empty()));
            let partial = fs.listing();
            // Metadata history remains usable without write access to the separated XMP.
            file_history_step(&mut s, &fs, false).unwrap();
            file_history_step(&mut s, &fs, true).unwrap();
            assert_eq!(s.pending_sidecar_repairs, pending);
            assert_eq!(fs.listing(), partial);
            assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: to.clone() });
            assert_file_catalog_and_journal(&s, &fs, &store);

            let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "Next", 1);
            let history = (s.undo.len(), s.redo.len());
            assert!(s.apply_rename_with(&fs, &plans).is_err());
            assert_eq!(fs.listing(), partial);
            assert_eq!((s.undo.len(), s.redo.len()), history);
            assert_eq!(s.pending_sidecar_repairs, pending);
            // Retain only unfinished work after partial progress; never overwrite a collision.
            let last = pending.last().unwrap().clone();
            *fs.fail.borrow_mut() = vec![last.from.to_string_lossy().into_owned()];
            assert!(s.apply_rename_with(&fs, &plans).is_err());
            assert_eq!(s.pending_sidecar_repairs.len(), 1);
            crate::rename::tests::assert_repair_packets(
                &s.pending_sidecar_repairs[0],
                &last,
                &[
                    (sidecar_path(&to, SidecarNaming::Stem).with_extension("XMP"), b"Upper stem edits"),
                    (sidecar_path(&to, SidecarNaming::Stem), b"Lower stem edits"),
                    (sidecar_path(&to, SidecarNaming::Full).with_extension("XMP"), b"Upper full-name edits"),
                    (last.from.clone(), b"Lower full-name edits"),
                ],
            );
            // Successful repairs advance companion paths while retaining their content versions.
            let last = s.pending_sidecar_repairs[0].clone();
            fs.fail.borrow_mut().clear();
            fs.files.borrow_mut().push((last.to.to_string_lossy().into_owned(), b"Other edits".to_vec()));
            let occupied = fs.listing();
            assert!(s.apply_rename_with(&fs, &plans).is_err());
            assert_eq!(fs.listing(), occupied);
            assert_eq!(s.pending_sidecar_repairs, vec![last.clone()]);
            fs.remove_file(&last.to).unwrap();

            // A no-op Rename still repairs the detached sidecars, without a new undo step.
            let noop = s.plan_rename_with(&fs, &[PhotoId(1)], "{name}", 1);
            assert_eq!(s.apply_rename_with(&fs, &noop).unwrap(), 0);
            assert!(s.pending_sidecar_repairs.is_empty());
            assert_eq!((s.undo.len(), s.redo.len()), history);
            let repaired = fs.listing();
            assert_file_catalog_and_journal(&s, &fs, &store);
            s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap();
            let renamed = fs.listing();
            file_history_step(&mut s, &fs, false).unwrap();
            assert_eq!(fs.listing(), repaired, "new history restores the current name, not the discarded inverse");
            file_history_step(&mut s, &fs, true).unwrap();
            assert_eq!(fs.listing(), renamed);
            assert_file_catalog_and_journal(&s, &fs, &store);
        }
    }
}

#[test]
fn merged_rename_failure_keeps_rolled_back_photo_identity() {
    use crate::rename::tests::FakeFs;

    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = FakeFs::new(false, &[("/p/a.jpg", "Photo 1"), ("/p/a.xmp", "Photo 1 edits"), ("/p/b.jpg", "Photo 2")]);
    for (id, path) in [(1, "/p/a.jpg"), (2, "/p/b.jpg")] {
        let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy();
        let photo = Photo::new(PhotoId(id), Source::File { path: path.into() }, &name, "JPEG", 16, 16, "");
        s.commit("Synthetic File", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    s.persist().unwrap();
    s.undo.clear();
    for (id, name) in [(1, "c"), (2, "a"), (2, "d")] {
        select(&mut s, &[id], id);
        let plans = s.plan_rename_with(&fs, &[PhotoId(id)], name, 1);
        s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap();
    }
    assert_eq!(
        fs.listing(),
        vec![
            ("/p/c.jpg".to_string(), "Photo 1".to_string()),
            ("/p/c.xmp".to_string(), "Photo 1 edits".to_string()),
            ("/p/d.jpg".to_string(), "Photo 2".to_string()),
        ]
    );
    s.merge_undo(3, "Rename Three Times");
    assert_eq!((s.undo.len(), s.redo.len()), (1, 0));
    let moves: Vec<_> = s.file_moves(&s.undo.last().unwrap().op).iter().map(|(from, to)| (slash(from), slash(to))).collect();
    assert_eq!(moves, vec![("/p/d.jpg".to_string(), "/p/b.jpg".to_string()), ("/p/c.jpg".to_string(), "/p/a.jpg".to_string())]);
    // The second photo move sticks; the preceding d -> b move must roll back to d.
    *fs.fail.borrow_mut() = vec!["/p/c.xmp".into(), "/p/a.jpg".into()];
    let error = slash(&file_history_step(&mut s, &fs, false).unwrap_err().to_string());
    assert!(error.contains("rename /p/c.xmp: injected failure"), "{error}");
    assert!(error.contains("/p/c.jpg could not be moved back"), "{error}");
    let files = fs.listing();
    assert_eq!(
        files,
        vec![
            ("/p/a.jpg".to_string(), "Photo 1".to_string()),
            ("/p/c.xmp".to_string(), "Photo 1 edits".to_string()),
            ("/p/d.jpg".to_string(), "Photo 2".to_string()),
        ]
    );
    assert_eq!((s.undo.len(), s.redo.len()), (1, 0));
    assert_eq!(file_source(&s, 1), "/p/a.jpg");
    let path = file_source(&s, 2);
    assert_eq!(path, "/p/d.jpg", "photo 2 rolled back physically and must still identify d.jpg");
    assert_eq!(files.iter().find(|(file, _)| *file == path).map(|(_, bytes)| bytes.as_str()), Some("Photo 2"));
}

/// A step of history that renames a file and then fails part-way in the catalog, with the file then refusing to go
/// back, still hands what is left of its rollback to the other stack, and the journal says what the catalog now holds.
/// A successful catalog inverse needs a separate correction when its file stays moved.
#[test]
fn a_partly_applied_step_whose_files_cannot_be_moved_back_keeps_what_is_left_of_it() {
    use crate::rename::tests::FakeFs;
    use lightcraft_catalog::{CatalogError, Stack};

    for redo in [false, true] {
        let store = lightcraft_catalog::MemStore::new();
        let mut s = memory_library(&store);
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/b.jpg", "B")]);
        let ops = ["/p/a.jpg", "/p/b.jpg"]
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy();
                let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
                Op::AddPhoto { photo: Box::new(Photo::new(PhotoId(i as u64 + 1), Source::File { path }, &name, "JPEG", 16, 16, "")) }
            })
            .collect();
        s.commit("Photos", Op::Batch { ops }).unwrap();
        let stack = s.catalog.alloc_stack_id();
        s.commit("Stack", Op::AddStack { stack: Stack { id: stack, photos: vec![PhotoId(1), PhotoId(2)], collapsed: false } }).unwrap();
        s.persist().unwrap();
        s.undo.clear();
        // the file is renamed, the photo and its stack go, and an op fails: the stack cannot be put back before its photo
        let renamed = "/p/renamed.jpg".replace('/', std::path::MAIN_SEPARATOR_STR);
        let step = Op::Batch {
            ops: vec![
                Op::SetFile { id: PhotoId(1), file_name: "renamed.jpg".into(), source: Source::File { path: renamed } },
                Op::RemovePhoto { id: PhotoId(2) },
                Op::RemoveStack { id: stack },
                Op::SetRating { id: PhotoId(9_999), rating: 1 },
            ],
        };
        let entry = crate::UndoEntry {
            label: "Broken".into(),
            op: step,
            folder: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            stem_shares: Default::default(),
            album_selection: None,
            trash: None,
            sort: None,
            preserve_faces: None,
            leave_sidecars: false,
            masks_in_place: None,
        };
        if redo {
            s.redo.push(entry);
        } else {
            s.undo.push(entry);
        }
        // the file goes forward and then refuses to come back
        *fs.fail.borrow_mut() = vec!["renamed.jpg".into()];
        let error = file_history_step(&mut s, &fs, redo).unwrap_err();
        assert!(matches!(&error, crate::EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{error:?}");
        assert!(error.to_string().contains("could not all be moved back"), "{error}");
        let (this, other) = if redo { (&s.redo, &s.undo) } else { (&s.undo, &s.redo) };
        assert_eq!((this.len(), other.len()), (0, 1), "what is left of the step goes to the other stack");
        assert_eq!(file_source(&s, 1), "/p/renamed.jpg");
        let torn = s.catalog.to_snapshot();
        let replayed = {
            let mut again = memory_library(&store);
            again.persist().unwrap();
            again.catalog.to_snapshot()
        };
        assert_eq!(replayed, torn, "the journal and the memory agree");
    }
}

/// A photo whose old file name is empty cannot be put back by `SetFile` (it refuses an empty name), so a rename that
/// fails part-way leaves that inverse in what is left of the rollback. The files are back where they were by then, so
/// the step that finishes the rollback points the photo at them and moves nothing.
#[test]
fn what_is_left_of_a_rollback_moves_no_file_that_is_already_back() {
    use crate::rename::tests::FakeFs;
    use lightcraft_catalog::CatalogError;

    let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);
    let photo = |id: u64, path: &str, name: &str| Photo::new(PhotoId(id), Source::File { path: sep(path) }, name, "JPEG", 16, 16, "");

    // through an Undo whose catalog part fails after the file went
    for redo in [false, true] {
        let store = lightcraft_catalog::MemStore::new();
        let mut s = memory_library(&store);
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A")]);
        s.commit("Photo", Op::AddPhoto { photo: Box::new(photo(1, "/p/a.jpg", "")) }).unwrap();
        s.undo.clear();
        let step = Op::Batch {
            ops: vec![
                Op::SetFile { id: PhotoId(1), file_name: "b.jpg".into(), source: Source::File { path: sep("/p/b.jpg") } },
                Op::SetRating { id: PhotoId(9_999), rating: 1 },
            ],
        };
        let entry = crate::UndoEntry {
            label: "Broken".into(),
            op: step,
            folder: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            stem_shares: Default::default(),
            album_selection: None,
            trash: None,
            sort: None,
            preserve_faces: None,
            leave_sidecars: false,
            masks_in_place: None,
        };
        if redo {
            s.redo.push(entry);
        } else {
            s.undo.push(entry);
        }
        let error = file_history_step(&mut s, &fs, redo).unwrap_err();
        assert!(matches!(&error, crate::EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{error:?}");
        assert_eq!(fs.listing(), vec![("/p/a.jpg".to_string(), "A".to_string())], "the file went and came back");
        // finishing the rollback, the other way, must not look for the file at the new path
        file_history_step(&mut s, &fs, !redo).unwrap();
        assert_eq!(fs.listing(), vec![("/p/a.jpg".to_string(), "A".to_string())]);
        assert_eq!(file_source(&s, 1), "/p/a.jpg");
    }
}

/// The same for a rename whose catalog part fails after the files went (see the test above).
#[test]
fn what_is_left_of_a_failed_rename_moves_no_file_that_is_already_back() {
    use crate::rename::tests::FakeFs;
    use lightcraft_catalog::CatalogError;

    let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);
    let photo = |id: u64, path: &str, name: &str| Photo::new(PhotoId(id), Source::File { path: sep(path) }, name, "JPEG", 16, 16, "");
    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/c.jpg", "C")]);
    s.commit(
        "Photos",
        Op::Batch {
            ops: vec![Op::AddPhoto { photo: Box::new(photo(1, "/p/a.jpg", "")) }, Op::AddPhoto { photo: Box::new(photo(2, "/p/c.jpg", "c.jpg")) }],
        },
    )
    .unwrap();
    s.undo.clear();
    let plan = |id: u64, from: &str, to: &str, from_path: &str, to_path: &str| crate::rename::RenamePlan {
        id,
        from: from.into(),
        to: to.into(),
        from_path: Some(sep(from_path)),
        to_path: Some(sep(to_path)),
    };
    // the second photo's new name is empty, which the catalog refuses
    let plans = [plan(1, "", "b.jpg", "/p/a.jpg", "/p/b.jpg"), plan(2, "c.jpg", "", "/p/c.jpg", "/p/d.jpg")];
    let before = fs.listing();
    let error = s.apply_rename_with(&fs, &plans).unwrap_err();
    assert!(matches!(&error, crate::EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{error:?}");
    assert_eq!(fs.listing(), before, "the files are back");
    file_history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.listing(), before);
    assert_eq!(file_source(&s, 1), "/p/a.jpg");
}

/// The files go, the catalog fails on a later op and cannot put three photos back (each has an empty old file name, which
/// `SetFile` refuses), then the files are moved back and one of the moves fails while undoing the move before it fails
/// too: the first file stays back, the others stay where they went. What is left of the rollback must follow each file.
fn three_photos_whose_old_names_are_empty(redo: bool, through_rename: bool) {
    use crate::rename::tests::FakeFs;
    let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);
    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/c.jpg", "C"), ("/p/e.jpg", "E")]);
    let ops = [("/p/a.jpg", 1), ("/p/c.jpg", 2), ("/p/e.jpg", 3)]
        .iter()
        .map(|(path, id)| Op::AddPhoto { photo: Box::new(Photo::new(PhotoId(*id), Source::File { path: sep(path) }, "", "JPEG", 16, 16, "")) })
        .chain(std::iter::once(Op::AddPhoto {
            photo: Box::new(Photo::new(PhotoId(4), Source::File { path: sep("/p/g.jpg") }, "g.jpg", "JPEG", 16, 16, "")),
        }))
        .collect();
    s.commit("Photos", Op::Batch { ops }).unwrap();
    s.undo.clear();
    // calls 0 to 2 move the files; then the first move back works, the second fails and undoing the first fails too
    *fs.fail_renames.borrow_mut() = vec![4, 5];
    let error = if through_rename {
        // the fourth photo's new name is empty, which the catalog refuses
        let plan = |id: u64, from: &str, to: &str, from_path: &str, to_path: &str| crate::rename::RenamePlan {
            id,
            from: from.into(),
            to: to.into(),
            from_path: Some(sep(from_path)),
            to_path: Some(sep(to_path)),
        };
        let plans = [
            plan(1, "", "b.jpg", "/p/a.jpg", "/p/b.jpg"),
            plan(2, "", "d.jpg", "/p/c.jpg", "/p/d.jpg"),
            plan(3, "", "f.jpg", "/p/e.jpg", "/p/f.jpg"),
            plan(4, "g.jpg", "", "/p/g.jpg", "/p/g.jpg"),
        ];
        s.apply_rename_with(&fs, &plans).unwrap_err()
    } else {
        let to = |name: &str| Source::File { path: sep(&format!("/p/{name}")) };
        let step = Op::Batch {
            ops: vec![
                Op::SetFile { id: PhotoId(1), file_name: "b.jpg".into(), source: to("b.jpg") },
                Op::SetFile { id: PhotoId(2), file_name: "d.jpg".into(), source: to("d.jpg") },
                Op::SetFile { id: PhotoId(3), file_name: "f.jpg".into(), source: to("f.jpg") },
                Op::SetRating { id: PhotoId(9_999), rating: 1 },
            ],
        };
        let entry = crate::UndoEntry {
            label: "Broken".into(),
            op: step,
            folder: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            stem_shares: Default::default(),
            album_selection: None,
            trash: None,
            sort: None,
            preserve_faces: None,
            leave_sidecars: false,
            masks_in_place: None,
        };
        if redo {
            s.redo.push(entry);
        } else {
            s.undo.push(entry);
        }
        file_history_step(&mut s, &fs, redo).unwrap_err()
    };
    let moved = |list: Vec<(String, String)>| list.into_iter().map(|(p, _)| p).collect::<Vec<_>>();
    assert_eq!(moved(fs.listing()), ["/p/b.jpg", "/p/d.jpg", "/p/e.jpg"], "two files stayed where they went, one is back: {error}");
    assert!(error.to_string().contains("could not all be moved back"), "{error}");
    // what is left of the rollback follows every file where it is: the one that went back points at it, the others still move
    let step = if through_rename || redo { s.undo.last() } else { s.redo.last() };
    let Some(Op::Batch { ops }) = step.map(|e| e.op.clone()) else { panic!("what is left is a batch") };
    let kinds: Vec<(&str, u64)> = ops
        .iter()
        .map(|op| match op {
            Op::Relink { id, .. } => ("relink", id.0),
            Op::SetFile { id, .. } => ("move", id.0),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(kinds, [("relink", 3), ("move", 2), ("move", 1)], "{ops:?}");
    let recovery_is_redo = !through_rename && !redo;
    file_history_step(&mut s, &fs, recovery_is_redo).unwrap();
    assert_eq!(moved(fs.listing()), ["/p/a.jpg", "/p/c.jpg", "/p/e.jpg"]);
    file_history_step(&mut s, &fs, !recovery_is_redo).unwrap();
    assert_eq!(moved(fs.listing()), ["/p/b.jpg", "/p/d.jpg", "/p/e.jpg"]);
    assert_eq!(memory_library(&store).catalog.to_snapshot(), s.catalog.to_snapshot());
}

#[test]
fn what_is_left_of_a_rollback_follows_each_file_as_far_as_it_went_back() {
    three_photos_whose_old_names_are_empty(false, false);
    three_photos_whose_old_names_are_empty(true, false);
}

#[test]
fn what_is_left_of_a_failed_rename_follows_each_file_as_far_as_it_went_back() {
    three_photos_whose_old_names_are_empty(false, true);
}

/// The files of a rename moved, then the catalog refused the change, then moving them back failed for the photo and
/// stranded a sidecar: the sidecar's repair is kept (the next rename or a retry puts it back), not dropped with the
/// error text.
#[test]
fn a_refused_rename_whose_files_cannot_all_go_back_keeps_the_stranded_sidecar_repair() {
    use crate::rename::tests::FakeFs;
    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let fs = FakeFs::new(false, &[("/p/a.jpg", "Photo"), ("/p/a.xmp", "Edits")]);
    let photo = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 16, 16, "");
    s.commit("Synthetic File", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.persist().unwrap();
    s.undo.clear();
    select(&mut s, &[1], 1);
    let mut plans = s.plan_rename_with(&fs, &[PhotoId(1)], "Trip", 1);
    // the catalog refuses an empty file name, after the files moved (renames 0: the photo, 1: its sidecar)
    plans[0].to = String::new();
    // moving back: the photo goes (2), its sidecar can't (3), and the photo can't be put where it was (4)
    *fs.fail_renames.borrow_mut() = vec![3, 4];
    let error = slash(&s.apply_rename_with(&fs, &plans).unwrap_err().to_string());
    assert!(error.contains("the renamed files could not all be moved back"), "{error}");
    assert_eq!(s.pending_sidecar_repairs.len(), 1, "the stranded sidecar is kept for a repair: {error}");
}

/// #4819: a successful catalog inverse disappears from the remaining rollback,
/// even when its file cannot return. Check a rename and both history directions.
#[test]
fn partial_rollback_follows_a_stranded_original_and_recovers_it() {
    use crate::rename::tests::FakeFs;

    for command in ["rename", "undo", "redo"] {
        let store = lightcraft_catalog::MemStore::new();
        let mut s = memory_library(&store);
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/c.jpg", "C"), ("/p/e.jpg", "E")]);
        let before = fs.listing();
        let path = |name: &str| format!("/p/{name}").replace('/', std::path::MAIN_SEPARATOR_STR);
        let rows = [(1, "a.jpg", "a.jpg", "b.jpg"), (2, "c.jpg", "", "d.jpg"), (3, "e.jpg", "e.jpg", "")];
        for (id, from, name, _) in rows {
            let photo = Photo::new(PhotoId(id), Source::File { path: path(from) }, name, "JPEG", 16, 16, "");
            s.commit("Photo", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        // This copy's SetFile is after the rejected op. It never ran, but
        // its original moved and the copy must follow it in both directions.
        let mut copy = (**s.catalog.photo(PhotoId(1)).unwrap()).clone();
        copy.id = PhotoId(4);
        copy.copy_of = Some(PhotoId(1));
        s.commit("Copy", Op::AddPhoto { photo: Box::new(copy) }).unwrap();
        s.persist().unwrap();
        s.undo.clear();
        // The third name fails. Only photo 2's inverse fails (empty old name).
        // File C returns, A cannot, and undoing C's return also fails.
        *fs.fail_renames.borrow_mut() = vec![3, 4];
        let plans = rows.map(|(id, from, name, to)| crate::rename::RenamePlan {
            id,
            from: name.into(),
            to: to.into(),
            from_path: Some(path(from)),
            to_path: Some(path(if to.is_empty() { from } else { to })),
        });
        let error = if command == "rename" {
            s.execute_fn("photo.rename", |s| Ok(json!(s.apply_rename_with(&fs, &plans)?))).unwrap_err()
        } else {
            let mut ops: Vec<_> = plans
                .into_iter()
                .map(|p| Op::SetFile { id: PhotoId(p.id), file_name: p.to, source: Source::File { path: p.to_path.unwrap() } })
                .collect();
            ops.push(Op::SetFile { id: PhotoId(4), file_name: "b.jpg".into(), source: Source::File { path: path("b.jpg") } });
            let entry = crate::UndoEntry {
                label: "Rename".into(),
                op: Op::Batch { ops },
                folder: None,
                retry_inverse: vec![],
                retry_sidecars: vec![],
                stem_shares: Default::default(),
                album_selection: None,
                trash: None,
                sort: None,
                preserve_faces: None,
                leave_sidecars: false,
                masks_in_place: None,
            };
            if command == "undo" {
                s.undo.push(entry);
            } else {
                s.redo.push(entry);
            }
            file_history_step(&mut s, &fs, command == "redo").unwrap_err()
        };
        assert!(error.to_string().contains("could not all be moved back"), "{error}");
        assert!(fs.listing().contains(&("/p/b.jpg".into(), "A".into())));
        assert_eq!(file_source(&s, 1), "/p/b.jpg", "{command}: follow the stranded file");
        assert_eq!(file_source(&s, 4), "/p/b.jpg");
        assert_file_catalog_and_journal(&s, &fs, &store);
        file_history_step(&mut s, &fs, command == "undo").unwrap();
        assert_eq!(fs.listing(), before);
        assert_eq!(file_source(&s, 1), "/p/a.jpg");
        assert_eq!(file_source(&s, 2), "/p/c.jpg");
        assert_eq!(file_source(&s, 4), "/p/a.jpg");
        assert_eq!(memory_library(&store).catalog.to_snapshot(), s.catalog.to_snapshot());
    }
}

/// A wholly rejected catalog change has no recovery step to extend. If
/// physical compensation fails it needs an undoable, journaled correction.
#[test]
fn refused_catalog_rename_with_stranded_file_can_be_undone() {
    use crate::rename::tests::FakeFs;
    for command in ["rename", "undo", "redo"] {
        let store = lightcraft_catalog::MemStore::new();
        let mut s = memory_library(&store);
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A")]);
        let before = fs.listing();
        let photo = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 16, 16, "");
        s.commit("Photo", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        s.persist().unwrap();
        s.undo.clear();
        let mut plans = s.plan_rename_with(&fs, &[PhotoId(1)], "Trip", 1);
        plans[0].to.clear();
        *fs.fail_renames.borrow_mut() = vec![1];
        if command == "rename" {
            s.execute_fn("photo.rename", |s| Ok(json!(s.apply_rename_with(&fs, &plans)?))).unwrap_err();
        } else {
            let entry = crate::UndoEntry {
                label: "Rename".into(),
                op: Op::SetFile { id: PhotoId(1), file_name: String::new(), source: Source::File { path: plans[0].to_path.clone().unwrap() } },
                folder: None,
                retry_inverse: vec![],
                retry_sidecars: vec![],
                stem_shares: Default::default(),
                album_selection: None,
                trash: None,
                sort: None,
                preserve_faces: None,
                leave_sidecars: false,
                masks_in_place: None,
            };
            if command == "undo" {
                s.undo.push(entry)
            } else {
                s.redo.push(entry)
            }
            file_history_step(&mut s, &fs, command == "redo").unwrap_err();
        }
        assert_ne!(fs.listing(), before);
        assert_file_catalog_and_journal(&s, &fs, &store);
        file_history_step(&mut s, &fs, command == "undo").unwrap();
        assert_eq!(fs.listing(), before);
        assert_file_catalog_and_journal(&s, &fs, &store);
        file_history_step(&mut s, &fs, command != "undo").unwrap();
        assert_ne!(fs.listing(), before);
        assert_file_catalog_and_journal(&s, &fs, &store);
    }
}

#[test]
fn stale_rename_never_takes_a_replacement_file() {
    use crate::rename::tests::FakeFs;
    let fs = FakeFs::new(false, &[("/p/a.jpg", "replacement"), ("/p/b.jpg", "A")]);
    let mut s = Session::new();
    let source = |name: &str| Source::File { path: format!("/p/{name}") };
    let id = PhotoId(1);
    let photo = Photo::new(id, source("a.jpg"), "a.jpg", "JPEG", 16, 16, "");
    s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let plans = s.plan_rename_with(&fs, &[id], "Trip", 1);
    s.commit("Relink", Op::Relink { id, file_name: "b.jpg".into(), source: source("b.jpg"), format: None, kind: None }).unwrap();
    let before = fs.listing();
    assert!(s.apply_rename_with(&fs, &plans).is_err());
    assert_eq!(fs.listing(), before);
}

#[test]
fn case_only_failure_never_strands_original_or_packet_under_a_temporary_name() {
    use crate::rename::tests::FakeFs;
    // Renames in order: 0 the original, 1 its packet, 2 the original back when the packet fails.
    let cases = [("original fails", vec![0], 1), ("packet fails, original goes back", vec![1], 3), ("packet and compensation fail", vec![1, 2], 3)];
    for (case, faults, renames) in cases {
        let fs = FakeFs::new(true, &[("/p/a.jpg", "A"), ("/p/a.xmp", "X")]);
        let mut s = Session::new();
        let photo = Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 16, 16, "");
        s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        s.undo.clear();
        let before = fs.listing();
        let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "A", 1);
        fs.renames.set(0);
        *fs.fail_renames.borrow_mut() = faults.clone();
        let err = s.apply_rename_with(&fs, &plans).unwrap_err().to_string();
        assert!(err.contains("injected failure"), "{case}: {err}");
        // every fault was reached, and nothing ran after the expected compensation
        assert_eq!(fs.renames.get(), renames, "{case}");
        assert!(faults.iter().all(|&f| f < renames), "{case}");
        fs.fail_renames.borrow_mut().clear();
        let listing = fs.listing();
        assert!(listing.iter().all(|(p, _)| p == "/p/a.jpg" || p == "/p/a.xmp" || p == "/p/A.jpg" || p == "/p/A.xmp"), "{case}: {listing:?}");
        if case == "packet and compensation fail" {
            // the original stays under its new spelling and the catalog follows it
            assert_eq!(listing, vec![("/p/A.jpg".into(), "A".into()), ("/p/a.xmp".into(), "X".into())], "{case}");
            assert_eq!(s.undo.len(), 1, "{case}");
            s.undo_step_with(&fs).unwrap();
        } else {
            assert!(s.undo.is_empty(), "{case}");
        }
        assert_eq!(fs.listing(), before, "{case}");
        assert!(matches!(&s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path } if path == "/p/a.jpg"), "{case}");
    }
}

/// A library on a volume where a change of letter case takes two steps ([`crate::rename::tests::HopFs`]): `files` are
/// its files, and those that are no sidecar its photos (ids from 1, in order). Photo 1 also has a virtual copy.
fn two_step_library(files: &[(&str, &str)]) -> (Session, crate::rename::tests::HopFs, lightcraft_catalog::MemStore) {
    let store = lightcraft_catalog::MemStore::new();
    let mut s = memory_library(&store);
    let photos = files.iter().map(|(path, _)| *path).filter(|path| !path.ends_with(".xmp"));
    for (id, path) in (1..).zip(photos) {
        let name = path.rsplit('/').next().unwrap();
        let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
        let mut photo = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 16, 16, "");
        if name.ends_with(".CR3") {
            photo.kind = lightcraft_catalog::MediaKind::Raw;
        }
        s.commit("Photo", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let mut copy = (**s.catalog.photo(PhotoId(1)).unwrap()).clone();
    copy.id = PhotoId(100);
    copy.copy_of = Some(PhotoId(1));
    s.commit("Copy", Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    s.persist().unwrap();
    s.undo.clear();
    (s, crate::rename::tests::HopFs::new(files), store)
}

/// Renames photos 1 to `n` with `template`; what a CLI or automation caller gets back.
fn rename_photos(s: &mut Session, fs: &dyn crate::rename::MoveFs, n: u64, template: &str) -> Result<(), String> {
    let ids: Vec<PhotoId> = (1..=n).map(PhotoId).collect();
    let plans = s.plan_rename_with(fs, &ids, template, 1);
    s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(fs, &plans)?}))).map(|_| ()).map_err(|e| slash(&e.to_string()))
}

/// Every photo's file is where the library says, and a library opened from the journal says the same.
fn assert_library_follows_files(s: &Session, fs: &crate::rename::tests::HopFs, store: &lightcraft_catalog::MemStore, case: &str) {
    let files = fs.fs.listing();
    for photo in s.catalog.photos() {
        let path = file_source(s, photo.id.0);
        assert!(files.iter().any(|(file, _)| *file == path), "{case}: photo {} points to missing {path}: {files:?}", photo.id.0);
    }
    assert_eq!(memory_library(store).catalog.to_snapshot(), s.catalog.to_snapshot(), "{case}");
}

/// What undo and redo of a rename that left files under temporary names must bring about.
struct Recovery<'a> {
    /// The files before the rename: undo brings them back.
    before: &'a [(String, String)],
    /// Where redo takes files from there (from, to): the photos the rename left away from their old names go to the names
    /// it meant them to get, with their sidecars. Every other file stays.
    redone: &'a [(&'a str, &'a str)],
    /// The bytes of each packet that an undo which fails has copied by then.
    copied: &'a [&'a str],
}

/// Given a rename that left files under temporary names, its undo step brings everything back once the disk works
/// again, and redoing that step takes the files on to the names they were meant to get, never to a temporary one.
fn assert_undo_recovers(s: &mut Session, fs: &crate::rename::tests::HopFs, store: &lightcraft_catalog::MemStore, expected: Recovery<'_>, case: &str) {
    let Recovery { before, redone, copied } = expected;
    let mut after = before.to_vec();
    for (path, _) in &mut after {
        if let Some((_, to)) = redone.iter().find(|(from, _)| from == path) {
            *path = to.to_string();
        }
    }
    after.sort();
    let contents = |list: Vec<(String, String)>, more: &[&str]| {
        let mut v: Vec<String> = list.into_iter().map(|(_, bytes)| bytes).chain(more.iter().map(|bytes| bytes.to_string())).collect();
        v.sort();
        v
    };
    // the fault is still there: undo fails too, loses nothing and can be tried again
    assert_eq!(s.undo.len(), 1, "{case}");
    assert!(file_history_step(s, fs, false).is_err(), "{case}");
    assert_eq!((s.undo.len(), s.redo.len()), (1, 0), "{case}");
    assert_eq!(contents(fs.fs.listing(), &[]), contents(before.to_vec(), copied), "{case}");
    assert_library_follows_files(s, fs, store, case);

    fs.faults.borrow_mut().clear();
    for _ in 0..2 {
        file_history_step(s, fs, false).unwrap();
        assert_eq!(fs.fs.listing(), before, "{case}");
        assert_library_follows_files(s, fs, store, case);
        file_history_step(s, fs, true).unwrap();
        assert_eq!(fs.fs.listing(), after, "{case}: redo");
        assert_library_follows_files(s, fs, store, case);
    }
}

const TWO_STEP_FILES: [(&str, &str); 6] = [
    ("/p/IMG_1.JPG", "One"),
    ("/p/IMG_1.xmp", "One edits"),
    ("/p/IMG_1.JPG.xmp", "One own edits"),
    ("/p/IMG_2.JPG", "Two"),
    ("/p/IMG_2.xmp", "Two edits"),
    ("/p/IMG_3.JPG", "Three"),
];
/// Where a rename to `img_{seq}` takes each photo of [`TWO_STEP_FILES`] with its sidecars.
const FIRST_RENAMED: [(&str, &str); 3] =
    [("/p/IMG_1.JPG", "/p/img_1.JPG"), ("/p/IMG_1.xmp", "/p/img_1.xmp"), ("/p/IMG_1.JPG.xmp", "/p/img_1.JPG.xmp")];
const SECOND_RENAMED: [(&str, &str); 2] = [("/p/IMG_2.JPG", "/p/img_2.JPG"), ("/p/IMG_2.xmp", "/p/img_2.xmp")];
const THIRD_RENAMED: [(&str, &str); 1] = [("/p/IMG_3.JPG", "/p/img_3.JPG")];

/// Issue #5848: a change of letter case that goes through a temporary name can fail at its second step and then again
/// when the file is moved back. Whichever file of the batch that happens to, on the way there or on the way back, the
/// error says where it is, the library and its journal follow the photo there, and Undo brings it back with its sidecars.
#[test]
fn a_file_left_under_its_temporary_name_is_followed_and_undone() {
    use crate::rename::tests::Fault;
    let hop = |name| Fault { hop: true, name, times: usize::MAX };
    let plain = |name| Fault { hop: false, name, times: usize::MAX };
    // (a photo that went back, with only its sidecar left behind, was not renamed: redo has nothing to take on)
    let cases: [(_, _, _, &[(&str, &str)]); 7] = [
        ("photo", vec![hop("IMG_1.JPG")], 1, &FIRST_RENAMED),
        ("photo after others", vec![hop("IMG_2.JPG")], 1, &SECOND_RENAMED),
        ("sidecar", vec![hop("IMG_1.xmp")], 1, &[]),
        ("photo on its way back after another failed", vec![plain("IMG_3.JPG"), hop("img_1.JPG")], 1, &FIRST_RENAMED),
        ("sidecar on its way back after another photo failed", vec![plain("IMG_3.JPG"), hop("img_1.xmp")], 1, &[]),
        ("sidecar, and then its photo on its way back", vec![hop("IMG_1.JPG.xmp"), hop("img_1.JPG")], 2, &FIRST_RENAMED),
        ("sidecar whose photo stays at the new name", vec![hop("IMG_1.xmp"), plain("img_1.JPG")], 1, &FIRST_RENAMED),
    ];
    for (case, faults, left, redone) in cases {
        let (mut s, fs, store) = two_step_library(&TWO_STEP_FILES);
        let before = fs.fs.listing();
        *fs.faults.borrow_mut() = faults;
        let error = rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
        let temporary = fs.temporary();
        assert_eq!(temporary.len(), left, "{case}: {:?}", fs.fs.listing());
        assert!(temporary.iter().all(|path| error.contains(path)), "{case}: {error}");
        assert_eq!(file_source(&s, 1), file_source(&s, 100), "{case}: a virtual copy follows its file");
        assert_library_follows_files(&s, &fs, &store, case);
        assert_undo_recovers(&mut s, &fs, &store, Recovery { before: &before, redone, copied: &[] }, case);
    }
}

/// Issue #5848: when the disk works again by the time the rest of the batch is back, the rollback also puts back the
/// file under the temporary name, with its sidecars: nothing is left to undo.
#[test]
fn rollback_puts_back_a_file_left_under_its_temporary_name() {
    use crate::rename::tests::Fault;
    // (the second step and the move back fail, then the fault is over)
    let hop = |name| Fault { hop: true, name, times: 2 };
    let cases = [
        ("photo after others", vec![hop("IMG_2.JPG")]),
        ("sidecar", vec![hop("IMG_1.xmp")]),
        ("photo on its way back after another failed", vec![Fault { hop: false, name: "IMG_3.JPG", times: 1 }, hop("img_1.JPG")]),
        ("sidecar, and then its photo on its way back", vec![hop("IMG_1.JPG.xmp"), hop("img_1.JPG")]),
    ];
    for (case, faults) in cases {
        let (mut s, fs, store) = two_step_library(&TWO_STEP_FILES);
        let before = fs.fs.listing();
        *fs.faults.borrow_mut() = faults;
        let error = rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
        assert!(fs.faults.borrow().iter().all(|f| f.times == 0), "{case}: every fault was met");
        assert_eq!(fs.fs.listing(), before, "{case}");
        assert!(error.contains("after all"), "{case}: the error says it is back: {error}");
        assert!(s.undo.is_empty() && s.pending_sidecar_repairs.is_empty(), "{case}");
        assert_library_follows_files(&s, &fs, &store, case);
    }
}

/// Issue #5848: of a raw and its JPEG, the one left under a temporary name keeps its own packet. (The library sees one
/// photo of that stem while the other is away: that one must not end up with the packet, nor block Undo with it.)
#[test]
fn a_pair_with_one_file_under_its_temporary_name_keeps_each_packet() {
    use crate::rename::tests::Fault;
    let files = [("/p/IMG_1.CR3", "Raw"), ("/p/IMG_1.xmp", "Raw edits"), ("/p/IMG_1.JPG", "Jpeg"), ("/p/IMG_1.JPG.xmp", "Jpeg edits")];
    let raw = [("/p/IMG_1.CR3", "/p/img_1.CR3"), ("/p/IMG_1.xmp", "/p/img_1.xmp")];
    let jpeg = [("/p/IMG_1.JPG", "/p/img_1.JPG"), ("/p/IMG_1.JPG.xmp", "/p/img_1.JPG.xmp")];
    for (name, packet, redone) in [("IMG_1.CR3", "/p/IMG_1.xmp", raw), ("IMG_1.JPG", "/p/IMG_1.JPG.xmp", jpeg)] {
        let (mut s, fs, store) = two_step_library(&files);
        let before = fs.fs.listing();
        *fs.faults.borrow_mut() = vec![Fault { hop: true, name, times: usize::MAX }];
        let error = rename_photos(&mut s, &fs, 2, "img_1").unwrap_err();
        assert_eq!(fs.temporary().len(), 1, "{name}");
        assert!(error.contains(packet), "the error says where its sidecar is: {error}");
        assert_library_follows_files(&s, &fs, &store, name);
        assert_undo_recovers(&mut s, &fs, &store, Recovery { before: &before, redone: &redone, copied: &[] }, name);
    }
}

/// Issue #5848: a name too long to keep whole in the temporary one still keeps its extension there, so the library can
/// read the photo and its two sidecars don't both want one name.
#[test]
fn a_long_named_photo_left_under_its_temporary_name_keeps_its_kind_and_sidecars() {
    use crate::rename::tests::Fault;
    let stem = format!("/p/{}", "Sunrise ".repeat(25));
    let paths = [format!("{stem}A.JPG"), format!("{stem}A.xmp"), format!("{stem}A.JPG.xmp")];
    let files = [(paths[0].as_str(), "Photo"), (paths[1].as_str(), "Stem edits"), (paths[2].as_str(), "Own edits")];
    let (mut s, fs, store) = two_step_library(&files);
    let before = fs.fs.listing();
    *fs.faults.borrow_mut() = vec![Fault { hop: true, name: ".JPG", times: usize::MAX }];
    let template = format!("{}a", "sunrise ".repeat(25));
    rename_photos(&mut s, &fs, 1, &template).unwrap_err();
    assert!(crate::import::is_supported(std::path::Path::new(&file_source(&s, 1))), "{}", file_source(&s, 1));
    let renamed = [".JPG", ".xmp", ".JPG.xmp"].map(|end| format!("/p/{template}{end}"));
    let redone: Vec<(&str, &str)> = paths.iter().zip(&renamed).map(|(from, to)| (from.as_str(), to.as_str())).collect();
    assert_undo_recovers(&mut s, &fs, &store, Recovery { before: &before, redone: &redone, copied: &[] }, "long name");
}

/// Issue #5848: undoing or redoing a change of letter case can leave the photo under a temporary name as well. The step
/// stays where it was, the library follows the photo, and trying again finishes the step.
#[test]
fn a_history_step_that_leaves_a_photo_under_its_temporary_name_can_be_tried_again() {
    use crate::rename::tests::Fault;
    for redo in [false, true] {
        let (mut s, fs, store) = two_step_library(&TWO_STEP_FILES);
        let before = fs.fs.listing();
        rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap();
        let renamed = fs.fs.listing();
        if redo {
            file_history_step(&mut s, &fs, false).unwrap();
        }
        let name = if redo { "IMG_1.JPG" } else { "img_1.JPG" };
        *fs.faults.borrow_mut() = vec![Fault { hop: true, name, times: usize::MAX }];
        let history = (s.undo.len(), s.redo.len());
        let error = slash(&file_history_step(&mut s, &fs, redo).unwrap_err().to_string());
        assert_eq!((s.undo.len(), s.redo.len()), history);
        assert_eq!(fs.temporary(), [file_source(&s, 1)], "{error}");
        assert_library_follows_files(&s, &fs, &store, name);
        fs.faults.borrow_mut().clear();
        for direction in [redo, !redo, redo] {
            file_history_step(&mut s, &fs, direction).unwrap();
            assert_eq!(&fs.fs.listing(), if direction { &renamed } else { &before });
            assert_library_follows_files(&s, &fs, &store, name);
        }
    }
}

/// Issue #5848: the catalog refused a rename whose files had moved, and moving them back left one under a temporary
/// name: the correction the library makes points there too, and can be undone.
#[test]
fn a_refused_rename_that_leaves_a_photo_under_its_temporary_name_can_be_undone() {
    use crate::rename::tests::Fault;
    let (mut s, fs, store) = two_step_library(&TWO_STEP_FILES);
    let before = fs.fs.listing();
    let mut plans = s.plan_rename_with(&fs, &[PhotoId(1), PhotoId(2), PhotoId(3)], "img_{seq}", 1);
    plans[1].to.clear(); // (the catalog refuses an empty file name)
    *fs.faults.borrow_mut() = vec![Fault { hop: true, name: "img_2.JPG", times: usize::MAX }];
    s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap_err();
    assert_eq!(fs.temporary(), [file_source(&s, 2)]);
    assert!(!s.catalog.photo(PhotoId(2)).unwrap().file_name.contains("lc-respell"), "the grid never shows the temporary name");
    assert_library_follows_files(&s, &fs, &store, "refused");
    // (moving back is all or nothing too: the other two photos stay renamed, and are part of the step)
    assert_eq!([1, 3].map(|id| file_source(&s, id)), ["/p/img_1.JPG", "/p/img_3.JPG"]);
    let redone = [&FIRST_RENAMED[..], &SECOND_RENAMED, &THIRD_RENAMED].concat();
    assert_undo_recovers(&mut s, &fs, &store, Recovery { before: &before, redone: &redone, copied: &[] }, "refused");
}

/// Issue #5848: on the way back after such a refusal a sidecar can stop at a temporary name as well, and then the photo that
/// is to rejoin it. The error says where both are, undo brings everything back, and a packet another file shares stays with
/// that file.
#[test]
fn a_refused_rename_that_leaves_a_sidecar_under_its_temporary_name_can_be_undone() {
    // (the renames that fail, by number: a name alone would stop the way there, too. Photo 1 goes back last. Its own sidecar
    // takes three, the third to put it back, then the photo another three; the last number is the one more try each gets)
    let cases: [(_, _, &[usize], _); 5] = [
        ("sidecar", false, &[21, 22, 25], 1),
        ("sidecar and photo", false, &[21, 22, 24, 25, 32], 2),
        ("sidecar that can't start, and photo", false, &[20, 22, 23, 30], 1),
        ("sidecar whose photo stays at the old name", false, &[21, 22, 23], 1),
        ("sidecar and photo beside a raw", true, &[15, 16, 18, 19, 24], 2),
    ];
    for (case, shared, failing, left) in cases {
        let (mut s, fs, store) = if shared { shared_packet_library() } else { two_step_library(&TWO_STEP_FILES) };
        let before = fs.fs.listing();
        let mut plans = s.plan_rename_with(&fs, &[PhotoId(1), PhotoId(2), PhotoId(3)], "img_{seq}", 1);
        plans[1].to.clear(); // (the catalog refuses an empty file name)
        *fs.fs.fail_renames.borrow_mut() = failing.to_vec();
        let error = s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap_err();
        let (error, temporary) = (slash(&error.to_string()), fs.temporary());
        assert_eq!(temporary.len(), left, "{case}: {:?}", fs.fs.listing());
        assert!(temporary.iter().all(|path| error.contains(path)), "{case}: {error}");
        assert_library_follows_files(&s, &fs, &store, case);
        if shared {
            // (renamed again from there, the photo gets a copy of the raw's packet)
            rename_photos(&mut s, &fs, 1, "Trip_{seq}").unwrap();
            let files = fs.fs.listing();
            assert!(["/p/IMG_1.xmp", "/p/Trip_1.xmp"].iter().all(|path| files.contains(&(path.to_string(), "One edits".into()))), "{files:?}");
            file_history_step(&mut s, &fs, false).unwrap();
        }
        file_history_step(&mut s, &fs, false).unwrap();
        assert_eq!(fs.fs.listing(), before, "{case}");
        assert_library_follows_files(&s, &fs, &store, case);
        file_history_step(&mut s, &fs, true).unwrap();
        assert!(fs.temporary().is_empty(), "{case}: {:?}", fs.fs.listing());
        assert_library_follows_files(&s, &fs, &store, case);
    }
}

/// Issue #5848: a sidecar still waiting for its repair can be left under a temporary name by the repair itself; the next
/// try takes it from there.
#[test]
fn a_sidecar_repair_that_stops_at_a_temporary_name_goes_on_from_there() {
    use crate::rename::tests::Fault;
    let (mut s, fs, store) = two_step_library(&TWO_STEP_FILES);
    let before = fs.fs.listing();
    // the third photo fails, and the first one's sidecar can't start its way back
    *fs.faults.borrow_mut() = ["IMG_3.JPG", "img_1.xmp"].map(|name| Fault { hop: false, name, times: 1 }).into();
    rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
    assert!(fs.temporary().is_empty() && fs.fs.listing() != before);
    *fs.faults.borrow_mut() = vec![Fault { hop: true, name: "img_1.xmp", times: 2 }];
    assert!(file_history_step(&mut s, &fs, false).is_err());
    assert_eq!(fs.temporary().len(), 1);
    file_history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.fs.listing(), before);
    assert_library_follows_files(&s, &fs, &store, "repair");
}

/// Issue #5848: the error also offers another rename as the way out: it takes the photo from the temporary name to the
/// new one, with its sidecars.
#[test]
fn a_photo_left_under_its_temporary_name_can_be_renamed_again() {
    use crate::rename::tests::Fault;
    let (mut s, fs, store) = two_step_library(&TWO_STEP_FILES);
    *fs.faults.borrow_mut() = vec![Fault { hop: true, name: "IMG_1.JPG", times: usize::MAX }];
    rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
    fs.faults.borrow_mut().clear();
    rename_photos(&mut s, &fs, 1, "Trip_{seq}").unwrap();
    let files = fs.fs.listing();
    for (path, bytes) in [("/p/Trip_1.JPG", "One"), ("/p/Trip_1.xmp", "One edits"), ("/p/Trip_1.JPG.xmp", "One own edits")] {
        assert!(files.contains(&(path.to_string(), bytes.to_string())), "{path}: {files:?}");
    }
    assert_library_follows_files(&s, &fs, &store, "renamed again");
}

/// [`TWO_STEP_FILES`] and two raws the library doesn't have: the first photo shares `/p/IMG_1.xmp` with one, the second
/// `/p/IMG_2.xmp` with the other.
fn shared_packet_library() -> (Session, crate::rename::tests::HopFs, lightcraft_catalog::MemStore) {
    let (s, fs, store) = two_step_library(&TWO_STEP_FILES);
    fs.fs.files.borrow_mut().extend([("/p/IMG_1.CR3".into(), b"Raw one".to_vec()), ("/p/IMG_2.CR3".into(), b"Raw two".to_vec())]);
    (s, fs, store)
}

/// The moments a rename of all photos can leave the first one under its temporary name: before its sidecars were looked
/// at, after one of them failed, and after they were done. With each, the packets a failed undo has copied by then.
fn first_photo_left() -> [(&'static str, Vec<crate::rename::tests::Fault>, &'static [&'static str]); 3] {
    use crate::rename::tests::Fault;
    let hop = |name| Fault { hop: true, name, times: usize::MAX };
    let another = Fault { hop: false, name: "IMG_3.JPG", times: usize::MAX };
    [
        ("photo", vec![hop("IMG_1.JPG")], &["One edits"]),
        // (its own sidecar still can't leave its temporary name, and comes first)
        ("own sidecar, and then its photo on its way back", vec![hop("IMG_1.JPG.xmp"), hop("img_1.JPG")], &[]),
        ("photo on its way back after another failed", vec![another, hop("img_1.JPG")], &["One edits"]),
    ]
}

/// Issue #5848: a change of letter case leaves a stem sidecar that another file shares where it is. A photo that ends up
/// under a temporary name still gets its copy when it is renamed from there, as it would from its old name (issue #92),
/// and undoing both steps brings back the files there were.
#[test]
fn a_photo_left_under_its_temporary_name_is_renamed_again_with_a_copy_of_its_shared_packet() {
    for (case, faults, _) in first_photo_left() {
        let (mut s, fs, store) = shared_packet_library();
        let before = fs.fs.listing();
        *fs.faults.borrow_mut() = faults;
        rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
        assert!(fs.temporary().contains(&file_source(&s, 1)), "{case}: {:?}", fs.fs.listing());
        fs.faults.borrow_mut().clear();
        rename_photos(&mut s, &fs, 1, "Trip_{seq}").unwrap();
        let files = fs.fs.listing();
        let photo = [("/p/Trip_1.JPG", "One"), ("/p/Trip_1.xmp", "One edits"), ("/p/Trip_1.JPG.xmp", "One own edits")];
        for (path, bytes) in photo.into_iter().chain([("/p/IMG_1.CR3", "Raw one"), ("/p/IMG_1.xmp", "One edits")]) {
            assert!(files.contains(&(path.to_string(), bytes.to_string())), "{case}: {path}: {files:?}");
        }
        assert!(fs.temporary().is_empty(), "{case}: {files:?}");
        assert_library_follows_files(&s, &fs, &store, case);
        for _ in 0..2 {
            file_history_step(&mut s, &fs, false).unwrap();
        }
        assert_eq!(fs.fs.listing(), before, "{case}");
        assert_library_follows_files(&s, &fs, &store, case);
    }
}

/// Issue #5848: undo of such a rename takes the photo back beside the packet it shares. The copy it was given under its
/// temporary name (an undo that failed made it) goes, and redo leaves the packet where it is.
#[test]
fn undo_leaves_no_copy_of_a_shared_packet_under_a_temporary_name() {
    let redone = [("/p/IMG_1.JPG", "/p/img_1.JPG"), ("/p/IMG_1.JPG.xmp", "/p/img_1.JPG.xmp")];
    for (case, faults, copied) in first_photo_left() {
        let (mut s, fs, store) = shared_packet_library();
        let before = fs.fs.listing();
        *fs.faults.borrow_mut() = faults;
        rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
        assert_undo_recovers(&mut s, &fs, &store, Recovery { before: &before, redone: &redone, copied }, case);
    }
}

/// Issue #5848: on this volume a packet spelled `.XMP` answers to `.xmp` too, and so does its copy under a temporary name:
/// that is one file, which undo removes once.
#[test]
fn undo_removes_a_copy_of_a_shared_packet_spelled_in_upper_case_once() {
    for (case, faults, _) in first_photo_left() {
        let (mut s, fs, store) = shared_packet_library();
        for (path, _) in fs.fs.files.borrow_mut().iter_mut().filter(|(path, _)| path == "/p/IMG_1.xmp") {
            *path = "/p/IMG_1.XMP".into();
        }
        let before = fs.fs.listing();
        *fs.faults.borrow_mut() = faults;
        rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
        fs.faults.borrow_mut().clear();
        file_history_step(&mut s, &fs, false).unwrap();
        assert_eq!(fs.fs.listing(), before, "{case}");
        assert_library_follows_files(&s, &fs, &store, case);
    }
}

/// Issue #5848: a copy that was changed since holds the photo's own edits: undo keeps it, and the packet it was made from.
#[test]
fn undo_keeps_a_changed_copy_of_a_shared_packet() {
    use crate::rename::tests::Fault;
    let (mut s, fs, store) = shared_packet_library();
    let mut expected = fs.fs.listing();
    *fs.faults.borrow_mut() = vec![Fault { hop: true, name: "IMG_1.JPG", times: usize::MAX }];
    rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
    // (this one makes the copy, and fails)
    file_history_step(&mut s, &fs, false).unwrap_err();
    let copy = file_source(&s, 1).replace(".JPG", ".xmp");
    for (_, bytes) in fs.fs.files.borrow_mut().iter_mut().filter(|(path, _)| slash(path) == copy) {
        *bytes = b"Newer edits".to_vec();
    }
    fs.faults.borrow_mut().clear();
    file_history_step(&mut s, &fs, false).unwrap();
    expected.push((copy, "Newer edits".into()));
    expected.sort();
    assert_eq!(fs.fs.listing(), expected);
    assert_library_follows_files(&s, &fs, &store, "changed copy");
}

/// Issue #5848: an undo that has put one photo back, without its copy, and then fails at another takes the first one to
/// its temporary name again, with the copy.
#[test]
fn an_undo_taken_back_makes_a_removed_copy_of_a_shared_packet_again() {
    use crate::rename::tests::Fault;
    let hop = |name| Fault { hop: true, name, times: usize::MAX };
    let (mut s, fs, store) = shared_packet_library();
    let before = fs.fs.listing();
    *fs.faults.borrow_mut() = vec![Fault { hop: false, name: "IMG_3.JPG", times: 1 }, hop("img_1.JPG"), hop("img_2.JPG")];
    rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
    file_history_step(&mut s, &fs, false).unwrap_err();
    let left = fs.fs.listing();
    assert_eq!(fs.temporary().len(), 5, "two photos, a copy each, and the first one's own sidecar: {left:?}");
    // (whichever goes first, the other one stops the undo)
    for name in ["img_1.JPG", "img_2.JPG"] {
        *fs.faults.borrow_mut() = vec![hop(name)];
        file_history_step(&mut s, &fs, false).unwrap_err();
        assert_eq!(fs.fs.listing(), left, "{name}");
        assert_library_follows_files(&s, &fs, &store, name);
    }
    fs.faults.borrow_mut().clear();
    file_history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.fs.listing(), before);
    assert_library_follows_files(&s, &fs, &store, "undone");
}

/// Issue #5848: when that copy can't be made again right away, it is made before the photo moves on: another rename still
/// takes it along, and undo leaves none behind.
#[test]
fn a_removed_copy_of_a_shared_packet_that_cannot_be_made_again_is_made_later() {
    use crate::rename::tests::Fault;
    let hop = |name| Fault { hop: true, name, times: usize::MAX };
    for rename in [true, false] {
        let (mut s, fs, store) = shared_packet_library();
        let before = fs.fs.listing();
        *fs.faults.borrow_mut() = vec![Fault { hop: false, name: "IMG_3.JPG", times: 1 }, hop("img_1.JPG"), hop("img_2.JPG")];
        rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
        file_history_step(&mut s, &fs, false).unwrap_err();
        // the undo puts the first photo back, stops at the second, and can't copy the first one's packet again
        *fs.faults.borrow_mut() = vec![hop("img_2.JPG")];
        fs.fs.fail.borrow_mut().push("/p/IMG_1.xmp".into());
        file_history_step(&mut s, &fs, false).unwrap_err();
        assert!(!fs.temporary().iter().any(|path| path.ends_with("img_1.xmp")), "the copy is missing: {:?}", fs.fs.listing());
        assert_library_follows_files(&s, &fs, &store, "copy missing");
        fs.faults.borrow_mut().clear();
        fs.fs.fail.borrow_mut().clear();
        if rename {
            rename_photos(&mut s, &fs, 2, "Trip_{seq}").unwrap();
            let files = fs.fs.listing();
            let photo = [("/p/Trip_1.JPG", "One"), ("/p/Trip_1.xmp", "One edits"), ("/p/Trip_1.JPG.xmp", "One own edits")];
            for (path, bytes) in photo.into_iter().chain([("/p/IMG_1.CR3", "Raw one"), ("/p/IMG_1.xmp", "One edits")]) {
                assert!(files.contains(&(path.to_string(), bytes.to_string())), "{path}: {files:?}");
            }
            assert!(fs.temporary().is_empty(), "{files:?}");
            assert_library_follows_files(&s, &fs, &store, "renamed again");
            file_history_step(&mut s, &fs, false).unwrap();
        }
        file_history_step(&mut s, &fs, false).unwrap();
        assert_eq!(fs.fs.listing(), before);
        assert_library_follows_files(&s, &fs, &store, "undone");
    }
}

/// Issue #5848: an undo that brings the photo back, but not its own sidecar, has still removed the copy, and the next try
/// finishes the step.
#[test]
fn an_undo_that_leaves_an_own_sidecar_behind_removes_the_copy_of_a_shared_packet() {
    use crate::rename::tests::Fault;
    let (mut s, fs, store) = shared_packet_library();
    let before = fs.fs.listing();
    *fs.faults.borrow_mut() = vec![Fault { hop: true, name: "IMG_1.JPG", times: usize::MAX }];
    rename_photos(&mut s, &fs, 3, "img_{seq}").unwrap_err();
    *fs.faults.borrow_mut() = vec![Fault { hop: true, name: "IMG_1.JPG.xmp", times: 1 }, Fault { hop: false, name: "IMG_1.JPG", times: 1 }];
    file_history_step(&mut s, &fs, false).unwrap_err();
    assert_eq!(file_source(&s, 1), "/p/IMG_1.JPG");
    assert!(matches!(fs.temporary().as_slice(), [own] if own.ends_with("IMG_1.JPG.xmp")), "{:?}", fs.fs.listing());
    assert_library_follows_files(&s, &fs, &store, "own sidecar behind");
    file_history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.fs.listing(), before);
    assert_library_follows_files(&s, &fs, &store, "undone");
}

/// Issue #5848: where only the case of the photo's extension changes, its stem sidecar keeps its name. It still goes along
/// when the photo is left under a temporary name on the way there or back, and is renamed again.
#[test]
fn a_stem_sidecar_whose_name_does_not_change_follows_a_photo_left_under_its_temporary_name() {
    use crate::rename::tests::Fault;
    let hop = |name| Fault { hop: true, name, times: usize::MAX };
    let another = Fault { hop: false, name: "IMG_3.JPG", times: usize::MAX };
    for (case, faults) in [("there", vec![hop("IMG_1.JPG")]), ("back", vec![another, hop("IMG_1.jpg")])] {
        let (mut s, fs, store) = two_step_library(&TWO_STEP_FILES);
        // (a rename keeps the extension of the name the library shows)
        for (id, name) in [(1, "IMG_1.jpg"), (100, "IMG_1.jpg"), (3, "IMG_3.jpg")] {
            let source = s.catalog.photo(PhotoId(id)).unwrap().source.clone();
            s.commit("Name", Op::Relink { id: PhotoId(id), file_name: name.into(), source, format: None, kind: None }).unwrap();
        }
        s.undo.clear();
        *fs.faults.borrow_mut() = faults;
        rename_photos(&mut s, &fs, 3, "IMG_{seq}").unwrap_err();
        assert!(fs.temporary().contains(&file_source(&s, 1)), "{case}: {:?}", fs.fs.listing());
        fs.faults.borrow_mut().clear();
        rename_photos(&mut s, &fs, 1, "Trip_{seq}").unwrap();
        let files = fs.fs.listing();
        assert!(files.contains(&("/p/Trip_1.xmp".into(), "One edits".into())), "{case}: {files:?}");
        assert!(!files.iter().any(|(path, _)| path == "/p/IMG_1.xmp") && fs.temporary().is_empty(), "{case}: {files:?}");
        assert_library_follows_files(&s, &fs, &store, case);
    }
}

/// [`two_step_library`] of [`TWO_STEP_FILES`] with both sidecars of the first photo spelled `.XMP`, which answer to `.xmp`
/// too on a volume that ignores letter case.
fn upper_case_packet_library() -> (Session, crate::rename::tests::HopFs, lightcraft_catalog::MemStore) {
    let (s, fs, store) = two_step_library(&TWO_STEP_FILES);
    for (path, _) in fs.fs.files.borrow_mut().iter_mut().filter(|(path, _)| path.starts_with("/p/IMG_1.")) {
        *path = path.replace(".xmp", ".XMP");
    }
    (s, fs, store)
}

/// Issue #5848: a packet that answers to two spellings is still one file, which moves once. When the way back after a
/// refused rename leaves it under a temporary name, and then its photo, undo brings both back.
#[test]
fn a_refused_rename_that_leaves_an_upper_case_sidecar_under_its_temporary_name_can_be_undone() {
    // (how many renames the way there takes)
    let (mut s, fs, _) = upper_case_packet_library();
    rename_photos(&mut s, &fs, 1, "img_1").unwrap();
    let there = fs.fs.renames.get();

    let (mut s, fs, store) = upper_case_packet_library();
    let before = fs.fs.listing();
    let mut plans = s.plan_rename_with(&fs, &[PhotoId(1)], "img_1", 1);
    plans[0].to.clear(); // (the catalog refuses an empty file name)
    // (the renames of the way back that fail, from 0: the photo takes two, its own sidecar three, the third to put it back,
    // then the photo another three; the last number is the one more try it gets)
    *fs.fs.fail_renames.borrow_mut() = [3, 4, 6, 7, 8].map(|n| there + n).to_vec();
    s.execute_fn("photo.rename", |s| Ok(json!({"renamed": s.apply_rename_with(&fs, &plans)?}))).unwrap_err();
    assert_eq!(fs.temporary().len(), 2, "the sidecar and its photo: {:?}", fs.fs.listing());
    assert_library_follows_files(&s, &fs, &store, "refused");

    fs.fs.fail_renames.borrow_mut().clear();
    file_history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.fs.listing(), before);
    assert_library_follows_files(&s, &fs, &store, "undone");
}

/// A change of a photo's letter case keeps `.XMP` as its sidecars have it, as any other rename does, so undo brings back
/// the names there were: on a volume that takes one step for it, and on one that takes two.
#[test]
fn a_case_only_rename_keeps_upper_case_sidecars() {
    for two_steps in [false, true] {
        let (mut s, hop, _) = upper_case_packet_library();
        let fs: &dyn crate::rename::MoveFs = if two_steps { &hop } else { &hop.fs };
        let before = hop.fs.listing();
        rename_photos(&mut s, fs, 1, "img_1").unwrap();
        let files = hop.fs.listing();
        for (path, bytes) in [("/p/img_1.XMP", "One edits"), ("/p/img_1.JPG.XMP", "One own edits")] {
            assert!(files.contains(&(path.to_string(), bytes.to_string())), "two steps {two_steps}: {path}: {files:?}");
        }
        file_history_step(&mut s, fs, false).unwrap();
        assert_eq!(hop.fs.listing(), before, "two steps {two_steps}");
    }
}

/// A folder whose files may be changed but not listed: a photo's name can still change its letter case there. A file
/// with another hard link gets a numbered name, because the folder could hold both spellings (#6854).
#[cfg(windows)]
#[test]
fn a_case_only_rename_works_in_a_folder_that_cannot_be_listed() {
    for linked in [false, true] {
        let dir = super::TestDir::new(&format!("case-unlisted-{linked}"));
        let folder = dir.join("photos");
        std::fs::create_dir_all(&folder).unwrap();
        super::xmp::write_jpeg(&folder.join("img.jpg"), None);
        if linked {
            std::fs::hard_link(folder.join("img.jpg"), folder.join("other.jpg")).unwrap();
        }
        let mut s = Session::new().with_fs();
        let ids = s.execute("library.import", &json!({"paths": [folder.join("img.jpg").to_string_lossy()]})).unwrap()["imported"].clone();
        let Some(locked) = super::import::Unlistable::new(&folder) else {
            lightcraft_testkit::skip!(System, "this process can still list a folder it was denied");
            return;
        };
        let r = s.execute("photo.rename", &json!({"ids": ids, "template": "IMG"}));
        drop(locked);
        assert!(r.is_ok(), "linked {linked}: {r:?}");
        let names: Vec<String> = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        let renamed = if linked { "IMG-1.jpg" } else { "IMG.jpg" };
        assert!(names.iter().any(|n| n == renamed) && !names.iter().any(|n| n == "img.jpg"), "linked {linked}: {names:?}");
        assert_eq!(s.catalog.photos().next().unwrap().file_name, renamed);
    }
}

/// In such a folder nothing tells which spelling a sidecar has: the usual `.xmp` never becomes `.XMP` there.
#[cfg(windows)]
#[test]
fn a_case_only_rename_keeps_a_lower_case_sidecar_in_a_folder_that_cannot_be_listed() {
    let dir = super::TestDir::new("case-unlisted-sidecar");
    let folder = dir.join("photos");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["img.jpg", "img.xmp"] {
        std::fs::write(folder.join(name), name).unwrap();
    }
    let path = |name: &str| folder.join(name).to_string_lossy().to_string();
    let Some(locked) = super::import::Unlistable::new(&folder) else {
        lightcraft_testkit::skip!(System, "this process can still list a folder it was denied");
        return;
    };
    let moved = crate::rename::move_file(&path("img.jpg"), &path("IMG.jpg"));
    drop(locked);
    moved.unwrap();
    let mut names: Vec<_> = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.file_name()).collect();
    names.sort();
    assert_eq!(names, ["IMG.jpg", "IMG.xmp"]);
}
