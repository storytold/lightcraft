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

/// A panorama whose full size won't fit memory is merged only once its dialog has said the size it
/// will be made at and the user has agreed to it: Merge waits for the preview (which works out the
/// size), then for "Merge at the smaller size" to be ticked, and the merge it starts may then be
/// made under 40 MP to fit (`fitMemory`). A new preview asks again; a panorama that can't be made
/// at all says why, and Merge stays off. With the memory for its full size, nothing is asked.
#[test]
fn a_panorama_made_smaller_for_memory_is_agreed_to_before_it_merges() {
    // the forecast holds for one memory budget: other tests mustn't change it under this one
    let _budget = crate::test_budget::BudgetGuard::hold();
    let dir = std::env::temp_dir().join(format!("lc-merge-smaller-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(800, 600, 700.0, &[-30.0, 0.0, 30.0]).unwrap().into_iter().enumerate() {
        let png =
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&v.to_srgb8()), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    session.execute("library.select", &json!({"ids": ids})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    let opts = crate::merge::MergeDialog::for_command("merge.panorama");
    assert!(crate::merge::holdup(&h.app, &opts).is_some(), "Merge waits for the preview's size");
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some() && h.app.merge.preview_task.is_none()), "the preview rendered");
    h.settle(T);
    // this computer has the memory for the panorama's full size: nothing to agree to
    let forecast = h.app.merge.preview.as_ref().map(|p| p.3["forecast"].clone()).unwrap_or_default();
    assert!(forecast["limit"].is_null(), "{forecast}");
    assert_eq!(crate::merge::holdup(&h.app, &opts), None);
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "merge.fitMemory"), "no notice");

    // the forecast of a computer with the memory for less
    let smaller = json!({"megapixels": 2.4, "nativeMegapixels": 6.1, "limit": "memory", "fitMemory": true});
    let set = |h: &mut Headless, f: serde_json::Value| {
        if let Some(p) = h.app.merge.preview.as_mut() {
            p.3["forecast"] = f;
        }
        h.settle(T);
    };
    set(&mut h, smaller.clone());
    assert_eq!(
        crate::merge::smaller_notice(&smaller).as_deref(),
        Some("Not enough memory for the full size, 6.1 MP: the panorama will be made at about 2.4 MP")
    );
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert!(r["error"].as_str().is_some_and(|e| e.contains("agree to its size first")), "not agreed: {r}");
    assert!(h.app.merge.final_task.is_none() && h.app.ui.dialog.is_some(), "nothing merged, the dialog still open");
    let r = h.request("ui.clickWidget", json!({"id": "merge.fitMemory"}), T);
    assert!(r.get("error").is_none(), "{r}");
    h.settle(T);
    assert!(h.app.merge.smaller_agreed, "ticked");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["result"]["started"], true, "{r}");
    assert!(h.app.merge.final_task.as_ref().is_some_and(|t| t.job.fit_memory), "made smaller to fit, as agreed");
    if let Some(t) = &h.app.merge.final_task {
        t.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));

    // without the dialog nobody agreed: Merge with Last Settings never makes it smaller than 40 MP
    crate::merge::start_last(&mut h.app, "merge.panorama").unwrap();
    assert!(h.app.merge.final_task.as_ref().is_some_and(|t| !t.job.fit_memory));
    if let Some(t) = &h.app.merge.final_task {
        t.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));

    // made smaller, but no smaller than 40 MP: agreed to, it runs at its usual floor, so nothing far
    // smaller than the size named can come of it
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some() && h.app.merge.preview_task.is_none()));
    set(&mut h, json!({"megapixels": 100.0, "nativeMegapixels": 200.0, "limit": "memory", "fitMemory": false}));
    h.request("ui.clickWidget", json!({"id": "merge.fitMemory"}), T);
    h.settle(T);
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["result"]["started"], true, "{r}");
    assert!(h.app.merge.final_task.as_ref().is_some_and(|t| !t.job.fit_memory), "at its usual floor");
    if let Some(t) = &h.app.merge.final_task {
        t.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));

    // the memory budget changes after the user agreed (Settings, an agent): the merge's memory with
    // it, so the forecast no longer holds; the preview is redone, and agreeing starts over
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    assert!(!h.app.merge.smaller_agreed, "agreed to the last dialog's size, not this one's");
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some() && h.app.merge.preview_task.is_none()));
    set(&mut h, smaller.clone());
    h.request("ui.clickWidget", json!({"id": "merge.fitMemory"}), T);
    h.settle(T);
    assert!(h.app.merge.smaller_agreed && crate::merge::holdup(&h.app, &opts).is_none());
    lightcraft_engine::memory::set_budget(lightcraft_engine::memory::budget() + (64 << 20));
    assert!(crate::merge::holdup(&h.app, &opts).is_some(), "Merge waits for a preview of this memory");
    h.step();
    assert!(h.step_until(T, |h| h.app.merge.preview_task.is_none() && crate::merge::holdup(&h.app, &opts).is_none()), "redone");
    assert!(!h.app.merge.smaller_agreed, "agreed to the size the old memory allowed, not this");

    // a panorama that can't be made: it says why, there is nothing to tick, and Merge stays off
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some() && h.app.merge.preview_task.is_none()));
    set(&mut h, json!({"refused": "not enough memory for this panorama: …"}));
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "merge.fitMemory"), "nothing to agree to");
    h.app.merge.smaller_agreed = true;
    let held = crate::merge::holdup(&h.app, &opts).unwrap_or_default();
    assert!(held.starts_with("This panorama can't be merged: not enough memory"), "{held}");
    let _ = std::fs::remove_dir_all(dir);
}
