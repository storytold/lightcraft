//! RAW+JPEG pairs: `library.import`'s `pairRawJpeg`, the `import.pairRawJpeg` preference and
//! `stack.rawJpegPairs` (tiny generated files: a synthetic DNG and a small JPEG).

use std::path::{Path, PathBuf};

use lightcraft_catalog::{MediaKind, PhotoId};
use serde_json::{Value, json};

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-rawjpeg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub(super) fn write_raw(path: &Path) {
    write_raw_n(path, 0);
}

/// A tiny DNG; `n` makes its bytes differ, so several aren't duplicates of each other.
fn write_raw_n(path: &Path, n: u8) {
    let mut bytes = crate::tests::xmp::synthetic_dng_with(None, lightcraft_meta::Metadata::default());
    bytes.push(n);
    std::fs::write(path, bytes).unwrap();
}

pub(super) fn write_jpeg(path: &Path, seed: u8) {
    let (w, h) = (32usize, 24usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 7) as u8, (i / w * 9) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_jpeg(
        &lightcraft_codecs::EncodeImage::rgba8(&img),
        90,
        lightcraft_codecs::ChromaSubsampling::default(),
        &lightcraft_codecs::EncodeMeta::default(),
    )
    .unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// `IMG_0001.DNG` + `img_0001.jpg` (a pair), `IMG_0002.JPG` (alone), and `sub/IMG_0001.JPG` (an
/// export in a subfolder: not the camera's).
fn shoot(tag: &str) -> PathBuf {
    let d = temp_dir(tag);
    write_raw(&d.join("IMG_0001.DNG"));
    write_jpeg(&d.join("img_0001.jpg"), 1);
    write_jpeg(&d.join("IMG_0002.JPG"), 2);
    std::fs::create_dir_all(d.join("sub")).unwrap();
    write_jpeg(&d.join("sub").join("IMG_0001.JPG"), 3);
    d
}

fn id_named(s: &Session, folder: &Path, name: &str) -> PhotoId {
    let want = folder.join(name).to_string_lossy().to_string();
    s.catalog.photos().find(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if *path == want)).map(|p| p.id).unwrap()
}

fn import(s: &mut Session, dir: &Path, extra: Value) -> Value {
    let mut p = json!({"paths": [dir.to_string_lossy()]});
    if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
        p.extend(e.clone());
    }
    s.execute("library.import", &p).unwrap()
}

