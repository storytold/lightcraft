//! Export with `conflict: update` (issue #7309): only files this library exported, that nothing has changed since and that
//! are out of date, are replaced.

use std::path::Path;

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::TestDir;
use crate::Session;
use crate::export::{Destination, Disk, ExportOptions, PublishedBatch, counts, prepare_batch, run_batch_with_history, write_file};

/// Export `ids` to `dir`. The results, and how many files the library was told of: none for a photo that wasn't rendered.
fn export(s: &mut Session, ids: &[PhotoId], dir: &Path, options: Value) -> (Vec<Value>, usize) {
    let mut all = json!({"format": "jpeg", "longEdge": 48, "conflict": "update"});
    all.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
    let options = ExportOptions::from_json(&all);
    let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(s, ids, &options).unwrap();
    let batch = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut |_, _| true);
    let PublishedBatch { files, written, .. } = batch;
    let told = written.len();
    s.record_written_exports(written);
    (files.unwrap(), told)
}

fn reasons(files: &[Value]) -> Vec<Option<&str>> {
    files.iter().map(|f| f["reason"].as_str()).collect()
}

fn expose(s: &mut Session, id: PhotoId, by: f64) {
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": by})).unwrap();
}

fn demo(n: usize) -> (Session, Vec<PhotoId>) {
    let mut s = Session::with_demo();
    let ids = s.visible().iter().copied().take(n).collect();
    (s, ids)
}

#[test]
fn update_replaces_only_what_is_out_of_date() {
    let dir = TestDir::new("export-update");
    let (mut s, ids) = demo(2);
    let (first, _) = export(&mut s, &ids, &dir, json!({}));
    let paths: Vec<_> = first.iter().map(|f| f["path"].as_str().unwrap().to_owned()).collect();
    let read = |at: usize| std::fs::read(&paths[at]).unwrap();
    let before = [read(0), read(1)];

    let (again, rendered) = export(&mut s, &ids, &dir, json!({}));
    assert_eq!(reasons(&again), [Some("upToDate"); 2]);
    assert_eq!(rendered, 0, "nothing is made again");

    expose(&mut s, ids[0], 1.5);
    let (edited, rendered) = export(&mut s, &ids, &dir, json!({}));
    assert_eq!((edited[0]["path"].as_str(), edited[1]["reason"].as_str()), (Some(paths[0].as_str()), Some("upToDate")));
    assert_eq!(rendered, 1);
    assert_ne!(read(0), before[0]);
    assert_eq!(read(1), before[1]);
    assert_eq!(counts(&edited), json!({"written": 1, "upToDate": 1, "skipped": 0, "failed": 0}));

    // other options, or a new title, make both out of date
    let (files, _) = export(&mut s, &ids, &dir, json!({"quality": 40}));
    assert_eq!(reasons(&files), [None, None], "{files:?}");
    s.execute("photo.setMeta", &json!({"ids": [ids[1].0], "title": "Harbour"})).unwrap();
    let (files, _) = export(&mut s, &ids, &dir, json!({"quality": 40}));
    assert_eq!(reasons(&files), [Some("upToDate"), None], "{files:?}");
    // but not where they go in the library's own words
    let (files, _) = export(&mut s, &ids, &dir, json!({"quality": 40, "startNumber": 7}));
    assert_eq!(reasons(&files), [Some("upToDate"); 2], "{files:?}");
}

#[test]
fn update_keeps_files_it_did_not_write_or_that_changed_since() {
    let dir = TestDir::new("export-update-kept");
    let (mut s, ids) = demo(2);
    let (first, _) = export(&mut s, &ids[..1], &dir, json!({}));
    let ours = first[0]["path"].as_str().unwrap().to_owned();
    std::fs::write(&ours, b"retouched elsewhere").unwrap();
    let theirs = dir.join(&prepare_batch(&mut s, &ids[1..], &ExportOptions::from_json(&json!({}))).unwrap()[0].file_name);
    std::fs::write(&theirs, b"another program's").unwrap();

    // (out of date or not)
    for by in [0.0, 1.5] {
        ids.iter().for_each(|id| expose(&mut s, *id, by));
        let (files, _) = export(&mut s, &ids, &dir, json!({}));
        assert_eq!(reasons(&files), [Some("changed"), Some("unknown")], "{files:?}");
        assert_eq!(counts(&files)["skipped"], 2);
        assert_eq!(std::fs::read(&ours).unwrap(), b"retouched elsewhere");
        assert_eq!(std::fs::read(&theirs).unwrap(), b"another program's");
    }
}

