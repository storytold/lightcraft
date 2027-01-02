//! Recognition: indexing faces, suggesting names, naming, with a tiny working network standing in for a real
//! model (its embedding depends on the picture's colours, which is enough to test the machinery; how well real
//! models recognise people is measured separately, on real photos).

use std::path::PathBuf;

use lightcraft_catalog::{Op, PhotoId};
use lightcraft_geom::Rect;
use lightcraft_meta::{Region, RegionKind};
use serde_json::{Value, json};

use super::review_face;
use crate::Session;

pub(crate) fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-facerec-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Seed CPU-only settings before installing models in a fresh test folder. These tests cover catalog and
/// model logic; GPU kernels have separate tests. Calling the settings mutation command here would also
/// detach the process-wide detector accelerator, interfering with other tests in the same process.
fn keep_on_cpu(s: &mut Session) {
    let dir = s.face_models_dir.as_ref().unwrap();
    let settings = dir.join("settings.json");
    assert!(!settings.exists(), "only seed a fresh fixture's settings");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(settings, br#"{"cpuOnly":true}"#).unwrap();
    let r = s.execute("faces.gpu", &json!({})).unwrap();
    assert_eq!(r["cpuOnly"], true, "the test session must run face models on the CPU: {r}");
}

/// A demo session with a tiny model installed and chosen.
pub(crate) fn setup(d: &std::path::Path, dim: u64) -> (Session, String) {
    let mut s = Session::with_demo();
    s.face_models_dir = Some(d.join("models"));
    keep_on_cpu(&mut s);
    let model = d.join(format!("tiny{dim}.onnx"));
    std::fs::write(&model, lightcraft_faces::synthetic::tiny_embedder_model(dim)).unwrap();
    let r = s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true})).unwrap();
    let id = r["installed"]["id"].as_str().unwrap().to_string();
    s.execute("faces.models.select", &json!({"id": id})).unwrap();
    (s, id)
}

/// A fresh empty library with the tiny model installed and chosen. The tests below only need a decodable
/// picture (and enough pixels for an optional real detector), not the demo's 12 procedural 24 MP scenes:
/// each demo photo costs a full develop render before the 112 px model input.
fn fresh_library(d: &std::path::Path, dim: u64) -> (Session, PathBuf) {
    let lib = d.join("lib");
    let mut s = Session::new().with_fs();
    s.face_models_dir = Some(d.join("models"));
    keep_on_cpu(&mut s);
    s.open_library(&lib, false).unwrap();
    let model = d.join(format!("tiny{dim}.onnx"));
    std::fs::write(&model, lightcraft_faces::synthetic::tiny_embedder_model(dim)).unwrap();
    s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true})).unwrap();
    (s, lib)
}

