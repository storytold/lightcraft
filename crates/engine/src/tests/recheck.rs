//! Issue #662: preview-only raws are rechecked when a library opens with another app or decoder version.

use std::path::PathBuf;

use lightcraft_catalog::{APP_VERSION, Op, PhotoId};
use serde_json::json;

use crate::Session;
use crate::cmd::recheck;
use crate::files::tests::cr3_with_preview;

/// A version other than this build's: the flag was set by an older (or newer) LightCraft.
const OTHER: &str = "0.5.0";

struct Lib {
    s: Session,
    dir: super::TestDir,
    lib: PathBuf,
    file: PathBuf,
    id: PhotoId,
}

/// A library with one preview-only CR3, its flag stamped by [`OTHER`] as a library saved by
/// another version would be.
fn library(name: &str) -> Lib {
    let dir = super::TestDir::new(&format!("recheck-{name}"));
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let file = files.join("IMG_0001.cr3");
    std::fs::write(&file, cr3_with_preview(96, 64)).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(p.preview_only.is_some() && !p.preview_only_stale(), "just imported: decided by this version");
    s.apply_system(Op::SetContent {
        id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: p.content_hash.clone(),
        preview_only: p.preview_only.clone(),
        preview_checked: OTHER.into(),
    })
    .unwrap();
    assert!(s.catalog.photo(id).unwrap().preview_only_stale());
    Lib { s, dir, lib, file, id }
}

#[test]
fn rechecking_a_header_probed_preview_only_raw_keeps_its_proxy_key() {
    let dir = super::TestDir::new("recheck-header-probed");
    let (lib, file) = (dir.join("lib"), dir.join("IMG_0001.cr3"));
    std::fs::write(&file, crate::files::tests::sparse_cr3_with_preview()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let opts = crate::import::ImportOptions { headers_only: true, ..Default::default() };
    let report = crate::import::import_with(&mut s, &[file.to_string_lossy().into_owned()], &opts).unwrap();
    let id = PhotoId(report.imported[0]);
    s.persist().unwrap();
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    assert!(photo.header_probe_source.is_some() && photo.content_hash.is_none() && photo.preview_only.is_some());
    s.apply_system(Op::SetContent {
        id,
        width: photo.width,
        height: photo.height,
        file_size: photo.file_size,
        content_hash: None,
        preview_only: photo.preview_only.clone(),
        preview_checked: OTHER.into(),
    })
    .unwrap();

    let key = crate::smart::file_name(s.catalog.photo(id).unwrap());
    let report = s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    let checked = s.catalog.photo(id).unwrap();
    assert_eq!(report["updated"], json!([id.0]));
    assert!(!checked.preview_only_stale());
    assert!(checked.content_hash.is_none());
    assert_eq!(crate::smart::file_name(checked), key);
}

fn decodable_now(x: &Lib) {
    std::fs::write(&x.file, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata::default())).unwrap();
}

/// The acceptance test: a stale flag on a file that decodes now is cleared without a manual
/// Reload, adds no undo step, leaves develop settings and history alone, and survives a reopen.
#[test]
fn stale_flag_on_a_file_that_decodes_now_is_cleared() {
    let mut x = library("decodes");
    x.s.execute("develop.set", &json!({"ids": [x.id.0], "control": "light.exposure", "value": 0.5})).unwrap();
    let before = x.s.catalog.photo(x.id).unwrap().clone();
    let undo = x.s.undo.len();
    decodable_now(&x);
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r, json!({"checked": 1, "updated": [x.id.0], "cleared": [x.id.0]}));
    let p = x.s.catalog.photo(x.id).unwrap().clone();
    assert_eq!(p.preview_only, None);
    assert_eq!(p.preview_checked, "", "the stamp goes with the flag");
    assert!(p.develops_raw());
    assert_eq!(x.s.undo.len(), undo, "not an undo step");
    assert_eq!(*p.develop, *before.develop);
    assert_eq!(p.history.len(), before.history.len());
    // journaled: a reopen keeps it
    x.s.persist().unwrap();
    x.s = Session::new().with_fs();
    x.s.open_library(&x.lib, false).unwrap();
    assert_eq!(x.s.catalog.photo(x.id).unwrap().preview_only, None);
}

/// Replacing the pixels must discard both a completed grouping and its old embeddings.
#[test]
fn recheck_invalidates_face_grouping_and_old_embeddings() {
    let mut x = library("face-cache");
    let rect = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.4 };
    let mut meta = x.s.catalog.photo(x.id).unwrap().meta.clone();
    meta.regions = vec![lightcraft_meta::Region { rect, kind: lightcraft_meta::RegionKind::Face, name: None, description: None }];
    x.s.commit("face", Op::SetMeta { id: x.id, meta: Box::new(meta) }).unwrap();
    x.s.faces.index.insert(x.id.0, &rect, vec![1.0, 0.0]);
    crate::face_groups::query(&mut x.s, &json!({}), 0.5).unwrap();
    assert!(x.s.faces.groups.is_some());
    decodable_now(&x);
    x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert!(x.s.faces.groups.is_none());
    assert!(!x.s.faces.index.contains(x.id.0, &rect));
}

#[test]
fn recheck_of_unchanged_content_preserves_face_data() {
    let mut x = library("face-cache-unchanged");
    let rect = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.4 };
    let mut meta = x.s.catalog.photo(x.id).unwrap().meta.clone();
    meta.regions = vec![lightcraft_meta::Region { rect, kind: lightcraft_meta::RegionKind::Face, name: None, description: None }];
    x.s.commit("face", Op::SetMeta { id: x.id, meta: Box::new(meta) }).unwrap();
    x.s.faces.index.insert(x.id.0, &rect, vec![1.0, 0.0]);
    crate::face_groups::query(&mut x.s, &json!({}), 0.5).unwrap();
    x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert!(x.s.faces.groups.is_some());
    assert!(x.s.faces.index.contains(x.id.0, &rect));
}

/// A file that still doesn't decode is stamped by this version (with the decoder's current
/// reason), so the next open doesn't probe it again.
#[test]
fn still_undecodable_file_gets_a_fresh_stamp_and_isnt_probed_again() {
    let mut x = library("still");
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r, json!({"checked": 1, "updated": [x.id.0], "cleared": []}));
    let p = x.s.catalog.photo(x.id).unwrap();
    assert!(p.preview_only.is_some());
    assert_eq!(p.preview_checked, APP_VERSION);
    assert_eq!(x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap()["checked"], 0);
    // `all` ignores stamps (testing a decoder build of the same version)
    assert_eq!(x.s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap()["checked"], 1);
}

