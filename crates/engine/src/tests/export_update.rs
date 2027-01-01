//! Export with `conflict: update` (issue #7309): only files this library exported, that nothing has changed since and that
//! are out of date, are replaced.

use std::path::Path;

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::TestDir;
use crate::Session;
use crate::export::{Destination, Disk, ExportOptions, PublishedBatch, counts, prepare_batch, run_batch_with_history, write_file};
use crate::media::SourceLevel;

/// Export `ids` to `dir`. The results, and how many exports were recorded: none for a photo that wasn't rendered.
fn export(s: &mut Session, ids: &[PhotoId], dir: &Path, options: Value) -> (Vec<Value>, usize) {
    let mut all = json!({"format": "jpeg", "longEdge": 48, "conflict": "update"});
    all.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
    let options = ExportOptions::from_json(&all);
    let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(s, ids, &options).unwrap();
    let batch = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut |_, _| true);
    let PublishedBatch { files, recorded, .. } = batch;
    (files.unwrap(), recorded)
}

fn reasons(files: &[Value]) -> Vec<Option<&str>> {
    files.iter().map(|f| f["reason"].as_str()).collect()
}

fn expose(s: &mut Session, id: PhotoId, by: f64) {
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": by})).unwrap();
}

/// A picture file, of another colour for another `blue`.
fn picture(blue: u8, format: &str) -> Vec<u8> {
    let image = lightcraft_raster::Rgba8::from_fn(16, 16, |x, y| [x as u8 * 9, y as u8 * 9, blue, 255]);
    crate::export::encode_image(&image, &ExportOptions::from_json(&json!({"format": format}))).unwrap()
}

/// A session with the photo `shot.jpg` of `dir`, and that file.
fn one_photo(dir: &Path) -> (Session, Vec<PhotoId>, std::path::PathBuf) {
    let source = dir.join("shot.jpg");
    std::fs::write(&source, picture(90, "jpeg")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let ids = s.catalog.photos().map(|p| p.id).collect();
    (s, ids, source)
}

/// A session with the library in `folder`, new, and the photo `shot` in it.
fn new_library(folder: &Path, shot: &Path) -> (Session, Vec<PhotoId>) {
    let mut s = Session::new().with_fs();
    s.open_library(folder, false).unwrap();
    s.execute("library.import", &json!({"paths": [shot.to_string_lossy()]})).unwrap();
    let ids = s.catalog.photos().map(|p| p.id).collect();
    (s, ids)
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

/// A file changed elsewhere is kept without making the photo, each time: with its original gone and no Smart Preview, making
/// it would fail.
#[test]
fn update_does_not_render_a_photo_for_a_file_changed_elsewhere() {
    let dir = TestDir::new("export-update-kept-unrendered");
    let (out, shot) = (dir.join("out"), dir.join("shot"));
    std::fs::create_dir_all(&shot).unwrap();
    let (mut s, ids, source) = one_photo(&shot);
    let (first, _) = export(&mut s, &ids, &out, json!({}));
    let ours = first[0]["path"].as_str().unwrap().to_owned();
    std::fs::write(&ours, b"retouched elsewhere").unwrap();
    std::fs::remove_file(&source).unwrap();
    s.media.clear_sources();
    for _ in 0..2 {
        let (files, rendered) = export(&mut s, &ids, &out, json!({}));
        assert_eq!((reasons(&files), rendered), (vec![Some("changed")], 0), "{files:?}");
        assert_eq!(std::fs::read(&ours).unwrap(), b"retouched elsewhere");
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
    let out = dir.join("out");
    let (mut s, ids, _) = one_photo(&dir);
    let original = json!({"format": "original"});
    export(&mut s, &ids, &out, original.clone());
    assert_eq!(reasons(&export(&mut s, &ids, &out, original.clone()).0), [Some("upToDate")]);

    let sidecar = out.join("shot.xmp");
    let before = std::fs::read(&sidecar).unwrap();
    // (an earlier date, so that a file written again shows)
    let image = std::fs::File::options().write(true).open(out.join("shot.jpg")).unwrap();
    image.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
    let dated = || std::fs::metadata(out.join("shot.jpg")).unwrap().modified().unwrap();
    let date = dated();
    expose(&mut s, ids[0], 1.5);
    let (files, _) = export(&mut s, &ids, &out, original.clone());
    assert!(files[0]["path"].is_string(), "{files:?}");
    assert_ne!(std::fs::read(&sidecar).unwrap(), before);
    assert_eq!(dated(), date, "the image is the same, so it stays");

    std::fs::write(&sidecar, b"another program's").unwrap();
    expose(&mut s, ids[0], 0.5);
    assert_eq!(reasons(&export(&mut s, &ids, &out, original.clone()).0), [Some("changed")]);
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"another program's");

    // a deleted file of the two is written again
    std::fs::remove_file(&sidecar).unwrap();
    let (files, _) = export(&mut s, &ids, &out, original);
    assert!(files[0]["path"].is_string() && sidecar.exists(), "{files:?}");
}

/// A photo left alone keeps the name of its sidecar too, so another photo that would get the same one is numbered.
#[test]
fn update_numbers_a_photo_that_shares_its_sidecar_s_name() {
    let dir = TestDir::new("export-update-stems");
    let out = dir.join("out");
    let files = [("shot.jpg", "jpeg"), ("shot.png", "png")].map(|(name, format)| {
        std::fs::write(dir.join(name), picture(90, format)).unwrap();
        dir.join(name).to_string_lossy().into_owned()
    });
    let mut s = Session::new().with_fs();
    let import = |s: &mut Session, file: &String| {
        s.execute("library.import", &json!({"paths": [file]})).unwrap();
        s.catalog.photos().map(|p| p.id).max().unwrap()
    };
    let original = json!({"format": "original"});
    let first = import(&mut s, &files[0]);
    export(&mut s, &[first], &out, original.clone());
    let second = import(&mut s, &files[1]);
    // (also when only the second is exported: the sidecar's name is the first one's)
    let (alone, _) = export(&mut s, &[second], &out, original.clone());
    assert!(alone[0]["path"].as_str().is_some_and(|path| path.ends_with("shot-2.png")), "{alone:?}");
    std::fs::remove_file(out.join("shot-2.png")).unwrap();
    std::fs::remove_file(out.join("shot-2.xmp")).unwrap();
    let both = [first, second];
    let (made, _) = export(&mut s, &both, &out, original.clone());
    assert_eq!(reasons(&made), [Some("upToDate"), None], "{made:?}");
    assert!(made[1]["path"].is_string() && !out.join("shot.png").exists(), "{made:?}");
    assert_eq!(reasons(&export(&mut s, &both, &out, original).0), [Some("upToDate"); 2]);
}

/// An export as JPEG in the place of an original leaves that one's sidecar there. It is still ours: the original goes back
/// over both, and another photo doesn't take the sidecar's name. Not once another program has changed it.
#[test]
fn update_knows_the_sidecar_that_a_later_export_left_there() {
    let dir = TestDir::new("export-update-left-sidecar");
    let out = dir.join("out");
    let (mut s, ids, _) = one_photo(&dir);
    std::fs::write(dir.join("shot.png"), picture(90, "png")).unwrap();
    s.execute("library.import", &json!({"paths": [dir.join("shot.png").to_string_lossy()]})).unwrap();
    let other = s.catalog.photos().map(|p| p.id).max().unwrap();
    let original = json!({"format": "original"});
    export(&mut s, &ids, &out, original.clone());
    let sidecar = std::fs::read(out.join("shot.xmp")).unwrap();
    let image = std::fs::read(out.join("shot.jpg")).unwrap();
    std::fs::write(out.join("shot.xmp"), b"edited outside LightCraft").unwrap();
    expose(&mut s, ids[0], 0.5);
    assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("changed")]);
    assert_eq!(std::fs::read(out.join("shot.jpg")).unwrap(), image);
    assert_eq!(std::fs::read(out.join("shot.xmp")).unwrap(), b"edited outside LightCraft");
    std::fs::write(out.join("shot.xmp"), &sidecar).unwrap();
    // (twice, by Update and over whatever is there)
    for options in [json!({}), json!({"conflict": "overwrite", "quality": 40})] {
        let (files, _) = export(&mut s, &ids, &out, options);
        assert!(files[0]["path"].is_string(), "{files:?}");
        assert_eq!(std::fs::read(out.join("shot.xmp")).unwrap(), sidecar);
    }
    let (files, _) = export(&mut s, &[other], &out, original.clone());
    assert!(files[0]["path"].as_str().is_some_and(|path| path.ends_with("shot-2.png")), "{files:?}");

    expose(&mut s, ids[0], 1.5);
    let (files, _) = export(&mut s, &ids, &out, original.clone());
    assert!(files[0]["path"].is_string(), "{files:?}");
    assert_ne!(std::fs::read(out.join("shot.xmp")).unwrap(), sidecar);

    export(&mut s, &ids, &out, json!({}));
    std::fs::write(out.join("shot.xmp"), b"another program's").unwrap();
    assert_eq!(reasons(&export(&mut s, &ids, &out, original).0), [Some("changed")]);
    assert_eq!(std::fs::read(out.join("shot.xmp")).unwrap(), b"another program's");
}

