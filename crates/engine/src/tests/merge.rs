//! Photo Merge through the command layer: synthetic brackets / panorama views on disk → merged
//! DNG next to the sources → imported, selected, Auto Settings / auto crop applied.

use serde_json::json;

use crate::Session;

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
    assert_eq!(mp(fit_in_memory(&full, photos, gb(512.0))), lightcraft_merge::pano::MAX_MEGAPIXELS, "plenty of memory: the full size");
    let m10 = mp(fit_in_memory(&full, photos, gb(10.5)));
    assert!(m10 > 40.0 && m10 < 512.0, "10.5 GB: {m10} MP");
    assert!(mp(fit_in_memory(&full, photos, gb(22.5))) > m10, "more memory, more pixels");
    let asked = lightcraft_merge::PanoOptions { max_megapixels: 20.0, ..full.clone() };
    assert_eq!(mp(fit_in_memory(&asked, photos, gb(10.5))), 20.0, "a size asked for is kept when it fits");
}

/// Issue #3708: a panorama is made smaller to fit its memory down to its floor (40 MP, or a
/// smaller size asked for, or its photos' own resolution when that is less), and says memory held
/// it; a merge whose memory can't hold the floor is refused, naming the floor and the memory it
/// needs and has, rather than made quietly far below it.
#[test]
fn a_panorama_is_made_no_smaller_than_its_floor() {
    use crate::merge::{MIN_PANORAMA_MEGAPIXELS, check_floor, fit_in_memory, panorama_floor, size_limit};
    assert_eq!(MIN_PANORAMA_MEGAPIXELS, 40.0);
    let full = lightcraft_merge::PanoOptions::default();
    let photos = 5.0 * 12e6; // five 12 MP photos: the blend (68 B/px) decides
    // photos that don't overlap: the panorama's own pixels are theirs
    let fit = |pano: &lightcraft_merge::PanoOptions, photos: f64, room: f64| {
        let o = fit_in_memory(pano, photos, room)?;
        check_floor(pano, photos, room, photos / 1e6).map(|()| o.max_megapixels)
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
    assert!(!e.contains("close other apps"), "the budget doesn't grow when other apps close: {e}");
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
    assert_eq!(fit_in_memory(&full, photos, room).map(|o| o.max_megapixels.floor()), Ok(31.0));
    assert_eq!(check_floor(&full, photos, room, 26.0), Ok(()), "the canvas is 26 MP: it fits");
    let e = check_floor(&full, photos, room, 33.0).unwrap_err();
    assert!(e.contains("at 33 MP"), "a canvas over what fits is refused: {e}");
    assert!(e.ends_with("set maxMegapixels to 31.5 or less (command line or MCP)"), "{e}");
    let asked = lightcraft_merge::PanoOptions { max_megapixels: 31.5, ..full.clone() };
    assert_eq!(check_floor(&asked, photos, room, 33.0), Ok(()), "the size the refusal names fits");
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
    let fit = fit_in_memory(&full, photos, 5e6).map(|o| o.max_megapixels);
    assert_eq!(crate::merge::check_floor(&full, photos, 5e6, photos / 1e6), Ok(()));
    assert!(fit.as_ref().is_ok_and(|mp| (*mp - 5e6 / 68.0 / 1e6).abs() < 1e-9), "{fit:?}");
    // 3 MB holds less than the photos: refused, naming their size as the smallest it is made
    let e = crate::merge::check_floor(&full, photos, 3e6, photos / 1e6).unwrap_err();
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

/// Five, three or six 24 MP photos (6000 × 4000), as the catalog knows them.
fn photos_24mp(n: usize) -> Vec<(u32, u32)> {
    vec![(6000, 4000); n]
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

/// Issue #3708: a panorama is planned before its photos are decoded. Five 24 MP photos need ~1.9 GB
/// to decode (12 bytes a pixel held, 20 more for the one decoding): with 2 GB they run at full
/// size; with 1.5 GB they are decoded smaller, as large as fits beside a panorama as large as they
/// are; with 400 MB not even one decodes, and the merge is refused with the memory it needs and has.
#[test]
fn a_panorama_is_planned_before_its_photos_are_decoded() {
    use crate::merge::{MIN_PLANNED_EDGE, plan_memory};
    let photos = photos_24mp(5);
    assert_eq!(plan_memory(&panorama(), &photos, 2e9), Ok(None), "fits: full size, as before");
    assert_eq!(plan_memory(&panorama(), &photos, 1e12), Ok(None));
    let edge = plan_memory(&panorama(), &photos, 1.5e9).unwrap().expect("made smaller");
    // 1.5 GB / 68 bytes = 22 MP of frames: 6000 × √(22 / 120) ≈ 2569 px
    assert!((2500..2600).contains(&edge), "{edge}");
    let e = plan_memory(&panorama(), &photos, 0.4e9).unwrap_err();
    assert!(e.starts_with("not enough memory for this panorama"), "{e}");
    assert!(e.contains(&format!("made {MIN_PLANNED_EDGE} px on the long side")), "{e}");
    assert!(e.contains("needs about 498 MB") && e.contains("may use 381 MB"), "{e}");
    // photos no larger than the smallest frames can't be made smaller
    let small = vec![(1000, 800); 3];
    assert_eq!(plan_memory(&panorama(), &small, 1e9), Ok(None));
    let e = plan_memory(&panorama(), &small, 20e6).unwrap_err();
    assert!(e.contains("even at its least") && e.contains("may use 19 MB"), "{e}");
    for room in [0.0, -1.0, f64::NAN] {
        assert!(plan_memory(&panorama(), &photos, room).unwrap_err().contains("may use 0 MB"), "{room}");
    }
}

/// An HDR is planned before its photos are decoded too, and keeps their resolution: three 24 MP
/// photos (14 bytes a pixel each, 20 of one: ~1.42 GB) run with 1.5 GB and are refused with 1.4 GB.
#[test]
fn an_hdr_is_planned_before_its_photos_are_decoded_and_never_made_smaller() {
    use crate::merge::plan_memory;
    let photos = photos_24mp(3);
    assert_eq!(plan_memory(&hdr(), &photos, 1.5e9), Ok(None));
    let e = plan_memory(&hdr(), &photos, 1.4e9).unwrap_err();
    assert!(e.starts_with("not enough memory for this HDR merge: with its 3 photos at full size,"), "{e}");
    assert!(e.contains("needs about 1420 MB") && e.contains("may use 1335 MB"), "{e}");
}

/// An HDR panorama holds every bracket's photos before it merges them: six 24 MP photos need
/// ~2.5 GB. With 1.5 GB they are decoded smaller (two brackets of three: each merge is a stitch
/// frame), with 400 MB the merge is refused; a bracket left to EXIF is planned as pairs.
#[test]
fn an_hdr_panorama_is_planned_before_its_photos_are_decoded() {
    use crate::merge::plan_memory;
    let photos = photos_24mp(6);
    for bracket in [0, 3] {
        assert_eq!(plan_memory(&hdr_panorama(bracket), &photos, 2.5e9), Ok(None), "{bracket}");
        let edge = plan_memory(&hdr_panorama(bracket), &photos, 1.5e9).unwrap().expect("made smaller");
        assert!((1024..6000).contains(&edge), "{bracket}: {edge}");
        let e = plan_memory(&hdr_panorama(bracket), &photos, 0.4e9).unwrap_err();
        assert!(e.starts_with("not enough memory for this HDR panorama") && e.contains("needs about 514 MB"), "{bracket}: {e}");
    }
    // pairs make more stitch frames than threes: the frames are made no larger
    let pairs = plan_memory(&hdr_panorama(2), &photos, 1.5e9).unwrap().unwrap();
    let threes = plan_memory(&hdr_panorama(3), &photos, 1.5e9).unwrap().unwrap();
    assert!(pairs <= threes, "{pairs} {threes}");
}

/// A merge job whose photos are `sizes` (the catalog's), with `room` bytes, reading through a
/// counter: a merge the plan refuses reads (so decodes) no photo.
fn counted_job(
    kind: crate::merge::MergeKind,
    sizes: Vec<Option<(u32, u32)>>,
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
    let job = crate::merge::MergeJob { kind, finish: Default::default(), sources, preview: None, read, sizes, memory: Some(room) };
    (job, reads)
}

/// No photo is read, let alone decoded, when the plan refuses the merge (issue #3708: the decode
/// ran first and could run out of memory before the merge was sized).
#[test]
fn a_refused_merge_decodes_nothing() {
    use std::sync::atomic::Ordering;
    for kind in [panorama(), hdr(), hdr_panorama(3)] {
        let (job, reads) = counted_job(kind.clone(), photos_24mp(6).into_iter().map(Some).collect(), 0.3e9);
        let e = job.run(&|_, _| true).err().unwrap_or_default();
        assert!(e.starts_with("not enough memory"), "{kind:?}: {e}");
        assert_eq!(reads.load(Ordering::SeqCst), 0, "{kind:?}: no photo read");
        // with the memory, the photos are read (and here can't be)
        let (job, reads) = counted_job(kind.clone(), photos_24mp(6).into_iter().map(Some).collect(), 1e12);
        assert_eq!(job.run(&|_, _| true).err().as_deref(), Some("/photos/0.ARW: read"), "{kind:?}");
        assert_eq!(reads.load(Ordering::SeqCst), 1, "{kind:?}");
    }
}

/// A photo the catalog has no size for is sized from its file's header, read but not decoded, and
/// the merge is planned with it; a file whose header can't be read leaves the merge unplanned,
/// decoded as before (where such a file fails).
#[test]
fn a_photo_of_unknown_size_is_sized_from_its_header() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = temp_dir("unknown-size");
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids: Vec<_> = import(&mut s, paths).into_iter().map(lightcraft_catalog::PhotoId).collect();
    let job = s.plan_merge(hdr(), Default::default(), &ids, false).unwrap();
    assert_eq!(job.sizes, vec![Some((480, 320)); 3], "the catalog's sizes");
    let counted = |job: &crate::merge::MergeJob, garbage: bool| {
        let reads = Arc::new(AtomicUsize::new(0));
        let (inner, counter) = (job.read.clone(), reads.clone());
        let read: crate::merge::ByteReader = Arc::new(move |path: &str| {
            counter.fetch_add(1, Ordering::SeqCst);
            if garbage { Ok(b"not a photo".to_vec()) } else { inner(path) }
        });
        (crate::merge::MergeJob { read, sizes: vec![None, Some((0, 0)), Some((1, 1))], ..job.clone() }, reads)
    };
    // three 480 × 320 photos need ~9.5 MB: refused with 4 MB after reading only the headers
    let (mut small, reads) = counted(&job, false);
    small.memory = Some(4e6);
    let e = small.run(&|_, _| true).err().unwrap_or_default();
    assert!(e.starts_with("not enough memory for this HDR merge: with its 3 photos") && e.contains("needs about 10 MB"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 3, "headers only");
    // with the memory: headers, then the photos
    let (mut fits, reads) = counted(&job, false);
    fits.memory = Some(1e9);
    assert!(fits.run(&|_, _| true).is_ok());
    assert_eq!(reads.load(Ordering::SeqCst), 6);
    // no header: unplanned, decoded as before, and that fails as before
    let (mut unreadable, reads) = counted(&job, true);
    unreadable.memory = Some(4e6);
    let e = unreadable.run(&|_, _| true).err().unwrap_or_default();
    assert!(!e.contains("not enough memory") && e.contains("IMG_0.dng"), "{e}");
    assert_eq!(reads.load(Ordering::SeqCst), 2, "the first header, then its decode");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A panorama whose photos don't fit at full size is stitched from smaller frames: the result says
/// memory held it and names the photos' own resolution.
#[test]
fn a_panorama_of_photos_too_large_for_memory_is_made_from_smaller_frames() {
    let dir = temp_dir("pano-reduced");
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(1600, 1200, 1400.0, &[-25.0, 0.0, 25.0]).unwrap().into_iter().enumerate() {
        let png =
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&v.to_srgb8()), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids: Vec<_> = import(&mut s, paths).into_iter().map(lightcraft_catalog::PhotoId).collect();
    let mut job = s.plan_merge(panorama(), Default::default(), &ids, false).unwrap();
    // three 1.9 MP photos need ~108 MB at full size; with 100 MB they are made 1024 px long
    assert_eq!(crate::merge::plan_memory(&job.kind, &[(1600, 1200); 3], 100e6), Ok(Some(1024)));
    job.memory = Some(100e6);
    let r = job.run(&|_, _| true).unwrap().info;
    assert_eq!(r["used"].as_array().map(Vec::len), Some(3), "{r}");
    assert_eq!(r["limit"], "memory", "{r}");
    let (mp, native) = (r["megapixels"].as_f64().unwrap(), r["nativeMegapixels"].as_f64().unwrap());
    // 100 MB / 68 bytes: at most 1.47 MP; the photos' own resolution is ~2.4 × the frames'
    assert!(mp <= 1.48 && native > 2.0 * mp, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}
