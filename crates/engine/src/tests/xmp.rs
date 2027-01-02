//! XMP sidecars end to end: save → delete library → re-import restores edits; auto-write; foreign
//! `crs:` sidecars; DNG-embedded XMP; read metadata from file (undoable).

use std::path::{Path, PathBuf};

use lightcraft_catalog::{ColorLabel, Flag, PhotoId};
use serde_json::json;

use super::review_face;
use crate::Session;
use crate::rename::{MoveFs, RealFs};

/// Whether `dir` is on a case-insensitive volume (the default on macOS and Windows): its path in upper case still resolves.
pub(crate) fn case_insensitive(dir: &Path) -> bool {
    Path::new(&dir.to_string_lossy().to_uppercase()).exists()
}

/// The same path, or the same file under another spelling (`a.XMP` and `a.xmp` on a case-insensitive volume). Fault
/// injectors match this way, so an injected failure fires whichever spelling the code under test uses for a file; on a
/// case-sensitive volume only identical paths match.
pub(crate) fn same_path_or_file(a: &Path, b: &Path) -> bool {
    a == b || RealFs.same_file(a, b)
}

/// The same path, or on a case-insensitive volume a path that differs only in ASCII case: the code under test may spell
/// a sidecar `.XMP` for a file stored as `.xmp` there, while on a case-sensitive volume it offers only the spelling that
/// exists.
pub(crate) fn same_path_for_volume(a: &Path, b: &Path) -> bool {
    a == b || (a.parent().is_some_and(case_insensitive) && a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()))
}

pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-xmp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_png(path: &Path, seed: u8) {
    let (w, h) = (40usize, 24usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 6) as u8, (i / w * 9) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

pub(crate) fn synthetic_psd_with_metadata(metadata: &lightcraft_meta::Metadata) -> Vec<u8> {
    let exif = lightcraft_meta::write_exif(metadata);
    let xmp = lightcraft_meta::write_xmp(metadata, None);
    let pixels = [40, 80, 120];
    let image = lightcraft_codecs::EncodeImage::new(1, 1, 3, lightcraft_codecs::Samples::U8(&pixels));
    let embedded = lightcraft_codecs::EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() };
    lightcraft_codecs::encode_psd(&image, &embedded).unwrap()
}

pub(crate) fn synthetic_psb_with_metadata(metadata: &lightcraft_meta::Metadata) -> Vec<u8> {
    let exif = lightcraft_meta::write_exif(metadata);
    let xmp = lightcraft_meta::write_xmp(metadata, None);
    let pixels = [1024u16, 2048, 3072];
    let image = lightcraft_codecs::EncodeImage::new(1, 1, 3, lightcraft_codecs::Samples::U16(&pixels));
    let embedded = lightcraft_codecs::EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() };
    let psd = lightcraft_codecs::encode_psd(&image, &embedded).unwrap();
    let colour_length = usize::try_from(u32::from_be_bytes(psd[26..30].try_into().unwrap())).unwrap();
    let resource_length_offset = 30 + colour_length;
    let resource_length = usize::try_from(u32::from_be_bytes(psd[resource_length_offset..resource_length_offset + 4].try_into().unwrap())).unwrap();
    let resource_end = resource_length_offset + 4 + resource_length;

    let mut psb = psd[..resource_end].to_vec();
    psb[4..6].copy_from_slice(&2u16.to_be_bytes());
    psb.extend_from_slice(&0u64.to_be_bytes()); // PSB layer and mask information length
    psb.extend_from_slice(&psd[resource_end + 4..]); // compression and uncompressed 16-bit pixel planes
    psb
}

fn only(s: &Session) -> PhotoId {
    s.catalog.photos().next().unwrap().id
}

/// Face-only commits/history must preserve both files and every develop-state marker.
fn assert_face_history_untouched(s: &Session, src: &std::path::Path, ids: &[PhotoId], bytes: &[u8], originals: &[Vec<u8>]) {
    assert_eq!(std::fs::read(src.join("a.xmp")).unwrap(), bytes);
    assert!(!src.join("b.xmp").exists());
    for (i, id) in ids.iter().enumerate() {
        let p = s.catalog.photo(*id).unwrap();
        assert!(!p.is_edited());
        assert!(p.edited.is_none());
        assert!(p.history.is_empty());
        assert!(p.versions.is_empty());
        assert_eq!(std::fs::read(src.join(if i == 0 { "a.png" } else { "b.png" })).unwrap(), originals[i]);
    }
}

/// Face metadata history preserves original bytes, sidecars and every developed-state marker.
#[test]
fn face_history_never_writes_sidecars_or_marks_photos_edited() {
    use lightcraft_meta::{Region, RegionKind};
    let src = temp_dir("face-history");
    for (file, seed) in [("a.png", 3), ("b.png", 9)] {
        write_png(&src.join(file), seed);
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let mut ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    ids.sort();
    assert_eq!(ids.len(), 2, "the bulk fixture must contain distinct photo contents");
    let rect = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.4 };
    for id in &ids {
        let mut meta = s.catalog.photo(*id).unwrap().meta.clone();
        meta.regions = vec![Region { rect, kind: RegionKind::Face, name: None, description: None }];
        s.commit("setup", lightcraft_catalog::Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
    }
    s.execute("photo.saveMetadataToFile", &json!({"ids":[ids[0].0]})).unwrap();
    let sidecar = src.join("a.xmp");
    let bytes = std::fs::read(&sidecar).unwrap();
    let originals: Vec<_> = ["a.png", "b.png"].iter().map(|n| std::fs::read(src.join(n)).unwrap()).collect();
    s.execute("library.xmpPreferences", &json!({"autoWrite":true})).unwrap();
    let faces: Vec<_> = ids.iter().map(|id| json!({"photo":id.0,"index":0})).collect();
    for (command, mut params) in [
        ("faces.nameFaces", json!({"faces":faces,"name":"Person"})),
        ("faces.ignore", json!({})),
        ("faces.ignore", json!({"ignored":false})),
        ("faces.renamePerson", json!({"from":"Person","to":"Renamed"})),
        ("faces.nameFaces", json!({"faces":faces,"name":null})),
        ("faces.setName", json!({"id":ids[0].0,"index":0,"name":"One"})),
        ("photo.setRegion", json!({"id":ids[0].0,"index":0,"rect":{"x0":0.2,"y0":0.2,"x1":0.5,"y1":0.5}})),
        ("photo.removeRegion", json!({"id":ids[0].0,"index":0})),
    ] {
        if command == "faces.ignore" {
            params["faces"] = ids.iter().map(|id| review_face(&mut s, *id, 0)).collect();
        }
        s.execute(command, &params).unwrap();
        if command == "faces.ignore" {
            let before = (s.catalog.revision, s.undo.len(), s.redo.len());
            assert_eq!(s.execute(command, &params).unwrap()["changed"], 0);
            assert_eq!((s.catalog.revision, s.undo.len(), s.redo.len()), before);
        }
        for history in [None, Some("edit.undo"), Some("edit.redo")] {
            if let Some(history) = history {
                s.execute(history, &json!({})).unwrap();
            }
            assert_face_history_untouched(&s, &src, &ids, &bytes, &originals);
        }
    }
    // No detector/model dependency: synthetic results use the production detector's commit path.
    let before_detection = s.catalog.photo(ids[0]).unwrap().meta.regions.clone();
    let mut meta = s.catalog.photo(ids[0]).unwrap().meta.clone();
    meta.regions.push(Region { rect, kind: RegionKind::Face, name: None, description: Some("Detected by synthetic test".into()) });
    let after_detection = meta.regions.clone();
    s.execute_fn("faces.detect", |s| {
        crate::cmd::face_detect::commit_detections(s, vec![lightcraft_catalog::Op::SetMeta { id: ids[0], meta: Box::new(meta) }])?;
        Ok(json!({}))
    })
    .unwrap();
    for history in [None, Some("edit.undo"), Some("edit.redo")] {
        if let Some(command) = history {
            s.execute(command, &json!({})).unwrap();
        }
        assert_eq!(&s.catalog.photo(ids[0]).unwrap().meta.regions, if history == Some("edit.undo") { &before_detection } else { &after_detection });
        assert_face_history_untouched(&s, &src, &ids, &bytes, &originals);
    }
    // Merging a catalog-only face step with a normal rating step must still allow XMP writes.
    s.execute("photo.rate", &json!({"ids":[ids[0].0],"rating":5})).unwrap();
    s.merge_undo(2, "mixed metadata");
    assert_eq!(s.undo.last().unwrap().sidecar_photos.as_deref(), Some(&[ids[0]][..]));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(ids[0]).unwrap().rating, 0);
    let packet = std::fs::read_to_string(&sidecar).unwrap();
    assert!(packet.contains("<xmp:Rating>0</xmp:Rating>"));
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("<xmp:Rating>5</xmp:Rating>"));
    // Direct history API calls must not leave a suppression flag for an unrelated next command.
    s.execute("faces.setName", &json!({"id":ids[1].0,"index":0,"name":"Direct"})).unwrap();
    s.undo_step().unwrap();
    s.execute("photo.rate", &json!({"ids":[ids[1].0],"rating":3})).unwrap();
    assert!(src.join("b.xmp").is_file());
    let _ = std::fs::remove_dir_all(src);
}

/// A nested face edit/history step must not suppress an ordinary change in either order.
#[test]
fn mixed_face_commands_preserve_ordinary_sidecar_writes() {
    use lightcraft_catalog::Op;
    use lightcraft_meta::{Region, RegionKind};
    for (case, action) in ["faces.ignore", "edit.undo", "edit.redo"].into_iter().enumerate() {
        for ordinary_first in [false, true] {
            let src = temp_dir(&format!("mixed-face-{case}-{ordinary_first}"));
            write_png(&src.join("face.png"), 7);
            let mut s = Session::new().with_fs();
            s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
            let id = only(&s);
            let mut meta = s.catalog.photo(id).unwrap().meta.clone();
            meta.regions = vec![Region {
                rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.4 },
                kind: RegionKind::Face,
                name: None,
                description: None,
            }];
            s.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
            let faces = json!({"faces": [review_face(&mut s, id, 0)]});
            if action != "faces.ignore" {
                s.execute("faces.ignore", &faces).unwrap();
            }
            if action == "edit.redo" {
                s.execute("edit.undo", &json!({})).unwrap();
            }
            s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
            s.execute_fn("mixed face and rating", |s| {
                // System metadata preserves the history stack needed by Undo/Redo; the face
                // edit cases also cover ordinary undoable commits inside execute_fn.
                let ordinary = |s: &mut Session| {
                    let op = Op::SetRating { id, rating: 5 };
                    if action == "faces.ignore" { s.commit("rating", op) } else { s.apply_system(op) }
                };
                if ordinary_first {
                    ordinary(s)?;
                }
                let empty = json!({});
                s.execute(action, if action == "faces.ignore" { &faces } else { &empty })?;
                s.execute("faces.ignored", &json!({}))?;
                if !ordinary_first {
                    ordinary(s)?;
                }
                Ok(json!({}))
            })
            .unwrap();
            let sidecar = src.join("face.xmp");
            let packet = std::fs::read(&sidecar).unwrap();
            assert!(String::from_utf8_lossy(&packet).contains("<xmp:Rating>5</xmp:Rating>"), "{action}, first={ordinary_first}");
            let ignored = s.catalog.photo(id).unwrap().meta.regions[0].kind == RegionKind::IgnoredFace;
            assert_eq!(ignored, action != "edit.undo");
            // Several nested catalog-only records still suppress writes, and neither policy
            // leaks into a later outer command.
            s.execute_fn("only face changes", |s| {
                for state in [!ignored, ignored] {
                    s.execute("faces.ignore", &json!({"faces": faces["faces"], "ignored": state}))?;
                }
                Ok(json!({}))
            })
            .unwrap();
            assert_eq!(std::fs::read(&sidecar).unwrap(), packet);
            s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
            assert!(std::fs::read_to_string(&sidecar).unwrap().contains("<xmp:Rating>3</xmp:Rating>"));
            let _ = std::fs::remove_dir_all(src);
        }
    }
}

/// A face-only edit must not rewrite an unrelated photo's externally changed XMP, even
/// inside a nested mixed command or a repeatedly merged history step in either direction.
#[test]
fn mixed_face_operations_write_only_the_ordinary_photos() {
    use lightcraft_catalog::{Op, Source};
    use lightcraft_meta::{Metadata, Region, RegionKind};
    for action in ["faces.ignore", "edit.undo", "edit.redo"] {
        for ordinary_first in [false, true] {
            let src = temp_dir(&format!("mixed-two-photos-{action}-{ordinary_first}"));
            write_png(&src.join("a.png"), 3);
            write_png(&src.join("b.png"), 9);
            let mut s = Session::new().with_fs();
            s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
            let photo = |name: &str| {
                s.catalog
                    .photos()
                    .find(|p| matches!(&p.source, Source::File { path } if Path::new(path).file_name().is_some_and(|n| n == name)))
                    .unwrap()
                    .id
            };
            let (a, b) = (photo("a.png"), photo("b.png"));
            let mut meta = s.catalog.photo(a).unwrap().meta.clone();
            meta.regions = vec![Region {
                rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.4 },
                kind: RegionKind::Face,
                name: None,
                description: None,
            }];
            s.commit("setup", Op::SetMeta { id: a, meta: Box::new(meta) }).unwrap();
            let faces = json!({"faces": [review_face(&mut s, a, 0)]});
            if action != "faces.ignore" {
                s.execute("faces.ignore", &faces).unwrap();
            }
            if action == "edit.redo" {
                s.execute("edit.undo", &json!({})).unwrap();
            }
            // This editor has not read the new external title. Any accidental auto-write of
            // A would replace that owned field with the stale catalog value.
            let external = lightcraft_meta::write_xmp(&Metadata { title: Some("External editor's newer title".into()), ..Default::default() }, None);
            std::fs::write(src.join("a.xmp"), &external).unwrap();
            s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
            s.execute_fn("outer mixed", |s| {
                s.execute_fn("inner mixed", |s| {
                    let ordinary = |s: &mut Session| {
                        let op = Op::SetRating { id: b, rating: 5 };
                        if action == "faces.ignore" { s.commit("rating", op) } else { s.apply_system(op) }
                    };
                    if ordinary_first {
                        ordinary(s)?;
                    }
                    let empty = json!({});
                    s.execute(action, if action == "faces.ignore" { &faces } else { &empty })?;
                    if !ordinary_first {
                        ordinary(s)?;
                    }
                    Ok(json!({}))
                })
            })
            .unwrap();
            let check = |s: &Session, rating: u8| {
                assert_eq!(std::fs::read(src.join("a.xmp")).unwrap(), external.as_bytes(), "{action}, ordinary_first={ordinary_first}");
                assert_eq!(s.catalog.photo(b).unwrap().rating, rating);
                assert!(std::fs::read_to_string(src.join("b.xmp")).unwrap().contains(&format!("<xmp:Rating>{rating}</xmp:Rating>")));
            };
            check(&s, 5);
            if action == "faces.ignore" {
                s.merge_undo(2, "face A and rating B");
                // Flatten the previous batch as continuing Lightroom imports do. The positive
                // write targets must survive this too.
                s.execute("photo.rate", &json!({"ids": [b.0], "rating": 3})).unwrap();
                s.merge_lightroom_undo(2, true);
                for _ in 0..2 {
                    s.execute("edit.undo", &json!({})).unwrap();
                    check(&s, 0);
                    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].kind, RegionKind::Face);
                    s.execute("edit.redo", &json!({})).unwrap();
                    check(&s, 3);
                    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].kind, RegionKind::IgnoredFace);
                }
            }
            // During a live preview of A, a face-only transition must not queue a deferred write
            // for A. The ordinary change to B still writes immediately.
            std::fs::remove_file(src.join("a.xmp")).unwrap();
            s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
            s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
            s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
            let ignored = s.catalog.photo(a).unwrap().meta.regions[0].kind == RegionKind::IgnoredFace;
            s.execute_fn("mixed restore or ignore", |s| {
                s.execute("faces.ignore", &json!({"faces": faces["faces"], "ignored": !ignored}))?;
                s.commit("rating", Op::SetRating { id: b, rating: 2 })?;
                Ok(json!({}))
            })
            .unwrap();
            assert!(!src.join("a.xmp").exists());
            assert!(std::fs::read_to_string(src.join("b.xmp")).unwrap().contains("<xmp:Rating>2</xmp:Rating>"));
            s.execute("develop.cancelInteraction", &json!({})).unwrap();
            assert!(!src.join("a.xmp").exists(), "cancelling the preview must not write a face-only change");
            assert_ne!(s.catalog.photo(a).unwrap().meta.regions[0].kind == RegionKind::IgnoredFace, ignored);
            // A later ordinary change in A must not inherit the previous suppression.
            s.execute("photo.rate", &json!({"ids": [a.0], "rating": 4})).unwrap();
            assert!(std::fs::read_to_string(src.join("a.xmp")).unwrap().contains("<xmp:Rating>4</xmp:Rating>"));
            let _ = std::fs::remove_dir_all(src);
        }
    }
}

#[test]
fn save_delete_library_reimport_restores_edits() {
    let src = temp_dir("roundtrip-src");
    let lib = temp_dir("roundtrip-lib");
    write_png(&src.join("dune.png"), 1);
    write_png(&src.join("plain.png"), 2);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("dune.png").to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    s.execute("photo.pick", &json!({})).unwrap();
    s.execute("photo.label", &json!({"label": "blue"})).unwrap();
    s.execute("photo.setMeta", &json!({"title": "Dune", "caption": "Evening light", "copyright": "© me", "keywords": ["sand", "dusk"]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.8})).unwrap();
    s.execute("develop.set", &json!({"control": "effects.clarity", "value": 25})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mask = s.develop_of(id).unwrap().masks[0].id;
    s.execute("develop.curve", &json!({"channel": "blue", "points": [[0.0, 0.1], [0.5, 0.6], [1.0, 1.0]], "mask": mask})).unwrap();
    let edited = s.catalog.photo(id).unwrap().clone();
    let r = s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    assert_eq!(r["written"][0], src.join("dune.xmp").to_string_lossy().as_ref(), "{r}");
    assert!(src.join("dune.xmp").is_file());
    assert!(!src.join("plain.xmp").exists());
    drop(s);

    // delete the library; a fresh library re-imports the folder
    std::fs::remove_dir_all(&lib).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(r["sidecars"], 1, "{r}");
    let p = s.catalog.photos().find(|p| p.file_name == "dune.png").unwrap().clone();
    assert_eq!(p.develop, edited.develop, "develop settings restored exactly");
    assert_eq!(p.develop.masks.len(), 1);
    assert_eq!(p.develop.masks[0].curve.blue.len(), 3, "the mask's local Curve");
    assert_eq!((p.rating, p.flag, p.label), (4, Flag::Pick, Some(ColorLabel::Blue)));
    assert_eq!(p.meta.title, "Dune");
    assert_eq!(p.meta.caption, "Evening light");
    assert_eq!(p.meta.copyright, "© me");
    assert_eq!(p.meta.keywords, vec!["sand".to_string(), "dusk".to_string()]);
    assert!(p.edited.is_some());
    let plain = s.catalog.photos().find(|p| p.file_name == "plain.png").unwrap();
    assert!(plain.develop.is_unedited() && plain.rating == 0);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The sidecar `text` as a LightCraft version without mask Curves and section eyes saves it after `edit`: it read
/// `lc:settings` without them, and replaces what it owns.
fn saved_by_a_version_without_mask_curves(text: &str, rating: i8, edit: impl Fn(&mut serde_json::Value)) -> String {
    let mut settings: serde_json::Value = serde_json::from_str(&lightcraft_meta::parse_xmp(text).unwrap().lc_settings.unwrap()).unwrap();
    for mask in settings["masks"].as_array_mut().unwrap() {
        let mask = mask.as_object_mut().unwrap();
        mask.remove("curve");
        mask.remove("disabled_sections");
    }
    edit(&mut settings);
    let metadata = lightcraft_meta::Metadata { rating: Some(rating), ..Default::default() };
    let fresh = lightcraft_meta::write_xmp_lc(&metadata, &[("settings", &settings.to_string()), ("flag", "none")]);
    let owned: Vec<&str> = crate::sidecar::OWNED.iter().copied().filter(|p| !p.starts_with("lcKeep:")).collect();
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: crate::sidecar::OWNED_IF_STATED };
    lightcraft_meta::merge_xmp(text, &fresh, rules).unwrap()
}

/// A LightCraft version without mask Curves drops them from `lc:settings` when it saves a sidecar this one wrote: the
/// copy it leaves alone gives them back to their masks, and only to those.
#[test]
fn mask_curves_outlive_a_save_by_a_version_without_them() {
    let src = temp_dir("mask-curve-older");
    let xmp = src.join("dune.xmp");
    write_png(&src.join("dune.png"), 1);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.join("dune.png").to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    for kind in ["radial", "linear", "radial"] {
        s.execute("mask.add", &json!({"kind": kind})).unwrap();
    }
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    assert!(!std::fs::read_to_string(&xmp).unwrap().contains("lcKeep"), "nothing more is written without a mask Curve");
    for mask in s.develop_of(id).unwrap().masks.iter().take(2).map(|m| m.id).collect::<Vec<_>>() {
        s.execute("develop.curve", &json!({"channel": "blue", "points": [[0.0, 0.1], [0.5, 0.6], [1.0, 1.0]], "mask": mask})).unwrap();
    }
    let second = s.develop_of(id).unwrap().masks[1].id;
    s.execute("mask.sectionEnabled", &json!({"id": second, "section": "curve", "enabled": false})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    let edited = s.develop_of(id).unwrap();
    let ours = std::fs::read_to_string(&xmp).unwrap();

    // its save of a rating, read here
    let older = saved_by_a_version_without_mask_curves(&ours, 3, |_| {});
    std::fs::write(&xmp, &older).unwrap();
    let read = s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "{read}");
    assert_eq!(s.develop_of(id).unwrap(), edited, "{read}");

    // its other edits stay: a deleted mask's curve goes with it, a mask that only took over its id has none
    let parse = |text: &str| {
        let sc = crate::sidecar::parse_sidecar(text, crate::crs::Target::Rendered).unwrap();
        let Some(crate::sidecar::DevelopPatch::Full(d)) = sc.develop else { panic!("no lc:settings") };
        (d.masks.iter().map(|m| m.curve.blue.len()).collect::<Vec<_>>(), sc.warnings)
    };
    let deleted = saved_by_a_version_without_mask_curves(&ours, 3, |v| drop(v["masks"].as_array_mut().unwrap().remove(0)));
    assert_eq!(parse(&deleted), (vec![3, 0], vec![]));
    let replaced = saved_by_a_version_without_mask_curves(&ours, 3, |v| v["masks"][0]["components"] = v["masks"][1]["components"].clone());
    let (curves, warnings) = parse(&replaced);
    assert_eq!(curves, [0, 3, 0]);
    assert_eq!(warnings.iter().flat_map(|w| w.fields.clone()).collect::<Vec<_>>(), ["Mask Curve"], "and it says so");

    // a curve reset here is gone from the copy too
    for mask in edited.masks.iter().map(|m| m.id) {
        s.execute("curve.reset", &json!({"mask": mask})).unwrap();
    }
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    assert!(!std::fs::read_to_string(&xmp).unwrap().contains("lcKeep"));
    let _ = std::fs::remove_dir_all(&src);
}

/// A LightCraft version without Whole Photo masks couldn't read an `lc:settings` that names one, and would replace all
/// of it on its next save: the sidecar holds a shape it knows, over the whole photo, which is read back as Whole Photo.
#[test]
fn whole_photo_masks_outlive_a_save_by_a_version_without_them() {
    use lightcraft_develop::MaskShape;
    let src = temp_dir("whole-photo-older");
    let xmp = src.join("dune.xmp");
    write_png(&src.join("dune.png"), 1);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.join("dune.png").to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
    s.execute("mask.add", &json!({"kind": "wholePhoto"})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"exposure": 0.5}})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "radial", "op": "subtract"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "wholePhoto", "op": "intersect"})).unwrap();
    let mask = s.develop_of(id).unwrap().masks[0].id;
    s.execute("develop.curve", &json!({"channel": "blue", "points": [[0.0, 0.1], [1.0, 1.0]], "mask": mask})).unwrap();
    // a gradient someone made as large as the one written for Whole Photo, which has to stay a gradient
    s.execute("mask.addComponent", &json!({"kind": "radial", "op": "add", "rx": 200_000.0, "ry": 300_000.0, "angle": 17.0})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    let edited = s.develop_of(id).unwrap();
    let large = &edited.masks[0].components.last().unwrap().shape;
    assert!(matches!(large, MaskShape::Radial { rx, ry, angle, .. } if (*rx, *ry, *angle) == (200_000.0, 300_000.0, 17.0)), "{large:?}");
    let ours = std::fs::read_to_string(&xmp).unwrap();

    // only shapes that version has, and what was written for Whole Photo covers wide and tall photos
    let written = lightcraft_meta::parse_xmp(&ours).unwrap().lc_settings.unwrap();
    assert!(!written.contains("wholePhoto"), "{written}");
    let older: lightcraft_develop::DevelopSettings = serde_json::from_str(&written).unwrap();
    for (w, h) in [(600, 100), (100, 600)] {
        let frame = lightcraft_pipeline::geometry::Frame::new(w, h, &older, true);
        let shape = &older.masks[0].components[0].shape;
        let alpha = lightcraft_pipeline::masks::shape_alpha_without_guide(shape, &frame, w, h, 0.0, None).unwrap();
        assert!(alpha.data.iter().all(|a| *a == 1.0), "{shape:?} on {w}×{h}");
    }

    // its save of a rating, read here: by this library and by one that imports the folder anew
    std::fs::write(&xmp, saved_by_a_version_without_mask_curves(&ours, 3, |_| {})).unwrap();
    let read = s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "{read}");
    assert_eq!(s.develop_of(id).unwrap(), edited, "{read}");
    let mut fresh = Session::new().with_fs();
    fresh.execute("library.import", &json!({"paths": [src.join("dune.png").to_string_lossy()]})).unwrap();
    assert_eq!(fresh.develop_of(only(&fresh)).unwrap(), edited);

    // the gradient moved there still covers the photo; resized, inverted or with another feather it is a gradient
    let first = |name: &str, value: serde_json::Value| {
        let text = saved_by_a_version_without_mask_curves(&ours, 3, |v| v["masks"][0]["components"][0]["shape"][name] = value.clone());
        let sc = crate::sidecar::parse_sidecar(&text, crate::crs::Target::Rendered).unwrap();
        let Some(crate::sidecar::DevelopPatch::Full(d)) = sc.develop else { panic!("no lc:settings") };
        d.masks[0].components[0].shape.clone()
    };
    assert_eq!(first("center", json!({"x": 0.9, "y": 0.1})), MaskShape::WholePhoto);
    assert!(matches!(first("rx", json!(0.3)), MaskShape::Radial { .. }));
    assert!(matches!(first("invert", json!(true)), MaskShape::Radial { .. }));
    assert!(matches!(first("feather", json!(0.0)), MaskShape::Radial { .. }));
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn mask_mixer_survives_an_older_sidecar_save_and_clears_on_reset() {
    use lightcraft_develop::Mixer;

    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mask = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].clone();
    let mut mixer = Mixer::default();
    mixer.orange.sat = 42.0;
    s.execute("mask.setColorSection", &json!({"id": mask, "section": "mixer", "value": mixer})).unwrap();
    s.execute("mask.sectionEnabled", &json!({"id": mask, "section": "mixer", "enabled": false})).unwrap();
    let packet = |s: &Session| crate::sidecar::sidecar_packet(s.catalog.photo(id).unwrap(), &s.catalog);
    let ours = packet(&s);
    let old = saved_by_a_version_without_mask_curves(&ours, 3, |v| {
        v["masks"][0].as_object_mut().unwrap().remove("mixer");
    });
    let read = crate::sidecar::parse_sidecar(&old, crate::crs::Target::Rendered).unwrap();
    let Some(crate::sidecar::DevelopPatch::Full(edited)) = read.develop else { panic!("no lc:settings") };
    assert_eq!(read.rating, Some(3));
    assert_eq!(edited.masks[0].mixer, mixer);
    assert!(!edited.masks[0].section_enabled("mixer"));

    s.execute("mask.adjust", &json!({"id": mask, "values": {}, "resetMixer": true})).unwrap();
    let fresh = packet(&s);
    let owned = crate::sidecar::owned_properties(&fresh, false, false);
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: crate::sidecar::OWNED_IF_STATED };
    let reset = lightcraft_meta::merge_xmp(&old, &fresh, rules).unwrap();
    assert!(!lightcraft_meta::parse_xmp(&reset).unwrap().properties.contains_key("lcKeep:maskMixers"));
}