#[test]
fn update_checks_a_recorded_sidecar_when_recreating_its_image() {
    let dir = TestDir::new("export-update-missing-image");
    let (mut s, ids, _) = one_photo(&dir);
    let out = dir.join("out");
    let image = out.join("shot.jpg");
    let sidecar = out.join("shot.xmp");
    let original = json!({"format": "original"});
    export(&mut s, &ids, &out, original.clone());
    let xmp = std::fs::read(&sidecar).unwrap();
    std::fs::remove_file(&image).unwrap();
    std::fs::write(&sidecar, b"external edit").unwrap();
    assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("changed")]);
    assert!(!image.exists());
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"external edit");

    std::fs::write(&sidecar, &xmp).unwrap();
    let (files, _) = export(&mut s, &ids, &out, json!({}));
    assert_eq!(files[0]["path"].as_str().map(Path::new), Some(image.as_path()));
    assert_eq!(std::fs::read(&sidecar).unwrap(), xmp);
    expose(&mut s, ids[0], 0.5);
    let (files, _) = export(&mut s, &ids, &out, original.clone());
    assert_eq!(files[0]["path"].as_str().map(Path::new), Some(image.as_path()));
    assert_ne!(std::fs::read(&sidecar).unwrap(), xmp);
    assert_eq!(reasons(&export(&mut s, &ids, &out, original).0), [Some("upToDate")]);
}