/// A file that can't be read (unplugged drive) changes nothing and is tried again next time.
#[test]
fn missing_file_keeps_its_flag_and_stamp_and_is_retried() {
    let mut x = library("missing");
    std::fs::remove_file(&x.file).unwrap();
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r, json!({"checked": 1, "updated": [], "cleared": []}));
    let p = x.s.catalog.photo(x.id).unwrap();
    assert!(p.preview_only.is_some());
    assert_eq!(p.preview_checked, OTHER);
    // back again, and decodable now
    decodable_now(&x);
    assert_eq!(x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap()["cleared"], json!([x.id.0]));
}

/// A photo that changed between the probe and applying it (here: relinked) is left alone.
#[test]
fn photo_changed_while_probing_is_skipped() {
    let mut x = library("changed");
    let listed = recheck::stale(&mut x.s, false);
    assert_eq!(listed.iter().map(|i| i.id).collect::<Vec<_>>(), vec![x.id]);
    let probed = recheck::probe(&recheck::file_probe(&x.s).unwrap(), listed);
    decodable_now(&x);
    let other = x.dir.join("files").join("IMG_0001-moved.cr3");
    std::fs::write(&other, cr3_with_preview(96, 64)).unwrap();
    x.s.execute("photo.relink", &json!({"id": x.id.0, "path": other.to_string_lossy()})).unwrap();
    let relinked = x.s.catalog.photo(x.id).unwrap().clone();
    assert_eq!(recheck::apply(&mut x.s, probed).unwrap(), recheck::Rechecked::default());
    assert_eq!(*x.s.catalog.photo(x.id).unwrap().clone(), *relinked);
}

/// Virtual copies share the file: they follow the photo they were copied from.
#[test]
fn virtual_copies_follow_their_photo() {
    let mut x = library("copies");
    let r = x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    assert!(x.s.catalog.photo(copy).unwrap().preview_only.is_some());
    assert_eq!(recheck::stale(&mut x.s, true).len(), 1, "copies aren't probed on their own");
    decodable_now(&x);
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r["cleared"], json!([x.id.0, copy.0]));
    assert!(x.s.catalog.photo(copy).unwrap().develops_raw());
}