/// A real, distinct 1024×768 PNG (seed picks its colours).
fn write_photo(path: &std::path::Path, seed: u8) {
    let (w, h) = (1024usize, 768usize);
    let data: Vec<[u8; 4]> = (0..w * h)
        .map(|i| [((i % w * 3 + seed as usize * 17) % 256) as u8, ((i / w * 5 + seed as usize * 29) % 256) as u8, seed.wrapping_mul(41), 255])
        .collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Import three distinct real file-backed photos: two for faces and one with none for the optional detector.
fn import_three_photos(s: &mut Session, d: &std::path::Path) -> (PhotoId, PhotoId, PhotoId) {
    let mut paths = Vec::new();
    for (i, name) in ["ann.png", "bea.png", "empty.png"].iter().enumerate() {
        let path = d.join("photos").join(name);
        write_photo(&path, i as u8 + 1);
        paths.push(path.to_string_lossy().into_owned());
    }
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<PhotoId> = r["imported"].as_array().unwrap().iter().map(|v| PhotoId(v.as_u64().unwrap())).collect();
    assert_eq!(ids.len(), 3, "three real photos imported: {r}");
    (ids[0], ids[1], ids[2])
}

/// Installs the real YuNet from `LC_YUNET_MODEL=<the .onnx file>` (what Settings > Faces downloads; nothing is
/// committed) and says whether it did: the parts of a test that need to find faces run only then.
pub(crate) fn install_yunet(s: &mut Session) -> bool {
    let Some(file) = std::env::var_os("LC_YUNET_MODEL") else {
        lightcraft_testkit::skip!(Model, "LC_YUNET_MODEL is not set, so the face-finding part is not checked");
        return false;
    };
    let r = s.execute("faces.models.install", &json!({"path": file.to_string_lossy(), "acknowledged": true}));
    assert!(r.is_ok(), "{r:?}");
    true
}

pub(crate) fn region(x: f64, name: Option<&str>) -> Region {
    Region { rect: Rect { x0: x, y0: 0.2, x1: x + 0.25, y1: 0.6 }, kind: RegionKind::Face, name: name.map(str::to_string), description: None }
}

pub(crate) fn set_regions(s: &mut Session, id: PhotoId, regions: Vec<Region>) {
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.regions = regions;
    s.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

pub(crate) fn two_photos(s: &Session) -> (PhotoId, PhotoId) {
    let mut ids = s.catalog.photos().map(|p| p.id).collect::<Vec<_>>();
    ids.sort();
    (ids[0], ids[1])
}

#[test]
fn indexing_embeds_each_face_once_and_reports_progress() {
    let d = temp("index");
    let (mut s, _) = fresh_library(&d, 64);
    let (a, b, c) = import_three_photos(&mut s, &d);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    set_regions(&mut s, b, vec![region(0.3, None)]);
    // only a report
    let r = s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    assert_eq!((r["embedded"].clone(), r["photosDone"].clone(), r["pendingPhotos"].clone()), (json!(0), json!(0), json!(2)), "{r}");
    // `faces.index` stops between whole photos once the budget is spent, so follow its documented contract:
    // call again until `pendingPhotos` is 0. Two photos need at most two productive calls; the named photo is
    // first in the queue, and every face is embedded exactly once.
    let mut embedded = 0u64;
    for call in 0..2 {
        let r = s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
        embedded += r["embedded"].as_u64().unwrap();
        if call == 0 {
            assert!(s.faces.index.contains(a.0, &region(0.1, Some("Ann")).rect), "the named photo is done first: {r}");
            assert!(s.faces.index.contains(a.0, &region(0.5, None).rect), "both of its faces are embedded: {r}");
        }
        if r["pendingPhotos"] == 0 {
            break;
        }
    }
    let r = s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    assert_eq!((r["pendingPhotos"].clone(), r["indexedFaces"].clone()), (json!(0), json!(3)), "{r}");
    assert_eq!(embedded, 3, "each of the three faces was embedded exactly once across calls");
    // nothing is embedded twice
    let r = s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
    assert_eq!((r["embedded"].clone(), r["photosDone"].clone()), (json!(0), json!(0)));
    // a small budget still makes progress (at least one photo per call), and `ids` go first
    set_regions(&mut s, c, vec![region(0.2, None)]);
    set_regions(&mut s, b, vec![region(0.3, None), region(0.6, None)]);
    let r = s.execute("faces.index", &json!({"budgetMs": 1, "ids": [c.0]})).unwrap();
    assert_eq!(r["photosDone"], 1, "{r}");
    assert_eq!(r["pendingPhotos"], 1, "{r}");
    assert!(s.faces.index.contains(c.0, &region(0.2, None).rect), "the photo asked for first was done first");
    // keep the imported files until the session that references them is gone
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A photo with a face region, and the same photo mirrored left to right with the region mirrored too: one face
/// seen both ways round.
#[test]
fn a_face_seen_in_a_mirrored_photo_is_stored_as_the_same_face() {
    let d = temp("mirror");
    let lib = d.join("lib");
    let mut s = Session::new().with_fs();
    s.face_models_dir = Some(d.join("models"));
    keep_on_cpu(&mut s);
    s.open_library(&lib, false).unwrap();
    // a network that, like real ones, gives a face and its mirror image different vectors
    let model = d.join("positional.onnx");
    std::fs::write(&model, lightcraft_faces::synthetic::positional_embedder_model(8)).unwrap();
    let r = s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true})).unwrap();
    s.execute("faces.models.select", &json!({"id": r["installed"]["id"]})).unwrap();
    let (w, h) = (1024usize, 768usize);
    // brighter towards the left, with a stripe pattern that differs across the picture
    let px = |x: usize, y: usize| [(255 - x * 255 / w) as u8, ((x * 7 + y * 3) % 256) as u8, ((x / 16 + y / 32) % 2 * 200) as u8, 255];
    let mut paths = Vec::new();
    for (name, flip) in [("face.png", false), ("mirrored.png", true)] {
        let data: Vec<[u8; 4]> = (0..w * h).map(|i| px(if flip { w - 1 - i % w } else { i % w }, i / w)).collect();
        let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let path = d.join("photos").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        paths.push(path.to_string_lossy().into_owned());
    }
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<PhotoId> = r["imported"].as_array().unwrap().iter().map(|v| PhotoId(v.as_u64().unwrap())).collect();
    let (a, b) = (ids[0], ids[1]);
    let (left, right) = (region(0.15, None), region(0.6, None)); // 0.15–0.40 and its mirror, 0.60–0.85
    set_regions(&mut s, a, vec![left.clone()]);
    set_regions(&mut s, b, vec![right.clone()]);
    for _ in 0..2 {
        if s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap()["pendingPhotos"] == 0 {
            break;
        }
    }
    let (ea, eb) = (s.faces.index.get(a.0, &left.rect).unwrap().clone(), s.faces.index.get(b.0, &right.rect).unwrap().clone());
    let cos: f32 = ea.iter().zip(eb.iter()).map(|(x, y)| x * y).sum();
    assert!(cos > 0.9999, "one face, whichever way round the photo shows it: {cos}");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A photo stored lying on its side and put upright with Rotate Right: its face is read from the picture as it is
/// shown, also when the photo was scanned before it was turned (issue #6620).
#[test]
fn a_face_is_read_again_the_way_a_rotated_photo_is_shown() {
    use lightcraft_geom::Orientation;
    let d = temp("turned");
    let lib = d.join("lib");
    let mut s = Session::new().with_fs();
    s.face_models_dir = Some(d.join("models"));
    keep_on_cpu(&mut s);
    s.open_library(&lib, false).unwrap();
    // a network that tells a face from the same face on its side (the mirror average only hides left from right)
    let model = d.join("upright.onnx");
    std::fs::write(&model, lightcraft_faces::synthetic::upright_embedder_model(8)).unwrap();
    let r = s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true})).unwrap();
    s.execute("faces.models.select", &json!({"id": r["installed"]["id"]})).unwrap();
    // bright above, dim below, and the same picture a quarter turn to the left: Rotate Right shows that one upright
    let (w, h) = (1024usize, 768usize);
    let data = (0..w * h).map(|i| if i / w < h / 2 { [255, 255, 255, 255] } else { [64, 64, 64, 255] }).collect();
    let upright = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let sideways = upright.oriented(Orientation::Rotate90.inverse());
    let mut paths = Vec::new();
    for (name, img) in [("upright.png", &upright), ("sideways.png", &sideways)] {
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let path = d.join("photos").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        paths.push(path.to_string_lossy().into_owned());
    }
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<PhotoId> = r["imported"].as_array().unwrap().iter().map(|v| PhotoId(v.as_u64().unwrap())).collect();
    let (a, b) = (ids[0], ids[1]);
    // one face, the same square of the picture in each file's own frame; it is off the middle, so that a box turned the
    // wrong way round lands on another part of the picture
    let face = |rect: Rect| Region { rect, kind: RegionKind::Face, name: None, description: None };
    let on_upright = Rect { x0: 0.0625, y0: 0.125, x1: 0.4375, y1: 0.625 };
    let on_sideways = Orientation::Rotate90.inverse().map_norm_rect(on_upright);
    set_regions(&mut s, a, vec![face(on_upright)]);
    set_regions(&mut s, b, vec![face(on_sideways)]);
    let index = |s: &mut Session| {
        for _ in 0..2 {
            if s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap()["pendingPhotos"] == 0 {
                break;
            }
        }
    };
    index(&mut s);
    let (seen_upright, before) = (s.faces.index.get(a.0, &on_upright).unwrap().clone(), s.faces.index.get(b.0, &on_sideways).unwrap().clone());
    s.execute("photo.rotateRight", &json!({"ids": [b.0]})).unwrap();
    index(&mut s);
    let after = s.faces.index.get(b.0, &on_sideways).expect("the turned photo's face is embedded again").clone();
    assert_ne!(after, before, "the face is read from the turned picture, not kept from the one lying on its side");
    let cos = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f32>();
    let (turned, lying) = (cos(&after, &seen_upright), cos(&before, &seen_upright));
    assert!(turned > lying, "put upright, it looks more like the same face in the upright file: {turned} against {lying}");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn suggestions_come_from_the_named_faces_and_are_never_applied() {
    let d = temp("suggest");
    // Gallery and candidate semantics need real embeddings, not full 24 MP demo renders.
    let (mut s, _) = fresh_library(&d, 64);
    let (a, b, _) = import_three_photos(&mut s, &d);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, Some("Pet?")), region(0.7, None)]);
    // thresholds that accept anything: Ann is the only person with a named face except "Pet?"
    let r = s.execute("faces.suggest", &json!({"ids": [b.0], "threshold": -1.0, "margin": -2.0, "budgetMs": 60_000})).unwrap();
    assert_eq!(r["galleryFaces"], 2, "{r}");
    let faces = r["photos"][0]["faces"].as_array().unwrap();
    assert_eq!(faces.len(), 2, "only the unnamed faces get suggestions: {r}");
    assert!(faces.iter().all(|f| f["suggestion"]["name"].is_string()), "{r}");
    assert_eq!(faces[0]["index"], 0);
    assert_eq!(faces[1]["index"], 2);
    assert!(faces[0]["candidates"].as_array().unwrap().len() == 2);
    // an impossible threshold suggests nobody but still lists the candidates
    let r = s.execute("faces.suggest", &json!({"ids": [b.0], "threshold": 2.0, "budgetMs": 60_000})).unwrap();
    assert!(r["photos"][0]["faces"][0]["suggestion"].is_null());
    assert!(!r["photos"][0]["faces"][0]["candidates"].as_array().unwrap().is_empty());
    // nothing was named by suggesting
    assert!(s.catalog.photo(b).unwrap().meta.regions.iter().filter(|r| r.name.is_none()).count() == 2);
    // pets and other kinds are not people
    let mut meta = s.catalog.photo(b).unwrap().meta.clone();
    meta.regions[1].kind = RegionKind::Pet;
    s.commit("pet", Op::SetMeta { id: b, meta: Box::new(meta) }).unwrap();
    let r = s.execute("faces.suggest", &json!({"ids": [b.0], "threshold": -1.0, "margin": -2.0, "budgetMs": 60_000})).unwrap();
    assert_eq!(r["galleryFaces"], 1, "{r}");
    // odd parameters are tolerated
    for p in [json!({"threshold": "x"}), json!({"margin": null}), json!({"budgetMs": 0}), json!({"ids": []}), json!({"ids": [999999]})] {
        assert!(s.execute("faces.suggest", &p).is_ok(), "{p}");
    }
    // how many faces a match is based on: the count asked for, else the one chosen in Settings (also for null)
    for (asked, used) in [(json!(1), 1), (json!(8), 8), (json!(null), 2)] {
        let r = s.execute("faces.suggest", &json!({"ids": [b.0], "topFaces": asked, "budgetMs": 0})).unwrap();
        assert_eq!(r["topFaces"], used, "{asked}: {r}");
    }
    assert_eq!(s.execute("faces.evaluate", &json!({"topFaces": 4})).unwrap()["topFaces"], 4);
    s.execute("faces.matching", &json!({"topFaces": 3})).unwrap();
    assert_eq!(s.execute("faces.suggest", &json!({"ids": [b.0], "budgetMs": 0})).unwrap()["topFaces"], 3);
    assert_eq!(s.execute("faces.evaluate", &json!({"topFaces": null})).unwrap()["topFaces"], 3);
    // and refused, as `faces.matching` refuses it, when it is no count from 1 to 8
    for bad in [json!(0), json!(9), json!(-1), json!(2.5), json!("3")] {
        for cmd in ["faces.suggest", "faces.evaluate"] {
            assert!(s.execute(cmd, &json!({"ids": [b.0], "topFaces": bad})).is_err(), "{cmd} {bad}");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn naming_a_face_is_undoable_and_makes_it_yours() {
    let d = temp("name");
    let (mut s, _) = setup(&d, 64);
    let (a, _) = two_photos(&s);
    let mut detected = region(0.1, None);
    detected.description = Some("Detected by YuNet 2023mar".into());
    set_regions(&mut s, a, vec![detected, region(0.5, None)]);
    let undo = s.undo.len();
    let r = s.execute("faces.setName", &json!({"id": a.0, "index": 0, "name": "  Ann  "})).unwrap();
    assert_eq!(r["name"], "Ann");
    let regions = s.catalog.photo(a).unwrap().meta.regions.clone();
    assert_eq!((regions[0].name.as_deref(), regions[0].description.as_deref()), (Some("Ann"), None), "a named detection loses its detected marker");
    assert_eq!(s.undo.len(), undo + 1);
    // a new detection run now leaves it alone
    if install_yunet(&mut s) {
        s.execute("faces.detect", &json!({"id": a.0})).unwrap();
        assert_eq!(s.catalog.photo(a).unwrap().meta.regions.iter().filter(|r| r.name.as_deref() == Some("Ann")).count(), 1);
    }
    // clearing, undo
    s.execute("faces.setName", &json!({"id": a.0, "index": 0, "name": null})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].name, None);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].name.as_deref(), Some("Ann"));
    // bad input
    for p in [
        json!({"id": a.0}),
        json!({"id": a.0, "index": 9, "name": "x"}),
        json!({"id": a.0, "index": 0, "name": 5}),
        json!({"id": a.0, "index": 0, "name": "a\u{7}b"}),
        json!({"id": a.0, "index": 0, "name": "x".repeat(201)}),
        json!({"id": 999999, "index": 0, "name": "x"}),
    ] {
        assert!(s.execute("faces.setName", &p).is_err(), "{p}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn embeddings_are_cached_beside_the_library_and_reset_for_another_model() {
    let d = temp("persist");
    let lib = d.join("lib");
    let models = d.join("models");
    let install = |s: &mut Session, dim: u64| -> String {
        let model = d.join(format!("tiny{dim}.onnx"));
        std::fs::write(&model, lightcraft_faces::synthetic::tiny_embedder_model(dim)).unwrap();
        let r = s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true})).unwrap();
        let id = r["installed"]["id"].as_str().unwrap().to_string();
        s.execute("faces.models.select", &json!({"id": id})).unwrap();
        id
    };
    let mut s = Session::new().with_fs();
    s.face_models_dir = Some(models.clone());
    keep_on_cpu(&mut s);
    s.open_library(&lib, true).unwrap();
    let (a, _) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    install(&mut s, 64);
    s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
    assert!(lib.join(format!("face-embeddings-{}.bin", s.faces.index.tag.split('@').next().unwrap())).is_file());
    s.close_library().unwrap();
    drop(s);

    // a new session finds the embeddings on disk and has nothing left to do
    let mut s2 = Session::new().with_fs();
    s2.face_models_dir = Some(models);
    s2.open_library(&lib, true).unwrap();
    let r = s2.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
    assert_eq!((r["embedded"].clone(), r["indexedFaces"].clone(), r["pendingPhotos"].clone()), (json!(0), json!(2), json!(0)), "{r}");
    // choosing another model starts over: its faces are different numbers, the old ones are not used
    install(&mut s2, 32);
    let r = s2.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    assert_eq!((r["indexedFaces"].clone(), r["pendingPhotos"].clone()), (json!(0), json!(1)), "{r}");
    let r = s2.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
    assert_eq!(r["embedded"], 2);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_cache_that_cannot_be_loaded_reports_its_save_error_until_the_model_changes() {
    let d = temp("saveerr");
    let (lib, models) = (d.join("lib"), d.join("models"));
    let install = |s: &mut Session, dim: u64| -> String {
        let model = d.join(format!("tiny{dim}.onnx"));
        std::fs::write(&model, lightcraft_faces::synthetic::tiny_embedder_model(dim)).unwrap();
        let r = s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true})).unwrap();
        let id = r["installed"]["id"].as_str().unwrap().to_string();
        s.execute("faces.models.select", &json!({"id": id})).unwrap();
        id
    };
    let mut s = Session::new().with_fs();
    s.face_models_dir = Some(models);
    keep_on_cpu(&mut s);
    s.open_library(&lib, true).unwrap();
    let (a, _) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    let id = install(&mut s, 64);
    // a directory where the cache file belongs: it cannot be loaded, so it is not written over
    let blocked = lib.join(format!("face-embeddings-{id}.bin"));
    std::fs::create_dir_all(&blocked).unwrap();
    // the failed load is reported before anything is embedded or a save is attempted
    let r = s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(r["embedded"], json!(0), "{r}");
    assert!(r["saveError"].as_str().is_some_and(|e| e.contains("refusing to overwrite")), "{r}");
    let r = s.execute("faces.pump", &json!({"pace": "pause"})).unwrap();
    assert!(r["saveError"].as_str().is_some_and(|e| e.contains("refusing to overwrite")), "{r}");
    let r = s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
    let error = r["saveError"].as_str().unwrap_or_default().to_string();
    assert!(error.contains("refusing to overwrite"), "{r}");
    assert!(blocked.is_dir());
    let pump = s.execute("faces.pump", &json!({})).unwrap();
    assert_eq!(pump["saveError"], error.as_str(), "{pump}");
    // another model has its own cache file, and the old model's error does not follow it
    install(&mut s, 32);
    let r = s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(r["saveError"], json!(null), "{r}");
    assert!(s.faces.last_save_error.is_none());
    assert!(blocked.is_dir());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn without_a_chosen_model_recognition_says_so() {
    let d = temp("nomodel");
    let mut s = Session::with_demo();
    assert!(s.execute("faces.index", &json!({})).is_err(), "no models folder");
    s.face_models_dir = Some(d.join("models"));
    for cmd in ["faces.index", "faces.suggest"] {
        let e = s.execute(cmd, &json!({})).unwrap_err().to_string();
        assert!(e.contains("no recognition model is chosen"), "{cmd}: {e}");
    }
    let _: Value = json!(null);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_unloaded_recogniser_runs_on_no_device() {
    let d = temp("unloaded-recogniser");
    let (mut s, id) = setup(&d, 64);
    let loaded = |s: &mut Session| {
        s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
        let on = s.execute("faces.gpu", &json!({})).unwrap()["recognition"].clone();
        assert!(on["device"].is_null() && on["why"].is_string(), "on the CPU, and why: {on}");
    };
    loaded(&mut s);
    s.execute("faces.models.select", &json!({"id": null})).unwrap();
    assert_eq!(s.execute("faces.gpu", &json!({})).unwrap()["recognition"], Value::Null);
    s.execute("faces.models.select", &json!({"id": id})).unwrap();
    assert_eq!(s.execute("faces.gpu", &json!({})).unwrap()["recognition"], Value::Null, "chosen, but not loaded yet");
    loaded(&mut s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A scan with jobs handed to the workers but no results collected yet.
fn scan_in_progress(d: &std::path::Path) -> (Session, String) {
    let (mut s, _) = fresh_library(d, 64);
    let (a, b, c) = import_three_photos(&mut s, d);
    for photo in [a, b, c] {
        set_regions(&mut s, photo, vec![region(0.1, None)]);
    }
    let id = s.execute("faces.models.list", &json!({})).unwrap()["embedder"].as_str().unwrap().to_string();
    let scan = s.execute("faces.pump", &json!({"pace": "light", "refillMs": 250})).unwrap();
    assert!(scan["inFlight"].as_u64().unwrap() > scan["workers"].as_u64().unwrap(), "{scan}");
    (s, id)
}

#[test]
fn clearing_the_recogniser_stops_the_reserve_and_reselecting_it_restarts_immediately() {
    let d = temp("clear-recogniser");
    let (mut s, id) = scan_in_progress(&d);
    s.execute("faces.models.select", &json!({"id": null})).unwrap();
    assert!(!s.activity.any_of(&["faces"]), "the old scan should stop at the selection change");
    let paused = json!({"pace": "pause"});
    assert_eq!(s.execute("faces.pump", &paused).unwrap()["active"], false);
    s.execute("faces.models.select", &json!({"id": id})).unwrap();
    let again = s.execute("faces.pump", &paused).unwrap();
    assert_eq!(again["pendingPhotos"], s.catalog.len(), "no old results and no delay after choosing a model: {again}");
    assert_eq!(again["inFlight"], 0, "the fresh scan is paused");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn choosing_the_same_recogniser_again_keeps_faces_without_a_disk_cache() {
    let d = temp("return-to-recogniser");
    let (mut s, id) = setup(&d, 64);
    let (photo, _) = two_photos(&s);
    set_regions(&mut s, photo, vec![region(0.1, None)]);
    let before = s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
    assert!(before["indexedFaces"].as_u64().unwrap() > 0);
    s.execute("faces.models.select", &json!({"id": null})).unwrap();
    s.execute("faces.models.select", &json!({"id": id})).unwrap();
    let after = s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(after["indexedFaces"], before["indexedFaces"]);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn losing_the_model_on_disk_stops_the_reserve_when_the_scan_goes_inactive() {
    let d = temp("lost-recogniser");
    let (mut s, id) = scan_in_progress(&d);
    std::fs::rename(d.join("models").join(id), d.join("moved")).unwrap();
    s.faces.checked = None; // force the next periodic check without sleeping
    let r = s.execute("faces.pump", &json!({"pace": "light"})).unwrap();
    assert_eq!(r["active"], false);
    assert!(s.faces.in_flight.is_empty(), "inactive must also release the queued work");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_reserved_scan_follows_renames_and_leaves_deleted_photos_alone() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    let d = temp("scan-moves");
    let (mut s, _) = fresh_library(&d, 64);
    let (renamed, deleted, unchanged) = import_three_photos(&mut s, &d);
    let face = region(0.1, None);
    for id in [renamed, deleted, unchanged] {
        set_regions(&mut s, id, vec![face.clone()]);
    }
    // Let the scan take the old paths, but hold the first read until both edits are committed.
    let load = s.media.file_loader.clone().unwrap();
    let (release, wait) = mpsc::channel();
    let gate = Mutex::new(Some(wait));
    s.media.file_loader = Some(Arc::new(move |path, edge, spec| {
        if let Some(wait) = gate.lock().unwrap().take() {
            wait.recv_timeout(Duration::from_secs(60)).unwrap();
        }
        load(path, edge, spec)
    }));
    let options = json!({"pace": "light", "refillMs": 250});
    let started = s.execute("faces.pump", &options).unwrap();
    assert_eq!(started["inFlight"], s.catalog.len());
    s.execute("photo.rename", &json!({"ids": [renamed.0], "template": "moved"})).unwrap();
    s.execute("photo.delete", &json!({"ids": [deleted.0]})).unwrap();
    release.send(()).unwrap();
    let finish = |s: &mut Session| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while s.execute("faces.pump", &options).unwrap()["pendingPhotos"] != 0 {
            assert!(Instant::now() < deadline, "the scan did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    finish(&mut s);
    assert!(s.faces.index.contains(renamed.0, &face.rect), "retry the new path");
    assert!(s.faces.index.contains(unchanged.0, &face.rect));
    assert!(!s.faces.index.contains(deleted.0, &face.rect), "skip Recently Deleted");
    s.execute("edit.undo", &json!({})).unwrap();
    finish(&mut s);
    assert!(s.faces.index.contains(deleted.0, &face.rect), "restoring it makes it eligible again");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn scan_file_checks_wake_only_for_answers_the_window_needs() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    let d = temp("scan-wake");
    let (mut s, _) = fresh_library(&d, 64);
    let (a, b, c) = import_three_photos(&mut s, &d);
    for id in [a, b, c] {
        set_regions(&mut s, id, vec![region(0.1, None)]);
    }
    let (events, next) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let gate = Mutex::new(Some(wait));
    let wake = events.clone();
    s.media.availability.run_in_background(Arc::new(move || wake.send("wake".to_owned()).unwrap()));
    s.media.availability.set_probe(Arc::new(move |path| {
        if let Some(wait) = gate.lock().unwrap().take() {
            events.send(path.to_owned()).unwrap();
            wait.recv_timeout(Duration::from_secs(60)).unwrap();
        }
        if path == "grid" {
            events.send(path.to_owned()).unwrap();
        }
        false
    }));
    s.execute("faces.pump", &json!({"pace": "light", "refillMs": 250})).unwrap();
    let event = || next.recv_timeout(Duration::from_secs(60)).unwrap();
    let first = event();
    assert!(s.media.availability.pending() > 0);
    // The grid asks about one file already being checked and another behind the scan.
    assert_eq!(s.media.availability.exists(&first), None);
    assert_eq!(s.media.availability.exists("grid"), None);
    release.send(()).unwrap();
    assert_eq!(event(), "wake", "promote the check shared with the grid");
    assert_eq!(event(), "grid", "answers used only for the scan should stay quiet");
    assert_eq!(event(), "wake", "a separate visible request wakes immediately");
    drop(s);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn an_omitted_or_null_refill_uses_the_same_scan_limit() {
    let d = temp("null-refill");
    let (mut s, _) = fresh_library(&d, 64);
    let omitted = s.execute("faces.pump", &json!({"pace": "light"})).unwrap();
    let explicit = s.execute("faces.pump", &json!({"pace": "light", "refillMs": null})).unwrap();
    assert_eq!(explicit, omitted);
    assert!(s.execute("faces.pump", &json!({"refillMs": -1})).is_err());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn slower_pumps_keep_photos_in_reserve_without_raising_the_worker_limit() {
    let d = temp("refill");
    let (mut s, _) = fresh_library(&d, 64);
    for seed in 1..=8 {
        let path = d.join(format!("photo-{seed}.png"));
        write_photo(&path, seed);
        let r = s.execute("library.import", &json!({"paths": [path]})).unwrap();
        let id = PhotoId(r["imported"][0].as_u64().unwrap());
        set_regions(&mut s, id, vec![region(0.1, None)]);
    }
    let paused = s.execute("faces.pump", &json!({"pace": "pause", "refillMs": 250})).unwrap();
    assert_eq!(paused["inFlight"], 0, "a paused scan must not start work");
    let short = s.execute("faces.pump", &json!({"pace": "light"})).unwrap();
    let long = s.execute("faces.pump", &json!({"pace": "light", "refillMs": 250})).unwrap();
    assert_eq!(long["workers"], short["workers"]);
    assert!(long["inFlight"].as_u64().unwrap() > short["inFlight"].as_u64().unwrap(), "{short} then {long}");
    // Turn recognition off while the reserve is full. A new scan of the same photo ids
    // must not lose work to late results from the old scan.
    s.execute("faces.enable", &json!({"enabled": false})).unwrap();
    assert!(s.faces.in_flight.is_empty() && !s.activity.any_of(&["faces"]));
    s.execute("faces.enable", &json!({"enabled": true})).unwrap();
    // Earlier workers can still wake their Activity, so give the restart its own.
    s.activity = crate::activity::Activity::default();
    let (wake, requests) = std::sync::mpsc::channel();
    s.activity.set_wake(move || {
        let _ = wake.send(());
    });
    let options = json!({"pace": "light", "refillMs": 250});
    let restarted = s.execute("faces.pump", &options).unwrap();
    assert_eq!(restarted["inFlight"], restarted["pendingPhotos"]);
    requests.try_recv().expect("start");
    requests.recv_timeout(std::time::Duration::from_secs(60)).expect("the last result wakes the host");
    assert!(s.face_scan_drained(), "the final wake should bypass the ordinary refill interval");
    assert_eq!(s.execute("faces.pump", &options).unwrap()["pendingPhotos"], 0);
    assert!(!s.face_scan_drained(), "only until the results have been collected");
    assert_eq!(s.faces.index.len(), s.catalog.photos().count(), "each face indexed once");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_background_pump_indexes_by_itself_once_recognition_is_on() {
    let d = temp("pump");
    // Exercise real background embedding without unrelated full 24 MP demo renders.
    let (mut s, _) = fresh_library(&d, 64);
    let (a, b, _) = import_three_photos(&mut s, &d);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    set_regions(&mut s, b, vec![region(0.3, None)]);
    // installing the model switched recognition on; switched off, the pump does nothing, and says so
    assert_eq!(s.execute("faces.enable", &json!({"enabled": false})).unwrap()["enabled"], false);
    assert_eq!(s.execute("faces.pump", &json!({})).unwrap()["active"], false);
    assert_eq!(s.faces.index.len(), 0);
    s.execute("faces.enable", &json!({"enabled": true})).unwrap();
    // `enabled` is looked up at most once a second, so the first pump may still see "off"
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut last = json!(null);
    while std::time::Instant::now() < deadline {
        last = s.execute("faces.pump", &json!({})).unwrap();
        if last["active"] == true && last["pendingPhotos"] == 0 && last["indexedFaces"] == 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!((last["active"].clone(), last["pendingPhotos"].clone(), last["indexedFaces"].clone()), (json!(true), json!(0), json!(3)), "{last}");
    // a new face is picked up (the catalog changed), and suggestions use what the pump embedded
    set_regions(&mut s, b, vec![region(0.3, None), region(0.6, None)]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline && s.faces.index.len() < 4 {
        s.execute("faces.pump", &json!({})).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(s.faces.index.len(), 4);
    let r = s.execute("faces.suggest", &json!({"ids": [b.0], "threshold": -1.0, "margin": -2.0, "budgetMs": 0})).unwrap();
    assert_eq!(r["photos"][0]["faces"].as_array().unwrap().len(), 2);
    assert!(r["photos"][0]["faces"][0]["suggestion"]["name"].is_string(), "{r}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_background_pump_saves_what_it_embeds_for_the_next_launch() {
    let d = temp("pumpsave");
    // Installing the tiny model switches recognition on: nothing else is asked for.
    let (mut s, lib) = fresh_library(&d, 64);
    // without the detector (not bundled) photos without faces are left unsearched
    let searching = install_yunet(&mut s);
    let (a, b, c) = import_three_photos(&mut s, &d);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    set_regions(&mut s, b, vec![region(0.3, None)]);
    assert!(s.catalog.photo(c).unwrap().meta.regions.is_empty(), "the third photo has no face to find");
    let photos = s.catalog.photos().count();
    assert_eq!(photos, 3, "a fresh library holds only the three imported photos");
    // only the one photo without a face region is searched when the optional detector is installed
    let searched_photos = usize::from(searching);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let (mut last, mut embedded) = (json!(null), 0u64);
    while std::time::Instant::now() < deadline {
        last = s.execute("faces.pump", &json!({})).unwrap();
        embedded += last["embedded"].as_u64().unwrap_or(0);
        if last["pendingPhotos"] == 0 && s.faces.index.len() == 3 && s.faces.scanned.len() == searched_photos {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!((s.faces.index.len(), s.faces.scanned.len()), (3, searched_photos), "{last}");
    assert_eq!(embedded, 3, "the background worker embedded each face exactly once: {last}");
    // once everything is done another pump starts no work and reports no new embedding
    let idle = s.execute("faces.pump", &json!({})).unwrap();
    assert_eq!((idle["embedded"].clone(), idle["inFlight"].clone(), idle["pendingPhotos"].clone()), (json!(0), json!(0), json!(0)), "{idle}");
    let (tag, path) = (s.faces.index.tag.clone(), s.faces.index.path.clone().unwrap());
    assert!(path.file_name().unwrap().to_string_lossy().starts_with("face-embeddings-custom-"), "one cache file per model: {}", path.display());
    // the first batch is written at once; whatever is left is written when the session ends, so a launch never redoes
    // work: neither the embeddings nor the list of photos already searched for faces
    s.close_library().unwrap();
    drop(s);
    let mut again = crate::faces_index::Index::default();
    again.reset(&tag, 64, Some(path));
    assert_eq!(again.len(), 3);
    let mut searched = crate::faces_index::Scanned::default();
    searched.reset(Some(lib.join("face-scanned.bin")));
    assert_eq!(searched.len(), searched_photos, "every photo without faces is remembered as searched");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn faces_person_lists_a_persons_faces_and_looks_for_more_only_while_recognition_runs() {
    let d = temp("person");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, Some("Bob"))]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, Some("ann"))]);
    let unit = |parts: &[(usize, f32)]| {
        let mut v = vec![0.0f32; 64];
        for (i, x) in parts {
            v[*i] = *x;
        }
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect::<Vec<f32>>()
    };
    for (id, x, v) in [(a, 0.1, unit(&[(0, 1.0)])), (a, 0.5, unit(&[(1, 1.0)])), (b, 0.1, unit(&[(0, 0.9), (1, 0.1)])), (b, 0.5, unit(&[(0, 1.0)]))] {
        s.faces.index.insert(id.0, &region(x, None).rect, v);
    }
    // the name is matched without regard to case or surrounding spaces; every face is listed, wherever it is
    let r = s.execute("faces.person", &json!({"name": "  ANN "})).unwrap();
    assert_eq!((r["name"].clone(), r["total"].clone()), (json!("Ann"), json!(2)));
    let mut at: Vec<(u64, u64)> =
        r["confirmed"].as_array().unwrap().iter().map(|f| (f["photo"].as_u64().unwrap(), f["index"].as_u64().unwrap())).collect();
    at.sort();
    let mut want = vec![(a.0, 0), (b.0, 1)];
    want.sort();
    assert_eq!(at, want);
    assert!(r["confirmed"].as_array().unwrap().iter().any(|f| f["rect"]["x0"] == 0.1 && f["rect"]["y1"] == 0.6));
    // recognition is on (installing the model switched it on): the unnamed face that looks like Ann is offered
    assert_eq!(r["ready"], true);
    let more = r["more"].as_array().unwrap();
    assert_eq!((more.len(), more[0]["photo"].clone(), more[0]["index"].clone()), (1, json!(b.0), json!(0)), "{r}");
    assert!(more[0]["score"].as_f64().unwrap() > 0.9);
    let partial = s.execute("faces.person", &json!({"name": "Ann", "budgetMs": 4, "moreOnly": true})).unwrap();
    assert_eq!(partial["more"], r["more"]);
    assert_eq!(partial["complete"], true);
    assert_eq!(partial["matching"]["done"], partial["matching"]["total"]);
    assert!(partial.get("confirmed").is_none());
    // confirming it moves it from one list to the other (and is one undo step)
    s.execute("faces.setName", &json!({"id": b.0, "index": 0, "name": "Ann"})).unwrap();
    let r = s.execute("faces.person", &json!({"name": "Ann"})).unwrap();
    assert_eq!((r["total"].clone(), r["more"].as_array().unwrap().len()), (json!(3), 0));
    // switched off, the faces are still listed but nothing is searched for
    s.execute("faces.enable", &json!({"enabled": false})).unwrap();
    let r = s.execute("faces.person", &json!({"name": "Ann"})).unwrap();
    assert_eq!((r["total"].clone(), r["ready"].clone(), r["more"].as_array().unwrap().len()), (json!(3), json!(false), 0));
    // nobody by that name, and bad input, are plain answers and errors
    let r = s.execute("faces.person", &json!({"name": "Nobody"})).unwrap();
    assert_eq!((r["total"].clone(), r["confirmed"].as_array().unwrap().len(), r["ready"].clone()), (json!(0), 0, json!(false)));
    for bad in [json!({}), json!({"name": ""}), json!({"name": "   "}), json!({"name": 7})] {
        assert!(s.execute("faces.person", &bad).is_err(), "{bad}");
    }
    assert!(s.execute("faces.person", &json!({"name": "Ann", "more": u64::MAX})).is_ok());
    let _ = std::fs::remove_dir_all(&d);
}

fn unit64(parts: &[(usize, f32)]) -> Vec<f32> {
    let mut v = vec![0.0f32; 64];
    for (i, x) in parts {
        v[*i] = *x;
    }
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / n).collect()
}

#[test]
fn many_faces_are_named_in_one_undo_step() {
    let d = temp("namemany");
    let (mut s, _) = setup(&d, 64);
    let (a, b) = two_photos(&s);
    let detected = |x: f64| Region { description: Some("Detected by YuNet 2023mar".into()), ..region(x, None) };
    set_regions(&mut s, a, vec![detected(0.1), region(0.5, None)]);
    set_regions(&mut s, b, vec![detected(0.3)]);
    let undo = s.undo.len();
    let r = s
        .execute(
            "faces.nameFaces",
            &json!({"faces": [{"photo": a.0, "index": 0}, {"photo": a.0, "index": 1}, {"photo": b.0, "index": 0}], "name": "  Jane Doe "}),
        )
        .unwrap();
    assert_eq!((r["named"].clone(), r["photos"].clone()), (json!(3), json!(2)));
    assert_eq!(s.undo.len(), undo + 1, "one step for the whole group");
    for (id, i) in [(a, 0), (a, 1), (b, 0)] {
        let reg = &s.catalog.photo(id).unwrap().meta.regions[i];
        assert_eq!(reg.name.as_deref(), Some("Jane Doe"));
        assert!(reg.description.is_none() || !reg.description.as_deref().unwrap().starts_with("Detected by"), "a named face is the user's now");
    }
    // undo restores every one of them together
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(a).unwrap().meta.regions.iter().chain(s.catalog.photo(b).unwrap().meta.regions.iter()).all(|r| r.name.is_none()));
    // an empty name clears; faces that do not exist are skipped, and with none left it is an error
    s.execute("faces.nameFaces", &json!({"faces": [{"photo": a.0, "index": 0}], "name": "Ann"})).unwrap();
    let r = s
        .execute(
            "faces.nameFaces",
            &json!({"faces": [{"photo": a.0, "index": 0}, {"photo": a.0, "index": 99}, {"photo": 987_654, "index": 0}], "name": null}),
        )
        .unwrap();
    assert_eq!(r["named"], 1);
    assert!(s.catalog.photo(a).unwrap().meta.regions[0].name.is_none());
    for bad in [
        json!({"name": "x"}),
        json!({"faces": "x", "name": "x"}),
        json!({"faces": [{"photo": a.0}], "name": "x"}),
        json!({"faces": [{"photo": 987_654, "index": 0}], "name": "x"}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": 7}),
        json!({"faces": [{"photo": a.0, "index": 0}], "name": "bad\u{7}name"}),
        json!({"faces": vec![json!({"photo": a.0, "index": 0}); 5001], "name": "x"}),
    ] {
        assert!(s.execute("faces.nameFaces", &bad).is_err(), "{bad}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Ignored faces are excluded from both sides of Person's More matching.
#[test]
fn person_more_excludes_ignored_candidates_and_exemplars() {
    let d = temp("ignored-from-more");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None)]);
    for (id, x) in [(a, 0.1), (b, 0.1), (b, 0.5)] {
        s.faces.index.insert(id.0, &region(x, None).rect, unit64(&[(0, 1.0)]));
    }
    let params = json!({"name": "Ann", "moreOnly": true});
    let suggested = |reply: &Value| {
        reply["more"].as_array().unwrap().iter().map(|row| (row["photo"].as_u64().unwrap(), row["index"].as_u64().unwrap())).collect::<Vec<_>>()
    };
    let before = s.execute("faces.person", &params).unwrap();
    let mut both = suggested(&before);
    both.sort_unstable();
    assert_eq!(both, vec![(b.0, 0), (b.0, 1)]);
    let candidate = review_face(&mut s, b, 1);
    s.execute("faces.ignore", &json!({"faces": [candidate]})).unwrap();
    let reply = s.execute("faces.person", &params).unwrap();
    assert_eq!(suggested(&reply), vec![(b.0, 0)]);
    // Both identical candidates originally needed scoring and screening. Ignoring one removes its work from both stages.
    let remaining = reply["matching"]["total"].as_u64().unwrap();
    assert!(remaining > 0);
    assert_eq!(before["matching"]["total"], 2 * remaining, "the ignored candidate must not enter matching");

    let exemplar = review_face(&mut s, a, 0);
    s.execute("faces.ignore", &json!({"faces": [exemplar]})).unwrap();
    assert!(suggested(&s.execute("faces.person", &params).unwrap()).is_empty(), "an ignored exemplar must not generate suggestions");
    s.execute("faces.ignore", &json!({"faces": [exemplar], "ignored": false})).unwrap();
    assert_eq!(suggested(&s.execute("faces.person", &params).unwrap()), vec![(b.0, 0)]);
    let _ = std::fs::remove_dir_all(&d);
}

/// Ignoring is atomic, persists on reopen and can be restored without a recognition model.
#[test]
fn ignored_faces_survive_reopening_and_can_be_restored() {
    let d = temp("ignore");
    let lib = d.join("library");
    let (mut s, _) = setup(&d, 64);
    s.open_library(&lib, true).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Person"))]);
    set_regions(&mut s, b, vec![region(0.1, None)]);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    s.faces.index.insert(a.0, &region(0.1, None).rect, unit64(&[(0, 1.0)]));
    s.faces.index.insert(b.0, &region(0.1, None).rect, unit64(&[(0, 1.0)]));
    let faces = json!([review_face(&mut s, a, 0), review_face(&mut s, b, 0)]);
    let before = s.undo.len();
    s.flush_log().unwrap();
    let log = std::fs::read(lib.join("catalog.log")).unwrap();
    assert!(s.execute("faces.ignore", &json!({"faces": faces, "ignored": "false"})).is_err());
    let mut stale = faces.clone();
    stale[1]["rect"] = json!(region(0.3, None).rect);
    assert!(s.execute("faces.ignore", &json!({"faces":stale})).is_err());
    s.flush_log().unwrap();
    assert_eq!(std::fs::read(lib.join("catalog.log")).unwrap(), log, "invalid batches append no journal records");
    assert_eq!(s.undo.len(), before);
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].kind, RegionKind::Face);
    s.execute("faces.ignore", &json!({"faces":faces})).unwrap();
    s.flush_log().unwrap();
    let log = std::fs::read(lib.join("catalog.log")).unwrap();
    assert_eq!(s.execute("faces.ignore", &json!({"faces":faces})).unwrap()["changed"], 0);
    s.flush_log().unwrap();
    assert_eq!(std::fs::read(lib.join("catalog.log")).unwrap(), log, "no-op retries append no journal records");
    assert_eq!(s.undo.len(), before + 1);
    assert_eq!(s.execute("faces.unnamed", &json!({})).unwrap()["total"], 0);
    let person = s.execute("faces.person", &json!({"name": " PERSON "})).unwrap();
    assert_eq!(person["name"], "Person");
    assert_eq!(person["total"], 0);
    assert_eq!(person["ignoredTotal"], 1, "the unnamed ignored face does not count");
    assert_eq!(s.execute("faces.person", &json!({"name": "Nobody"})).unwrap()["ignoredTotal"], 0);
    assert!(s.execute("faces.person", &json!({"name": "Person", "moreOnly": true})).unwrap().get("ignoredTotal").is_none());
    s.execute("edit.undo", &json!({})).unwrap();
    let person = s.execute("faces.person", &json!({"name": "Person"})).unwrap();
    assert_eq!(person["total"], 1);
    assert_eq!(person["ignoredTotal"], 0);
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].kind, RegionKind::Face);
    s.execute("faces.ignore", &json!({"faces":faces})).unwrap();
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 2);
    s.execute("faces.ignore", &json!({"faces":faces,"ignored":false})).unwrap();
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 0);
    let restored = &s.catalog.photo(a).unwrap().meta.regions[0];
    assert_eq!(restored.name.as_deref(), Some("Person"));
    assert_eq!(restored.rect, region(0.1, None).rect);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Agent-visible help explains why a sidecar reread invalidates reviewed face identities.
#[test]
fn ignore_help_explains_reloading_after_sidecar_refresh() {
    let commands = Session::new().commands();
    let ignore = commands.iter().find(|command| command.id == "faces.ignore").unwrap();
    assert!(ignore.params.contains("sidecar refresh"), "{}", ignore.params);
    assert!(ignore.params.contains("reload the face list"), "{}", ignore.params);
    assert!(ignore.params.contains("region indices may have changed"), "{}", ignore.params);
}

/// A metadata refresh can swap two different records without moving either box.
#[test]
fn same_box_refresh_rejects_stale_ignore_and_restore_without_history() {
    use crate::{ErrorKind, FaceErrorCode, FaceErrorDetails};
    let dir = temp("same-box-refresh");
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    let (a, b) = two_photos(&s);
    for (name, restore) in [(Some("First"), false), (None, false), (Some("First"), true)] {
        let mut first = region(0.1, name);
        if restore {
            first.kind = RegionKind::IgnoredFace;
        }
        let mut second = first.clone();
        if first.name.is_some() {
            second.name = Some("Second".into());
        } else {
            second.description = Some("Another detection".into());
        }
        set_regions(&mut s, a, vec![first.clone()]);
        set_regions(&mut s, b, vec![first.clone(), second.clone()]);
        let valid = review_face(&mut s, a, 0);
        let stale = review_face(&mut s, b, 0);
        set_regions(&mut s, b, vec![second, first]);
        // The direct setup commit is still queued until the next command or persist.
        s.persist_if_dirty();
        s.flush_log().unwrap();
        assert!(s.pending_log.is_empty());
        let log = std::fs::read(dir.join("catalog.log")).unwrap();
        let before = (s.catalog.to_snapshot(), s.catalog.revision, s.undo.len(), s.redo.len());
        let err = s.execute("faces.ignore", &json!({"faces": [valid, stale], "ignored": !restore})).unwrap_err();
        assert_eq!(
            err.kind(),
            ErrorKind::FaceRequest(FaceErrorDetails { code: FaceErrorCode::StaleSelection, field: "reviewToken", target: Some(1) })
        );
        s.flush_log().unwrap();
        assert_eq!((s.catalog.to_snapshot(), s.catalog.revision, s.undo.len(), s.redo.len()), before);
        assert!(std::fs::read(dir.join("catalog.log")).unwrap() == log, "stale review wrote to the journal");
        let fresh = review_face(&mut s, b, 1);
        let retry = json!({"faces": [valid, fresh], "ignored": !restore});
        assert_eq!(s.execute("faces.ignore", &retry).unwrap()["changed"], 2);
        assert_eq!(s.execute("faces.ignore", &retry).unwrap()["changed"], 0);
    }
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// Missing/stale identities fail, but retrying a completed transition does not edit history.
#[test]
fn ignore_requires_reviewed_geometry_and_retries_are_noops() {
    let mut s = Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    let original = region(0.1, Some("Person"));
    set_regions(&mut s, id, vec![original.clone()]);
    let before = s.undo.len();
    assert!(s.execute("faces.ignore", &json!({"faces": [{"photo": id.0, "index": 0}]})).is_err());
    assert_eq!(s.undo.len(), before);
    let params = json!({"faces": [review_face(&mut s, id, 0)]});
    assert_eq!(s.execute("faces.ignore", &params).unwrap()["changed"], 1);
    let (revision, undo, redo) = (s.catalog.revision, s.undo.len(), s.redo.len());
    assert_eq!(s.execute("faces.ignore", &params).unwrap()["changed"], 0);
    assert_eq!((s.catalog.revision, s.undo.len(), s.redo.len()), (revision, undo, redo));
    let restored = json!({"faces": params["faces"], "ignored": false});
    assert_eq!(s.execute("faces.ignore", &restored).unwrap()["changed"], 1);
    assert_eq!(s.execute("faces.ignore", &restored).unwrap()["changed"], 0);
    let before = s.undo.len();
    set_regions(&mut s, id, vec![region(0.5, None)]);
    assert!(s.execute("faces.ignore", &params).is_err());
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions[0], region(0.5, None));
    assert_eq!(s.undo.len(), before + 1);
}

/// Every validation category carries its parameter location and leaves the whole catalog intact.
#[test]
fn face_review_errors_have_stable_codes_fields_and_atomic_targets() {
    use crate::{ErrorKind, FaceErrorCode as Code, FaceErrorDetails};
    let mut s = Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    let original = region(0.1, None);
    set_regions(&mut s, id, vec![original.clone()]);
    let face = review_face(&mut s, id, 0);
    let mut wrong_token = face.clone();
    wrong_token["reviewToken"] = json!("another record");
    let mut missing_photo = face.clone();
    missing_photo["photo"] = json!(987_654);
    let mut missing_face = face.clone();
    missing_face["index"] = json!(10);
    let mut stale = face.clone();
    stale["rect"] = json!(region(0.5, None).rect);
    let before = (s.catalog.revision, s.undo.len(), s.redo.len(), s.catalog.to_snapshot());
    for (command, params, code, field, target) in [
        ("faces.ignore", json!({"faces": [face], "ignored": "false"}), Code::InvalidInput, "ignored", None),
        ("faces.ignore", json!({"faces": [{"photo": id.0, "index": 0}]}), Code::InvalidInput, "rect", Some(0)),
        ("faces.ignore", json!({"faces": [{"photo": id.0, "index": 0, "rect": original.rect}]}), Code::InvalidInput, "reviewToken", Some(0)),
        ("faces.ignore", json!({"faces": [face, wrong_token]}), Code::StaleSelection, "reviewToken", Some(1)),
        ("faces.ignore", json!({"faces": [face, missing_photo]}), Code::MissingPhoto, "photo", Some(1)),
        ("faces.ignore", json!({"faces": [face, missing_face]}), Code::MissingFace, "index", Some(1)),
        ("faces.ignore", json!({"faces": [face, stale]}), Code::StaleSelection, "rect", Some(1)),
        ("faces.ignored", json!({"limit": 5001}), Code::InvalidInput, "limit", None),
        ("faces.ignored", json!({"offset": -1}), Code::InvalidInput, "offset", None),
    ] {
        let error = s.execute(command, &params).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FaceRequest(FaceErrorDetails { code, field, target }), "{error}");
        assert_eq!((s.catalog.revision, s.undo.len(), s.redo.len(), s.catalog.to_snapshot()), before);
    }
}

/// Mixed batches edit only transitions, while a no-op retry keeps a pending Redo intact.
#[test]
fn ignore_mixed_noops_and_changes_counts_only_transitions_and_preserves_redo() {
    let mut s = Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    let mut ignored = region(0.1, Some("Person"));
    ignored.kind = RegionKind::IgnoredFace;
    let ordinary = region(0.5, None);
    set_regions(&mut s, id, vec![ignored.clone(), ordinary.clone()]);
    let noop = json!({"faces": [review_face(&mut s, id, 0)]});
    let both = json!({"faces": [noop["faces"][0], review_face(&mut s, id, 1)]});
    let undo = s.undo.len();
    assert_eq!(s.execute("faces.ignore", &both).unwrap()["changed"], 1);
    assert_eq!(s.undo.len(), undo + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions, [ignored, ordinary]);
    let before = (s.catalog.revision, s.undo.len(), s.redo.len());
    assert_eq!(s.execute("faces.ignore", &noop).unwrap()["changed"], 0);
    assert_eq!((s.catalog.revision, s.undo.len(), s.redo.len()), before);
}

/// Invalid targets do not partially apply; duplicate targets are one change and one undo step.
#[test]
fn ignoring_a_batch_validates_every_face_and_deduplicates_targets() {
    let mut s = Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    let regions = vec![region(0.1, None), region(0.4, Some("Person"))];
    set_regions(&mut s, id, regions.clone());
    let face = review_face(&mut s, id, 0);
    let before = s.undo.len();
    for params in [
        json!({"faces": []}),
        json!({"faces": [face, {"photo": id.0, "index": 99, "rect": regions[0].rect}]}),
        json!({"faces": [face, {"photo": id.0, "index": -1}]}),
        json!({"faces": [face, {"photo": 987_654, "index": 0}]}),
        json!({"faces": vec![Value::Null; 100_001]}),
        json!({"faces": [face, {"photo": id.0, "index": 0, "rect": regions[1].rect, "reviewToken": face["reviewToken"]}]}),
    ] {
        assert!(s.execute("faces.ignore", &params).is_err(), "{params}");
        assert_eq!(s.catalog.photo(id).unwrap().meta.regions, regions);
        assert_eq!(s.undo.len(), before);
    }
    let response = s.execute("faces.ignore", &json!({"faces": [face, face]})).unwrap();
    assert_eq!(response["changed"], 1);
    assert_eq!(s.undo.len(), before + 1);
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions[0].kind, RegionKind::IgnoredFace);
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions[1], regions[1]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.regions, regions);
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    let (revision, undo) = (s.catalog.revision, s.undo.len());
    assert!(s.execute("faces.ignore", &json!({"faces": [face]})).is_err());
    assert_eq!((s.catalog.revision, s.undo.len()), (revision, undo));
}

/// Multiple valid ignore batches can exceed the old whole-library cap; every page stays available.
#[test]
fn ignored_faces_pages_beyond_100000_and_uses_indexed_views() {
    let mut s = Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    let loose = region(0.1, None).rect;
    let tight = region(0.2, None).rect;
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.regions = vec![Region { rect: loose, kind: RegionKind::IgnoredFace, name: None, description: None }; 100_001];
    s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    s.faces.index.insert_with_view(id.0, &loose, unit64(&[(0, 1.0)]), &tight);

    let first = s.execute("faces.ignored", &json!({"limit": 2})).unwrap();
    assert_eq!(first["total"], 100_001);
    assert_eq!(first["offset"], 0);
    assert_eq!(first["limit"], 2);
    assert_eq!(first["hasNext"], true);
    assert_eq!(first["faces"].as_array().unwrap().len(), 2);
    assert_eq!(first["faces"][0]["rect"], json!(loose));
    assert_eq!(first["faces"][0]["view"], json!(tight));
    let last = s.execute("faces.ignored", &json!({"offset": 100_000, "limit": 2})).unwrap();
    assert_eq!(last["total"], 100_001);
    assert_eq!(last["faces"].as_array().unwrap().len(), 1);
    assert_eq!(last["faces"][0]["index"], 100_000);
    assert_eq!(last["hasNext"], false);
    let scanned = s.ignored_faces_index.scanned;
    s.execute("faces.ignored", &json!({"limit": 1})).unwrap();
    assert_eq!(s.ignored_faces_index.scanned, scanned, "paging must not scan the catalog again");
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 2})).unwrap();
    s.execute("faces.ignored", &json!({"limit": 1})).unwrap();
    assert_eq!(s.ignored_faces_index.scanned, scanned, "rating changes no ignored faces");
    assert!(s.execute("faces.ignored", &json!({"offset": 100_001})).unwrap()["faces"].as_array().unwrap().is_empty());
    for params in [json!({"limit": 0}), json!({"limit": 5001}), json!({"limit": -1}), json!({"offset": -1})] {
        assert!(s.execute("faces.ignored", &params).is_err(), "{params}");
    }
}