#[test]
fn auto_write_and_naming_preference() {
    let src = temp_dir("auto");
    let lib = temp_dir("auto-lib");
    write_png(&src.join("a.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    assert!(!src.join("a.xmp").exists(), "auto-write is off by default");

    let v = s.execute("library.xmpPreferences", &json!({"autoWrite": true, "naming": "full"})).unwrap();
    assert_eq!(v, json!({"autoWrite": true, "naming": "full", "regionFrame": "detect"}));
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    let sidecar = src.join("a.png.xmp");
    assert!(sidecar.is_file());
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("<xmp:Rating>5</xmp:Rating>"));
    // a slider drag writes once, at the end
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
    let exposure = |p: &Path| match crate::sidecar::parse_sidecar(&std::fs::read_to_string(p).unwrap(), crate::crs::Target::Rendered).unwrap().develop
    {
        Some(crate::sidecar::DevelopPatch::Full(d)) => d.light.exposure,
        other => panic!("{other:?}"),
    };
    assert_eq!(exposure(&sidecar), 0.0, "not written mid-drag");
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert_eq!(exposure(&sidecar), 1.5);
    // undo rewrites too
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(exposure(&sidecar), 0.0);

    // the preference persists with the library
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.xmp.auto_write);
    assert_eq!(s.xmp.naming, crate::sidecar::SidecarNaming::Full);
    let v = s.execute("library.toggleAutoWriteXmp", &json!({})).unwrap();
    assert_eq!(v["autoWrite"], false);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn auto_write_during_a_drag_defers_only_the_photo_being_previewed() {
    let src = temp_dir("drag-other-photo");
    let lib = temp_dir("drag-other-library");
    write_png(&src.join("drag.png"), 3);
    write_png(&src.join("other.png"), 4);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src]})).unwrap();
    let id = |name| s.catalog.photos().find(|p| p.file_name == name).unwrap().id.0;
    let (drag, other) = (id("drag.png"), id("other.png"));
    s.execute("library.select", &json!({"ids": [drag]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();

    // Both ratings commit together. Only the dragged photo has an uncommitted exposure.
    s.execute("photo.rate", &json!({"ids": [drag, other], "rating": 4})).unwrap();
    let rated = |file| std::fs::read_to_string(src.join(file)).is_ok_and(|text| text.contains("<xmp:Rating>4</xmp:Rating>"));
    assert!(rated("other.xmp"), "the other photo's rating must reach its sidecar during the drag");
    assert!(!src.join("drag.xmp").exists(), "the preview must not reach disk");
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert!(rated("drag.xmp"));
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn auto_write_keeps_a_committed_rating_when_a_drag_is_cancelled_or_returns_to_its_start() {
    for cancel in [true, false] {
        let src = temp_dir("drag-rating");
        let lib = temp_dir("drag-rating-library");
        write_png(&src.join("drag.png"), 3);
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.execute("library.import", &json!({"paths": [src]})).unwrap();
        let id = s.active().unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
        s.execute("photo.rate", &json!({"ids":[id], "rating":4})).unwrap();
        let sidecar = src.join("drag.xmp");
        assert!(!sidecar.exists(), "the live preview must stay out of XMP");
        if cancel {
            s.execute("develop.cancelInteraction", &json!({})).unwrap();
        } else {
            s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.0})).unwrap();
            s.execute("develop.endInteraction", &json!({})).unwrap();
        }
        assert_eq!(s.catalog.photo(id).unwrap().rating, 4);
        let text = std::fs::read_to_string(sidecar).expect("the committed rating still needs a sidecar");
        assert!(text.contains("<xmp:Rating>4</xmp:Rating>"));
        let written = crate::sidecar::parse_sidecar(&text, crate::crs::Target::Rendered).unwrap();
        assert!(matches!(written.develop, Some(crate::sidecar::DevelopPatch::Full(d)) if d.light.exposure == 0.0));
        drop(s);
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&lib);
    }
}