/// The recheck keeps every camera and lens name the catalog has, the original's too, when the file states new ones:
/// it adds no undo step, and an original that moved alone would leave its virtual copies a name it no longer shares.
/// A later Reload of only the original then gives the original and the copy that shared its names the new ones, and a
/// copy with names of its own keeps them (#4182).
#[test]
fn recheck_keeps_camera_and_lens_names_for_a_later_reload() {
    use crate::cmd::reload;
    let mut x = library("copy-names");
    let copy_of = |x: &mut Lib| PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let (shared, own) = (copy_of(&mut x), copy_of(&mut x));
    let names = |m: &lightcraft_catalog::Meta| [m.camera.clone(), m.make.clone(), m.lens.clone(), m.lens_make.clone()];
    let set = |x: &mut Lib, id: PhotoId, [camera, make, lens, lens_make]: [&str; 4]| {
        let mut meta = x.s.catalog.photo(id).unwrap().meta.clone();
        (meta.camera, meta.make, meta.lens, meta.lens_make) = (camera.into(), make.into(), lens.into(), lens_make.into());
        x.s.apply_system(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    };
    let old = ["Old Body", "Old Maker", "Old Zoom", "Old Lens Maker"];
    let mine = ["My Body", "My Maker", "My Zoom", "My Lens Maker"];
    let new = ["New Body", "New Maker", "New Zoom", "New Lens Maker"];
    let original = x.id;
    set(&mut x, original, old);
    set(&mut x, shared, old);
    set(&mut x, own, mine);
    let state = |x: &Lib| [x.id, shared, own].map(|id| names(&x.s.catalog.photo(id).unwrap().meta));
    let before = state(&x);
    let state_file = |info: &mut crate::media::ProbeInfo| {
        let [camera, make, lens, lens_make] = new;
        (info.meta.camera, info.meta.make, info.meta.lens, info.meta.lens_make) = (camera.into(), make.into(), lens.into(), lens_make.into());
    };
    let listed = recheck::stale(&mut x.s, true);
    let fp = recheck::file_probe(&x.s).unwrap();
    let mut probed = recheck::probe(&fp, listed);
    assert!(!probed.is_empty());
    for (_, info) in &mut probed {
        state_file(info.as_mut().unwrap());
    }
    recheck::apply(&mut x.s, probed).unwrap();
    assert_eq!(state(&x), before, "the recheck changes no name, the original's included");
    // Reload of only the original
    let items = reload::plan(&mut x.s, &json!({"ids": [x.id.0]})).unwrap();
    let infos = items
        .iter()
        .map(|item| {
            let mut info = reload::file_probe(&x.s).unwrap()(&item.path).unwrap();
            state_file(&mut info);
            Ok(info)
        })
        .collect();
    reload::apply(&mut x.s, items, infos).unwrap();
    let [original, shared, own] = state(&x);
    let new = new.map(String::from);
    assert_eq!(original, new, "the original takes the names its file states");
    assert_eq!(shared, new, "the copy that shared the original's names follows it");
    assert_eq!(own, mine.map(String::from), "a copy with names of its own keeps them");
}

/// A recheck takes no names, so a Reload planned before it and finished after it still gives the file's names to the
/// photos it read and to the copy that shared them, in one undo step (#4182).
#[test]
fn a_reload_finishing_after_a_recheck_still_takes_the_names() {
    use crate::cmd::reload;
    let mut x = library("recheck-first");
    let copy_of = |x: &mut Lib| PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let (shared, own) = (copy_of(&mut x), copy_of(&mut x));
    for (id, lens) in [(x.id, "Old Zoom"), (shared, "Old Zoom"), (own, "My Zoom")] {
        let mut meta = x.s.catalog.photo(id).unwrap().meta.clone();
        meta.lens = lens.into();
        x.s.apply_system(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let items = reload::plan(&mut x.s, &json!({"ids": [x.id.0]})).unwrap();
    let mut info = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    info.meta.lens = "New Zoom".into();
    let listed = recheck::stale(&mut x.s, true);
    let checked = listed.into_iter().map(|item| (item, Ok(info.clone()))).collect();
    recheck::apply(&mut x.s, checked).unwrap();
    let lenses = |x: &Lib| [x.id, shared, own].map(|id| x.s.catalog.photo(id).unwrap().meta.lens.clone());
    assert_eq!(lenses(&x), ["Old Zoom", "Old Zoom", "My Zoom"]);
    let out = reload::apply(&mut x.s, items, vec![Ok(info)]).unwrap();
    assert!(out.failed.is_empty());
    assert_eq!(lenses(&x), ["New Zoom", "New Zoom", "My Zoom"]);
    x.s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(lenses(&x), ["Old Zoom", "Old Zoom", "My Zoom"]);
}

/// Without file access every probe would "succeed" knowing nothing and clear every flag: refused.
#[test]
fn session_without_file_access_refuses() {
    let mut x = library("nofs");
    x.s.media.file_probe = None;
    let e = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap_err().to_string();
    assert!(e.contains("no file access"), "{e}");
    assert!(x.s.catalog.photo(x.id).unwrap().preview_only.is_some());
}

#[test]
fn reload_without_a_file_reader_preserves_verified_facts() {
    use crate::cmd::reload;
    let mut x = library("reload-no-reader");
    let before = x.s.catalog.photo(x.id).unwrap().clone();
    x.s.media.file_probe = None;
    let options = json!({"id": x.id.0});
    let err = x.s.execute("photo.reload", &options).unwrap_err().to_string();
    assert!(err.contains("no file access"), "{err}");

    let items = reload::plan(&mut x.s, &options).unwrap();
    let results = reload::probe(None, &items, &std::sync::atomic::AtomicBool::new(false), &|_| {});
    assert!(results.iter().all(Result::is_err));
    assert!(reload::apply(&mut x.s, items, results).unwrap().checked.is_empty());
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &before);
}

#[test]
fn reload_reports_file_read_errors_while_a_target_is_current() {
    use crate::cmd::reload;
    let mut x = library("unreadable-source");
    let before = x.s.catalog.photo(x.id).unwrap().clone();
    x.s.media.file_probe = Some(std::sync::Arc::new(|_| Err("drive offline".into())));
    let result = x.s.execute("photo.reload", &json!({"id": x.id.0})).unwrap();
    assert_eq!(result["failed"], json!([{"id": x.id.0, "path": x.file.to_string_lossy(), "error": "drive offline"}]));
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &before);
    let items = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    x.s.commit("Delete", Op::SetDeleted { id: x.id, deleted: true, deleted_at: None }).unwrap();
    let failed = reload::apply(&mut x.s, items, vec![Err("drive offline".into())]).unwrap().failed;
    assert_eq!(failed.iter().map(|f| f.id).collect::<Vec<_>>(), [x.id], "a Reload asked for on a deleted photo still reports its failure");
}

#[test]
fn reload_failure_skips_deleted_family_members_that_were_not_selected() {
    use crate::cmd::reload;
    let mut x = library("unreadable-deleted-copy");
    let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let items = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    x.s.commit("Delete", Op::SetDeleted { id: copy, deleted: true, deleted_at: None }).unwrap();
    let failed = reload::apply(&mut x.s, items, vec![Err("drive offline".into())]).unwrap().failed;
    assert_eq!(failed.iter().map(|f| f.id).collect::<Vec<_>>(), [x.id]);
}

#[test]
fn reload_failure_follows_the_copy_when_the_original_has_relinked() {
    use crate::cmd::reload;
    let mut x = library("unreadable-copy");
    let copy = x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap();
    let items = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    let different = x.dir.join("other.cr3");
    std::fs::copy(&x.file, &different).unwrap();
    x.s.execute("photo.relink", &json!({"id": x.id.0, "path": different.to_string_lossy()})).unwrap();
    let result = reload::apply(&mut x.s, items, vec![Err("drive offline".into())]).unwrap();
    assert_eq!(result.to_json()["failed"], json!([{"id": copy, "path": x.file.to_string_lossy(), "error": "drive offline"}]));
}

#[test]
fn reload_and_recheck_from_an_earlier_library_cannot_update_a_matching_id_and_path() {
    use crate::cmd::reload;
    let mut x = library("replaced-library");
    let reload_items = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    let recheck_items = recheck::stale(&mut x.s, false);
    assert_eq!(recheck_items.len(), 1);
    let probe = reload::file_probe(&x.s).unwrap();
    let old = probe(&x.file.to_string_lossy()).unwrap();
    decodable_now(&x);
    x.s.open_library(x.dir.join("another-library"), false).unwrap();
    let result = x.s.execute("library.import", &json!({"paths": [x.file.to_string_lossy()]})).unwrap();
    assert_eq!(result["imported"], json!([x.id.0]));
    let before = x.s.catalog.photo(x.id).unwrap().clone();
    let undo = x.s.undo.len();
    let rechecked = recheck::apply(&mut x.s, recheck_items.into_iter().map(|item| (item, Ok(old.clone()))).collect()).unwrap();
    assert!(rechecked.updated.is_empty());
    let reloaded = reload::apply(&mut x.s, reload_items, vec![Ok(old)]).unwrap();
    assert!(reloaded.checked.is_empty());
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &before);
    assert_eq!(x.s.undo.len(), undo);
    assert!(x.s.execute("photo.reload", &json!({"id": x.id.0})).unwrap()["failed"].is_null());
}

#[test]
fn rejected_recheck_does_not_supersede_an_older_reload() {
    use crate::cmd::reload;
    let mut x = checked_orf("rejected-batch");
    let before = x.s.catalog.photo(x.id).unwrap().clone();
    let mut another = (*before).clone();
    another.id = x.s.catalog.alloc_photo_id();
    another.captured = None;
    another.source = lightcraft_catalog::Source::File { path: x.dir.join("other.orf").to_string_lossy().into() };
    let other_id = another.id;
    x.s.commit("Add", Op::AddPhoto { photo: Box::new(another) }).unwrap();

    let older = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    replace_checked_orf(&x.file);
    let old = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    let newer = recheck::stale(&mut x.s, true)
        .into_iter()
        .map(|item| {
            let mut info = old.clone();
            if item.id == other_id {
                info.captured = Some("invalid capture date".into());
            }
            (item, Ok(info))
        })
        .collect();
    assert!(recheck::apply(&mut x.s, newer).is_err());
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &before);
    assert_eq!(reload::apply(&mut x.s, older, vec![Ok(old)]).unwrap().reloaded, [x.id]);
}