/// A file changed while the photo renders is kept too: it is looked at again right before it would be replaced.
#[test]
fn update_keeps_a_file_that_changes_while_the_photo_renders() {
    let dir = TestDir::new("export-update-race");
    let (mut s, ids) = demo(1);
    let (first, _) = export(&mut s, &ids, &dir, json!({}));
    let path = first[0]["path"].as_str().unwrap().to_owned();
    expose(&mut s, ids[0], 1.5);
    let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "conflict": "update"}));
    let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(&mut s, &ids, &options).unwrap();
    // (asked after the look at the folder, right before this photo is made)
    let mut change = |_, _: &str| {
        std::fs::write(&path, b"retouched elsewhere").unwrap();
        true
    };
    let files = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut change).files.unwrap();
    assert_eq!(reasons(&files), [Some("changed")], "{files:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"retouched elsewhere");
}

/// Two photos with one name each keep their own file, also when only the second is exported again.
#[test]
fn update_never_puts_a_photo_in_another_ones_file() {
    let dir = TestDir::new("export-update-names");
    let (mut s, ids) = demo(2);
    let named = json!({"naming": "Same"});
    let (first, _) = export(&mut s, &ids, &dir, named.clone());
    let paths: Vec<_> = first.iter().map(|f| f["path"].as_str().unwrap().to_owned()).collect();
    assert_ne!(paths[0], paths[1]);
    let of_the_first = std::fs::read(&paths[0]).unwrap();
    expose(&mut s, ids[1], 1.5);
    let (second, _) = export(&mut s, &ids[1..], &dir, named.clone());
    assert_eq!(second[0]["path"].as_str(), Some(paths[1].as_str()), "{second:?}");
    assert_eq!(std::fs::read(&paths[0]).unwrap(), of_the_first);
    let (all, _) = export(&mut s, &ids, &dir, named);
    assert_eq!(reasons(&all), [Some("upToDate"); 2], "{all:?}");
}

/// An original goes with its sidecar: an edit changes only that, and a sidecar changed elsewhere keeps both.
#[test]
fn update_takes_an_original_and_its_sidecar_as_one() {
    let dir = TestDir::new("export-update-original");
    let (source, out) = (dir.join("shot.jpg"), dir.join("out"));
    let image = lightcraft_raster::Rgba8::from_fn(16, 16, |x, y| [x as u8 * 9, y as u8 * 9, 90, 255]);
    std::fs::write(&source, crate::export::encode_image(&image, &ExportOptions::default()).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    let original = json!({"format": "original"});
    export(&mut s, &ids, &out, original.clone());
    assert_eq!(reasons(&export(&mut s, &ids, &out, original.clone()).0), [Some("upToDate")]);

    let sidecar = out.join("shot.xmp");
    let before = std::fs::read(&sidecar).unwrap();
    expose(&mut s, ids[0], 1.5);
    let (files, _) = export(&mut s, &ids, &out, original.clone());
    assert!(files[0]["path"].is_string(), "{files:?}");
    assert_ne!(std::fs::read(&sidecar).unwrap(), before);

    std::fs::write(&sidecar, b"another program's").unwrap();
    expose(&mut s, ids[0], 0.5);
    assert_eq!(reasons(&export(&mut s, &ids, &out, original.clone()).0), [Some("changed")]);
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"another program's");

    // a deleted file of the two is written again
    std::fs::remove_file(&sidecar).unwrap();
    let (files, _) = export(&mut s, &ids, &out, original);
    assert!(files[0]["path"].is_string() && sidecar.exists(), "{files:?}");
}

/// The record is the library's: it is there after a restart, and an original replaced on disk makes its export out of date.
#[test]
fn update_knows_the_library_s_exports_after_it_is_opened_again() {
    let dir = TestDir::new("export-update-library");
    let (source, library, out) = (dir.join("shot.jpg"), dir.join("library"), dir.join("out"));
    let picture = |blue: u8| {
        let image = lightcraft_raster::Rgba8::from_fn(16, 16, |x, y| [x as u8 * 9, y as u8 * 9, blue, 255]);
        crate::export::encode_image(&image, &ExportOptions::default()).unwrap()
    };
    std::fs::write(&source, picture(90)).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&library, false).unwrap();
    s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    export(&mut s, &ids, &out, json!({}));
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(&library, false).unwrap();
    let (files, rendered) = export(&mut s, &ids, &out, json!({}));
    assert_eq!((reasons(&files), rendered), (vec![Some("upToDate")], 0));
    std::fs::write(&source, [picture(200), vec![0]].concat()).unwrap();
    let (files, _) = export(&mut s, &ids, &out, json!({}));
    assert!(files[0]["path"].is_string(), "{files:?}");
}