/// Derived keys follow edits/history/membership and cannot leak across library generations.
#[test]
fn ignored_index_follows_direct_edits_history_and_membership() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Person"))]);
    set_regions(&mut s, b, vec![region(0.1, None)]);
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 0);
    let scanned = s.ignored_faces_index.scanned;
    let params = json!({"faces": [review_face(&mut s, a, 0)]});
    s.execute("faces.ignore", &params).unwrap();
    let page = s.execute("faces.ignored", &json!({})).unwrap();
    assert_eq!(page["total"], 1);
    assert_eq!(page["faces"][0]["name"], "Person");
    assert_eq!(s.ignored_faces_index.scanned, scanned + 1, "only the affected photo is scanned");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 0);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 1);
    s.execute("photo.delete", &json!({"ids": [a.0]})).unwrap();
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 0);
    s.execute("photo.restore", &json!({"ids": [a.0]})).unwrap();
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 1);
    // An unknown revision forces a safe rebuild, not a stale answer.
    s.catalog.revision += 1;
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 1);
    let d = temp("ignored-index-switch");
    s.open_library(&d, false).unwrap();
    assert_eq!(s.execute("faces.ignored", &json!({})).unwrap()["total"], 0);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(d);
}

/// Timings are evidence, not a flaky wall-clock assertion. Scan counts prove warm paging work.
#[test]
fn ignored_index_large_catalog_paging_does_not_rescan_regions() {
    let mut s = Session::with_demo();
    let mut photo = s.catalog.photos().next().unwrap().as_ref().clone();
    photo.meta.regions = vec![region(0.1, None); 5];
    photo.meta.regions[0].kind = RegionKind::IgnoredFace;
    for n in 100..20_100 {
        photo.id = lightcraft_catalog::PhotoId(n);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
    }
    let started = std::time::Instant::now();
    let cold = s.execute("faces.ignored", &json!({"limit": 1000})).unwrap();
    let cold_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cold["total"], 20_000);
    let scanned = s.ignored_faces_index.scanned;
    let started = std::time::Instant::now();
    for offset in (0..20_000).step_by(1000) {
        assert_eq!(s.execute("faces.ignored", &json!({"offset": offset})).unwrap()["faces"].as_array().unwrap().len(), 1000);
    }
    let warm_ms = started.elapsed().as_secs_f64() * 1000.0 / 20.0;
    assert_eq!(s.ignored_faces_index.scanned, scanned);
    println!("Ignored index: 20000 photos/100000 regions; cold page {cold_ms:.3} ms, warm page mean {warm_ms:.3} ms, photos rescanned 0");
}