#[test]
fn partly_rolled_back_recheck_supersedes_reads_only_for_retained_changes() {
    use crate::cmd::reload;
    const KELVIN_CAMERA: &str = "SONY ILCA-99M2";
    let mut x = checked_orf("partial-batch");
    let original = x.s.catalog.photo(x.id).unwrap().clone();
    let mut add = |name: &str, wb| {
        let mut photo = (*original).clone();
        photo.id = x.s.catalog.alloc_photo_id();
        photo.source = lightcraft_catalog::Source::File { path: x.dir.join(name).to_string_lossy().into() };
        photo.meta.camera = KELVIN_CAMERA.into();
        photo.as_shot_wb = wb;
        photo.captured = None;
        let id = photo.id;
        x.s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        id
    };
    // Replacing an invalid old measurement succeeds, but rolling back to it fails.
    let retained = add("retained.orf", Some((f64::NAN, 0.0)));
    let rejected = add("rejected.orf", None);
    let older = reload::plan(&mut x.s, &json!({"ids": [x.id.0, retained.0]})).unwrap();
    replace_checked_orf(&x.file);
    let old = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    let newer: Vec<_> = recheck::stale(&mut x.s, true)
        .into_iter()
        .map(|item| {
            let mut info = old.clone();
            if item.id == retained {
                info.meta.camera = KELVIN_CAMERA.into();
                info.as_shot_wb = Some((4700.0, 3.0));
            } else if item.id == rejected {
                info.captured = Some("invalid capture date".into());
            }
            (item, Ok(info))
        })
        .collect();

    let error = recheck::apply(&mut x.s, newer).unwrap_err();
    assert!(matches!(error, crate::EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { .. })));
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &original);
    assert_eq!(x.s.catalog.photo(retained).unwrap().as_shot_wb, Some((4700.0, 3.0)));
    assert_eq!(reload::apply(&mut x.s, older, vec![Ok(old.clone()), Ok(old)]).unwrap().checked, [x.id]);
}

/// Relinked copies must be checked independently, and must not receive their parent's file facts.
#[test]
fn relinked_copy_rechecks_its_own_file() {
    let mut x = library("relinked-copy");
    let r = x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    let other = x.dir.join("files/other.cr3");
    std::fs::write(&other, cr3_with_preview(120, 80)).unwrap();
    x.s.execute("photo.relink", &json!({"id": copy.0, "path": other.to_string_lossy()})).unwrap();
    let p = x.s.catalog.photo(copy).unwrap();
    x.s.apply_system(Op::SetContent {
        id: copy,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: p.content_hash.clone(),
        preview_only: p.preview_only.clone(),
        preview_checked: OTHER.into(),
    })
    .unwrap();
    let listed = recheck::stale(&mut x.s, false);
    assert_eq!(listed.iter().map(|p| p.id).collect::<Vec<_>>(), vec![x.id, copy]);
    let original = x.s.catalog.photo(x.id).unwrap().clone();
    std::fs::write(&other, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata::default())).unwrap();
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r["checked"], 2);
    assert_eq!(r["cleared"], json!([copy.0]));
    let parent = x.s.catalog.photo(x.id).unwrap();
    assert_eq!(parent.content_hash, original.content_hash);
    assert_eq!(parent.preview_only, original.preview_only);
    assert_eq!(parent.preview_checked, APP_VERSION);
    assert!(x.s.catalog.photo(copy).unwrap().develops_raw());
}

/// A same-file copy still needs its own probe when its parent's stamp is already current.
#[test]
fn stale_copy_is_checked_when_its_parent_is_current() {
    let mut x = library("copy-only-stale");
    let r = x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap();
    let copy = PhotoId(r["ids"][0].as_u64().unwrap());
    let p = x.s.catalog.photo(x.id).unwrap();
    x.s.apply_system(Op::SetContent {
        id: x.id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: p.content_hash.clone(),
        preview_only: p.preview_only.clone(),
        preview_checked: APP_VERSION.into(),
    })
    .unwrap();
    assert_eq!(recheck::stale(&mut x.s, false).iter().map(|p| p.id).collect::<Vec<_>>(), vec![copy]);
    assert_eq!(recheck::stale(&mut x.s, true).iter().map(|p| p.id).collect::<Vec<_>>(), vec![x.id]);
    decodable_now(&x);
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r["checked"], 1);
    assert_eq!(r["cleared"], json!([copy.0, x.id.0]));
    assert!(x.s.catalog.photo(copy).unwrap().develops_raw());
    assert!(x.s.catalog.photo(x.id).unwrap().develops_raw());
}

#[test]
fn review_stale_copies_share_one_probe_when_the_parent_is_current() {
    let mut x = library("stale-siblings");
    let mut copies = Vec::new();
    for _ in 0..2 {
        copies.push(PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap()));
    }
    let p = x.s.catalog.photo(x.id).unwrap();
    x.s.apply_system(Op::SetContent {
        id: x.id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: p.content_hash.clone(),
        preview_only: p.preview_only.clone(),
        preview_checked: APP_VERSION.into(),
    })
    .unwrap();
    decodable_now(&x);
    let file_probe = recheck::file_probe(&x.s).unwrap();
    x.s.media.file_probe = Some(std::sync::Arc::new(move |path| {
        let mut info = file_probe(path)?;
        info.meta.camera = "Camera from shared source".into();
        Ok(info)
    }));
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r["checked"], 1, "same-file siblings share a probe even without an eligible parent");
    for id in &copies {
        assert!(x.s.catalog.photo(*id).unwrap().meta.camera.is_empty(), "automatic recheck preserves independently cleared metadata");
    }
    assert!(x.s.catalog.photo(x.id).unwrap().meta.camera.is_empty(), "the current parent was only an implicit target");
    let mut expected = vec![x.id.0];
    expected.extend(copies.iter().map(|id| id.0));
    for field in ["updated", "cleared"] {
        let mut ids: Vec<_> = r[field].as_array().unwrap().iter().map(|id| id.as_u64().unwrap()).collect();
        ids.sort();
        assert_eq!(ids, expected, "{field} reports each recovered photo once");
    }
}