#[test]
fn update_checks_the_surviving_sidecar_of_a_missing_aliased_image() {
    let dir = TestDir::new("export-update-missing-alias");
    let (mut s, ids, _) = one_photo(&dir);
    let jpeg = json!({"naming": "SHOT"});
    let original = json!({"format": "original"});
    for older_exact in [false, true] {
        let out = dir.join(if older_exact { "exact-before" } else { "no-exact" });
        let image = out.join("shot.jpg");
        let alternate = out.join("SHOT.jpg");
        let sidecar = out.join("shot.xmp");
        let alternate_sidecar = out.join("SHOT.xmp");
        if older_exact {
            let (files, _) = export(&mut s, &ids, &out, jpeg.clone());
            assert_eq!(files[0]["path"].as_str().map(Path::new), Some(alternate.as_path()));
            std::fs::remove_file(&alternate).unwrap();
        }
        export(&mut s, &ids, &out, original.clone());
        let xmp = std::fs::read(&sidecar).unwrap();
        if !alternate_sidecar.exists() {
            // Where spellings are distinct, let the real file-identity check still see a shared sidecar.
            std::fs::hard_link(&sidecar, &alternate_sidecar).unwrap();
        }
        std::fs::remove_file(&image).unwrap();
        std::fs::write(&sidecar, b"external edit").unwrap();
        let (files, _) = export(&mut s, &ids, &out, jpeg.clone());
        assert_eq!(reasons(&files), [Some("changed")], "{older_exact}: {files:?}");
        assert!(!alternate.exists());
        assert_eq!(std::fs::read(&alternate_sidecar).unwrap(), b"external edit");

        std::fs::write(&sidecar, &xmp).unwrap();
        let (files, _) = export(&mut s, &ids, &out, jpeg.clone());
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(alternate.as_path()), "{older_exact}: {files:?}");
        assert_eq!(std::fs::read(&alternate_sidecar).unwrap(), xmp);
        expose(&mut s, ids[0], if older_exact { 1.0 } else { 0.5 });
        let original_at_alias = json!({"format": "original", "naming": "SHOT"});
        let (files, _) = export(&mut s, &ids, &out, original_at_alias.clone());
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(alternate.as_path()), "{older_exact}: {files:?}");
        assert_ne!(std::fs::read(&alternate_sidecar).unwrap(), xmp);
        assert_eq!(reasons(&export(&mut s, &ids, &out, original_at_alias).0), [Some("upToDate")]);
    }
}

#[test]
fn recreating_an_image_preserves_its_verified_sidecar_for_update() {
    let dir = TestDir::new("export-recreate-image");
    let (mut s, ids, _) = one_photo(&dir);
    let original = json!({"format": "original"});
    for (conflict, edit) in [("overwrite", 0.5), ("unique", 1.0), ("skip", 1.5)] {
        let out = dir.join(conflict);
        let image = out.join("shot.jpg");
        let sidecar = out.join("shot.xmp");
        export(&mut s, &ids, &out, original.clone());
        let xmp = std::fs::read(&sidecar).unwrap();
        // Where the filesystem folds case, also recreate the image under a spelling absent from the journal.
        let naming = if conflict == "overwrite" && out.join("SHOT.jpg").is_file() { "SHOT" } else { "shot" };
        let recreated = out.join(format!("{naming}.jpg"));
        let jpeg = json!({"conflict": conflict, "naming": naming});
        std::fs::remove_file(&image).unwrap();
        let (files, _) = export(&mut s, &ids, &out, jpeg.clone());
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(recreated.as_path()), "{conflict}: {files:?}");
        assert_eq!(std::fs::read(&sidecar).unwrap(), xmp);

        expose(&mut s, ids[0], edit);
        let (files, _) = export(&mut s, &ids, &out, original.clone());
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(image.as_path()), "{conflict}: {files:?}");
        assert_ne!(std::fs::read(&sidecar).unwrap(), xmp);
        assert_eq!(reasons(&export(&mut s, &ids, &out, original.clone()).0), [Some("upToDate")]);

        std::fs::remove_file(&image).unwrap();
        std::fs::write(&sidecar, b"external edit").unwrap();
        let (files, _) = export(&mut s, &ids, &out, json!({"conflict": conflict}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(image.as_path()), "{conflict}: {files:?}");
        assert_eq!(reasons(&export(&mut s, &ids, &out, original.clone()).0), [Some("changed")]);
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"external edit");
    }
}

#[test]
fn update_uses_the_latest_owner_of_a_recorded_sidecar() {
    let dir = TestDir::new("export-update-shared-xmp");
    let (mut s, ids, _) = one_photo(&dir);
    let other_source = dir.join("shot.png");
    std::fs::write(&other_source, picture(90, "png")).unwrap();
    s.execute("library.import", &json!({"paths": [other_source]})).unwrap();
    let other = s.catalog.photos().map(|p| p.id).max().unwrap();
    expose(&mut s, other, 2.0);

    for (folder, already_jpeg, edit) in [("original", false, 0.5), ("jpeg", true, 1.5)] {
        let out = dir.join(folder);
        let image = out.join("shot.jpg");
        let other_image = out.join("shot.png");
        let sidecar = out.join("shot.xmp");
        let (files, _) = export(&mut s, &ids, &out, json!({"format": "original"}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(image.as_path()));
        let first_xmp = std::fs::read(&sidecar).unwrap();
        if already_jpeg {
            let (files, _) = export(&mut s, &ids, &out, json!({}));
            assert_eq!(files[0]["path"].as_str().map(Path::new), Some(image.as_path()));
        }
        let before = std::fs::read(&image).unwrap();
        let (files, _) = export(&mut s, &[other], &out, json!({"format": "original", "conflict": "overwrite"}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(other_image.as_path()));
        let other_bytes = std::fs::read(&other_image).unwrap();
        let other_xmp = std::fs::read(&sidecar).unwrap();
        assert_ne!(first_xmp, other_xmp);

        if already_jpeg {
            assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("upToDate")]);
        }
        expose(&mut s, ids[0], edit);
        let (files, _) = export(&mut s, &ids, &out, json!({}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(image.as_path()), "{files:?}");
        assert_ne!(std::fs::read(&image).unwrap(), before);
        assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("upToDate")]);
        assert_eq!(std::fs::read(&sidecar).unwrap(), other_xmp);
        assert_eq!(std::fs::read(&other_image).unwrap(), other_bytes);

        let (files, _) = export(&mut s, &ids, &out, json!({"format": "png", "conflict": "overwrite"}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(other_image.as_path()));
        let (files, _) = export(&mut s, &ids, &out, json!({"format": "original"}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(out.join("shot-2.jpg").as_path()), "{files:?}");
        assert!(out.join("shot-2.xmp").is_file());
        assert_eq!(std::fs::read(&sidecar).unwrap(), other_xmp);
    }
}

/// The image is there and its sidecar failed: the next Update finishes them, it doesn't take the image for a changed one.
#[test]
fn update_finishes_an_export_whose_sidecar_failed() {
    let dir = TestDir::new("export-update-unfinished");
    let (mut s, ids, source) = one_photo(&dir);
    let out = dir.join("out");
    let original = json!({"format": "original"});
    export(&mut s, &ids, &out, original.clone());

    std::fs::write(&source, picture(200, "jpeg")).unwrap();
    expose(&mut s, ids[0], 1.5);
    let options = ExportOptions::from_json(&json!({"format": "original", "conflict": "update"}));
    let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(&mut s, &ids, &options).unwrap();
    let mut full = |path: &str, bytes: &[u8]| if path.ends_with("xmp") { Err("the disk is full".into()) } else { write_file(path, bytes) };
    let disk = Disk { publish_new: None, ..Disk::native() };
    let batch = run_batch_with_history(items, &options, &to, &mut full, disk, false, &mut |_, _| true);
    assert_eq!(counts(&batch.files.unwrap())["failed"], 1);

    let before = std::fs::read(out.join("shot.xmp")).unwrap();
    let (files, _) = export(&mut s, &ids, &out, original.clone());
    assert!(files[0]["path"].is_string(), "{files:?}");
    assert_ne!(std::fs::read(out.join("shot.xmp")).unwrap(), before);
    assert_eq!(reasons(&export(&mut s, &ids, &out, original).0), [Some("upToDate")]);
}

/// The photo's pixels may be in memory from before its file was replaced: the export is of the file as it is.
#[test]
fn an_export_does_not_use_pixels_of_an_older_file() {
    let dir = TestDir::new("export-update-stale");
    let (mut s, ids, source) = one_photo(&dir);
    let out = dir.join("out");
    let photo = s.catalog.photo(ids[0]).unwrap().clone();
    for level in [SourceLevel::Preview, SourceLevel::Full] {
        let shown = s.media.source_ref_uncached(&photo, level).load_source().unwrap();
        s.media.insert_source(ids[0], level, shown);
    }
    let (first, _) = export(&mut s, &ids, &out, json!({}));
    let path = first[0]["path"].as_str().unwrap().to_owned();
    let before = std::fs::read(&path).unwrap();

    std::fs::write(&source, [picture(200, "jpeg"), vec![0]].concat()).unwrap();
    let (files, _) = export(&mut s, &ids, &out, json!({}));
    assert!(files[0]["path"].is_string(), "{files:?}");
    assert_ne!(std::fs::read(&path).unwrap(), before);
    assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("upToDate")]);
}