#[test]
fn retry_waits_for_the_dragged_photo_but_writes_the_other_waiting_sidecars() {
    let src = temp_dir("drag-retry");
    write_png(&src.join("drag.png"), 3);
    write_png(&src.join("other.png"), 4);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths":[src]})).unwrap();
    let drag = s.catalog.photos().find(|p| p.file_name == "drag.png").unwrap().id;
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let (a, b) = (src.join("drag.xmp"), src.join("other.xmp"));
    // Both destinations are temporarily unavailable, including for a privileged test process.
    for path in [&a, &b] {
        std::fs::create_dir(path).unwrap();
    }
    let ids = s.visible_cloned();
    s.execute("photo.rate", &json!({"ids":ids, "rating":4})).unwrap();
    assert_eq!(s.unsaved_sidecars(), 2);
    for path in [&a, &b] {
        std::fs::remove_dir(path).unwrap();
    }
    s.execute("library.select", &json!({"ids":[drag]})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control":"light.exposure", "value":1.5})).unwrap();
    let retry = s.execute("library.retrySidecars", &json!({})).unwrap();
    assert_eq!(retry, json!({"written":1,"waiting":1}));
    assert!(!a.exists() && b.is_file());
    s.execute("develop.cancelInteraction", &json!({})).unwrap();
    s.execute("library.retrySidecars", &json!({})).unwrap();
    assert_eq!(s.unsaved_sidecars(), 0);
    assert!(std::fs::read_to_string(a).unwrap().contains("<xmp:Rating>4</xmp:Rating>"));
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn a_failed_write_during_a_drag_cannot_retry_against_another_librarys_photo() {
    let root = temp_dir("drag-retry-switch");
    let mut s = Session::new().with_fs();
    let open_pair = |s: &mut Session, name: &str| {
        let src = root.join(name);
        std::fs::create_dir_all(&src).unwrap();
        write_png(&src.join("drag.png"), 3);
        write_png(&src.join("other.png"), 4);
        s.open_library(root.join(format!("{name}-lib")), false).unwrap();
        s.execute("library.import", &json!({"paths":[src]})).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite":true})).unwrap();
        let id = |file| s.catalog.photos().find(|p| p.file_name == file).unwrap().id;
        (id("drag.png"), id("other.png"), src.join("other.xmp"))
    };
    let (drag, other, old) = open_pair(&mut s, "before");
    std::fs::create_dir(&old).unwrap();
    s.execute("library.select", &json!({"ids":[drag]})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
    s.execute("photo.rate", &json!({"ids":[other],"rating":4})).unwrap();
    assert_eq!(s.unsaved_sidecars(), 1);
    s.execute("develop.cancelInteraction", &json!({})).unwrap();
    let (_, replacement, new) = open_pair(&mut s, "after");
    assert_eq!(other, replacement, "photo numbers are local to a library");
    assert_eq!(s.retry_unsaved_sidecars(), 0, "no write was requested in this library");
    assert!(!new.exists());
    assert_eq!(s.unsaved_sidecars(), 0);
    assert!(s.take_library_notices().iter().any(|w| w.kind == crate::library::LibraryWarningKind::Sidecars));
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Hand-written sidecar in the style other raw developers use (attribute form, `crs:` fields).
const FOREIGN: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmp:Rating="3" xmp:Label="Red"
    crs:ProcessVersion="11.0" crs:IncrementalTemperature="+20" crs:IncrementalTint="-5"
    crs:Exposure2012="+1.10" crs:Shadows2012="+35" crs:Vibrance="+15" crs:Clarity2012="+10"
    crs:SplitToningShadowHue="220" crs:SplitToningShadowSaturation="18"
    crs:HasCrop="True" crs:CropLeft="0.1" crs:CropTop="0" crs:CropRight="0.9" crs:CropBottom="1" crs:CropAngle="0">
   <dc:subject><rdf:Bag><rdf:li>harbour</rdf:li></rdf:Bag></dc:subject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

#[test]
fn foreign_crs_sidecar_on_import_and_read_from_file() {
    let src = temp_dir("foreign");
    write_png(&src.join("harbour.png"), 4);
    std::fs::write(src.join("harbour.xmp"), FOREIGN).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["sidecars"], 1);
    let p = s.catalog.photos().next().unwrap().clone();
    assert_eq!((p.rating, p.label), (3, Some(ColorLabel::Red)));
    assert_eq!(p.meta.keywords, vec!["harbour".to_string()]);
    let d = &p.develop;
    assert_eq!((d.light.exposure, d.light.shadows, d.color.vibrance, d.effects.clarity), (1.1, 35.0, 15.0, 10.0));
    assert!(d.wb.temp > 6500.0 && d.wb.tint == -5.0, "relative WB for a rendered file: {:?}", d.wb);
    assert_eq!((d.grading.shadows.hue, d.grading.shadows.sat), (220.0, 18.0));
    assert_eq!((d.crop.geometry.rect.x0, d.crop.geometry.rect.x1), (0.1, 0.9));
    assert!(s.render_now(p.id, 32, 32).is_ok());

    // change things, then read the sidecar again: one undo step restores the edits
    s.execute("library.select", &json!({"ids": [p.id.0]})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    let r = s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(r["read"].as_array().unwrap().len(), 1, "{r}");
    let q = s.catalog.photo(p.id).unwrap();
    assert_eq!(q.rating, 3);
    assert_eq!(q.develop.light.exposure, 1.1);
    s.execute("edit.undo", &json!({})).unwrap();
    let q = s.catalog.photo(p.id).unwrap();
    assert_eq!((q.rating, q.develop.light.exposure), (1, 0.0));
    // no sidecar → reported, not an error
    std::fs::remove_file(src.join("harbour.xmp")).unwrap();
    let r = s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(r["failed"].as_array().unwrap().len(), 1);
    assert!(r.get("warnings").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar with only `crs:` develop settings, as LRTimelapse writes them (issue #934).
fn crs_exposure_sidecar(exposure: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Version="15.0" crs:Exposure2012="{exposure}"/></rdf:RDF></x:xmpmeta>"#
    )
}

/// Issue #934: with auto-write on, Read Metadata from File wrote what it had just read straight back
/// into the sidecar, adding our `lc:settings`. Reading leaves the file byte for byte; an edit made
/// after it is still written.
#[test]
fn reading_metadata_leaves_the_sidecar_alone_with_auto_write_on() {
    let src = temp_dir("read-no-autowrite");
    write_png(&src.join("frame.png"), 6);
    let sidecar = src.join("frame.xmp");
    std::fs::write(&sidecar, crs_exposure_sidecar("0.5")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = only(&s);
    assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 0.5);
    // something for the read to change back (auto-write is still off, so the file stays as it is)
    s.execute("develop.reset", &json!({"ids": [id.0]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let before = std::fs::read(&sidecar).unwrap();
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["read"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 0.5, "the sidecar was read");
    let now = std::fs::read(&sidecar).unwrap();
    assert!(now == before, "reading leaves the sidecar byte for byte, but it is now:\n{}", String::from_utf8_lossy(&now));
    // a develop edit afterwards is still written (only the read is exempt)
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": 0.9})).unwrap();
    let after = std::fs::read_to_string(&sidecar).unwrap();
    match crate::sidecar::parse_sidecar(&after, crate::crs::Target::Rendered).unwrap().develop {
        Some(crate::sidecar::DevelopPatch::Full(d)) => assert_eq!(d.light.exposure, 0.9),
        other => panic!("the edit wasn't auto-written: {other:?}\n{after}"),
    }
    assert!(after.contains(r#"crs:Exposure2012="0.5""#), "the other app's settings are kept: {after}");
    let _ = std::fs::remove_dir_all(&src);
}

/// The open-time keyword repair runs outside a command, so it writes the repaired photos' sidecars itself
/// when automatic XMP writing is on (CodeRabbit on #2922): another app reading the sidecar sees one keyword a line.
#[test]
fn the_keyword_repair_writes_the_sidecar_with_auto_write_on() {
    let src = temp_dir("split-keywords-autowrite");
    write_png(&src.join("frame.png"), 6);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let id = only(&s);
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.keywords = vec!["Bride\r\nGroom".into()];
    s.catalog.apply(lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    assert_eq!(s.split_multiline_keywords(), 1);
    let xmp = std::fs::read_to_string(src.join("frame.xmp")).expect("the sidecar is written");
    assert!(xmp.contains(">Bride<") && xmp.contains(">Groom<") && !xmp.contains("Bride\r") && !xmp.contains("Bride\n"), "{xmp}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Edit Capture Time is written to the sidecar with auto-write on, like every other change the
/// sidecar carries: another app sees the corrected time, and so does a library rebuilt from the
/// sidecars for a file with no capture time of its own (a time embedded in the file is kept over
/// the sidecar's: [`crate::sidecar::merge_into`]).
#[test]
fn edit_capture_time_writes_the_sidecar_with_auto_write_on() {
    let src = temp_dir("capture-time-autowrite");
    write_png(&src.join("scan.png"), 7);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let id = only(&s);
    let r = s.execute("photo.setCaptureTime", &json!({"ids": [id.0], "time": "1987-06-05T04:03:02"})).unwrap();
    assert_eq!(r["changed"], 1, "{r}");
    let xmp = std::fs::read_to_string(src.join("scan.xmp")).expect("the sidecar is written");
    assert!(xmp.contains("1987-06-05T04:03:02"), "{xmp}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Undoing Edit Capture Time on a photo that had no capture time takes the date out of the sidecar
/// again (the capture time is LightCraft's once edited, as an edited position is), so Read
/// Metadata from File doesn't bring the undone time back.
#[test]
fn undoing_edit_capture_time_takes_it_out_of_the_sidecar_with_auto_write_on() {
    let src = temp_dir("capture-time-undo");
    write_png(&src.join("scan.png"), 7);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let id = only(&s);
    // a photo with no capture time (one from a Lightroom catalog, say: an import dates a file by
    // its modification time)
    s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: None }).unwrap();
    s.execute("photo.setCaptureTime", &json!({"ids": [id.0], "time": "1987-06-05T04:03:02"})).unwrap();
    let sidecar = src.join("scan.xmp");
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("1987-06-05"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().captured, None);
    let xmp = std::fs::read_to_string(&sidecar).unwrap();
    assert!(!xmp.contains("1987-06-05"), "the undone time left the sidecar: {xmp}");
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    let captured = s.catalog.photo(id).unwrap().captured.clone();
    assert!(!captured.as_deref().is_some_and(|c| c.starts_with("1987-06-05")), "not brought back by a re-read: {captured:?}");
    let _ = std::fs::remove_dir_all(&src);
}

/// With automatic writing off, an Edit Capture Time saved to the sidecar and then undone still
/// leaves the sidecar when it is saved after the library was closed and opened again: which photos'
/// capture time is LightCraft's is kept with the library (`prefs.json` `capturedOwned`).
#[test]
fn an_undone_capture_time_leaves_the_sidecar_after_a_reopen() {
    let src = temp_dir("capture-time-reopen");
    let lib = temp_dir("capture-time-reopen-lib");
    write_png(&src.join("scan.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: None }).unwrap();
    let sidecar = src.join("scan.xmp");
    s.execute("photo.setCaptureTime", &json!({"ids": [id.0], "time": "1987-06-05T04:03:02"})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("1987-06-05"));
    s.execute("edit.undo", &json!({})).unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.captured_edited.contains(&id), "kept with the library");
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    let xmp = std::fs::read_to_string(&sidecar).unwrap();
    assert!(!xmp.contains("1987-06-05"), "the undone time left the sidecar: {xmp}");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #934, the round trip the write-back broke: after a read with auto-write on, another app
/// changes `crs:Exposure2012` from 0.5 to 1.2 (keeping the rest of the file), and the next read
/// takes 1.2.
#[test]
fn a_crs_change_after_a_read_is_taken_with_auto_write_on() {
    let src = temp_dir("read-then-crs-change");
    write_png(&src.join("frame.png"), 7);
    let sidecar = src.join("frame.xmp");
    std::fs::write(&sidecar, crs_exposure_sidecar("0.5")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 0.5);
    // the other app edits the file as it is now
    let text = std::fs::read_to_string(&sidecar).unwrap();
    let changed = text.replace(r#"crs:Exposure2012="0.5""#, r#"crs:Exposure2012="1.2""#);
    assert_ne!(changed, text);
    std::fs::write(&sidecar, changed).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 1.2, "the second read takes the other app's exposure");
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar with keywords as Lightroom Classic and darktable write them: names in `dc:subject`,
/// paths in `lr:hierarchicalSubject`.
const KEYWORDED: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:lr="http://ns.adobe.com/lightroom/1.0/"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmp:Rating="0" crs:Exposure2012="+0.40">
   <dc:subject><rdf:Bag><rdf:li>Places</rdf:li><rdf:li>Italy</rdf:li><rdf:li>Rome</rdf:li><rdf:li>sunset</rdf:li></rdf:Bag></dc:subject>
   <lr:hierarchicalSubject><rdf:Bag><rdf:li>Places|Italy|Rome</rdf:li><rdf:li>sunset</rdf:li></rdf:Bag></lr:hierarchicalSubject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

/// Saving a sidecar keeps keywords where other applications look for them: names in `dc:subject`
/// and paths in `lr:hierarchicalSubject`, each property once. LightCraft 0.13 wrote the paths into
/// `dc:subject` (`Places|Italy|Rome`), so after any change, even a rating, a search for "Rome" in
/// another DAM no longer found the photo. A sidecar written that way is put right on the next save,
/// and keywords added here keep their hierarchy when the sidecar is read back.
#[test]
fn saving_a_sidecar_writes_keyword_names_flat_and_paths_hierarchical() {
    let src = temp_dir("keywords-flat");
    write_png(&src.join("rome.png"), 8);
    let sidecar = src.join("rome.xmp");
    std::fs::write(&sidecar, KEYWORDED).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = only(&s);
    assert_eq!(s.catalog.photo(id).unwrap().meta.keywords, ["Places|Italy|Rome", "sunset"]);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();

    let lists = |text: &str| {
        let x = lightcraft_meta::parse_xmp(text).unwrap();
        (x.metadata.keywords, x.metadata.hierarchical_keywords)
    };
    let text = std::fs::read_to_string(&sidecar).unwrap();
    let (flat, hierarchical) = lists(&text);
    assert_eq!(flat, ["Places", "Italy", "Rome", "sunset"], "names, not paths, in dc:subject:\n{text}");
    assert_eq!(hierarchical, ["Places|Italy|Rome", "sunset"], "{text}");
    assert_eq!(text.matches("<dc:subject>").count(), 1, "{text}");
    assert_eq!(text.matches("lr:hierarchicalSubject>").count(), 2, "one lr:hierarchicalSubject, opened and closed:\n{text}");
    assert!(text.contains("<xmp:Rating>3</xmp:Rating>") && text.contains(r#"crs:Exposure2012="+0.40""#), "{text}");

    // a keyword added here keeps its hierarchy through the file
    s.execute("photo.setMeta", &json!({"ids": [id.0], "keywords": ["Places|Italy|Rome", "sunset", "people|Ada"]})).unwrap();
    let (flat, hierarchical) = lists(&std::fs::read_to_string(&sidecar).unwrap());
    assert_eq!(flat, ["Places", "Italy", "Rome", "sunset", "people", "Ada"]);
    assert_eq!(hierarchical, ["Places|Italy|Rome", "sunset", "people|Ada"]);
    s.execute("photo.setMeta", &json!({"ids": [id.0], "keywords": []})).unwrap();
    let text = std::fs::read_to_string(&sidecar).unwrap();
    assert!(!text.contains("dc:subject") && !text.contains("lr:hierarchicalSubject"), "clearing keywords clears both lists:\n{text}");
    s.execute("edit.undo", &json!({})).unwrap(); // undo rewrites the sidecar with the three keywords
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.keywords, ["Places|Italy|Rome", "sunset", "people|Ada"], "read back as written");

    // a sidecar from LightCraft 0.13 (paths in dc:subject) reads as paths and is written properly
    let old = KEYWORDED
        .replace("<rdf:li>Places</rdf:li><rdf:li>Italy</rdf:li><rdf:li>Rome</rdf:li>", "<rdf:li>Places|Italy|Rome</rdf:li>")
        .replace("<lr:hierarchicalSubject><rdf:Bag><rdf:li>Places|Italy|Rome</rdf:li><rdf:li>sunset</rdf:li></rdf:Bag></lr:hierarchicalSubject>", "");
    std::fs::write(&sidecar, old).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.keywords, ["Places|Italy|Rome", "sunset"]);
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 4})).unwrap();
    let (flat, hierarchical) = lists(&std::fs::read_to_string(&sidecar).unwrap());
    assert_eq!(flat, ["Places", "Italy", "Rome", "sunset"]);
    assert_eq!(hierarchical, ["Places|Italy|Rome", "sunset"]);
    let _ = std::fs::remove_dir_all(&src);
}

/// Lightroom's default profiles (`Adobe Standard`, `Adobe Color`) are named by nearly every sidecar
/// and our own starting look stands in for them: importing one gives no camera-profile warning.
#[test]
fn default_lightroom_profiles_are_not_reported() {
    let src = temp_dir("xmp-default-profile");
    for (i, name) in ["Adobe Standard", "Adobe Color"].into_iter().enumerate() {
        let photo = src.join(format!("p{i}.png"));
        write_png(&photo, 6);
        let xmp = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        crs:CameraProfile="{name}" crs:Exposure2012="0.5"/>
    </rdf:RDF></x:xmpmeta>"#
        );
        std::fs::write(src.join(format!("p{i}.xmp")), xmp).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
        let none = Vec::new();
        let warnings = r["warnings"].as_array().unwrap_or(&none);
        assert!(!warnings.iter().any(|w| w["code"] == "cameraProfile"), "{name}: {r}");
        assert_eq!(s.catalog.photos().next().unwrap().develop.light.exposure, 0.5, "{name}: the edits still import");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Foreign profile names and saved Upright matrices that can't be applied stay visible without
/// pretending their proprietary colour or coordinate data was imported (this packet's Upright
/// version is not the measured one: `tests_upright` covers the matrices that are imported).
/// Diagnostics are per-photo report data; importing a file without XMP remains quiet, and the
/// source packet is never rewritten.
#[test]
fn foreign_profile_and_upright_import_diagnostics_are_actionable() {
    let src = temp_dir("xmp-diagnostics");
    let photo = src.join("faithful.png");
    write_png(&photo, 6);
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        crs:CameraProfile="Camera Faithful" crs:Exposure2012="1.68" crs:PerspectiveUpright="1"
        crs:UprightVersion="151388161" crs:UprightTransformCount="6"
        crs:UprightCenterNormX="0.554156" crs:UprightCenterNormY="0.529745"
        crs:UprightTransform_1="0.897233402,-0.013204641,-0.030578613,-0.096087436,0.953621255,0.003270197,-0.157075841,-0.043520282,1.000000000"/>
    </rdf:RDF></x:xmpmeta>"#;
    let sidecar = src.join("faithful.xmp");
    std::fs::write(&sidecar, xmp).unwrap();
    let before = std::fs::read(&sidecar).unwrap();
    let photo_path = photo.to_string_lossy().to_string();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    let warnings = r["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w["code"] == "cameraProfile" && w["profile"] == "Camera Faithful"), "{r}");
    assert!(warnings.iter().any(|w| w["code"] == "uprightGeometry" && w["mode"] == "auto"), "{r}");
    assert!(warnings.iter().all(|w| w.get("fields").is_none()), "{r}");
    let import_warnings: Vec<crate::import::ImportWarning> =
        warnings.iter().cloned().map(serde_json::from_value).collect::<std::result::Result<_, _>>().unwrap();
    let import_profile = import_warnings.iter().find(|w| w.code == crate::import::ImportWarningCode::CameraProfile).unwrap();
    assert_eq!(import_profile.path, photo_path);
    assert_eq!(import_profile.profile.as_deref(), Some("Camera Faithful"));
    assert!(import_profile.fields.is_empty());
    let import_upright = import_warnings.iter().find(|w| w.code == crate::import::ImportWarningCode::UprightGeometry).unwrap();
    assert_eq!(import_upright.path, photo_path);
    assert_eq!(import_upright.mode, Some(crate::import::ImportUprightMode::Auto));
    assert!(import_upright.fields.is_empty());
    let p = s.catalog.photos().next().unwrap().clone();
    assert_eq!(p.develop.profile.id, "lc.color");
    assert_eq!(p.develop.light.exposure, 1.68);
    assert_eq!(std::fs::read(&sidecar).unwrap(), before, "import never rewrites foreign XMP");

    // Metadata reread carries same structured diagnostics, with each saved Upright mode typed.
    let reread = s.execute("photo.readMetadataFromFile", &json!({"ids": [p.id.0]})).unwrap();
    let reread_wires = reread["warnings"].as_array().unwrap();
    assert!(reread_wires.iter().all(|w| w.get("fields").is_none()), "{reread}");
    let reread_warnings: Vec<crate::import::ImportWarning> =
        reread_wires.iter().cloned().map(serde_json::from_value).collect::<std::result::Result<_, _>>().unwrap();
    let reread_profile = reread_warnings.iter().find(|w| w.code == crate::import::ImportWarningCode::CameraProfile).unwrap();
    assert_eq!(reread_profile.path, photo_path);
    assert_eq!(reread_profile.profile.as_deref(), Some("Camera Faithful"));
    assert!(reread_profile.fields.is_empty());
    let reread_upright = reread_warnings.iter().find(|w| w.code == crate::import::ImportWarningCode::UprightGeometry).unwrap();
    assert_eq!(reread_upright.path, photo_path);
    assert_eq!(reread_upright.mode, Some(crate::import::ImportUprightMode::Auto));
    assert!(reread_upright.fields.is_empty());
    assert!(
        reread["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "cameraProfile" && w["profile"] == "Camera Faithful" && w["path"] == photo_path),
        "{reread}"
    );
    assert!(reread["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "uprightGeometry" && w["mode"] == "auto"), "{reread}");
    // Lightroom's values: 2 Full, 3 Level, 4 Vertical (issue #205)
    for (source, mode) in [("2", "full"), ("3", "level"), ("4", "vertical"), ("5", "guided"), ("9", "unknown")] {
        let mode_xmp = xmp.replace("crs:PerspectiveUpright=\"1\"", &format!("crs:PerspectiveUpright=\"{source}\""));
        std::fs::write(&sidecar, mode_xmp).unwrap();
        let reread = s.execute("photo.readMetadataFromFile", &json!({"ids": [p.id.0]})).unwrap();
        assert!(reread["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "uprightGeometry" && w["mode"] == mode), "{source}: {reread}");
    }
    // with Upright Off Lightroom applies none of its saved matrices: nothing to warn about
    std::fs::write(&sidecar, xmp.replace("crs:PerspectiveUpright=\"1\"", "crs:PerspectiveUpright=\"0\"")).unwrap();
    let reread = s.execute("photo.readMetadataFromFile", &json!({"ids": [p.id.0]})).unwrap();
    assert!(reread["warnings"].as_array().into_iter().flatten().all(|w| w["code"] != "uprightGeometry"), "{reread}");
    std::fs::write(&sidecar, xmp).unwrap();

    // A foreign name colliding with a built-in profile label remains warning metadata only.
    let collision = src.join("collision.png");
    write_png(&collision, 8);
    std::fs::write(src.join("collision.xmp"), xmp.replace("Camera Faithful", "Color")).unwrap();
    let collision_report = s.execute("library.import", &json!({"paths": [collision.to_string_lossy()]})).unwrap();
    assert!(
        collision_report["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "cameraProfile" && w["profile"] == "Color"),
        "{collision_report}"
    );
    let collision_photo = s.catalog.photos().find(|photo| photo.file_name == "collision.png").unwrap();
    assert_eq!(collision_photo.develop.profile.id, "lc.color");

    let unmapped = crate::import::ImportWarning {
        path: photo_path.clone(),
        code: crate::import::ImportWarningCode::UnmappedXmp,
        profile: None,
        mode: None,
        fields: vec!["Tint".into()],
    };
    let unmapped_wire = serde_json::to_value(&unmapped).unwrap();
    assert_eq!(serde_json::from_value::<crate::import::ImportWarning>(unmapped_wire).unwrap(), unmapped);

    // A second import still diagnoses the untouched foreign packet, while an XMP-free photo does not.
    drop(s);
    let clean = src.join("clean.png");
    write_png(&clean, 7);
    let mut s = Session::new().with_fs();
    let clean_report = s.execute("library.import", &json!({"paths": [clean.to_string_lossy()]})).unwrap();
    assert!(clean_report.get("warnings").is_none(), "{clean_report}");
    let repeat = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    assert_eq!(repeat["warnings"].as_array().unwrap().len(), 2, "{repeat}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Unmapped XMP splits into adjustments that may make the photo differ and non-rendering
/// bookkeeping that cannot: each kind is its own report warning with its own code (#3050).
#[test]
fn digests_report_as_skipped_metadata_next_to_real_adjustments() {
    let src = temp_dir("xmp-metadata-split");
    let both = src.join("both.png");
    write_png(&both, 6);
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        crs:Exposure2012="0.50" crs:ColorVariance="-50" crs:AutoToneDigest="0123456789ABCDEF0123456789ABCDEF"/>
    </rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("both.xmp"), xmp).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [both.to_string_lossy()]})).unwrap();
    let warnings = r["warnings"].as_array().unwrap();
    let adjustment = warnings.iter().find(|w| w["code"] == "unmappedXmp").unwrap_or_else(|| panic!("{r}"));
    assert_eq!(adjustment["fields"], json!(["ColorVariance"]), "{r}");
    let metadata = warnings.iter().find(|w| w["code"] == "skippedXmpMetadata").unwrap_or_else(|| panic!("{r}"));
    assert_eq!(metadata["fields"], json!(["AutoToneDigest"]), "{r}");
    assert_eq!(warnings.len(), 2, "each kind is one warning: {r}");

    // A packet with only bookkeeping never claims an adjustment was dropped.
    let quiet = src.join("quiet.png");
    write_png(&quiet, 7);
    std::fs::write(
        src.join("quiet.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        crs:Exposure2012="0.50" crs:AutoToneDigest="FEDCBA9876543210FEDCBA9876543210"
        crs:AutoToneDigestNoSat="0123456789ABCDEF0123456789ABCDEF"/>
    </rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let r2 = s.execute("library.import", &json!({"paths": [quiet.to_string_lossy()]})).unwrap();
    let warnings2 = r2["warnings"].as_array().unwrap();
    assert!(warnings2.iter().all(|w| w["code"] != "unmappedXmp"), "{r2}");
    assert!(warnings2.iter().any(|w| w["code"] == "skippedXmpMetadata"), "{r2}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A dropped spot stays an adjustment even when its component happens to be named like a
/// digest: the rendered photo changes (#3050).
#[test]
fn a_dropped_spot_stays_an_adjustment_even_named_like_a_digest() {
    let src = temp_dir("xmp-spot-digest");
    let photo = src.join("spot.png");
    write_png(&photo, 6);
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="0.50"
        crs:AutoToneDigest="0123456789ABCDEF0123456789ABCDEF">
       <crs:RetouchAreas><rdf:Seq>
        <rdf:li><rdf:Description crs:SpotType="heal">
         <crs:Masks><rdf:Seq><rdf:li crs:What="Mask/FutureDigest" crs:Top="0.48" crs:Left="0.49" crs:Bottom="0.52" crs:Right="0.51"/></rdf:Seq></crs:Masks>
        </rdf:Description></rdf:li>
       </rdf:Seq></crs:RetouchAreas>
      </rdf:Description></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("spot.xmp"), xmp).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    let warnings = r["warnings"].as_array().unwrap();
    let adjustment = warnings.iter().find(|w| w["code"] == "unmappedXmp").unwrap_or_else(|| panic!("{r}"));
    assert!(adjustment["fields"].as_array().unwrap().iter().any(|f| f == "Spot: FutureDigest"), "{r}");
    let metadata = warnings.iter().find(|w| w["code"] == "skippedXmpMetadata").unwrap_or_else(|| panic!("{r}"));
    assert_eq!(metadata["fields"], json!(["AutoToneDigest"]), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

const MWG_REGIONS: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
    xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#"
    xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
   <mwg-rs:Regions>
    <rdf:Description>
     <mwg-rs:AppliedToDimensions stDim:w="100" stDim:h="100" stDim:unit="pixel"/>
     <mwg-rs:RegionList>
      <rdf:Bag>
       <rdf:li>
        <rdf:Description mwg-rs:Name="Jane Doe" mwg-rs:Type="Face">
         <mwg-rs:Area stArea:x="0.5" stArea:y="0.5" stArea:w="0.3" stArea:h="0.4" stArea:unit="normalized"/>
        </rdf:Description>
       </rdf:li>
      </rdf:Bag>
     </mwg-rs:RegionList>
    </rdf:Description>
   </mwg-rs:Regions>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

/// Local rejections survive foreign region replacement, including explicit removal in XMP.
#[test]
fn rereading_xmp_preserves_ignored_regions_and_other_metadata() {
    let src = temp_dir("ignored-reread");
    write_png(&src.join("portrait.png"), 9);
    let path = src.join("portrait.xmp");
    std::fs::write(&path, MWG_REGIONS).unwrap();
    let mut s = Session::new().with_fs();
    let library = src.join("library");
    s.open_library(&library, true).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("portrait.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let face = review_face(&mut s, id, 0);
    s.execute("faces.ignore", &json!({"faces": [face]})).unwrap();
    let ignored = s.catalog.photo(id).unwrap().meta.regions.clone();
    let empty = MWG_REGIONS.replacen("<rdf:Bag>", "<rdf:Bag><!--", 1).replacen("</rdf:Bag>", "--></rdf:Bag>", 1);
    let absent = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), None);
    let moved = MWG_REGIONS.replace("stArea:x=\"0.5\"", "stArea:x=\"0.2\"");
    for packet in [MWG_REGIONS, MWG_REGIONS, &empty, &absent, &moved] {
        std::fs::write(&path, packet).unwrap();
        let read = s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
        assert!(read["failed"].as_array().unwrap().is_empty(), "{read}");
        let regions = &s.catalog.photo(id).unwrap().meta.regions;
        assert_eq!(regions.iter().filter(|r| r.kind == lightcraft_meta::RegionKind::IgnoredFace).cloned().collect::<Vec<_>>(), ignored);
        assert_eq!(regions.len(), if packet == moved { 2 } else { 1 });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), packet);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().meta.regions, ignored);
        s.execute("edit.redo", &json!({})).unwrap();
    }
    s.close_library().unwrap();
    drop(s);
    let mut reopened = Session::new().with_fs();
    reopened.open_library(&library, false).unwrap();
    assert_eq!(reopened.execute("faces.ignored", &json!({})).unwrap()["total"], 1);
    assert_eq!(reopened.catalog.photo(id).unwrap().meta.regions.iter().find(|r| r.kind == lightcraft_meta::RegionKind::IgnoredFace), ignored.first());
    reopened.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&src);
}

/// Two people can share a rectangle. Reordering the packet or omitting the ignored
/// person on export must not transfer the local decision to the other person.
#[test]
fn rereading_xmp_keeps_the_active_name_when_two_faces_share_a_box() {
    let src = temp_dir("ignored-same-box");
    let file = src.join("portrait.png");
    write_png(&file, 9);
    let sidecar = src.join("portrait.xmp");
    // The local XMP writer omits regions. Duplicate the existing synthetic MWG entry
    // to model a foreign editor writing two different names on the same box.
    let (before, entries) = MWG_REGIONS.split_once("<rdf:Bag>").unwrap();
    let (entry, after) = entries.split_once("</rdf:Bag>").unwrap();
    let write = |names: &[&str]| {
        let rows: String = names.iter().map(|name| entry.replace("Jane Doe", name)).collect();
        std::fs::write(&sidecar, format!("{before}<rdf:Bag>{rows}</rdf:Bag>{after}")).unwrap();
    };
    write(&["Person A", "Person B"]);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let active = s.catalog.photo(id).unwrap().meta.regions[0].clone();
    let face = review_face(&mut s, id, 1);
    s.execute("faces.ignore", &json!({"faces": [face]})).unwrap();
    let ignored = s.catalog.photo(id).unwrap().meta.regions[1].clone();
    for incoming in [&["Person A", "Person B"][..], &["Person B", "Person A"], &["Person A"], &["Person A", "Renamed B"]] {
        write(incoming);
        let read = s.execute("photo.readMetadataFromFile", &json!({"ids":[id]})).unwrap();
        assert_eq!(read["failed"], json!([]), "{read}");
        let regions = &s.catalog.photo(id).unwrap().meta.regions;
        assert_eq!(regions.len(), 2);
        assert!(regions.contains(&active) && regions.contains(&ignored), "{regions:?}");
    }
    let _ = std::fs::remove_dir_all(src);
}

/// A face region written by Lightroom (MWG-RS) into a sidecar reaches `Photo.meta.regions` on
/// import — the same path real catalogs use, exercised end to end rather than just at the parser.
#[test]
fn regions_from_sidecar_are_read_on_import() {
    let src = temp_dir("regions");
    write_png(&src.join("portrait.png"), 9);
    std::fs::write(src.join("portrait.xmp"), MWG_REGIONS).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["sidecars"], 1);
    let p = s.catalog.photos().next().unwrap().clone();
    assert_eq!(p.meta.regions.len(), 1);
    let region = &p.meta.regions[0];
    assert_eq!(region.name.as_deref(), Some("Jane Doe"));
    assert_eq!(region.kind, lightcraft_meta::RegionKind::Face);
    assert!((region.rect.width() - 0.3).abs() < 1e-9, "{:?}", region.rect);
    let _ = std::fs::remove_dir_all(&src);
}

/// MWG regions as an app that draws on the photo as stored writes them for [`write_turned_jpeg`]'s photo: its stored
/// 32 × 24 as `AppliedToDimensions` and no box saying how the photo was turned (no `mwg-rs:Rotation`). One face, its
/// box centred at (0.25, 0.4), 0.1 × 0.15 of that size.
const STORED_FRAME_REGIONS: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
    xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#"
    xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
   <mwg-rs:Regions rdf:parseType="Resource">
    <mwg-rs:AppliedToDimensions rdf:parseType="Resource" stDim:w="32" stDim:h="24" stDim:unit="pixel"/>
    <mwg-rs:RegionList>
     <rdf:Bag>
      <rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face">
       <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
      </rdf:li>
     </rdf:Bag>
    </mwg-rs:RegionList>
   </mwg-rs:Regions>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;

/// A JPEG of 32 × 24 pixels stored sideways (Exif orientation 6, shown 24 × 32), with `packet` embedded when given.
fn write_turned_jpeg(path: &Path, packet: Option<&str>) {
    write_oriented_jpeg(path, lightcraft_meta::Orientation::Rotate90, packet);
}

/// [`write_turned_jpeg`]'s photo turned by Exif orientation `orientation` instead.
pub(crate) fn write_oriented_jpeg(path: &Path, orientation: lightcraft_meta::Orientation, packet: Option<&str>) {
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { orientation: Some(orientation), ..Default::default() });
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), xmp: packet, ..Default::default() };
    let bytes = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Put more than the first MiB of APP15 segments between the JPEG at `path`'s start and its Exif.
fn pad_before_exif(path: &Path) {
    let bytes = std::fs::read(path).unwrap();
    let mut padded = bytes[..2].to_vec();
    for _ in 0..17 {
        padded.extend_from_slice(&[0xFF, 0xEF, 0xFF, 0xFF]);
        padded.extend(std::iter::repeat_n(0, 0xFFFD));
    }
    padded.extend_from_slice(&bytes[2..]);
    std::fs::write(path, padded).unwrap();
}

/// The face's box from [`STORED_FRAME_REGIONS`] on the upright photo: turned a quarter turn clockwise with it.
fn assert_on_the_upright_face(s: &Session, id: PhotoId, when: &str) {
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.width, p.height), (24, 32), "the photo is upright");
    let r = p.meta.regions.first().map(|r| r.rect).unwrap_or_default();
    let want = [0.525, 0.2, 0.675, 0.3];
    let got = [r.x0, r.y0, r.x1, r.y1];
    assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9), "{when}: the box is where the photo as stored had the face: {got:?}");
    assert_eq!(p.meta.regions.len(), 1, "{when}");
}

/// Issue #2674: face boxes an app drew on a photo as stored (its sideways size as `AppliedToDimensions`, no
/// `mwg-rs:Rotation`) land on the faces of the photo as LightCraft shows it, upright: when imported, and when the
/// file's metadata is read again (the packet itself doesn't say how the photo turns; the file's Exif does). The
/// image's own size decides, not one the XMP states upright, and the Exif is found past the first MiB of the file.
#[test]
fn regions_drawn_on_the_photo_as_stored_land_on_the_upright_photo() {
    let src = temp_dir("regions-stored-frame");
    let embedded = src.join("embedded.jpg");
    write_turned_jpeg(&embedded, Some(STORED_FRAME_REGIONS));
    let beside = src.join("sidecar.jpg");
    write_turned_jpeg(&beside, None);
    std::fs::write(src.join("sidecar.xmp"), STORED_FRAME_REGIONS).unwrap();
    // an Exif without a pixel size, and an XMP size of the upright photo
    let stated = src.join("stated.jpg");
    let upright_size = r#"rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:ImageWidth="24" tiff:ImageLength="32""#;
    write_turned_jpeg(&stated, Some(&STORED_FRAME_REGIONS.replace(r#"rdf:about="""#, upright_size)));
    let late = src.join("late.jpg");
    write_turned_jpeg(&late, None);
    pad_before_exif(&late);
    std::fs::write(src.join("late.xmp"), STORED_FRAME_REGIONS).unwrap();
    for (file, what) in [(&embedded, "embedded XMP"), (&beside, "sidecar"), (&stated, "upright size in the XMP"), (&late, "Exif after the first MiB")]
    {
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
        let id = only(&s);
        assert_on_the_upright_face(&s, id, &format!("{what}, imported"));
        let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(read["failed"], json!([]), "{read}");
        assert_eq!(read["read"].as_array().map(Vec::len), Some(1), "{what}: {read}");
        assert_on_the_upright_face(&s, id, &format!("{what}, read again"));
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Stored-frame XMP is normalized before matching local ignores, without rotating the retained
/// catalog box again or reintroducing a duplicate ordinary face on successive metadata reads.
#[test]
fn rereading_rotated_xmp_keeps_ignored_faces_upright_without_duplicates() {
    for embedded in [false, true] {
        let src = temp_dir(&format!("ignored-stored-frame-{embedded}"));
        let file = src.join("turned.jpg");
        write_turned_jpeg(&file, embedded.then_some(STORED_FRAME_REGIONS));
        let sidecar = src.join("turned.xmp");
        if !embedded {
            std::fs::write(&sidecar, STORED_FRAME_REGIONS).unwrap();
        }
        let original_bytes = std::fs::read(&file).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = only(&s);
        assert_on_the_upright_face(&s, id, "import");
        let face = review_face(&mut s, id, 0);
        s.execute("faces.ignore", &json!({"faces": [face]})).unwrap();
        let ignored = s.catalog.photo(id).unwrap().meta.regions.clone();
        assert_eq!(ignored[0].kind, lightcraft_meta::RegionKind::IgnoredFace);
        for _ in 0..3 {
            let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
            assert_eq!(read["failed"], json!([]), "{read}");
            assert_eq!(s.catalog.photo(id).unwrap().meta.regions, ignored);
            assert_on_the_upright_face(&s, id, "ignored metadata reread");
            assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 1);
        }
        assert_eq!(std::fs::read(&file).unwrap(), original_bytes);
        if embedded {
            assert!(!sidecar.exists());
        } else {
            assert_eq!(std::fs::read_to_string(sidecar).unwrap(), STORED_FRAME_REGIONS);
        }
        let _ = std::fs::remove_dir_all(src);
    }
}

/// Review of #1386: the import gives every sidecar the photo's stored frame, so an empty `.xmp` beside a turned
/// photo looked like one that said something. It isn't counted, and the photo is upright as it is without one.
#[test]
fn an_empty_sidecar_beside_a_turned_photo_says_nothing() {
    let src = temp_dir("empty-sidecar-turned");
    let bare = src.join("bare.jpg");
    write_turned_jpeg(&bare, None);
    let beside = src.join("beside.jpg");
    write_turned_jpeg(&beside, None);
    std::fs::write(
        src.join("beside.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about=""/></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let import = |file: &Path| {
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
        let p = s.catalog.photo(only(&s)).unwrap().clone();
        (r, p)
    };
    let (r, p) = import(&beside);
    assert_eq!(r["sidecars"], 0, "an empty sidecar isn't counted: {r}");
    assert!(r["warnings"].as_array().is_none_or(Vec::is_empty), "{r}");
    assert_eq!((p.width, p.height), (24, 32), "the photo is upright");
    let (_, without) = import(&bare);
    assert_eq!((p.width, p.height), (without.width, without.height));
    assert_eq!(p.develop, without.develop, "the same settings as without a sidecar");
    let _ = std::fs::remove_dir_all(&src);
}

/// Issue #4935: a half turn gives no shape to tell the frame of face boxes by, so the library's setting says it. With
/// "as stored", import puts the box where the upright photo has the face, and reading the file's metadata again keeps
/// it there (turned once, not again); with detection it is read as written, and the sidecar path follows the setting.
#[test]
fn the_region_frame_setting_decides_a_half_turn_on_import_and_reread() {
    use lightcraft_meta::Orientation;
    let src = temp_dir("regions-frame-setting");
    let file = src.join("half.jpg");
    write_oriented_jpeg(&file, Orientation::Rotate180, Some(STORED_FRAME_REGIONS));
    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"regionFrame": "stored"})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let id = only(&s);
    let rect = |s: &Session| {
        let p = s.catalog.photo(id).unwrap();
        assert_eq!(p.meta.regions.len(), 1);
        p.meta.regions[0].rect
    };
    let read = |s: &mut Session| {
        let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["failed"], json!([]), "{r}");
        assert_eq!(r["read"].as_array().map(Vec::len), Some(1), "{r}");
    };
    // the box as the packet has it, and where the upright photo has the face
    let written = lightcraft_meta::Rect { x0: 0.2, y0: 0.325, x1: 0.3, y1: 0.475 };
    let upright = Orientation::Rotate180.map_norm_rect(written);
    let near =
        |a: lightcraft_meta::Rect, b: lightcraft_meta::Rect| [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().all(|d| d.abs() < 1e-9);
    assert!(!near(written, upright));
    assert!(near(rect(&s), upright), "imported as stored: {:?}", rect(&s));
    read(&mut s);
    assert!(near(rect(&s), upright), "read again as stored, turned once: {:?}", rect(&s));
    s.execute("library.xmpPreferences", &json!({"regionFrame": "detect"})).unwrap();
    read(&mut s);
    assert!(near(rect(&s), written), "read again with detection: {:?}", rect(&s));

    s.execute("library.xmpPreferences", &json!({"regionFrame": "stored"})).unwrap();
    read(&mut s);
    let reviewed = rect(&s);
    assert!(near(reviewed, upright));
    let face = review_face(&mut s, id, 0);
    s.execute("faces.ignore", &json!({"faces": [face]})).unwrap();
    let ignored = s.catalog.photo(id).unwrap().meta.regions.clone();
    assert_eq!(ignored[0].kind, lightcraft_meta::RegionKind::IgnoredFace);
    read(&mut s);
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions, ignored);
    let _ = std::fs::remove_dir_all(&src);
}

/// Review of the region-frame setting: under "as stored", a half turn only the XMP states (the Exif has none) doesn't
/// turn boxes, as the photo is shown as stored; at import and when the file's metadata is read again, which agree.
#[test]
fn stored_frame_regions_ignore_a_half_turn_only_the_xmp_states() {
    let src = temp_dir("regions-frame-xmp-half-turn");
    let file = src.join("p.jpg");
    let packet = STORED_FRAME_REGIONS.replace(r#"rdf:about="""#, r#"rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:Orientation="3""#);
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let meta = lightcraft_codecs::EncodeMeta { xmp: Some(&packet), ..Default::default() };
    std::fs::write(&file, lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap())
        .unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"regionFrame": "stored"})).unwrap();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let boxes = |s: &Session| {
        let p = s.catalog.photo(id).unwrap();
        assert_eq!(p.meta.regions.len(), 1);
        let r = p.meta.regions[0].rect;
        [r.x0, r.y0, r.x1, r.y1]
    };
    let want = [0.2, 0.325, 0.3, 0.475];
    let close = |got: [f64; 4]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9);
    assert!(close(boxes(&s)), "imported: {:?}", boxes(&s));
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    assert!(close(boxes(&s)), "read again: {:?}", boxes(&s));
    let _ = std::fs::remove_dir_all(&src);
}

/// Under "as stored", a half turn that only the XMP packet in the Exif's tag 700 states (the Exif's own orientation tag
/// is absent) doesn't turn a sidecar's boxes, on import, on Read Metadata from File and on Synchronize Folder alike. The
/// JPEG is over a MiB, so reading it again goes through the partial read of its first MiB, not the whole-file one.
#[test]
fn stored_frame_regions_ignore_a_half_turn_only_the_exifs_xmp_states_on_every_path() {
    let src = temp_dir("regions-frame-exif-xmp-half-turn");
    let file = src.join("p.jpg");
    let sidecar = src.join("p.xmp");
    // the Exif: no orientation tag of its own, and a tag 700 packet that says a half turn
    let half_turn = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:Orientation="3"/></rdf:RDF></x:xmpmeta>"#;
    let mut ifd0 = craft_tiff::IfdBuilder::new();
    ifd0.set(craft_tiff::tags::XMP, craft_tiff::Value::Byte(half_turn.as_bytes().to_vec()));
    let exif = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[ifd0]).unwrap();
    assert_eq!(lightcraft_meta::read_exif(&exif).orientation, Some(lightcraft_meta::Orientation::Rotate180), "the Exif's packet says it");
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
    let jpeg = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap();
    // more than a MiB of comment segments right after the Exif segment
    let mut at = 2;
    while jpeg[at + 1] != 0xe1 {
        at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    }
    at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    let mut padded = jpeg[..at].to_vec();
    for _ in 0..17 {
        padded.extend_from_slice(&[0xff, 0xfe, 0xff, 0xff]);
        padded.resize(padded.len() + 0xfffd, b' ');
    }
    padded.extend_from_slice(&jpeg[at..]);
    assert!(padded.len() > 1 << 20);
    std::fs::write(&file, padded).unwrap();
    std::fs::write(&sidecar, STORED_FRAME_REGIONS).unwrap();

    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"autoWrite": false, "regionFrame": "stored"})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let id = only(&s);
    let boxes = |s: &Session| {
        let p = s.catalog.photo(id).unwrap();
        assert_eq!(p.meta.regions.len(), 1);
        let r = p.meta.regions[0].rect;
        [r.x0, r.y0, r.x1, r.y1]
    };
    let want = [0.2, 0.325, 0.3, 0.475];
    let close = |got: [f64; 4]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9);
    assert!(close(boxes(&s)), "imported: {:?}", boxes(&s));
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["read"].as_array().map(Vec::len), Some(1), "{read}");
    assert!(close(boxes(&s)), "read again: {:?}", boxes(&s));
    // the sidecar changes elsewhere (a rating), so the sync reads it
    let rated = STORED_FRAME_REGIONS.replace(r#"rdf:about="""#, r#"rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="3""#);
    std::fs::write(&sidecar, rated).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&sidecar).unwrap().set_modified(later).unwrap();
    let synced = s.execute("folder.synchronize", &json!({"path": src.to_string_lossy(), "readMetadata": true})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "the sidecar was read: {synced}");
    assert!(close(boxes(&s)), "synchronized: {:?}", boxes(&s));
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar that says nothing beside a photo whose file states an orientation isn't one the import counts: the
/// file's orientation goes to a sidecar that said something, not into an empty one (#2674, #2589).
#[test]
fn an_empty_sidecar_beside_a_turned_photo_is_not_counted() {
    let src = temp_dir("regions-empty-sidecar");
    let file = src.join("p.jpg");
    write_turned_jpeg(&file, None);
    std::fs::write(
        src.join("p.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about=""/></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["sidecars"], 0, "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Review of #2857: a photo whose Exif states no orientation, but whose XMP says `tiff:Orientation=6`, is shown as
/// stored (LightCraft turns by the Exif alone), so boxes drawn on its stored frame are right as written: at import
/// and when the file's metadata is read again, which must agree.
#[test]
fn an_orientation_only_the_xmp_states_leaves_stored_frame_regions_as_written() {
    let src = temp_dir("regions-xmp-orientation");
    let file = src.join("p.jpg");
    let packet = STORED_FRAME_REGIONS.replace(r#"rdf:about="""#, r#"rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:Orientation="6""#);
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    // an Exif that states the size as stored (32 × 24, as cameras do) and no orientation
    let exif = {
        use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t};
        let mut sub = IfdBuilder::new();
        sub.set(t::PIXEL_X_DIMENSION, Value::Long(vec![32]));
        sub.set(t::PIXEL_Y_DIMENSION, Value::Long(vec![24]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set_child(t::EXIF_IFD, sub);
        [b"Exif\0\0".as_slice(), &TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()].concat()
    };
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), xmp: Some(&packet), ..Default::default() };
    std::fs::write(&file, lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap())
        .unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let boxes = |s: &Session, when: &str| {
        let p = s.catalog.photo(id).unwrap();
        assert_eq!((p.width, p.height), (32, 24), "{when}: shown as stored");
        assert_eq!(p.meta.regions.len(), 1, "{when}");
        let r = p.meta.regions[0].rect;
        [r.x0, r.y0, r.x1, r.y1]
    };
    let want = [0.2, 0.325, 0.3, 0.475];
    let close = |got: [f64; 4]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9);
    let imported = boxes(&s, "imported");
    assert!(close(imported), "imported: the box was turned by an orientation the Exif doesn't state: {imported:?}");
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    let again = boxes(&s, "read again");
    assert!(close(again), "read again: {again:?}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Review of #2857 (P2): a MEF keeps orientation on its raw IFD, not IFD0. Import turns face boxes by the decoder's
/// orientation; Read Metadata from File must use the same source, or the boxes go back to the stored frame and
/// Synchronize Folder reports changes every pass. The sidecar has no `tiff:Orientation`.
#[test]
fn a_raws_decoder_orientation_turns_stored_frame_regions_on_import_and_reread() {
    let src = temp_dir("regions-mef-orientation");
    let file = src.join("p.mef");
    // 16 × 6 CFA strip, orientation 6 on the raw IFD only (IFD0 has none) — same shape as `lightcraft_raw`'s MEF fixture.
    let px: Vec<u16> = (0..16 * 6).map(|i| (i * 41 % 4096) as u16).collect();
    let strip: Vec<u8> = px.chunks(2).flat_map(|p| [(p[0] >> 4) as u8, ((p[0] & 15) << 4) as u8 | (p[1] >> 8) as u8, p[1] as u8]).collect();
    {
        use craft_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![16]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![6]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![12]));
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
        raw.set(t::ORIENTATION, Value::Short(vec![6]));
        raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
        raw.set_image(ImageData::Strips { rows_per_strip: 6, strips: vec![strip] });
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("Mamiya-OP Co.,Ltd.".into()));
        ifd0.set(t::MODEL, Value::Ascii("MAMIYA ZD".into()));
        ifd0.add_sub_ifd(raw);
        std::fs::write(&file, TiffWriter::new(ByteOrder::Big, false).write(&[ifd0]).unwrap()).unwrap();
    }
    assert!(lightcraft_meta::extract(&std::fs::read(&file).unwrap()).orientation.is_none(), "IFD0 states no orientation");
    assert_eq!(
        lightcraft_raw::probe_info(&std::fs::read(&file).unwrap()).unwrap().orientation,
        lightcraft_meta::Orientation::Rotate90,
        "decoder reads the raw IFD"
    );
    let packet = STORED_FRAME_REGIONS.replace(r#"stDim:w="32" stDim:h="24""#, r#"stDim:w="16" stDim:h="6""#);
    std::fs::write(src.join("p.xmp"), packet).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let boxes = |s: &Session, when: &str| {
        let p = s.catalog.photo(id).unwrap();
        assert_eq!((p.width, p.height), (6, 16), "{when}: upright from orientation 6");
        assert_eq!(p.meta.regions.len(), 1, "{when}");
        let r = p.meta.regions[0].rect;
        [r.x0, r.y0, r.x1, r.y1]
    };
    let imported = boxes(&s, "imported");
    // Without the decoder orientation on re-read, readMetadataFromFile puts the box back to the stored-frame coords.
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    let again = boxes(&s, "read again");
    assert_eq!(imported, again, "import and re-read must agree: imported={imported:?} again={again:?}");
    let stored = [0.2, 0.325, 0.3, 0.475]; // STORED_FRAME_REGIONS centre/size as x0,y0,x1,y1 for 0.25,0.4,0.1,0.15
    assert!(
        imported.iter().zip(stored).any(|(g, w)| (g - w).abs() > 1e-6),
        "imported boxes should have been turned off the stored frame: {imported:?}"
    );
    let _ = std::fs::remove_dir_all(&src);
}

/// A raw LightCraft can't decode: a TIFF whose first IFD holds Exif orientation 6, a 40 × 30 JPEG and `packet`.
fn turned_preview_only_raw(packet: &str) -> Vec<u8> {
    let img = lightcraft_raster::Rgba8::from_fn(40, 30, |x, y| [(x * 6) as u8, (y * 8) as u8, 90, 255]);
    let jpeg = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &Default::default()).unwrap();
    let data = 8 + 2 + 4 * 12 + 4;
    let (jpeg_len, packet_at) = (u32::try_from(jpeg.len()).unwrap(), u32::try_from(data + jpeg.len()).unwrap());
    let mut f = b"II*\0\x08\0\0\0\x04\0".to_vec();
    for (tag, kind, count, value) in [(274u16, 3u16, 1, 6), (513, 4, 1, data as u32), (514, 4, 1, jpeg_len), (700, 1, packet.len() as u32, packet_at)]
    {
        f.extend(tag.to_le_bytes());
        f.extend(kind.to_le_bytes());
        f.extend(u32::to_le_bytes(count));
        f.extend(u32::to_le_bytes(value));
    }
    f.extend([0; 4]);
    f.extend(jpeg);
    f.extend(packet.as_bytes());
    f
}

/// A sidecar with no `mwg-rs:Regions` leaves the boxes read from the file itself, and a raw's Exif may state no pixel
/// size. A size only its XMP states, of the upright photo, has the shape of boxes drawn on it upright: they stay put.
#[test]
fn a_size_only_a_raws_xmp_states_leaves_upright_regions_as_written() {
    let src = temp_dir("regions-xmp-size");
    let file = src.join("p.iiq");
    let upright_size = r#"rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:ImageWidth="24" tiff:ImageLength="32""#;
    let packet =
        STORED_FRAME_REGIONS.replace(r#"stDim:w="32" stDim:h="24""#, r#"stDim:w="24" stDim:h="32""#).replace(r#"rdf:about="""#, upright_size);
    std::fs::write(&file, turned_preview_only_raw(&packet)).unwrap();
    std::fs::write(
        src.join("p.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2"/></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let p = s.catalog.photo(only(&s)).unwrap();
    assert!(p.preview_only.is_some() && (p.width, p.height) == (30, 40), "{:?} {}x{}", p.preview_only, p.width, p.height);
    assert_eq!(p.rating, 2, "the sidecar was read");
    assert_eq!(p.meta.regions.len(), 1);
    let r = p.meta.regions[0].rect;
    let got = [r.x0, r.y0, r.x1, r.y1];
    assert!(got.iter().zip([0.2, 0.325, 0.3, 0.475]).all(|(g, w)| (g - w).abs() < 1e-9), "{got:?}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Removing a face box is a catalog-only, undoable edit: it never rewrites the sidecar (Lightroom's
/// regions and everything else in it stay byte for byte), even with auto-write on.
#[test]
fn removing_a_region_is_undoable_and_leaves_the_sidecar_alone() {
    let src = temp_dir("region-remove");
    write_png(&src.join("portrait.png"), 9);
    std::fs::write(src.join("portrait.xmp"), MWG_REGIONS).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let before = std::fs::read(src.join("portrait.xmp")).unwrap();
    let n = s.catalog.photo(id).unwrap().meta.regions.len();
    assert!(n >= 1);
    assert!(s.execute("photo.removeRegion", &json!({"index": n})).is_err(), "out of range");
    assert!(s.execute("photo.removeRegion", &json!({})).is_err(), "no index");
    let r = s.execute("photo.removeRegion", &json!({"index": 0})).unwrap();
    assert_eq!(r["removed"], "Jane Doe");
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions.len(), n - 1);
    assert_eq!(std::fs::read(src.join("portrait.xmp")).unwrap(), before, "the sidecar is untouched");
    // an ordinary edit still auto-writes (the guard is per command)
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    assert_ne!(std::fs::read(src.join("portrait.xmp")).unwrap(), before, "auto-write still works for other edits");
    // undo brings the region back
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions.len(), n);
    let _ = std::fs::remove_dir_all(&src);
}

/// Resizing a face box is a catalog-only, undoable edit with strict input handling; it leaves the
/// sidecar alone like removal does.
#[test]
fn resizing_a_region_validates_clamps_undoes_and_leaves_the_sidecar_alone() {
    let src = temp_dir("region-resize");
    write_png(&src.join("portrait.png"), 9);
    std::fs::write(src.join("portrait.xmp"), MWG_REGIONS).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let before = std::fs::read(src.join("portrait.xmp")).unwrap();
    let original = s.catalog.photo(id).unwrap().meta.regions[0].rect;
    let set = |s: &mut Session, rect: serde_json::Value| s.execute("photo.setRegion", &json!({"index": 0, "rect": rect}));
    // hostile input is an error and changes nothing
    for bad in [
        json!({"x0": 0.1, "y0": 0.1, "x1": 0.1, "y1": 0.5}),
        json!({"x0": 0.1, "y0": 0.1, "x1": 0.1001, "y1": 0.5}),
        json!({"x0": 0.1, "y0": 0.1, "x1": 0.5}),
        json!({"x0": "a", "y0": 0.1, "x1": 0.5, "y1": 0.5}),
        json!({"x0": null, "y0": 0.1, "x1": 0.5, "y1": 0.5}),
    ] {
        assert!(set(&mut s, bad.clone()).is_err(), "{bad}");
    }
    assert!(s.execute("photo.setRegion", &json!({"index": 9, "rect": {"x0": 0.1, "y0": 0.1, "x1": 0.5, "y1": 0.5}})).is_err(), "no such region");
    assert!(s.execute("photo.setRegion", &json!({"index": 0})).is_err(), "no rect");
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions[0].rect, original);
    // corners given in any order and outside the photo are clamped into it
    let r = set(&mut s, json!({"x0": 0.6, "y0": 1.5, "x1": -0.2, "y1": 0.2})).unwrap();
    assert_eq!(r["rect"], json!({"x0": 0.0, "y0": 0.2, "x1": 0.6, "y1": 1.0}));
    let now = s.catalog.photo(id).unwrap().meta.regions[0].rect;
    assert_eq!((now.x0, now.y0, now.x1, now.y1), (0.0, 0.2, 0.6, 1.0));
    assert_eq!(std::fs::read(src.join("portrait.xmp")).unwrap(), before, "the sidecar is untouched");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions[0].rect, original);
    let _ = std::fs::remove_dir_all(&src);
}

/// Re-reading a sidecar: one that has `mwg-rs:Regions` is authoritative, so an emptied region list
/// clears the stale regions; one without `mwg-rs:Regions` (an app that doesn't do regions) leaves the
/// photo's regions alone.
#[test]
fn rereading_a_sidecar_clears_regions_only_when_it_states_them() {
    let src = temp_dir("region-reread");
    write_png(&src.join("portrait.png"), 9);
    std::fs::write(src.join("portrait.xmp"), MWG_REGIONS).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions.len(), 1);
    // another app rewrote the sidecar without any notion of regions: they stay
    std::fs::write(
        src.join("portrait.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="3"/>
</rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.rating, 3, "the sidecar was read");
    assert_eq!(p.meta.regions.len(), 1, "a sidecar without mwg-rs:Regions keeps the photo's regions");
    // a region-aware app removed every region: the sidecar says so, and the catalog follows
    let emptied = MWG_REGIONS.replace(
        r#"<rdf:li>
        <rdf:Description mwg-rs:Name="Jane Doe" mwg-rs:Type="Face">
         <mwg-rs:Area stArea:x="0.5" stArea:y="0.5" stArea:w="0.3" stArea:h="0.4" stArea:unit="normalized"/>
        </rdf:Description>
       </rdf:li>"#,
        "",
    );
    assert_ne!(emptied, MWG_REGIONS);
    std::fs::write(src.join("portrait.xmp"), emptied).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert!(s.catalog.photo(id).unwrap().meta.regions.is_empty(), "an emptied region list clears stale regions");
    // undo brings them back
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions.len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

fn synthetic_dng(xmp: &str) -> Vec<u8> {
    synthetic_dng_with(Some(xmp), lightcraft_meta::Metadata::default())
}

/// A tiny Bayer DNG written by our own DNG writer (optional embedded XMP, camera metadata).
pub(crate) fn synthetic_dng_with(xmp: Option<&str>, metadata: lightcraft_meta::Metadata) -> Vec<u8> {
    let (w, h) = (32usize, 24usize);
    let data: Vec<u16> = (0..w * h).map(|i| 256 + ((i % w) * 300 + (i / w) * 200) as u16).collect();
    synthetic_dng_of(w, h, "RGGB", data, xmp, metadata)
}

/// A synthetic DNG for denoise and cache tests: a Bayer layout by name, `"X-Trans"`, or the 36 letters of a 6 × 6 layout.
pub(crate) fn synthetic_dng_of(w: usize, h: usize, cfa: &str, data: Vec<u16>, xmp: Option<&str>, metadata: lightcraft_meta::Metadata) -> Vec<u8> {
    use lightcraft_raw::*;
    let cfa = match cfa {
        "X-Trans" => Cfa::xtrans(),
        c if c.len() == 36 => Cfa {
            width: 6,
            height: 6,
            pattern: c.bytes().map(|b| b"RGB".iter().position(|&v| v == b).unwrap() as u8).collect(),
            origin_x: 0,
            origin_y: 0,
        },
        c => Cfa::bayer(c).unwrap(),
    };
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits: 14,
        black: BlackLevel::uniform(256.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData {
            illuminant: [17, 21],
            color_matrix: [
                Some(lightcraft_color::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
                Some(lightcraft_color::Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
            ],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
    };
    write_dng(&raw, &DngWriteOptions { xmp: xmp.map(str::to_string), ..Default::default() }).unwrap()
}

/// Read Metadata from File on a raw that can't be read reports why, not "no XMP sidecar or embedded XMP" (#5535).
#[test]
fn reading_metadata_from_an_unreadable_raw_reports_the_read_error() {
    let src = temp_dir("dng-unreadable");
    let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2"/></rdf:RDF></x:xmpmeta>"#;
    let file = src.join("synth.dng");
    std::fs::write(&file, synthetic_dng(x)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["failed"], json!([]), "the embedded XMP reads: {read}");

    // the original is now something that can't be read as a file
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    let error = r["failed"][0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("synth.dng") && !error.contains("no XMP"), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn dng_embedded_crs_settings_are_read_on_import() {
    let src = temp_dir("dng");
    let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        xmp:Rating="2" crs:WhiteBalance="Custom" crs:Temperature="4300" crs:Tint="+7" crs:Contrast2012="+30" crs:Dehaze="+12"/>
      </rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("synth.dng"), synthetic_dng(x)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((r["imported"].as_array().unwrap().len(), r["sidecars"].as_u64()), (1, Some(1)), "{r}");
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.kind, lightcraft_catalog::MediaKind::Raw);
    assert_eq!((p.develop.wb.temp, p.develop.wb.tint), (4300.0, 7.0));
    assert_eq!((p.develop.light.contrast, p.develop.effects.dehaze), (30.0, 12.0));
    assert_eq!(p.develop.detail.sharpen_amount, 40.0, "raw defaults kept for fields the XMP doesn't set");
    assert_eq!(p.rating, 2);

    // a sidecar next to the DNG takes precedence over the embedded XMP
    let id = p.id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.contrast", "value": -10})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    let mut s2 = Session::new().with_fs();
    s2.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(s2.catalog.photos().next().unwrap().develop.light.contrast, -10.0);
    let _ = std::fs::remove_dir_all(&src);
}

fn warm_green_raw_dng(w: usize, h: usize) -> Vec<u8> {
    use lightcraft_raw::{ColorData, DngCompression, DngWriteOptions, RawFormat, color::has_matrix, decode, write_dng};

    // Original Bayer tiles with distinct red, green, and blue photo-site values, no embedded preview.
    let samples = (0..w * h)
        .map(|i| match (i % w % 2, i / w % 2) {
            (0, 0) => 1_800 + (i % w) as u16 * 80,
            (1, 1) => 3_000 + (i / w) as u16 * 200,
            _ => 2_400 + (i % w) as u16 * 95,
        })
        .collect();
    let mut raw = decode(&synthetic_dng_of(w, h, "RGGB", samples, None, Default::default())).unwrap();
    // Omit the helper's camera matrices so this real DNG goes through Bradford, not camera-space WB.
    raw.color = ColorData::default();
    let bytes = write_dng(&raw, &DngWriteOptions { compression: DngCompression::Uncompressed, ..Default::default() }).unwrap();
    let raw = decode(&bytes).unwrap();
    assert_eq!(raw.format, RawFormat::Dng);
    assert!(raw.cpp == 1 && raw.cfa.is_some() && !has_matrix(&raw.color));
    bytes
}

/// A catalog keeps a saved V8 raw edit on legacy Bradford white balance after reopening.
#[test]
fn saved_v8_warm_green_raw_reopens_with_the_same_cpu_render() {
    use lightcraft_color::cct::temp_tint_to_xy;
    use lightcraft_develop::{Process, WbMode};
    use lightcraft_pipeline::local::{effective_wb, wb_matrix_for};
    use lightcraft_pipeline::{RenderRequest, render};

    let (w, h) = (32, 24);
    let dir = temp_dir("saved-v8-warm-green-raw");
    let path = dir.join("warm-green.dng");
    let library = dir.join("catalog");
    std::fs::write(&path, warm_green_raw_dng(w, h)).unwrap();
    let mut session = Session::new().with_fs();
    session.open_library(&library, false).unwrap();
    session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = only(&session);
    assert_eq!(session.catalog.photo(id).unwrap().kind, lightcraft_catalog::MediaKind::Raw);
    let mut warm = (*session.develop_of(id).unwrap()).clone();
    warm.process = Process::V8.version();
    (warm.wb.mode, warm.wb.temp, warm.wb.tint) = (WbMode::Custom, 3_000.0, 100.0);
    session.set_develop(id, warm, "Warm green white balance").unwrap();

    let request = RenderRequest::fit(w, h);
    let source = session.source_now(id, crate::SourceLevel::Full).unwrap();
    let info = session.source_info(id);
    let saved = session.develop_of(id).unwrap();
    assert!(info.raw && info.camera_color.is_none() && !info.relative_wb && !info.legacy_relative_wb);
    assert_eq!(effective_wb(&info, &saved), (3_000.0, 100.0));
    let mut control = (*saved).clone();
    control.wb.tint = 0.0;
    let blue_cone = |tint| lightcraft_color::BRADFORD.apply(temp_tint_to_xy(3_000.0, tint).to_xyz())[2];
    assert!(blue_cone(control.wb.tint) > 0.0 && blue_cone(saved.wb.tint) < 0.0);
    let warm_matrix = wb_matrix_for(&info, &saved).unwrap();
    assert!(warm_matrix.iter().flatten().all(|value| value.is_finite()));
    let before = render(&source, &info, &saved, &request).image;
    assert_ne!(before.data, render(&source, &info, &control, &request).image.data, "the warm-green edit affects these raw pixels");

    session.flush_log().unwrap();
    session.close_library().unwrap();
    drop(session);
    let mut reopened = Session::new().with_fs();
    reopened.open_library(&library, false).unwrap();
    let persisted_edit = reopened.develop_of(id).unwrap();
    assert_eq!(persisted_edit.process, Process::V8.version());
    assert_eq!(persisted_edit.wb, saved.wb);
    let reopened_source = reopened.source_now(id, crate::SourceLevel::Full).unwrap();
    let reopened_info = reopened.source_info(id);
    let reopened_edit = reopened.develop_of(id).unwrap();
    assert_eq!(reopened_edit.process, persisted_edit.process);
    assert_eq!(reopened_edit.wb, persisted_edit.wb);
    assert!(reopened_info.raw && reopened_info.camera_color.is_none() && !reopened_info.relative_wb && !reopened_info.legacy_relative_wb);
    assert_eq!(effective_wb(&reopened_info, &reopened_edit), (3_000.0, 100.0));
    assert_eq!(wb_matrix_for(&reopened_info, &reopened_edit), Some(warm_matrix));
    let after = render(&reopened_source, &reopened_info, &reopened_edit, &request).image;
    assert_eq!((after.width, after.height), (before.width, before.height));
    assert_eq!(after.data, before.data, "reopening the saved V8 edit preserves every rendered byte");

    reopened.close_library().unwrap();
    drop(reopened);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A retained render cache must follow the process through a saved RAW edit's update and history.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn saved_warm_green_raw_gpu_follows_process_update_undo_and_redo() {
    use std::sync::Arc;

    use lightcraft_develop::{DevelopSettings, Process, ProcessVersion, WbMode};
    use lightcraft_pipeline::{RenderRequest, SourceInfo, StageCache, render, render_cached};
    use lightcraft_raster::{Rgb32f, Rgba8};

    // Ordinary CI may lack a physical device. A hardware verification run must not pass by skipping.
    let require_gpu = match std::env::var("LIGHTCRAFT_PHYSICAL_GPU_REQUIRED").as_deref() {
        Ok("1") => true,
        Ok("") | Err(std::env::VarError::NotPresent) => false,
        other => panic!("LIGHTCRAFT_PHYSICAL_GPU_REQUIRED must be unset, empty, or 1; got {other:?}"),
    };
    if std::env::var_os("LIGHTCRAFT_GPU_ALLOW_SOFTWARE").is_some() {
        assert!(!require_gpu, "software adapters must not be enabled for the hardware test");
        lightcraft_testkit::skip!(Gpu, "physical adapter required; software adapters enabled");
        return;
    }
    if !lightcraft_gpu::available() {
        let reason = lightcraft_gpu::unavailable_reason().unwrap_or_default();
        assert!(!require_gpu && !reason.contains("kernels failed to build"), "physical GPU unavailable: {reason}");
        lightcraft_testkit::skip!(Gpu, "no physical GPU adapter");
        return;
    }
    let adapter = lightcraft_gpu::adapter_name().expect("physical GPU adapter");
    // The renderer rejects CPU adapters by default; its public device label does not expose
    // the device type. The strict run must select a separately verified physical adapter.
    if require_gpu {
        let selected = std::env::var("LIGHTCRAFT_GPU_ADAPTER").expect("select the physical adapter for this run");
        let selected = selected.trim();
        assert!(!selected.is_empty() && adapter.to_ascii_lowercase().contains(&selected.to_ascii_lowercase()), "requested {selected}, got {adapter}");
    }
    eprintln!("saved RAW process parity on {adapter}");

    let (w, h) = (32, 24);
    let request = RenderRequest::fit(w, h);
    let capture = |phase: &str,
                   source: &Arc<Rgb32f>,
                   info: &SourceInfo,
                   edit: &DevelopSettings,
                   caches: Option<(&StageCache, &StageCache)>|
     -> (Rgba8, Rgba8) {
        assert!(info.raw && info.camera_color.is_none() && !info.relative_wb && !info.legacy_relative_wb);
        let cpu = render(source, info, edit, &request).image;
        let gpu = lightcraft_gpu::try_render(source, info, edit, &request, None).expect("render on the device, not the CPU fallback").image;
        assert_eq!((cpu.width, cpu.height, cpu.data.len()), (w, h, w * h));
        assert_eq!((gpu.width, gpu.height, gpu.data.len()), (w, h, w * h));
        let (mut sum, mut max) = (0u64, 0u8);
        for (a, b) in cpu.data.iter().zip(&gpu.data) {
            assert_eq!(a[3], b[3], "{phase}: alpha");
            for channel in 0..3 {
                let d = a[channel].abs_diff(b[channel]);
                sum += u64::from(d);
                max = max.max(d);
            }
        }
        let mean = sum as f64 / (w * h * 3) as f64;
        assert!(mean < 0.5 && max <= 3, "{phase}: CPU/GPU mean {mean:.4}, max {max} LSB");
        if let Some((cpu_cache, gpu_cache)) = caches {
            let cached_cpu = render_cached(source, info, edit, &request, cpu_cache).image;
            let cached_gpu = lightcraft_gpu::try_render(source, info, edit, &request, Some(gpu_cache))
                .expect("cached render on the device, not the CPU fallback")
                .image;
            assert_eq!(cached_cpu.data, cpu.data, "{phase}: retained CPU cache");
            assert_eq!(cached_gpu.data, gpu.data, "{phase}: retained GPU cache");
        }
        (cpu, gpu)
    };

    let dir = temp_dir("saved-warm-green-process-gpu");
    let path = dir.join("warm-green.dng");
    std::fs::write(&path, warm_green_raw_dng(w, h)).unwrap();
    let mut legacy: Option<(Rgba8, Rgba8)> = None;
    for (original, tag) in [(Process::V8.version(), "v8"), (ProcessVersion(9), "reserved-9")] {
        let library = dir.join(tag);
        let mut session = Session::new().with_fs();
        session.open_library(&library, false).unwrap();
        session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = only(&session);
        assert_eq!(session.catalog.photo(id).unwrap().kind, lightcraft_catalog::MediaKind::Raw);
        let mut warm = (*session.develop_of(id).unwrap()).clone();
        warm.process = original;
        (warm.wb.mode, warm.wb.temp, warm.wb.tint) = (WbMode::Custom, 3_000.0, 100.0);
        session.set_develop(id, warm.clone(), "Warm green white balance").unwrap();
        session.flush_log().unwrap();
        session.close_library().unwrap();
        drop(session);

        let mut reopened = Session::new().with_fs();
        reopened.open_library(&library, false).unwrap();
        let source = reopened.source_now(id, crate::SourceLevel::Full).unwrap();
        let info = reopened.source_info(id);
        let (cpu_cache, gpu_cache) = (StageCache::default(), StageCache::default());
        let check = |label: &str, session: &Session, version: ProcessVersion| {
            let edit = session.develop_of(id).unwrap();
            assert_eq!(edit.process, version, "{label}: stored process");
            assert_eq!(edit.wb, warm.wb, "{label}: saved white balance");
            capture(label, &source, &info, &edit, Some((&cpu_cache, &gpu_cache)))
        };

        let before = check(tag, &reopened, original);
        let warm_before = check("warm legacy cache", &reopened, original);
        assert_eq!(warm_before.0.data, before.0.data);
        assert_eq!(warm_before.1.data, before.1.data);
        if let Some((cpu, gpu)) = &legacy {
            assert_eq!(before.0.data, cpu.data, "reserved 9 keeps V8 CPU pixels");
            assert_eq!(before.1.data, gpu.data, "reserved 9 keeps V8 GPU pixels");
        } else {
            legacy = Some((before.0.clone(), before.1.clone()));
        }

        // This command opts an old edit into the latest process (V10 on the original test base).
        let latest = ProcessVersion::LATEST;
        let result = reopened.execute("develop.updateProcess", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(result, json!({"changed": 1, "process": latest.0}));
        let updated = check("updated process", &reopened, latest);
        assert_ne!(updated.0.data, before.0.data, "updating changes actual CPU pixels");
        assert_ne!(updated.1.data, before.1.data, "updating changes actual GPU pixels");

        reopened.execute("edit.undo", &json!({})).unwrap();
        let undone = check("undo", &reopened, original);
        assert_eq!(undone.0.data, before.0.data);
        assert_eq!(undone.1.data, before.1.data);
        reopened.execute("edit.redo", &json!({})).unwrap();
        let redone = check("redo", &reopened, latest);
        assert_eq!(redone.0.data, updated.0.data);
        assert_eq!(redone.1.data, updated.1.data);
        reopened.flush_log().unwrap();
        reopened.close_library().unwrap();
        drop(reopened);

        let mut final_session = Session::new().with_fs();
        final_session.open_library(&library, false).unwrap();
        let source = final_session.source_now(id, crate::SourceLevel::Full).unwrap();
        let info = final_session.source_info(id);
        let edit = final_session.develop_of(id).unwrap();
        assert_eq!(edit.process, latest);
        assert_eq!(edit.wb, warm.wb);
        let persisted = capture("reopen after redo", &source, &info, &edit, None);
        assert_eq!(persisted.0.data, updated.0.data);
        assert_eq!(persisted.1.data, updated.1.data);
        final_session.close_library().unwrap();
        drop(final_session);
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("saved RAW process parity executed on {adapter}: V8 and reserved 9 through update, undo, redo, and reopen");
}

fn jpeg_xmp_packet(rating: i8, title: &str) -> String {
    lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(rating), title: Some(title.into()), ..Default::default() }, None)
}

pub(crate) fn write_jpeg_xmp(path: &Path, packet: &str) -> Vec<u8> {
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let meta = lightcraft_codecs::EncodeMeta { xmp: Some(packet), ..Default::default() };
    let bytes = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap();
    assert_eq!(lightcraft_meta::embedded(&bytes).xmp.as_deref(), Some(packet), "the procedural JPEG carries the requested packet");
    std::fs::write(path, &bytes).unwrap();
    bytes
}

/// Read Metadata from File on a JPEG that can't be read reports why, not "no XMP sidecar or embedded XMP" (#5535). A
/// folder in the JPEG's place is refused at the open (`open_regular` accepts only a regular file), and that error
/// names the file.
#[test]
fn reading_metadata_from_an_unreadable_jpeg_reports_the_read_error() {
    let src = temp_dir("jpeg-xmp-unreadable");
    let file = src.join("photo.jpg");
    write_jpeg_xmp(&file, &jpeg_xmp_packet(3, "Readable"));
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["failed"], json!([]), "the embedded XMP reads: {read}");

    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    let error = r["failed"][0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("photo.jpg") && !error.contains("no XMP"), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn embedded_jpeg_xmp_reread_refreshes_metadata_and_undoes_once() {
    let src = temp_dir("jpeg-xmp-refresh");
    let file = src.join("photo.jpg");
    let initial = write_jpeg_xmp(&file, &jpeg_xmp_packet(1, "Initial embedded title"));
    let mut s = Session::new().with_fs();
    let imported = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    assert_eq!(imported["imported"].as_array().unwrap().len(), 1, "{imported}");
    let id = only(&s);
    assert_eq!(s.catalog.photo(id).unwrap().kind, lightcraft_catalog::MediaKind::Image);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.execute("photo.setMeta", &json!({"title": "Catalog title"})).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    assert!(!s.xmp.auto_write);

    // Change the packet after import: rereading must use the file, not the imported metadata.
    let changed = write_jpeg_xmp(&file, &jpeg_xmp_packet(4, "Changed embedded title"));
    assert_ne!(initial, changed);
    assert!(!src.join("photo.xmp").exists() && !src.join("photo.jpg.xmp").exists());
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["read"], json!([{"id": id.0, "from": file.to_string_lossy()}]), "embedded JPEG XMP must be reread: {read}");
    assert_eq!(read["failed"], json!([]), "{read}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, photo.meta.title.as_str()), (4, "Changed embedded title"));
    assert_eq!(photo.develop, before.develop);

    s.execute("edit.undo", &json!({})).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, &photo.meta.title), (before.rating, &before.meta.title), "one undo restores both fields");
    assert_eq!(std::fs::read(&file).unwrap(), changed, "reading and undo never rewrite the original");
    assert!(!src.join("photo.xmp").exists() && !src.join("photo.jpg.xmp").exists());
    let _ = std::fs::remove_dir_all(&src);
}

/// `image` encoded as the format `name`'s extension names, carrying `meta`.
fn encode_as(name: &str, meta: &lightcraft_codecs::EncodeMeta) -> Vec<u8> {
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let image = lightcraft_codecs::EncodeImage::rgba8(&img);
    match name.rsplit('.').next().unwrap_or_default() {
        "png" => lightcraft_codecs::encode_png(&image, meta),
        "tif" => lightcraft_codecs::encode_tiff(&image, lightcraft_codecs::TiffCompression::None, meta),
        "webp" => lightcraft_codecs::encode_webp_lossless(&image, meta),
        "psd" => lightcraft_codecs::encode_psd(&image, meta),
        "jxl" => lightcraft_codecs::encode_jxl(&image, &Default::default(), meta),
        other => panic!("no encoder for {other}"),
    }
    .unwrap()
}

/// Read Metadata from File takes the XMP embedded in a PSD, JPEG XL, PNG, TIFF or WebP, as import does, not only a
/// JPEG's (#5700). (Our AVIF encoder writes no XMP, so the HEIF family has no file here.)
#[test]
fn embedded_xmp_of_other_image_formats_is_reread() {
    let src = temp_dir("embedded-xmp-formats");
    for name in ["photo.png", "photo.tif", "photo.webp", "photo.psd", "photo.jxl"] {
        let file = src.join(name);
        let write = |packet: &str| {
            let bytes = encode_as(name, &lightcraft_codecs::EncodeMeta { xmp: Some(packet), ..Default::default() });
            assert!(lightcraft_meta::embedded(&bytes).xmp.is_some(), "{name} carries the packet");
            std::fs::write(&file, bytes).unwrap();
        };
        write(&jpeg_xmp_packet(1, "Imported title"));
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = only(&s);
        assert_eq!(s.catalog.photo(id).unwrap().kind, lightcraft_catalog::MediaKind::Image, "{name}");
        assert_eq!(s.catalog.photo(id).unwrap().rating, 1, "{name}: import reads the embedded packet");

        write(&jpeg_xmp_packet(4, "Changed title"));
        let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(read["failed"], json!([]), "{name}: {read}");
        assert_eq!(read["read"], json!([{"id": id.0, "from": file.to_string_lossy()}]), "{name}: {read}");
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!((photo.rating, photo.meta.title.as_str()), (4, "Changed title"), "{name}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// With no XMP in the file, a rating its Exif states is read again as import reads it (#5700).
#[test]
fn an_exif_rating_is_reread_like_import_reads_it() {
    let src = temp_dir("exif-rating-reread");
    let file = src.join("photo.png");
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() });
    let bytes = encode_as("photo.png", &lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() });
    assert!(lightcraft_meta::embedded(&bytes).xmp.is_none(), "the file holds Exif and no XMP");
    std::fs::write(&file, bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "import reads the Exif rating");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 0})).unwrap();

    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "{read}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Develop settings in a rendered file's own XMP are already in its pixels: reading the file again takes its metadata
/// and leaves the develop settings alone, as import does.
#[test]
fn rereading_a_rendered_file_does_not_apply_its_baked_in_develop_settings() {
    let src = temp_dir("embedded-xmp-develop");
    let packet = |rating: u8| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="{rating}" crs:Version="15.0" crs:Exposure2012="+1.50" crs:Blacks2012="-40"/></rdf:RDF></x:xmpmeta>"#
        )
    };
    for name in ["photo.jpg", "photo.png"] {
        let file = src.join(name);
        let write = |packet: &str| {
            if name.ends_with(".jpg") {
                write_jpeg_xmp(&file, packet);
            } else {
                std::fs::write(&file, encode_as(name, &lightcraft_codecs::EncodeMeta { xmp: Some(packet), ..Default::default() })).unwrap();
            }
        };
        write(&packet(2));
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = only(&s);
        let imported = s.catalog.photo(id).unwrap().develop.clone();
        assert_eq!(s.catalog.photo(id).unwrap().rating, 2, "{name}: import reads the packet");

        write(&packet(5));
        let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(read["failed"], json!([]), "{name}: {read}");
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!(photo.rating, 5, "{name}: the metadata is read again");
        assert_eq!(photo.develop, imported, "{name}: the baked-in develop settings are not applied");
    }
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn embedded_jpeg_xmp_reread_keeps_sidecar_precedence() {
    let src = temp_dir("jpeg-xmp-sidecar");
    let file = src.join("photo.jpg");
    let original = write_jpeg_xmp(&file, &jpeg_xmp_packet(4, "Embedded title"));
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let sidecar = src.join("photo.xmp");
    let packet = jpeg_xmp_packet(5, "Sidecar title");
    std::fs::write(&sidecar, &packet).unwrap();
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["read"], json!([{"id": id.0, "from": sidecar.to_string_lossy()}]), "{read}");
    assert_eq!(read["failed"], json!([]), "{read}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, photo.meta.title.as_str()), (5, "Sidecar title"));
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), packet);

    // A malformed sidecar must report its failure, not fall back to the valid embedded packet.
    let malformed = "<a>".repeat(1000);
    assert!(lightcraft_meta::parse_xmp(&malformed).is_err());
    std::fs::write(&sidecar, &malformed).unwrap();
    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["read"], json!([]), "{read}");
    assert_eq!(read["failed"].as_array().unwrap().len(), 1, "{read}");
    assert_eq!(read["failed"][0]["id"], id.0);
    assert!(!read["failed"][0]["error"].as_str().unwrap().is_empty());
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, photo.meta.title.as_str()), (5, "Sidecar title"));
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), malformed);
    assert_eq!(std::fs::read(&file).unwrap(), original);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn embedded_jpeg_xmp_reread_malformed_input_preserves_state_and_undo() {
    let src = temp_dir("jpeg-xmp-malformed");
    let file = src.join("photo.jpg");
    write_jpeg_xmp(&file, &jpeg_xmp_packet(1, "Original title"));
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let previous_title = s.catalog.photo(id).unwrap().meta.title.clone();
    s.execute("photo.setMeta", &json!({"title": "Catalog title"})).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    let malformed = "<a>".repeat(1000);
    assert!(lightcraft_meta::parse_xmp(&malformed).is_err());
    let broken_packet = write_jpeg_xmp(&file, &malformed);
    let truncated_container = vec![0xff, 0xd8, 0xff, 0xe1, 0, 40, b'x'];
    for bytes in [broken_packet, truncated_container] {
        std::fs::write(&file, &bytes).unwrap();
        let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(read["read"], json!([]), "{read}");
        assert_eq!(read["failed"].as_array().unwrap().len(), 1, "{read}");
        assert_eq!(read["failed"][0]["id"], id.0);
        assert!(!read["failed"][0]["error"].as_str().unwrap().is_empty());
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!((photo.rating, &photo.meta.title), (before.rating, &before.meta.title));
        assert_eq!(photo.develop, before.develop);
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert!(!src.join("photo.xmp").exists() && !src.join("photo.jpg.xmp").exists());
    }
    // Failed reads do not add an undo entry: the last successful title edit is still next.
    s.execute("edit.undo", &json!({})).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, &photo.meta.title), (2, &previous_title));
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn embedded_jpeg_xmp_reread_non_utf8_sidecar_preserves_state_and_undo() {
    let src = temp_dir("jpeg-xmp-non-utf8-sidecar");
    let file = src.join("photo.jpg");
    let original = write_jpeg_xmp(&file, &jpeg_xmp_packet(4, "Embedded title"));
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    assert!(!s.xmp.auto_write);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let previous_title = s.catalog.photo(id).unwrap().meta.title.clone();
    s.execute("photo.setMeta", &json!({"title": "Catalog title"})).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    let sidecar = src.join("photo.xmp");
    let invalid = [0xff, 0xfe, 0x80];
    std::fs::write(&sidecar, invalid).unwrap();
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(crate::sidecar::find_sidecar(file.to_str().unwrap(), s.sidecar_naming(id)), Some(sidecar.clone()));

    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["read"], json!([]), "an existing non-UTF-8 sidecar must not fall back to embedded JPEG XMP: {read}");
    assert_eq!(read["failed"].as_array().unwrap().len(), 1, "{read}");
    assert_eq!(read["failed"][0]["id"], id.0);
    let error = read["failed"][0]["error"].as_str().unwrap();
    assert!(error.contains("photo.xmp") && !error.contains("no XMP"), "the sidecar is there but unreadable: {error}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, &photo.meta.title), (before.rating, &before.meta.title));
    assert_eq!(photo.develop, before.develop);

    s.execute("edit.undo", &json!({})).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, &photo.meta.title), (2, &previous_title), "failed reads must not add an undo entry");
    assert_eq!(photo.develop, before.develop);
    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(std::fs::read(&sidecar).unwrap(), invalid);
    assert!(!src.join("photo.jpg.xmp").exists());
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn embedded_jpeg_xmp_reread_all_metadata_uses_supplied_bytes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let src = temp_dir("jpeg-xmp-all-metadata");
    let file = src.join("photo.jpg");
    let original = write_jpeg_xmp(&file, &jpeg_xmp_packet(1, "On-disk title"));
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    assert!(!s.xmp.auto_write);
    let before = s.catalog.photo(id).unwrap().clone();
    let supplied = write_jpeg_xmp(&src.join("supplied.jpg"), &jpeg_xmp_packet(4, "Supplied title"));
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let expected_path = file.to_string_lossy().into_owned();
    s.media.file_bytes = Some(Arc::new(move |path| {
        assert_eq!(path, expected_path);
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(supplied.clone())
    }));

    let query = s.execute("photo.allMetadata", &json!({"id": id.0})).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let xmp = query["xmp"].as_array().unwrap();
    assert!(
        xmp.iter().any(|x| x["name"] == "dc:title" && x["value"] == "Supplied title"),
        "All Metadata must use the bytes already supplied: {query}"
    );
    assert!(xmp.iter().any(|x| x["name"] == "xmp:Rating" && x["value"] == "4"), "{query}");
    assert!(!xmp.iter().any(|x| x["value"] == "On-disk title"), "{query}");

    let sidecar = src.join("photo.xmp");
    let packet = jpeg_xmp_packet(5, "Sidecar title");
    std::fs::write(&sidecar, &packet).unwrap();
    let query = s.execute("photo.allMetadata", &json!({"id": id.0})).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    let xmp = query["xmp"].as_array().unwrap();
    assert!(xmp.iter().any(|x| x["name"] == "dc:title" && x["value"] == "Sidecar title"), "{query}");
    assert!(xmp.iter().any(|x| x["name"] == "xmp:Rating" && x["value"] == "5"), "{query}");
    assert!(!xmp.iter().any(|x| x["value"] == "Supplied title"), "{query}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, &photo.meta.title), (before.rating, &before.meta.title));
    assert_eq!(photo.develop, before.develop);
    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), packet);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn demo_photos_have_no_sidecar() {
    let mut s = Session::with_demo();
    let r = s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    assert_eq!(r["written"].as_array().unwrap().len(), 0);
    assert_eq!(r["failed"].as_array().unwrap().len(), 1);
}

/// All Metadata: EXIF rows from the file and its XMP, for a photo on disk.
#[test]
fn all_metadata_lists_exif_and_xmp() {
    let dir = temp_dir("allmeta");
    let path = dir.join("tagged.jpg");
    let img = lightcraft_raster::Rgba8 { width: 16, height: 8, data: vec![[90, 120, 200, 255]; 128] };
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { make: Some("Maker".into()), iso: Some(800), ..Default::default() });
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
    let jpg = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap();
    std::fs::write(&path, jpg).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    s.execute("photo.setMeta", &json!({"title": "A title"})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    let r = s.execute("photo.allMetadata", &json!({})).unwrap();
    let exif = r["exif"].as_array().unwrap();
    assert!(exif.iter().any(|e| e["name"] == "Make" && e["value"] == "Maker"), "{r}");
    assert!(exif.iter().any(|e| e["name"] == "ISO Speed" && e["value"] == "800"));
    assert!(r["xmp"].as_array().unwrap().iter().any(|x| x["name"] == "dc:title" && x["value"] == "A title"), "the sidecar's fields: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Convert to DNG: a corpus raw (skipped without the corpus) becomes a DNG next to it with the
/// photo relinked and its edits kept; undo goes back to the original; non-raws are skipped.
#[test]
fn convert_raw_to_dng() {
    let corpus = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw/nef-nikon-d5100-uncompressed.nef");
    let mut s = Session::new().with_fs();
    // a non-raw is skipped
    let dir = temp_dir("todng");
    let png = dir.join("a.png");
    write_png(&png, 3);
    s.execute("library.import", &json!({"paths": [png.to_string_lossy()]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!((r["converted"].as_array().unwrap().len(), r["skipped"].as_array().unwrap().len()), (0, 1));
    if !corpus.exists() {
        lightcraft_testkit::skip!(Corpus, "{} absent", corpus.display());
        return;
    }
    let nef = dir.join("shot.nef");
    std::fs::copy(&corpus, &nef).unwrap();
    s.execute("library.import", &json!({"paths": [nef.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.6})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 1, "{r}");
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!((p.file_name.as_str(), p.format.as_str()), ("shot.dng", "DNG"));
    assert!(dir.join("shot.dng").exists() && nef.exists(), "the original is kept");
    assert_eq!(p.develop.light.exposure, 0.6, "edits kept");
    let bytes = std::fs::read(dir.join("shot.dng")).unwrap();
    assert_eq!(lightcraft_raw::probe(&bytes), Some(lightcraft_raw::RawFormat::Dng));
    assert!(s.render_now(id, 64, 64).is_ok(), "the DNG renders");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().file_name, "shot.nef");
    // Copy as DNG at import: only the DNG lands in the destination
    let card = dir.join("card");
    std::fs::create_dir_all(&card).unwrap();
    std::fs::copy(&corpus, card.join("DSC_1.NEF")).unwrap();
    let dest = dir.join("dest");
    let mut s = Session::new().with_fs();
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat", "dng": true}),
        )
        .unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 1, "{r}");
    let names: Vec<String> = std::fs::read_dir(&dest).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    assert_eq!(names, ["DSC_1.dng"]);
    assert!(card.join("DSC_1.NEF").exists(), "the card is untouched");
    let id2 = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    assert_eq!(s.catalog.photo(id2).unwrap().format, "DNG");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #106: Convert to DNG wrote straight to the final name (no temp file, sync or check) and
/// relinked the photo even when the write was cut short. A failed write now leaves no DNG and
/// the photo on its raw; a good one is verified and never replaces an existing file.
#[test]
fn convert_to_dng_is_verified_and_atomic() {
    let dir = temp_dir("todng-safe");
    // a synthetic raw (stored as DNG, catalogued as a NEF so Convert to DNG takes it)
    let raw = dir.join("shot.dng");
    let bytes = synthetic_dng_with(None, Default::default());
    std::fs::write(&raw, &bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let path = raw.to_string_lossy().to_string();
    s.catalog
        .apply(lightcraft_catalog::Op::Relink {
            id,
            file_name: "shot.dng".into(),
            source: lightcraft_catalog::Source::File { path: path.clone() },
            format: Some("NEF".into()),
            kind: None,
        })
        .unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy_id = PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let names = || {
        let mut v: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    };
    {
        // the drive fills up part-way
        let _fault = lightcraft_catalog::safe_file::fail_writes_after(200);
        let r = s.execute("photo.convertToDng", &json!({})).unwrap();
        assert_eq!(r["converted"].as_array().unwrap().len(), 0, "{r}");
        assert!(r["skipped"][0][1].as_str().unwrap().contains("the raw is kept"), "{r}");
    }
    assert_eq!(names(), ["shot.dng"], "no partial DNG");
    assert_eq!(s.catalog.photo(id).unwrap().source, lightcraft_catalog::Source::File { path: path.clone() }, "not relinked");
    #[cfg(not(target_arch = "wasm32"))]
    let rect = {
        let rect = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 };
        s.faces.index.insert(id.0, &rect, vec![1.0]);
        s.faces.scanned.insert(id.0);
        rect
    };
    let raw_hash = s.catalog.photo(id).unwrap().content_hash.clone();
    // a good conversion: a new name (the existing file is not replaced), decodable, relinked
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    let out = r["converted"][0]["path"].as_str().unwrap().to_string();
    assert!(out.ends_with("shot-2.dng"), "{r}");
    assert_eq!(std::fs::read(&raw).unwrap(), bytes, "the raw is untouched");
    let back = lightcraft_raw::decode(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(back.data, lightcraft_raw::decode(&bytes).unwrap().data);
    let converted_size = std::fs::metadata(&out).unwrap().len();
    assert_eq!(s.catalog.photo(id).unwrap().file_size, converted_size);
    assert_eq!(s.catalog.photo(copy_id).unwrap().file_size, converted_size, "virtual copies share the converted file");
    assert_eq!(s.catalog.photo(copy_id).unwrap().source, lightcraft_catalog::Source::File { path: out.clone() });
    assert_eq!(s.catalog.photo(id).unwrap().source, lightcraft_catalog::Source::File { path: out });
    assert_eq!(names(), ["shot-2.dng", "shot.dng"], "no temp file left");
    let dng_hash = s.catalog.photo(id).unwrap().content_hash.clone();
    assert_ne!(dng_hash, raw_hash, "the DNG has its own file identity");
    let matches = crate::import::scan(&mut s, std::slice::from_ref(&path));
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].existing, Some(id.0), "the original raw still matches its conversion");
    #[cfg(not(target_arch = "wasm32"))]
    let retained = |s: &Session| s.faces.index.contains(id.0, &rect) && s.faces.scanned.contains(id.0);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(retained(&s), "lossless conversion retains face results");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, raw_hash);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(retained(&s), "undo retains face results");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, dng_hash);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(retained(&s), "redo retains face results");
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::fs::write(&raw, b"replacement").unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(!retained(&s), "Undo must not keep the old faces for a replaced original");
        s.faces.index.insert(id.0, &rect, vec![2.0]);
        s.faces.scanned.insert(id.0);
        s.execute("edit.redo", &json!({})).unwrap();
        assert!(!s.faces.index.contains(id.0, &rect) && !s.faces.scanned.contains(id.0), "Redo must drop faces indexed on the replacement");
        s.execute("edit.undo", &json!({})).unwrap();
        let before = s.catalog.photo(id).unwrap().clone();
        std::fs::write(dir.join("shot-2.dng"), b"different DNG").unwrap();
        assert!(s.execute("edit.redo", &json!({})).is_err());
        assert_eq!(s.catalog.photo(id).unwrap(), &before, "Redo must not attribute old facts to the replacement");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #5251: Convert, Undo, Convert again (or the raw coming back as a new photo) wrote `shot-2.dng`,
/// `shot-3.dng`… each holding the raw data `shot.dng` already has. A DNG next to the raw with the same raw data is
/// reused; one with other data is not; a DNG another photo already uses is not taken a second time.
#[test]
fn converting_again_reuses_the_dng_already_written() {
    let dir = temp_dir("todng-reuse");
    let raw = dir.join("shot.nef");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let relink = |s: &mut Session, id: lightcraft_catalog::PhotoId, name: &str, path: &Path| {
        s.catalog
            .apply(lightcraft_catalog::Op::Relink {
                id,
                file_name: name.into(),
                source: lightcraft_catalog::Source::File { path: path.to_string_lossy().to_string() },
                format: Some("NEF".into()),
                kind: None,
            })
            .unwrap();
    };
    relink(&mut s, id, "shot.nef", &raw);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let names = || {
        let mut v: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    };
    let on = |s: &Session, id| s.catalog.photo(id).unwrap().source.clone();
    let file = |p: &Path| lightcraft_catalog::Source::File { path: p.to_string_lossy().to_string() };

    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], false, "{r}");
    assert_eq!(on(&s, id), file(&dir.join("shot.dng")));
    // undo: back on the raw, the DNG stays on disk; converting again reuses it
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(on(&s, id), file(&raw));
    let output = dir.join("shot.dng");
    let bytes = std::fs::read(&output).unwrap();
    let expected_hash = crate::files::probe_bytes("shot.dng", &bytes).unwrap().content_hash;
    assert_ne!(s.catalog.photo(id).unwrap().content_hash, expected_hash, "the DNG has different bytes");
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], true, "{r}");
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, expected_hash);
    assert_eq!(on(&s, id), file(&dir.join("shot.dng")), "{r}");
    assert_eq!(names(), ["shot.dng", "shot.nef"], "no second DNG");

    // the raw comes back as another photo while the first is on the DNG: that DNG is not taken twice
    let other = dir.join("other.nef");
    std::fs::write(&other, synthetic_dng_of(32, 24, "RGGB", vec![900; 32 * 24], None, Default::default())).unwrap();
    s.execute("library.import", &json!({"paths": [other.to_string_lossy()]})).unwrap();
    let id2 = s.catalog.photos().find(|p| p.file_name == "other.nef").unwrap().id;
    relink(&mut s, id2, "shot.nef", &raw);
    s.execute("library.select", &json!({"ids": [id2.0]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 0, "{r}");
    assert!(r["skipped"][0][1].as_str().unwrap().contains("already in the library"), "{r}");
    assert_eq!(on(&s, id2), file(&raw), "not relinked");
    assert!(!names().contains(&"shot-2.dng".to_string()), "{:?}", names());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A DNG held by a photo in Recently Deleted is not taken by another photo, a repeated id is converted once, and a
/// free identical DNG further on is used when the first one is held.
#[test]
fn converting_reuse_respects_deleted_holders_duplicates_and_later_candidates() {
    let dir = temp_dir("todng-holders");
    let raw = dir.join("shot.nef");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let relink = |s: &mut Session, id: lightcraft_catalog::PhotoId, name: &str, path: &Path| {
        s.catalog
            .apply(lightcraft_catalog::Op::Relink {
                id,
                file_name: name.into(),
                source: lightcraft_catalog::Source::File { path: path.to_string_lossy().to_string() },
                format: Some("NEF".into()),
                kind: None,
            })
            .unwrap();
    };
    relink(&mut s, id, "shot.nef", &raw);
    // a repeated id is converted once and not also skipped
    let r = s.execute("photo.convertToDng", &json!({"ids": [id.0, id.0]})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["skipped"].as_array().unwrap().len(), 0, "{r}");

    // the photo on shot.dng goes to Recently Deleted; another photo on the same raw does not take that DNG
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    let other = dir.join("other.nef");
    std::fs::write(&other, synthetic_dng_of(32, 24, "RGGB", vec![900; 32 * 24], None, Default::default())).unwrap();
    s.execute("library.import", &json!({"paths": [other.to_string_lossy()]})).unwrap();
    let id2 = s.catalog.photos().find(|p| p.file_name == "other.nef").unwrap().id;
    relink(&mut s, id2, "shot.nef", &raw);
    let r = s.execute("photo.convertToDng", &json!({"ids": [id2.0]})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 0, "{r}");
    assert!(r["skipped"][0][1].as_str().unwrap().contains("already in the library"), "{r}");

    // a byte-identical DNG further on that nobody holds is used instead
    std::fs::copy(dir.join("shot.dng"), dir.join("shot-2.dng")).unwrap();
    let r = s.execute("photo.convertToDng", &json!({"ids": [id2.0]})).unwrap();
    assert_eq!(r["converted"][0]["reused"], true, "{r}");
    assert!(r["converted"][0]["path"].as_str().unwrap().ends_with("shot-2.dng"), "{r}");
    assert!(!dir.join("shot-3.dng").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A same-named DNG with different raw data is not reused.
#[test]
fn converting_does_not_reuse_a_dng_with_other_raw_data() {
    let dir = temp_dir("todng-other");
    let raw = dir.join("shot.nef");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    std::fs::write(dir.join("shot.dng"), synthetic_dng_of(32, 24, "RGGB", vec![900; 32 * 24], None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().find(|p| p.file_name == "shot.nef").unwrap().id;
    s.catalog
        .apply(lightcraft_catalog::Op::Relink {
            id,
            file_name: "shot.nef".into(),
            source: lightcraft_catalog::Source::File { path: raw.to_string_lossy().to_string() },
            format: Some("NEF".into()),
            kind: None,
        })
        .unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], false, "{r}");
    assert!(dir.join("shot-2.dng").exists(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session that probes and catalogues synthetic raws (stored as DNG) as NEFs, so Convert to DNG and Copy as DNG take them.
fn nef_session() -> Session {
    let mut s = Session::new().with_fs();
    let real = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let mut info = real(path)?;
        if info.kind == lightcraft_catalog::MediaKind::Raw && !path.to_ascii_lowercase().ends_with(".dng") {
            info.format = "NEF".into();
        }
        Ok(info)
    }));
    s
}

/// A session whose one photo is `<dir>/shot.nef` as a NEF, selected (the bytes there are a synthetic DNG).
fn shot_nef_session(dir: &Path) -> (Session, PhotoId) {
    let raw = dir.join("shot.nef");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.catalog
        .apply(lightcraft_catalog::Op::Relink {
            id,
            file_name: "shot.nef".into(),
            source: lightcraft_catalog::Source::File { path: raw.to_string_lossy().to_string() },
            format: Some("NEF".into()),
            kind: None,
        })
        .unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    (s, id)
}

#[test]
fn converting_preserves_infrared_on_the_original_and_same_source_copy() {
    let dir = super::TestDir::new("todng-infrared");
    let (mut s, id) = shot_nef_session(&dir);
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"name": "Infrared copy"})).unwrap()["ids"][0].as_u64().unwrap());
    let set_infrared = |s: &mut Session, photo: PhotoId, enabled: bool| {
        s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
        s.execute("develop.infrared", &json!({"enabled": enabled})).unwrap();
    };
    let assert_skipped = |s: &mut Session, infrared: PhotoId| {
        let before = s.catalog.photo(id).unwrap().clone();
        let copy_before = s.catalog.photo(copy).unwrap().clone();
        let result = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
        assert!(result["converted"].as_array().unwrap().is_empty(), "{result}");
        assert_eq!(result["skipped"][0][0], id.0, "{result}");
        let reason = result["skipped"][0][1].as_str().unwrap();
        assert!(reason.contains("turn off Infrared camera look") && reason.contains(&format!("(photo {})", infrared.0)), "{result}");
        assert!(!dir.join("shot.dng").exists());
        assert_eq!(s.catalog.photo(id).unwrap(), &before);
        assert_eq!(s.catalog.photo(copy).unwrap(), &copy_before);
    };

    set_infrared(&mut s, id, true);
    assert_skipped(&mut s, id);
    set_infrared(&mut s, id, false);
    set_infrared(&mut s, copy, true);
    assert_skipped(&mut s, copy);

    let own_raw = dir.join("independent.nef");
    std::fs::copy(dir.join("shot.nef"), &own_raw).unwrap();
    s.catalog
        .apply(lightcraft_catalog::Op::Relink {
            id: copy,
            file_name: "independent.nef".into(),
            source: lightcraft_catalog::Source::File { path: own_raw.to_string_lossy().into_owned() },
            format: None,
            kind: None,
        })
        .unwrap();
    let copy_before = s.catalog.photo(copy).unwrap().clone();
    let result = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(result["converted"][0]["id"], id.0, "{result}");
    assert_eq!(s.catalog.photo(copy).unwrap(), &copy_before);
}