#[test]
fn review_recheck_does_not_report_a_rendered_image_as_raw_recovery() {
    let mut x = library("rendered-replacement");
    let image = lightcraft_codecs::EncodeImage::new(1, 1, 3, lightcraft_codecs::Samples::U8(&[10, 20, 30]));
    let png = lightcraft_codecs::encode_png(&image, &Default::default()).unwrap();
    std::fs::write(&x.file, png).unwrap();
    let r = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(r["updated"], json!([x.id.0]));
    assert_eq!(r["cleared"], json!([]));
    let photo = x.s.catalog.photo(x.id).unwrap();
    assert_eq!(photo.kind, lightcraft_catalog::MediaKind::Image);
    assert_eq!(photo.format, "PNG", "the rendered replacement keeps its detected container");
    assert!(photo.preview_only.is_none() && !photo.develops_raw());
}

#[test]
fn review_recheck_keeps_a_listed_copy_after_its_parent_moves() {
    for relink_copy in [false, true] {
        let mut x = library(&format!("parent-moves-{relink_copy}"));
        let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
        let listed = recheck::stale(&mut x.s, false);
        assert_eq!(listed.len(), 1);
        decodable_now(&x);
        let mut info = recheck::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
        info.meta.camera = "Camera from the listed copy’s source".into();
        let other = x.dir.join("other.cr3");
        std::fs::write(&other, cr3_with_preview(120, 80)).unwrap();
        x.s.execute("photo.relink", &json!({"id": x.id.0, "path": other.to_string_lossy()})).unwrap();
        if relink_copy {
            x.s.execute("photo.relink", &json!({"id": copy.0, "path": x.file.to_string_lossy()})).unwrap();
        }
        let parent = x.s.catalog.photo(x.id).unwrap().clone();
        let before = x.s.catalog.photo(copy).unwrap().clone();
        let out = recheck::apply(&mut x.s, listed.into_iter().map(|item| (item, Ok(info.clone()))).collect()).unwrap();
        assert_eq!(x.s.catalog.photo(x.id).unwrap(), &parent);
        if relink_copy {
            assert!(out.updated.is_empty());
            assert_eq!(x.s.catalog.photo(copy).unwrap(), &before);
        } else {
            assert_eq!(out.cleared, vec![copy]);
            let photo = x.s.catalog.photo(copy).unwrap();
            assert!(photo.develops_raw());
            assert!(photo.meta.camera.is_empty(), "a recovered copy keeps its independent metadata");
        }
    }
}

#[test]
fn preview_support_rechecks_skip_local_browse_history() {
    let mut x = library("browsed");
    x.s.apply_system(Op::SetLocal { id: x.id, local: true }).unwrap();
    assert!(recheck::stale(&mut x.s, false).is_empty());
    assert!(recheck::stale(&mut x.s, true).is_empty());
    assert!(x.s.catalog.photo(x.id).unwrap().preview_only_stale(), "promotion can still recheck it");
}

#[test]
fn a_restored_copy_joins_its_same_file_probe() {
    use crate::cmd::reload;
    let mut x = checked_orf("restored-copy");
    let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    x.s.execute("edit.undo", &json!({})).unwrap();
    let items = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    replace_checked_orf(&x.file);
    let probe = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    x.s.execute("edit.redo", &json!({})).unwrap();
    assert_ne!(x.s.catalog.photo(copy).unwrap().content_hash, probe.content_hash);
    let hash = probe.content_hash.clone();
    let completed = reload::apply(&mut x.s, items, vec![Ok(probe)]).unwrap();
    assert!(completed.reloaded.contains(&copy));
    assert_eq!(x.s.catalog.photo(copy).unwrap().content_hash, hash);
}

#[test]
fn overlapping_reloads_keep_distinct_metadata_targets_for_the_same_bytes() {
    use crate::cmd::reload;
    for changed_file in [false, true] {
        let mut x = checked_orf(&format!("overlapping-targets-{changed_file}"));
        let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
        for id in [x.id, copy] {
            let mut meta = Box::new(x.s.catalog.photo(id).unwrap().meta.clone());
            meta.camera.clear();
            x.s.apply_system(Op::SetMeta { id, meta }).unwrap();
        }
        let older = reload::plan(&mut x.s, &json!({"ids": [x.id.0]})).unwrap();
        let probe = reload::file_probe(&x.s).unwrap();
        let mut old = probe(&x.file.to_string_lossy()).unwrap();
        old.meta.camera = "Old probe".into();
        if changed_file {
            replace_checked_orf(&x.file);
        }
        let newer = reload::plan(&mut x.s, &json!({"ids": [copy.0]})).unwrap();
        let mut new = probe(&x.file.to_string_lossy()).unwrap();
        new.meta.camera = "New probe".into();
        let current_hash = new.content_hash.clone();
        reload::apply(&mut x.s, newer, vec![Ok(new)]).unwrap();
        let out = reload::apply(&mut x.s, older, vec![Ok(old)]).unwrap();
        let original = x.s.catalog.photo(x.id).unwrap();
        assert_eq!(original.content_hash, current_hash);
        assert_eq!(x.s.catalog.photo(copy).unwrap().meta.camera, "New probe");
        if changed_file {
            assert!(out.checked.is_empty());
            assert!(original.meta.camera.is_empty(), "the older probe read different bytes");
        } else {
            assert_eq!(out.checked, [x.id]);
            assert_eq!(original.meta.camera, "Old probe");
        }
    }
}

#[test]
fn reload_refreshes_a_recently_deleted_virtual_copy() {
    let mut x = checked_orf("deleted-copy");
    let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    x.s.commit("Delete", Op::SetDeleted { id: copy, deleted: true, deleted_at: None }).unwrap();
    replace_checked_orf(&x.file);
    let hash = crate::cmd::reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap().content_hash;
    assert_ne!(x.s.catalog.photo(copy).unwrap().content_hash, hash);
    let r = x.s.execute("photo.reload", &json!({"ids": [x.id.0]})).unwrap();
    assert!(r.get("failed").is_none(), "{r}");
    x.s.commit("Restore", Op::SetDeleted { id: copy, deleted: false, deleted_at: None }).unwrap();
    assert_eq!(x.s.catalog.photo(copy).unwrap().content_hash, hash);
}