/// The original is offline for both exports, and was replaced and shown in between: the pixels in memory are of another
/// version of it.
#[test]
fn an_export_of_an_offline_original_is_out_of_date_once_newer_pixels_are_in_memory() {
    let dir = TestDir::new("export-update-offline");
    let (mut s, ids, source) = one_photo(&dir);
    let out = dir.join("out");
    let photo = s.catalog.photo(ids[0]).unwrap().clone();
    let show_and_go = |s: &mut Session, original: &[u8]| {
        std::fs::write(&source, original).unwrap();
        s.media.clear_sources();
        for level in [SourceLevel::Preview, SourceLevel::Full] {
            let shown = s.media.source_ref_uncached(&photo, level).load_source().unwrap();
            s.media.insert_source(ids[0], level, shown);
        }
        std::fs::remove_file(&source).unwrap();
    };
    show_and_go(&mut s, &picture(90, "jpeg"));
    let (first, _) = export(&mut s, &ids, &out, json!({}));
    let path = first[0]["path"].as_str().unwrap().to_owned();
    let before = std::fs::read(&path).unwrap();
    assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("upToDate")]);

    show_and_go(&mut s, &[picture(200, "jpeg"), vec![0]].concat());
    let (files, _) = export(&mut s, &ids, &out, json!({}));
    assert!(files[0]["path"].is_string(), "{files:?}");
    assert_ne!(std::fs::read(&path).unwrap(), before);
}

/// An original that comes back between the start of an export and its turn: the export may be of the Smart Preview then,
/// and the next Update makes it from the original.
#[test]
fn an_export_from_a_smart_preview_is_out_of_date_once_the_original_is_back() {
    let dir = TestDir::new("export-update-smart");
    let (mut s, ids, source) = one_photo(&dir);
    s.media.smart_dir = Some(dir.join("smart"));
    assert_eq!(s.execute("library.smartPreviews", &json!({"ids": [ids[0].0]})).unwrap()["built"], 1);
    let out = dir.join("out");
    let photo = s.catalog.photo(ids[0]).unwrap().clone();
    for level in [SourceLevel::Preview, SourceLevel::Full] {
        let shown = s.media.source_ref_uncached(&photo, level).load_source().unwrap();
        s.media.insert_source(ids[0], level, shown);
    }
    std::fs::remove_file(&source).unwrap();
    let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "conflict": "update"}));
    let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(&mut s, &ids, &options).unwrap();
    std::fs::write(&source, [picture(200, "jpeg"), vec![0]].concat()).unwrap();
    let batch = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut |_, _| true);
    let path = batch.files.unwrap()[0]["path"].as_str().unwrap().to_owned();
    let before = std::fs::read(&path).unwrap();

    let (files, _) = export(&mut s, &ids, &out, json!({}));
    assert!(files[0]["path"].is_string(), "{files:?}");
    assert_ne!(std::fs::read(&path).unwrap(), before);
    assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("upToDate")]);

    // gone without the library knowing yet, it is exported from the Smart Preview once, and again when that is another
    let preview = crate::smart::PreviewPath::new(&dir.join("smart"), &photo);
    // (made again with the same pixels, it gives the same file, which stays)
    for (made_again, rendered, reason) in [(false, 1, None), (false, 0, Some("upToDate")), (true, 1, Some("upToDate")), (false, 0, Some("upToDate"))]
    {
        if made_again {
            let file = std::fs::File::options().write(true).open(preview.write_path()).unwrap();
            file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
        }
        std::fs::write(&source, picture(200, "jpeg")).unwrap();
        s.media.clear_sources();
        let items = prepare_batch(&mut s, &ids, &options).unwrap();
        std::fs::remove_file(&source).unwrap();
        let batch = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut |_, _| true);
        assert_eq!(batch.recorded, rendered);
        let files = batch.files.unwrap();
        assert!(files[0]["error"].is_null(), "{files:?}");
        assert_eq!(reasons(&files), [reason]);
    }
}