#[test]
fn redo_accepts_only_metadata_edits_and_tracks_the_current_dng_bytes() {
    let dir = super::TestDir::new("redo-dng-metadata");
    let (mut s, id) = shot_nef_session(&dir);
    let result = s.execute("photo.convertToDng", &json!({})).unwrap();
    let path = result["converted"][0]["path"].as_str().unwrap();
    let original = std::fs::read(path).unwrap();
    let mut raw = lightcraft_raw::decode(&original).unwrap();
    let options = lightcraft_raw::DngWriteOptions { xmp: Some(r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"/>"#.into()), ..Default::default() };
    let edited = lightcraft_raw::write_dng(&raw, &options).unwrap();
    assert_ne!(original, edited);
    s.execute("edit.undo", &json!({})).unwrap();
    match &mut raw.data {
        lightcraft_raw::RawData::U16(samples) => samples[0] ^= 1,
        lightcraft_raw::RawData::F32(samples) => samples[0] = f32::from_bits(samples[0].to_bits() ^ 1),
    }
    std::fs::write(path, lightcraft_raw::write_dng(&raw, &options).unwrap()).unwrap();
    assert!(s.execute("edit.redo", &json!({})).is_err());

    std::fs::write(path, &edited).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    let hash = lightcraft_preview::hash_bytes(&edited).to_string();
    assert_eq!(photo.library_file(), Some(path));
    assert_eq!(photo.file_size, edited.len() as u64);
    assert_eq!(photo.content_hash.as_ref(), Some(&hash));
    assert_eq!(photo.dng_origin.as_ref().unwrap().1, hash);
}

#[test]
fn redo_accepts_the_returned_verified_dng_after_refusing_a_replacement() {
    let dir = super::TestDir::new("returned-dng");
    let (mut s, id) = shot_nef_session(&dir);
    let result = s.execute("photo.convertToDng", &json!({"ids":[id.0]})).unwrap();
    let dng = result["converted"][0]["path"].as_str().unwrap();
    let bytes = std::fs::read(dng).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    std::fs::write(dng, vec![1; bytes.len()]).unwrap();
    assert!(s.execute("edit.redo", &json!({})).is_err());
    std::fs::write(dng, bytes).unwrap();
    let checked = std::thread::spawn(s.dng_redo_job().unwrap()).join().unwrap().unwrap();
    checked.finish(&mut s).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().library_file(), Some(dng));
}

#[test]
fn redo_checks_the_dng_even_when_the_raw_changed_before_conversion() {
    let dir = super::TestDir::new("stale-conversion-history");
    let (mut s, id) = shot_nef_session(&dir);
    std::fs::write(dir.join("shot.nef"), synthetic_dng_of(32, 24, "RGGB", vec![900; 32 * 24], None, Default::default())).unwrap();
    let result = s.execute("photo.convertToDng", &json!({"ids":[id.0]})).unwrap();
    let dng = result["converted"][0]["path"].as_str().unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    std::fs::write(dng, b"other pixels").unwrap();
    assert!(s.execute("edit.redo", &json!({})).is_err());
    assert_eq!(s.catalog.photo(id).unwrap(), &before);
}

#[test]
fn converting_skips_a_new_or_reused_dng_replaced_before_commit() {
    for reuse in [false, true] {
        let dir = super::TestDir::new(&format!("todng-batch-replaced-{reuse}"));
        let (mut s, first) = shot_nef_session(&dir);
        if reuse {
            s.execute("photo.convertToDng", &json!({"ids":[first.0]})).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
        }
        let before = s.catalog.photo(first).unwrap().clone();
        let other = dir.join("other.nef");
        std::fs::write(&other, synthetic_dng_of(32, 24, "RGGB", vec![900; 32 * 24], None, Default::default())).unwrap();
        let result = s.execute("library.import", &json!({"paths":[other]})).unwrap();
        let second = PhotoId(result["imported"][0].as_u64().unwrap());
        s.catalog
            .apply(lightcraft_catalog::Op::Relink {
                id: second,
                file_name: "other.nef".into(),
                source: lightcraft_catalog::Source::File { path: other.to_string_lossy().into() },
                format: Some("NEF".into()),
                kind: None,
            })
            .unwrap();
        let destination = dir.join("shot.dng");
        let displaced = dir.join("displaced.dng");
        s.media.file_bytes = Some(std::sync::Arc::new(move |path| {
            if Path::new(path) == other {
                std::fs::rename(&destination, &displaced).unwrap();
                std::fs::write(&destination, b"other pixels").unwrap();
            }
            std::fs::read(path).map_err(|e| e.to_string())
        }));
        let report = s.execute("photo.convertToDng", &json!({"ids":[first.0, second.0]})).unwrap();
        assert_eq!(report["skipped"][0][0], first.0, "{report}");
        assert_eq!(report["converted"][0]["id"], second.0, "{report}");
        assert_eq!(s.catalog.photo(first).unwrap(), &before);
        assert_eq!(std::fs::read(dir.join("shot.dng")).unwrap(), b"other pixels");
    }
}

/// A matching DNG is found past a number nothing has.
#[cfg(unix)]
#[test]
fn converting_skips_a_link_to_a_matching_dng() {
    let dir = temp_dir("todng-link");
    let (mut s, id) = shot_nef_session(&dir);
    s.execute("photo.convertToDng", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let next = dir.join("shot-2.dng");
    std::fs::rename(dir.join("shot.dng"), &next).unwrap();
    std::os::unix::fs::symlink(&next, dir.join("shot.dng")).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], true, "{r}");
    assert_eq!(s.catalog.photo(id).unwrap().source, lightcraft_catalog::Source::File { path: next.to_string_lossy().into() });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn converting_reuses_a_matching_dng_past_a_missing_number() {
    let dir = temp_dir("todng-gap");
    std::fs::write(dir.join("shot.dng"), synthetic_dng_of(32, 24, "RGGB", vec![900; 32 * 24], None, Default::default())).unwrap();
    let (mut s, id) = shot_nef_session(&dir);
    s.execute("photo.convertToDng", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    std::fs::rename(dir.join("shot-2.dng"), dir.join("shot-3.dng")).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], true, "{r}");
    let want = lightcraft_catalog::Source::File { path: dir.join("shot-3.dng").to_string_lossy().to_string() };
    assert_eq!(s.catalog.photo(id).unwrap().source, want, "{r}");
    assert!(!dir.join("shot-2.dng").exists(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A same-named DNG with the same samples but other black levels is not reused: it would develop differently.
#[test]
fn converting_does_not_reuse_a_dng_with_other_sensor_levels() {
    let dir = temp_dir("todng-levels");
    let mut other = lightcraft_raw::decode(&synthetic_dng_with(None, Default::default())).unwrap();
    other.black = lightcraft_raw::BlackLevel::uniform(0.0);
    std::fs::write(dir.join("shot.dng"), lightcraft_raw::write_dng(&other, &Default::default()).unwrap()).unwrap();
    let (mut s, _) = shot_nef_session(&dir);
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], false, "{r}");
    assert!(dir.join("shot-2.dng").exists(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A DNG another photo uses under another name for the same file (here a hard link) is not taken a second time.
#[test]
fn converting_skips_a_dng_another_photo_uses_under_another_name() {
    let dir = temp_dir("todng-alias");
    let (mut s, id) = shot_nef_session(&dir);
    s.execute("photo.convertToDng", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let other = dir.join("other.nef");
    std::fs::write(&other, synthetic_dng_of(32, 24, "RGGB", vec![900; 32 * 24], None, Default::default())).unwrap();
    s.execute("library.import", &json!({"paths": [other.to_string_lossy()]})).unwrap();
    let id2 = s.catalog.photos().find(|p| p.file_name == "other.nef").unwrap().id;
    let alias = dir.join("alias.dng");
    std::fs::hard_link(dir.join("shot.dng"), &alias).unwrap();
    s.catalog
        .apply(lightcraft_catalog::Op::Relink {
            id: id2,
            file_name: "alias.dng".into(),
            source: lightcraft_catalog::Source::File { path: alias.to_string_lossy().to_string() },
            format: Some("DNG".into()),
            kind: None,
        })
        .unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 0, "{r}");
    assert!(r["skipped"][0][1].as_str().unwrap().contains("already in the library"), "{r}");
    let want = lightcraft_catalog::Source::File { path: dir.join("shot.nef").to_string_lossy().to_string() };
    assert_eq!(s.catalog.photo(id).unwrap().source, want, "not relinked");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Browsing the folder after Convert then Undo records the DNG as a Local photo: that is not the library using it.
#[test]
fn converting_reuses_a_dng_that_was_only_browsed() {
    let dir = temp_dir("todng-browsed");
    let (mut s, id) = shot_nef_session(&dir);
    s.execute("photo.convertToDng", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("library.browse", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert!(s.catalog.photos().any(|p| p.local && p.file_name == "shot.dng"), "browsing records the DNG");
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], true, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The browsed record of the DNG gives way when its file is reused, in the conversion's undo step: no file has two
/// records. One the person rated while browsing keeps the DNG from being taken.
#[test]
fn converting_reuses_a_browsed_dng_without_leaving_two_records() {
    let dir = temp_dir("todng-browsed-gone");
    let (mut s, id) = shot_nef_session(&dir);
    s.execute("photo.convertToDng", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("library.browse", &json!({"path": dir.to_string_lossy()})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let on_dng = |s: &Session| {
        s.catalog.photos().filter(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path.ends_with("shot.dng"))).count()
    };
    assert_eq!(on_dng(&s), 1, "the browsed record");
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"][0]["reused"], true, "{r}");
    assert_eq!(on_dng(&s), 1, "only the converted photo");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(on_dng(&s), 1, "undo brings the browsed record back, and the photo is on its raw");
    // rated while browsing: it holds something of the person's, so the DNG is not taken
    let browsed = s.catalog.photos().find(|p| p.local && p.file_name == "shot.dng").unwrap().id;
    s.execute("library.select", &json!({"ids": [browsed.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 0, "{r}");
    assert_eq!(on_dng(&s), 1, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A browsed record of the DNG that is in Recently Deleted keeps the DNG from being taken: restoring it would leave two
/// live records on one file.
#[test]
fn converting_does_not_reuse_a_dng_whose_browsed_record_is_deleted() {
    let dir = temp_dir("todng-browsed-deleted");
    let (mut s, id) = shot_nef_session(&dir);
    s.execute("photo.convertToDng", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("library.browse", &json!({"path": dir.to_string_lossy()})).unwrap();
    let browsed = s.catalog.photos().find(|p| p.local && p.file_name == "shot.dng").unwrap().id;
    s.execute("photo.delete", &json!({"ids": [browsed.0]})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    assert_eq!(r["converted"].as_array().unwrap().len(), 0, "{r}");
    let want = lightcraft_catalog::Source::File { path: dir.join("shot.nef").to_string_lossy().to_string() };
    assert_eq!(s.catalog.photo(id).unwrap().source, want, "not relinked");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #5392: a photo moved onto a DNG by Convert to DNG, or imported with Copy as DNG, records the DNG's size, so
/// Scan Folder for Changes doesn't list it as changed on disk (it compared the DNG's length with the raw's).
#[test]
fn a_photo_converted_to_dng_is_not_reported_as_changed_on_disk() {
    let changed = |s: &mut Session, dir: &Path| -> Vec<String> {
        let r = s.execute("folder.scanChanges", &json!({"path": dir.to_string_lossy()})).unwrap();
        r["changed"].as_array().unwrap().iter().map(|c| c["path"].as_str().unwrap_or_default().to_string()).collect()
    };
    // Convert to DNG
    let dir = temp_dir("todng-size");
    let raw = dir.join("shot.nef");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = nef_session();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    assert_eq!(s.catalog.photo(id).unwrap().format, "NEF");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let r = s.execute("photo.convertToDng", &json!({})).unwrap();
    let out = r["converted"][0]["path"].as_str().unwrap().to_string();
    assert_ne!(std::fs::metadata(&out).unwrap().len(), std::fs::metadata(&raw).unwrap().len(), "the DNG is another size than the raw");
    assert_eq!(changed(&mut s, &dir), Vec::<String>::new(), "after Convert to DNG");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().file_size, std::fs::metadata(&raw).unwrap().len(), "undo gives the raw's size back");
    assert_eq!(changed(&mut s, &dir), Vec::<String>::new(), "after undo");
    let _ = std::fs::remove_dir_all(&dir);

    // Copy as DNG at import
    let dir = temp_dir("copy-dng-size");
    let card = dir.join("card");
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(card.join("DSC_1.nef"), synthetic_dng_with(None, Default::default())).unwrap();
    let dest = dir.join("dest");
    let mut s = nef_session();
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat", "dng": true}),
        )
        .unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    assert_eq!(s.catalog.photo(id).unwrap().file_name, "DSC_1.dng", "{r}");
    assert_ne!(
        std::fs::metadata(dest.join("DSC_1.dng")).unwrap().len(),
        std::fs::metadata(card.join("DSC_1.nef")).unwrap().len(),
        "the DNG is another size than the raw"
    );
    assert_eq!(changed(&mut s, &dest), Vec::<String>::new(), "after Copy as DNG");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Copy as DNG import of the raw `DSC_1.nef` in `dir`, with `settings` as presets of those ids.
fn copy_as_dng(dir: &std::path::Path, settings: &[(&str, serde_json::Value)]) -> (Session, crate::import::ImportOptions) {
    std::fs::write(dir.join("DSC_1.nef"), synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = nef_session();
    for (id, settings) in settings {
        s.presets.push(serde_json::from_value(json!({"id": id, "name": id, "group": "Mine", "settings": settings})).unwrap());
    }
    let opts = crate::import::ImportOptions {
        mode: crate::import::ImportMode::Copy,
        destination: Some(dir.join("dest").to_string_lossy().into_owned()),
        convert_dng: true,
        ..Default::default()
    };
    (s, opts)
}

/// Defaults chosen while a Copy as DNG import runs don't give its photos the infrared look their DNG can't hold.
#[test]
fn copy_as_dng_keeps_the_import_look_its_raws_were_converted_for() {
    use crate::import::{ImportJob, commit_prepared};
    let dir = super::TestDir::new("copy-dng-infrared-default-changed");
    let (mut s, opts) = copy_as_dng(&dir, &[("plain", json!({"light": {"exposure": 1.0}})), ("ir", json!({"infrared": true}))]);
    s.import_defaults.raw_preset = Some("plain".into());
    let mut job = ImportJob::new(&mut s, opts).unwrap();
    let prepared = job.prepare(&[dir.join("DSC_1.nef").to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    s.import_defaults.raw_preset = Some("ir".into());
    let report = commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let p = s.catalog.photo(PhotoId(report.imported[0])).unwrap();
    assert!(p.file_name.ends_with(".dng") && report.not_converted.is_empty(), "{report:?}");
    let look = p.import_defaults();
    assert!(!look.infrared && !p.develop.infrared && look.light.exposure == 1.0, "the look the import started with");
}

/// A preset that turns the infrared look off but can't be applied leaves the sidecar's on: the raw is kept.
#[test]
fn copy_as_dng_keeps_the_raw_when_the_preset_that_turns_infrared_off_does_not_apply() {
    let dir = super::TestDir::new("copy-dng-infrared-bad-preset");
    let (mut s, opts) = copy_as_dng(&dir, &[("bad", json!({"infrared": false, "light": {"exposure": "invalid"}}))]);
    let demo = Session::with_demo();
    let mut edited = lightcraft_catalog::Photo::clone(demo.catalog.photos().next().unwrap());
    std::sync::Arc::make_mut(&mut edited.develop).infrared = true;
    std::fs::write(dir.join("DSC_1.xmp"), demo.sidecar_packet_of(&edited)).unwrap();
    let opts = crate::import::ImportOptions { preset: s.presets.iter().find(|p| p.id == "bad").cloned(), ..opts };
    let paths = [dir.join("DSC_1.nef").to_string_lossy().into_owned()];
    let report = crate::import::import_with(&mut s, &paths, &opts).unwrap();
    let p = s.catalog.photo(PhotoId(report.imported[0])).unwrap();
    assert!(crate::media::uses_infrared(p, &p.develop), "{report:?}");
    assert!(p.file_name.ends_with(".nef"), "{report:?}");
    assert!(report.not_converted[0].reason.contains("Infrared"), "{report:?}");
}

/// Issue #6705: Copy as DNG baked the camera's ordinary colours into a photo whose settings use the infrared look. The
/// raw is copied as it is instead, and the report says why.
#[test]
fn copy_as_dng_keeps_the_raw_of_a_photo_with_the_infrared_look() {
    let dir = super::TestDir::new("copy-dng-infrared");
    let card = dir.join("card");
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(card.join("DSC_1.nef"), synthetic_dng_with(None, Default::default())).unwrap();
    // the look the default preset gives (Before), and the one the import's own preset sets over it
    for (before, infrared) in [(false, true), (true, false), (false, false)] {
        let mut s = nef_session();
        for (id, infrared) in [("default", before), ("ir", infrared)] {
            let settings = json!({"infrared": infrared});
            s.presets.push(serde_json::from_value(json!({"id": id, "name": id, "group": "Mine", "settings": settings})).unwrap());
        }
        s.import_defaults.raw_preset = Some("default".into());
        let dest = dir.join(format!("dest-{before}-{infrared}"));
        let r = s
            .execute(
                "library.import",
                &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat", "dng": true, "preset": "ir"}),
            )
            .unwrap();
        let p = s.catalog.photo(PhotoId(r["imported"][0].as_u64().unwrap())).unwrap();
        let looks = [&p.import_defaults(), &*p.develop].map(|look| crate::media::uses_infrared(p, look));
        assert_eq!(looks, [before, infrared], "{r}");
        assert_eq!(p.file_name, if before || infrared { "DSC_1.nef" } else { "DSC_1.dng" }, "{r}");
        assert_eq!(r["notConverted"][0]["reason"].as_str().is_some_and(|why| why.contains("Infrared")), before || infrared, "{r}");
    }
}

/// Edit in External Editor (engine half): a 16-bit TIFF `-Edit` copy with the edits, next to
/// the original, added and stacked on top of it; a second one doesn't overwrite the first.
#[test]
fn external_edit_copy_is_stacked() {
    let dir = temp_dir("extedit");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let r = s.execute("photo.editExternal", &json!({})).unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("beach-Edit.tif"), "{path}");
    let bytes = std::fs::read(&path).unwrap();
    let d = lightcraft_codecs::decode(&bytes, Default::default()).unwrap();
    assert_eq!(d.bit_depth, 16);
    let new = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    assert_eq!(s.active(), Some(new));
    assert_eq!(r["stacked"], true, "the result says the copy is stacked: {r}");
    let st = s.catalog.stack_of(new).expect("stacked");
    assert_eq!((st.top(), st.photos.contains(&orig)), (new, true));
    let r2 = s.execute("photo.editExternal", &json!({"colorSpace": "proPhoto"})).unwrap();
    assert!(r2["path"].as_str().unwrap().ends_with("beach-Edit-Edit.tif") || r2["path"].as_str().unwrap().contains("-2"), "{r2}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An Auto Sync drag open on the active photo is committed before any copy is rendered, so the recipient that is listed
/// first gets a copy of the look it has now: a second Edit In of it renders the same bytes (the copy already there).
#[test]
fn external_edit_commits_an_auto_sync_drag_before_the_first_copy() {
    let dir = temp_dir("extedit-sync-drag");
    let mut s = Session::new().with_fs();
    let mut import = |name: &str, seed: u8| {
        let src = dir.join(name);
        write_png(&src, seed);
        s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        s.active().unwrap()
    };
    let source = import("source.png", 9);
    let recipient = import("recipient.png", 40);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": -1.0})).unwrap();
    s.execute("library.select", &json!({"ids": [recipient.0, source.0], "active": source.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let r = s.execute("photo.editExternal", &json!({"ids": [recipient.0, source.0]})).unwrap();
    assert!(s.interaction.is_none(), "the drag is committed");
    assert_eq!(s.develop_of(recipient).unwrap().light.exposure, 1.0, "Auto Sync carried it");
    let first = r["copies"][0]["id"].as_u64().unwrap();
    assert_eq!(r["copies"][0]["original"].as_u64(), Some(recipient.0));
    let again = s.execute("photo.editExternal", &json!({"ids": [recipient.0]})).unwrap();
    assert_eq!(again["id"].as_u64(), Some(first), "the first copy already holds the recipient's look: {again}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Edit In on a destination that supplies no file ID (some Windows volumes), with hard links or without: the copy is
/// still written (it used to be, as a temp file renamed into place), and a second one gets another name rather than
/// replacing the first.
#[test]
fn external_edit_copy_is_written_where_files_have_no_id() {
    use lightcraft_catalog::safe_file::{without_file_ids, without_hard_links};
    for links in [true, false] {
        let dir = temp_dir(if links { "extedit-no-id" } else { "extedit-no-id-nolinks" });
        let src = dir.join("beach.png");
        write_png(&src, 9);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
        let _no_ids = without_file_ids();
        let _no_links = (!links).then(without_hard_links);
        let first = s.execute("photo.editExternal", &json!({})).unwrap_or_else(|e| panic!("links {links}: {e:?}"));
        let first_path = first["path"].as_str().unwrap().to_string();
        assert!(first_path.ends_with("beach-Edit.tif"), "{first_path}");
        let first_bytes = std::fs::read(&first_path).unwrap();
        assert!(lightcraft_codecs::decode(&first_bytes, Default::default()).is_ok(), "links {links}");
        s.execute("develop.set", &json!({"control": "light.exposure", "value": -1.0})).unwrap();
        let second = s.execute("photo.editExternal", &json!({})).unwrap_or_else(|e| panic!("links {links}: {e:?}"));
        assert_ne!(second["path"].as_str().unwrap(), first_path, "links {links}: the first copy was replaced");
        assert_eq!(std::fs::read(&first_path).unwrap(), first_bytes, "links {links}");
        let left: Vec<_> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with('.')).collect();
        assert!(left.is_empty(), "links {links}: temp files left: {left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Issue #3617: a second Edit In on a photo whose first copy is unchanged renders the same bytes. Import skips
/// them as a duplicate; the command used to fail with "invalid parameters" and leave the new file behind.
#[test]
fn external_edit_again_on_an_unchanged_copy_still_works() {
    let dir = temp_dir("extedit-again");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let first_path = first["path"].as_str().unwrap().to_string();
    // the editor was closed without saving: same photo, same settings
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let files = || std::fs::read_dir(&dir).unwrap().count();
    let before = files();
    let again = s.execute("photo.editExternal", &json!({})).expect("a second Edit In works");
    let again_path = again["path"].as_str().unwrap();
    assert!(std::path::Path::new(again_path).exists(), "{again}");
    assert_eq!(std::fs::read(again_path).unwrap(), std::fs::read(&first_path).unwrap(), "the same render");
    let id = lightcraft_catalog::PhotoId(again["id"].as_u64().unwrap());
    assert!(s.catalog.photo(id).is_some(), "the copy it hands to the editor is in the library: {again}");
    assert!(files() <= before, "no orphan copy is left on disk ({} files before, {} after)", before, files());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #3617, review of #3628: the unchanged copy was moved to Recently Deleted and its file is gone. Import then
/// restores that photo by pointing it at the file just rendered, so that file must be kept.
#[test]
fn external_edit_again_after_the_copy_was_trashed_keeps_the_file_the_restored_copy_uses() {
    let dir = temp_dir("extedit-trashed");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let copy = first["id"].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [copy]})).unwrap();
    std::fs::remove_file(first["path"].as_str().unwrap()).unwrap();
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let again = s.execute("photo.editExternal", &json!({})).expect("Edit In works after the copy was trashed");
    let path = again["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).exists(), "the copy handed to the editor has its file: {again}");
    let id = lightcraft_catalog::PhotoId(again["id"].as_u64().unwrap());
    let photo = s.catalog.photo(id).expect("in the library");
    assert!(!photo.deleted, "restored from Recently Deleted");
    assert_eq!(photo.source, lightcraft_catalog::Source::File { path: path.to_string() }, "and its file is there");
    // it left the stack when it was deleted: it is stacked on the original again
    let st = s.catalog.stack_of(id).expect("restacked");
    assert_eq!((st.top(), st.photos.contains(&orig)), (id, true));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #6158: the trashed copy's record names its file by another spelling of the path. The render lands on that file,
/// import restores the copy without relinking it, and the render must not be removed as an orphan.
#[test]
fn external_edit_again_keeps_the_render_a_restored_copy_names_by_another_spelling() {
    for (name, detour) in [("dot", "."), ("dotdot", "sub/..")] {
        let dir = temp_dir(&format!("extedit-spelling-{name}"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let src = dir.join("beach.png");
        write_png(&src, 9);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        let orig = s.active().unwrap();
        let first = s.execute("photo.editExternal", &json!({})).unwrap();
        let first_path = first["path"].as_str().unwrap().to_string();
        // the copy's record is dropped (its file stays) and the file is imported again under another spelling
        s.execute("photo.deletePermanently", &json!({"ids": [first["id"].as_u64().unwrap()]})).unwrap();
        let respelled = dir.join(detour).join(Path::new(&first_path).file_name().unwrap()).to_string_lossy().to_string();
        let imported = s.execute("library.import", &json!({"paths": [respelled]})).unwrap();
        let copy = lightcraft_catalog::PhotoId(imported["imported"][0].as_u64().expect("the copy is imported again"));
        let source = lightcraft_catalog::Source::File { path: respelled };
        assert_eq!(s.catalog.photo(copy).unwrap().source, source, "import keeps the spelling it was given");
        s.execute("photo.delete", &json!({"ids": [copy.0]})).unwrap();
        std::fs::remove_file(&first_path).unwrap();
        s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
        let again = s.execute("photo.editExternal", &json!({})).expect("Edit In works after the copy was trashed");
        assert_eq!(again["id"].as_u64(), Some(copy.0), "{name}: the trashed copy is restored: {again}");
        let photo = s.catalog.photo(copy).unwrap();
        assert!(!photo.deleted && photo.source == source, "{name}: restored under the path it had: {again}");
        assert!(Path::new(again["path"].as_str().unwrap()).is_file(), "{name}: the copy handed to the editor has its file: {again}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Review of #3628: the unchanged copy is still in the original's stack, but under it and collapsed. As for a new copy,
/// the copy is put on top and the stack opened, so the editor's file shows in the grid.
#[test]
fn external_edit_again_puts_a_hidden_copy_back_on_top_of_its_stack() {
    let dir = temp_dir("extedit-hidden");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let copy = lightcraft_catalog::PhotoId(first["id"].as_u64().unwrap());
    // the original on top, the stack collapsed: the copy is hidden under it
    s.execute("stack.group", &json!({"ids": [orig.0, copy.0], "top": orig.0, "collapsed": true})).unwrap();
    let hidden = s.catalog.stack_of(copy).expect("stacked");
    assert_eq!((hidden.top(), hidden.collapsed), (orig, true));
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let again = s.execute("photo.editExternal", &json!({})).unwrap();
    assert_eq!(again["id"].as_u64(), Some(copy.0), "the same copy");
    let st = s.catalog.stack_of(copy).expect("still stacked");
    assert_eq!((st.top(), st.collapsed, st.photos.contains(&orig)), (copy, false, true));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #3628: same bytes alone don't make another photo this photo's edit copy. An unrelated photo that holds the
/// render is not handed to the editor or stacked; the command fails and leaves no stray file.
#[test]
fn external_edit_again_does_not_reuse_an_unrelated_photo_with_the_same_bytes() {
    let dir = temp_dir("extedit-unrelated");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let first_path = first["path"].as_str().unwrap().to_string();
    // the render's bytes now belong to a photo that is not the original's copy
    let unrelated = dir.join("holiday.tif");
    std::fs::copy(&first_path, &unrelated).unwrap();
    s.execute("photo.deletePermanently", &json!({"ids": [first["id"].as_u64().unwrap()]})).unwrap();
    let _ = std::fs::remove_file(&first_path);
    let imported = s.execute("library.import", &json!({"paths": [unrelated.to_string_lossy()]})).unwrap();
    let other = lightcraft_catalog::PhotoId(imported["imported"][0].as_u64().expect("the unrelated photo is imported"));
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let files = || std::fs::read_dir(&dir).unwrap().count();
    let before = files();
    assert!(s.execute("photo.editExternal", &json!({})).is_err(), "not reused");
    assert!(s.catalog.stack_of(other).is_none(), "the unrelated photo is not stacked on the original");
    assert!(files() <= before, "no stray file left");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #3628: the catalog still has the copy but its file was removed outside the app. The editor is handed a file
/// that exists (import adds the new render as a copy), never a path to the missing one, and nothing is orphaned.
#[test]
fn external_edit_again_hands_over_a_file_that_exists_when_the_copys_file_is_gone() {
    let dir = temp_dir("extedit-gone");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    std::fs::remove_file(first["path"].as_str().unwrap()).unwrap();
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let files = || std::fs::read_dir(&dir).unwrap().count();
    let before = files();
    let again = s.execute("photo.editExternal", &json!({})).expect("Edit In works when the copy's file is gone");
    let path = again["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).is_file(), "the editor gets a file that exists: {again}");
    assert_eq!(files(), before + 1, "one new copy, nothing orphaned");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #920: with several photos selected, each gets its own `-Edit` copy stacked on its
/// original, the copies end up selected and are all reported; `ids` picks photos explicitly.
#[test]
fn external_edit_copies_every_selected_photo() {
    let dir = temp_dir("extedit-many");
    let paths: Vec<String> = ["a", "b", "c"]
        .iter()
        .zip(9u8..)
        .map(|(n, seed)| {
            let p = dir.join(format!("{n}.png"));
            // different bytes: the import keeps one of identical files
            write_png(&p, seed);
            p.to_string_lossy().into_owned()
        })
        .collect();
    let mut s = Session::new().with_fs();
    let imported = s.execute("library.import", &json!({"paths": paths})).unwrap();
    let originals: Vec<u64> = imported["imported"].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).collect();
    assert_eq!(originals.len(), 3);
    s.execute("library.select", &json!({"ids": originals})).unwrap();
    let r = s.execute("photo.editExternal", &json!({})).unwrap();
    let copies = r["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 3, "{r}");
    for (copy, orig) in copies.iter().zip(&originals) {
        assert_eq!(copy["original"].as_u64(), Some(*orig));
        assert!(copy["path"].as_str().unwrap().ends_with("-Edit.tif"), "{copy}");
        let new = lightcraft_catalog::PhotoId(copy["id"].as_u64().unwrap());
        let st = s.catalog.stack_of(new).expect("stacked");
        assert_eq!((st.top(), st.photos.contains(&lightcraft_catalog::PhotoId(*orig))), (new, true));
        assert!(s.selection.contains(new), "the copies are selected");
    }
    assert_eq!(r["path"], copies[0]["path"], "the single-copy fields name the first copy");
    // an edit since the first copy: identical bytes would be skipped as a duplicate import
    s.execute("develop.set", &json!({"ids": [originals[1]], "control": "light.exposure", "value": 0.5})).unwrap();
    let one = s.execute("photo.editExternal", &json!({"ids": [originals[1]]})).unwrap();
    assert_eq!(one["copies"].as_array().map(Vec::len), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #6116: a photo that failed after another got its copy returned only the error, and that copy stayed in the
/// library unselected and unopened. The copies made are the result, with the photos that got none; a failure before
/// any copy is still the error, and ends it.
#[test]
fn external_edit_reports_the_copies_made_before_a_failure() {
    let dir = temp_dir("extedit-partial");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::with_demo().with_fs();
    let demos: Vec<u64> =
        s.catalog.photos().filter(|p| matches!(p.source, lightcraft_catalog::Source::Demo { .. })).map(|p| p.id.0).take(2).collect();
    assert_eq!(demos.len(), 2);
    let imported = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let file = imported["imported"][0].as_u64().expect("the file photo is imported");
    let edit_files = || std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains("-Edit")).count();
    let photos = s.catalog.len();
    // no `dir`: a demo photo has no folder for its copy
    assert!(s.execute("photo.editExternal", &json!({"ids": [demos[0], file]})).is_err(), "no copy was made: the error");
    assert_eq!((s.catalog.len(), edit_files()), (photos, 0), "the photo after the failure got no copy");
    // (a photo named twice is not also one without a copy)
    let r = s.execute("photo.editExternal", &json!({"ids": [file, demos[0], file, demos[1]]})).expect("one copy was made");
    let copies = r["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 1, "{r}");
    assert_eq!(copies[0]["original"].as_u64(), Some(file), "{r}");
    assert!(Path::new(copies[0]["path"].as_str().unwrap()).is_file(), "{r}");
    let copy = PhotoId(copies[0]["id"].as_u64().unwrap());
    assert_eq!((s.active(), s.selection.ids.as_slice()), (Some(copy), &[copy][..]), "the copy made is selected");
    let not_made = r["notMade"].as_array().expect("the photos without a copy are named");
    assert_eq!(not_made.iter().map(|n| n["id"].as_u64()).collect::<Vec<_>>(), [Some(demos[0]), Some(demos[1])], "{r}");
    assert!(not_made[0]["error"].as_str().is_some_and(|e| !e.is_empty()), "the one that failed says why: {r}");
    assert!(not_made[1].get("error").is_none(), "the one after it was not tried: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Edit in PhotoCraft (engine half): a flat 16-bit PSD `-Edit` copy, which PhotoCraft saves back
/// to in place (it writes a TIFF only through Save As); its saved pixels come back on Reload.
#[test]
fn external_edit_copy_as_psd_round_trips() {
    let dir = temp_dir("extedit-psd");
    let src = dir.join("pier.png");
    let capture = lightcraft_meta::DateTime::parse_iso("2023-05-14T14:40:39").unwrap();
    let source_meta = lightcraft_meta::Metadata { capture_time: Some(capture), title: Some("Dated original".into()), ..Default::default() };
    let exif = lightcraft_meta::write_exif(&source_meta);
    let xmp = lightcraft_meta::write_xmp(&source_meta, None);
    let rgba = lightcraft_raster::Rgba8::from_fn(40, 24, |x, y| [(x * 6) as u8, (y * 9) as u8, 40, 255]);
    let png = lightcraft_codecs::encode_png(
        &lightcraft_codecs::EncodeImage::rgba8(&rgba),
        &lightcraft_codecs::EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() },
    )
    .unwrap();
    std::fs::write(&src, png).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    assert_eq!(s.catalog.photo(orig).unwrap().captured.as_deref(), Some("2023-05-14T14:40:39"));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let r = s.execute("photo.editExternal", &json!({"format": "psd", "bitDepth": 16})).unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("pier-Edit.psd"), "{path}");
    let d = lightcraft_codecs::decode(&std::fs::read(&path).unwrap(), Default::default()).unwrap();
    assert_eq!(d.bit_depth, 16);
    assert!(d.icc.is_some(), "the colour space travels with the file");
    let new = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    assert_eq!(s.catalog.photo(new).unwrap().captured.as_deref(), Some("2023-05-14T14:40:39"));
    let all_metadata = s.execute("photo.allMetadata", &json!({"id": new.0})).unwrap();
    assert!(all_metadata["exif"].as_array().unwrap().iter().any(|row| row["tag"] == json!(0x9003)), "{all_metadata}");
    assert!(
        all_metadata["xmp"].as_array().unwrap().iter().any(|row| row["name"] == "dc:title" && row["value"] == "Dated original"),
        "{all_metadata}"
    );
    assert_eq!(s.catalog.stack_of(new).map(|st| (st.top(), st.photos.contains(&orig))), Some((new, true)));
    // the editor saves the document back over the same file: Reload shows its pixels
    let before = s.render_now(new, 16, 16).unwrap().image.data;
    let (w, h) = (d.width as u32, d.height as u32);
    let px = vec![1000u16; (w * h * 3) as usize];
    let saved =
        lightcraft_codecs::encode_psd(&lightcraft_codecs::EncodeImage::new(w, h, 3, lightcraft_codecs::Samples::U16(&px)), &Default::default())
            .unwrap();
    std::fs::write(&path, saved).unwrap();
    assert_eq!(s.execute("photo.reload", &json!({"ids": [new.0]})).unwrap()["reloaded"], json!([new.0]));
    assert_ne!(s.render_now(new, 16, 16).unwrap().image.data, before);
    // 8-bit, and what it can't do
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let r8 = s.execute("photo.editExternal", &json!({"format": "psd", "bitDepth": 8})).unwrap();
    let d8 = lightcraft_codecs::decode(&std::fs::read(r8["path"].as_str().unwrap()).unwrap(), Default::default()).unwrap();
    assert_eq!(d8.bit_depth, 8);
    assert!(s.execute("photo.editExternal", &json!({"format": "jpeg"})).is_err());
    assert!(s.execute("photo.editExternal", &json!({"bitDepth": 32})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn psb_import_retains_capture_time_and_all_metadata() {
    let dir = temp_dir("import-psb-metadata");
    let path = dir.join("dated.psb");
    let capture = lightcraft_meta::DateTime::parse_exif("2023:05:14 14:40:39");
    let metadata = lightcraft_meta::Metadata {
        capture_time: capture,
        gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }),
        title: Some("PSB original".into()),
        ..Default::default()
    };
    let bytes = synthetic_psb_with_metadata(&metadata);
    assert_eq!(lightcraft_meta::extract(&bytes).capture_time, capture);
    assert_eq!(lightcraft_meta::extract(&bytes).gps, metadata.gps);
    std::fs::write(&path, bytes).unwrap();

    let mut session = Session::new().with_fs();
    let imported = session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    assert_eq!(imported["imported"].as_array().map(Vec::len), Some(1), "{imported}");
    let id = session.catalog.photos().next().unwrap().id;
    assert_eq!(session.catalog.photo(id).unwrap().captured.as_deref(), Some("2023-05-14T14:40:39"));
    let all_metadata = session.execute("photo.allMetadata", &json!({"id": id.0})).unwrap();
    assert!(all_metadata["exif"].as_array().unwrap().iter().any(|row| row["tag"] == json!(0x9003)), "{all_metadata}");
    assert!(all_metadata["xmp"].as_array().unwrap().iter().any(|row| row["name"] == "dc:title" && row["value"] == "PSB original"), "{all_metadata}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reload: a file changed on disk (an external editor saved it) gets its new size / hash, the
/// cached source is dropped and renders change; unchanged files are left alone.
#[test]
fn reload_picks_up_changed_files() {
    let dir = temp_dir("reload");
    let f = dir.join("x.png");
    write_png(&f, 10);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [f.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let before = s.render_now(id, 32, 32).unwrap().image.data;
    let key0 = s.thumb_job(id, 128).unwrap().key;
    assert_eq!(s.execute("photo.reload", &json!({})).unwrap()["reloaded"], json!([]), "unchanged");
    write_png(&f, 200);
    let r = s.execute("photo.reload", &json!({})).unwrap();
    assert_eq!(r["reloaded"], json!([id.0]));
    assert_ne!(s.thumb_job(id, 128).unwrap().key, key0, "the UI sees a new render key");
    assert_ne!(s.render_now(id, 32, 32).unwrap().image.data, before, "renders the new pixels");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reload keeps the preview key of an unchanged sparse import, then adopts a new hash
/// when the same path holds changed bytes with identical size and probe facts.
#[test]
fn reload_preserves_a_header_probed_photo_until_the_file_changes() {
    let dir = temp_dir("reload-unhashed");
    let f = dir.join("x.cr3");
    let mut bytes = crate::files::tests::sparse_cr3_with_preview();
    let write_at = |bytes: &[u8], secs| {
        use std::time::{Duration, UNIX_EPOCH};
        std::fs::write(&f, bytes).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    };
    write_at(&bytes, 1_700_000_000);
    let mut s = Session::new().with_fs();
    let opts = crate::import::ImportOptions { headers_only: true, ..Default::default() };
    let report = crate::import::import_with(&mut s, &[f.to_string_lossy().into_owned()], &opts).unwrap();
    let id = lightcraft_catalog::PhotoId(report.imported[0]);
    let ph = s.catalog.photo(id).unwrap();
    assert!(ph.header_probe_source.is_some() && ph.content_hash.is_none(), "a real sparse import");
    let original_shape = (ph.width, ph.height, ph.file_size);
    let (undo0, key0) = (s.undo.len(), s.thumb_job(id, 128).unwrap().key);
    let reload = json!({"id": id.0});
    assert_eq!(s.execute("photo.reload", &reload).unwrap()["reloaded"], json!([]), "the same file is unchanged");
    assert_eq!(s.undo.len(), undo0, "no Reload Changed Files step");
    assert_eq!(s.thumb_job(id, 128).unwrap().key, key0, "previews keep their key");
    assert!(s.catalog.photo(id).unwrap().content_hash.is_none());

    *bytes.last_mut().unwrap() = 1;
    write_at(&bytes, 1_700_000_004);
    assert_eq!(s.execute("photo.reload", &reload).unwrap()["reloaded"], json!([id.0]));
    let changed = s.catalog.photo(id).unwrap();
    let expected_hash = lightcraft_preview::hash_bytes(&bytes).to_string();
    assert_eq!((changed.width, changed.height, changed.file_size), original_shape);
    assert_eq!(changed.content_hash.as_deref(), Some(expected_hash.as_str()));
    assert_ne!(s.thumb_job(id, 128).unwrap().key, key0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Read Metadata from File probes the whole original, hash included. A header-probed photo whose file is as imported
/// stays without a hash, so its keys (and the smart preview's file name, derived from its content key) stay too.
#[test]
fn read_metadata_keeps_an_unchanged_header_probed_photo_unhashed() {
    let dir = temp_dir("read-unhashed");
    let f = dir.join("x.cr3");
    std::fs::write(&f, crate::files::tests::sparse_cr3_with_preview()).unwrap();
    let mut s = Session::new().with_fs();
    let opts = crate::import::ImportOptions { headers_only: true, ..Default::default() };
    let report = crate::import::import_with(&mut s, &[f.to_string_lossy().into_owned()], &opts).unwrap();
    let id = lightcraft_catalog::PhotoId(report.imported[0]);
    let ph = s.catalog.photo(id).unwrap();
    assert!(ph.header_probe_source.is_some() && ph.content_hash.is_none(), "a real sparse import");
    let (proxy0, packet) = (crate::smart::file_name(ph), s.sidecar_packet_of(ph));
    let key0 = s.thumb_job(id, 128).unwrap().key;
    std::fs::write(crate::sidecar::sidecar_path(&f.to_string_lossy(), crate::sidecar::SidecarNaming::Stem), packet).unwrap();

    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["read"].as_array().map(Vec::len), Some(1), "the sidecar was read: {r}");
    let ph = s.catalog.photo(id).unwrap();
    assert!(ph.content_hash.is_none(), "no hash adopted from the read");
    assert_eq!(crate::smart::file_name(ph), proxy0, "the smart preview keeps its file name");
    assert_eq!(s.thumb_job(id, 128).unwrap().key, key0, "previews keep their key");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn duplicate_copies_the_file_and_the_edits() {
    let dir = temp_dir("dup");
    let f = dir.join("pic.png");
    write_png(&f, 5);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [f.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.8})).unwrap();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let alb = s.execute("album.create", &json!({"name": "Keep", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    let r = s.execute("photo.duplicate", &json!({})).unwrap();
    let dup = lightcraft_catalog::PhotoId(r["ids"][0].as_u64().unwrap());
    let d = s.catalog.photo(dup).unwrap().clone();
    assert_eq!(d.file_name, "pic-copy.png");
    assert!(dir.join("pic-copy.png").exists());
    assert_eq!((d.develop.light.exposure, d.rating), (0.8, 4));
    assert_eq!(s.catalog.album_count(lightcraft_catalog::AlbumId(alb)), 2);
    assert_ne!(dup, orig);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(dup).is_none(), "one undo step");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gps_typed_in_is_saved_to_xmp() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap_or_else(|| s.catalog.photos().next().unwrap().id);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.setMeta", &json!({"gps": "48°51'30\"N 2°17'40\"E"})).unwrap();
    let (la, lo) = s.catalog.photo(id).unwrap().meta.gps.unwrap();
    assert!((la - 48.8583).abs() < 1e-3 && (lo - 2.2944).abs() < 1e-3, "{la} {lo}");
    let x = crate::sidecar::sidecar_packet(s.catalog.photo(id).unwrap(), &s.catalog);
    let back = lightcraft_meta::parse_xmp(&x).unwrap().metadata.gps.unwrap();
    assert!((back.latitude - la).abs() < 1e-5 && (back.longitude - lo).abs() < 1e-5);
    assert!(s.execute("photo.setMeta", &json!({"gps": "north pole-ish"})).is_err());
    s.execute("photo.setMeta", &json!({"gps": null})).unwrap();
    assert!(s.catalog.photo(id).unwrap().meta.gps.is_none());
}

/// Geotagging from the map (`photo.setGps`, `photo.removeGps`) writes the position to the sidecar
/// as EXIF GPS in XMP; removing it, or undoing the geotag, removes it from the sidecar (before,
/// the old position stayed there: GPS was replaced only by a new value). Ported from PR #810.
#[test]
fn map_geotag_writes_gps_to_the_sidecar_and_removing_or_undoing_takes_it_out() {
    let src = temp_dir("geotag");
    let lib = temp_dir("geotag-lib");
    write_png(&src.join("g.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let id = only(&s);
    let sidecar = src.join("g.xmp");
    let gps_in = |p: &Path| std::fs::read_to_string(p).ok().and_then(|x| lightcraft_meta::parse_xmp(&x).ok()).and_then(|m| m.metadata.gps);
    s.execute("photo.setGps", &json!({"ids": [id.0], "lat": -33.8568, "lon": 151.2153})).unwrap();
    let g = gps_in(&sidecar).expect("GPS written to the sidecar");
    assert!((g.latitude + 33.8568).abs() < 1e-5 && (g.longitude - 151.2153).abs() < 1e-5, "{g:?}");
    s.execute("photo.removeGps", &json!({"ids": [id.0]})).unwrap();
    assert!(sidecar.is_file());
    assert!(gps_in(&sidecar).is_none(), "removed from the sidecar");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(gps_in(&sidecar).is_some_and(|g| (g.latitude + 33.8568).abs() < 1e-5), "undo writes it back");
    // undoing the geotag itself takes the position out of the sidecar again
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(id).unwrap().meta.gps.is_none());
    assert!(gps_in(&sidecar).is_none(), "an undone geotag leaves no GPS in the sidecar");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A position cleared with automatic writing off still leaves the sidecar when it is saved after
/// the library was closed and opened again: which photos' GPS is LightCraft's is kept with the
/// library (`prefs.json` `gpsOwned`), not only for the session.
#[test]
fn a_cleared_position_leaves_the_sidecar_after_a_reopen() {
    let src = temp_dir("geotag-reopen");
    let lib = temp_dir("geotag-reopen-lib");
    write_png(&src.join("g.png"), 9);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let sidecar = src.join("g.xmp");
    let gps_in = |p: &Path| std::fs::read_to_string(p).ok().and_then(|x| lightcraft_meta::parse_xmp(&x).ok()).and_then(|m| m.metadata.gps);
    s.execute("photo.setGps", &json!({"ids": [id.0], "lat": 45.0, "lon": 6.0})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    assert!(gps_in(&sidecar).is_some());
    // cleared, not written (automatic writing is off), and the library closed
    s.execute("photo.removeGps", &json!({"ids": [id.0]})).unwrap();
    assert!(gps_in(&sidecar).is_some(), "not written yet");
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.gps_edited.contains(&id), "kept with the library");
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    assert!(gps_in(&sidecar).is_none(), "the cleared position leaves the sidecar");
    drop(s);
    // a damaged entry costs only itself
    let prefs = lib.join("prefs.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&prefs).unwrap()).unwrap();
    v["gpsOwned"] = json!(["x", -1, 1e300, id.0, 987_654_321]);
    std::fs::write(&prefs, serde_json::to_vec(&v).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.gps_edited.iter().copied().collect::<Vec<_>>(), vec![id], "only this library's photos");
    assert!(s.take_library_warnings().is_empty());
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A photo whose position LightCraft never touched keeps another app's sidecar GPS when its
/// sidecar is rewritten; and photo ids are per library, so a geotag in one library doesn't make
/// the same id's photo in the next one claim its sidecar's GPS. Ported from PR #810.
#[test]
fn foreign_sidecar_gps_stays_for_photos_never_geotagged_here() {
    let src_a = temp_dir("geotag-a");
    let src_b = temp_dir("geotag-b");
    let (lib_a, lib_b) = (temp_dir("geotag-lib-a"), temp_dir("geotag-lib-b"));
    write_png(&src_a.join("a.png"), 3);
    write_png(&src_b.join("b.png"), 4);
    let mut s = Session::new().with_fs();
    s.open_library(&lib_a, false).unwrap();
    s.execute("library.import", &json!({"paths": [src_a.to_string_lossy()]})).unwrap();
    let id_a = only(&s);
    s.execute("photo.setGps", &json!({"ids": [id_a.0], "lat": 10.0, "lon": 20.0})).unwrap();
    s.open_library(&lib_b, false).unwrap();
    s.execute("library.import", &json!({"paths": [src_b.to_string_lossy()]})).unwrap();
    let id_b = only(&s);
    assert_eq!(id_a, id_b, "the test needs the same id in both libraries");
    assert!(s.catalog.photo(id_b).unwrap().meta.gps.is_none());
    // another app put a position in the new photo's sidecar
    let foreign = lightcraft_meta::Metadata {
        gps: Some(lightcraft_meta::Gps { latitude: -33.8568, longitude: 151.2153, altitude: None }),
        ..Default::default()
    };
    let sidecar = src_b.join("b.xmp");
    std::fs::write(&sidecar, lightcraft_meta::write_xmp(&foreign, None)).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.rate", &json!({"ids": [id_b.0], "rating": 3})).unwrap();
    let back = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
    assert_eq!(back.metadata.rating, Some(3), "the sidecar was written");
    let g = back.metadata.gps.expect("the other app's GPS stays");
    assert!((g.latitude + 33.8568).abs() < 1e-5, "{g:?}");
    for d in [src_a, src_b, lib_a, lib_b] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// DNG export compression: lossless, zip and none all decode; none is the biggest.
#[test]
fn dng_export_compression_choices() {
    let corpus = std::env::var_os("LIGHTCRAFT_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
        .join("raw/nef-nikon-d5100-uncompressed.nef");
    if !corpus.exists() {
        lightcraft_testkit::skip!(Corpus, "{} absent", corpus.display());
        return;
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [corpus.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let mut sizes = Vec::new();
    for c in ["lossless", "deflate", "uncompressed", "lossy"] {
        let o = crate::export::ExportOptions::from_json(&json!({"format": "dng", "dngCompression": c}));
        let mut out = Vec::new();
        let mut write = |_: &str, b: &[u8]| {
            out = b.to_vec();
            Ok(())
        };
        crate::export::export_batch(
            &mut s,
            &[id],
            &o,
            &crate::export::Destination { dir: "x".into(), exact: None },
            &mut write,
            crate::export::Disk::with_exists(&|_| false),
        )
        .unwrap();
        let raw = lightcraft_raw::decode(&out).unwrap_or_else(|e| panic!("{c}: {e}"));
        assert!(raw.width > 1000, "{c}");
        sizes.push((c, out.len()));
    }
    assert!(sizes[2].1 > sizes[0].1 && sizes[2].1 > sizes[1].1, "uncompressed is the biggest: {sizes:?}");
    assert!(sizes[3].1 < sizes[0].1 / 2, "lossy is much smaller than lossless: {sizes:?}");
}

/// Issue #1745: the DNG of a raw without colour matrices of its own (a Nikon Z 9 NEF) had no `ColorMatrix1`, and
/// other raw converters refused it. Export as DNG and Convert / Copy as DNG now write the colour the raw opens with:
/// the measured matrices of a camera that has them (Z f), the neutral fallback of one that doesn't (Z 9, whose
/// look is fitted to its JPEG when there is one).
#[test]
fn dngs_of_raws_without_colour_matrices_carry_the_colour_they_open_with() {
    use lightcraft_raw::color::{as_shot_white_xy, camera_transform, has_matrix};
    let dir = temp_dir("dng-colour");
    let samples = [[0.2, 0.3, 0.1], [0.05, 0.02, 0.4], [0.6, 0.6, 0.6], [0.01, 0.5, 0.03]];
    let render = |t: &lightcraft_raw::color::CameraTransform, c: [f64; 3]| {
        t.matrix.apply(std::array::from_fn(|i| c[i] * t.wb[i] as f64)).map(|v| v * t.baseline_exposure.exp2())
    };
    for (model, measured) in [("NIKON Z f", true), ("NIKON Z 9", false)] {
        let metadata = lightcraft_meta::Metadata { make: Some("NIKON CORPORATION".into()), model: Some(model.into()), ..Default::default() };
        let mut raw = lightcraft_raw::decode(&synthetic_dng_with(None, metadata)).unwrap();
        // a vendor raw's colour: a white balance, no matrices
        raw.color = lightcraft_raw::ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), ..Default::default() };
        let bytes = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
        let path = dir.join(format!("{model}.dng"));
        std::fs::write(&path, &bytes).unwrap();
        let mut opened = lightcraft_raw::decode(&bytes).unwrap();
        assert!(!has_matrix(&opened.color));
        let (_, want, look) = crate::camera_preview::starting_colour(&mut opened, &bytes, None, None);
        assert_eq!((want.matrix_is_fallback, look.is_none()), (!measured, true), "{model}");

        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let o = crate::export::ExportOptions::from_json(&json!({"format": "dng"}));
        let mut exported = Vec::new();
        let mut write = |_: &str, b: &[u8]| {
            exported = b.to_vec();
            Ok(())
        };
        crate::export::export_batch(
            &mut s,
            &[id],
            &o,
            &crate::export::Destination { dir: "x".into(), exact: None },
            &mut write,
            crate::export::Disk::with_exists(&|_| false),
        )
        .unwrap();
        let (converted, _, _) = crate::cmd::convert::write_dng_with(None, &path.to_string_lossy(), None, false).unwrap();
        for (how, dng) in [("export", exported), ("convert", std::fs::read(&converted).unwrap())] {
            let back = lightcraft_raw::decode(&dng).unwrap();
            assert!(back.color.color_matrix[0].is_some() && back.color.illuminant[0] != 0, "{model} {how}: {:?}", back.color);
            let got = camera_transform(&back, as_shot_white_xy(&back));
            for c in samples {
                let (a, b) = (render(&want, c), render(&got, c));
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3), "{model} {how} {c:?}: {a:?} vs {b:?}");
            }
        }
        std::fs::remove_file(&converted).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

pub(crate) fn write_jpeg(path: &Path, capture: Option<&str>) {
    let (w, h) = (32usize, 24usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 7) as u8, (i / w * 9) as u8, 90, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let exif = capture.map(|c| {
        lightcraft_meta::write_exif(&lightcraft_meta::Metadata { capture_time: lightcraft_meta::DateTime::parse_iso(c), ..Default::default() })
    });
    let meta = lightcraft_codecs::EncodeMeta { exif: exif.as_deref(), ..Default::default() };
    let bytes = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap();
    std::fs::write(path, bytes).unwrap();
}

const DATED_SIDECAR: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
    <rdf:Description rdf:about=""
      xmlns:exif="http://ns.adobe.com/exif/1.0/"
      exif:DateTimeOriginal="2026-01-14T05:58:48" />
  </rdf:RDF>
</x:xmpmeta>"#;

#[test]
fn sidecar_capture_time_fills_in_when_the_file_has_none() {
    let src = temp_dir("sidecar-date");
    write_jpeg(&src.join("sample.jpg"), None);
    std::fs::write(src.join("sample.jpg.xmp"), DATED_SIDECAR).unwrap();
    // the embedded capture time wins over the sidecar's
    write_jpeg(&src.join("dated.jpg"), Some("2020-05-06T07:08:09"));
    std::fs::write(src.join("dated.jpg.xmp"), DATED_SIDECAR).unwrap();
    let lib = temp_dir("sidecar-date-lib");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // copy: the sidecar's date also files the copy
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy"})).unwrap();
    assert_eq!(r["sidecars"], 2, "{r}");
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().clone();
    let sample = by_name(&s, "sample.jpg");
    assert_eq!(sample.captured.as_deref(), Some("2026-01-14T05:58:48"));
    let lightcraft_catalog::Source::File { path } = &sample.source else { panic!("not a file") };
    assert!(Path::new(path).starts_with(lib.join("Originals").join("2026").join("2026-01-14")), "{path}");
    assert_eq!(by_name(&s, "dated.jpg").captured.as_deref(), Some("2020-05-06T07:08:09"));

    // Read Metadata from File fills in a missing capture time too
    let id = sample.id;
    s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: None }).unwrap();
    std::fs::copy(src.join("sample.jpg.xmp"), format!("{path}.xmp")).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), Some("2026-01-14T05:58:48"));
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Copyright status, rights usage terms and copyright info URL: edited with `photo.setMeta` (one
/// undo step), copied / pasted, kept in metadata presets, written to the sidecar as XMP Rights
/// Management fields and read back on a fresh import.
#[test]
fn copyright_status_usage_terms_and_url_round_trip() {
    use lightcraft_catalog::CopyrightStatus;
    let src = temp_dir("rights-src");
    let lib = temp_dir("rights-lib");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (a, b) = (id(&s, "a.png"), id(&s, "b.png"));
    let meta = |s: &Session, id: PhotoId| s.catalog.photo(id).unwrap().meta.clone();
    assert_eq!(meta(&s, a).copyright_status, CopyrightStatus::Unknown);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute(
        "photo.setMeta",
        &json!({"copyright": "© 2026 A. Person", "copyrightStatus": "copyrighted", "usageTerms": "Editorial use only", "copyrightUrl": "https://example.com/rights"}),
    )
    .unwrap();
    let m = meta(&s, a);
    assert_eq!(
        (m.copyright_status, m.usage_terms.as_str(), m.copyright_url.as_str()),
        (CopyrightStatus::Copyrighted, "Editorial use only", "https://example.com/rights")
    );
    assert!(s.execute("photo.setMeta", &json!({"copyrightStatus": "maybe"})).is_err());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(meta(&s, a).copyright_status, CopyrightStatus::Unknown, "one undo step");
    s.execute("edit.redo", &json!({})).unwrap();
    // copy → paste onto b
    let clip = s.execute("photo.copyMetadata", &json!({})).unwrap();
    assert_eq!(clip["copyrightStatus"], "copyrighted");
    s.execute("photo.pasteMetadata", &json!({"ids": [b.0], "fields": ["copyrightStatus", "usageTerms"]})).unwrap();
    let mb = meta(&s, b);
    assert_eq!((mb.copyright_status, mb.usage_terms.as_str(), mb.copyright_url.as_str()), (CopyrightStatus::Copyrighted, "Editorial use only", ""));
    // a metadata preset from the active photo carries the copyright fields; applying it sets them
    s.execute("metadata.savePreset", &json!({"name": "Rights"})).unwrap();
    let presets = s.execute("metadata.presets", &json!({})).unwrap();
    assert_eq!(presets[0]["fields"]["copyrightStatus"], "copyrighted", "{presets}");
    assert_eq!(presets[0]["fields"]["copyrightUrl"], "https://example.com/rights");
    s.execute("photo.setMeta", &json!({"ids": [b.0], "copyrightStatus": "publicDomain", "usageTerms": ""})).unwrap();
    s.execute("metadata.applyPreset", &json!({"name": "Rights", "ids": [b.0]})).unwrap();
    let mb = meta(&s, b);
    assert_eq!((mb.copyright_status, mb.copyright_url.as_str()), (CopyrightStatus::Copyrighted, "https://example.com/rights"));
    assert!(s.execute("metadata.savePreset", &json!({"name": "Bad", "fields": {"copyrightStatus": "sort of"}})).is_err());
    // b becomes public domain; smart-album rule on the status
    s.execute("photo.setMeta", &json!({"ids": [b.0], "copyrightStatus": "public domain"})).unwrap();
    let r = s
        .execute(
            "album.createSmart",
            &json!({"name": "PD", "rules": {"ruleSet": {"rules": [{"field": "copyrightStatus", "op": "is", "value": "publicDomain"}]}}}),
        )
        .unwrap();
    assert_eq!(r["count"], 1, "{r}");
    // sidecars: XMP Rights Management fields, read back by a fresh library
    s.execute("photo.saveMetadataToFile", &json!({"ids": [a.0, b.0]})).unwrap();
    let xmp = std::fs::read_to_string(src.join("a.xmp")).unwrap();
    assert!(xmp.contains("<xmpRights:Marked>True</xmpRights:Marked>"), "{xmp}");
    assert!(xmp.contains("<xmpRights:WebStatement>https://example.com/rights</xmpRights:WebStatement>"), "{xmp}");
    assert!(std::fs::read_to_string(src.join("b.xmp")).unwrap().contains("<xmpRights:Marked>False</xmpRights:Marked>"));
    let expect_a = meta(&s, a);
    drop(s);
    std::fs::remove_dir_all(&lib).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let ma = meta(&s, id(&s, "a.png"));
    assert_eq!(
        (ma.copyright.as_str(), ma.copyright_status, ma.usage_terms.as_str(), ma.copyright_url.as_str()),
        (expect_a.copyright.as_str(), CopyrightStatus::Copyrighted, "Editorial use only", "https://example.com/rights")
    );
    assert_eq!(meta(&s, id(&s, "b.png")).copyright_status, CopyrightStatus::PublicDomain);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A sidecar another raw developer wrote: develop settings in attributes and elements, a
/// structured edit history, an unknown namespace.
const OTHER_APP_SIDECAR: &str = r#"<?xpacket begin="﻿" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Other Toolkit">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:xmpMM="http://ns.adobe.com/xap/1.0/mm/"
    xmlns:stEvt="http://ns.adobe.com/xap/1.0/sType/ResourceEvent#"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmlns:other="http://example.com/other/1.0/"
    xmp:Rating="2"
    crs:Version="99.0"
    crs:Exposure2012="+0.65"
    crs:HasSettings="True"
    other:Secret="keep me">
   <xmpMM:History>
    <rdf:Seq>
     <rdf:li stEvt:action="derived" stEvt:parameters="converted from image/x-raw to image/png"/>
    </rdf:Seq>
   </xmpMM:History>
   <crs:ToneCurvePV2012>
    <rdf:Seq>
     <rdf:li>0, 0</rdf:li>
     <rdf:li>128, 140</rdf:li>
     <rdf:li>255, 255</rdf:li>
    </rdf:Seq>
   </crs:ToneCurvePV2012>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

/// A foreign namespace may use a familiar prefix without becoming LightCraft-owned metadata.
#[test]
fn saving_preserves_foreign_namespace_prefix_collisions() {
    let src = temp_dir("namespace-src");
    let lib = temp_dir("namespace-lib");
    write_png(&src.join("shot.png"), 1);
    let foreign = r#"<rdf:Description xmlns:lc="https://example.org/vendor/" xmlns:xmp="https://example.org/vendor/"
        lc:Secret="keep-me" xmp:Rating="2"><lc:Other>also keep</lc:Other></rdf:Description>"#;
    let packet = format!(r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">{foreign}</rdf:RDF>"#);
    let path = src.join("shot.xmp");
    std::fs::write(&path, packet).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("shot.png")]})).unwrap();
    let id = only(&s);
    assert_eq!(s.catalog.photo(id).unwrap().rating, 0, "a foreign rating must not become catalog metadata");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    for _ in 0..2 {
        let result = s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
        assert_eq!(result["failed"], json!([]), "{result}");
        assert_eq!(result["backups"], json!([]), "a valid packet must merge: {result}");
        assert_eq!(result["merged"], json!([path.to_string_lossy()]), "{result}");
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains(foreign), "lost foreign bytes: {saved}");
        assert_eq!(lightcraft_meta::parse_xmp(&saved).unwrap().metadata.rating, Some(5));
    }
    drop(s);
    std::fs::remove_dir_all(src).unwrap();
    std::fs::remove_dir_all(lib).unwrap();
}

/// Issue #92: saving merges into another app's sidecar instead of replacing it.
#[test]
fn saving_merges_into_another_apps_sidecar() {
    let src = temp_dir("merge");
    let lib = temp_dir("merge-lib");
    write_png(&src.join("shot.png"), 1);
    std::fs::write(src.join("shot.xmp"), OTHER_APP_SIDECAR).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("shot.png").to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    s.execute("photo.setMeta", &json!({"title": "Harbour", "keywords": ["boats"]})).unwrap();
    s.execute("develop.set", &json!({"control": "effects.clarity", "value": 30})).unwrap();
    let r = s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    assert_eq!(r["merged"][0], src.join("shot.xmp").to_string_lossy().as_ref(), "{r}");
    let out = std::fs::read_to_string(src.join("shot.xmp")).unwrap();
    // the other app's data, byte for byte
    for part in [
        "crs:Exposure2012=\"+0.65\"",
        "other:Secret=\"keep me\"",
        "   <xmpMM:History>\n    <rdf:Seq>\n     <rdf:li stEvt:action=\"derived\" stEvt:parameters=\"converted from image/x-raw to image/png\"/>\n    </rdf:Seq>\n   </xmpMM:History>",
        "   <crs:ToneCurvePV2012>\n    <rdf:Seq>\n     <rdf:li>0, 0</rdf:li>\n     <rdf:li>128, 140</rdf:li>",
    ] {
        assert!(out.contains(part), "lost {part:?}:\n{out}");
    }
    let d = lightcraft_meta::parse_xmp(&out).unwrap();
    assert_eq!(d.metadata.rating, Some(5), "ours replaces theirs");
    assert_eq!(d.metadata.title.as_deref(), Some("Harbour"));
    assert_eq!(d.properties.get("crs:Version"), Some(&vec!["99.0".to_string()]));
    let saved = s.catalog.photo(id).unwrap().develop.clone();
    // reading it back restores our settings (lc:settings wins over crs:)
    s.execute("develop.set", &json!({"control": "effects.clarity", "value": 0})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().develop, saved);
    // saving again keeps one LightCraft description and the other app's data
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    let again = std::fs::read_to_string(src.join("shot.xmp")).unwrap();
    assert_eq!(again.matches("<rdf:Description").count(), 2, "{again}");
    assert!(again.contains("other:Secret=\"keep me\"") && again.contains("crs:Exposure2012=\"+0.65\""));
    assert_eq!(lightcraft_meta::parse_xmp(&again).unwrap().metadata.rating, Some(3));

    // a sidecar that isn't XMP is kept as a backup before it is replaced
    std::fs::write(src.join("shot.xmp"), b"<not xmp").unwrap();
    let r = s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    let backup = r["backups"][0]["backup"].as_str().unwrap().to_string();
    assert!(backup.contains("shot.xmp.bak-"), "{r}");
    assert_eq!(std::fs::read(&backup).unwrap(), b"<not xmp");
    assert_eq!(lightcraft_meta::parse_xmp(&std::fs::read_to_string(src.join("shot.xmp")).unwrap()).unwrap().metadata.rating, Some(3));
    // … and another one never overwrites the first backup
    std::fs::write(src.join("shot.xmp"), b"<still not xmp").unwrap();
    let r = s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    let second = r["backups"][0]["backup"].as_str().unwrap().to_string();
    assert_ne!(second, backup);
    assert_eq!(std::fs::read(&backup).unwrap(), b"<not xmp");
    assert_eq!(std::fs::read(&second).unwrap(), b"<still not xmp");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #92: two catalogued files with one stem (`IMG_1.jpg` + `IMG_1.png`) don't share a
/// Stem-named sidecar: the first by name keeps `IMG_1.xmp`, the other writes and reads
/// `IMG_1.png.xmp`.
#[test]
fn files_sharing_a_stem_get_their_own_sidecars() {
    let src = temp_dir("stem");
    let lib = temp_dir("stem-lib");
    write_png(&src.join("IMG_1.png"), 1);
    let img = lightcraft_raster::Rgba8::from_fn(40, 24, |x, y| [(x * 6) as u8, (y * 9) as u8, 7, 255]);
    let jpg =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Jpeg, ..Default::default() }).unwrap();
    std::fs::write(src.join("IMG_1.jpg"), jpg).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (j, p) = (id(&s, "IMG_1.jpg"), id(&s, "IMG_1.png"));
    assert_eq!(s.sidecar_naming(j), crate::sidecar::SidecarNaming::Stem);
    assert_eq!(s.sidecar_naming(p), crate::sidecar::SidecarNaming::Full);
    s.execute("photo.rate", &json!({"ids": [j.0], "rating": 2})).unwrap();
    s.execute("photo.rate", &json!({"ids": [p.0], "rating": 5})).unwrap();
    let r = s.execute("photo.saveMetadataToFile", &json!({"ids": [j.0, p.0]})).unwrap();
    assert_eq!(r["written"].as_array().unwrap().len(), 2, "{r}");
    let rating = |f: &str| lightcraft_meta::parse_xmp(&std::fs::read_to_string(src.join(f)).unwrap()).unwrap().metadata.rating;
    assert_eq!(rating("IMG_1.xmp"), Some(2));
    assert_eq!(rating("IMG_1.png.xmp"), Some(5));
    // each reads its own back
    s.execute("photo.rate", &json!({"ids": [j.0, p.0], "rating": 0})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({"ids": [j.0, p.0]})).unwrap();
    assert_eq!((s.catalog.photo(j).unwrap().rating, s.catalog.photo(p).unwrap().rating), (2, 5));
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A file that shares its stem with another catalogued file never reads the stem sidecar the
/// other one owns, whichever naming the library uses (issue #1523).
#[test]
fn a_non_owner_does_not_read_its_siblings_stem_sidecar() {
    let src = temp_dir("stem-read");
    let lib = temp_dir("stem-read-lib");
    write_png(&src.join("IMG_1.png"), 1);
    let img = lightcraft_raster::Rgba8::from_fn(40, 24, |x, y| [(x * 6) as u8, (y * 9) as u8, 7, 255]);
    let jpg =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Jpeg, ..Default::default() }).unwrap();
    std::fs::write(src.join("IMG_1.jpg"), jpg).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (j, p) = (id(&s, "IMG_1.jpg"), id(&s, "IMG_1.png"));
    s.execute("photo.rate", &json!({"ids": [j.0], "rating": 2})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({"ids": [j.0]})).unwrap();
    assert!(src.join("IMG_1.xmp").is_file());
    assert!(!src.join("IMG_1.png.xmp").exists());
    for naming in [crate::sidecar::SidecarNaming::Stem, crate::sidecar::SidecarNaming::Full] {
        s.xmp.naming = naming;
        // the owner reads its packet; the other file has none of its own
        assert!(s.read_sidecar_op(j).unwrap().is_some(), "{naming:?}");
        assert!(s.read_sidecar_op(p).unwrap().is_none(), "{naming:?}");
        let (jpg_file, png_file) = (src.join("IMG_1.jpg"), src.join("IMG_1.png"));
        assert_eq!(s.sidecar_lookup(j).find(&jpg_file.to_string_lossy()), Some(src.join("IMG_1.xmp")), "{naming:?}");
        assert_eq!(s.sidecar_lookup(p).find(&png_file.to_string_lossy()), None, "{naming:?}");
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Lossy DNG export: demosaiced JPEG tiles at the resize long edge, smaller than lossless, colour tags kept.
#[test]
fn lossy_dng_export_scales_and_shrinks() {
    let src = temp_dir("lossydng");
    std::fs::write(src.join("synth.dng"), synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let mut export = |p: serde_json::Value| {
        let o = crate::export::ExportOptions::from_json(&p);
        let result = crate::export::export_photo(&mut s, id, &o, 1).unwrap();
        let written = lightcraft_raw::decode(&result.bytes).unwrap();
        assert_eq!((result.width, result.height), (written.width, written.height));
        result.bytes
    };
    let lossless = export(json!({"format": "dng"}));
    let original = lightcraft_raw::decode(&lossless).unwrap();
    let long_edge = original.width.max(original.height) / 2;
    let lossy = export(json!({"format": "dng", "dngCompression": "lossy", "quality": 80, "longEdge": long_edge}));
    let raw = lightcraft_raw::decode(&lossy).unwrap();
    assert_eq!((raw.cpp, raw.cfa.is_none()), (3, true));
    assert_eq!(raw.width.max(raw.height), long_edge);
    assert_eq!(raw.width * original.height, raw.height * original.width);
    assert_eq!(raw.color.as_shot_neutral, Some([0.5, 1.0, 0.7]));
    assert!(lossy.len() < lossless.len(), "{} vs {}", lossy.len(), lossless.len());
    let _ = std::fs::remove_dir_all(&src);
}

/// An automatic sidecar write that fails (here the folder is read-only, as a network share that dropped out or went
/// read-only) waits instead of being forgotten, and `library.retrySidecars` writes it once the folder takes writes
/// again.
#[cfg(unix)]
#[test]
fn a_failed_auto_write_waits_and_is_written_on_retry() {
    use std::os::unix::fs::PermissionsExt;
    let src = temp_dir("auto-retry");
    write_png(&src.join("a.png"), 4);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o555)).unwrap();
    // (root writes anyway: nothing to test there)
    if std::fs::write(src.join(".probe"), b"x").is_ok() {
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let sidecar = src.join("a.xmp");
    assert!(!sidecar.exists());
    assert_eq!(s.unsaved_sidecars(), 1, "the failed write waits");
    let r = s.execute("library.retrySidecars", &json!({})).unwrap();
    assert_eq!(r, json!({"written": 0, "waiting": 1}), "still read-only");
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();
    let r = s.execute("library.retrySidecars", &json!({})).unwrap();
    assert_eq!(r, json!({"written": 1, "waiting": 0}));
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("<xmp:Rating>4</xmp:Rating>"));
    // a later edit that writes fine leaves nothing waiting; turning auto-write off drops what still waits
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o555)).unwrap();
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    assert_eq!(s.unsaved_sidecars(), 1);
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("library.retrySidecars", &json!({})).unwrap();
    assert_eq!(s.unsaved_sidecars(), 0);
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = std::fs::remove_dir_all(&src);
}

/// Edit Capture Time, Save and Read Metadata and Reload from Disk act on the photos a call names when nothing is
/// selected, as the other photo commands do since #4732 (#4712).
#[test]
fn file_commands_act_on_named_photos_without_a_selection() {
    let src = temp_dir("named-without-selection");
    let file = src.join("photo.png");
    write_png(&file, 3);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.selection = Default::default();
    assert!(s.selected().is_empty(), "nothing is selected");
    let ids = json!([id.0]);

    let before = s.catalog.photo(id).unwrap().captured.clone();
    let r = s.execute("photo.setCaptureTime", &json!({"ids": ids, "time": "2026-05-04T03:02:01"})).unwrap();
    let after = s.catalog.photo(id).unwrap().captured.clone();
    assert!(after != before && after.as_deref().is_some_and(|t| t.starts_with("2026-05-04T03:02:01")), "{r}");
    // (a photo named twice is changed and counted once)
    let r = s.execute("photo.setCaptureTime", &json!({"ids": [id.0, id.0], "time": "2026-05-05T03:02:01"})).unwrap();
    assert_eq!((r["changed"].clone(), r["captured"].as_array().map(Vec::len)), (json!(1), Some(1)), "{r}");
    let r = s.execute("photo.saveMetadataToFile", &json!({"ids": ids})).unwrap();
    assert_eq!(r["written"], json!([src.join("photo.xmp").to_string_lossy()]), "{r}");
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": ids})).unwrap();
    assert_eq!(r["read"][0]["id"], json!(id.0), "{r}");
    // (Reload from Disk re-reads a file that changed)
    write_png(&file, 4);
    let r = s.execute("photo.reload", &json!({"ids": ids})).unwrap();
    assert_eq!(r["reloaded"], json!([id.0]), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn copy_as_dng_rejects_a_different_raw_supplied_to_the_encoder() {
    let dir = super::TestDir::new("copy-encoder-changed");
    let card = dir.join("original.orf");
    let dest = dir.join("copies");
    std::fs::write(&card, crate::files::tests::sensor_orf()).unwrap();
    let mut s = Session::new().with_fs();
    let copy = dest.join("original.orf");
    let displaced = dir.join("displaced.orf");
    let replacement = synthetic_dng_with(None, Default::default());
    let other = replacement.clone();
    s.media.file_bytes = Some(std::sync::Arc::new(move |path| {
        assert_eq!(Path::new(path), copy);
        std::fs::rename(path, &displaced).unwrap();
        std::fs::write(path, &other).unwrap();
        Ok(other.clone())
    }));
    let p = json!({"paths":[card], "mode":"copy", "destination":dest, "organize":"flat", "dng":true});
    let result = s.execute("library.import", &p).unwrap();
    assert!(s.catalog.is_empty(), "{result}");
    assert_eq!(result["failed"].as_array().unwrap().len(), 1, "{result}");
    assert!(!dest.join("original.dng").exists());
    assert_eq!(std::fs::read(dest.join("original.orf")).unwrap(), replacement);
}

/// A position put on the map is written to the sidecar, and a fresh import of the folder (another
/// library, the same one after a restart) reads it back: before, the sidecar's GPS was written but
/// never read, so the photo came back without a position.
#[test]
fn a_geotag_written_to_the_sidecar_comes_back_on_reimport() {
    let src = temp_dir("geotag-reimport");
    write_png(&src.join("g.png"), 8);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let id = only(&s);
    s.execute("photo.setGps", &json!({"ids": [id.0], "lat": 60.2305, "lon": 24.8811})).unwrap();
    assert!(src.join("g.xmp").is_file());
    drop(s);

    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let (lat, lon) = s.catalog.photo(only(&s)).unwrap().meta.gps.expect("the position comes back from the sidecar");
    assert!((lat - 60.2305).abs() < 1e-4 && (lon - 24.8811).abs() < 1e-4, "{lat} {lon}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Film stock, film camera and film lens: set on several selected photos in one undo step, copied and pasted,
/// and kept apart from the Exif camera and lens, which still name the device that made the file.
#[test]
fn film_fields_are_set_on_several_photos_and_copied() {
    let src = temp_dir("film-cmds");
    let lib = temp_dir("film-cmds-lib");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    let film = |s: &Session, id: PhotoId| {
        let m = &s.catalog.photo(id).unwrap().meta;
        (m.film_stock.clone(), m.film_camera.clone(), m.film_lens.clone())
    };
    let camera_before = s.catalog.photo(ids[0]).unwrap().meta.camera.clone();
    s.execute("library.select", &json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>()})).unwrap();
    s.execute("photo.setMeta", &json!({"filmStock": "Portra 400", "filmCamera": "Pentax K1000", "filmLens": "SMC 50mm f/2"})).unwrap();
    for id in &ids {
        assert_eq!(film(&s, *id), ("Portra 400".into(), "Pentax K1000".into(), "SMC 50mm f/2".into()));
    }
    assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.camera, camera_before, "the Exif camera is not the film camera");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(ids.iter().all(|id| film(&s, *id) == Default::default()), "one undo step for every photo");
    s.execute("edit.redo", &json!({})).unwrap();

    s.execute("photo.setMeta", &json!({"ids": [ids[1].0], "filmStock": "", "filmLens": ""})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    let clip = s.execute("photo.copyMetadata", &json!({})).unwrap();
    assert_eq!(clip["filmStock"], "Portra 400");
    s.execute("photo.pasteMetadata", &json!({"ids": [ids[1].0], "fields": ["filmStock"]})).unwrap();
    assert_eq!(film(&s, ids[1]), ("Portra 400".into(), "Pentax K1000".into(), String::new()), "only the field asked for is pasted");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// The film fields go to the sidecar as `lc:` properties, come back on a fresh import, and clearing one removes it
/// from the file while another application's properties stay.
#[test]
fn film_fields_round_trip_through_the_sidecar() {
    let src = temp_dir("film-sidecar");
    let lib = temp_dir("film-sidecar-lib");
    write_png(&src.join("a.png"), 1);
    std::fs::write(src.join("a.xmp"), OTHER_APP_SIDECAR).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("photo.setMeta", &json!({"ids": [id.0], "filmStock": "Portra 400", "filmCamera": "Pentax K1000", "filmLens": "SMC 50mm f/2"})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    let text = std::fs::read_to_string(src.join("a.xmp")).unwrap();
    assert!(text.contains("<lc:filmStock>Portra 400</lc:filmStock>") && text.contains("other:Secret"), "{text}");

    drop(s);
    std::fs::remove_dir_all(&lib).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let m = s.catalog.photo(id).unwrap().meta.clone();
    assert_eq!((m.film_stock.as_str(), m.film_camera.as_str(), m.film_lens.as_str()), ("Portra 400", "Pentax K1000", "SMC 50mm f/2"));

    s.execute("photo.setMeta", &json!({"ids": [id.0], "filmStock": ""})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    let text = std::fs::read_to_string(src.join("a.xmp")).unwrap();
    assert!(!text.contains("filmStock") && text.contains("lc:filmCamera") && text.contains("other:Secret"), "{text}");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_country_code_edit_alone_writes_no_sidecar_but_other_text_does() {
    let src = temp_dir("code-only");
    let lib = temp_dir("code-only-library");
    write_png(&src.join("a.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src]})).unwrap();
    let id = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id.0;
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [id], "countryCode": "FR"})).unwrap();
    assert_eq!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().meta.country_code, "FR");
    assert!(!src.join("a.xmp").exists(), "a code only the library holds makes no sidecar");
    s.execute("photo.setMeta", &json!({"ids": [id], "city": "Paris", "countryCode": "DE"})).unwrap();
    assert!(src.join("a.xmp").exists(), "other text still reaches the sidecar");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_country_code_alone_is_left_out_of_the_sidecar_write_per_photo_and_on_undo_and_redo() {
    let src = temp_dir("code-per-photo");
    let lib = temp_dir("code-per-photo-library");
    write_png(&src.join("a.png"), 3);
    write_png(&src.join("b.png"), 4);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src]})).unwrap();
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id.0;
    let (a, b) = (id(&s, "a.png"), id(&s, "b.png"));
    s.execute("photo.setMeta", &json!({"ids": [a], "city": "Paris"})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let _ = std::fs::remove_file(src.join("a.xmp"));
    let _ = std::fs::remove_file(src.join("b.xmp"));
    // a already has the city, b has not: only b's text changes, so only b gets a sidecar
    s.execute("photo.setMeta", &json!({"ids": [a, b], "city": "Paris", "countryCode": "FR"})).unwrap();
    assert!(!src.join("a.xmp").exists() && src.join("b.xmp").exists(), "the sidecar of the photo changed in its code alone is left out");
    // undo and redo of a code alone write none either
    let _ = std::fs::remove_file(src.join("a.xmp"));
    s.execute("photo.setMeta", &json!({"ids": [a], "countryCode": "DE"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!src.join("a.xmp").exists(), "undo and redo of a country code alone write no sidecar");
    // the same code again changes nothing a file holds
    let _ = std::fs::remove_file(src.join("a.xmp"));
    s.execute("photo.setMeta", &json!({"ids": [a], "countryCode": "DE"})).unwrap();
    assert!(!src.join("a.xmp").exists(), "a repeated code alone writes no sidecar");
    // a position cleared on purpose is still written, undone and redone too
    s.execute("photo.setMeta", &json!({"ids": [a], "gps": null, "countryCode": "IT"})).unwrap();
    assert!(src.join("a.xmp").exists(), "an explicit position change keeps its sidecar write");
    for step in ["edit.undo", "edit.redo"] {
        std::fs::remove_file(src.join("a.xmp")).unwrap();
        s.execute(step, &json!({})).unwrap();
        assert!(src.join("a.xmp").exists(), "{step} of an explicit position change");
    }
    // a code alone on that photo, whose position is LightCraft's now, writes none, undone and redone neither
    std::fs::remove_file(src.join("a.xmp")).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [a], "countryCode": "ES"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(!src.join("a.xmp").exists(), "a code alone on a photo with its own position");
    // a code alone, the library saved, then other text, all in one command: the text still reaches the sidecar
    s.execute_fn("test.saveBetween", |s| {
        s.execute("photo.setMeta", &json!({"ids": [a], "countryCode": "PT"}))?;
        s.execute("library.compact", &json!({}))?;
        s.execute("photo.setMeta", &json!({"ids": [a], "title": "Later"}))
    })
    .unwrap();
    assert!(std::fs::read_to_string(src.join("a.xmp")).is_ok_and(|x| x.contains("Later")), "an edit after a save inside the command");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_later_country_code_request_does_not_suppress_an_earlier_write_in_the_same_command() {
    let src = temp_dir("code-after-title");
    let lib = temp_dir("code-after-title-library");
    write_png(&src.join("a.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src]})).unwrap();
    let id = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id.0;
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let _ = std::fs::remove_file(src.join("a.xmp"));
    s.execute("photo.setMeta", &json!({"ids": [id], "title": "New"})).unwrap();
    let _ = std::fs::remove_file(src.join("a.xmp"));
    // one command that edits the title and then sets a code alone (a macro or an automation batch)
    s.depth += 1;
    let log_start = s.pending_log.len();
    s.execute("photo.setMeta", &json!({"ids": [id], "title": "Newer"})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [id], "countryCode": "FR"})).unwrap();
    s.depth -= 1;
    s.auto_write_sidecars_since(log_start);
    assert!(src.join("a.xmp").exists(), "the title edit in the same command still reaches the sidecar");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A drag holds back the sidecar write of a rating committed while it runs. A later command that only sets the country
/// code and cancels the drag must still write it, and a code change that failed must not hide another edit.
#[test]
fn a_country_code_request_does_not_drop_a_sidecar_write_owed_from_before() {
    let src = temp_dir("code-cancel-drag");
    let lib = temp_dir("code-cancel-drag-library");
    write_png(&src.join("a.png"), 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src]})).unwrap();
    let id = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let _ = std::fs::remove_file(src.join("a.xmp"));
    s.begin_interaction("Exposure").unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 4})).unwrap();
    assert!(!src.join("a.xmp").exists() && s.interaction.as_ref().unwrap().deferred_sidecar, "the drag holds the write back");
    s.execute_fn("test.codeAndCancel", |s| {
        s.execute("photo.setMeta", &json!({"ids": [id.0], "countryCode": "FR"}))?;
        s.cancel_interaction()?;
        Ok(json!(null))
    })
    .unwrap();
    let xmp = std::fs::read_to_string(src.join("a.xmp")).expect("the rating's sidecar is written when the drag is cancelled");
    assert!(xmp.contains("Rating"), "{xmp}");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A virtual copy has its master's file, so a read put the master's sidecar over the copy's own settings and
/// listed it as read. It is refused as a save refuses it, and the masters selected with it are still read.
#[test]
fn reading_metadata_refuses_a_virtual_copy_and_still_reads_its_master() {
    let src = temp_dir("read-virtual-copy");
    write_png(&src.join("lone.png"), 7);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let master = only(&s);
    s.execute("photo.rate", &json!({"ids": [master.0], "rating": 3})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({"ids": [master.0]})).unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [master.0]})).unwrap()["ids"][0].as_u64().unwrap());
    // both now differ from the file
    s.execute("photo.rate", &json!({"ids": [copy.0], "rating": 5})).unwrap();
    s.execute("photo.rate", &json!({"ids": [master.0], "rating": 1})).unwrap();

    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [master.0, copy.0]})).unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap().rating, 5, "the copy keeps its own rating: {r}");
    assert_eq!(s.catalog.photo(master).unwrap().rating, 3, "the master is read: {r}");
    let ids = |key: &str| -> Vec<u64> { r[key].as_array().unwrap().iter().filter_map(|e| e["id"].as_u64()).collect() };
    assert_eq!((ids("read"), ids("failed")), (vec![master.0], vec![copy.0]), "{r}");
    // the reason a save gives for the same photo
    let saved = s.execute("photo.saveMetadataToFile", &json!({"ids": [copy.0]})).unwrap();
    assert_eq!(r["failed"][0]["error"], saved["failed"][0]["error"], "{r} / {saved}");
    assert!(r["failed"][0]["error"].as_str().is_some_and(|e| e.contains("virtual copy")), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn undoing_promotion_invalidates_a_completed_metadata_read() {
    use crate::cmd::xmp::{read_apply, read_files, read_plan, read_probe};

    let src = temp_dir("read-undone-promotion");
    write_png(&src.join("lone.png"), 7);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let master = only(&s);
    s.execute("photo.rate", &json!({"ids": [master], "rating": 3})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({"ids": [master]})).unwrap();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [master], "name": "Independent"})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("photo.rate", &json!({"ids": [copy], "rating": 5})).unwrap();
    s.execute("photo.deletePermanently", &json!({"ids": [master]})).unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap().copy_of, None);

    let plan = read_plan(&s, &json!({"ids": [copy]})).unwrap();
    let files = read_files(read_probe(&s).as_ref(), &plan, &std::sync::atomic::AtomicBool::new(false), &|_| {});
    s.execute("edit.undo", &json!({})).unwrap();
    let result = s.execute_fn("photo.readMetadataFromFile", |s| read_apply(s, files)).unwrap();
    assert_eq!(result["read"], json!([]));
    assert_eq!(result["failed"][0]["id"], copy.0);
    assert!(result["failed"][0]["error"].as_str().unwrap().contains("changed while"));
    let copy = s.catalog.photo(copy).unwrap();
    assert_eq!((copy.copy_of, copy.copy_name.as_deref(), copy.rating), (Some(master), Some("Independent"), 5));
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn undo_and_redo_reconcile_only_unchanged_copy_family_packets() {
    for packet_state in ["unchanged", "external", "missing"] {
        let src = temp_dir(&format!("copy-handoff-{packet_state}"));
        write_png(&src.join("lone.png"), 7);
        let sidecar = src.join("lone.xmp");
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        let original = only(&s);
        s.execute("photo.rate", &json!({"ids": [original], "rating": 3})).unwrap();
        s.execute("develop.set", &json!({"ids": [original], "control": "light.exposure", "value": 0.5})).unwrap();
        let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [original]})).unwrap()["ids"][0].as_u64().unwrap());
        s.execute("photo.rate", &json!({"ids": [copy], "rating": 5})).unwrap();
        s.execute("develop.set", &json!({"ids": [copy], "control": "light.exposure", "value": 1.5})).unwrap();
        s.xmp.auto_write = true;
        s.execute("photo.deletePermanently", &json!({"ids": [original]})).unwrap();
        s.execute("develop.set", &json!({"ids": [copy], "control": "light.exposure", "value": 2.0})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        let packet_settings = || {
            let sc = crate::sidecar::parse_sidecar(&std::fs::read_to_string(&sidecar).unwrap(), crate::crs::Target::Rendered).unwrap();
            let Some(crate::sidecar::DevelopPatch::Full(d)) = sc.develop else { panic!("no LightCraft settings in the packet") };
            (sc.rating, d.light.exposure)
        };
        assert_eq!(packet_settings(), (Some(5), 1.5));
        match packet_state {
            "external" => {
                let packet = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(2), ..Default::default() }, None);
                std::fs::write(&sidecar, &packet).unwrap();
                s.execute("edit.undo", &json!({})).unwrap();
                assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), packet);
            }
            "missing" => {
                std::fs::remove_file(&sidecar).unwrap();
                s.execute("edit.undo", &json!({})).unwrap();
                assert!(!sidecar.exists());
            }
            _ => {
                s.execute("edit.undo", &json!({})).unwrap();
                assert_eq!(packet_settings(), (Some(3), 0.5));
                s.execute("edit.redo", &json!({})).unwrap();
                assert_eq!(packet_settings(), (Some(5), 1.5));
                s.execute("edit.undo", &json!({})).unwrap();
                let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [original]})).unwrap();
                assert_eq!(read["read"][0]["id"], original.0);
                assert_eq!(s.catalog.photo(original).unwrap().rating, 3);
                assert_eq!(s.develop_of(original).unwrap().light.exposure, 0.5);
            }
        }
        assert_eq!(s.catalog.photo(copy).unwrap().rating, 5);
        assert_eq!(s.develop_of(copy).unwrap().light.exposure, 1.5);
        let _ = std::fs::remove_dir_all(src);
    }
}