#[test]
fn an_older_read_that_fills_the_camera_clears_the_lens_misses() {
    use crate::cmd::reload;
    let mut x = checked_orf("older-lens-miss");
    let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    for id in [x.id, copy] {
        let mut meta = Box::new(x.s.catalog.photo(id).unwrap().meta.clone());
        meta.camera.clear();
        x.s.apply_system(Op::SetMeta { id, meta }).unwrap();
    }
    let older = reload::plan(&mut x.s, &json!({"ids": [x.id.0]})).unwrap();
    let probe = reload::file_probe(&x.s).unwrap();
    let mut old = probe(&x.file.to_string_lossy()).unwrap();
    old.meta.camera = "Old probe".into();
    let newer = reload::plan(&mut x.s, &json!({"ids": [copy.0]})).unwrap();
    let mut new = probe(&x.file.to_string_lossy()).unwrap();
    new.meta.camera = "New probe".into();
    reload::apply(&mut x.s, newer, vec![Ok(new)]).unwrap();
    for id in [x.id, copy] {
        x.s.apply_system(Op::SetLensChecked { id, checked: "1:stale".into() }).unwrap();
    }
    reload::apply(&mut x.s, older, vec![Ok(old)]).unwrap();
    assert_eq!(x.s.catalog.photo(x.id).unwrap().meta.camera, "Old probe");
    for id in [x.id, copy] {
        assert!(x.s.catalog.photo(id).unwrap().lens_checked.is_empty());
    }
}

#[test]
fn review_same_path_relink_invalidates_older_reads_even_when_facts_match() {
    let mut x = checked_orf("same-path");
    let listed = recheck::stale(&mut x.s, true);
    let current = x.s.catalog.photo(x.id).unwrap().clone();
    replace_checked_orf(&x.file);
    let old = recheck::probe(&recheck::file_probe(&x.s).unwrap(), listed);
    std::fs::write(&x.file, crate::files::tests::sensor_orf()).unwrap();
    x.s.execute("photo.relink", &json!({"id": x.id.0, "path": x.file.to_string_lossy()})).unwrap();
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &current, "relink confirmed exactly the same facts");
    assert!(recheck::apply(&mut x.s, old).unwrap().updated.is_empty());
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &current);
    replace_checked_orf(&x.file);
    assert_eq!(x.s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap()["updated"], json!([x.id.0]));
}

#[test]
fn recheck_refreshes_a_copy_created_during_the_probe() {
    let mut x = checked_orf("new-copy");
    let listed = recheck::stale(&mut x.s, true);
    replace_checked_orf(&x.file);
    let info = recheck::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"id": x.id.0})).unwrap()["ids"][0].as_u64().unwrap());
    assert_ne!(x.s.catalog.photo(copy).unwrap().content_hash, info.content_hash);
    let out = recheck::apply(&mut x.s, listed.into_iter().map(|item| (item, Ok(info.clone()))).collect()).unwrap();
    assert!(out.updated.contains(&copy));
    assert_eq!(x.s.catalog.photo(copy).unwrap().content_hash, info.content_hash);
}

#[test]
fn recheck_does_not_overwrite_copies_created_after_its_listing() {
    let mut x = checked_orf("late-copy");
    let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"id": x.id.0})).unwrap()["ids"][0].as_u64().unwrap());
    let listed = recheck::stale(&mut x.s, true);
    replace_checked_orf(&x.file);
    let old = recheck::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    replace_checked_orf(&x.file);
    x.s.execute("photo.relink", &json!({"id": x.id.0, "path": x.file.to_string_lossy()})).unwrap();
    let late = PhotoId(x.s.execute("photo.virtualCopy", &json!({"id": x.id.0})).unwrap()["ids"][0].as_u64().unwrap());
    let current = x.s.catalog.photo(late).unwrap().clone();
    let out = recheck::apply(&mut x.s, listed.into_iter().map(|item| (item, Ok(old.clone()))).collect()).unwrap();
    assert_eq!(x.s.catalog.photo(late).unwrap(), &current, "a copy inheriting newer facts keeps them");
    assert_eq!(out.updated, [copy], "the untouched listed sibling still accepts its pending result");
    assert_eq!(x.s.catalog.photo(copy).unwrap().file_size, old.file_size);
}

fn checked_orf(name: &str) -> Lib {
    let dir = super::TestDir::new(&format!("recheck-checked-{name}"));
    let file = dir.join("original.orf");
    let mut x = Lib { s: Session::new().with_fs(), lib: dir.join("lib"), dir, file, id: PhotoId(0) };
    std::fs::write(&x.file, crate::files::tests::sensor_orf()).unwrap();
    let r = x.s.execute("library.import", &json!({"paths": [x.file.to_string_lossy()]})).unwrap();
    x.id = PhotoId(r["imported"][0].as_u64().unwrap());
    let photo = x.s.catalog.photo(x.id).unwrap();
    assert!(photo.preview_only.is_none() && !photo.preview_only_stale() && photo.format == "ORF");
    x
}

#[test]
fn orf_decoder_upgrade_rechecks_legacy_library_and_local_records() {
    for (name, local, stamp) in [("library", false, APP_VERSION), ("local", true, APP_VERSION), ("legacy-local", true, "")] {
        let mut x = checked_orf(name);
        x.s.catalog.apply(Op::SetLocal { id: x.id, local }).unwrap();
        x.s.execute("develop.set", &json!({"id": x.id.0, "control": "light.exposure", "value": 0.5})).unwrap();
        let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"id": x.id.0})).unwrap()["ids"][0].as_u64().unwrap());
        for id in [x.id, copy] {
            let p = x.s.catalog.photo(id).unwrap();
            x.s.apply_system(Op::SetContent {
                id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: p.content_hash.clone(),
                preview_only: Some("Olympus compressed ORF".into()),
                // The withdrawn decoder used the same app version as this build.
                preview_checked: stamp.into(),
            })
            .unwrap();
        }
        let before = [x.id, copy].map(|id| x.s.catalog.photo(id).unwrap().clone());
        let undo = x.s.undo.len();
        if local {
            assert_eq!(x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap()["checked"], 0, "automatic checks skip Local history");
            assert!(x.s.catalog.photo(x.id).unwrap().preview_only_stale(), "the Local record still needs a decoder check");
        }
        let r = x.s.execute("library.recheckPreviewOnly", &json!({"all": local})).unwrap();
        assert_eq!(r["checked"], 1, "a decoder upgrade rechecks the shared file of same-version legacy records");
        assert_eq!(r["cleared"], json!([x.id.0, copy.0]));
        for original in before {
            let current = x.s.catalog.photo(original.id).unwrap();
            assert!(current.develops_raw() && !current.preview_only_stale());
            assert_eq!(current.develop, original.develop);
            assert_eq!(current.history, original.history);
            assert_eq!(current.meta, original.meta);
            assert_eq!(current.local, original.local, "a compatibility check does not add Local records to the library");
        }
        assert_eq!(x.s.undo.len(), undo, "migration adds no undo step");
        assert_eq!(x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap()["checked"], 0, "the fresh result is not rechecked again");
    }
}