/// A Smart Preview made again after its pixels were read into memory: the export of an offline original is of the file as
/// it is when the export runs, which is what the export's record says.
#[test]
fn an_export_is_of_the_smart_preview_as_it_is_not_of_an_older_one_in_memory() {
    let dir = TestDir::new("export-update-smart-memory");
    let preview = |name: &str, blue: u8| {
        let dir = dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut s, ids, source) = one_photo(&dir);
        std::fs::write(&source, picture(blue, "jpeg")).unwrap();
        s.media.smart_dir = Some(dir.join("smart"));
        assert_eq!(s.execute("library.smartPreviews", &json!({"ids": [ids[0].0]})).unwrap()["built"], 1);
        let photo = s.catalog.photo(ids[0]).unwrap().clone();
        let file = crate::smart::PreviewPath::new(&dir.join("smart"), &photo).write_path().to_path_buf();
        std::fs::remove_file(&source).unwrap();
        (s, ids, file)
    };
    let (mut s, ids, file) = preview("one", 90);
    let (_, _, other) = preview("two", 250);
    let photo = s.catalog.photo(ids[0]).unwrap().clone();
    for level in [SourceLevel::Preview, SourceLevel::Full] {
        let shown = s.media.source_ref_uncached(&photo, level).load_source().unwrap();
        assert!(shown.from_proxy);
        s.media.insert_source(ids[0], level, shown);
    }
    // (no metadata: it holds the time of the export)
    let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "metadata": "none", "conflict": "update"}));
    let to = |name: &str| Destination { dir: dir.join(name).to_string_lossy().into_owned(), exact: None };
    let run = |s: &mut Session, name: &str, between: &dyn Fn()| {
        let items = prepare_batch(s, &ids, &options).unwrap();
        between();
        run_batch_with_history(items, &options, &to(name), &mut write_file, Disk::native(), false, &mut |_, _| true);
        std::fs::read(dir.join(name).join("shot.jpg")).unwrap()
    };
    let before = run(&mut s, "before", &|| {});
    let made = run(&mut s, "out", &|| {
        std::fs::copy(&other, &file).unwrap();
    });
    assert_ne!(made, before, "the pixels of the Smart Preview in memory");
    s.media.clear_sources();
    assert_eq!(made, run(&mut s, "after", &|| {}), "what the file shows");
}

/// The logo is read at its path without the spaces around it, so that is the file whose changes count.
#[test]
fn a_changed_logo_makes_an_export_out_of_date() {
    let dir = TestDir::new("export-update-logo");
    let (mut s, ids) = demo(1);
    let logo = dir.join("logo.png");
    std::fs::write(&logo, picture(90, "png")).unwrap();
    let before = std::fs::metadata(&logo).unwrap();
    let options = |logo: &Path| json!({"metadata": "none", "watermark": {"image": format!(" {} ", logo.display())}});
    let out = dir.join("out");
    export(&mut s, &ids, &out, options(&logo));
    assert_eq!(reasons(&export(&mut s, &ids, &out, options(&logo)).0), [Some("upToDate")]);
    let mut replacement = picture(200, "png");
    replacement.resize(replacement.len().max(before.len() as usize) + 1, 0);
    std::fs::write(&logo, &replacement).unwrap();
    std::fs::File::options().write(true).open(&logo).unwrap().set_modified(before.modified().unwrap()).unwrap();
    let after = std::fs::metadata(&logo).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert_ne!(before.len(), after.len());

    let (files, _) = export(&mut s, &ids, &out, options(&logo));
    let actual = std::fs::read(files[0]["path"].as_str().unwrap()).unwrap();
    let fresh = dir.join("fresh.png");
    std::fs::write(&fresh, replacement).unwrap();
    let (files, _) = export(&mut s, &ids, &dir.join("expected"), options(&fresh));
    assert_eq!(actual, std::fs::read(files[0]["path"].as_str().unwrap()).unwrap());
    assert_eq!(reasons(&export(&mut s, &ids, &out, options(&logo)).0), [Some("upToDate")]);
}

#[test]
fn update_resolves_the_same_photo_under_a_changed_spelling() {
    let dir = TestDir::new("export-update-name-alias");
    let (mut s, ids, _) = one_photo(&dir);
    let out = dir.join("out");
    export(&mut s, &ids, &out, json!({"naming": "shot"}));
    let original = out.join("shot.jpg");
    let alternate = out.join("SHOT.jpg");
    let before = std::fs::read(&original).unwrap();
    expose(&mut s, ids[0], 1.5);
    if !alternate.exists() {
        let (files, _) = export(&mut s, &ids, &out, json!({"naming": "SHOT"}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(alternate.as_path()));
        assert_eq!(std::fs::read(&original).unwrap(), before, "distinct names on this disk");
        std::fs::remove_file(&alternate).unwrap();
        // Use a new spelling without an exact journal entry, verified on this filesystem as an alias.
        let no_exact = out.join("Shot.jpg");
        std::fs::hard_link(&original, &no_exact).unwrap();
        let (files, _) = export(&mut s, &ids, &out, json!({"naming": "Shot"}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(no_exact.as_path()));
        assert_ne!(std::fs::read(no_exact).unwrap(), before);
    } else {
        let (files, _) = export(&mut s, &ids, &out, json!({"naming": "SHOT"}));
        assert_eq!(files[0]["path"].as_str().map(Path::new), Some(alternate.as_path()));
        assert_ne!(std::fs::read(&original).unwrap(), before);
        assert_eq!(reasons(&export(&mut s, &ids, &out, json!({"naming": "shot"})).0), [Some("upToDate")]);
    }
}

/// An export that ends after another library was opened is recorded in its own.
#[test]
fn an_export_is_recorded_in_the_library_it_was_started_in() {
    let dir = TestDir::new("export-update-switch");
    let (library, other, out) = (dir.join("library"), dir.join("other"), dir.join("out"));
    std::fs::write(dir.join("shot.jpg"), picture(90, "jpeg")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&library, false).unwrap();
    s.execute("library.import", &json!({"paths": [dir.join("shot.jpg").to_string_lossy()]})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48}));
    let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(&mut s, &ids, &options).unwrap();
    s.open_library(&other, false).unwrap();
    run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut |_, _| true);
    assert!(!other.join("exports.jsonl").exists());

    s.open_library(&library, false).unwrap();
    assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("upToDate")]);
}