#[test]
fn unnamed_faces_come_with_look_alikes_together_and_the_name_the_named_ones_suggest() {
    let d = temp("unnamed");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    let c = s.catalog.photos().map(|p| p.id).find(|id| *id != a && *id != b).unwrap();
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None), region(0.7, None)]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None)]);
    set_regions(&mut s, c, vec![region(0.3, None)]);
    // three faces like Ann, two like Bob (unnamed), one unembedded
    let put = |s: &mut Session, id: lightcraft_catalog::PhotoId, x: f64, v: Vec<f32>| s.faces.index.insert(id.0, &region(x, None).rect, v);
    put(&mut s, a, 0.1, unit64(&[(0, 1.0)])); // Ann, named
    put(&mut s, a, 0.5, unit64(&[(1, 1.0)])); // like Bob
    put(&mut s, b, 0.1, unit64(&[(0, 0.97), (2, 0.2)])); // like Ann
    put(&mut s, b, 0.5, unit64(&[(1, 0.98), (2, 0.2)])); // like Bob
    put(&mut s, c, 0.3, unit64(&[(0, 0.95), (3, 0.3)])); // like Ann
    // (a's last face, at 0.7, is not embedded yet)
    let r = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!((r["total"].clone(), r["ordered"].clone(), r["ready"].clone()), (json!(5), json!(true), json!(true)), "{r}");
    let faces = r["faces"].as_array().unwrap();
    let at = |f: &Value| (f["photo"].as_u64().unwrap(), f["index"].as_u64().unwrap());
    let order: Vec<(u64, u64)> = faces.iter().map(at).collect();
    // look-alikes are neighbours: the two like Bob are adjacent, and the three like Ann are adjacent; the unembedded one is last
    let pos = |x: (u64, u64)| order.iter().position(|o| *o == x).unwrap();
    assert_eq!(pos((a.0, 1)).abs_diff(pos((b.0, 1))), 1, "{order:?}");
    assert_eq!(order.last(), Some(&(a.0, 2)), "{order:?}");
    // a face the named ones recognise carries the name they suggest
    let like_ann = faces.iter().find(|f| at(f) == (b.0, 0)).unwrap();
    assert_eq!(like_ann["suggestion"]["name"], "Ann", "{like_ann}");
    assert!(faces.iter().find(|f| at(f) == (b.0, 1)).unwrap()["suggestion"].is_null(), "Bob is nobody the named faces know");
    // each face says which box to show it by; with no scan view it is its own box
    for k in ["x0", "y0", "x1", "y1"] {
        assert!((like_ann["view"][k].as_f64().unwrap() - like_ann["rect"][k].as_f64().unwrap()).abs() < 1e-3, "{like_ann}");
    }
    // a limit cuts the list, not the count
    let r = s.execute("faces.unnamed", &json!({"limit": 2})).unwrap();
    assert_eq!((r["total"].clone(), r["faces"].as_array().unwrap().len()), (json!(5), 2));
    // switched off, the faces are still listed, in photo order, without suggestions
    s.execute("faces.enable", &json!({"enabled": false})).unwrap();
    let r = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!((r["total"].clone(), r["ordered"].clone(), r["ready"].clone()), (json!(5), json!(false), json!(false)));
    assert!(r["faces"].as_array().unwrap().iter().all(|f| f["suggestion"].is_null()));
    for odd in [json!({"limit": 0}), json!({"limit": "x"}), json!({"limit": u64::MAX})] {
        assert!(s.execute("faces.unnamed", &odd).is_ok(), "{odd}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Every face `faces.unnamed` can list (beyond the old 1,500 ordering cap) is placed in look-alike order and gets
/// name suggestions (#6812).
#[test]
fn unnamed_faces_past_1500_are_ordered_and_suggested() {
    let d = temp("unnamed-past-1500");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    let ann = unit64(&[(0, 1.0)]);
    let other = unit64(&[(1, 1.0)]);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    s.faces.index.insert(a.0, &region(0.1, None).rect, ann.clone());
    // 1,501 embedded unnamed faces on `b`: face 0 and the 1,501st both match Ann, while 1..1,500 match nobody.
    let count = 1501_usize;
    let mut regions = Vec::with_capacity(count);
    for i in 0..count {
        let r = region(i as f64 * 0.0005, None);
        let emb = if i == 0 || i == count - 1 { ann.clone() } else { other.clone() };
        s.faces.index.insert(b.0, &r.rect, emb);
        regions.push(r);
    }
    set_regions(&mut s, b, regions);
    let r = s.execute("faces.unnamed", &json!({"limit": 3000})).unwrap();
    assert_eq!((r["total"].clone(), r["ordered"].clone(), r["ready"].clone()), (json!(count), json!(true), json!(true)), "{r}");
    let faces = r["faces"].as_array().unwrap();
    assert_eq!(faces.len(), count);
    let pos = |index: usize| faces.iter().position(|f| f["photo"] == b.0 && f["index"] == index).unwrap();
    assert_eq!(pos(0).abs_diff(pos(count - 1)), 1, "the 1,501st face should sit beside its look-alike");
    let last = &faces[pos(count - 1)];
    assert_eq!(last["suggestion"]["name"], "Ann", "{last}");
    let _ = std::fs::remove_dir_all(&d);
}

/// `scope: "view"` lists the unnamed faces of the photos the view shows (here an album, the person filter aside), as
/// the People view does (#2516); without it every unnamed face in the library. Recently Deleted shows photos out of
/// the library, so there it is the library's faces. An unknown scope is an error.
#[test]
fn unnamed_faces_can_be_those_of_the_photos_the_view_shows() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, None)]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.4, None), region(0.7, Some("Ann"))]);
    let album = s.execute("album.create", &json!({"name": "Shoot"})).unwrap()["id"].clone();
    s.execute("album.addPhotos", &json!({"id": album, "ids": [a.0]})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.filter", &json!({"person": "Ann"})).unwrap();
    let unnamed = |s: &mut Session, p: Value| {
        let r = s.execute("faces.unnamed", &p).unwrap();
        let faces: Vec<u64> = r["faces"].as_array().unwrap().iter().map(|f| f["photo"].as_u64().unwrap()).collect();
        (r["total"].as_u64().unwrap(), faces)
    };
    assert_eq!(unnamed(&mut s, json!({"scope": "view"})), (1, vec![a.0]), "the album's unnamed face");
    assert_eq!(unnamed(&mut s, json!({})).0, 3, "every unnamed face in the library");
    assert_eq!(unnamed(&mut s, json!({"scope": null})).0, 3);
    s.execute("library.source", &json!({"kind": "recentlyDeleted"})).unwrap();
    assert_eq!(unnamed(&mut s, json!({"scope": "view"})).0, 3, "Recently Deleted: the library's faces");
    for odd in [json!({"scope": "nope"}), json!({"scope": "visible"}), json!({"scope": 5})] {
        assert!(s.execute("faces.unnamed", &odd).is_err(), "{odd}");
    }
}