#[test]
fn review_recheck_after_relink_keeps_fresh_facts_and_the_untouched_copy() {
    let mut x = checked_orf("aba");
    let copy = PhotoId(x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    let p = x.s.catalog.photo(copy).unwrap();
    x.s.catalog
        .apply(Op::SetContent {
            id: copy,
            width: p.width,
            height: p.height,
            file_size: 0,
            content_hash: p.content_hash.clone(),
            preview_only: None,
            preview_checked: p.preview_checked.clone(),
        })
        .unwrap();
    let p = x.s.catalog.photo(x.id).unwrap();
    x.s.catalog
        .apply(Op::SetContent {
            id: x.id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: None,
            preview_checked: OTHER.into(),
        })
        .unwrap();
    let listed = recheck::stale(&mut x.s, false);
    assert_eq!(listed.len(), 1, "only the stale parent requests a probe");
    assert_eq!(listed[0].metadata_targets, [x.id]);
    let mut old = recheck::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    old.meta.lens = "must not fill the unselected copy".into();
    let old_size = old.file_size;
    let other = x.dir.join("other.orf");
    std::fs::copy(&x.file, &other).unwrap();
    x.s.execute("photo.relink", &json!({"id": x.id.0, "path": other.to_string_lossy()})).unwrap();
    replace_checked_orf(&x.file);
    x.s.execute("photo.relink", &json!({"id": x.id.0, "path": x.file.to_string_lossy()})).unwrap();
    let current = x.s.catalog.photo(x.id).unwrap().clone();
    let out = recheck::apply(&mut x.s, listed.into_iter().map(|item| (item, Ok(old.clone()))).collect()).unwrap();
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &current);
    assert!(!out.updated.contains(&x.id) && out.updated.contains(&copy));
    let sibling = x.s.catalog.photo(copy).unwrap();
    assert_eq!(sibling.file_size, old_size);
    assert!(sibling.meta.lens.is_empty(), "automatic grouping does not select a copy's metadata");
}

#[test]
fn review_a_new_reload_supersedes_an_older_recheck() {
    overlapping_source_checks(true);
}

#[test]
fn undo_of_source_metadata_rejects_a_pending_reload() {
    use crate::cmd::reload;
    let mut x = checked_orf("undone-source-metadata");
    x.s.commit("Source white balance", Op::SetAsShotWb { id: x.id, wb: Some((4300.0, 7.0)) }).unwrap();
    let items = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    let probe = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    x.s.execute("edit.undo", &json!({})).unwrap();
    let out = reload::apply(&mut x.s, items, vec![Ok(probe)]).unwrap();
    assert!(out.checked.is_empty());
}