/// While an export waits, another library, or its record, comes to the path of the one it was started in. The same photo
/// number and file there are no reason to replace that library's export, nor does this one's go into its record.
#[test]
fn an_export_goes_by_no_other_library_s_record() {
    let dir = TestDir::new("export-update-swapped");
    for swapped in ["library", "record", "library without a record"] {
        let folder = dir.join(swapped);
        std::fs::create_dir_all(&folder).unwrap();
        let (library, other, out) = (folder.join("library"), folder.join("other"), folder.join("out"));
        std::fs::write(folder.join("shot.jpg"), picture(90, "jpeg")).unwrap();
        let open = |library: &Path| new_library(library, &folder.join("shot.jpg"));
        let (mut s, ids) = open(&library);
        export(&mut s, &ids, &out, json!({}));
        expose(&mut s, ids[0], 1.5);
        let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "conflict": "update"}));
        let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
        let [items, later] = [(); 2].map(|()| prepare_batch(&mut s, &ids, &options).unwrap());
        s.close_library().unwrap();
        drop(s);

        let (mut s, their_ids) = open(&other);
        assert_eq!(their_ids, ids);
        if swapped != "library without a record" {
            let (files, _) = export(&mut s, &ids, &out, json!({"conflict": "overwrite", "quality": 40}));
            assert!(files[0]["path"].is_string(), "{files:?}");
        }
        s.close_library().unwrap();
        drop(s);
        let record = |library: &Path| std::fs::read(library.join("exports.jsonl")).ok();
        let (exported, theirs) = (std::fs::read(out.join("shot.jpg")).unwrap(), record(&other));
        if swapped == "record" {
            std::fs::copy(other.join("exports.jsonl"), library.join("exports.jsonl")).unwrap();
        } else {
            std::fs::rename(&library, folder.join("away")).unwrap();
            std::fs::rename(&other, &library).unwrap();
        }

        let run = |items| run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut |_, _| true).files.unwrap();
        let files = run(items);
        assert_eq!(reasons(&files), [Some("unknown")], "{swapped}: {files:?}");
        assert!(std::fs::read(out.join("shot.jpg")).unwrap() == exported, "{swapped}");

        // with nothing in its place the photo is written
        std::fs::remove_file(out.join("shot.jpg")).unwrap();
        let files = run(later);
        assert!(files[0]["path"].is_string(), "{swapped}: {files:?}");
        assert!(record(&library) == theirs, "{swapped}");
    }
}

/// Another library's record is restored into this one while both are closed. It names this library's photo number and place,
/// and other options, which is no reason to replace that library's export once this one is opened again.
#[test]
fn a_library_opened_again_does_not_take_another_one_s_record_for_its_own() {
    let dir = TestDir::new("export-update-restored");
    let shot = dir.join("shot.jpg");
    std::fs::write(&shot, picture(90, "jpeg")).unwrap();
    for had_a_record in [true, false] {
        let folder = dir.join(if had_a_record { "exported" } else { "never-exported" });
        std::fs::create_dir_all(&folder).unwrap();
        let (library, other, out) = (folder.join("library"), folder.join("other"), folder.join("out"));
        let (mut s, ids) = new_library(&library, &shot);
        if had_a_record {
            export(&mut s, &ids, &folder.join("elsewhere"), json!({}));
        }
        s.close_library().unwrap();
        drop(s);
        let (mut s, their_ids) = new_library(&other, &shot);
        assert_eq!(their_ids, ids);
        let (files, _) = export(&mut s, &ids, &out, json!({"quality": 40}));
        assert!(files[0]["path"].is_string(), "{files:?}");
        s.close_library().unwrap();
        drop(s);

        std::fs::copy(other.join("exports.jsonl"), library.join("exports.jsonl")).unwrap();
        let now = || [out.join("shot.jpg"), library.join("exports.jsonl")].map(|file| std::fs::read(file).unwrap());
        let theirs = now();
        let mut s = Session::new().with_fs();
        s.open_library(&library, false).unwrap();
        let (files, _) = export(&mut s, &ids, &out, json!({}));
        assert_eq!(reasons(&files), [Some("unknown")], "{had_a_record}: {files:?}");
        assert!(now() == theirs, "{had_a_record}");
    }
}

/// The record is the library's: it is there after a restart, and an original replaced on disk makes its export out of date.
#[test]
fn update_knows_the_library_s_exports_after_it_is_opened_again() {
    let dir = TestDir::new("export-update-library");
    let (source, library, out) = (dir.join("shot.jpg"), dir.join("library"), dir.join("out"));
    std::fs::write(&source, picture(90, "jpeg")).unwrap();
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
    std::fs::write(&source, [picture(200, "jpeg"), vec![0]].concat()).unwrap();
    let (files, _) = export(&mut s, &ids, &out, json!({}));
    assert!(files[0]["path"].is_string(), "{files:?}");
}