/// The People view's photos follow the session clock when they are chosen by "the last N days" (the filter bar, a smart
/// album shown, or one inside it), as the grid's do: once a photo falls out of that span its unnamed faces leave the
/// scoped list and its people the cards, even when the clock "in the last…" rules read was last set earlier on this
/// thread. Cards or unnamed faces asked first, each binds the clock itself.
#[test]
fn the_people_view_follows_the_clock_of_an_in_the_last_rule() {
    let recent = json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "inLast", "value": 1}]}});
    for by in ["filter", "album", "nested"] {
        for cards_first in [false, true] {
            let mut s = Session::with_demo();
            let (a, _) = two_photos(&s);
            set_regions(&mut s, a, vec![region(0.1, None), region(0.4, Some("Ann"))]);
            let captured = s.catalog.photo(a).unwrap().captured.clone().unwrap();
            let at = |hours: i64| lightcraft_catalog::dates::shift_iso(&captured, hours * 3600).unwrap();
            let now = std::sync::Arc::new(std::sync::Mutex::new(at(23)));
            let clock = now.clone();
            s.clock = Box::new(move || clock.lock().unwrap().clone());
            assert!(!s.people_depends_on_clock(), "no rule asks about the clock");
            if by == "filter" {
                s.execute("library.filter", &recent).unwrap();
            } else {
                let mut album = s.execute("album.createSmart", &json!({"name": "Recent", "rules": recent})).unwrap()["id"].clone();
                if by == "nested" {
                    let rules = json!({"ruleSet": {"rules": [{"field": "album", "op": "is", "value": album}]}});
                    album = s.execute("album.createSmart", &json!({"name": "In Recent", "rules": rules})).unwrap()["id"].clone();
                }
                s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
            }
            assert!(s.people_depends_on_clock(), "{by}: the People view's photos change with the clock");
            let unnamed = |s: &mut Session| s.execute("faces.unnamed", &json!({"scope": "view"})).unwrap()["total"].as_u64().unwrap();
            let names = |s: &Session| s.people_in_view().into_iter().map(|p| p.name).collect::<Vec<_>>();
            // within the day: the photo is shown, and its faces are the People view's
            assert!(s.visible_cloned().contains(&a), "{by}");
            assert_eq!(unnamed(&mut s), 1, "{by}");
            assert_eq!(names(&s), ["Ann"], "{by}");
            // a day and more later, with nothing asked since the clock those rules read was last set
            *now.lock().unwrap() = at(25);
            if cards_first {
                assert!(names(&s).is_empty(), "{by}: the person on the photo left with it");
                assert_eq!(unnamed(&mut s), 0, "{by}: and so did its unnamed face");
            } else {
                assert_eq!(unnamed(&mut s), 0, "{by}: the photo's unnamed face left with it");
                assert!(names(&s).is_empty(), "{by}: and so did the person on it");
            }
            assert!(!s.visible_cloned().contains(&a), "{by}: as it left the grid");
        }
    }
}