#[test]
fn undo_and_redo_only_invalidate_pending_reloads_for_source_names() {
    use crate::cmd::reload;
    let mut x = checked_orf("metadata-history-source-names");
    let id = x.id;
    let mut meta = x.s.catalog.photo(id).unwrap().meta.clone();
    meta.camera = "Camera from the previous read".into();
    meta.make = "Maker from the previous read".into();
    meta.lens = "Lens from the previous read".into();
    x.s.commit("Probe-derived metadata", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let probe = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    for action in ["edit.undo", "edit.redo"] {
        let items = reload::plan(&mut x.s, &json!({"id": id.0})).unwrap();
        x.s.execute(action, &json!({})).unwrap();
        let out = reload::apply(&mut x.s, items, vec![Ok(probe.clone())]).unwrap();
        assert!(out.checked.is_empty(), "{action} must reject the older source read");
    }
    let mut meta = x.s.catalog.photo(id).unwrap().meta.clone();
    meta.title = "Edited title".into();
    x.s.commit("Photo title", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let items = reload::plan(&mut x.s, &json!({"id": id.0})).unwrap();
    x.s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(reload::apply(&mut x.s, items, vec![Ok(probe)]).unwrap().checked, [id]);
}

#[test]
fn editing_gps_rejects_a_pending_reload_and_keeps_the_decoded_source() {
    use crate::cmd::reload;
    use crate::media::SourceLevel;
    let mut x = library("gps-edit-pending-reload");
    let id = x.id;
    x.s.render_now(id, 96, 64).unwrap();
    let decoded = x.s.media.get(id, SourceLevel::Thumb).unwrap();
    let items = reload::plan(&mut x.s, &json!({"id": id.0})).unwrap();
    let probe = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();

    x.s.execute("photo.setMeta", &json!({"ids": [id.0], "gps": [45.0, 7.0]})).unwrap();

    let cached = x.s.media.get(id, SourceLevel::Thumb).unwrap();
    assert!(std::sync::Arc::ptr_eq(&decoded, &cached));
    assert!(reload::apply(&mut x.s, items, vec![Ok(probe)]).unwrap().checked.is_empty());
    assert_eq!(x.s.catalog.photo(id).unwrap().meta.gps, Some((45.0, 7.0)));
}

#[test]
fn undo_of_exposure_metadata_rejects_a_pending_reload() {
    use crate::cmd::reload;
    let mut x = checked_orf("undo-exposure");
    let id = x.id;
    let mut meta = x.s.catalog.photo(id).unwrap().meta.clone();
    let old = meta.exposure_time;
    meta.shutter = "0.4 s".into();
    meta.exposure_time = Some(0.4);
    x.s.commit("Correct shutter", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let items = reload::plan(&mut x.s, &json!({"id": id.0})).unwrap();
    let mut probe = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    probe.meta.shutter = "0.4 s".into();
    probe.meta.exposure_time = Some(0.4);
    x.s.execute("edit.undo", &json!({})).unwrap();
    assert!(reload::apply(&mut x.s, items, vec![Ok(probe.clone())]).unwrap().checked.is_empty());
    assert_eq!(x.s.catalog.photo(id).unwrap().meta.exposure_time, old);
    let new = reload::plan(&mut x.s, &json!({"id": id.0})).unwrap();
    assert_eq!(reload::apply(&mut x.s, new, vec![Ok(probe)]).unwrap().checked, [id]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_stamp_only_recheck_keeps_the_face_scan() {
    let mut x = checked_orf("face-stamp");
    let p = x.s.catalog.photo(x.id).unwrap().clone();
    x.s.apply_system(Op::SetContent {
        id: p.id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: p.content_hash.clone(),
        preview_only: None,
        preview_checked: OTHER.into(),
    })
    .unwrap();
    x.s.faces.scanned.insert(x.id.0);
    x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert!(x.s.faces.scanned.contains(x.id.0));
    replace_checked_orf(&x.file);
    x.s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap();
    assert!(!x.s.faces.scanned.contains(x.id.0));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn relink_reclassification_invalidates_face_scan_without_changing_file_facts() {
    let mut x = checked_orf("face-kind");
    let photo = x.s.catalog.photo(x.id).unwrap().clone();
    x.s.faces.scanned.insert(x.id.0);
    let rename = Op::Relink { id: x.id, file_name: photo.file_name.clone(), source: photo.source.clone(), format: None, kind: None };
    x.s.commit("Relink same source", rename).unwrap();
    assert!(x.s.faces.scanned.contains(x.id.0));
    let reclassify = Op::Relink {
        id: x.id,
        file_name: photo.file_name.clone(),
        source: photo.source.clone(),
        format: None,
        kind: Some(lightcraft_catalog::MediaKind::Image),
    };
    x.s.commit("Relink different kind", reclassify).unwrap();
    assert!(!x.s.faces.scanned.contains(x.id.0));
    assert_eq!(x.s.catalog.photo(x.id).unwrap().content_hash, photo.content_hash);
}

#[test]
fn an_older_reload_finishing_first_keeps_a_newer_pending_read() {
    use crate::cmd::reload;
    let mut x = checked_orf("older-first");
    let older = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    replace_checked_orf(&x.file);
    let old = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    let newer = reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap();
    replace_checked_orf(&x.file);
    let new = reload::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    let expected = new.content_hash.clone();
    assert_eq!(reload::apply(&mut x.s, older, vec![Ok(old)]).unwrap().reloaded, [x.id]);
    assert_eq!(reload::apply(&mut x.s, newer, vec![Ok(new)]).unwrap().reloaded, [x.id]);
    assert_eq!(x.s.catalog.photo(x.id).unwrap().content_hash, expected);
}

#[test]
fn an_older_source_read_refreshing_the_stamp_keeps_a_newer_recheck() {
    use crate::cmd::reload;
    for older_reload in [false, true] {
        let mut x = library(&format!("older-stamp-{older_reload}"));
        let reloading = older_reload.then(|| reload::plan(&mut x.s, &json!({"id": x.id.0})).unwrap());
        let checking = (!older_reload).then(|| recheck::stale(&mut x.s, false));
        let probe = recheck::file_probe(&x.s).unwrap();
        let old = probe(&x.file.to_string_lossy()).unwrap();
        let newer = recheck::stale(&mut x.s, false);
        decodable_now(&x);
        let newer = recheck::probe(&probe, newer);
        if let Some(items) = reloading {
            reload::apply(&mut x.s, items, vec![Ok(old)]).unwrap();
        } else {
            recheck::apply(&mut x.s, checking.unwrap().into_iter().map(|item| (item, Ok(old.clone()))).collect()).unwrap();
        }
        assert!(!x.s.catalog.photo(x.id).unwrap().preview_only_stale(), "the older read refreshed the stamp");
        assert_eq!(recheck::apply(&mut x.s, newer).unwrap().cleared, [x.id]);
        assert!(x.s.catalog.photo(x.id).unwrap().develops_raw());
    }
}

#[test]
fn review_a_new_recheck_supersedes_an_older_reload() {
    overlapping_source_checks(false);
}

fn replace_checked_orf(file: &std::path::Path) {
    let mut bytes = std::fs::read(file).unwrap();
    bytes.push(42);
    std::fs::write(file, bytes).unwrap();
}

fn overlapping_source_checks(older_recheck: bool) {
    let mut x = checked_orf(if older_recheck { "old-recheck" } else { "old-reload" });
    let checking = older_recheck.then(|| recheck::stale(&mut x.s, true));
    let reloading = (!older_recheck).then(|| crate::cmd::reload::plan(&mut x.s, &json!({"ids": [x.id.0]})).unwrap());
    let old = recheck::file_probe(&x.s).unwrap()(&x.file.to_string_lossy()).unwrap();
    replace_checked_orf(&x.file);
    let replacement = Some(lightcraft_preview::hash_bytes(&std::fs::read(&x.file).unwrap()).to_string());
    assert_ne!(replacement, old.content_hash);
    let command = if older_recheck { "photo.reload" } else { "library.recheckPreviewOnly" };
    let result = x.s.execute(command, &json!({"ids": [x.id.0], "all": true})).unwrap();
    assert_eq!(result[if older_recheck { "reloaded" } else { "updated" }], json!([x.id.0]));
    let current = x.s.catalog.photo(x.id).unwrap().clone();
    assert_eq!(current.content_hash, replacement, "the newer check applied the replacement bytes");
    assert!(current.format == "ORF" && !current.preview_only_stale(), "current decoder facts still require ticket ordering");
    let updated = if let Some(items) = checking {
        recheck::apply(&mut x.s, items.into_iter().map(|item| (item, Ok(old.clone()))).collect()).unwrap().updated
    } else {
        crate::cmd::reload::apply(&mut x.s, reloading.unwrap(), vec![Ok(old)]).unwrap().reloaded
    };
    assert!(updated.is_empty());
    assert_eq!(x.s.catalog.photo(x.id).unwrap(), &current);
    assert_eq!(x.s.catalog.photo(x.id).unwrap().content_hash, replacement);
}