/// A link someone put in the place of an export is theirs, also when it leads to the same content: it and its target stay.
#[test]
fn update_keeps_a_link_in_the_place_of_its_file() {
    let dir = TestDir::new("export-update-link");
    let (mut s, ids) = demo(1);
    let out = dir.join("out");
    let (first, _) = export(&mut s, &ids, &out, json!({}));
    let path = std::path::PathBuf::from(first[0]["path"].as_str().unwrap());
    let ours = std::fs::read(&path).unwrap();
    let moved = dir.join("moved.jpg");
    std::fs::rename(&path, &moved).unwrap();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&moved, &path);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&moved, &path);
    if let Err(e) = made {
        lightcraft_testkit::skip!(System, "this account can't make symbolic links: {e}");
        return;
    }
    expose(&mut s, ids[0], 1.5);
    let (files, _) = export(&mut s, &ids, &out, json!({}));
    assert_eq!(reasons(&files), [Some("changed")], "{files:?}");
    assert_eq!(std::fs::read_link(&path).unwrap(), moved);
    assert_eq!(std::fs::read(&moved).unwrap(), ours);
}

/// Two exports at once write the same file: the record is of the one that wrote it last, not of the batch that ended last.
#[test]
fn the_record_is_of_the_export_that_wrote_a_file_last() {
    let dir = TestDir::new("export-update-order");
    for on_disk in [true, false] {
        let out = dir.join(if on_disk { "out" } else { "out-demo" });
        let (mut s, ids) = if on_disk {
            let sources = [("a.jpg", 90), ("b.jpg", 160)].map(|(name, shade)| {
                let source = dir.join(name);
                std::fs::write(&source, picture(shade, "jpeg")).unwrap();
                source
            });
            let mut s = Session::new().with_fs();
            s.open_library(dir.join("library"), false).unwrap();
            s.execute("library.import", &json!({"paths": sources.map(|source| source.to_string_lossy().into_owned())})).unwrap();
            let ids = s.catalog.photos().map(|p| p.id).collect();
            (s, ids)
        } else {
            demo(2)
        };
        let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48}));
        let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
        let items = prepare_batch(&mut s, &ids, &options).unwrap();
        let second = items[1].file_name.clone();
        expose(&mut s, ids[0], 1.5);
        let later = std::cell::RefCell::new(Some(&mut s));
        // asked about the second photo's name once the first is in place: the other export runs here
        let exists = |path: &str| {
            let session = if path.ends_with(&second) { later.borrow_mut().take() } else { None };
            if let Some(s) = session {
                let (files, _) = export(s, &ids[..1], &out, json!({"conflict": "overwrite"}));
                assert!(files[0]["path"].is_string(), "{files:?}");
            }
            Path::new(path).exists()
        };
        let disk = Disk { exists: &exists, ..Disk::native() };
        let files = run_batch_with_history(items, &options, &to, &mut write_file, disk, false, &mut |_, _| true).files.unwrap();
        assert_eq!(counts(&files)["written"], 2, "{files:?}");
        assert!(later.borrow().is_none());

        assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [Some("upToDate"); 2]);
        expose(&mut s, ids[0], 0.5);
        assert_eq!(reasons(&export(&mut s, &ids, &out, json!({})).0), [None, Some("upToDate")]);
    }
}

/// A file is in place and in the record before another export may write it, also a new one without a sidecar.
#[test]
fn no_other_export_comes_between_a_new_file_and_its_record() {
    fn publish(files: &[(&Path, &[u8])]) -> std::io::Result<()> {
        lightcraft_catalog::safe_file::write_new_group(files)?;
        let lock = crate::export::lock_file(files[0].0.parent().unwrap())?;
        if lock.try_lock().is_ok() { Err(std::io::Error::other("another export could write it now")) } else { Ok(()) }
    }
    let dir = TestDir::new("export-update-lock");
    let (mut s, ids) = demo(1);
    let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48}));
    let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(&mut s, &ids, &options).unwrap();
    let disk = Disk { publish_new: Some(publish), ..Disk::native() };
    let files = run_batch_with_history(items, &options, &to, &mut write_file, disk, false, &mut |_, _| true).files.unwrap();
    assert!(files[0]["path"].is_string(), "{files:?}");
}