#[test]
fn naming_a_face_does_not_wait_for_the_unnamed_faces_to_be_put_in_order_again() {
    let d = temp("unnamed-bg");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.4, None), region(0.7, None)]);
    for (id, x, v) in [
        (a, 0.1, vec![(0, 1.0)]),
        (a, 0.5, vec![(1, 1.0)]),
        (b, 0.1, vec![(0, 0.97), (2, 0.2)]),
        (b, 0.4, vec![(1, 0.98), (2, 0.2)]),
        (b, 0.7, vec![(0, 0.95), (3, 0.3)]),
    ] {
        s.faces.index.insert(id.0, &region(x, None).rect, unit64(&v));
    }
    let listed = |r: &Value| -> Vec<(u64, u64, Option<String>)> {
        let faces = r["faces"].as_array().unwrap().iter();
        faces.map(|f| (f["photo"].as_u64().unwrap(), f["index"].as_u64().unwrap(), f["suggestion"]["name"].as_str().map(str::to_string))).collect()
    };
    let before = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(before["ordering"], false, "a caller that does not say otherwise gets the finished order");
    assert!(listed(&before).contains(&(b.0, 0, Some("Ann".into()))), "{before}");

    // from here on no run can finish
    let hold = s.faces.arrange.hold.clone();
    let held = hold.lock().unwrap();
    s.execute("faces.nameFaces", &json!({"faces": [{"photo": a.0, "index": 1}], "name": "Bob"})).unwrap();
    let meanwhile = s.execute("faces.unnamed", &json!({"wait": false})).unwrap();
    assert_eq!((meanwhile["ordering"].clone(), meanwhile["ordered"].clone(), meanwhile["total"].clone()), (json!(true), json!(true), json!(3)));
    let mut rest = listed(&before);
    rest.retain(|f| (f.0, f.1) != (a.0, 1));
    assert_eq!(listed(&meanwhile), rest, "the others stay as they were");
    // a name nobody has any more is not offered, though the last finished order has it
    s.execute("faces.nameFaces", &json!({"faces": [{"photo": a.0, "index": 0}], "name": "Anna"})).unwrap();
    let renamed = s.execute("faces.unnamed", &json!({"wait": false})).unwrap();
    assert!(listed(&renamed).iter().all(|f| f.2.is_none()), "{renamed}");

    drop(held);
    let after = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(after["ordering"], false);
    assert!(listed(&after).contains(&(b.0, 0, Some("Anna".into()))) && listed(&after).contains(&(b.0, 1, Some("Bob".into()))), "{after}");
    // asked again with nothing changed, no run is started
    let done = s.faces.arrange.ended;
    assert_eq!(s.execute("faces.unnamed", &json!({"wait": false})).unwrap(), after);
    assert!(s.faces.arrange.ended == done && !s.faces.arrange.is_running());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_pending_order_does_not_suggest_a_name_using_an_ignored_exemplar() {
    let d = temp("unnamed-ignored-exemplar");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    let matching = region(0.1, Some("Ann"));
    let other = region(0.6, Some("Ann"));
    let unnamed = region(0.1, None);
    s.faces.index.insert(a.0, &matching.rect, unit64(&[(0, 1.0)]));
    s.faces.index.insert(a.0, &other.rect, unit64(&[(1, 1.0)]));
    s.faces.index.insert(b.0, &unnamed.rect, unit64(&[(0, 1.0)]));
    set_regions(&mut s, a, vec![matching, other]);
    set_regions(&mut s, b, vec![unnamed]);
    let name = |r: &Value| r["faces"][0]["suggestion"]["name"].as_str().map(str::to_string);
    let before = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(name(&before).as_deref(), Some("Ann"), "{before}");

    let reviewed = review_face(&mut s, a, 0);
    let hold = s.faces.arrange.hold.clone();
    let held = hold.lock().unwrap();
    s.execute("faces.ignore", &json!({"faces": [reviewed]})).unwrap();
    let meanwhile = s.execute("faces.unnamed", &json!({"wait": false})).unwrap();
    assert_eq!((meanwhile["ordered"].clone(), meanwhile["ordering"].clone()), (json!(true), json!(true)));
    assert_eq!(name(&meanwhile), None, "the old suggestion used the ignored face: {meanwhile}");
    drop(held);
    let after = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(name(&after), None, "the other exemplar alone does not suggest Ann: {after}");
    s.execute("edit.undo", &json!({})).unwrap();
    let restored = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(name(&restored).as_deref(), Some("Ann"), "{restored}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_pump_goes_on_saying_how_the_order_of_the_unnamed_faces_is_doing_while_the_scan_is_off() {
    let d = temp("unnamed-off");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.1, None)]);
    s.faces.index.insert(a.0, &region(0.1, None).rect, unit64(&[(0, 1.0)]));
    s.faces.index.insert(b.0, &region(0.1, None).rect, unit64(&[(0, 0.97), (2, 0.2)]));
    // an order is started and cannot finish yet
    let hold = s.faces.arrange.hold.clone();
    let held = hold.lock().unwrap();
    assert_eq!(s.execute("faces.unnamed", &json!({"wait": false})).unwrap()["ordering"], true);
    let before = s.faces.arrange.ended;
    s.execute("faces.enable", &json!({"enabled": false})).unwrap();
    let off = s.execute("faces.pump", &json!({})).unwrap();
    assert_eq!((off["active"].clone(), off["ordering"].clone(), off["ordersDone"].clone()), (json!(false), json!(true), json!(before)), "{off}");
    drop(held);
    // it finishes with the scan still off, and the pump says so: whoever waits for the order hears of it
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let v = s.execute("faces.pump", &json!({})).unwrap();
        if v["ordersDone"].as_u64() > Some(before) {
            assert_eq!((v["active"].clone(), v["ordering"].clone()), (json!(false), json!(false)), "{v}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the order never finished: {v}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_older_order_does_not_offer_a_name_only_a_pet_region_has() {
    let d = temp("unnamed-pet");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.1, None)]);
    s.faces.index.insert(a.0, &region(0.1, None).rect, unit64(&[(0, 1.0)]));
    s.faces.index.insert(b.0, &region(0.1, None).rect, unit64(&[(0, 0.97), (2, 0.2)]));
    let offered = |r: &Value| r["faces"][0]["suggestion"]["name"].as_str().map(str::to_string);
    let before = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(offered(&before).as_deref(), Some("Ann"), "{before}");

    s.faces.arrange.fail_next = true;
    let mut pet = region(0.6, Some("Ann"));
    pet.kind = RegionKind::Pet;
    set_regions(&mut s, a, vec![region(0.1, Some("Anna")), pet]);
    let failed = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(offered(&failed), None, "no face is named Ann any more: {failed}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_order_kept_after_a_failed_run_does_not_offer_a_name_nobody_has_any_more() {
    let d = temp("unnamed-failed");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    // (a pet with the person's name is not that person: it does not keep the name on offer)
    let mut pet = region(0.6, Some("Ann"));
    pet.kind = RegionKind::Pet;
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), pet]);
    set_regions(&mut s, b, vec![region(0.1, None)]);
    s.faces.index.insert(a.0, &region(0.1, None).rect, unit64(&[(0, 1.0)]));
    s.faces.index.insert(b.0, &region(0.1, None).rect, unit64(&[(0, 0.97), (2, 0.2)]));
    let offered = |r: &Value| r["faces"][0]["suggestion"]["name"].as_str().map(str::to_string);
    let before = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!(offered(&before).as_deref(), Some("Ann"), "{before}");

    s.faces.arrange.fail_next = true;
    s.execute("faces.nameFaces", &json!({"faces": [{"photo": a.0, "index": 0}], "name": "Anna"})).unwrap();
    let failed = s.execute("faces.unnamed", &json!({})).unwrap();
    assert_eq!((failed["total"].clone(), failed["ordering"].clone()), (json!(1), json!(false)), "the face is listed and nothing is on its way");
    assert_eq!(offered(&failed), None, "{failed}");
    // nothing is tried again until something changes
    let done = s.faces.arrange.ended;
    assert_eq!(s.execute("faces.unnamed", &json!({"wait": false})).unwrap(), failed);
    assert!(s.faces.arrange.ended == done && !s.faces.arrange.is_running());
    // the next change starts a run, and its order has the new name
    set_regions(&mut s, a, vec![region(0.1, Some("Anna")), region(0.8, None)]);
    let after = s.execute("faces.unnamed", &json!({})).unwrap();
    assert!(after["faces"].as_array().unwrap().iter().any(|f| f["suggestion"]["name"] == "Anna"), "{after}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn every_scanned_face_is_shown_by_the_same_kind_of_box() {
    let d = temp("view");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, _) = two_photos(&s);
    // a loosely drawn box (from some other tool) and the detector's tighter box of the same face
    let loose = lightcraft_geom::Rect { x0: 0.2, y0: 0.1, x1: 0.8, y1: 0.9 };
    let tight = lightcraft_geom::Rect { x0: 0.35, y0: 0.25, x1: 0.65, y1: 0.65 };
    let mut meta = s.catalog.photo(a).unwrap().meta.clone();
    meta.regions = vec![Region { rect: loose, kind: RegionKind::Face, name: Some("Ann".into()), description: None }];
    s.commit("setup", Op::SetMeta { id: a, meta: Box::new(meta) }).unwrap();
    // before the scan has looked at it, the face is shown by its own box
    assert_eq!(s.face_view(a, loose), loose);
    s.faces.index.insert_with_view(a.0, &loose, unit64(&[(0, 1.0)]), &tight);
    let shown = s.face_view(a, loose);
    assert!((shown.x0 - tight.x0).abs() < 1e-3 && (shown.y1 - tight.y1).abs() < 1e-3, "shown by the detector's box once known: {shown:?}");
    // a face nobody has looked at, or in another photo, is shown by its own box
    let other = lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 };
    assert_eq!(s.face_view(a, other), other);
    // the page of the person uses it too
    let r = s.execute("faces.person", &json!({"name": "Ann"})).unwrap();
    let view = &r["confirmed"][0]["view"];
    assert!((view["x0"].as_f64().unwrap() - tight.x0).abs() < 1e-3, "{r}");
    // and it survives a restart: the index file keeps it beside the embedding
    let (tag, path) = (s.faces.index.tag.clone(), d.join("view-cache.bin"));
    let mut written = crate::faces_index::Index::default();
    written.reset(&tag, 64, Some(path.clone()));
    written.insert_with_view(a.0, &loose, unit64(&[(0, 1.0)]), &tight);
    written.save().unwrap();
    drop(written);
    let mut again = crate::faces_index::Index::default();
    again.reset(&tag, 64, Some(path));
    let v = again.view(a.0, &loose).expect("the face is remembered");
    assert!((v.x0 - tight.x0).abs() < 1e-3 && (v.y0 - tight.y0).abs() < 1e-3, "{v:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn face_scan_row_follows_pending_photos() {
    let d = temp("activity");
    // The activity row needs real background embedding, not full 24 MP demo renders.
    let (mut s, _) = fresh_library(&d, 64);
    let (a, b, _) = import_three_photos(&mut s, &d);
    set_regions(&mut s, a, vec![region(0.1, None), region(0.5, None)]);
    set_regions(&mut s, b, vec![region(0.3, None)]);
    let faces_rows = |s: &Session| s.activity.list().into_iter().filter(|t| t.kind == "faces").collect::<Vec<_>>();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let (mut last, mut shown) = (json!(null), false);
    while std::time::Instant::now() < deadline {
        last = s.execute("faces.pump", &json!({})).unwrap();
        let rows = faces_rows(&s);
        if last["pendingPhotos"].as_u64().unwrap_or(0) > 0 {
            // while photos are left: one row, not cancellable, its whole the most photos left at once
            assert_eq!(rows.len(), 1, "{last}");
            assert_eq!((rows[0].label.as_str(), rows[0].cancellable), ("Finding faces", false));
            assert_eq!(rows[0].total, last["peak"].as_u64().unwrap(), "{last}");
            assert_eq!(rows[0].done, rows[0].total - last["pendingPhotos"].as_u64().unwrap());
            shown = true;
        }
        if last["active"] == true && last["pendingPhotos"] == 0 && last["indexedFaces"] == 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(shown, "the scan never showed a row: {last}");
    assert_eq!((last["pendingPhotos"].clone(), last["peak"].clone()), (json!(0), json!(0)), "{last}");
    assert!(faces_rows(&s).is_empty(), "the row goes when the scan is done");
    let _ = std::fs::remove_dir_all(&d);
}

fn face_names(s: &Session, id: PhotoId) -> Vec<Option<String>> {
    s.catalog.photo(id).unwrap().meta.regions.iter().map(|r| r.name.clone()).collect()
}

/// Every in-library spelling of a person becomes the exact new name, including a change of case only,
/// and a person filter follows it. One undo step puts the old names back.
#[test]
fn rename_person_rewrites_every_spelling_and_undoes() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, Some("  ANN  ")), region(0.7, Some("Rex"))]);
    let mut pet = region(0.2, Some("Ann"));
    pet.kind = RegionKind::Pet;
    set_regions(&mut s, b, vec![region(0.3, Some("ann")), pet]);
    s.execute("library.filter", &json!({"person": "ANN"})).unwrap();
    let undo = s.undo.len();
    let r = s.execute("faces.renamePerson", &json!({"from": "  ann ", "to": "  Ada  "})).unwrap();
    assert_eq!((r["faces"].clone(), r["photos"].clone(), r["to"].clone(), r["merged"].clone()), (json!(3), json!(2), json!("Ada"), json!(false)));
    assert_eq!(face_names(&s, a), vec![Some("Ada".into()), Some("Ada".into()), Some("Rex".into())]);
    assert_eq!(face_names(&s, b)[0], Some("Ada".into()));
    assert_eq!(face_names(&s, b)[1], Some("Ann".into()), "a pet is not a person");
    assert_eq!(s.catalog.people().iter().find(|p| p.name.eq_ignore_ascii_case("ada")).map(|p| p.name.as_str()), Some("Ada"));
    assert_eq!(s.filter.person.as_deref(), Some("Ada"));
    assert_eq!(s.undo.len(), undo + 1);
    assert_eq!(s.undo.last().map(|u| u.label.as_str()), Some("Rename Person"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(face_names(&s, a), vec![Some("Ann".into()), Some("  ANN  ".into()), Some("Rex".into())]);
    assert_eq!(face_names(&s, b)[0], Some("ann".into()));
}

/// `faces.people` lists the People view's cards with the most photos first, or A to Z whatever the capitals.
#[test]
fn faces_people_lists_the_cards_by_photos_or_by_name() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    // zoe is in both photos, so she leads by photos; her small z checks that capitals are ignored by name
    set_regions(&mut s, a, vec![region(0.1, Some("zoe")), region(0.5, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.1, Some("zoe")), region(0.5, Some("Bob"))]);
    let names = |r: &Value| r["people"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let by_photos = s.execute("faces.people", &json!({})).unwrap();
    assert_eq!(names(&by_photos).first().map(String::as_str), Some("zoe"), "{by_photos}");
    assert_eq!(by_photos["people"][0]["photos"], 2);
    let by_name = s.execute("faces.people", &json!({"sort": "name"})).unwrap();
    assert_eq!(names(&by_name), ["Ann", "Bob", "zoe"], "{by_name}");
    assert!(s.execute("faces.people", &json!({"sort": "age"})).is_err(), "an unknown sort is refused, not ignored");
}

#[test]
fn faces_people_pages_can_be_retried_and_reject_a_changed_list() {
    let mut s = Session::with_demo();
    assert_eq!(s.execute("faces.people", &json!({})).unwrap(), json!({"people": [], "total": 0, "nextCursor": null}));
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("zoe")), region(0.5, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.1, Some("zoe")), region(0.5, Some("Bob"))]);
    for sort in ["photos", "name"] {
        let all = s.execute("faces.people", &json!({"sort": sort})).unwrap();
        let first = s.execute("faces.people", &json!({"sort": sort, "limit": 1})).unwrap();
        let params = json!({"sort": sort, "cursor": first["nextCursor"], "limit": 2});
        let last = s.execute("faces.people", &params).unwrap();
        assert_eq!(s.execute("faces.people", &params).unwrap(), last, "a retry returns the same page");
        assert!(last["nextCursor"].is_null(), "exactly two cards remained");
        assert_eq!(first["total"], last["total"]);
        let cards: Vec<_> = first["people"].as_array().unwrap().iter().chain(last["people"].as_array().unwrap()).cloned().collect();
        assert_eq!(json!(cards), all["people"]);
    }
    let first = s.execute("faces.people", &json!({"limit": 1})).unwrap();
    let next = json!({"cursor": first["nextCursor"]});
    assert!(s.execute("faces.people", &json!({"sort": "name", "cursor": first["nextCursor"]})).is_err());
    for limit in [json!(0), json!(-1), json!(1.5), json!("1")] {
        assert!(s.execute("faces.people", &json!({"limit": limit})).is_err());
    }
    assert!(s.execute("faces.people", &json!({"cursor": ""})).is_err());
    let mut other = Session::with_demo();
    let (other_a, other_b) = two_photos(&other);
    set_regions(&mut other, other_a, vec![region(0.1, Some("zoe")), region(0.5, Some("Ann"))]);
    set_regions(&mut other, other_b, vec![region(0.1, Some("zoe")), region(0.5, Some("Bob"))]);
    assert!(other.execute("faces.people", &next).is_err(), "a cursor from another in-memory library is refused");
    set_regions(&mut s, b, vec![region(0.1, Some("Ada")), region(0.5, Some("Bob"))]);
    assert!(s.execute("faces.people", &next).is_err(), "a changed list must start over");
}

