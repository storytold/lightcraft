//! Headless tests of the Photo Merge dialog's preview: click to zoom in, drag to pan, click to fit.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(120);

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn press(h: &mut Headless, pos: egui::Pos2, pressed: bool) {
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
}

fn click_at(h: &mut Headless, pos: egui::Pos2) {
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    press(h, pos, true);
    press(h, pos, false);
    h.settle(T);
}

#[test]
fn a_click_on_the_merge_preview_zooms_in_and_a_drag_pans() {
    let dir = std::env::temp_dir().join(format!("lc-merge-zoom-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    for (i, bytes) in lightcraft_merge::synth::bracket_dngs(1600, 1200, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, bytes).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    session.execute("library.select", &json!({"ids": ids})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some() && h.app.merge.preview_task.is_none()), "the preview rendered");
    h.settle(T);
    assert_eq!(h.app.merge.zoom, None, "the preview opens fitted");

    let area = rect(&h, "merge.preview");
    // right of and above the middle: a point of the fitted image whatever its aspect
    let at = area.center() + egui::vec2(area.width() * 0.2, area.height() * -0.1);
    click_at(&mut h, at);
    let (u, v) = h.app.merge.zoom.expect("the click zoomed in");
    assert!(u > 0.55 && v < 0.5, "zoomed in on the point clicked ({u}, {v})");

    // drag left: the image follows the pointer, so a point further right comes to the middle
    let from = area.center();
    let to = from - egui::vec2(60.0, 0.0);
    h.app.synthetic.push(egui::Event::PointerMoved(from));
    press(&mut h, from, true);
    h.step();
    for i in 1..=6 {
        h.app.synthetic.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
        h.step();
    }
    press(&mut h, to, false);
    h.settle(T);
    let (u2, v2) = h.app.merge.zoom.expect("still zoomed in after a drag");
    assert!(u2 > u + 0.01 && (v2 - v).abs() < 1e-3, "the drag panned right ({u}, {v}) → ({u2}, {v2})");

    click_at(&mut h, area.center());
    assert_eq!(h.app.merge.zoom, None, "a second click fits the preview again");
    let _ = std::fs::remove_dir_all(dir);
}

/// A bracket of PNGs without exposure times is merged as it decodes, its camera's tone curve still in it: the dialog
/// says so and why, as the merge's result does for automation (wanikhawar on #4854).
#[test]
fn the_merge_dialog_says_when_a_brackets_tone_curve_is_not_undone() {
    let dir = std::env::temp_dir().join(format!("lc-merge-linear-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (96u32, 64u32);
    let mut paths = Vec::new();
    for (i, gain) in [0.5f32, 1.0, 2.0].iter().enumerate() {
        let bytes: Vec<u8> =
            (0..w * h).flat_map(|p| [((p % w) as f32 * 1.2 * gain).min(255.0) as u8, ((p / w) as f32 * 2.0 * gain).min(255.0) as u8, 90]).collect();
        let png =
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::new(w, h, 3, lightcraft_codecs::Samples::U8(&bytes)), &Default::default())
                .unwrap();
        let p = dir.join(format!("IMG_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    session.execute("library.select", &json!({"ids": ids})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some() && h.app.merge.preview_task.is_none()), "the preview rendered");
    h.settle(T);
    let info = h.app.merge.preview.as_ref().map(|p| p.3.clone()).unwrap_or_default();
    assert_eq!(info["linearReason"], "noExposureTimes", "the merge says why: {info}");
    let text = h.painted_text().join("\n");
    assert!(text.contains("a photo has no exposure time"), "the dialog says so:\n{text}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A virtual copy is its photo's file again: the dialog counts the two as one photo, and refuses them alone before
/// it opens rather than failing in the preview.
#[test]
fn the_merge_dialog_counts_a_photo_and_its_virtual_copy_once() {
    let dir = std::env::temp_dir().join(format!("lc-merge-copy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    for (i, bytes) in lightcraft_merge::synth::bracket_dngs(96, 64, &[-1.0, 1.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, bytes).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let copy = session.execute("photo.virtualCopy", &json!({"ids": [ids[0]]})).unwrap()["ids"][0].as_u64().unwrap();
    session.execute("library.select", &json!({"ids": [ids[0], copy]})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    let alone = crate::merge::open(&mut h.app, "merge.hdr");
    assert!(alone.is_err() && h.app.ui.dialog.is_none(), "one photo is too few: {alone:?}");
    // the menu items stay enabled for the two, and no menu or shortcut shows a merge command's error: the refusal is
    // toasted where it is made, for the dialog and for the "with Last Settings" commands
    for id in ["dialog.mergeHdr", "dialog.mergePanorama", "dialog.mergeHdrPanorama", "merge.hdrLast", "merge.panoramaLast", "merge.hdrPanoramaLast"] {
        h.app.ui.toast = None;
        assert!(h.app.run(id, json!({})).is_err(), "{id} refuses a photo and its copy");
        let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone());
        assert_eq!(toast.as_deref(), Some("select at least 2 photos to merge"), "{id} says why");
        assert!(h.app.ui.dialog.is_none() && h.app.merge.final_task.is_none(), "{id} starts nothing");
    }
    // a photo stacked only with its copy is no bracket set: HDR for Each Bracket Set says so
    h.app.ui.toast = None;
    assert!(h.app.run("merge.hdrBatch", json!({})).is_err(), "a photo and its copy are no bracket set");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone());
    assert_eq!(toast.as_deref(), Some(lightcraft_engine::merge::NO_BRACKET_SETS), "merge.hdrBatch says why");
    assert!(h.app.merge.final_task.is_none() && h.app.merge.batch.is_empty(), "nothing started");
    h.app.ui.toast = None;
    h.app.session.execute("library.select", &json!({"ids": [ids[0], copy, ids[1]]})).unwrap();
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    assert!(h.app.merge.ids.len() < h.app.session.selected().len(), "the copy is not counted");
    let _ = std::fs::remove_dir_all(dir);
}
