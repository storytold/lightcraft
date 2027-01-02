//! Photo Merge through the command layer: synthetic brackets / panorama views on disk → merged
//! DNG next to the sources → imported, selected, Auto Settings / auto crop applied.

use serde_json::json;

use crate::Session;
use crate::merge::MIN_PANORAMA_MEGAPIXELS;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-merge-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn import(s: &mut Session, paths: Vec<String>) -> Vec<u64> {
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect()
}

#[test]
fn hdr_merge_command_creates_and_imports_a_dng() {
    let dir = temp_dir("hdr");
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    assert_eq!(ids.len(), 3);
    // preview: rendered PNG, nothing added
    let png = dir.join("preview.png");
    let pv = s.execute("merge.hdr", &json!({"ids": ids, "deghost": "medium", "preview": true, "showOverlay": true, "previewPath": png})).unwrap();
    assert!(png.exists() && pv["previewSize"][0].as_u64().unwrap() > 100, "{pv}");
    assert_eq!(s.catalog.photos().count(), 3);
    let ev: Vec<f64> = pv["ev"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert!((ev[0] + 2.0).abs() < 0.1 && (ev[2] - 2.0).abs() < 0.1, "{ev:?}");
    // full merge
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true, "stack": true})).unwrap();
    let path = r["path"].as_str().unwrap();
    assert!(path.ends_with("IMG_0-HDR.dng"), "{path}");
    assert_eq!(r["reused"].as_bool(), Some(false));
    let id = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!((p.width, p.height), (480, 320));
    assert_eq!(p.kind, lightcraft_catalog::MediaKind::Raw);
    assert_eq!(s.selection.active, Some(id));
    let d = s.develop_of(id).unwrap();
    assert!(d.light.exposure != 0.0 || d.light.highlights != 0.0, "auto settings applied");
    let img = s.render_now(id, 256, 256).unwrap();
    assert_eq!(img.image.width, 256);
    // Create Stack: the result tops a collapsed stack of its sources, so the grid shows the result
    let st = s.catalog.stack_of(id).expect("merge result stacked").clone();
    assert_eq!(st.top(), id);
    assert_eq!(st.photos[1..].iter().map(|p| p.0).collect::<Vec<_>>(), ids);
    assert!(st.collapsed);
    assert_eq!(s.visible_cloned(), vec![id]);
    // A repeated deterministic merge reuses the existing content instead of publishing an
    // unimported uniquely named orphan.
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.73})).unwrap();
    let edited = s.develop_of(id).unwrap().as_ref().clone();
    let stack_before = s.catalog.stack_of(id).unwrap().clone();
    let undo_before = s.undo.len();
    let r2 = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true, "stack": true})).unwrap();
    assert_eq!(r2["id"].as_u64(), Some(id.0));
    assert_eq!(r2["reused"].as_bool(), Some(true));
    assert_eq!(r2["path"].as_str(), Some(path));
    assert!(!dir.join("IMG_0-HDR-2.dng").exists(), "duplicate merge left an orphan");
    assert_eq!(s.catalog.photos().count(), 4);
    assert_eq!(s.undo.len(), undo_before, "reusing merge content added an undo step");
    assert_eq!(s.develop_of(id).unwrap().as_ref(), &edited, "reusing merge content changed edits");
    assert_eq!(s.catalog.stack_of(id), Some(&stack_before), "reusing merge content changed stack");
    // the type filter finds merge results (and only them)
    s.execute("library.filter", &json!({"merged": "hdr"})).unwrap();
    let found: std::collections::HashSet<_> = s.catalog.query(&s.filter, &Default::default()).into_iter().collect();
    assert_eq!(found, [id].into_iter().collect());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An HDR merge keeps the reference frame's lens corrections. The sources carry an off-centre `WarpRectilinear` and