/// Another photo's export takes the file while Update makes this photo, with the very content this one's had: it is the
/// other's file now.
#[test]
fn update_keeps_a_file_that_another_photo_took_with_the_same_content() {
    let dir = TestDir::new("export-update-taken");
    // (with the photo edited since its export, and not)
    for (on_disk, by) in [(true, 1.5), (false, 1.5), (true, 0.0), (false, 0.0)] {
        let folder = dir.join(format!("{on_disk}-{by}"));
        std::fs::create_dir_all(&folder).unwrap();
        let (mut s, mut ids, source) = one_photo(&folder);
        if on_disk {
            s.open_library(folder.join("library"), false).unwrap();
            s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
            ids = s.catalog.photos().map(|p| p.id).collect();
        }
        s.execute("photo.virtualCopy", &json!({"ids": [ids[0].0]})).unwrap();
        let copy = s.catalog.photos().map(|p| p.id).find(|id| *id != ids[0]).unwrap();
        let out = folder.join("out");
        let plain = json!({"metadata": "none"});
        let (first, _) = export(&mut s, &ids, &out, plain.clone());
        let path = first[0]["path"].as_str().unwrap().to_owned();
        let before = std::fs::read(&path).unwrap();

        expose(&mut s, ids[0], by);
        let mut all = json!({"format": "jpeg", "longEdge": 48, "conflict": "update"});
        all.as_object_mut().unwrap().extend(plain.as_object().unwrap().clone());
        let options = ExportOptions::from_json(&all);
        let items = prepare_batch(&mut s, &ids, &options).unwrap();
        all["conflict"] = json!("overwrite");
        let over = ExportOptions::from_json(&all);
        let mut theirs = Some(prepare_batch(&mut s, &[copy], &over).unwrap());
        // (asked after the look at the folder, right before this photo is made)
        let mut take = |_, _: &str| {
            let to = Destination { dir: out.to_string_lossy().into_owned(), exact: Some(path.clone()) };
            let items = theirs.take().unwrap();
            let files = run_batch_with_history(items, &over, &to, &mut write_file, Disk::native(), false, &mut |_, _| true).files.unwrap();
            assert_eq!(files[0]["path"], json!(path), "{files:?}");
            assert_eq!(std::fs::read(&path).unwrap(), before, "the same content");
            true
        };
        let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
        let files = run_batch_with_history(items, &options, &to, &mut write_file, Disk::native(), false, &mut take).files.unwrap();
        assert!(files[0]["path"].is_string() && files[0]["path"] != json!(path), "{files:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

/// Another export of the library puts a file in a photo's place after Update looked there: Update knows whose it is.
#[test]
fn update_knows_exports_made_since_it_began() {
    let dir = TestDir::new("export-update-since");
    let (library, out) = (dir.join("library"), dir.join("out"));
    let sources = [("a.jpg", 90), ("b.jpg", 160)].map(|(name, shade)| {
        std::fs::write(dir.join(name), picture(shade, "jpeg")).unwrap();
        dir.join(name).to_string_lossy().into_owned()
    });
    let mut s = Session::new().with_fs();
    s.open_library(&library, false).unwrap();
    s.execute("library.import", &json!({"paths": sources})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    let options = |conflict| ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "naming": "Same", "conflict": conflict}));
    let (update, over) = (options("update"), options("overwrite"));
    let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
    let run = |items, options: &ExportOptions, then: &mut dyn FnMut(usize, &str) -> bool| {
        run_batch_with_history(items, options, &to, &mut write_file, Disk::native(), false, then).files.unwrap()
    };

    // nothing was there, and now the first photo's file is: the second gets another name
    let mut theirs = Some(prepare_batch(&mut s, &ids[..1], &over).unwrap());
    let items = prepare_batch(&mut s, &ids[1..], &update).unwrap();
    let mut before = Vec::new();
    let mut first = |_, _: &str| {
        before = run(theirs.take().unwrap(), &over, &mut |_, _| true);
        true
    };
    let files = run(items, &update, &mut first);
    assert!(files[0]["path"].is_string() && files[0]["path"] != before[0]["path"], "{files:?}");

    // files nobody is known to have written were there, and the second's is its own export by its turn
    let paths = [&before[0], &files[0]].map(|file| file["path"].as_str().unwrap().to_owned());
    // (one photo has no worker beside this thread, on any computer; alone it gets the first name)
    for (batch, expected) in [(&ids[..], &[Some("unknown"), Some("upToDate")][..]), (&ids[1..], &[Some("upToDate")])] {
        std::fs::remove_file(library.join("exports.jsonl")).unwrap();
        let items = prepare_batch(&mut s, batch, &update).unwrap();
        let mut theirs = Some(prepare_batch(&mut s, &ids[1..], &over).unwrap());
        let mut last = |at, _: &str| {
            if at + 1 == batch.len() {
                let exact = Destination { dir: out.to_string_lossy().into_owned(), exact: Some(paths[batch.len() - 1].clone()) };
                let items = theirs.take().unwrap();
                run_batch_with_history(items, &over, &exact, &mut write_file, Disk::native(), false, &mut |_, _| true).files.unwrap();
            }
            true
        };
        assert_eq!(reasons(&run(items, &update, &mut last)), expected);
    }

    // the second's file is recorded, and the same photo is exported over it after Update looked there
    expose(&mut s, ids[1], 1.5);
    let items = prepare_batch(&mut s, &ids[1..], &update).unwrap();
    let mut theirs = Some(prepare_batch(&mut s, &ids[1..], &over).unwrap());
    let mut again = |_, _: &str| {
        let exact = Destination { dir: out.to_string_lossy().into_owned(), exact: Some(paths[0].clone()) };
        let items = theirs.take().unwrap();
        run_batch_with_history(items, &over, &exact, &mut write_file, Disk::native(), false, &mut |_, _| true).files.unwrap();
        true
    };
    let files = run(items, &update, &mut again);
    assert_eq!(reasons(&files), [Some("upToDate")], "{files:?}");
}

/// A sidecar nobody is known to have written becomes another photo's before this one's turn: this one is numbered.
#[test]
fn update_numbers_a_photo_whose_sidecar_s_name_was_taken_since() {
    let dir = TestDir::new("export-update-sidecar-since");
    let out = dir.join("out");
    let (mut s, ids, _) = one_photo(&dir);
    std::fs::write(dir.join("shot.png"), picture(90, "png")).unwrap();
    s.execute("library.import", &json!({"paths": [dir.join("shot.png").to_string_lossy()]})).unwrap();
    let other = s.catalog.photos().map(|p| p.id).max().unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("shot.xmp"), b"another program's").unwrap();

    let options = |conflict| ExportOptions::from_json(&json!({"format": "original", "conflict": conflict}));
    let (update, over) = (options("update"), options("overwrite"));
    let to = Destination { dir: out.to_string_lossy().into_owned(), exact: None };
    let items = prepare_batch(&mut s, &ids, &update).unwrap();
    let mut theirs = Some(prepare_batch(&mut s, &[other], &over).unwrap());
    let mut take = |_, _: &str| {
        let items = theirs.take().unwrap();
        let files = run_batch_with_history(items, &over, &to, &mut write_file, Disk::native(), false, &mut |_, _| true).files.unwrap();
        assert!(files[0]["path"].as_str().is_some_and(|path| path.ends_with("shot.png")), "{files:?}");
        true
    };
    let files = run_batch_with_history(items, &update, &to, &mut write_file, Disk::native(), false, &mut take).files.unwrap();
    assert!(files[0]["path"].as_str().is_some_and(|path| path.contains("shot-2.")), "{files:?}");
    assert!(out.join("shot-2.xmp").exists());
}