#[test]
fn import_with_pairing_stacks_each_pair_as_one_photo_in_one_undo_step() {
    let dir = shoot("import");
    let mut s = Session::new().with_fs();
    let r = import(&mut s, &dir, json!({"pairRawJpeg": true}));
    assert_eq!(r["imported"].as_array().unwrap().len(), 4);
    assert_eq!(r["paired"], 1);
    let raw = id_named(&s, &dir, "IMG_0001.DNG");
    let jpg = id_named(&s, &dir, "img_0001.jpg");
    assert_eq!(s.catalog.photo(raw).unwrap().kind, MediaKind::Raw);
    let st = s.catalog.stack_of(raw).unwrap();
    assert_eq!(st.photos, vec![raw, jpg], "raw on top");
    assert!(st.collapsed);
    assert_eq!(s.catalog.stacks().count(), 1, "the lone JPEG and the subfolder export stay single");
    assert_eq!(s.visible_cloned().len(), 3, "the pair shows as one photo");
    // one undo step takes the whole import back, the stack with it
    assert_eq!(s.undo.len(), 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0);
    assert_eq!(s.catalog.stacks().count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_without_pairing_keeps_both_files_as_photos() {
    let dir = shoot("off");
    let mut s = Session::new().with_fs();
    let r = import(&mut s, &dir, json!({}));
    assert!(r.get("paired").is_none());
    assert_eq!(s.catalog.stacks().count(), 0, "off by default: nothing changes for existing users");
    assert_eq!(s.visible_cloned().len(), 4);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_library_preference_is_the_imports_default() {
    let dir = shoot("pref");
    let mut s = Session::new().with_fs();
    let prefs = s.execute("library.preferences", &json!({"import": {"pairRawJpeg": true}})).unwrap();
    assert_eq!(prefs["import"]["pairRawJpeg"], true);
    let r = import(&mut s, &dir, json!({}));
    assert_eq!(r["paired"], 1);
    // an explicit param wins over the preference
    let dir2 = temp_dir("pref-off");
    write_raw_n(&dir2.join("DSC_0001.DNG"), 30);
    write_jpeg(&dir2.join("DSC_0001.JPG"), 30);
    let r = import(&mut s, &dir2, json!({"pairRawJpeg": false}));
    assert_eq!(r["imported"].as_array().unwrap().len(), 2);
    assert!(r.get("paired").is_none());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn a_jpeg_imported_after_its_raw_joins_it() {
    let dir = temp_dir("later");
    write_raw(&dir.join("DSC_0001.DNG"));
    let mut s = Session::new().with_fs();
    import(&mut s, &dir.join("DSC_0001.DNG"), json!({"pairRawJpeg": true}));
    write_jpeg(&dir.join("DSC_0001.JPG"), 4);
    let r = import(&mut s, &dir.join("DSC_0001.JPG"), json!({"pairRawJpeg": true}));
    assert_eq!(r["paired"], 1);
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stack_raw_jpeg_pairs_fixes_a_library_imported_before() {
    let dir = shoot("command");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let raw = id_named(&s, &dir, "IMG_0001.DNG");
    let jpg = id_named(&s, &dir, "img_0001.jpg");
    let undo0 = s.undo.len();
    let pre = s.execute("stack.rawJpegPairs", &json!({"all": true, "preview": true})).unwrap();
    assert_eq!(pre, json!({"stacks": 1, "photos": 2}));
    assert_eq!(s.catalog.stacks().count(), 0, "preview changes nothing");
    let r = s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!(r["stacks"], 1);
    assert_eq!(s.catalog.stack_of(jpg).unwrap().photos, vec![raw, jpg]);
    assert_eq!(s.undo.len(), undo0 + 1, "one undo step");
    // running it again finds nothing new
    assert_eq!(s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap()["stacks"], 0);
    assert_eq!(s.undo.len(), undo0 + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.stacks().count(), 0);
    // by id: only the named photos' pairs
    let lone = id_named(&s, &dir, "IMG_0002.JPG");
    assert_eq!(s.execute("stack.rawJpegPairs", &json!({"ids": [lone.0]})).unwrap()["stacks"], 0);
    assert_eq!(s.execute("stack.rawJpegPairs", &json!({"ids": [jpg.0]})).unwrap()["stacks"], 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_preview_only_raw_puts_its_jpeg_on_top() {
    let dir = shoot("preview-only");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let raw = id_named(&s, &dir, "IMG_0001.DNG");
    let jpg = id_named(&s, &dir, "img_0001.jpg");
    // as a Nikon High Efficiency NEF this build cannot decode is recorded
    let mut p = lightcraft_catalog::Photo::clone(s.catalog.photo(raw).unwrap());
    p.set_preview_only(Some("High Efficiency NEF".into()));
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: raw }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![jpg, raw]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw container this build can't decode (a CRW: its magic, then a JPEG), so it imports as
/// preview only, as a Nikon High Efficiency NEF does.
fn write_undecodable_raw(path: &Path) {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let px: Vec<u8> = (0..40 * 30).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
    let jpeg = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    std::fs::write(path, [&b"II\x1a\0\0\0HEAPCCDR"[..], &[0x11u8; 64][..], &jpeg].concat()).unwrap();
}

#[test]
fn importing_an_undecodable_raw_puts_its_jpeg_on_top() {
    let dir = temp_dir("undecodable");
    write_undecodable_raw(&dir.join("CRW_0001.CRW"));
    write_jpeg(&dir.join("CRW_0001.JPG"), 5);
    let mut s = Session::new().with_fs();
    let r = import(&mut s, &dir, json!({"pairRawJpeg": true}));
    assert_eq!(r["paired"], 1, "{r}");
    let raw = id_named(&s, &dir, "CRW_0001.CRW");
    let jpg = id_named(&s, &dir, "CRW_0001.JPG");
    let p = s.catalog.photo(raw).unwrap();
    assert!(p.kind == MediaKind::Raw && p.preview_only.is_some(), "{p:?}");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![jpg, raw], "the camera JPEG is the photo shown");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batches_of_one_import_pair_across_batches_and_merge_into_one_undo_step() {
    let dir = temp_dir("batches");
    for i in 1..=3u8 {
        write_raw_n(&dir.join(format!("DSC_000{i}.DNG")), i);
        write_jpeg(&dir.join(format!("DSC_000{i}.JPG")), i);
    }
    let mut s = Session::new().with_fs();
    let undo0 = s.undo.len();
    let opts = crate::import::ImportOptions { pair_raw_jpeg: crate::import::PairRawJpeg::Always, ..Default::default() };
    let mut job = crate::import::ImportJob::new(&mut s, opts).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    // the app's import task: a batch at a time, each raw and its JPEG in different batches
    let p = |n: &str| dir.join(n).to_string_lossy().to_string();
    let batches =
        [vec![p("DSC_0001.DNG"), p("DSC_0002.DNG")], vec![p("DSC_0001.JPG"), p("DSC_0003.DNG")], vec![p("DSC_0002.JPG"), p("DSC_0003.JPG")]];
    let mut paired = 0;
    for b in batches {
        let prepared = job.prepare_files(b, &cancel);
        paired += crate::import::commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap().paired;
    }
    assert_eq!(paired, 3);
    assert_eq!(s.catalog.stacks().count(), 3);
    s.merge_undo(s.undo.len() - undo0, "Add 6 Photos");
    assert_eq!(s.undo.len(), undo0 + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((s.catalog.len(), s.catalog.stacks().count()), (0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn synchronize_folder_follows_the_preference() {
    let dir = temp_dir("sync");
    write_raw(&dir.join("DSC_0001.DNG"));
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    write_jpeg(&dir.join("DSC_0001.JPG"), 6);
    s.execute("library.preferences", &json!({"import": {"pairRawJpeg": true}})).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!((r["imported"].as_u64(), r["paired"].as_u64()), (Some(1), Some(1)), "{r}");
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_import_pairs_when_names_are_kept_and_not_when_a_sequence_renames_them() {
    let base = temp_dir("copy");
    let src = base.join("card");
    std::fs::create_dir_all(&src).unwrap();
    write_raw(&src.join("DSC_0001.DNG"));
    write_jpeg(&src.join("DSC_0001.JPG"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(base.join("library"), false).unwrap();
    let copy = |s: &mut Session, dest: &str, rename: Option<&str>| {
        let mut p = json!({"mode": "copy", "destination": base.join(dest).to_string_lossy(), "organize": "flat", "pairRawJpeg": true});
        if let Some(r) = rename {
            p["rename"] = json!(r);
        }
        import(s, &src, p)
    };
    // names kept (also with a template that keeps {name}): the copies pair
    assert_eq!(copy(&mut s, "kept", None)["paired"], 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(copy(&mut s, "named", Some("trip_{name}"))["paired"], 1);
    s.execute("edit.undo", &json!({})).unwrap();
    // a numbering template gives the two files different names: they stay apart (documented)
    let r = copy(&mut s, "numbered", Some("trip_{seq:3}"));
    assert!(r.get("paired").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn reload_puts_the_right_photo_on_top_of_a_pair() {
    let dir = temp_dir("recheck");
    write_raw(&dir.join("DSC_0001.DNG"));
    write_jpeg(&dir.join("DSC_0001.JPG"), 8);
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    let jpg = id_named(&s, &dir, "DSC_0001.JPG");
    // the library thought the raw was preview only when the pair was stacked
    let p = lightcraft_catalog::Photo::clone(s.catalog.photo(raw).unwrap());
    s.catalog
        .apply(lightcraft_catalog::Op::SetContent {
            id: raw,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("not decoded by an older build".into()),
            preview_checked: "0.0.1".into(),
        })
        .unwrap();
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![jpg, raw]);
    // the recheck after an update finds the raw decodes: the raw goes on top
    let r = s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap();
    assert_eq!(r["cleared"], json!([raw.0]), "{r}");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, jpg]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A collapsed pair with the raw marked preview only, stacked with the JPEG on top.
fn pair_with_preview_only_raw(tag: &str) -> (Session, PathBuf, PhotoId, PhotoId) {
    let dir = temp_dir(tag);
    write_raw(&dir.join("DSC_0001.DNG"));
    write_jpeg(&dir.join("DSC_0001.JPG"), 9);
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    let jpg = id_named(&s, &dir, "DSC_0001.JPG");
    let p = lightcraft_catalog::Photo::clone(s.catalog.photo(raw).unwrap());
    s.catalog
        .apply(lightcraft_catalog::Op::SetContent {
            id: raw,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("not decoded by an older build".into()),
            preview_checked: "0.0.1".into(),
        })
        .unwrap();
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![jpg, raw]);
    (s, dir, raw, jpg)
}

#[test]
fn a_retop_moves_the_active_photo_to_the_new_top() {
    let (mut s, dir, raw, jpg) = pair_with_preview_only_raw("retop-active");
    s.selection = crate::Selection::single(jpg);
    s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap();
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, jpg]);
    // the JPEG is hidden in the collapsed stack now: the active photo is the one the grid shows
    assert_eq!(s.selection.active, Some(raw));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_reload_that_only_changes_the_file_keeps_the_top_the_user_chose() {
    let dir = temp_dir("keep-top");
    write_raw(&dir.join("DSC_0001.DNG"));
    write_jpeg(&dir.join("DSC_0001.JPG"), 10);
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    let jpg = id_named(&s, &dir, "DSC_0001.JPG");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, jpg]);
    s.selection = crate::Selection::single(jpg);
    s.execute("stack.setTop", &json!({"id": jpg.0})).unwrap();
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![jpg, raw]);
    // the raw is saved again (new bytes) but still decodes: the user's top stays
    write_raw_n(&dir.join("DSC_0001.DNG"), 9);
    let r = s.execute("photo.reload", &json!({"ids": [raw.0]})).unwrap();
    assert_eq!(r["reloaded"], json!([raw.0]), "{r}");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![jpg, raw]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stacking_a_selected_pair_leaves_only_the_visible_photo_selected() {
    let dir = temp_dir("pair-selection");
    write_raw(&dir.join("DSC_0001.DNG"));
    write_jpeg(&dir.join("DSC_0001.JPG"), 11);
    write_jpeg(&dir.join("DSC_0002.JPG"), 12);
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    let jpg = id_named(&s, &dir, "DSC_0001.JPG");
    let other = id_named(&s, &dir, "DSC_0002.JPG");
    s.selection = crate::Selection { ids: vec![jpg, raw, other], active: Some(jpg) };
    assert_eq!(s.execute("stack.rawJpegPairs", &json!({})).unwrap()["stacks"], 1);
    // the JPEG is hidden under the raw now: an edit with Auto Sync must not reach it
    assert_eq!(s.selection.ids, vec![raw, other]);
    assert_eq!(s.selection.active, Some(raw));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_raw_synchronized_next_to_the_active_jpeg_takes_its_place_in_the_selection() {
    let dir = temp_dir("sync-selection");
    write_jpeg(&dir.join("DSC_0001.JPG"), 13);
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let jpg = id_named(&s, &dir, "DSC_0001.JPG");
    s.selection = crate::Selection::single(jpg);
    write_raw(&dir.join("DSC_0001.DNG"));
    s.execute("library.preferences", &json!({"import": {"pairRawJpeg": true}})).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!(r["paired"], 1, "{r}");
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, jpg]);
    // the JPEG is hidden under the raw: edits go to the photo the grid shows
    assert_eq!((s.selection.ids.clone(), s.selection.active), (vec![raw], Some(raw)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_import_that_lists_the_jpeg_first_selects_the_raw_on_top() {
    let dir = temp_dir("jpeg-first");
    write_jpeg(&dir.join("DSC_0001.JPG"), 14);
    write_raw(&dir.join("DSC_0001.DNG"));
    let mut s = Session::new().with_fs();
    let paths = [dir.join("DSC_0001.JPG"), dir.join("DSC_0001.DNG")].map(|p| p.to_string_lossy().to_string());
    let r = s.execute("library.import", &json!({"paths": paths, "pairRawJpeg": true})).unwrap();
    assert_eq!(r["paired"], 1, "{r}");
    let raw = id_named(&s, &dir, "DSC_0001.DNG");
    let jpg = id_named(&s, &dir, "DSC_0001.JPG");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, jpg]);
    assert_eq!((s.selection.ids.clone(), s.selection.active), (vec![raw], Some(raw)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// On stacks the pairs there are and those that arrive later; off takes them apart, but not a stack somebody made with
/// another photo in it.
#[test]
fn keeping_pairs_stacked_covers_the_library_and_later_imports_and_can_be_turned_off() {
    let dir = temp_dir("keep");
    for (i, name) in ["DSC_0001", "DSC_0002"].into_iter().enumerate() {
        write_raw_n(&dir.join(format!("{name}.DNG")), 20 + i as u8);
        write_jpeg(&dir.join(format!("{name}.JPG")), 20 + i as u8);
    }
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let id = |s: &Session, name: &str| id_named(s, &dir, name);
    let (raw, jpg) = (id(&s, "DSC_0001.DNG"), id(&s, "DSC_0001.JPG"));
    let undo0 = s.undo.len();
    assert_eq!(s.execute("stack.keepRawJpegPairs", &json!({})).unwrap(), json!({"on": true, "stacks": 2}));
    assert_eq!(s.catalog.stack_of(jpg).unwrap().photos, vec![raw, jpg]);
    assert_eq!(s.undo.len(), undo0 + 1);
    let later = temp_dir("keep-later");
    write_raw_n(&later.join("DSC_0003.DNG"), 22);
    write_jpeg(&later.join("DSC_0003.JPG"), 22);
    assert_eq!(import(&mut s, &later, json!({}))["paired"], 1);
    // a third photo joins the second pair
    let (second, third) = (id(&s, "DSC_0002.DNG"), id_named(&s, &later, "DSC_0003.DNG"));
    let mixed = s.catalog.stack_of(second).unwrap().photos.iter().chain([&third]).map(|p| p.0).collect::<Vec<_>>();
    s.execute("stack.group", &json!({"ids": mixed})).unwrap();
    s.execute("stack.keepRawJpegPairs", &json!({"on": false})).unwrap();
    assert!(s.catalog.stack_of(raw).is_none());
    assert!(s.catalog.stack_of(second).is_some_and(|st| st.photos.contains(&third)));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&later);
}

/// Undo and redo of a stack's order leave the photo the grid shows selected, not the one now under it.
#[test]
fn undoing_a_new_top_selects_the_photo_the_grid_shows() {
    let dir = shoot("undo-top");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    let (raw, jpg) = (id_named(&s, &dir, "IMG_0001.DNG"), id_named(&s, &dir, "img_0001.jpg"));
    s.execute("stack.setTop", &json!({"id": jpg.0})).unwrap();
    s.selection = crate::Selection::single(jpg);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((s.selection.ids.clone(), s.selection.active), (vec![raw], Some(raw)));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!((s.selection.ids.clone(), s.selection.active), (vec![jpg], Some(jpg)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Of what is selected, only the JPEGs of pairs go, stacked or not, and the raws stay selected; a raw that can't be
/// developed keeps its JPEG.
#[test]
fn deleting_the_jpegs_of_pairs_keeps_the_raws_and_every_other_photo() {
    let dir = shoot("delete-jpegs");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let id = |name: &str| id_named(&s, &dir, name);
    let (raw, jpg, lone) = (id("IMG_0001.DNG"), id("img_0001.jpg"), id("IMG_0002.JPG"));
    for stacked in [false, true] {
        if stacked {
            s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
        }
        s.selection = crate::Selection { ids: vec![if stacked { raw } else { jpg }, lone], active: Some(lone) };
        assert_eq!(s.execute("photo.deletePairJpegs", &json!({})).unwrap(), json!({"changed": 1, "kept": 0}));
        let deleted: Vec<_> = s.catalog.photos().filter(|p| p.deleted).map(|p| p.id).collect();
        assert_eq!(deleted, vec![jpg], "stacked: {stacked}");
        assert_eq!(s.selection.ids, vec![raw, lone]);
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(!s.catalog.photo(jpg).unwrap().deleted);
    }
    let _ = std::fs::remove_dir_all(&dir);

    let (mut s, dir, raw, _) = pair_with_preview_only_raw("delete-jpegs-preview");
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap(), json!({"changed": 0, "kept": 1}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The raw somebody edited is their version of the picture: it is on top even when only its preview shows.
#[test]
fn an_edited_raw_is_on_top_of_its_pair() {
    let (mut s, dir, raw, jpg) = pair_with_preview_only_raw("edited-top");
    s.execute("stack.ungroup", &json!({"ids": [raw.0]})).unwrap();
    s.selection = crate::Selection::single(raw);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, jpg]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw that moved beside a JPEG new in the same run is stacked with it.
#[test]
fn a_raw_moved_beside_a_new_jpeg_is_paired_by_the_same_synchronize() {
    let dir = temp_dir("sync-moved");
    let (old, new) = (dir.join("old"), dir.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    write_raw(&old.join("DSC_0001.DNG"));
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    let raw = id_named(&s, &old, "DSC_0001.DNG");
    std::fs::rename(old.join("DSC_0001.DNG"), new.join("DSC_0001.DNG")).unwrap();
    write_jpeg(&new.join("DSC_0001.JPG"), 31);
    s.execute("library.preferences", &json!({"import": {"pairRawJpeg": true}})).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!((&r["relinked"], &r["paired"]), (&json!(1), &json!(1)), "{r}");
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, id_named(&s, &new, "DSC_0001.JPG")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A selected photo that a filter hides stays selected; only the collapse of its stack moves the selection.
#[test]
fn a_photo_hidden_by_a_filter_stays_selected() {
    let dir = shoot("filter-hidden");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    let (raw, jpg) = (id_named(&s, &dir, "IMG_0001.DNG"), id_named(&s, &dir, "img_0001.jpg"));
    s.execute("stack.expandAll", &json!({})).unwrap();
    s.execute("photo.rate", &json!({"ids": [jpg.0], "rating": 5})).unwrap();
    s.filter.rating = 5;
    s.selection = crate::Selection::single(raw);
    assert_eq!(s.visible_cloned(), vec![jpg]);
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!(s.selection.active, Some(raw));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every count the sidebar and the grid's header show goes down by the photos a collapsed stack hides, and back up
/// when it is expanded.
#[test]
fn a_collapsed_pair_counts_as_one_photo() {
    let dir = shoot("counts");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let album = s.execute("album.create", &json!({"name": "Pairs"})).unwrap()["id"].as_u64().unwrap();
    let all: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.execute("album.addPhotos", &json!({"id": album, "ids": all})).unwrap();
    let counts = |s: &mut Session| {
        let tally = lightcraft_catalog::tally::AlbumTally::of(&s.catalog);
        let folders: usize = s.catalog.folder_tree().iter().map(|n| n.count).sum();
        let days: usize = s.catalog.date_groups().iter().map(|g| g.count).sum();
        let shown = s.visible_cloned().len();
        (shown, s.source_total(), tally.counts()[&lightcraft_catalog::AlbumId(album)], folders, days)
    };
    let (apart, _, _, _, dated) = counts(&mut s);
    assert_eq!(counts(&mut s), (apart, Some(apart), apart, apart, dated));
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    let both_dated = usize::from(dated == apart);
    assert_eq!(counts(&mut s), (apart - 1, Some(apart - 1), apart - 1, apart - 1, dated - both_dated));
    s.execute("stack.expandAll", &json!({})).unwrap();
    assert_eq!(counts(&mut s), (apart, Some(apart), apart, apart, dated));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Delete on a collapsed pair takes both files; on an expanded one, on ids named outright, and on any other collapsed
/// stack, only what is picked.
#[test]
fn deleting_a_collapsed_pair_deletes_both_files() {
    let dir = shoot("delete-pair");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    let id = |name: &str| id_named(&s, &dir, name);
    let (raw, jpg, lone) = (id("IMG_0001.DNG"), id("img_0001.jpg"), id("IMG_0002.JPG"));
    let delete = |s: &mut Session, params: Value| {
        s.selection = crate::Selection::single(raw);
        s.execute("photo.delete", &params).unwrap();
        let mut gone: Vec<PhotoId> = s.catalog.photos().filter(|p| p.deleted).map(|p| p.id).collect();
        gone.sort();
        s.execute("edit.undo", &json!({})).unwrap();
        gone
    };
    let mut both = vec![raw, jpg];
    both.sort();
    assert_eq!(delete(&mut s, json!({})), both);
    assert!(s.catalog.stack_of(raw).is_some_and(|st| st.collapsed), "undo brings the pair back");
    assert_eq!(delete(&mut s, json!({"ids": [raw.0]})), vec![raw]);
    s.execute("stack.expandAll", &json!({})).unwrap();
    assert_eq!(delete(&mut s, json!({})), vec![raw]);
    s.execute("stack.ungroup", &json!({"ids": [raw.0]})).unwrap();
    s.execute("stack.group", &json!({"ids": [raw.0, lone.0]})).unwrap();
    s.execute("stack.collapseAll", &json!({})).unwrap();
    assert_eq!(delete(&mut s, json!({})), vec![raw]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A collapsed pair is one photo to every filter, the one on top: an edited, rated raw is not among the unedited or
/// unrated photos because of its JPEG, in a view that follows the edit too, and in smart albums and their counts.
#[test]
fn filters_judge_a_collapsed_pair_by_the_photo_on_top() {
    let dir = shoot("filters");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    let (raw, jpg) = (id_named(&s, &dir, "IMG_0001.DNG"), id_named(&s, &dir, "img_0001.jpg"));
    let smart = s.execute("album.createSmart", &json!({"name": "To do", "rules": {"edited": false}})).unwrap()["id"].as_u64().unwrap();
    let mut tally = lightcraft_catalog::tally::AlbumTally::of(&s.catalog);
    let in_smart = |t: &lightcraft_catalog::tally::AlbumTally| t.counts()[&lightcraft_catalog::AlbumId(smart)];
    let before = in_smart(&tally);
    s.filter.edited = Some(false);
    assert!(s.visible_cloned().contains(&raw));
    s.selection = crate::Selection::single(raw);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let shown = s.visible_cloned();
    assert!(!shown.contains(&raw) && !shown.contains(&jpg), "{shown:?}");
    assert!(tally.update(&s.catalog), "one edit is followed");
    assert_eq!(in_smart(&tally), before - 1);
    assert_eq!(in_smart(&lightcraft_catalog::tally::AlbumTally::of(&s.catalog)), before - 1);
    s.filter.edited = Some(true);
    assert_eq!(s.visible_cloned(), vec![raw]);
    s.filter = Default::default();
    s.execute("photo.rate", &json!({"ids": [raw.0], "rating": 4})).unwrap();
    s.filter.rating_op = lightcraft_catalog::RatingOp::Exactly;
    let unrated = s.visible_cloned();
    assert!(!unrated.contains(&raw) && !unrated.contains(&jpg), "{unrated:?}");
    // expanded, each file is a photo of its own again
    s.execute("stack.expandAll", &json!({})).unwrap();
    assert!(s.visible_cloned().contains(&jpg));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw that moved away from a JPEG new in the same run leaves the stack the import made of the two.
#[test]
fn a_raw_moved_away_from_a_new_jpeg_is_not_left_stacked_with_it() {
    let dir = temp_dir("sync-apart");
    let (old, new) = (dir.join("old"), dir.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    write_raw(&old.join("DSC_0001.DNG"));
    let mut s = Session::new().with_fs();
    s.execute("library.preferences", &json!({"import": {"pairRawJpeg": true}})).unwrap();
    import(&mut s, &dir, json!({}));
    std::fs::rename(old.join("DSC_0001.DNG"), new.join("DSC_0001.DNG")).unwrap();
    write_jpeg(&old.join("DSC_0001.JPG"), 32);
    let r = s.execute("folder.synchronize", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!((&r["relinked"], &r["imported"]), (&json!(1), &json!(1)), "{r}");
    assert!(r.get("paired").is_none(), "no pair is left to report: {r}");
    assert_eq!(s.catalog.stacks().count(), 0);
    assert_eq!(s.visible_cloned().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// In a view that keeps no list of its own (Recently Added), a selected JPEG gives way to its raw all the same.
#[test]
fn stacking_moves_the_selection_in_recently_added_too() {
    let dir = shoot("recent");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({}));
    let (raw, jpg) = (id_named(&s, &dir, "IMG_0001.DNG"), id_named(&s, &dir, "img_0001.jpg"));
    s.source = crate::LibrarySource::RecentlyAdded;
    s.selection = crate::Selection::single(jpg);
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!((s.selection.ids.clone(), s.selection.active), (vec![raw], Some(raw)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pair whose raw the same run removes, as its file is gone, is not reported.
#[test]
fn a_pair_that_loses_its_missing_raw_in_the_same_synchronize_is_not_reported() {
    let dir = temp_dir("sync-removed");
    write_raw(&dir.join("DSC_0001.DNG"));
    let mut s = Session::new().with_fs();
    s.execute("library.preferences", &json!({"import": {"pairRawJpeg": true}})).unwrap();
    import(&mut s, &dir, json!({}));
    std::fs::remove_file(dir.join("DSC_0001.DNG")).unwrap();
    write_jpeg(&dir.join("DSC_0001.JPG"), 33);
    let r = s.execute("folder.synchronize", &json!({"path": dir.to_string_lossy(), "removeMissing": true})).unwrap();
    assert_eq!((&r["imported"], &r["removed"]), (&json!(1), &json!(1)), "{r}");
    assert!(r.get("paired").is_none() && s.catalog.stacks().count() == 0, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the raw's file is missing, the JPEG is the only picture of the two that opens: it stays.
#[test]
fn deleting_the_jpegs_of_pairs_keeps_the_jpeg_of_a_missing_raw() {
    let dir = shoot("delete-jpegs-missing");
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    let (raw, jpg) = (id_named(&s, &dir, "IMG_0001.DNG"), id_named(&s, &dir, "img_0001.jpg"));
    std::fs::remove_file(dir.join("IMG_0001.DNG")).unwrap();
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap(), json!({"changed": 0, "kept": 1}));
    assert!(!s.catalog.photo(jpg).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pair in `dir`, stacked, with a Trash that is a folder beside it.
fn pair_in(dir: &Path) -> (Session, PhotoId, PhotoId) {
    std::fs::create_dir_all(dir).unwrap();
    write_raw(&dir.join("DSC_0001.DNG"));
    write_jpeg(&dir.join("DSC_0001.JPG"), 40);
    let mut s = Session::new().with_fs();
    s.trash = super::trash::folder_trash(&dir.join("bin"));
    s.execute("library.import", &json!({"paths": [dir.join("DSC_0001.DNG"), dir.join("DSC_0001.JPG")], "pairRawJpeg": true})).unwrap();
    let (raw, jpg) = (id_named(&s, dir, "DSC_0001.DNG"), id_named(&s, dir, "DSC_0001.JPG"));
    (s, raw, jpg)
}

/// Move `jpg`'s file to the Trash as the answer to Delete JPEGs, Keep Raws does, with `between` run once the files have
/// been surveyed and before they move.
fn trash_keeping_raws(s: &mut Session, jpg: PhotoId, between: impl FnOnce()) -> crate::Result<Value> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let reviewed = s.pair_jpegs_to_ask_about(&json!({"ids": [jpg.0]})).unwrap();
    let plan = crate::trash_job::TrashPlan::new(s, &[jpg], "photo.trashFiles").unwrap().keeping_raws(reviewed);
    let survey = plan.survey(&cancel, None);
    between();
    let work = plan.work(s, survey, &Default::default(), &cancel, None).unwrap();
    s.finish_trash(work, "photo.trashFiles")
}

/// A raw whose file went since it was last looked at keeps its JPEG, also when the deletion is redone.
#[test]
fn a_raw_file_that_went_since_it_was_looked_at_keeps_its_jpeg() {
    let dir = temp_dir("raw-gone");
    let (mut s, raw, jpg) = pair_in(&dir);
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap()["changed"], 1);
    s.execute("edit.undo", &json!({})).unwrap();
    std::fs::remove_file(dir.join("DSC_0001.DNG")).unwrap();
    assert!(s.execute("edit.redo", &json!({})).is_err());
    assert!(!s.catalog.photo(jpg).unwrap().deleted);
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap(), json!({"changed": 0, "kept": 1}));
    assert!(!s.catalog.photo(jpg).unwrap().deleted);
    // with the raw back, the redo goes through
    write_raw(&dir.join("DSC_0001.DNG"));
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(s.catalog.photo(jpg).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A JPEG's file goes to the Trash for Delete JPEGs, Keep Raws only if the raw still opens when it would go, and the
/// same holds when that is redone.
#[test]
fn trashing_the_jpeg_of_a_pair_looks_at_the_raw_as_the_file_goes() {
    let dir = temp_dir("trash-raw-gone");
    let (mut s, _, jpg) = pair_in(&dir);
    let (raw_file, jpg_file) = (dir.join("DSC_0001.DNG"), dir.join("DSC_0001.JPG"));
    let said = trash_keeping_raws(&mut s, jpg, || std::fs::remove_file(&raw_file).unwrap()).unwrap_err().to_string();
    assert!(jpg_file.exists() && s.catalog.photo(jpg).is_some(), "{said}");
    assert!(said.contains("raw"), "it says why: {said}");

    write_raw(&raw_file);
    let r = trash_keeping_raws(&mut s, jpg, || {}).unwrap();
    assert!(!jpg_file.exists() && s.catalog.photo(jpg).is_none(), "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    std::fs::remove_file(&raw_file).unwrap();
    assert!(s.execute("edit.redo", &json!({})).is_err());
    assert!(jpg_file.exists() && s.catalog.photo(jpg).is_some());

    // and when the raw goes after the redo was accepted, before the file is moved (the app moves it on another thread)
    write_raw(&raw_file);
    let (redone, files) = s.execute_trash_history_apart("edit.redo", &json!({}));
    redone.unwrap();
    std::fs::remove_file(&raw_file).unwrap();
    let said = files.expect("files to move").run().finish(&mut s).unwrap_or_default();
    assert!(jpg_file.exists() && said.contains("raw"), "{said}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(jpg_file.exists() && s.catalog.photo(jpg).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The second question, about erasing a file on a disk without a Trash, keeps to it too.
#[test]
fn erasing_the_jpeg_of_a_pair_looks_at_the_raw_again() {
    let root = temp_dir("erase-raw-gone");
    let dir = root.join("nas");
    let (mut s, _, jpg) = pair_in(&dir);
    let r = trash_keeping_raws(&mut s, jpg, || {}).unwrap();
    assert_eq!(r["noTrash"], json!([jpg.0]), "{r}");
    std::fs::remove_file(dir.join("DSC_0001.DNG")).unwrap();
    let r = s.execute("photo.trashFiles", &json!({"ids": [jpg.0], "noTrash": "delete", "retryOf": r["retryOf"]}));
    assert!(r.is_err() && dir.join("DSC_0001.JPG").exists() && s.catalog.photo(jpg).is_some(), "{r:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Synchronize Folder takes apart a pair that a move ends, whether or not the preference asks it to make pairs.
#[test]
fn a_move_that_ends_a_pair_unstacks_it_with_the_preference_off() {
    let dir = temp_dir("sync-apart-off");
    let (old, new) = (dir.join("old"), dir.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    write_raw(&old.join("DSC_0001.DNG"));
    write_jpeg(&old.join("DSC_0001.JPG"), 41);
    let mut s = Session::new().with_fs();
    import(&mut s, &dir, json!({"pairRawJpeg": true}));
    std::fs::rename(old.join("DSC_0001.DNG"), new.join("DSC_0001.DNG")).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!(r["relinked"], 1, "{r}");
    assert_eq!((s.catalog.stacks().count(), s.visible_cloned().len()), (0, 2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A flat copy puts two cards' files of one name side by side: taken at different moments, they are two photos, while a
/// camera's own two files copied the same way are a pair.
#[test]
fn a_flat_copy_does_not_pair_two_cards_files_of_one_name() {
    let root = temp_dir("two-cards");
    let (a, b, to) = (root.join("card-a"), root.join("card-b"), root.join("to"));
    for d in [&a, &b, &to] {
        std::fs::create_dir_all(d).unwrap();
    }
    let hour = std::time::Duration::from_secs(3600);
    let start = std::time::UNIX_EPOCH + 500_000 * hour;
    let dated = |path: &Path, at: std::time::SystemTime| std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
    for (path, at) in [(a.join("DSC_0001.DNG"), start), (b.join("DSC_0001.JPG"), start + hour)] {
        if path.extension().is_some_and(|x| x == "DNG") {
            write_raw(&path);
        } else {
            write_jpeg(&path, 50);
        }
        dated(&path, at);
    }
    write_raw_n(&a.join("DSC_0002.DNG"), 1);
    write_jpeg(&a.join("DSC_0002.JPG"), 51);
    dated(&a.join("DSC_0002.DNG"), start);
    dated(&a.join("DSC_0002.JPG"), start);
    let mut s = Session::new().with_fs();
    let paths = json!([a, b]);
    let r =
        s.execute("library.import", &json!({"paths": paths, "mode": "copy", "destination": to, "organize": "flat", "pairRawJpeg": true})).unwrap();
    assert_eq!((r["imported"].as_array().map(Vec::len), &r["paired"]), (Some(4), &json!(1)), "{r}");
    let r = s.execute("photo.deletePairJpegs", &json!({"ids": s.catalog.photos().map(|p| p.id.0).collect::<Vec<_>>()})).unwrap();
    assert_eq!(r["changed"], 1, "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Deleting what a view lists takes only the files of a pair that the view lists: the healthy partner of a missing file
/// is not in Missing Photos, so it stays.
#[test]
fn deleting_in_missing_photos_leaves_the_healthy_partner() {
    for gone in ["DSC_0001.DNG", "DSC_0001.JPG"] {
        let dir = temp_dir("missing-view");
        let (mut s, raw, jpg) = pair_in(&dir);
        std::fs::remove_file(dir.join(gone)).unwrap();
        s.source = crate::LibrarySource::Missing;
        let listed = s.visible_cloned();
        let (missing, healthy) = if gone.ends_with("DNG") { (raw, jpg) } else { (jpg, raw) };
        assert_eq!(listed, vec![missing], "{gone}");
        s.selection = crate::Selection::single(missing);
        s.execute("photo.trashFiles", &json!({})).unwrap();
        assert!(s.catalog.photo(missing).is_none() && s.catalog.photo(healthy).is_some(), "{gone}");
        assert!(dir.join("DSC_0001.DNG").exists() || dir.join("DSC_0001.JPG").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Move Files to Trash from a command takes the same files as Delete: both of a collapsed pair, only those named
/// outright.
#[test]
fn trashing_a_selected_collapsed_pair_takes_both_files() {
    let dir = temp_dir("trash-both");
    let (mut s, raw, jpg) = pair_in(&dir);
    s.selection = crate::Selection::single(raw);
    assert_eq!(s.execute("photo.trashFiles", &json!({})).unwrap()["trashed"], 2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.execute("photo.trashFiles", &json!({"ids": [raw.0]})).unwrap()["trashed"], 1);
    assert!(s.catalog.photo(jpg).is_some() && dir.join("DSC_0001.JPG").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file at the raw's path that is not the raw the library recorded does not stand in for the JPEG: not for Recently
/// Deleted, the Trash, or erasing on retry.
#[test]
fn another_file_at_the_raws_path_keeps_the_jpeg() {
    let root = temp_dir("raw-replaced");
    let dir = root.join("nas");
    let (mut s, raw, jpg) = pair_in(&dir);
    let (raw_file, jpg_file) = (dir.join("DSC_0001.DNG"), dir.join("DSC_0001.JPG"));
    let original = std::fs::read(&raw_file).unwrap();
    let refused = trash_keeping_raws(&mut s, jpg, || {}).unwrap();
    assert_eq!(refused["noTrash"], json!([jpg.0]), "{refused}");
    // another size, and the same size with other bytes
    for replaced in [b"not a raw".to_vec(), vec![7; original.len()]] {
        std::fs::write(&raw_file, &replaced).unwrap();
        assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap(), json!({"changed": 0, "kept": 1}));
        assert!(trash_keeping_raws(&mut s, jpg, || {}).is_err());
        let r = s.execute("photo.trashFiles", &json!({"ids": [jpg.0], "noTrash": "delete", "retryOf": refused["retryOf"]}));
        assert!(r.is_err() && jpg_file.exists(), "{r:?}");
    }
    std::fs::write(&raw_file, original).unwrap();
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap()["changed"], 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// Replace the library's raw of the pair in `dir` with another raw of the same name, as removing one and adding the
/// other would.
fn substitute_raw(s: &mut Session, dir: &Path, raw: PhotoId) {
    let mut other = lightcraft_catalog::Photo::clone(s.catalog.photo(raw).unwrap());
    other.id = s.catalog.alloc_photo_id();
    other.file_name = "DSC_0001.DNG".into();
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: raw }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(other) }).unwrap();
    write_raw_n(&dir.join("DSC_0001.DNG"), 9);
    let hash = crate::cmd::missing::file_hash(&dir.join("DSC_0001.DNG").to_string_lossy()).unwrap();
    let id = s.catalog.photos().find(|p| p.kind == MediaKind::Raw).unwrap().id;
    let mut found = lightcraft_catalog::Photo::clone(s.catalog.photo(id).unwrap());
    found.content_hash = Some(hash);
    found.file_size = std::fs::metadata(dir.join("DSC_0001.DNG")).unwrap().len();
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(found) }).unwrap();
}

/// The JPEG goes for the raw that was reviewed, or not at all: another raw of the same name, sound as it is, does not
/// take its place between the question and the answer, nor at a redo.
#[test]
fn another_raw_of_the_same_name_does_not_stand_in_for_the_reviewed_one() {
    let dir = temp_dir("raw-substituted");
    let (mut s, raw, jpg) = pair_in(&dir);
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap()["changed"], 1);
    s.execute("edit.undo", &json!({})).unwrap();
    let asked = json!({"ids": [jpg.0], "reviewed": [[jpg.0, raw.0]]});
    let said = trash_keeping_raws(&mut s, jpg, || {});
    assert!(said.is_ok(), "{said:?}");
    s.execute("edit.undo", &json!({})).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let reviewed = s.pair_jpegs_to_ask_about(&json!({"ids": [jpg.0]})).unwrap();
    let plan = crate::trash_job::TrashPlan::new(&s, &[jpg], "photo.trashFiles").unwrap().keeping_raws(reviewed);
    let survey = plan.survey(&cancel, None);
    substitute_raw(&mut s, &dir, raw);
    let work = plan.work(&s, survey, &Default::default(), &cancel, None).unwrap();
    assert!(s.finish_trash(work, "photo.trashFiles").is_err() && dir.join("DSC_0001.JPG").exists());
    assert_eq!(s.execute("photo.deletePairJpegs", &asked).unwrap(), json!({"changed": 0, "kept": 1}));
    assert!(s.execute("edit.redo", &json!({})).is_err());
    assert!(!s.catalog.photo(jpg).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw added from its headers has no content hash: it stands in only with the date seen then and raw data that
/// decodes now.
#[test]
fn a_raw_without_a_hash_is_decoded_before_its_jpeg_goes() {
    let dir = temp_dir("unhashed");
    let (mut s, raw, jpg) = pair_in(&dir);
    let file = dir.join("DSC_0001.DNG");
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    let mut p = lightcraft_catalog::Photo::clone(s.catalog.photo(raw).unwrap());
    p.content_hash = None;
    p.header_probe_source = Some(Box::new(lightcraft_catalog::HeaderProbeSource {
        path: file.to_string_lossy().to_string(),
        modified: modified.duration_since(std::time::UNIX_EPOCH).unwrap(),
    }));
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: raw }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let original = std::fs::read(&file).unwrap();
    let write = |bytes: &[u8]| {
        std::fs::write(&file, bytes).unwrap();
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    };
    write(&vec![7; original.len()]);
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [jpg.0]})).unwrap(), json!({"changed": 0, "kept": 1}));
    write(&original);
    assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [jpg.0]})).unwrap()["changed"], 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw whose file is exactly the one recorded may still be one that this version can't decode: its JPEG is the only
/// picture of the two. It stays, also when the raws are read ahead, and on a disk without a Trash nothing offers to erase it.
#[test]
fn a_raw_that_does_not_decode_keeps_its_jpeg() {
    let root = temp_dir("undecodable");
    for folder in ["card", "nas"] {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let (raw_file, jpg_file) = (dir.join("GOPR0001.DNG"), dir.join("GOPR0001.JPG"));
        std::fs::write(&raw_file, crate::files::tests::gopro_vc5_dng()).unwrap();
        write_jpeg(&jpg_file, 70);
        let mut s = Session::new().with_fs();
        s.trash = super::trash::folder_trash(&root.join("bin"));
        s.execute("library.import", &json!({"paths": [raw_file, jpg_file], "pairRawJpeg": true})).unwrap();
        let (raw, jpg) = (id_named(&s, &dir, "GOPR0001.DNG"), id_named(&s, &dir, "GOPR0001.JPG"));
        let p = s.catalog.photo(raw).unwrap();
        assert!(p.develops_raw() && p.content_hash.is_some(), "nothing recorded says that it does not decode");
        assert_eq!(s.pair_jpegs_to_ask_about(&json!({"ids": [raw.0]})).unwrap().len(), 1);

        assert_eq!(s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap(), json!({"changed": 0, "kept": 1}));
        let (raws, _) = s.raws_to_read("photo.deletePairJpegs", &json!({"ids": [raw.0]})).expect("one raw to read");
        assert!(crate::check_raws(raws, &Default::default(), &|_, _, _| {}).is_empty());
        // (a disk without a Trash is reported as `noTrash`, which is what the Erase question is about)
        let said = trash_keeping_raws(&mut s, jpg, || {}).expect_err("no JPEG went, and none may be erased").to_string();
        assert!(said.contains("raw"), "it says why: {said}");
        assert!(jpg_file.exists() && s.catalog.photo(jpg).is_some_and(|p| !p.deleted), "{folder}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// What was read ahead of a command counts only while the raw's file is untouched, and only for the raws that were read.
#[test]
fn a_raw_written_after_it_was_read_keeps_its_jpeg() {
    let dir = temp_dir("written-after-read");
    let (mut s, raw, jpg) = pair_in(&dir);
    let (raws, params) = s.raws_to_read("photo.deletePairJpegs", &json!({"ids": [raw.0]})).expect("one raw to read");
    let read = crate::check_raws(raws, &Default::default(), &|_, _, _| {});
    assert_eq!(read.len(), 1);
    let delete = |s: &mut Session, read: Vec<crate::KeptRaw>| {
        s.set_checked_raws(Some(read));
        let r = s.execute("photo.deletePairJpegs", &params).unwrap();
        s.set_checked_raws(None);
        r
    };
    assert_eq!(delete(&mut s, Vec::new()), json!({"changed": 0, "kept": 1}), "a raw nobody read");
    // the same bytes again: it may have been anything meanwhile
    let bytes = std::fs::read(dir.join("DSC_0001.DNG")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(dir.join("DSC_0001.DNG"), bytes).unwrap();
    assert_eq!(delete(&mut s, read), json!({"changed": 0, "kept": 1}));
    assert!(!s.catalog.photo(jpg).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw and an unrelated JPEG of its name, grouped by hand: the hidden JPEG is not in what Delete and Move Files to Trash
/// take, also where files are erased for good.
#[test]
fn deleting_a_raw_grouped_by_hand_leaves_the_unrelated_jpeg() {
    let root = temp_dir("by-hand");
    // (the test Trash has no place for files under `nas`)
    let dir = root.join("nas");
    std::fs::create_dir_all(&dir).unwrap();
    let (raw_file, jpg_file) = (dir.join("DSC_0001.DNG"), dir.join("DSC_0001.JPG"));
    write_raw(&raw_file);
    write_jpeg(&jpg_file, 60);
    let hour = std::time::Duration::from_secs(3600);
    for (path, at) in [(&raw_file, 500_000 * hour), (&jpg_file, 500_003 * hour)] {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(std::time::UNIX_EPOCH + at).unwrap();
    }
    let mut s = Session::new().with_fs();
    s.trash = super::trash::folder_trash(&root.join("bin"));
    s.execute("library.import", &json!({"paths": [raw_file, jpg_file]})).unwrap();
    let (raw, jpg) = (id_named(&s, &dir, "DSC_0001.DNG"), id_named(&s, &dir, "DSC_0001.JPG"));
    s.execute("stack.group", &json!({"ids": [raw.0, jpg.0]})).unwrap();
    s.execute("stack.collapseAll", &json!({})).unwrap();
    assert_eq!(s.visible_cloned(), vec![raw]);
    s.selection = crate::Selection::single(raw);

    s.execute("photo.delete", &json!({})).unwrap();
    assert!(s.catalog.photo(raw).unwrap().deleted && !s.catalog.photo(jpg).unwrap().deleted);
    s.execute("edit.undo", &json!({})).unwrap();
    s.selection = crate::Selection::single(raw);
    let r = s.execute("photo.trashFiles", &json!({"noTrash": "delete"})).unwrap();
    assert_eq!((r["erased"].as_u64(), raw_file.exists()), (Some(1), false), "{r}");
    assert!(jpg_file.exists() && s.catalog.photo(jpg).is_some_and(|p| !p.deleted), "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The JPEG's file comes back from the Trash when its raw left the library while the file moved, and the photo stays. A
/// pair that is still whole goes, and its Redo asks for its own raw alone.
#[test]
fn a_raw_deleted_from_the_library_while_its_jpeg_moves_brings_the_jpeg_back() {
    let dir = temp_dir("raw-record-gone");
    let (mut s, raw, jpg) = pair_in(&dir);
    write_raw_n(&dir.join("DSC_0002.DNG"), 2);
    write_jpeg(&dir.join("DSC_0002.JPG"), 61);
    s.execute("library.import", &json!({"paths": [dir.join("DSC_0002.DNG"), dir.join("DSC_0002.JPG")], "pairRawJpeg": true})).unwrap();
    let other = id_named(&s, &dir, "DSC_0002.JPG");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let jpegs = [jpg, other];
    let reviewed = s.pair_jpegs_to_ask_about(&json!({"ids": [jpg.0, other.0]})).unwrap();
    let plan = crate::trash_job::TrashPlan::new(&s, &jpegs, "photo.trashFiles").unwrap().keeping_raws(reviewed);
    let survey = plan.survey(&cancel, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
    assert!(!dir.join("DSC_0001.JPG").exists());
    s.execute("photo.delete", &json!({"ids": [raw.0]})).unwrap();
    let r = s.finish_trash(work, "photo.trashFiles").unwrap();
    assert_eq!((&r["removed"], &r["failed"][0]["id"]), (&json!(1), &json!(jpg.0)), "{r}");
    assert!(r["failed"][0]["why"].as_str().is_some_and(|why| why.contains("raw")), "{r}");
    assert!(dir.join("DSC_0001.JPG").exists() && s.catalog.photo(jpg).is_some_and(|p| !p.deleted), "{r}");
    assert!(!dir.join("DSC_0002.JPG").exists() && s.catalog.photo(other).is_none(), "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.redo_kept_raws().map(|raws| raws.iter().map(|k| k.jpeg).collect::<Vec<_>>()), Some(vec![other]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Checking many reviewed pairs looks through the library as often as checking one: at the question's answer, in the
/// Trash job, and at Redo.
#[test]
fn checking_reviewed_pairs_looks_through_the_library_once_for_all() {
    let scans = |pairs: u8| {
        let dir = temp_dir(&format!("scans-{pairs}"));
        for n in 0..pairs {
            write_raw_n(&dir.join(format!("DSC_{n}.DNG")), n);
            write_jpeg(&dir.join(format!("DSC_{n}.JPG")), n);
        }
        let mut s = Session::new().with_fs();
        s.trash = super::trash::folder_trash(&dir.join("bin"));
        import(&mut s, &dir, json!({"pairRawJpeg": true}));
        let jpegs: Vec<PhotoId> = s.catalog.photos().filter(|p| p.kind == MediaKind::Image).map(|p| p.id).collect();
        let reviewed = s.pair_jpegs_to_ask_about(&json!({"ids": jpegs})).unwrap();
        assert_eq!(reviewed.len(), usize::from(pairs));
        let counted = |s: &mut Session, step: &mut dyn FnMut(&mut Session)| {
            let before = crate::kept_raw::PAIR_SCANS.get();
            step(s);
            crate::kept_raw::PAIR_SCANS.get() - before
        };
        let answer = counted(&mut s, &mut |s| assert!(crate::KeptRaw::all_in_library(s, &reviewed)));
        let trash = counted(&mut s, &mut |s| {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let plan = crate::trash_job::TrashPlan::new(s, &jpegs, "photo.trashFiles").unwrap().keeping_raws(reviewed.clone());
            let survey = plan.survey(&cancel, None);
            let work = plan.work(s, survey, &Default::default(), &cancel, None).unwrap();
            assert_eq!(s.finish_trash(work, "photo.trashFiles").unwrap()["removed"], pairs);
        });
        s.execute("edit.undo", &json!({})).unwrap();
        let redo = counted(&mut s, &mut |s| {
            assert!(s.redo_kept_raws().is_some());
            s.execute("edit.redo", &json!({})).unwrap();
        });
        let _ = std::fs::remove_dir_all(&dir);
        [answer, trash, redo]
    };
    let one = scans(1);
    assert!(one.iter().all(|n| *n > 0), "{one:?}");
    assert_eq!(scans(5), one);
}

/// The JPEG that holds the only edits is the picture the pair shows, so Edited finds it, also once a raw that showed only
/// its preview decodes. With both edited the raw is on top.
#[test]
fn a_jpeg_with_the_only_edits_is_on_top_of_its_pair() {
    let (mut s, dir, raw, jpg) = pair_with_preview_only_raw("jpeg-edited-top");
    let edit = |s: &mut Session, id: PhotoId| {
        s.selection = crate::Selection::single(id);
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    };
    edit(&mut s, jpg);
    s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap();
    assert!(s.catalog.photo(raw).unwrap().develops_raw());
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![jpg, raw]);
    s.execute("stack.ungroup", &json!({"ids": [raw.0]})).unwrap();
    s.execute("stack.keepRawJpegPairs", &json!({"on": true})).unwrap();
    s.filter.edited = Some(true);
    assert_eq!(s.visible_cloned(), vec![jpg]);
    s.filter = Default::default();

    s.execute("stack.ungroup", &json!({"ids": [raw.0]})).unwrap();
    edit(&mut s, raw);
    s.execute("stack.rawJpegPairs", &json!({"all": true})).unwrap();
    assert_eq!(s.catalog.stack_of(raw).unwrap().photos, vec![raw, jpg]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Delete JPEGs, Keep Raws leaves a JPEG that holds edits or a saved version, whatever is on top and whether or not the
/// raw is edited too, and counts it as kept. One edited while the question or the files' move is under way stays as well.
#[test]
fn a_jpeg_with_edits_of_its_own_is_kept() {
    let dir = temp_dir("jpeg-edited-kept");
    let (mut s, raw, jpg) = pair_in(&dir);
    let delete = |s: &mut Session| s.execute("photo.deletePairJpegs", &json!({"ids": [raw.0]})).unwrap();
    let on = |s: &mut Session, id: PhotoId, command: &str, params: Value| {
        s.selection = crate::Selection::single(id);
        s.execute(command, &params).unwrap();
    };
    let exposure = json!({"control": "light.exposure", "value": 1.0});
    // (stacked before the edit, so the raw is on top)
    s.execute("stack.expandAll", &json!({})).unwrap();
    on(&mut s, jpg, "develop.set", exposure.clone());
    assert_eq!(delete(&mut s), json!({"changed": 0, "kept": 1}));
    assert!(s.pair_jpegs_to_ask_about(&json!({"ids": [raw.0]})).unwrap().is_empty(), "the question does not count it");
    on(&mut s, raw, "develop.set", exposure.clone());
    assert_eq!(delete(&mut s), json!({"changed": 0, "kept": 1}), "both edited");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    on(&mut s, jpg, "version.create", json!({"name": "Mine"}));
    assert_eq!(delete(&mut s), json!({"changed": 0, "kept": 1}), "a saved version");
    s.execute("edit.undo", &json!({})).unwrap();

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let reviewed = s.pair_jpegs_to_ask_about(&json!({"ids": [jpg.0]})).unwrap();
    assert_eq!(reviewed.len(), 1);
    let plan = crate::trash_job::TrashPlan::new(&s, &[jpg], "photo.trashFiles").unwrap().keeping_raws(reviewed.clone());
    let survey = plan.survey(&cancel, None);
    let work = plan.resolve(&s, survey).unwrap().work_real(&cancel, None);
    assert!(!dir.join("DSC_0001.JPG").exists());
    on(&mut s, jpg, "develop.set", exposure);
    assert!(!crate::KeptRaw::all_in_library(&s, &reviewed), "the question is out of date");
    let said = s.finish_trash(work, "photo.trashFiles").unwrap_err().to_string();
    assert!(said.contains("edited"), "{said}");
    assert!(dir.join("DSC_0001.JPG").exists() && s.catalog.photo(jpg).is_some_and(|p| p.is_edited()));

    // without edits it goes, and Undo brings it back
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(delete(&mut s), json!({"changed": 1, "kept": 0}));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.catalog.photo(jpg).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With the preference on, the pairs among photos that join My Photos from Local, come back from Recently Deleted, or are
/// duplicated, are stacked as an import's are, in the same undo step. With it off they are not.
#[test]
fn pairs_that_join_or_come_back_to_the_library_are_stacked() {
    for on in [true, false] {
        let dir = temp_dir(if on { "joining" } else { "joining-off" });
        write_raw(&dir.join("DSC_0001.DNG"));
        write_jpeg(&dir.join("DSC_0001.JPG"), 80);
        let mut s = Session::new().with_fs();
        s.execute("stack.keepRawJpegPairs", &json!({"on": on})).unwrap();
        s.execute("library.browse", &json!({"path": dir.to_string_lossy()})).unwrap();
        let (raw, jpg) = (id_named(&s, &dir, "DSC_0001.DNG"), id_named(&s, &dir, "DSC_0001.JPG"));
        let ids = json!({"ids": [raw.0, jpg.0]});
        assert_eq!(s.catalog.stacks().count(), 0, "browsing groups nothing");
        for command in ["photo.addToLibrary", "photo.restore"] {
            if command == "photo.restore" {
                s.execute("photo.delete", &ids).unwrap();
                assert_eq!(s.catalog.stacks().count(), 0);
            }
            let steps = s.undo.len();
            let r = s.execute(command, &ids).unwrap();
            let paired = |s: &Session| s.catalog.stack_of(raw).map(|st| st.photos.clone()) == Some(vec![raw, jpg]);
            assert_eq!((paired(&s), r.get("paired")), (on, on.then_some(&json!(1))), "{command}: {r}");
            assert_eq!(s.undo.len(), steps + 1, "{command}");
            s.execute("edit.undo", &json!({})).unwrap();
            let out = s.catalog.photo(jpg).is_some_and(|p| p.local || p.deleted) && s.catalog.photo(raw).is_some_and(|p| p.local || p.deleted);
            assert!(out && s.catalog.stacks().count() == 0, "{command}");
            s.execute("edit.redo", &json!({})).unwrap();
            assert_eq!(paired(&s), on, "{command}");
        }
        let (stacks, steps) = (s.catalog.stacks().count(), s.undo.len());
        s.selection = crate::Selection { ids: vec![raw, jpg], active: Some(raw) };
        s.execute("photo.duplicate", &ids).unwrap();
        assert_eq!((s.catalog.stacks().count(), s.undo.len()), (stacks + usize::from(on), steps + 1));
        // a pair somebody took apart stays apart: Restore of photos that are not deleted brings nothing back
        if on {
            s.selection = crate::Selection::single(raw);
            s.execute("stack.ungroup", &ids).unwrap();
            s.execute("photo.restore", &ids).unwrap();
            assert!(s.catalog.stack_of(raw).is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A raw nobody had the time to read is counted apart from one that cannot stand in, read in place or ahead, and the
/// refused Redo does not call it changed.
#[test]
fn raws_that_were_not_checked_in_time_are_told_apart() {
    let dir = temp_dir("not-checked");
    let (mut s, raw, jpg) = pair_in(&dir);
    let ids = json!({"ids": [raw.0]});
    let in_no_time = |s: &mut Session, command: &str| {
        crate::kept_raw::TEST_TOTAL_WAIT.set(Some(std::time::Duration::ZERO));
        let r = s.execute(command, &ids);
        crate::kept_raw::TEST_TOTAL_WAIT.set(None);
        r
    };
    let not_checked = json!({"changed": 0, "kept": 0, "notChecked": 1});
    assert_eq!(in_no_time(&mut s, "photo.deletePairJpegs").unwrap(), not_checked);
    let (raws, params) = s.raws_to_read("photo.deletePairJpegs", &ids).expect("one raw to read");
    let read = crate::check_raws(raws, &std::sync::atomic::AtomicBool::new(true), &|_, _, _| {});
    s.set_checked_raws(Some(read));
    let r = s.execute("photo.deletePairJpegs", &params).unwrap();
    s.set_checked_raws(None);
    assert_eq!(r, not_checked);
    assert!(!s.catalog.photo(jpg).unwrap().deleted);

    // with the time, the next run goes on
    assert_eq!(s.execute("photo.deletePairJpegs", &ids).unwrap(), json!({"changed": 1, "kept": 0}));
    s.execute("edit.undo", &json!({})).unwrap();
    let late = in_no_time(&mut s, "edit.redo").unwrap_err().to_string();
    std::fs::remove_file(dir.join("DSC_0001.DNG")).unwrap();
    let gone = s.execute("edit.redo", &json!({})).unwrap_err().to_string();
    assert!(late.contains("not checked") && !gone.contains("not checked"), "{late} / {gone}");
    assert!(!s.catalog.photo(jpg).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}
