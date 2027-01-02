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

/// Three overlapping panorama photos imported and selected, and the Panorama dialog open on them
/// with its preview made (this computer has the memory for its full size). The directory is the
/// photos'.
fn panorama_dialog(tag: &str) -> (Headless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-merge-{tag}-{}", std::process::id()));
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
    reopen(&mut h);
    (h, dir)
}

/// Open the Panorama dialog again and wait for its preview.
fn reopen(h: &mut Headless) {
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some() && h.app.merge.preview_task.is_none()), "the preview rendered");
    h.settle(T);
}

/// The preview's forecast, as a computer with other memory makes it.
fn set_forecast(h: &mut Headless, f: serde_json::Value) {
    if let Some(p) = h.app.merge.preview.as_mut() {
        p.3["forecast"] = f;
    }
    h.settle(T);
}

/// Tick "Merge at the smaller size".
fn agree(h: &mut Headless) {
    let r = h.request("ui.clickWidget", json!({"id": "check:merge.fitMemory"}), T);
    assert!(r.get("error").is_none(), "{r}");
    h.settle(T);
}

/// Whether the final merge started may go under 40 MP (`fitMemory`), and the size (megapixels) it was agreed at,
/// which it is refused below; it is stopped.
fn started(h: &mut Headless) -> (bool, Option<f64>) {
    let task = h.app.merge.final_task.as_ref().expect("a merge started");
    let started = (task.job.fit_memory, task.job.agreed.map(|a| a.megapixels));
    task.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    started
}

/// Merge in the dialog, and what it [`started`]: confirmed as its button and `ui.dialog.confirm` do, but with
/// no frame before the task is read, as any frame can find the merge done already.
fn confirmed(h: &mut Headless) -> (bool, Option<f64>) {
    let mut dialog = h.app.ui.dialog.take().expect("the dialog is open");
    let r = crate::dialogs::confirm_open_dialog(&mut h.app, &mut dialog).unwrap();
    assert_eq!(r["started"], true, "{r}");
    started(h)
}

/// A forecast of 2.4 MP from 6.1 MP of photos, which the merge makes only under 40 MP.
fn smaller() -> serde_json::Value {
    json!({"megapixels": 2.4, "nativeMegapixels": 6.1, "limit": "memory", "fitMemory": true})
}

/// A panorama whose full size won't fit memory is merged only once its dialog has said the size it will be made at and
/// the user has agreed to it: Merge waits for the preview (which works out the size), then for "Merge at the smaller
/// size" to be ticked. The merge it starts may go under 40 MP to fit (`fitMemory`) and is held to the size agreed to.
/// With the memory for its full size nothing is asked, and it is held to that size all the same; Merge with Last
/// Settings shows no size, so nobody agreed to one, and it never goes under 40 MP.
#[test]
fn a_panorama_made_smaller_for_memory_is_agreed_to_before_it_merges() {
    let opts = crate::merge::MergeDialog::for_command("merge.panorama");
    let (mut h, dir) = panorama_dialog("smaller");
    let forecast = h.app.merge.preview.as_ref().map(|p| p.3["forecast"].clone()).unwrap_or_default();
    assert!(forecast["limit"].is_null(), "the full size fits here: {forecast}");
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "check:merge.fitMemory"), "no notice");
    assert_eq!(confirmed(&mut h), (false, forecast["megapixels"].as_f64()), "held to the size the preview named");

    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    assert!(crate::merge::holdup(&h.app, &opts).is_some(), "Merge waits for the preview's size");
    reopen(&mut h);
    set_forecast(&mut h, smaller());
    let notice = crate::merge::smaller_notice(&smaller()).unwrap();
    assert!(h.painted_text().join("\n").replace('\n', " ").contains("the panorama will be made at about 2.4 MP"), "the dialog says: {notice}");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert!(r["error"].as_str().is_some_and(|e| e.contains("agree to its size first")), "not agreed: {r}");
    assert!(h.app.merge.final_task.is_none() && h.app.ui.dialog.is_some(), "nothing merged, the dialog still open");
    agree(&mut h);
    assert_eq!(confirmed(&mut h), (true, smaller()["megapixels"].as_f64()), "made smaller to fit, no smaller than agreed");

    crate::merge::start_last(&mut h.app, "merge.panorama").unwrap();
    assert_eq!(started(&mut h), (false, None), "Merge with Last Settings: never under 40 MP, and no size agreed to");

    reopen(&mut h);
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["result"]["started"], true, "{r}");
    assert!(h.app.ui.dialog.is_none(), "the merge runs in the background");
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    let _ = std::fs::remove_dir_all(dir);
}

/// Agreeing to a smaller panorama answers the size its preview named, and only that: opened again, for the same photos
/// or others, the dialog asks again.
#[test]
fn agreeing_to_a_smaller_panorama_holds_only_for_the_size_named() {
    let opts = crate::merge::MergeDialog::for_command("merge.panorama");
    let (mut h, dir) = panorama_dialog("agreed");
    set_forecast(&mut h, smaller());
    agree(&mut h);
    assert_eq!(crate::merge::holdup(&h.app, &opts), None, "agreed");
    reopen(&mut h);
    set_forecast(&mut h, smaller());
    assert!(crate::merge::holdup(&h.app, &opts).is_some(), "agreed to the last dialog's size, not this one's");
    // a preview of other options is another size
    agree(&mut h);
    if let Some(crate::state::Dialog::Merge { opts }) = &mut h.app.ui.dialog {
        opts.fill_edges = !opts.fill_edges;
    }
    h.step();
    assert!(h.step_until(T, |h| h.app.merge.preview_task.is_none() && h.app.merge.retiring.is_none()), "previewed again");
    assert!(!h.app.merge.smaller_agreed, "the new preview names its own size");
    let _ = std::fs::remove_dir_all(dir);
}

/// A panorama that can't be made even smaller says why under the preview; there is nothing to
/// tick, and Merge stays off.
#[test]
fn a_panorama_that_cant_be_made_says_why_and_merge_stays_off() {
    let opts = crate::merge::MergeDialog::for_command("merge.panorama");
    let (mut h, dir) = panorama_dialog("refused");
    set_forecast(&mut h, json!({"refused": "not enough memory for this panorama: …"}));
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "check:merge.fitMemory"), "nothing to agree to");
    h.app.merge.smaller_agreed = true;
    let held = crate::merge::holdup(&h.app, &opts).unwrap_or_default();
    assert!(held.starts_with("This panorama can't be merged: not enough memory"), "{held}");
    let _ = std::fs::remove_dir_all(dir);
}