#[test]
fn faces_people_can_continue_after_a_name_that_exceeds_the_page_budget() {
    let mut s = Session::with_demo();
    let (a, _) = two_photos(&s);
    // The first chunk's byte limit falls inside `é`. The controls expand to six bytes each on the wire.
    let name = format!("{}é{}A", "A".repeat((1 << 20) - 1), "\u{0001}".repeat(1 << 20));
    set_regions(&mut s, a, vec![region(0.1, Some(&name)), region(0.5, Some("Zoe"))]);
    let first = s.execute("faces.people", &json!({"sort": "name", "limit": 1})).unwrap();
    let cards = first["people"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    assert!(cards[0]["name"].is_null());
    let name_cursor = cards[0]["nameCursor"].as_str().unwrap();
    let fetch = |cursor: &Value| json!({"sort": "name", "cursor": cursor});
    let last = s.execute("faces.people", &fetch(&first["nextCursor"])).unwrap();
    assert_eq!(last["people"][0]["name"], "Zoe");
    assert!(last["nextCursor"].is_null());

    let (prefix, _) = name_cursor.rsplit_once(':').unwrap();
    for invalid in [format!("{prefix}:{}", 1 << 20), format!("{prefix}:{}", name.len())] {
        assert!(s.execute("faces.people", &fetch(&json!(invalid))).is_err());
    }
    let mut cursor = json!(name_cursor);
    let mut fetched = String::new();
    while !cursor.is_null() {
        let part = s.execute("faces.people", &fetch(&cursor)).unwrap();
        let text = part["namePart"].as_str().unwrap();
        assert!(!text.is_empty());
        fetched.push_str(text);
        assert!(name.starts_with(&fetched), "name chunks must advance in order");
        cursor = part["nextCursor"].clone();
    }
    assert!(fetched == name, "the name must survive paging in full");
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, Some("Zoe"))]);
    assert!(s.execute("faces.people", &fetch(&json!(name_cursor))).is_err());
}

/// Renaming onto someone else is refused until merge is asked for; then one undo step restores both people.
#[test]
fn rename_person_refuses_a_merge_until_it_is_asked_for() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.3, Some("Bea"))]);
    let before = (face_names(&s, a), face_names(&s, b), s.undo.len());
    let err = s.execute("faces.renamePerson", &json!({"from": "Ann", "to": "Bea"})).unwrap_err();
    assert!(err.to_string().contains("already another person"), "{err}");
    assert_eq!((face_names(&s, a), face_names(&s, b), s.undo.len()), before, "a refusal changes nothing");
    let r = s.execute("faces.renamePerson", &json!({"from": "Ann", "to": "Bea", "merge": true})).unwrap();
    assert_eq!(r["merged"], true);
    assert_eq!(s.undo.last().map(|u| u.label.as_str()), Some("Merge People"));
    let names: Vec<String> = s.catalog.people().into_iter().map(|p| p.name).collect();
    assert_eq!(names, vec!["Bea".to_string()]);
    s.execute("edit.undo", &json!({})).unwrap();
    let mut names: Vec<String> = s.catalog.people().into_iter().map(|p| p.name).collect();
    names.sort();
    assert_eq!(names, vec!["Ann".to_string(), "Bea".to_string()]);
}