/// `FixVignetteRadial` for their active area and have a default crop; the merged DNG must give "Enable Profile
/// Corrections" the same correction as the reference photo, upright and for a vertical bracket (whose DNG keeps the
/// pixels unturned).
#[test]
fn hdr_merge_keeps_the_reference_frames_lens_corrections() {
    use lightcraft_geom::{Orientation, Point};
    use lightcraft_pipeline::optics::{embedded_vignette_gain, embedded_warp};
    use lightcraft_raw::Opcode;
    for orientation in [Orientation::Normal, Orientation::Rotate90] {
        let dir = temp_dir(&format!("hdr-lens-{orientation:?}"));
        let mut paths = Vec::new();
        for (i, b) in lightcraft_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
            let mut raw = lightcraft_raw::decode(&b).unwrap();
            raw.crop = lightcraft_raw::Rect::new(10, 6, 452, 304);
            raw.orientation = orientation;
            raw.metadata.orientation = Some(orientation);
            raw.opcodes.list3 = vec![
                Opcode::WarpRectilinear { planes: vec![[0.96, 0.05, -0.012, 0.002, 0.001, -0.0005]], center: [0.48, 0.53] },
                Opcode::FixVignetteRadial { k: [0.35, -0.05, 0.01, 0.0, 0.0], center: [0.48, 0.53] },
            ];
            let p = dir.join(format!("IMG_{i}.dng"));
            std::fs::write(&p, lightcraft_raw::write_dng(&raw, &Default::default()).unwrap()).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut s = Session::new().with_fs();
        let ids = import(&mut s, paths);
        let r = s.execute("merge.hdr", &json!({"ids": ids})).unwrap();
        assert_eq!(r["reference"].as_u64(), Some(ids[1]), "{r}");
        let merged = s.catalog.photo(lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap())).unwrap().clone();
        let reference = s.catalog.photo(lightcraft_catalog::PhotoId(ids[1])).unwrap().clone();
        let expect = if orientation == Orientation::Normal { (452, 304) } else { (304, 452) };
        assert_eq!(((merged.width, merged.height), (reference.width, reference.height)), (expect, expect));
        let a = reference.embedded_lens.as_deref().copied().expect("the source's correction");
        let b = merged.embedded_lens.as_deref().copied().expect("the merged DNG carries the reference frame's correction");
        let (wa, wb) = (a.warp.unwrap(), b.warp.unwrap());
        let (va, vb) = (a.vignette.unwrap(), b.vignette.unwrap());
        let (w, h) = (expect.0 as f64, expect.1 as f64);
        for (x, y) in [(0.0, 0.0), (w, h), (w, 0.0), (0.0, h), (w * 0.3, h * 0.7), (w * 0.5, h * 0.5)] {
            let p = Point::new(x, y);
            for ch in 0..3 {
                let (pa, pb) = (embedded_warp(&wa, p, ch, w, h), embedded_warp(&wb, p, ch, w, h));
                assert!((pa.x - pb.x).abs() < 1e-6 && (pa.y - pb.y).abs() < 1e-6, "{orientation:?} {p:?}: {pa:?} vs {pb:?}");
            }
            let (ga, gb) = (embedded_vignette_gain(&va, p, w, h), embedded_vignette_gain(&vb, p, w, h));
            assert!((ga - gb).abs() < 1e-9, "{orientation:?} {p:?}: {ga} vs {gb}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Raws without colour matrices of their own (CR2, NEF, ARW…) merge into a DNG with the colour they open with,
/// not with no colour at all (issue #965: an HDR merge of CR2s rendered green and dark).
#[test]
fn a_merge_of_raws_without_colour_matrices_keeps_their_colour() {
    let dir = temp_dir("hdr-colour");
    let neutral = [0.5, 1.0, 0.7];
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(240, 160, &[-1.0, 0.0, 1.0]).unwrap().into_iter().enumerate() {
        // the same pixels with a white balance but no colour matrices
        let mut raw = lightcraft_raw::decode(&b).unwrap();
        raw.color = lightcraft_raw::ColorData { as_shot_neutral: Some(neutral), ..Default::default() };
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, lightcraft_raw::write_dng(&raw, &Default::default()).unwrap()).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false})).unwrap();
    let merged = lightcraft_raw::decode(&std::fs::read(r["path"].as_str().unwrap()).unwrap()).unwrap();
    assert!(lightcraft_raw::color::has_matrix(&merged.color), "{:?}", merged.color);
    let got = merged.color.as_shot_neutral.expect("the sources' white balance");
    assert!(got.iter().zip(neutral).all(|(a, b)| (a - b).abs() < 1e-3), "{got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hdr_merge_refuses_stale_result_before_writing() {
    let dir = temp_dir("hdr-stale");
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(240, 160, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths.clone());
    let first = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false})).unwrap();
    let id = lightcraft_catalog::PhotoId(first["id"].as_u64().unwrap());
    let path = first["path"].as_str().unwrap().to_string();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.73})).unwrap();
    let edited = s.develop_of(id).unwrap().as_ref().clone();
    let stack_before = s.catalog.stack_of(id).cloned();

    std::fs::remove_file(&path).unwrap();
    let undo_before = s.undo.len();
    let missing = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true}));
    assert!(missing.as_ref().unwrap_err().to_string().contains("missing or changed"));
    assert!(!std::path::Path::new(&path).exists());
    assert!(!dir.join("IMG_0-HDR-2.dng").exists());
    assert_eq!(s.undo.len(), undo_before);
    assert_eq!(s.develop_of(id).unwrap().as_ref(), &edited, "repair changed edits");
    assert_eq!(s.catalog.stack_of(id).cloned(), stack_before);

    std::fs::write(&path, std::fs::read(&paths[0]).unwrap()).unwrap();
    let changed_bytes = std::fs::read(&path).unwrap();
    let changed = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true}));
    assert!(changed.as_ref().unwrap_err().to_string().contains("missing or changed"));
    assert_eq!(std::fs::read(&path).unwrap(), changed_bytes);
    assert!(!dir.join("IMG_0-HDR-2.dng").exists());
    assert_eq!(s.undo.len(), undo_before);
    assert_eq!(s.develop_of(id).unwrap().as_ref(), &edited, "changed-source repair changed edits");
    assert_eq!(s.catalog.stack_of(id).cloned(), stack_before);

    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    let deleted_bytes = std::fs::read(&path).unwrap();
    let undo_after_delete = s.undo.len();
    let failed = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false}));
    assert!(failed.as_ref().unwrap_err().to_string().contains("deleted"));
    assert_eq!(std::fs::read(&path).unwrap(), deleted_bytes);
    assert!(!dir.join("IMG_0-HDR-3.dng").exists(), "failed import left an orphan");
    assert_eq!(s.undo.len(), undo_after_delete);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn panorama_command_with_auto_crop() {
    let dir = temp_dir("pano");
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(480, 360, 420.0, &[-25.0, 0.0, 25.0]).unwrap().into_iter().enumerate() {
        let img = v.to_srgb8();
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.panorama", &json!({"ids": ids, "projection": "cylindrical", "autoCrop": true, "autoSettings": false})).unwrap();
    assert_eq!(r["projection"], "cylindrical");
    assert_eq!(r["used"].as_array().unwrap().len(), 3);
    let id = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(p.width > 800 && p.height > 300, "{}×{}", p.width, p.height);
    let crop = s.develop_of(id).unwrap().crop.geometry.rect;
    assert!(crop.width() < 1.0 && crop.width() * crop.height() > 0.5, "{crop:?}");
    // the photos' own resolution, so nothing held it back (issue #1455)
    let (mp, native) = (r["megapixels"].as_f64().unwrap(), r["nativeMegapixels"].as_f64().unwrap());
    assert!((mp / native - 1.0).abs() < 0.02 && r["limit"].is_null(), "{r}");
    // a size asked for says so
    let small =
        s.execute("merge.panorama", &json!({"ids": ids, "projection": "cylindrical", "autoSettings": false, "maxMegapixels": native / 2.0})).unwrap();
    assert_eq!(small["limit"], "asked", "{small}");
    assert!(small["megapixels"].as_f64().unwrap() <= native / 2.0 * 1.02, "{small}");
    // too few photos
    assert!(s.execute("merge.panorama", &json!({"ids": [ids[0]]})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #1765: keep source IDs and order, including every exposure of an HDR position.
/// The first position has no features. The other two overlap. Check preview and final output.
#[test]
fn panorama_reports_omitted_source_photos() {
    for bracket in [1, 2] {
        let dir = temp_dir(&format!("1765-{bracket}"));
        let mut images = vec![lightcraft_raster::Rgb32f::from_fn(400, 300, |_, _| [0.2; 3])];
        images.extend(lightcraft_merge::synth::pano_views(400, 300, 350.0, &[-15.0, 15.0]).unwrap());
        let mut paths = Vec::new();
        for (i, image) in images.iter().enumerate() {
            for exposure in 0..bracket {
                let img = image.map(|p| p.map(|v| v * (1.0 + exposure as f32 * 0.1))).to_srgb8();
                let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
                let path = dir.join(format!("position-{i}-exposure-{exposure}.png"));
                std::fs::write(&path, png).unwrap();
                paths.push(path.to_string_lossy().to_string());
            }
        }
        if let Ok(dump) = std::env::var("LC_MERGE_DUMP") {
            let dest = std::path::Path::new(&dump).join(format!("1765-{bracket}"));
            std::fs::create_dir_all(&dest).unwrap();
            for path in &paths {
                std::fs::copy(path, dest.join(std::path::Path::new(path).file_name().unwrap())).unwrap();
            }
        }
        let mut s = Session::new().with_fs();
        let ids = import(&mut s, paths.clone());
        let cmd = if bracket == 1 { "merge.panorama" } else { "merge.hdrPanorama" };
        for preview in [true, false] {
            let r = s.execute(cmd, &json!({"ids": ids, "bracket": bracket, "align": false, "autoSettings": false, "preview": preview})).unwrap();
            assert_eq!(r["used"], json!(ids[bracket..]), "{r}");
            let omitted = r["omitted"].as_array().expect("explicit omitted photos");
            assert_eq!(omitted.len(), bracket);
            for (i, entry) in omitted.iter().enumerate() {
                assert_eq!(entry["id"], ids[i]);
                assert_eq!(entry["path"], paths[i]);
                assert_eq!(entry["reason"], "notRegistered");
            }
            let pairs = r["pairs"].as_array().expect("pair verification diagnostics");
            assert_eq!(r["pairsTruncated"], false);
            assert_eq!(pairs.len(), 3);
            assert_eq!(pairs[0]["a"], json!(ids[..bracket]));
            assert_eq!(pairs[0]["b"], json!(ids[bracket..2 * bracket]));
            assert_eq!(pairs[0]["status"], "insufficientMatches");
            assert_eq!(pairs[2]["status"], "accepted");
        }
        if bracket == 2 {
            // a virtual copy named before its photo moves no exposure to another position
            let copy = s.execute("photo.virtualCopy", &json!({"ids": [ids[2]]})).unwrap()["ids"][0].clone();
            let given: Vec<serde_json::Value> = std::iter::once(copy).chain(ids.iter().map(|id| json!(id))).collect();
            let r = s.execute(cmd, &json!({"ids": given, "bracket": bracket, "align": false, "autoSettings": false, "preview": true})).unwrap();
            assert_eq!((&r["pairs"][0]["a"], &r["used"]), (&json!(ids[..2]), &json!(ids[2..])), "{r}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// HDR for Each Bracket Set: two stacks of brackets → two merged DNGs, each next to its first photo; photos that form
/// no set are refused.
#[test]
fn hdr_batch_merges_each_stack() {
    let dir = temp_dir("hdr-batch");
    let mut paths = Vec::new();
    // different exposures, or the import would take set B for duplicates of set A
    for (set, evs) in [("A", [-2.0, 0.0, 2.0]), ("B", [-1.5, 0.5, 2.5])] {
        for (i, b) in lightcraft_merge::synth::bracket_dngs(240, 160, &evs).unwrap().into_iter().enumerate() {
            let p = dir.join(format!("{set}_{i}.dng"));
            std::fs::write(&p, b).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    assert_eq!(ids.len(), 6);
    let err = s.execute("merge.hdrBatch", &json!({"ids": [ids[0]]})).unwrap_err().to_string();
    assert!(err.contains("no bracket sets"), "{err}");
    s.execute("stack.group", &json!({"ids": ids[..3]})).unwrap();
    s.execute("stack.group", &json!({"ids": ids[3..]})).unwrap();
    let r = s.execute("merge.hdrBatch", &json!({"ids": [ids[0], ids[3]], "autoSettings": false})).unwrap();
    let merged = r["merged"].as_array().unwrap();
    assert_eq!(merged.len(), 2, "{r}");
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let names: Vec<&str> = merged.iter().map(|m| m["path"].as_str().unwrap()).collect();
    assert!(names[0].ends_with("A_0-HDR.dng") && names[1].ends_with("B_0-HDR.dng"), "{names:?}");
    assert_eq!(s.catalog.photos().count(), 8);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #1455: a panorama keeps its photos' resolution, held to what fits in the merge's memory
/// beside them (down to its floor), and never above a size asked for.
#[test]
fn panorama_size_is_held_to_memory() {
    use crate::merge::fit_in_memory;
    let full = lightcraft_merge::PanoOptions::default();
    let gb = |g: f64| g * (1u64 << 30) as f64;
    let photos = 5.0 * 51e6; // five 51 MP photos
    let mp = |o: std::result::Result<lightcraft_merge::PanoOptions, String>| o.unwrap().max_megapixels;
    assert_eq!(mp(fit_in_memory(&full, photos, known(gb(512.0)))), lightcraft_merge::pano::MAX_MEGAPIXELS, "plenty of memory: the full size");
    let m10 = mp(fit_in_memory(&full, photos, known(gb(10.5))));
    assert!(m10 > 40.0 && m10 < 512.0, "10.5 GB: {m10} MP");
    assert!(mp(fit_in_memory(&full, photos, known(gb(22.5)))) > m10, "more memory, more pixels");
    let asked = lightcraft_merge::PanoOptions { max_megapixels: 20.0, ..full.clone() };
    assert_eq!(mp(fit_in_memory(&asked, photos, known(gb(10.5)))), 20.0, "a size asked for is kept when it fits");
}

/// Issue #3708: a panorama is made smaller to fit its memory down to its floor (40 MP, or a
/// smaller size asked for, or its photos' own resolution when that is less), and says memory held
/// it; a merge whose memory can't hold the floor is refused, naming the floor and the memory it
/// needs and has, rather than made quietly far below it.
#[test]
fn a_panorama_is_made_no_smaller_than_its_floor() {
    use crate::merge::{check_floor, fit_in_memory, panorama_floor, size_limit};
    assert_eq!(MIN_PANORAMA_MEGAPIXELS, 40.0);
    let full = lightcraft_merge::PanoOptions::default();
    let photos = 5.0 * 12e6; // five 12 MP photos: the blend (68 B/px) decides
    // photos that don't overlap: the panorama's own pixels are theirs
    let fit = |pano: &lightcraft_merge::PanoOptions, photos: f64, room: f64| {
        let o = fit_in_memory(pano, photos, known(room))?;
        check_floor(pano, photos, known(room), photos / 1e6).map(|()| o.max_megapixels)
    };
    let mp = |room: f64| fit(&full, photos, room);
    // the floor and a little more fit: the size memory allows, between the floor and the full size
    assert_eq!(mp(40e6 * 68.0), Ok(40.0));
    assert_eq!(mp(50e6 * 68.0), Ok(50.0));
    assert_eq!(size_limit(lightcraft_merge::pano::MAX_MEGAPIXELS, 50.0, 55.0, 50.0), Some("memory"), "the result says memory held it");
    // 2 GB (a 4 GB computer, or a small memory limit): about 29 MP, under the floor: refused
    let e = mp(2e9).unwrap_err();
    assert!(e.starts_with("not enough memory for this panorama: at 40 MP, the smallest it is made,"), "{e}");
    assert!(e.contains("needs about 2594 MB") && e.contains("the merge's budget is 1907 MB (three quarters of this computer's memory"), "{e}");
    assert!(
        e.ends_with("merge fewer or smaller photos, or set maxMegapixels to 29.4 or less (command line or MCP)"),
        "the largest size that fits: {e}"
    );
    assert!(!e.contains("other apps"), "the budget doesn't grow when other apps close: {e}");
    let asked = lightcraft_merge::PanoOptions { max_megapixels: 29.4, ..full.clone() };
    assert_eq!(fit(&asked, photos, 2e9), Ok(29.4), "the size the refusal names fits");
    // three 1 MP photos: their own resolution is the floor
    assert_eq!(panorama_floor(full.max_megapixels, 3e6), 3.0);
    assert_eq!(fit(&full, 3e6, 3.5e6 * 68.0), Ok(3.5));
    let e = fit(&full, 3e6, 2e6 * 68.0).unwrap_err();
    assert!(e.contains("at 3 MP") && e.contains("budget is 129 MB"), "{e}");
    assert!(e.ends_with("set maxMegapixels to 2 or less (command line or MCP)"), "a floor of the photos' own pixels: {e}");
    let asked = lightcraft_merge::PanoOptions { max_megapixels: 2.0, ..full.clone() };
    assert_eq!(fit(&asked, 3e6, 2e6 * 68.0), Ok(2.0), "the size the refusal names fits");
    // a size asked for below 40 MP is the floor: room for 0.6 MP beside the photos holds 0.5 MP
    let room = photos * 12.0 + 0.6e6 * 36.0;
    let asked = lightcraft_merge::PanoOptions { max_megapixels: 0.5, ..full.clone() };
    assert_eq!(fit(&asked, photos, room), Ok(0.5));
    assert!(fit(&lightcraft_merge::PanoOptions { max_megapixels: 0.7, ..full.clone() }, photos, room).unwrap_err().contains("at 0.7 MP"));
    assert!(mp(room).unwrap_err().contains("at 40 MP"), "the full size: refused");
    assert_eq!(panorama_floor(f64::NAN, 1e9), 40.0, "a NaN size asked for is ignored");
    assert_eq!(panorama_floor(0.01, 1e9), 0.1, "a size asked for under the stitch's least cap is held to it");
    // overlapping photos make a canvas under their pixel sum, and that is the floor: three 12 MP
    // photos with a 26 MP canvas fit 2 GiB (31.6 MP of blend) though their 36 MP sum doesn't
    let photos = 3.0 * 12e6;
    let room = 2.0 * (1u64 << 30) as f64; // a 4 GB computer: 3 GiB less 1 GiB of caches
    assert!(fit(&full, photos, room).is_err(), "no overlap: a 36 MP floor over the 31.6 MP that fit");
    assert_eq!(fit_in_memory(&full, photos, known(room)).map(|o| o.max_megapixels.floor()), Ok(31.0));
    assert_eq!(check_floor(&full, photos, known(room), 26.0), Ok(()), "the canvas is 26 MP: it fits");
    let e = check_floor(&full, photos, known(room), 33.0).unwrap_err();
    assert!(e.contains("at 33 MP"), "a canvas over what fits is refused: {e}");
    assert!(e.ends_with("set maxMegapixels to 31.5 or less (command line or MCP)"), "{e}");
    let asked = lightcraft_merge::PanoOptions { max_megapixels: 31.5, ..full.clone() };
    assert_eq!(check_floor(&asked, photos, known(room), 33.0), Ok(()), "the size the refusal names fits");
    for room in [0.0, -1.0, f64::NAN] {
        let e = mp(room).unwrap_err();
        assert!(e.contains("budget is 0 MB") && e.ends_with("; merge fewer or smaller photos"), "{room}: {e}");
    }
}

/// Photos with fewer pixels than the stitch's least cap (0.1 MP) make a panorama of their own
/// size, never larger (the stitch doesn't scale them up): that is its floor, so a memory that holds
/// it isn't refused for a 0.1 MP panorama the photos can't make (#3708).
#[test]
fn a_panorama_of_photos_under_the_least_cap_is_floored_at_their_size() {
    use crate::merge::{fit_in_memory, panorama_floor};
    let full = lightcraft_merge::PanoOptions::default();
    let photos = 5e4; // two 250×100 photos, 0.05 MP
    assert_eq!(panorama_floor(full.max_megapixels, photos), 0.05);
    assert_eq!(panorama_floor(0.1, photos), 0.05, "a 0.1 MP cap too");
    // 5 MB holds a 0.07 MP blend (68 B/px) but not 0.1 MP: made at what fits, not refused
    let fit = fit_in_memory(&full, photos, known(5e6)).map(|o| o.max_megapixels);
    assert_eq!(crate::merge::check_floor(&full, photos, known(5e6), photos / 1e6), Ok(()));
    assert!(fit.as_ref().is_ok_and(|mp| (*mp - 5e6 / 68.0 / 1e6).abs() < 1e-9), "{fit:?}");
    // 3 MB holds less than the photos: refused, naming their size as the smallest it is made
    let e = crate::merge::check_floor(&full, photos, known(3e6), photos / 1e6).unwrap_err();
    assert!(e.contains("at 0.05 MP, the smallest it is made") && e.contains("needs about 4 MB"), "{e}");
}

/// A photo named twice is merged once (issue #1947): `[a, a, a]` is one photo, too few to merge, and `[a, b, a, b]`
/// merges two frames rather than holding four in memory.
#[test]
fn a_photo_named_twice_is_merged_once() {
    let dir = temp_dir("dup-ids");
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(96, 64, &[-1.0, 1.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let (a, b) = (ids[0], ids[1]);
    for cmd in ["merge.hdr", "merge.panorama"] {
        let e = s.execute(cmd, &json!({"ids": [a, a, a], "preview": true})).unwrap_err();
        assert!(e.to_string().contains("at least 2"), "{cmd}: {e}");
    }
    let (kind, finish) = crate::merge::parse("merge.hdr", &json!({})).unwrap();
    let job = s.plan_merge(kind, finish, &[a, b, a, b, a].map(lightcraft_catalog::PhotoId), true).unwrap();
    assert_eq!(job.sources.iter().map(|(p, _)| p.0).collect::<Vec<_>>(), vec![a, b]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #6705: the merged DNG had the camera's ordinary colours, with nothing said about it.
#[test]
fn a_merge_refuses_the_infrared_look_it_would_drop() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    for id in 1..=2 {
        let mut photo = Photo::new(PhotoId(id), Source::File { path: format!("/{id}.nef") }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let plan = |s: &Session| {
        let (kind, finish) = crate::merge::parse("merge.hdr", &json!({})).unwrap();
        s.plan_merge(kind, finish, &[PhotoId(1), PhotoId(2)], true).map(|_| ()).map_err(|e| e.to_string())
    };
    assert_eq!(plan(&s), Ok(()));
    s.execute("library.select", &json!({"ids": [2]})).unwrap();
    s.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    let e = plan(&s).unwrap_err();
    assert!(e.contains("Infrared camera look") && e.contains("photo 2"), "{e}");
}

/// A virtual copy named along with its photo is not merged either when its own settings use the infrared look: only
/// the photo is kept per file, but its copy's look would be lost all the same. The refusal names the copy.
#[test]
fn a_merge_refuses_the_infrared_look_of_a_virtual_copy_named_with_its_photo() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    for id in 1..=3 {
        let path = if id == 3 { "/1.nef".to_string() } else { format!("/{id}.nef") };
        let mut photo = Photo::new(PhotoId(id), Source::File { path }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        if id == 3 {
            photo.copy_of = Some(PhotoId(1));
            photo.copy_name = Some("Warm".into());
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let plan = |s: &Session, ids: &[u64]| {
        let (kind, finish) = crate::merge::parse("merge.hdr", &json!({})).unwrap();
        s.plan_merge(kind, finish, &ids.iter().map(|i| PhotoId(*i)).collect::<Vec<_>>(), true).map(|_| ()).map_err(|e| e.to_string())
    };
    assert_eq!(plan(&s, &[1, 3, 2]), Ok(()));
    s.execute("library.select", &json!({"ids": [3]})).unwrap();
    s.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    for ids in [[1, 3, 2], [3, 1, 2]] {
        let e = plan(&s, &ids).unwrap_err();
        assert!(e.contains("Infrared camera look") && e.contains("Warm") && e.contains("photo 3"), "{e}");
    }
    assert_eq!(plan(&s, &[1, 2]), Ok(()), "the copy is not named");
}

/// HDR for Each Bracket Set keeps one photo per file in a set, but a virtual copy asked for in its photo's place still
/// counts for the infrared check: the set is refused with the copy named, and the other sets go on.
#[test]
fn hdr_batch_refuses_the_infrared_look_of_a_virtual_copy_asked_for_with_its_photo() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    for id in 1..=4 {
        let path = if id == 4 { "/1.nef".to_string() } else { format!("/{id}.nef") };
        let mut photo = Photo::new(PhotoId(id), Source::File { path }, &format!("{id}.nef"), "NEF", 16, 16, "");
        photo.kind = MediaKind::Raw;
        if id == 4 {
            photo.copy_of = Some(PhotoId(1));
            photo.copy_name = Some("Warm".into());
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    s.execute("library.select", &json!({"ids": [1, 2, 3]})).unwrap();
    s.execute("stack.group", &json!({"ids": [1, 2, 3]})).unwrap();
    let batch = |s: &mut Session, ids: &[u64]| s.execute("merge.hdrBatch", &json!({"ids": ids})).unwrap();
    let failure = |r: &serde_json::Value| r["failed"][0]["error"].as_str().unwrap_or_default().to_string();
    // (the files don't exist: a set that passes the check fails on reading them)
    let r = batch(&mut s, &[1, 2, 3, 4]);
    assert!(!failure(&r).contains("Infrared camera look"), "{r}");
    s.execute("library.select", &json!({"ids": [4]})).unwrap();
    s.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    for (ids, named) in [(vec![1, 2, 3, 4], true), (vec![4, 1, 2, 3], true), (vec![1, 2, 3], false)] {
        let r = batch(&mut s, &ids);
        let e = failure(&r);
        assert_eq!(e.contains("Infrared camera look") && e.contains("Warm") && e.contains("photo 4"), named, "{ids:?}: {r}");
        assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{r}");
        assert_eq!(r["failed"][0]["photos"], json!([1, 2, 3]), "{r}");
    }
}

/// A virtual copy is its photo's file again, not another photo: with its photo it is one frame (the photo's, wherever
/// the copy is named), the two alone are too few to merge, and they are no bracket set for `merge.hdrBatch`.
#[test]
fn a_virtual_copy_is_merged_as_its_photo() {
    let dir = temp_dir("virtual-copy");
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(96, 64, &[-1.0, 1.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let (a, b) = (ids[0], ids[1]);
    let c = s.execute("photo.virtualCopy", &json!({"ids": [a]})).unwrap()["ids"][0].as_u64().unwrap();
    let (kind, finish) = crate::merge::parse("merge.hdr", &json!({})).unwrap();
    for (given, left, why) in [([a, c, b], [a, b], "the copy after its photo"), ([c, b, a], [b, a], "the copy first")] {
        let job = s.plan_merge(kind.clone(), finish.clone(), &given.map(lightcraft_catalog::PhotoId), true).unwrap();
        let sources: Vec<u64> = job.sources.iter().map(|(p, _)| p.0).collect();
        assert_eq!(sources, left, "{why}");
    }
    for cmd in ["merge.hdr", "merge.panorama"] {
        let e = s.execute(cmd, &json!({"ids": [a, c], "preview": true})).unwrap_err();
        assert!(e.to_string().contains("at least 2"), "{cmd}: {e}");
    }
    let e = s.execute("merge.hdrBatch", &json!({"ids": [a, c]})).unwrap_err().to_string();
    assert!(e.contains("no bracket sets"), "{e}");
    assert_eq!(s.catalog.photos().count(), 3, "nothing was merged");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cancelled merge stops reading photos: a preview dropped by a slider drag must not decode every photo first.
#[test]
fn a_cancelled_merge_reads_no_photos() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = temp_dir("cancel-reads");
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(120, 90, 100.0, &[-20.0, 0.0, 20.0]).unwrap().into_iter().enumerate() {
        let img = v.to_srgb8();
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("C_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let (kind, finish) = crate::merge::parse("merge.panorama", &json!({})).unwrap();
    let ids: Vec<_> = ids.into_iter().map(lightcraft_catalog::PhotoId).collect();
    let mut job = s.plan_merge(kind, finish, &ids, true).unwrap();
    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let (inner, counter) = (job.read.clone(), reads.clone());
    job.read = std::sync::Arc::new(move |path: &str| {
        counter.fetch_add(1, Ordering::Relaxed);
        inner(path)
    });
    let calls = AtomicUsize::new(0);
    let r = job.run(&|_, _| calls.fetch_add(1, Ordering::Relaxed) == 0);
    assert_eq!(r.err().as_deref(), Some("cancelled"));
    assert_eq!(reads.load(Ordering::Relaxed), 0, "nothing is read once cancelled");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `bytes` of memory the merge may use, this computer's memory known.
fn known(bytes: f64) -> crate::merge::Memory {
    crate::merge::Memory { bytes, known: true, limit: crate::merge::Limit::Total }
}

/// `n` 24 MP photos (6000 × 4000, 30 MB files), as the catalog knows them.
fn photos_24mp(n: usize) -> Vec<crate::merge::PhotoSize> {
    vec![crate::merge::PhotoSize::new(6000, 4000, 30_000_000).unwrap(); n]
}

fn panorama() -> crate::merge::MergeKind {
    crate::merge::MergeKind::Panorama { pano: lightcraft_merge::PanoOptions::default() }
}

fn hdr() -> crate::merge::MergeKind {
    crate::merge::MergeKind::Hdr { hdr: lightcraft_merge::HdrOptions::default() }
}

fn hdr_panorama(bracket: usize) -> crate::merge::MergeKind {
    crate::merge::MergeKind::HdrPanorama { hdr: lightcraft_merge::HdrOptions::default(), pano: lightcraft_merge::PanoOptions::default(), bracket }
}

/// Issue #3708: a panorama is planned before its photos are decoded. Five 24 MP photos decoded one
/// at a time peak at ~2.05 GB (four frames held, 12 bytes a pixel, beside the fifth decoding: 36
/// bytes a pixel and its file): with that much they are decoded at full size, as before, whatever
/// their floor (the stitch checks it). With 2.0 GB they are decoded smaller, as large as their
/// decode fits: the 40 MP floor of their summed pixels, the plan's estimate, fits at no size (its
/// stitch needs 2.72 GB). The stitch refuses the 40 MP floor but can proceed when overlap brings
/// the full-resolution canvas down to 25 MP. With 400 MB not even one photo decodes.
#[test]
fn a_panorama_is_planned_before_its_photos_are_decoded() {
    use crate::merge::{MIN_PLANNED_EDGE, check_decoded, holds, plan_memory};
    let photos = photos_24mp(5);
    for room in [1e12, 2.9e9, 2.4e9, 2.1e9] {
        assert_eq!(plan_memory(&panorama(), &photos, known(room), MIN_PANORAMA_MEGAPIXELS), Ok(None), "{room}: full size, as before");
    }
    let large = plan_memory(&panorama(), &photos, known(2.0e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller, not refused");
    assert_eq!(holds(&panorama(), &photos, known(2.0e9), Some(large), None), Ok(()));
    assert!(holds(&panorama(), &photos, known(2.0e9), Some(large + 1), None).is_err(), "as large as the decode fits");
    // The stitch refuses the 40 MP floor when the photos' own size is the canvas (no overlap).
    let frame = photos[0].decoded(Some(large));
    let areas = vec![(24e6, frame); 5];
    let pano = lightcraft_merge::PanoOptions::default();
    let used = [0, 1, 2, 3, 4];
    let check_canvas = |canvas| check_decoded(&pano, 5.0 * frame, canvas, &used, &areas, known(2.0e9), MIN_PANORAMA_MEGAPIXELS);
    assert!(check_canvas(5.0 * frame / 1e6).is_err());
    assert_eq!(check_canvas(25.0 * frame / 24e6), Ok(()), "the smaller frames can stitch within the allowance");
    let e = plan_memory(&panorama(), &photos, known(0.4e9), MIN_PANORAMA_MEGAPIXELS).unwrap_err();
    assert!(e.starts_with(&format!("not enough memory for this panorama: even with its photos made {MIN_PLANNED_EDGE} px on the long side,")), "{e}");
    // the last decode (6000 × 4000 × 48 bytes and its file) beside four 1024 × 683 frames
    assert!(e.contains("needs about 1160 MB") && e.contains("budget is 381 MB"), "{e}");
    // photos no larger than the smallest frames can't be made smaller: refused when their decode
    // doesn't fit
    let small = vec![crate::merge::PhotoSize::new(1000, 800, 1_000_000).unwrap(); 3];
    assert_eq!(plan_memory(&panorama(), &small, known(1e9), MIN_PANORAMA_MEGAPIXELS), Ok(None));
    let e = plan_memory(&panorama(), &small, known(20e6), MIN_PANORAMA_MEGAPIXELS).unwrap_err();
    assert!(e.contains("with its 3 photos at full size, it needs about 47 MB") && e.contains("the merge's budget is 19 MB"), "{e}");
    for room in [0.0, -1.0, f64::NAN] {
        assert!(plan_memory(&panorama(), &photos, known(room), MIN_PANORAMA_MEGAPIXELS).unwrap_err().contains("budget is 0 MB"), "{room}");
    }
}

/// Freeing memory can help only when the measured total ceiling can cover the peak.
#[test]
fn a_merge_suggests_freeing_memory_only_when_it_can_make_the_peak_fit() {
    use crate::merge::{Limit, Memory, check_floor, plan_memory};
    let free = |bytes, total_ceiling| Memory { limit: Limit::Free { total_ceiling }, ..known(bytes) };
    let plan = |memory| plan_memory(&panorama(), &photos_24mp(5), memory, MIN_PANORAMA_MEGAPIXELS).unwrap_err();
    let floor = |memory| check_floor(&lightcraft_merge::PanoOptions::default(), 5.0 * 12e6, memory, 25.0).unwrap_err();

    // Use ceilings just short of the unrounded needs, even though the displayed MiB round up.
    let decode_need = 24e6 * 48.0 + 30e6 + 4.0 * 1024.0 * 683.0 * 12.0;
    let floor_need = 25e6 * 68.0;
    for (error, bytes, need) in [(plan as fn(Memory) -> String, 0.4e9, decode_need), (floor as fn(Memory) -> String, 1.5e9, floor_need)] {
        let e = error(free(bytes, Some(need)));
        assert!(e.contains("memory available when it started") && e.contains("closing other apps"), "{e}");
        for ceiling in [Some(need - 1.0), None] {
            let e = error(free(bytes, ceiling));
            assert!(e.contains("memory available when it started") && !e.contains("closing other apps"), "{e}");
        }
        let e = error(known(bytes));
        assert!(!e.contains("closing other apps"), "{e}");
    }
}

/// Photos that overlap may make a panorama far smaller than the sum of their pixels: five 24 MP
/// photos whose canvas is 25 MP have that as their floor, which 2.4 or 2.6 GB holds beside them at
/// full size (26.7 or 32 MP of tiles beside their 120 MP), though not the 40 MP floor of their sum.
/// Their decode fits at full size, so they are decoded at it, and the stitch decides as it did
/// before merges were planned: frames made smaller, as frames that kept the sum's floor would be
/// (with 2.6 GB that floor would fit beside smaller frames), would make a smaller canvas.
#[test]
fn photos_that_decode_at_full_size_are_not_made_smaller_for_their_estimated_floor() {
    use crate::merge::{check_decoded, plan_memory};
    let photos = photos_24mp(5);
    let pano = lightcraft_merge::PanoOptions::default();
    for room in [2.4e9, 2.6e9] {
        assert_eq!(plan_memory(&panorama(), &photos, known(room), MIN_PANORAMA_MEGAPIXELS), Ok(None), "{room}");
        assert!(
            check_decoded(&pano, 120e6, 120.0, &[], &[], known(room), MIN_PANORAMA_MEGAPIXELS).is_err(),
            "{room}: the floor of their sum doesn't fit"
        );
        assert_eq!(check_decoded(&pano, 120e6, 25.0, &[], &[], known(room), MIN_PANORAMA_MEGAPIXELS), Ok(()), "{room}: their canvas's does");
    }
}

#[test]
fn a_panorama_floor_uses_registered_frames_but_budgets_every_decoded_frame() {
    use crate::merge::check_decoded;
    let pano = lightcraft_merge::PanoOptions::default();
    let areas = [(10e6, 10e6), (100e6, 10e6), (10e6, 10e6)];
    let check = |used: &[usize], room| check_decoded(&pano, 30e6, 10.0, used, &areas, known(room), MIN_PANORAMA_MEGAPIXELS);
    assert_eq!(check(&[0, 2], 750e6), Ok(()), "the omitted photo does not scale the canvas");
    assert!(check(&[0, 1, 2], 750e6).is_err(), "registering that photo raises the floor");
    let e = check(&[0, 2], 700e6).unwrap_err();
    assert!(e.contains("at 10 MP"), "the omitted frame is still allocated: {e}");
}

/// A panorama whose estimated floor fits at no edge and whose decode doesn't fit at full size is
/// decoded as large as its decode and merges fit, not at the smallest frames the plan makes: an HDR
/// panorama of twelve 24 MP photos with the bracket left to EXIF (brackets of six make two frames
/// that can't keep the floor's pixels) with 4.0 GB, and five 24 MP photos with 2.0 GB.
#[test]
fn photos_whose_summed_floor_fits_nowhere_are_decoded_as_large_as_their_decode_fits() {
    use crate::merge::{MIN_PLANNED_EDGE, holds, plan_memory};
    for (kind, photos, room) in [(hdr_panorama(0), photos_24mp(12), 4.0e9), (panorama(), photos_24mp(5), 2.0e9)] {
        let edge = plan_memory(&kind, &photos, known(room), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
        assert!(edge > MIN_PLANNED_EDGE, "{kind:?}: {edge}");
        assert_eq!(holds(&kind, &photos, known(room), Some(edge), None), Ok(()), "{kind:?}");
        assert!(holds(&kind, &photos, known(room), Some(edge + 1), None).is_err(), "{kind:?}: the largest that fits");
    }
}

/// Photos under the stitch's least cap (two of 250 × 100 px, 0.05 MP) are held to their own size as
/// the floor once decoded, which they can make, not 0.1 MP, which they can't: 5 MB holds their
/// stitch (68 bytes a pixel, 3.4 MB) but not a 0.1 MP one (6.8 MB), and 3 MB is refused naming
/// 0.05 MP. (Before decoding the plan refuses no panorama for its floor.)
#[test]
fn decoded_photos_under_the_least_cap_are_floored_at_their_own_size() {
    use crate::merge::check_decoded;
    let (pano, px) = (lightcraft_merge::PanoOptions::default(), 2.0 * 250.0 * 100.0);
    assert_eq!(check_decoded(&pano, px, px / 1e6, &[], &[], known(5e6), MIN_PANORAMA_MEGAPIXELS), Ok(()));
    let e = check_decoded(&pano, px, px / 1e6, &[], &[], known(3e6), MIN_PANORAMA_MEGAPIXELS).unwrap_err();
    assert!(e.contains("at 0.05 MP, the smallest it is made") && e.contains("needs about 4 MB"), "{e}");
}

/// A panorama whose photos don't decode at full size is decoded smaller only while its stitch still
/// reaches its floor as the plan estimates it, from the photos' own size (smaller frames don't
/// lower it): three 100 MP photos with 6 GB. One whose estimated floor would need smaller frames
/// still isn't refused for it before its photos are read (five 24 MP photos with 2.0 GB): overlap
/// may make the real floor lower, and the stitch checks that.
#[test]
fn a_panorama_is_decoded_smaller_only_while_it_reaches_its_estimated_floor() {
    use crate::merge::{PhotoSize, fit_with_floor, plan_memory};
    use std::sync::atomic::Ordering;
    let photos = vec![PhotoSize::new(10_000, 10_000, 100_000_000).unwrap(); 3];
    let pano = lightcraft_merge::PanoOptions::default();
    let edge = plan_memory(&panorama(), &photos, known(6e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
    let frames = 3.0 * photos[0].decoded(Some(edge));
    assert!(fit_with_floor(&pano, frames, 40.0, known(6e9)).unwrap().max_megapixels >= 40.0, "the stitch reaches its floor");
    // smaller frames could hold a smaller stitch, but not one of 40 MP: on to the photos anyway
    let (job, reads) = counted_job(panorama(), photos_24mp(5).into_iter().map(Some).collect(), None, 2.0e9);
    assert_eq!(job.run(&|_, _| true).err().as_deref(), Some("/photos/0.ARW: read"));
    assert_eq!(reads.load(Ordering::SeqCst), 1, "its photos are read");
}

/// Photos that overlap make a panorama smaller than the sum of their pixels, and its floor with it:
/// four 12 MP photos overlapping by ~40% make a ~30 MP canvas. Their 48 MP sum puts the plan's
/// estimate of the floor at 40 MP, which 2.4 GB can't hold beside them, but their own 30 MP fits:
/// they aren't refused before they are read (as #3714 doesn't refuse them at the stitch). A memory
/// their decode doesn't fit in is still refused before any photo is read.
#[test]
fn overlapping_photos_are_not_refused_for_their_summed_floor() {
    use crate::merge::{PhotoSize, check_floor, plan_memory};
    use std::sync::atomic::Ordering;
    let photos = vec![PhotoSize::new(4000, 3000, 12_000_000).unwrap(); 4];
    let (summed, room) = (4.0 * 12e6, 2.4e9);
    let pano = lightcraft_merge::PanoOptions::default();
    assert!(check_floor(&pano, summed, known(room), summed / 1e6).is_err(), "the floor of their sum doesn't fit");
    assert_eq!(check_floor(&pano, summed, known(room), 30.0), Ok(()), "their canvas's does");
    assert!(plan_memory(&panorama(), &photos, known(room), MIN_PANORAMA_MEGAPIXELS).is_ok());
    let (job, reads) = counted_job(panorama(), photos.iter().copied().map(Some).collect(), None, room);
    assert_eq!(job.run(&|_, _| true).err().as_deref(), Some("/photos/0.ARW: read"));
    assert_eq!(reads.load(Ordering::SeqCst), 1, "its photos are read");
    let (job, reads) = counted_job(panorama(), photos.into_iter().map(Some).collect(), None, 0.3e9);
    let e = job.run(&|_, _| true).err().unwrap_or_default();
    assert!(e.starts_with("not enough memory for this panorama: even with its photos made 1024 px on the long side,"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "no photo read");
}

/// An HDR is planned before its photos are decoded too, and keeps their resolution. Three 24 MP
/// aligned photos peak in the merge at ~1.49 GB: they run with 1.6 GB. With deghosting, the
/// conservative allowance for its reduced data and full-size overlay raises the peak to ~1.84 GB.
#[test]
fn an_hdr_is_planned_before_its_photos_are_decoded_and_never_made_smaller() {
    use crate::merge::plan_memory;
    let photos = photos_24mp(3);
    assert_eq!(plan_memory(&hdr(), &photos, known(1.6e9), MIN_PANORAMA_MEGAPIXELS), Ok(None));
    let e = plan_memory(&hdr(), &photos, known(1.4e9), MIN_PANORAMA_MEGAPIXELS).unwrap_err();
    assert!(e.starts_with("not enough memory for this HDR merge: with its 3 photos at full size,"), "{e}");
    assert!(e.contains("needs about 1420 MB") && e.contains("budget is 1335 MB"), "{e}");
    let deghost =
        crate::merge::MergeKind::Hdr { hdr: lightcraft_merge::HdrOptions { deghost: lightcraft_merge::Deghost::High, ..Default::default() } };
    assert!(plan_memory(&deghost, &photos, known(1.8e9), MIN_PANORAMA_MEGAPIXELS).is_err());
    assert_eq!(plan_memory(&deghost, &photos, known(1.9e9), MIN_PANORAMA_MEGAPIXELS), Ok(None));
}

#[test]
fn hdr_saturation_includes_retained_alignment_masks() {
    use crate::merge::{MergeKind, plan_memory};
    let photos = photos_24mp(5);
    let unaligned = MergeKind::Hdr { hdr: lightcraft_merge::HdrOptions { align: false, ..Default::default() } };
    let room = known(2.4e9);
    assert_eq!(plan_memory(&unaligned, &photos, room, MIN_PANORAMA_MEGAPIXELS), Ok(None));
    assert!(plan_memory(&hdr(), &photos, room, MIN_PANORAMA_MEGAPIXELS).is_err());
    assert_eq!(plan_memory(&hdr(), &photos, known(2.5e9), MIN_PANORAMA_MEGAPIXELS), Ok(None));
}

#[test]
fn hdr_deghost_generation_budgets_parallel_map_scratch() {
    use crate::merge::{MergeKind, PhotoSize, plan_memory};
    let photos = vec![PhotoSize::new(2048, 2048, 1_000_000).unwrap(); 5];
    let deghost = MergeKind::Hdr { hdr: lightcraft_merge::HdrOptions { deghost: lightcraft_merge::Deghost::High, ..Default::default() } };
    assert_eq!(plan_memory(&hdr(), &photos, known(920e6), MIN_PANORAMA_MEGAPIXELS), Ok(None));
    assert!(plan_memory(&deghost, &photos, known(920e6), MIN_PANORAMA_MEGAPIXELS).is_err());
    assert_eq!(plan_memory(&deghost, &photos, known(950e6), MIN_PANORAMA_MEGAPIXELS), Ok(None));
}

/// An HDR panorama holds every bracket's photos before it merges them: twelve 24 MP photos peak at
/// ~4.22 GB merging the first bracket of three beside the others' aligned photos. With 4.0 GB they are
/// decoded smaller (each bracket's merge is a stitch frame, and the four keep enough pixels for
/// the stitch to reach its 40 MP floor); with 2.0 GB that floor, the plan's estimate, doesn't fit,
/// and they are decoded as large as their decode and merges fit, the stitch left to check the real
/// floor (overlap may make it lower). A bracket left to EXIF is planned as every size it could be
/// (2, 3, 4 or 6 here): in brackets of six they make two 24 MP frames, which can't be made smaller
/// and still keep the estimate's pixels, so with 4.0 GB that merge is decoded as large as fits too.
#[test]
fn an_hdr_panorama_is_planned_before_its_photos_are_decoded() {
    use crate::merge::{holds, plan_memory};
    let photos = photos_24mp(12);
    for bracket in [0, 2, 3] {
        let kind = hdr_panorama(bracket);
        assert_eq!(plan_memory(&kind, &photos, known(1e12), MIN_PANORAMA_MEGAPIXELS), Ok(None), "{bracket}");
        let edge = plan_memory(&kind, &photos, known(2.0e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller, not refused");
        assert_eq!(holds(&kind, &photos, known(2.0e9), Some(edge), None), Ok(()), "{bracket}");
        assert!(holds(&kind, &photos, known(2.0e9), Some(edge + 1), None).is_err(), "{bracket}: as large as fits");
    }
    assert_eq!(plan_memory(&hdr_panorama(3), &photos, known(4.3e9), MIN_PANORAMA_MEGAPIXELS), Ok(None));
    // pairs make more stitch frames than threes: the frames are made no larger
    let pairs = plan_memory(&hdr_panorama(2), &photos, known(4.0e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
    let threes = plan_memory(&hdr_panorama(3), &photos, known(4.0e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
    assert!((1024..6000).contains(&threes) && pairs <= threes, "{pairs} {threes}");
    let either = plan_memory(&hdr_panorama(0), &photos, known(4.0e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller, not refused");
    assert!(either > crate::merge::MIN_PLANNED_EDGE, "{either}");
}

/// An HDR panorama aligns every bracket before it merges any (`lightcraft_merge::merge_hdr_brackets`),
/// so the valid pixels of each aligned frame are held while the brackets before it merge: aligned,
/// it needs more memory than the same photos unaligned, deghosted or not.
#[test]
fn an_hdr_panorama_is_planned_with_every_bracket_aligned_before_any_is_merged() {
    use lightcraft_merge::{Deghost, HdrOptions, PanoOptions};
    let photos = photos_24mp(12);
    let need = |align: bool, deghost: Deghost| {
        let kind = crate::merge::MergeKind::HdrPanorama { hdr: HdrOptions { align, deghost }, pano: PanoOptions::default(), bracket: 3 };
        let e = crate::merge::holds(&kind, &photos, known(1e6), None, None).unwrap_err();
        let mb = e.split("needs about ").nth(1).and_then(|r| r.split(' ').next()).and_then(|n| n.parse::<u64>().ok());
        mb.unwrap_or_else(|| panic!("{e}"))
    };
    for deghost in [Deghost::None, Deghost::High] {
        assert!(need(true, deghost) > need(false, deghost), "{deghost:?}");
    }
}

/// A preview's photos are decoded at full size before they are made small: several at once when
/// that fits, one at a time when only that does, and refused when not even one decode fits.
#[test]
fn a_merge_preview_is_planned_before_its_photos_are_decoded() {
    use crate::merge::plan_preview;
    // each decode: 24 MP × 48 bytes and its file (1.18 GB), beside six 1024 × 683 frames
    let photos = photos_24mp(6);
    assert_eq!(plan_preview(&panorama(), &photos, known(5e9), 4), Ok(true));
    assert_eq!(plan_preview(&panorama(), &photos, known(2e9), 4), Ok(false), "one at a time");
    assert_eq!(plan_preview(&panorama(), &photos, known(2e9), 1), Ok(true), "one thread is one at a time");
    let e = plan_preview(&panorama(), &photos, known(1e9), 4).unwrap_err();
    assert!(e.starts_with("not enough memory for this merge preview: even decoding one photo at a time,") && e.contains("budget is 953 MB"), "{e}");
}

/// A preview is planned through the merge after its decode too: twenty 1024 px photos decode one
/// at a time in ~290 MiB, but their aligned HDR merge needs 419 MiB for frames, saturation maps and validity masks.
#[test]
fn a_merge_preview_is_planned_through_the_merge_after_its_decode() {
    use crate::merge::plan_preview;
    let photos = vec![crate::merge::PhotoSize::new(1024, 1024, 1_000_000).unwrap(); 20];
    let e = plan_preview(&hdr(), &photos, known(3.5e8), 4).unwrap_err();
    assert!(e.starts_with("not enough memory for this merge preview: even decoding one photo at a time,") && e.contains("needs about 419 MB"), "{e}");
    // their 21 MP panorama would need 1.4 GB at its floor; its preview is made down to 1 MP
    assert_eq!(plan_preview(&panorama(), &photos, known(3.5e8), 1), Ok(true), "a panorama of them stitches in less");
    // the panorama itself goes on to its stitch, which refuses it unless overlap makes it smaller
    assert_eq!(crate::merge::plan_memory(&panorama(), &photos, known(3.5e8), MIN_PANORAMA_MEGAPIXELS), Ok(None));
    assert_eq!(plan_preview(&hdr(), &photos, known(5e8), 4), Ok(true));
}

/// A raw's sensor can hold far more samples than its picture has pixels (masked borders, a small
/// default crop): the catalog keeps only the picture's size, so the header read just before the
/// decode is what the plan is checked with.
#[test]
fn a_raw_sensor_larger_than_its_picture_is_planned_with_its_samples() {
    use crate::merge::{PhotoSize, holds, plan_memory};
    let catalog = vec![PhotoSize::new(1000, 1000, 200_000_000).unwrap(); 2];
    let header = vec![PhotoSize { samples: 100_000_000, ..catalog[0] }; 2];
    assert_eq!(plan_memory(&hdr(), &catalog, known(4e8), MIN_PANORAMA_MEGAPIXELS), Ok(None));
    assert_eq!(holds(&hdr(), &catalog, known(4e8), None, None), Ok(()));
    // 100 M samples × 8 bytes beside the 200 MB file
    let e = holds(&hdr(), &header, known(4e8), None, None).unwrap_err();
    assert!(e.starts_with("not enough memory for this HDR merge: with its 2 photos at full size,") && e.contains("needs about 977 MB"), "{e}");
}

/// A photo replaced by one of the same pixels and file size but another shape is held to a larger
/// frame at the planned edge (8000 × 3000 at 1024 px is 1024 × 384; 5000 × 4800 is 1024 × 983):
/// the check before its decode sees it, as it sees a larger one.
#[test]
fn a_photo_of_another_shape_is_checked_at_the_planned_edge() {
    use crate::merge::{PhotoSize, holds, plan_memory};
    let wide = vec![PhotoSize::new(8000, 3000, 24_000_000).unwrap(); 200];
    let edge = plan_memory(&panorama(), &wide, known(3e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
    assert!((1024..8000).contains(&edge), "{edge}");
    assert_eq!(holds(&panorama(), &wide, known(3e9), Some(edge), None), Ok(()));
    let squarer = vec![PhotoSize::new(5000, 4800, 24_000_000).unwrap(); 200];
    let e = holds(&panorama(), &squarer, known(3e9), Some(edge), None).unwrap_err();
    assert!(e.starts_with(&format!("not enough memory for this panorama: with its photos made {edge} px on the long side,")), "{e}");
}

/// A photo of unknown size among known ones is planned as the largest of them (a merge's photos
/// come from one camera, as a rule); with none known, the merge is unplanned.
#[test]
fn photos_of_unknown_size_are_planned_as_the_largest_known() {
    use crate::merge::{PhotoSize, fill_unknown};
    let (a, b) = (PhotoSize::new(4000, 3000, 9).unwrap(), PhotoSize::new(6000, 4000, 5).unwrap());
    assert_eq!(fill_unknown(&[Some(a), None, Some(b)]), Some(vec![a, PhotoSize { bytes: 9, ..b }, b]));
    assert_eq!(fill_unknown(&[None, None]), None);
    assert_eq!(PhotoSize::new(1, 1, 10), None, "a size of a pixel is unknown");
    assert_eq!(PhotoSize::new(10, 10, 0), None, "so is one without its file size");
}

/// A merge job whose photos are `sizes` (the catalog's), with `room` bytes, reading through a
/// counter: a merge the plan refuses reads (so decodes) no photo.
fn counted_job(
    kind: crate::merge::MergeKind,
    sizes: Vec<Option<crate::merge::PhotoSize>>,
    preview: Option<usize>,
    room: f64,
) -> (crate::merge::MergeJob, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let read: crate::merge::ByteReader = Arc::new(move |path: &str| {
        counter.fetch_add(1, Ordering::SeqCst);
        Err(format!("{path}: read"))
    });
    let sources = (0..sizes.len()).map(|i| (lightcraft_catalog::PhotoId(i as u64 + 1), format!("/photos/{i}.ARW"))).collect();
    let job = crate::merge::MergeJob {
        kind,
        finish: Default::default(),
        sources,
        preview,
        read,
        sizes,
        memory: Some(known(room)),
        fit_memory: false,
        agreed: None,
    };
    (job, reads)
}

/// No photo is read, let alone decoded, when the plan refuses the merge or its preview (issue
/// #3708: the decode ran first and could run out of memory before the merge was sized).
#[test]
fn a_refused_merge_decodes_nothing() {
    use std::sync::atomic::Ordering;
    let known = || photos_24mp(6).into_iter().map(Some).collect::<Vec<_>>();
    for kind in [panorama(), hdr(), hdr_panorama(3)] {
        for preview in [None, Some(crate::merge::PREVIEW_EDGE)] {
            let (job, reads) = counted_job(kind.clone(), known(), preview, 0.3e9);
            let e = job.run(&|_, _| true).err().unwrap_or_default();
            assert!(e.starts_with("not enough memory"), "{kind:?} {preview:?}: {e}");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "{kind:?} {preview:?}: no photo read");
        }
        // with the memory, the photos are read (and here can't be)
        let (job, reads) = counted_job(kind.clone(), known(), None, 1e12);
        assert_eq!(job.run(&|_, _| true).err().as_deref(), Some("/photos/0.ARW: read"), "{kind:?}");
        assert_eq!(reads.load(Ordering::SeqCst), 1, "{kind:?}");
    }
}

/// What the options alone rule out is refused before any photo is read: brackets of 4 that don't
/// divide six photos into positions, and (a `MergeKind` built directly, not through `parse`) a
/// panorama cap below 0.1 MP, the smallest the stitch keeps.
#[test]
fn options_that_cant_work_are_refused_before_any_photo_is_read() {
    use std::sync::atomic::Ordering;
    let known = || photos_24mp(6).into_iter().map(Some).collect::<Vec<_>>();
    let (job, reads) = counted_job(hdr_panorama(4), known(), None, 1e12);
    let e = job.run(&|_, _| true).err().unwrap_or_default();
    assert!(e.starts_with("6 photos can't be split into brackets of 4: an HDR panorama needs two or more brackets of the same size, so a multiple of 4 photos, at least 8"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "no photo read");
    let tiny = lightcraft_merge::PanoOptions { max_megapixels: 0.05, ..Default::default() };
    for kind in [
        crate::merge::MergeKind::Panorama { pano: tiny.clone() },
        crate::merge::MergeKind::HdrPanorama { hdr: lightcraft_merge::HdrOptions::default(), pano: tiny.clone(), bracket: 3 },
    ] {
        let (job, reads) = counted_job(kind.clone(), known(), None, 1e12);
        let e = job.run(&|_, _| true).err().unwrap_or_default();
        assert!(e.contains("below 0.1 MP, the smallest size limit the stitch keeps"), "{kind:?}: {e}");
        assert_eq!(reads.load(Ordering::SeqCst), 0, "{kind:?}: no photo read");
    }
    // a bracket left to EXIF: five photos can't be divided into two positions by any bracket
    let five = photos_24mp(5).into_iter().map(Some).collect::<Vec<_>>();
    let (job, reads) = counted_job(hdr_panorama(0), five, None, 1e12);
    let e = job.run(&|_, _| true).err().unwrap_or_default();
    assert!(e.starts_with("5 photos can't be split into two or more brackets of the same size"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "no photo read");
    // brackets of 3 divide six photos into two positions: on to reading them (which can't here)
    let (job, _) = counted_job(hdr_panorama(3), known(), None, 1e12);
    assert_eq!(job.run(&|_, _| true).err().as_deref(), Some("/photos/0.ARW: read"));
}

/// Cancelled while its photos are read, a merge reads no more of them.
#[test]
fn a_merge_cancelled_while_reading_reads_no_more_photos() {
    use std::sync::atomic::Ordering;
    let (dir, job) = bracketed_dngs("cancel-reading");
    let (job, reads) = counted(&job, job.sizes.clone(), 1e12, false);
    let e = job.run(&|f, s| !(s == "Reading photos" && f > 0.0)).err();
    assert_eq!(e.as_deref(), Some("cancelled"));
    assert_eq!(reads.load(Ordering::SeqCst), 1, "only the photo being read when it was cancelled");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_merge_cancelled_during_header_planning_reads_no_more_headers() {
    use std::sync::atomic::Ordering;
    let (dir, job) = bracketed_dngs("cancel-header-planning");
    let (job, reads) = counted(&job, vec![None; job.sources.len()], 1e12, false);
    let e = job.run(&|_, _| reads.load(Ordering::SeqCst) == 0).err();
    assert_eq!(e.as_deref(), Some("cancelled"));
    assert_eq!(reads.load(Ordering::SeqCst), 1, "cancellation stops the next unknown header read");
    let _ = std::fs::remove_dir_all(dir);
}

/// Three 480 × 320 bracketed DNGs in a library, and a merge of them planned by the session.
fn bracketed_dngs(tag: &str) -> (std::path::PathBuf, crate::merge::MergeJob) {
    let dir = temp_dir(tag);
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids: Vec<_> = import(&mut s, paths).into_iter().map(lightcraft_catalog::PhotoId).collect();
    let job = s.plan_merge(hdr(), Default::default(), &ids, false).unwrap();
    (dir, job)
}

/// `job` reading through a counter, with `sizes` and `room`; `garbage`: every file reads as junk.
fn counted(
    job: &crate::merge::MergeJob,
    sizes: Vec<Option<crate::merge::PhotoSize>>,
    room: f64,
    garbage: bool,
) -> (crate::merge::MergeJob, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = Arc::new(AtomicUsize::new(0));
    let (inner, counter) = (job.read.clone(), reads.clone());
    let read: crate::merge::ByteReader = Arc::new(move |path: &str| {
        counter.fetch_add(1, Ordering::SeqCst);
        if garbage { Ok(b"not a photo".to_vec()) } else { inner(path) }
    });
    (crate::merge::MergeJob { read, sizes, memory: Some(known(room)), ..job.clone() }, reads)
}

/// A photo the catalog has no size for is sized from its file's header, read but not decoded, and
/// the merge is planned with it; when no header can be read the merge is unplanned, decoded as
/// before (where such a file fails).
#[test]
fn a_photo_of_unknown_size_is_sized_from_its_header() {
    use std::sync::atomic::Ordering;
    let (dir, job) = bracketed_dngs("unknown-size");
    assert!(job.sizes.iter().all(|s| s.is_some_and(|s| (s.width, s.height) == (480, 320) && s.bytes > 0)), "the catalog's sizes: {:?}", job.sizes);
    let unknown = vec![
        None,
        Some(crate::merge::PhotoSize { width: 0, height: 0, bytes: 9, samples: 0, active: 0, whole: false }),
        Some(crate::merge::PhotoSize { width: 1, height: 1, bytes: 9, samples: 1, active: 1, whole: false }),
    ];
    // three 480 × 320 photos need several MB: refused with 4 MB after reading only the headers
    let (small, reads) = counted(&job, unknown.clone(), 4e6, false);
    let e = small.run(&|_, _| true).err().unwrap_or_default();
    assert!(e.starts_with("not enough memory for this HDR merge: with its 3 photos") && e.contains("budget is 3 MB"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 3, "headers only");
    // with the memory: headers, then the photos
    let (fits, reads) = counted(&job, unknown.clone(), 1e9, false);
    assert!(fits.run(&|_, _| true).is_ok());
    assert_eq!(reads.load(Ordering::SeqCst), 6);
    // no header: unplanned, decoded as before, and that fails as before
    let (unreadable, reads) = counted(&job, unknown, 4e6, true);
    let e = unreadable.run(&|_, _| true).err().unwrap_or_default();
    assert!(!e.contains("not enough memory") && e.contains("IMG_0.dng"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 4, "the three headers, then the first decode");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file larger than the catalog says (changed since it was imported) is planned again before it
/// is decoded: refused, naming it, when the plan no longer holds; merged when it still does.
#[test]
fn a_photo_larger_than_the_catalog_says_is_planned_again_before_it_is_decoded() {
    use std::sync::atomic::Ordering;
    let (dir, job) = bracketed_dngs("stale-size");
    let stale = vec![crate::merge::PhotoSize::new(48, 32, 10); 3];
    let (small, reads) = counted(&job, stale.clone(), 4e6, false);
    let e = small.run(&|_, _| true).err().unwrap_or_default();
    assert!(
        e.contains("IMG_0.dng needs more memory to decode than expected: not enough memory for this HDR merge")
            && e.ends_with(". It looks changed since it was imported: synchronize its folder, then merge again"),
        "{e}"
    );
    assert!(e.contains("not enough memory for this HDR merge"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 1, "the first file read, not decoded");
    let (fits, _) = counted(&job, stale, 1e9, false);
    assert!(fits.run(&|_, _| true).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A panorama whose photos don't fit at full size is stitched from smaller frames while it still
/// reaches its floor (here a 0.5 MP size asked for): the result names the photos' own resolution.
/// On a guessed memory too small for even that, it runs as before merges were planned: at full
/// size, the stitch at its floor (the photos' own 9.6 MP).
#[test]
fn a_panorama_of_photos_too_large_for_memory_is_made_from_smaller_frames() {
    let dir = temp_dir("pano-reduced");
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(1600, 1200, 1400.0, &[-40.0, -20.0, 0.0, 20.0, 40.0]).unwrap().into_iter().enumerate() {
        let png =
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&v.to_srgb8()), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids: Vec<_> = import(&mut s, paths).into_iter().map(lightcraft_catalog::PhotoId).collect();
    let small = crate::merge::MergeKind::Panorama { pano: lightcraft_merge::PanoOptions { max_megapixels: 0.5, ..Default::default() } };
    let mut job = s.plan_merge(small, Default::default(), &ids, false).unwrap();
    let sizes: Vec<_> = job.sizes.iter().map(|s| s.unwrap()).collect();
    let file = sizes.iter().map(|s| s.bytes).max().unwrap() as f64;
    // five 1.9 MP photos peak at ~161 MB and a file at full size (four frames beside the fifth
    // decoding), ~130 MB and a file made 1024 px long (the fifth then resampled too)
    let room = 145e6 + file;
    let edge = crate::merge::plan_memory(&job.kind, &sizes, known(room), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
    assert!((1024..1600).contains(&edge), "{edge}");
    job.memory = Some(known(room));
    let r = job.run(&|_, _| true).unwrap().info;
    assert_eq!(r["used"].as_array().map(Vec::len), Some(5), "{r}");
    assert_eq!(r["limit"], "asked", "{r}");
    let (mp, native) = (r["megapixels"].as_f64().unwrap(), r["nativeMegapixels"].as_f64().unwrap());
    // the size asked for (whole pixels aside); the photos' own resolution, many times that
    assert!(mp <= 0.5 * 1.01 && native > 4.0 * mp, "{r}");
    // the full size on a guessed 1 MB: not refused
    let mut job = s.plan_merge(panorama(), Default::default(), &ids, false).unwrap();
    job.memory = Some(crate::merge::Memory { bytes: 1e6, known: false, limit: crate::merge::Limit::Total });
    let r = job.run(&|_, _| true).unwrap().info;
    assert_eq!(r["used"].as_array().map(Vec::len), Some(5), "{r}");
    assert!(r["megapixels"].as_f64().unwrap() > 2.0, "at its floor, the photos' own size: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A computer whose memory can't be read (Windows, for now) has a guessed allowance (8 GB of RAM):
/// the plan follows it, but a merge it would refuse runs as it did before merges were planned
/// (full size, one photo at a time), since HDR merges like five 67 MP raws (measured at ~5.5 GB)
/// ran there before and may well fit. No check before a decode refuses on the guess either.
#[test]
fn a_guessed_memory_never_refuses_a_merge() {
    use crate::merge::{Memory, PhotoSize, plan_memory};
    use std::sync::atomic::Ordering;
    let guess = |bytes: f64| Memory { bytes, known: false, limit: crate::merge::Limit::Total };
    let raws = vec![PhotoSize::new(10_000, 6_700, 80_000_000).unwrap(); 5];
    assert!(plan_memory(&hdr(), &raws, known(5e9), MIN_PANORAMA_MEGAPIXELS).is_err(), "refused when 5 GB is known");
    let (mut job, reads) = counted_job(hdr(), raws.into_iter().map(Some).collect(), None, 5e9);
    job.memory = Some(guess(5e9));
    assert_eq!(job.plan(guess(5e9), &|_, _| true).map(|(l, _)| (l.edge, l.parallel)), Ok((None, false)));
    assert_eq!(job.run(&|_, _| true).err().as_deref(), Some("/photos/0.ARW: read"), "it runs: the photos are read");
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    for kind in [panorama(), hdr(), hdr_panorama(3)] {
        for preview in [None, Some(crate::merge::PREVIEW_EDGE)] {
            let (job, _) = counted_job(kind.clone(), photos_24mp(6).into_iter().map(Some).collect(), preview, 0.3e9);
            let (load, _) = job.plan(guess(0.3e9), &|_, _| true).unwrap();
            assert_eq!((load.edge, load.parallel), (preview, false), "{kind:?} {preview:?}: as before, one at a time");
            assert!(job.plan(known(0.3e9), &|_, _| true).is_err(), "{kind:?} {preview:?}: refused when the memory is known");
        }
    }
    // what the guess allows is still planned: smaller frames, previews in parallel
    let (job, _) = counted_job(panorama(), photos_24mp(5).into_iter().map(Some).collect(), None, 2.0e9);
    assert_eq!(job.plan(guess(2.0e9), &|_, _| true).map(|(l, _)| l.edge), job.plan(known(2.0e9), &|_, _| true).map(|(l, _)| l.edge));
    assert!(job.plan(guess(2.0e9), &|_, _| true).unwrap().0.edge.is_some());
    let (job, _) = counted_job(panorama(), photos_24mp(6).into_iter().map(Some).collect(), Some(crate::merge::PREVIEW_EDGE), 1e12);
    assert!(job.plan(guess(1e12), &|_, _| true).unwrap().0.parallel);
}

#[test]
fn measured_available_memory_can_refuse_a_merge_without_measured_total_ram() {
    use std::sync::atomic::Ordering;
    let (mut job, reads) = counted_job(hdr(), photos_24mp(5).into_iter().map(Some).collect(), None, 1e12);
    job.memory = Some(crate::merge::merge_room(None, Some(400_u64 << 20), 0));
    let e = job.run(&|_, _| true).err().unwrap();
    assert!(e.contains("memory available when it started") && !e.contains("closing other apps"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "the measured cap is enforced before decoding");
}

/// A raw with a default crop much smaller than its active area (an in-camera aspect or crop mode)
/// demosaics the whole active area, then crops it (`lightcraft_raw::RawImage::develop`, a Bayer
/// mosaic too): its decode is counted at least the demosaiced active area (12 bytes a pixel)
/// beside its frame, not just its picture. A preview's (bilinear) decode always demosaics the
/// whole area.
#[test]
fn a_small_crop_of_a_large_sensor_is_counted_with_its_whole_demosaic() {
    use crate::merge::{PhotoSize, holds};
    let catalog = PhotoSize::new(3000, 2000, 30_000_000).unwrap();
    let sensor = 6000 * 4000;
    let whole = PhotoSize { samples: sensor, active: sensor, whole: true, ..catalog };
    let windowed = PhotoSize { whole: false, ..whole };
    let (frame, demosaic) = (6e6 * 12.0, sensor as f64 * 12.0);
    assert!(whole.decoding(None, false) >= demosaic + frame, "{}", whole.decoding(None, false));
    assert_eq!(whole.decoding(None, false) - windowed.decoding(None, false), demosaic, "a decode of just its crop holds less");
    assert!(windowed.decoding(Some(1024), true) >= demosaic + frame, "a preview demosaics all of it");
    // two of them: planned from the catalog they fit in 600 MB; with the header read before the
    // decode the whole demosaic (288 MB a photo, ~654 MB at the second decode) doesn't
    assert_eq!(holds(&hdr(), &[catalog; 2], known(6e8), None, None), Ok(()));
    assert!(holds(&hdr(), &[whole; 2], known(6e8), None, None).is_err());
    // the header's active area: a linear DNG (three samples a pixel) "demosaics" all of it, which
    // here is its picture, so it holds nothing more
    let dng = lightcraft_merge::synth::bracket_dngs(480, 320, &[0.0]).unwrap().remove(0);
    let header = PhotoSize::from_header(&dng).unwrap();
    assert_eq!((header.width, header.height, header.active, header.whole), (480, 320, 480 * 320, true), "{header:?}");
    assert_eq!(header.decoding(None, false), PhotoSize { whole: false, ..header }.decoding(None, false));
    // a Bayer mosaic without an `OpcodeList3` demosaics its whole active area too
    let bayer = PhotoSize::from_header(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    assert!(bayer.whole, "{bayer:?}");
}

/// A JPEG XL the catalog has no size for is sized from its headers before the merge decodes it
/// (its `read_header` is a small decode), so it is planned and checked like any photo. A preview
/// none of whose photos has a size known runs unplanned, and then decodes one photo at a time.
#[test]
fn a_jpeg_xl_is_planned_from_its_headers_and_an_unplanned_preview_decodes_one_at_a_time() {
    use lightcraft_codecs::{EncodeImage, EncodeMeta, JxlOptions, encode_jxl};
    use std::sync::Arc;
    let img = lightcraft_raster::Rgba8::from_fn(600, 400, |x, y| [(x % 256) as u8, (y % 256) as u8, 90, 255]);
    let jxl = encode_jxl(&EncodeImage::rgba8(&img), &JxlOptions::default(), &EncodeMeta::default()).unwrap();
    let size = crate::merge::PhotoSize::from_header(&jxl).expect("sized from its headers");
    assert_eq!((size.width, size.height, size.bytes), (600, 400, jxl.len() as u64));
    let job = |bytes: Vec<u8>| crate::merge::MergeJob {
        kind: panorama(),
        finish: Default::default(),
        sources: (1..=3).map(|i| (lightcraft_catalog::PhotoId(i), format!("/photos/{i}.jxl"))).collect(),
        preview: Some(crate::merge::PREVIEW_EDGE),
        read: Arc::new(move |_: &str| Ok(bytes.clone())),
        sizes: vec![None; 3],
        memory: None,
        fit_memory: false,
        agreed: None,
    };
    let (load, planned) = job(jxl).plan(known(1e12), &|_, _| true).unwrap();
    assert_eq!(planned, vec![size; 3]);
    assert!(load.parallel, "planned: in parallel when that fits");
    let (load, planned) = job(b"not a photo".to_vec()).plan(known(1e12), &|_, _| true).unwrap();
    assert!(planned.is_empty() && !load.parallel, "unplanned: one at a time");
}

/// An AVIF the catalog has no size for is sized from its boxes before the merge decodes it (its
/// header reader decodes no picture), so it is planned like any photo.
#[test]
fn an_avif_is_planned_from_its_headers() {
    use lightcraft_codecs::{EncodeImage, EncodeMeta, encode_avif};
    let img = lightcraft_raster::Rgba8::from_fn(96, 64, |x, y| [(x * 2) as u8, (y * 3) as u8, 90, 255]);
    let avif = encode_avif(&EncodeImage::rgba8(&img), 70, 10, &EncodeMeta::default()).unwrap();
    let size = crate::merge::PhotoSize::from_header(&avif).expect("sized from its headers");
    assert_eq!((size.width, size.height, size.bytes), (96, 64, avif.len() as u64));
}

/// A panorama whose decode is just over its memory is decoded only as much smaller as it must be:
/// ten 24 MP photos decode at full size in ~3.49 GB, so with 3.4 GB they are made smaller, but not
/// halved (the plan used to keep all frames under the blend's memory, 3.4 GB / 68 bytes = 50 MP:
/// ~2740 px). Frames up to ~133 MP still leave the stitch as large as memory allows (3.4 GB / 68
/// bytes); larger ones would leave less room for its projected tiles and make the panorama smaller.
#[test]
fn a_panorama_just_over_its_memory_is_made_only_a_little_smaller() {
    use crate::merge::{fit_with_floor, plan_memory};
    let (photos, room) = (photos_24mp(10), 3.4e9);
    let edge = plan_memory(&panorama(), &photos, known(room), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
    assert!((4300..6000).contains(&edge), "{edge}");
    let frames = |edge: usize| 10.0 * photos[0].decoded(Some(edge));
    let pano = lightcraft_merge::PanoOptions::default();
    let stitch = |edge: usize| fit_with_floor(&pano, frames(edge), 40.0, known(room)).unwrap().max_megapixels;
    assert!((stitch(edge) - room / 68e6).abs() < 1e-9, "as large as memory allows: {}", stitch(edge));
    assert!(stitch(edge + 100) < stitch(edge), "larger frames make it smaller");
}

/// The check before a decode says a file may have changed since import only when its header
/// disagrees with the catalog in size or file size, not when it is a portrait photo the catalog
/// keeps upright and its raw header doesn't.
#[test]
fn a_portrait_photo_is_not_taken_as_changed_since_import() {
    use crate::merge::{PhotoSize, changed_since_import};
    let catalog = PhotoSize::new(4000, 6000, 30_000_000).unwrap();
    assert!(!changed_since_import(catalog, PhotoSize::new(6000, 4000, 30_000_000).unwrap()), "turned");
    assert!(!changed_since_import(catalog, PhotoSize { samples: 30_000_000, ..catalog }), "its sensor");
    assert!(changed_since_import(catalog, PhotoSize::new(6000, 4500, 30_000_000).unwrap()));
    assert!(changed_since_import(catalog, PhotoSize::new(4000, 6000, 31_000_000).unwrap()));
}

/// `nativeMegapixels` comes from the photos' own sizes: a photo the plan sized as the largest
/// known (its own unknown) counts as its frame, not as that stand-in.
#[test]
fn native_megapixels_come_only_from_real_sizes() {
    use crate::merge::{PhotoSize, photo_areas};
    let (big, small) = (PhotoSize::new(6000, 4000, 9), PhotoSize::new(3000, 2000, 9));
    assert_eq!(photo_areas(&[big, None, small], &[1e6, 2e6, 3e6], 1), vec![(24e6, 1e6), (2e6, 2e6), (6e6, 3e6)]);
    // an HDR panorama's brackets: the largest photo of each, or its frame when one is unknown
    assert_eq!(photo_areas(&[big, small, small, None], &[1e6, 2e6], 2), vec![(24e6, 1e6), (2e6, 2e6)]);
}

/// Frames made smaller for memory keep enough pixels for the panorama to reach its floor: with
/// 6 GB three 100 MP photos are decoded smaller, to at least 80 MP of frames (the floor's pixels
/// over the half a panorama is taken to keep of its frames). With 5 GB they would fit only as
/// ~12 MP of frames (one photo's decode alone holds ~4.9 GB), under that: their floor is known
/// only once their overlap is, so they are decoded as large as fits, and a panorama of smaller
/// frames is not refused after the stitch for coming out under its floor.
#[test]
fn frames_made_smaller_keep_enough_pixels_for_the_floor() {
    use crate::merge::{PhotoSize, holds, plan_memory};
    let photos = vec![PhotoSize::new(10_000, 10_000, 100_000_000).unwrap(); 3];
    assert_eq!(plan_memory(&panorama(), &photos, known(8e9), MIN_PANORAMA_MEGAPIXELS), Ok(None));
    let edge = plan_memory(&panorama(), &photos, known(6e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller");
    assert!(3.0 * photos[0].decoded(Some(edge)) >= 80e6, "{edge}");
    let large = plan_memory(&panorama(), &photos, known(5e9), MIN_PANORAMA_MEGAPIXELS).unwrap().expect("made smaller, not refused");
    assert!(3.0 * photos[0].decoded(Some(large)) < 80e6, "{large}");
    assert!(holds(&panorama(), &photos, known(5e9), Some(large + 1), None).is_err(), "as large as fits");
}

/// A panorama is made smaller than 40 MP to fit its memory only when the user agreed to that before
/// it started ([`crate::merge::MergeJob::fit_memory`]): then down to 1 MP, as a preview is. Five
/// 24 MP photos that don't overlap (a 120 MP canvas) in 2.1 GB are planned either way (the stitch,
/// which knows the canvas, decides the floor), and at the stitch refused at the 40 MP floor and
/// made smaller at 1 MP.
#[test]
fn a_panorama_the_user_agreed_to_make_smaller_goes_under_40_mp() {
    use crate::merge::{MIN_SMALLER_MEGAPIXELS, MergeJob, check_decoded, plan_memory};
    let photos = photos_24mp(5);
    let memory = known(2.1e9);
    let (mut job, _) = counted_job(panorama(), photos.iter().copied().map(Some).collect(), None, memory.bytes);
    // planned at the job's floor, then checked at the stitch as its run checks it
    let stitch = |job: &MergeJob| -> Result<(), String> {
        let edge = plan_memory(&panorama(), &photos, memory, job.least())?;
        let frame = photos[0].decoded(edge);
        let areas = vec![(photos[0].decoded(None), frame); 5];
        let used = [0, 1, 2, 3, 4];
        check_decoded(&lightcraft_merge::PanoOptions::default(), 5.0 * frame, 5.0 * frame / 1e6, &used, &areas, memory, job.least())
    };
    assert!(stitch(&job).unwrap_err().starts_with("not enough memory for this panorama: at 40 MP"), "not agreed: refused");
    job.fit_memory = true;
    assert_eq!(stitch(&job), Ok(()), "agreed: made smaller");
    // not even the smallest photos decode: refused either way
    assert!(plan_memory(&panorama(), &photos, known(0.05e9), MIN_SMALLER_MEGAPIXELS).unwrap_err().starts_with("not enough memory"));
    // a preview is made at the lower floor without being told to
    job.fit_memory = false;
    assert!(job.least() > MIN_SMALLER_MEGAPIXELS);
    job.preview = Some(crate::merge::PREVIEW_EDGE);
    assert_eq!(job.least(), MIN_SMALLER_MEGAPIXELS);
}

/// The forecast of a panorama of `photos`, all on a canvas of `canvas` megapixels at their own
/// resolution, each `group` of them one frame.
fn forecast_of(
    kind: &crate::merge::MergeKind,
    photos: &[crate::merge::PhotoSize],
    group: usize,
    canvas: f64,
    room: f64,
) -> Result<Option<crate::merge::Forecast>, String> {
    use crate::merge::{Laid, Photos, forecast};
    let used: Vec<usize> = (0..photos.len() / group).collect();
    let photos = Photos { planned: photos, headers: photos, group };
    let size = scaled(&photos, canvas);
    forecast(kind, &photos, &Laid { size: &size, largest: f64::INFINITY, used: &used }, known(room))
}

/// The size of a canvas of `native` megapixels at the own resolution of `photos`, all of one size, with them
/// decoded at most an edge.
fn scaled<'a>(photos: &'a crate::merge::Photos, native: f64) -> impl Fn(Option<usize>) -> f64 + 'a {
    let px = |edge| photos.stitched(edge).iter().sum::<f64>();
    move |edge| native * (px(edge) / px(None))
}

/// Before a panorama is merged, its forecast says what the full-size merge makes, so the user is
/// told when memory makes it smaller than its photos' resolution and agrees or doesn't merge: the
/// full size when it fits, the size memory allows (`limit: "memory"`) when it doesn't, with
/// `fit_memory` only where the merge refuses it otherwise, and the refusal when the merge is
/// refused whatever it may be made at. An HDR has none (it keeps its photos' size).
#[test]
fn a_panorama_forecast_says_when_memory_makes_it_smaller() {
    let photos = photos_24mp(5);
    let of = |canvas, room| forecast_of(&panorama(), &photos, 1, canvas, room);
    let f = of(100.0, 1e12).unwrap().unwrap();
    assert_eq!((f.megapixels, f.limit, f.fit_memory), (100.0, None, false), "plenty of memory: the full size");
    // full-size photos beside a stitch too small for 40 MP: only with fitMemory
    let f = of(100.0, 2.1e9).unwrap().unwrap();
    assert_eq!((f.limit, f.fit_memory, f.photo_edge), (Some("memory"), true, None), "{f:?}");
    assert!(f.megapixels > 1.0 && f.megapixels < MIN_PANORAMA_MEGAPIXELS, "{f:?}");
    // held to memory but not under the floor: the merge makes it anyway, so not with fitMemory
    // (which would let a far smaller one through unasked)
    let f = of(100.0, 4.0e9).unwrap().unwrap();
    assert!(f.limit == Some("memory") && f.megapixels >= MIN_PANORAMA_MEGAPIXELS && !f.fit_memory, "{f:?}");
    assert!(of(100.0, 0.05e9).unwrap_err().starts_with("not enough memory for this panorama"));
    // a smaller size asked for, which fits: that size, and it says so
    let asked = crate::merge::MergeKind::Panorama { pano: lightcraft_merge::PanoOptions { max_megapixels: 20.0, ..Default::default() } };
    let f = forecast_of(&asked, &photos, 1, 100.0, 1e12).unwrap().unwrap();
    assert_eq!((f.megapixels, f.limit), (20.0, Some("asked")));
    assert_eq!(forecast_of(&hdr(), &photos, 1, 100.0, 1e12), Ok(None));
    // photos overlapping into 20 MP: the floor is their canvas's, not their sum's, and it fits
    let three = vec![crate::merge::PhotoSize::new(4000, 3000, 20_000_000).unwrap(); 3];
    let f = forecast_of(&panorama(), &three, 1, 20.0, 2.0e9).unwrap().unwrap();
    assert_eq!((f.megapixels, f.limit, f.fit_memory), (20.0, None, false), "{f:?}");
    // a little less than its floor fits: refused by default, so it is said however small the difference
    let f = forecast_of(&panorama(), &three, 1, 20.0, 1346.4e6).unwrap().unwrap();
    assert!(f.megapixels < 20.0 && f.megapixels > 20.0 * 0.98, "{f:?}");
    assert_eq!((f.limit, f.fit_memory), (Some("memory"), true), "{f:?}");
    // an HDR panorama: planned bracket by bracket, as its merge is
    let six = photos_24mp(6);
    let of = |room| forecast_of(&hdr_panorama(3), &six, 3, 40.0, room);
    let f = of(1e12).unwrap().unwrap();
    assert_eq!((f.megapixels, f.limit), (40.0, None), "{f:?}");
    let f = of(2.6e9).unwrap().unwrap();
    assert!(f.limit == Some("memory") && f.megapixels < 40.0, "{f:?}");
    let two = forecast_of(&panorama(), &photos_24mp(2), 1, 40.0, 2.6e9).unwrap().unwrap();
    assert_eq!(f.megapixels, two.megapixels, "its stitch holds one frame of each bracket");
    assert!(of(0.3e9).is_err());
}

/// Many overlapping photos decoded smaller to fit make the canvas their pixels supply, which the
/// merge accepts as it comes, however far under 40 MP: the forecast names that size rather than
/// refusing it, says memory is why, and asks for no `fitMemory` the merge doesn't need.
#[test]
fn a_forecast_of_smaller_frames_follows_the_merge_and_does_not_refuse_them() {
    let many = photos_24mp(40);
    let f = forecast_of(&panorama(), &many, 1, 25.0, 3.0e9).unwrap().unwrap();
    assert!(f.photo_edge.is_some() && f.limit == Some("memory"), "{f:?}");
    assert!(f.megapixels < 25.0 && !f.fit_memory, "{f:?}");
}

/// A canvas held to the longest edge a panorama may have isn't made smaller by memory: nothing to
/// agree to.
#[test]
fn a_forecast_held_to_the_longest_edge_is_not_put_down_to_memory() {
    use crate::merge::{Laid, Photos, forecast};
    let photos = photos_24mp(5);
    let at = |room| {
        let photos = Photos { planned: &photos, headers: &photos, group: 1 };
        let laid = Laid { size: &scaled(&photos, 100.0), largest: 60.0, used: &[0, 1, 2, 3, 4] };
        forecast(&panorama(), &photos, &laid, known(room)).unwrap().unwrap()
    };
    let (roomy, tight) = (at(1.0e10), at(4.4e9));
    assert_eq!((roomy.megapixels, roomy.limit), (60.0, Some("size")), "{roomy:?}");
    assert_eq!((tight.megapixels, tight.limit), (60.0, Some("size")), "fits 60 MP, not 100: {tight:?}");
}

/// Nor is one held to the most a panorama may have, or to the size asked for, when memory takes next to nothing off it.
#[test]
fn a_forecast_a_little_under_the_size_asked_for_is_not_put_down_to_memory() {
    let photos = photos_24mp(5);
    for (asked, limit) in [(lightcraft_merge::pano::MAX_MEGAPIXELS, "size"), (200.0, "asked")] {
        let kind = crate::merge::MergeKind::Panorama { pano: lightcraft_merge::PanoOptions { max_megapixels: asked, ..Default::default() } };
        // memory whose stitch holds this share of the size asked for
        let at = |share: f64| forecast_of(&kind, &photos, 1, 600.0, asked * share * 68e6).unwrap().unwrap();
        let (near, far) = (at(0.99), at(0.9));
        assert!(near.megapixels < asked && near.limit == Some(limit), "{near:?}");
        assert!(far.megapixels < asked && far.limit == Some("memory"), "{far:?}");
    }
}

/// The merge checks its memory as it reads each photo's header, those after it still at the size the catalog has: a
/// forecast is refused where that refuses the merge, though the headers together would fit.
#[test]
fn a_forecast_checks_each_header_as_the_merge_does() {
    use crate::merge::{Laid, Photos, forecast, holds};
    let (large, small) = (photos_24mp(1)[0], crate::merge::PhotoSize::new(4000, 3000, 30_000_000).unwrap());
    let (planned, headers) = ([large, small, large], [large, large, small]);
    let room = known(1.4e9);
    assert!(holds(&panorama(), &headers, room, None, None).is_ok() && holds(&panorama(), &[large; 3], room, None, None).is_err());
    let photos = Photos { planned: &planned, headers: &headers, group: 1 };
    let laid = Laid { size: &scaled(&photos, 40.0), largest: f64::INFINITY, used: &[0, 1, 2] };
    assert!(forecast(&panorama(), &photos, &laid, room).is_err());
}

/// What the stitch of a full-size merge of `photos` says in `room` once its canvas (`canvas`
/// megapixels at their own resolution) is laid out, when the user agreed to `forecast`.
fn agreed_stitch(photos: &[crate::merge::PhotoSize], forecast: crate::merge::Forecast, canvas: f64, room: f64) -> Result<(), String> {
    agreed_stitch_of(&panorama(), photos, 1, forecast, canvas, room)
}

/// [`agreed_stitch`] of a merge of `kind`, each `group` of its photos one frame.
fn agreed_stitch_of(
    kind: &crate::merge::MergeKind,
    photos: &[crate::merge::PhotoSize],
    group: usize,
    forecast: crate::merge::Forecast,
    canvas: f64,
    room: f64,
) -> Result<(), String> {
    let photos = crate::merge::Photos { planned: photos, headers: photos, group };
    agreed_size(kind, &photos, forecast, &scaled(&photos, canvas), room).map(|_| ())
}

/// What a merge is held to when its user agreed to `forecast`, as the command takes it back.
fn agreed_to(forecast: crate::merge::Forecast) -> crate::merge::Agreed {
    let (mut job, _) = counted_job(panorama(), Vec::new(), None, 0.0);
    job.agree(&forecast.json()).unwrap();
    job.agreed.unwrap()
}

/// The megapixels a merge of `photos` makes in `room`, or its refusal, when the user agreed to `forecast` and
/// the canvas has `size` with the photos decoded at most an edge.
fn agreed_size(
    kind: &crate::merge::MergeKind,
    photos: &crate::merge::Photos,
    forecast: crate::merge::Forecast,
    size: &dyn Fn(Option<usize>) -> f64,
    room: f64,
) -> Result<f64, String> {
    use crate::merge::{Laid, MergeKind, check_agreed, fit_in_memory};
    let agreed = agreed_to(forecast);
    let (MergeKind::Panorama { pano } | MergeKind::HdrPanorama { pano, .. }) = kind else { panic!("no panorama") };
    let (mut job, _) = counted_job(kind.clone(), photos.planned.iter().copied().map(Some).collect(), None, room);
    (job.fit_memory, job.agreed) = (forecast.fit_memory, Some(agreed));
    let edge = job.plan(known(room), &|_, _| true)?.0.edge;
    let fit = fit_in_memory(pano, photos.stitched(edge).iter().sum(), known(room))?.max_megapixels;
    let used: Vec<usize> = (0..photos.headers.len() / photos.group).collect();
    let laid = Laid { size, largest: f64::INFINITY, used: &used };
    check_agreed(kind, agreed, fit, edge, photos, &laid, known(room)).map(|()| size(edge).min(fit))
}

/// A merge is held to the size its user agreed to, whatever that is: memory that has dropped since
/// refuses it (saying what fits now, and to open the merge again), a size over 40 MP included, which
/// the merge's own floor would let through. A little less memory than the preview had doesn't.
#[test]
fn a_panorama_memory_now_holds_below_the_size_agreed_to_is_refused() {
    let photos = photos_24mp(5);
    let canvas = 100.0;
    for (before, after) in [(1e12, 3.5e9), (4.0e9, 3.2e9), (2.6e9, 1.6e9)] {
        let f = forecast_of(&panorama(), &photos, 1, canvas, before).unwrap().unwrap();
        let at = |room| agreed_stitch(&photos, f, canvas, room);
        assert_eq!(at(before), Ok(()), "the memory the preview had: {f:?}");
        assert_eq!(at(before * 0.99), Ok(()), "a little less: {f:?}");
        assert_eq!(at(before * 2.0), Ok(()), "more: {f:?}");
        let now = forecast_of(&panorama(), &photos, 1, canvas, after).unwrap().unwrap();
        assert!(before < 4e9 || now.megapixels > MIN_PANORAMA_MEGAPIXELS, "over the merge's own floor: {now:?}");
        let e = at(after).unwrap_err();
        assert!(e.starts_with("not enough memory for this panorama at about"), "{e}");
        assert!(e.contains(&format!("about {} MP now", (now.megapixels * 10.0).round() / 10.0)), "what fits now ({now:?}): {e}");
        assert!(e.ends_with("open the merge again"), "{e}");
    }
    // an HDR panorama's stitch holds one frame of each bracket
    let six = photos_24mp(6);
    let at = |room| forecast_of(&hdr_panorama(3), &six, 3, 40.0, room).unwrap().unwrap();
    let (f, now) = (at(2.6e9), at(2.0e9));
    let stitch = |room| agreed_stitch_of(&hdr_panorama(3), &six, 3, f, 40.0, room);
    assert_eq!(stitch(2.6e9), Ok(()), "{f:?}");
    let e = stitch(2.0e9).unwrap_err();
    assert!(e.contains(&format!("about {} MP now", (now.megapixels * 10.0).round() / 10.0)), "what fits now ({now:?}): {e}");
}

/// The slack a merge has under the size its forecast showed is for one the user agreed to have made smaller.
/// Shown the full size nobody was asked, so memory that has dropped since refuses it a little under that, and
/// under 40 MP however little smaller it is.
#[test]
fn a_panorama_shown_at_full_size_is_not_made_smaller_unasked() {
    let photos = photos_24mp(3);
    // memory whose stitch holds `mp` megapixels
    let room = |mp: f64| mp * 68e6;
    let stitch = |canvas, before, after| {
        let f = forecast_of(&panorama(), &photos, 1, canvas, room(before)).unwrap().unwrap();
        (f.limit, agreed_stitch(&photos, f, canvas, room(after)))
    };
    let refused = |(limit, r): (Option<&str>, Result<(), String>)| {
        assert_eq!(limit, None, "shown at full size");
        r.unwrap_err()
    };
    let e = refused(stitch(42.0, 42.5, 39.0));
    assert!(e.contains("at about 42 MP, the size its preview showed: it would be about 39 MP now"), "{e}");
    refused(stitch(60.0, 60.5, 56.0));
    assert_eq!(stitch(60.0, 60.5, 59.5), (None, Ok(())), "full size all the same");
    refused(stitch(40.3, 41.0, 39.8));
    assert_eq!(stitch(60.0, 59.2, 59.0), (None, Ok(())), "a little under its full size already when shown");
    refused(stitch(60.0, 59.2, 58.2));
    assert_eq!(stitch(60.0, 42.0, 39.0), (Some("memory"), Ok(())), "agreed to a smaller one");
}

/// Shown a little under the largest size its longest edge or the size asked for lets it have, a panorama is held
/// to that size, not to a little under the one shown as well.
#[test]
fn a_panorama_shown_at_the_size_its_limit_allows_is_not_made_smaller_unasked() {
    use crate::merge::{Laid, MergeKind, Photos, forecast};
    let photos = photos_24mp(5);
    let photos = Photos { planned: &photos, headers: &photos, group: 1 };
    // memory whose stitch holds `mp` megapixels
    let room = |mp: f64| mp * 68e6;
    let largest = 100.0;
    let size = |edge| scaled(&photos, 120.0)(edge).min(largest);
    let asked = MergeKind::Panorama { pano: lightcraft_merge::PanoOptions { max_megapixels: 99.0, ..Default::default() } };
    for (kind, full, limit) in [(panorama(), 100.0, "size"), (asked, 99.0, "asked")] {
        let laid = Laid { size: &scaled(&photos, 120.0), largest, used: &[0, 1, 2, 3, 4] };
        let shown = 98.5;
        let f = forecast(&kind, &photos, &laid, known(room(shown))).unwrap().unwrap();
        assert!(f.limit == Some(limit) && f.megapixels < full, "{f:?}");
        let made = |mp| agreed_size(&kind, &photos, f, &size, room(mp));
        assert!(made(shown).is_ok(), "{f:?}");
        assert!(made(shown * 0.982).is_err(), "made more than a little under {full} MP: {f:?}");
    }
}

/// The longest edge can hold the preview's canvas to less than the merge's, whose photos overlap a little
/// differently. Photos decoded smaller that made the preview's full size then make less than the merge's own: memory
/// does that, and nobody was asked.
#[test]
fn a_panorama_its_longest_edge_lets_be_larger_than_its_preview_is_not_made_smaller_unasked() {
    use crate::merge::{Laid, Photos, forecast};
    let photos = photos_24mp(40);
    let photos = Photos { planned: &photos, headers: &photos, group: 1 };
    let used: Vec<usize> = (0..40).collect();
    let room = 12e9;
    let laid = Laid { size: &scaled(&photos, 320.0), largest: 156.0, used: &used };
    let f = forecast(&panorama(), &photos, &laid, known(room)).unwrap().unwrap();
    assert!(f.limit == Some("size") && f.megapixels == f.full && f.photo_edge.is_some(), "shown at full size: {f:?}");
    let made = |largest: f64, room| agreed_size(&panorama(), &photos, f, &|edge| scaled(&photos, 324.0)(edge).min(largest), room);
    let smaller = scaled(&photos, 324.0)(f.photo_edge);
    assert!(smaller < 0.98 * 168.0, "{smaller} MP of 168");
    let e = made(168.0, room).unwrap_err();
    assert!(e.contains("at about 168 MP, its full size, more than the 156 MP its preview showed"), "{e}");
    assert!(e.contains("it would be about 158.8 MP now"), "{e}");
    assert!(made(168.0, 4.0 * room).is_ok(), "memory to spare");
    assert!(made(160.0, room).is_ok(), "less than 2% under its full size");
}

/// A merge with the memory its preview had is never refused for the size that was shown, however little memory
/// that is: refused, it would show the same size, and be refused, each time it is opened again. Neither is one
/// whose full-size photos overlap a little more than the preview's.
#[test]
fn a_panorama_shown_by_a_preview_is_made_with_the_memory_it_had() {
    use crate::merge::{Laid, MergeKind, Photos, forecast};
    let asked = |mp| MergeKind::Panorama { pano: lightcraft_merge::PanoOptions { max_megapixels: mp, ..Default::default() } };
    let mut smaller = 0;
    for (count, kind, canvas, largest) in [
        (5, panorama(), 60.0, f64::INFINITY),
        (100, asked(25.0), 25.0, f64::INFINITY),
        (40, panorama(), 30.0, f64::INFINITY),
        (40, panorama(), 120.0, 100.0),
        (40, asked(50.0), 120.0, 100.0),
    ] {
        let photos = photos_24mp(count);
        let photos = Photos { planned: &photos, headers: &photos, group: 1 };
        let used: Vec<usize> = (0..count).collect();
        for step in 1..=400 {
            let room = f64::from(step) * 1e8;
            let laid = Laid { size: &scaled(&photos, canvas), largest, used: &used };
            let Ok(Some(f)) = forecast(&kind, &photos, &laid, known(room)) else { continue };
            smaller += u32::from(f.photo_edge.is_some() && f.limit != Some("memory"));
            for overlap in [1.0, 0.97, 0.9] {
                let size = |edge| scaled(&photos, canvas * overlap)(edge).min(largest);
                let made = agreed_size(&kind, &photos, f, &size, room);
                let least = 0.98 * f.megapixels.min(size(f.photo_edge));
                assert!(made.as_ref().is_ok_and(|mp| *mp >= least), "{count} photos, {overlap} of {canvas} MP in {room} bytes: {f:?}: {made:?}");
            }
        }
    }
    assert!(smaller > 0, "none was shown at full size from photos decoded a little smaller");
}

/// The same of photos of two sizes, where the canvas shrinks with the larger ones and its floor with the pixels of
/// all: the forecast takes memory for less than the 1 MP that a canvas of over 1 MP would need by itself.
#[test]
fn a_panorama_of_two_photo_sizes_shown_near_the_least_size_is_made_with_the_memory_it_had() {
    use crate::merge::{Laid, PhotoSize, Photos, forecast};
    let mut sizes = vec![PhotoSize::new(1000, 200, 100_000).unwrap(); 4];
    sizes.extend([PhotoSize::new(2000, 400, 100_000).unwrap(); 5]);
    let photos = Photos { planned: &sizes, headers: &sizes, group: 1 };
    let used: Vec<usize> = (0..sizes.len()).collect();
    for (canvas, room) in [(1.1, 65.5e6), (1.01, 68e6), (1.01, 70e6)] {
        let size = |edge: Option<usize>| canvas * (edge.unwrap_or(2000).min(2000) as f64 / 2000.0).powi(2);
        let laid = Laid { size: &size, largest: f64::INFINITY, used: &used };
        let f = forecast(&panorama(), &photos, &laid, known(room)).unwrap().unwrap();
        assert!(f.limit == Some("memory") && f.photo_edge.is_some(), "{f:?}");
        let made = agreed_size(&panorama(), &photos, f, &size, room);
        assert_eq!(made, Ok(f.megapixels), "{canvas} MP in {room} bytes: {f:?}");
    }
}

/// The slack under a size agreed to doesn't take a panorama under the 1 MP that `fitMemory` alone keeps, nor one
/// that has less than that by its overlap under its own size.
#[test]
fn a_panorama_agreed_to_near_the_least_size_is_not_made_under_it() {
    let photos = vec![crate::merge::PhotoSize::new(800, 600, 480_000).unwrap(); 3];
    let f = forecast_of(&panorama(), &photos, 1, 1.2, 68.5e6).unwrap().unwrap();
    assert!(f.fit_memory && f.megapixels >= 1.0 && f.megapixels < 1.02, "{f:?}");
    assert_eq!(agreed_stitch(&photos, f, 1.2, 68.2e6), Ok(()));
    let e = agreed_stitch(&photos, f, 1.2, 65e6).unwrap_err();
    assert!(e.contains("it can't be made at any size now"), "{e}");
    // memory that holds 0.956 MP of a canvas the full-size photos make 0.98 MP
    assert_eq!(agreed_stitch(&photos, f, 0.98, 68.2e6), Ok(()));
    assert!(agreed_stitch(&photos, f, 0.98, 65e6).is_err());
    // shown under 1 MP, or a little over it, only because its photos are decoded smaller: memory for 1 MP all the same
    let photos = vec![crate::merge::PhotoSize::new(4000, 200, 100_000).unwrap(); 6];
    for (shown, canvas, less) in [(1.7, 1.7, 65.5e6), (1.85, 1.71, 66.5e6)] {
        let f = forecast_of(&panorama(), &photos, 1, shown, 68.5e6).unwrap().unwrap();
        assert!(f.fit_memory && f.photo_edge.is_some() && f.megapixels < 1.02, "{f:?}");
        assert_eq!(agreed_stitch(&photos, f, canvas, 68.5e6), Ok(()), "{f:?}");
        assert!(agreed_stitch(&photos, f, canvas, less).is_err(), "{f:?}");
    }
}

/// One photo larger than the others sets the canvas's scale by its focal length, so decoding only that one smaller
/// takes far more off the canvas than off the photos' pixels together. The size agreed to is held to all of it.
#[test]
fn a_panorama_its_largest_photo_scales_is_not_made_smaller_unasked() {
    use crate::merge::{Laid, PhotoSize, Photos, forecast};
    let mut sizes = vec![PhotoSize::new(4000, 3000, 15_000_000).unwrap(); 12];
    sizes.push(PhotoSize::new(6000, 4000, 30_000_000).unwrap());
    let photos = Photos { planned: &sizes, headers: &sizes, group: 1 };
    let used: Vec<usize> = (0..sizes.len()).collect();
    let canvas = 60.0;
    let size = |edge: Option<usize>| canvas * (edge.unwrap_or(6000).min(6000) as f64 / 6000.0).powi(2);
    let shown = forecast(&panorama(), &photos, &Laid { size: &size, largest: f64::INFINITY, used: &used }, known(4.2e9)).unwrap().unwrap();
    assert_eq!((shown.limit, shown.photo_edge), (None, None), "shown at full size: {shown:?}");
    let made = |room| agreed_size(&panorama(), &photos, shown, &size, room);
    assert_eq!(made(4.2e9), Ok(canvas));
    let mut refused = 0;
    for step in 1..=20 {
        let room = 4.2e9 - f64::from(step) * 2e7;
        match made(room) {
            Ok(mp) => assert!(mp >= canvas * 0.97, "{mp} MP in {room} bytes, unasked"),
            Err(_) => refused += 1,
        }
    }
    assert!(refused > 0, "memory never made it smaller");
}

/// A panorama agreed to from photos decoded smaller is made at that size with more memory as well,
/// where decoding them at full size, now that they fit, would leave the stitch less room; and with
/// less, as long as the photos decoded as its forecast had them still fit beside it.
#[test]
fn a_panorama_agreed_to_from_smaller_photos_is_made_with_other_memory_too() {
    for (photos, canvas, before, rooms) in [(5, 100.0, 1.7e9, [0.98, 1.0, 1.25, 10.0]), (40, 25.0, 4.5e9, [0.8, 1.0, 1.25, 10.0])] {
        let photos = photos_24mp(photos);
        let f = forecast_of(&panorama(), &photos, 1, canvas, before).unwrap().unwrap();
        assert!(f.photo_edge.is_some(), "{f:?}");
        for room in rooms {
            assert_eq!(agreed_stitch(&photos, f, canvas, before * room), Ok(()), "{room} of the memory: {f:?}");
        }
    }
}

/// Photos that take most of the memory at full size: with a little less of it than the preview had they
/// still fit, but leave their stitch too little for the size agreed to. Decoded smaller they leave
/// enough, and it is made. Photos that overlap so much that smaller ones can't make it stay as planned.
#[test]
fn a_panorama_agreed_to_is_made_from_smaller_photos_when_memory_shrinks_a_little() {
    let photos = photos_24mp(3);
    let (canvas, before) = (60.0, 1.55e9);
    let f = forecast_of(&panorama(), &photos, 1, canvas, before).unwrap().unwrap();
    assert_eq!(f.photo_edge, None, "{f:?}");
    let edge = |native, room| {
        let (mut job, _) = counted_job(panorama(), photos.iter().copied().map(Some).collect(), None, room);
        let agreed = crate::merge::Agreed { native, ..agreed_to(f) };
        (job.fit_memory, job.agreed) = (f.fit_memory, Some(agreed));
        job.plan(known(room), &|_, _| true).unwrap().0.edge
    };
    let less = before * 0.95;
    assert_eq!(edge(Some(canvas), before), None, "the memory the preview had");
    assert!(edge(Some(canvas), less).is_some(), "a little less");
    assert_eq!(agreed_stitch(&photos, f, canvas, less), Ok(()), "{f:?}");
    assert_eq!(edge(Some(f.megapixels), less), None, "no canvas to spare");
}

/// Raws whose sensor is larger than their picture, which the catalog keeps: with a little more memory
/// than the preview had, the catalog's sizes say they fit at full size and their headers that they
/// don't. A size agreed to is still made: its photos are decoded as the forecast had them.
#[test]
fn a_panorama_agreed_to_is_not_refused_by_its_headers_with_more_memory() {
    use crate::merge::{Laid, PhotoSize, Photos, forecast, holds};
    let photos = photos_24mp(5);
    let headers: Vec<PhotoSize> =
        photos.iter().map(|&s| PhotoSize { samples: s.samples * 5 / 4, active: s.active * 5 / 4, whole: true, ..s }).collect();
    let before = 2.0e9;
    let sizes = Photos { planned: &photos, headers: &headers, group: 1 };
    let laid = Laid { size: &scaled(&sizes, 25.0), largest: f64::INFINITY, used: &[0, 1, 2, 3, 4] };
    let f = forecast(&panorama(), &sizes, &laid, known(before)).unwrap().unwrap();
    assert!(f.photo_edge.is_some(), "{f:?}");
    let mut unagreed_refused = false;
    for percent in 100..130 {
        let room = known(before * f64::from(percent) / 100.0);
        let (mut job, _) = counted_job(panorama(), photos.iter().copied().map(Some).collect(), None, room.bytes);
        job.fit_memory = true;
        let edge = |job: &crate::merge::MergeJob| job.plan(room, &|_, _| true).unwrap().0.edge;
        unagreed_refused |= holds(&panorama(), &headers, room, edge(&job), None).is_err();
        job.agreed = Some(agreed_to(f));
        assert_eq!(holds(&panorama(), &headers, room, edge(&job), None), Ok(()), "{percent} % of the memory");
    }
    assert!(unagreed_refused, "the headers never mattered");
}

/// Raws whose sensor is larger than their picture, and a little less memory than the preview had: the plan's
/// own edge still makes the size agreed to and leaves room for what their headers add, and it is kept. A
/// larger one that fits only by the catalog's sizes would be refused by the headers.
#[test]
fn a_panorama_agreed_to_keeps_a_plan_that_makes_its_size() {
    use crate::merge::{Laid, PhotoSize, Photos, forecast, holds};
    let photos = photos_24mp(5);
    let headers: Vec<PhotoSize> =
        photos.iter().map(|&s| PhotoSize { samples: s.samples * 5 / 4, active: s.active * 5 / 4, whole: true, ..s }).collect();
    let sizes = Photos { planned: &photos, headers: &headers, group: 1 };
    let laid = Laid { size: &scaled(&sizes, 60.0), largest: f64::INFINITY, used: &[0, 1, 2, 3, 4] };
    let f = forecast(&panorama(), &sizes, &laid, known(2.1e9)).unwrap().unwrap();
    let room = known(2.0e9);
    let (mut job, _) = counted_job(panorama(), photos.iter().copied().map(Some).collect(), None, room.bytes);
    job.fit_memory = true;
    let edge = |job: &crate::merge::MergeJob| job.plan(room, &|_, _| true).unwrap().0.edge;
    assert_eq!(holds(&panorama(), &headers, room, edge(&job), None), Ok(()), "the plan's own edge");
    job.agreed = Some(agreed_to(f));
    assert_eq!(holds(&panorama(), &headers, room, edge(&job), None), Ok(()), "{f:?}");
}

/// Photos that overlap more at full size than in the preview make a smaller panorama whatever the
/// memory: not refused, at full size or decoded smaller as the forecast had them. Memory that has
/// them decoded smaller than that is another matter: refused, naming the size the preview showed.
#[test]
fn a_panorama_smaller_only_by_its_overlap_is_not_refused() {
    let photos = photos_24mp(40);
    for (room, less) in [(1e12, 1.6e9), (2.0e9, 1.6e9)] {
        let f = forecast_of(&panorama(), &photos, 1, 60.0, room).unwrap().unwrap();
        assert_eq!(f.photo_edge.is_some(), room < 1e12, "{f:?}");
        assert_eq!(agreed_stitch(&photos, f, 30.0, room), Ok(()), "half the canvas: {f:?}");
        let e = agreed_stitch(&photos, f, 30.0, less).unwrap_err();
        let shown = format!("at about {} MP, the size its preview showed", (f.megapixels * 10.0).round() / 10.0);
        assert!(e.contains(&shown), "and less memory: {f:?}: {e}");
    }
}

/// Photos that overlap less at full size than in a preview shown at full size make a panorama larger than the
/// one shown. It is held to its own full size, as nobody agreed to less: one memory holds under 40 MP, or more than 2%
/// under it, is refused. The 2% that still count as full size are no reason to. Its preview, opened again, would show
/// full size again, so the refusal offers no smaller size to accept there.
#[test]
fn a_panorama_larger_than_its_full_size_preview_keeps_the_40_mp_floor() {
    let photos = photos_24mp(3);
    let f = forecast_of(&panorama(), &photos, 1, 39.0, 1e12).unwrap().unwrap();
    assert_eq!((f.megapixels, f.limit), (39.0, None), "{f:?}");
    let room = 2_686_000_000.0; // holds a stitch of 39.5 MP
    assert_eq!(agreed_stitch(&photos, f, 39.0, room), Ok(()), "the canvas its preview had");
    assert_eq!(agreed_stitch(&photos, f, 39.8, room), Ok(()), "39.5 of its 39.8 MP");
    assert!(agreed_stitch(&photos, f, 42.0, room).is_err(), "39.5 of its 42 MP");
    assert_eq!(agreed_stitch(&photos, f, 42.0, 1e12), Ok(()), "with memory for it");

    let holds = |mp: f64| mp * 68e6; // the memory of a stitch of `mp`
    let f = forecast_of(&panorama(), &photos, 1, 45.0, holds(45.0)).unwrap().unwrap();
    assert_eq!((f.megapixels, f.limit), (45.0, None), "{f:?}");
    assert_eq!(agreed_stitch(&photos, f, 45.0, holds(45.0)), Ok(()), "the canvas its preview had");
    let e = agreed_stitch(&photos, f, 48.0, holds(45.0)).unwrap_err();
    assert!(e.contains("at about 48 MP, its full size, more than the 45 MP its preview showed: it would be about 45 MP now"), "{e}");
    assert!(e.contains("maxMegapixels to 45 or less") && !e.contains("accept that size"), "{e}");
    assert_eq!(agreed_stitch(&photos, f, 48.0, holds(48.0)), Ok(()), "with memory for all 48 MP");
    // a size asked for is all there is to hold it to, whatever its canvas
    let kind = crate::merge::MergeKind::Panorama { pano: lightcraft_merge::PanoOptions { max_megapixels: 45.0, ..Default::default() } };
    let f = forecast_of(&kind, &photos, 1, 46.0, holds(45.0)).unwrap().unwrap();
    assert_eq!(agreed_stitch_of(&kind, &photos, 1, f, 48.0, holds(45.0)), Ok(()), "45 MP asked for: {f:?}");
}

/// Five ~1.9 MP panorama photos as PNG files, imported: their ids.
fn import_pano_pngs(s: &mut Session, tag: &str) -> (std::path::PathBuf, Vec<lightcraft_catalog::PhotoId>) {
    let dir = temp_dir(tag);
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(1600, 1200, 1400.0, &[-40.0, -20.0, 0.0, 20.0, 40.0]).unwrap().into_iter().enumerate() {
        let png =
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&v.to_srgb8()), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let ids = import(s, paths).into_iter().map(lightcraft_catalog::PhotoId).collect();
    (dir, ids)
}

/// Photos of several sizes: the forecast's canvas is the one their stitch lays out, which one photo of far
/// more pixels than the others doesn't enlarge, though it adds to the pixels merged.
#[test]
fn a_forecast_of_photos_of_several_sizes_is_the_size_their_merge_has() {
    let mut s = Session::new().with_fs();
    let dir = temp_dir("pano-sizes");
    let mut paths = Vec::new();
    for (i, (yaw, scale)) in [(-20.0, 1), (0.0, 2), (20.0, 1)].into_iter().enumerate() {
        let view = lightcraft_merge::synth::pano_views(1200 * scale, 900 * scale, 1050.0 * scale as f64, &[yaw]).unwrap().remove(0);
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&view.to_srgb8()), &lightcraft_codecs::EncodeMeta::default())
            .unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let ids: Vec<_> = import(&mut s, paths).into_iter().map(lightcraft_catalog::PhotoId).collect();
    let run = |preview| {
        let mut job = s.plan_merge(panorama(), Default::default(), &ids, preview).unwrap();
        job.memory = Some(known(1e12));
        job.run(&|_, _| true).unwrap().info
    };
    let (preview, merged) = (run(true), run(false));
    let (forecast, made) = (preview["forecast"]["nativeMegapixels"].as_f64().unwrap(), merged["nativeMegapixels"].as_f64().unwrap());
    assert!((forecast / made - 1.0).abs() < 0.1, "forecast {forecast} MP, made {made} MP");
    let _ = std::fs::remove_dir_all(dir);
}

/// Photos of several sizes, only the largest decoded smaller for memory: the result's own size is the one its canvas
/// has with that photo at full size, as the forecast's is, not one enlarged by all the pixels it lost.
#[test]
fn a_merge_of_photos_of_several_sizes_has_the_native_size_its_canvas_has() {
    use crate::merge::pano_info;
    use lightcraft_merge::{Frame, PanoOptions, Projection};
    let views = lightcraft_merge::synth::pano_views(800, 600, 700.0, &[-20.0, 0.0, 20.0]).unwrap();
    let pano = PanoOptions { projection: Projection::Spherical, ..Default::default() };
    let r = lightcraft_merge::stitch(views.into_iter().map(|v| Frame::from_linear_rec2020(v, None)).collect(), &pano, &|_, _| true).unwrap();
    assert_eq!(r.used.len(), 3);
    let frame = 800.0 * 600.0;
    let native = |photos: [f64; 3]| {
        let info = pano_info(&r, &[], 1, &pano, &pano, &photos.map(|k| (k * frame, frame)), known(1e12));
        info["nativeMegapixels"].as_f64().unwrap()
    };
    let near = |a: f64, b: f64| (a / b - 1.0).abs() < 0.02;
    assert!(near(native([1.0, 4.0, 1.0]), r.native_megapixels), "one larger photo doesn't scale the canvas");
    assert!(near(native([4.0; 3]), 4.0 * r.native_megapixels), "all of them do");
}

/// A preview's `forecast` tells, before the merge, what the merge then makes: with memory for
/// about 3 MP of a panorama of more, the forecast says `limit: "memory"` and its size; the merge
/// is refused at its floor (the photos' own size) unless it was agreed to, by `fitMemory` alone or
/// by the forecast, and comes out at about the size forecast. Started from the forecast it is
/// refused when memory has dropped since, or when a full-size forecast no longer holds; without one
/// it is made as small as memory has it. A guessed memory forecasts nothing.
#[test]
fn a_preview_forecasts_the_size_memory_makes_the_merge() {
    let mut s = Session::new().with_fs();
    let (dir, ids) = import_pano_pngs(&mut s, "pano-forecast");
    let room = 230e6;
    let run = |preview: bool, memory: crate::merge::Memory, fit_memory: bool, forecast: &serde_json::Value| {
        let mut job = s.plan_merge(panorama(), Default::default(), &ids, preview).unwrap();
        job.memory = Some(memory);
        job.fit_memory = fit_memory;
        job.agree(forecast).unwrap();
        job.run(&|_, _| true).map(|o| o.info)
    };
    let none = json!(null);
    let preview = run(true, known(room), false, &none).unwrap();
    let f = &preview["forecast"];
    assert_eq!((&f["limit"], &f["fitMemory"]), (&json!("memory"), &json!(true)), "{preview}");
    let (mp, native) = (f["megapixels"].as_f64().unwrap(), f["nativeMegapixels"].as_f64().unwrap());
    assert!(mp > 1.0 && mp < native, "{f}");
    let e = run(false, known(room), false, &none).unwrap_err();
    assert!(e.starts_with("not enough memory for this panorama: at"), "not agreed: refused: {e}");
    let near = |a: f64, b: f64| (a / b - 1.0).abs() < 0.1;
    let mut alone = Default::default();
    for (fit_memory, forecast) in [(true, &none), (false, f)] {
        alone = run(false, known(room), fit_memory, forecast).unwrap();
        assert_eq!(alone["limit"], "memory", "{alone}");
        assert!(near(alone["megapixels"].as_f64().unwrap(), mp), "made at about the size forecast: {alone} {f}");
        assert!(near(alone["nativeMegapixels"].as_f64().unwrap(), native), "of about the size forecast: {alone} {f}");
    }
    // memory dropped since the preview: refused at the size agreed to, made smaller with fitMemory alone
    let e = run(false, known(room * 0.6), false, f).unwrap_err();
    assert!(e.contains("the size its preview showed") && e.ends_with("open the merge again"), "{e}");
    let smaller = run(false, known(room * 0.6), true, &none).unwrap();
    assert!(smaller["megapixels"].as_f64() < alone["megapixels"].as_f64(), "{smaller} {alone}");
    // plenty of memory: the full size, which a drop since then refuses too
    let f = run(true, known(1e12), false, &none).unwrap()["forecast"].clone();
    assert!(f["limit"].is_null() && f["megapixels"] == f["nativeMegapixels"] && f["fitMemory"] == false, "{f}");
    assert!(run(false, known(room), false, &f).unwrap_err().contains("the size its preview showed"));
    // a guessed memory: not told (a merge is never refused on a guess)
    let guess = crate::merge::Memory { bytes: 1e12, known: false, limit: crate::merge::Limit::Total };
    assert!(run(true, guess, false, &none).unwrap()["forecast"].is_null());
    let _ = std::fs::remove_dir_all(&dir);
}

/// With one photo's own size unknown there is no forecast, neither a smaller size nor a refusal: the plan takes that
/// photo for the largest known, and the smaller panorama that would name may be one the merge needn't make.
#[test]
fn a_photo_of_unknown_size_leaves_the_panorama_without_a_forecast() {
    use crate::merge::{PhotoSize, Photos, fill_unknown, forecast_json};
    use lightcraft_merge::{Frame, PanoOptions};
    let views = lightcraft_merge::synth::pano_views(800, 600, 700.0, &[-20.0, 0.0, 20.0]).unwrap();
    let frames = views.into_iter().map(|v| Frame::from_linear_rec2020(v, None)).collect();
    let r = lightcraft_merge::stitch(frames, &PanoOptions::default(), &|_, _| true).unwrap();
    let forecast = |real: &[Option<PhotoSize>], room: f64| {
        let planned = fill_unknown(real).unwrap();
        forecast_json(&panorama(), &r, &[800.0 * 600.0; 3], real, &Photos { planned: &planned, headers: &planned, group: 1 }, known(room))
    };
    let photo = PhotoSize::new(6000, 4500, 9_000_000);
    let small = forecast(&[photo; 3], 2e9);
    assert_eq!(small["limit"], "memory", "{small}");
    assert!(forecast(&[photo; 3], 1e6)["refused"].is_string());
    for room in [1e6, 2e9, 1e12] {
        assert!(forecast(&[photo, None, photo], room).is_null(), "{room}");
    }
}

/// The merge command takes a preview's `forecast` back, holds the merge to it, and says so when it
/// isn't one or refuses the panorama.
#[test]
fn a_merge_command_is_held_to_its_previews_forecast() {
    let mut s = Session::new().with_fs();
    let (dir, ids) = import_pano_pngs(&mut s, "pano-forecast-command");
    let ids: Vec<u64> = ids.iter().map(|id| id.0).collect();
    let mut merge = |forecast: serde_json::Value| s.execute("merge.panorama", &json!({"ids": ids, "forecast": forecast})).map_err(|e| e.to_string());
    assert!(merge(json!({"refused": "no memory for it"})).unwrap_err().contains("no memory for it"));
    for bad in [json!(true), json!({}), json!({"megapixels": "2"}), json!({"megapixels": 2.0, "photoEdge": "long"})] {
        assert!(merge(bad.clone()).unwrap_err().contains("forecast"), "{bad}");
    }
    let f = json!({"megapixels": 2.0, "photoEdge": null, "limit": null, "fitMemory": false});
    let r = merge(f.clone()).unwrap();
    assert!(r["id"].is_u64(), "{r}");
    // an HDR is never made smaller: it is held to no size
    let e = s.execute("merge.hdr", &json!({"ids": ids, "forecast": f})).unwrap_err().to_string();
    assert!(e.contains("forecast"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}