/// More faces than `faces.person` lists are still renamed. A bad call, a missing person, or a name that
/// is already exact changes nothing, and deleted or only-browsed photos are not part of the person.
#[test]
fn rename_person_covers_more_than_the_person_query_and_rejects_bad_input() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    let undo = s.undo.len();
    for p in [
        json!({}),
        json!({"from": "Ann"}),
        json!({"from": "  ", "to": "Ada"}),
        json!({"from": 1, "to": "Ada"}),
        json!({"from": "Ann", "to": ""}),
        json!({"from": "Ann", "to": 5}),
        json!({"from": "Ann", "to": "a\u{7}b"}),
        json!({"from": "Ann", "to": "x".repeat(201)}),
        json!({"from": "Nobody", "to": "Ada"}),
        json!({"from": "Ann", "to": "Ann"}),
    ] {
        let err = s.execute("faces.renamePerson", &p).unwrap_err();
        assert!(s.undo.len() == undo, "{p} changed the catalog: {err}");
    }
    assert_eq!(face_names(&s, a), vec![Some("Ann".into())]);
    let regions: Vec<_> = (0..5001).map(|i| region(0.1, Some(if i == 0 { "ANN" } else { "Ann" }))).collect();
    set_regions(&mut s, a, regions);
    set_regions(&mut s, b, vec![region(0.2, Some("Ann"))]);
    s.commit("delete", Op::SetDeleted { id: b, deleted: true, deleted_at: None }).unwrap();
    let listed = s.execute("faces.person", &json!({"name": "Ann"})).unwrap();
    assert_eq!((listed["total"].clone(), listed["confirmed"].as_array().unwrap().len()), (json!(5001), 5000));
    let r = s.execute("faces.renamePerson", &json!({"from": "ann", "to": "Ada"})).unwrap();
    assert_eq!((r["faces"].clone(), r["photos"].clone()), (json!(5001), json!(1)), "the deleted photo is left alone");
    assert!(s.catalog.photo(a).unwrap().meta.regions.iter().all(|r| r.name.as_deref() == Some("Ada")));
    assert_eq!(s.catalog.photo(b).unwrap().meta.regions[0].name.as_deref(), Some("Ann"));
    let local = s.catalog.photos().map(|p| p.id).find(|id| *id != a && *id != b).unwrap();
    set_regions(&mut s, local, vec![region(0.1, Some("Ada"))]);
    s.commit("browse", Op::SetLocal { id: local, local: true }).unwrap();
    let r = s.execute("faces.renamePerson", &json!({"from": "Ada", "to": "Bea"})).unwrap();
    assert_eq!(r["photos"], 1, "the browsed photo is not another person and is not renamed");
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].name.as_deref(), Some("Bea"));
    assert_eq!(s.catalog.photo(local).unwrap().meta.regions[0].name.as_deref(), Some("Ada"));
}

/// Retained assignments follow renames and merges while their regions remain ignored.
#[test]
fn ignored_assignments_follow_person_renames_and_merges_without_restoring_faces() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann"))]);
    set_regions(&mut s, b, vec![region(0.1, Some("Ann")), region(0.5, Some("Bea"))]);
    let face = json!([review_face(&mut s, a, 0)]);
    s.execute("faces.ignore", &json!({"faces": face})).unwrap();
    s.execute("faces.renamePerson", &json!({"from": "Ann", "to": "Ada"})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].kind, RegionKind::IgnoredFace);
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].name.as_deref(), Some("Ada"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].name.as_deref(), Some("Ann"));
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(s.execute("faces.renamePerson", &json!({"from": "Ada", "to": "Bea"})).is_err());
    s.execute("faces.renamePerson", &json!({"from": "Ada", "to": "Bea", "merge": true})).unwrap();
    assert!(s.execute("faces.ignore", &json!({"faces": face, "ignored": false})).is_err());
    let face = json!([review_face(&mut s, a, 0)]);
    s.execute("faces.ignore", &json!({"faces": face, "ignored": false})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].name.as_deref(), Some("Bea"));
    assert_eq!(s.catalog.photo(a).unwrap().meta.regions[0].kind, RegionKind::Face);
}

/// Issue #5680: Convert to DNG records the DNG's size on the photo and its virtual copies, but the pixels are the raw's:
/// their faces and the record that they were searched stay through the conversion, Undo and Redo, also when no content
/// hash is on record (a raw a Lightroom catalog listed while it was offline).
#[test]
fn converting_to_dng_keeps_the_faces() {
    for hashed in [true, false] {
        let d = temp(if hashed { "todng-hashed" } else { "todng-hashless" });
        let raw = d.join("shot.dng");
        std::fs::write(&raw, super::xmp::synthetic_dng_with(None, Default::default())).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        // catalogued as a NEF, so Convert to DNG takes it
        let source = lightcraft_catalog::Source::File { path: raw.to_string_lossy().into() };
        s.catalog.apply(Op::Relink { id, file_name: "shot.dng".into(), source, format: Some("NEF".into()), kind: None }).unwrap();
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let copy = PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
        let rect = Rect { x0: 0.2, y0: 0.2, x1: 0.4, y1: 0.4 };
        for p in [id, copy] {
            if !hashed {
                let ph = s.catalog.photo(p).unwrap().clone();
                let content_hash = None;
                let (preview_only, preview_checked) = (ph.preview_only.clone(), ph.preview_checked.clone());
                let (width, height, file_size) = (ph.width, ph.height, ph.file_size);
                s.catalog.apply(Op::SetContent { id: p, width, height, file_size, content_hash, preview_only, preview_checked }).unwrap();
            }
            s.faces.index.insert(p.0, &rect, vec![1.0; 64]);
            s.faces.scanned.insert(p.0);
        }
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let raw_size = s.catalog.photo(id).unwrap().file_size;
        let r = s.execute("photo.convertToDng", &json!({})).unwrap();
        assert_eq!(r["converted"].as_array().map(Vec::len), Some(1), "{r}");
        assert_ne!(s.catalog.photo(id).unwrap().file_size, raw_size, "the DNG's size is recorded: a content update was made");
        let kept = |s: &Session, after: &str| {
            for p in [id, copy] {
                let kept = s.faces.index.get(p.0, &rect).is_some() && s.faces.scanned.contains(p.0);
                assert!(kept, "hashed {hashed}, after {after}: photo {} keeps its faces and isn't searched again", p.0);
            }
        };
        kept(&s, "the conversion");
        for (step, back_on_raw) in [("edit.undo", true), ("edit.redo", false)] {
            s.execute(step, &json!({})).unwrap();
            assert_eq!(s.catalog.photo(id).unwrap().file_size == raw_size, back_on_raw, "{step} took effect");
            kept(&s, step);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A face that looks like a person but even more like someone else already named (two people who look alike) is not offered
/// on that person's page: it is offered on the other one's. A face about as much like both is offered to neither.
#[test]
fn a_face_that_looks_more_like_someone_else_is_offered_to_them_only() {
    let d = temp("elsewhere");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Paul")), region(0.5, Some("Paul Jr"))]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None)]);
    let unit = |parts: &[(usize, f32)]| {
        let mut v = vec![0.0f32; 64];
        for (i, x) in parts {
            v[*i] = *x;
        }
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect::<Vec<f32>>()
    };
    // Paul and Paul Jr look alike; the first unnamed face is Paul Jr's, the second Paul's
    let (paul, junior) = (unit(&[(0, 1.0), (1, 0.6)]), unit(&[(0, 0.6), (1, 1.0)]));
    let (like_junior, like_paul) = (unit(&[(0, 0.55), (1, 1.0)]), unit(&[(0, 1.0), (1, 0.55)]));
    for (id, x, v) in [(a, 0.1, paul), (a, 0.5, junior), (b, 0.1, like_junior), (b, 0.5, like_paul)] {
        s.faces.index.insert(id.0, &region(x, None).rect, v);
    }
    let more = |s: &mut Session, name: &str| -> Vec<u64> {
        let r = s.execute("faces.person", &json!({"name": name})).unwrap();
        r["more"].as_array().unwrap().iter().map(|f| f["index"].as_u64().unwrap()).collect()
    };
    assert_eq!(more(&mut s, "Paul"), vec![1], "Paul Jr's face, alike enough to pass the bar, is not offered to Paul");
    assert_eq!(more(&mut s, "Paul Jr"), vec![0]);
    // a poor face, about as much like both, is offered to neither (it would fill both pages)
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None), region(0.7, None)]);
    s.faces.index.insert(b.0, &region(0.7, None).rect, unit(&[(0, 1.0), (1, 0.97)]));
    assert_eq!(more(&mut s, "Paul"), vec![1]);
    assert_eq!(more(&mut s, "Paul Jr"), vec![0]);
    // someone else is judged like anyone, by the mean of their closest faces: Zed has one face even more like this one
    // than Paul's and one nothing like it, so the face is still Paul's (judged by Zed's best face alone, it would be Zed's)
    let near = unit(&[(0, 1.0), (1, 0.6), (2, 0.3)]);
    let (zed_close, zed_far) = (unit(&[(0, 1.0), (1, 0.6), (2, 0.35)]), unit(&[(3, 1.0)]));
    set_regions(&mut s, a, vec![region(0.1, Some("Paul")), region(0.5, Some("Paul Jr")), region(0.7, Some("Zed")), region(0.75, Some("Zed"))]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None), region(0.7, None), region(0.3, None)]);
    for (id, x, v) in [(a, 0.7, zed_close), (a, 0.75, zed_far), (b, 0.3, near)] {
        s.faces.index.insert(id.0, &region(x, None).rect, v);
    }
    assert_eq!(more(&mut s, "Paul"), vec![1, 3], "Zed's mean is far below Paul's score");
    // with one face per match, Zed is judged by that close face alone, and both faces like Paul's look more like Zed's
    s.execute("faces.matching", &json!({"topFaces": 1})).unwrap();
    assert_eq!(more(&mut s, "Paul"), Vec::<u64>::new(), "the count chosen in Settings judges someone else too");
    s.execute("faces.matching", &json!({"topFaces": null})).unwrap();
    assert_eq!(more(&mut s, "Paul"), vec![1, 3]);
    let _ = std::fs::remove_dir_all(&d);
}

/// With Ignore a person's odd faces on, a face of a person far from their average face (from behind, someone else named
/// by mistake) does not bring its look-alikes onto their page: every back of a head looks like every other.
#[test]
fn a_persons_odd_face_brings_no_look_alikes() {
    let d = temp("odd");
    let (mut s, _) = setup(&d, 64);
    s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
    let (a, b) = two_photos(&s);
    let named = |x: f64| region(x, Some("Ann"));
    set_regions(&mut s, a, vec![named(0.0), named(0.2), named(0.4), named(0.6), named(0.7)]);
    set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None)]);
    let unit = |parts: &[(usize, f32)]| {
        let mut v = vec![0.0f32; 64];
        for (i, x) in parts {
            v[*i] = *x;
        }
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect::<Vec<f32>>()
    };
    // four faces of Ann, one from behind; and two unnamed faces: another one of her, and another back of a head
    for (id, x, v) in [
        (a, 0.0, unit(&[(0, 1.0)])),
        (a, 0.2, unit(&[(0, 1.0), (1, 0.1)])),
        (a, 0.4, unit(&[(0, 1.0), (2, 0.1)])),
        (a, 0.6, unit(&[(5, 1.0)])),
        (a, 0.7, unit(&[(0, 1.0), (4, 0.1)])),
        (b, 0.1, unit(&[(0, 1.0), (3, 0.2)])),
        (b, 0.5, unit(&[(5, 1.0), (6, 0.1)])),
    ] {
        s.faces.index.insert(id.0, &region(x, None).rect, v);
    }
    let more = |s: &mut Session| -> Vec<u64> {
        let r = s.execute("faces.person", &json!({"name": "Ann"})).unwrap();
        r["more"].as_array().unwrap().iter().map(|f| f["index"].as_u64().unwrap()).collect()
    };
    // off by default: every face of hers counts, the back of a head too
    assert_eq!(more(&mut s), vec![0, 1]);
    // Settings ▸ Faces ▸ Ignore a person's odd faces
    assert_eq!(s.execute("faces.matching", &json!({"skipOdd": true})).unwrap()["skipOdd"], true);
    assert_eq!(more(&mut s), vec![0], "her face, not the other back of a head");
    assert_eq!(s.execute("faces.matching", &json!({"skipOdd": false})).unwrap()["skipOdd"], false);
    assert_eq!(more(&mut s), vec![0, 1]);
    let _ = std::fs::remove_dir_all(&d);
}
