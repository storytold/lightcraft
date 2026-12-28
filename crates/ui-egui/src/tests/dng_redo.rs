//! Issue #6382: a Redo of Convert to DNG that reads the DNG again first finishes in a task. A control request is
//! answered when the redo is done or refused, not with a success before the catalog has changed.

use std::time::Duration;

use lightcraft_catalog::{Op, PhotoId, Source};
use serde_json::{Value, json};

use crate::control::{ControlRequest, Outcome};
use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(60);

/// A small Bayer raw of our own, written as DNG bytes (the app takes it for a NEF below).
fn bayer_raw() -> Vec<u8> {
    use lightcraft_raw::*;
    let (w, h) = (32usize, 24usize);
    let data: Vec<u16> = (0..w * h).map(|i| 256 + ((i % w) * 300 + (i / w) * 200) as u16).collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(Cfa::bayer("RGGB").unwrap()),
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
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    write_dng(&raw, &DngWriteOptions::default()).unwrap()
}

/// A window whose one photo, `<dir>/shot.nef`, was converted to DNG and the conversion undone. The DNG's path.
fn converted_and_undone(dir: &std::path::Path) -> (Headless, PhotoId, String) {
    let raw = dir.join("shot.nef");
    std::fs::write(&raw, bayer_raw()).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let path = raw.to_string_lossy().to_string();
    s.catalog.apply(Op::Relink { id, file_name: "shot.nef".into(), source: Source::File { path }, format: Some("NEF".into()), kind: None }).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    let r = h.app.run("photo.convertToDng", json!({})).unwrap();
    let dng = r["converted"][0]["path"].as_str().unwrap().to_string();
    h.app.run("edit.undo", json!({})).unwrap();
    assert_ne!(h.app.session.catalog.photo(id).unwrap().library_file(), Some(dng.as_str()), "the undo put the raw back");
    (h, id, dng)
}

fn redo(h: &mut Headless) -> Value {
    h.request("engine.execute", json!({"command": "edit.redo"}), T)
}

#[test]
fn a_control_redo_of_a_converted_dng_answers_with_its_refusal_or_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, id, dng) = converted_and_undone(dir.path());
    let bytes = std::fs::read(&dng).unwrap();

    // the DNG was replaced meanwhile: the caller is told the redo was refused, and nothing changed
    std::fs::write(&dng, b"other pixels").unwrap();
    let before = h.app.session.catalog.photo(id).unwrap().clone();
    let reply = redo(&mut h);
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["error"].as_str().is_some_and(|e| e.contains("DNG changed")), "{reply}");
    assert_eq!(h.app.session.catalog.photo(id).unwrap(), &before);

    // the DNG is back as it was converted: the answer comes once the photo is the DNG again
    std::fs::write(&dng, bytes).unwrap();
    let reply = redo(&mut h);
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["result"].get("redone").is_some(), "the redo's own result, not a pending one: {reply}");
    assert_eq!(h.app.session.catalog.photo(id).unwrap().library_file(), Some(dng.as_str()));
}

#[test]
fn a_redo_refusal_that_nobody_waits_for_is_toasted() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _, dng) = converted_and_undone(dir.path());
    // the check's result is applied only by `tasks::wait`, so what happens before it is in order
    let ctx = egui::Context::default();
    let toast = |h: &mut Headless| h.app.ui.toast.take().map(|t| t.0).unwrap_or_default();
    std::fs::write(&dng, b"other pixels").unwrap();

    // the control caller stopped waiting before the check ended
    let (request, reply) = ControlRequest::new("engine.execute", json!({"command": "edit.redo"}));
    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), Outcome::Later));
    drop(reply);
    assert!(crate::tasks::wait(&mut h.app, &ctx, T));
    let said = toast(&mut h);
    assert!(said.contains("DNG changed"), "{said}");

    // another library is opened while the window's own Redo checks the DNG
    let r = h.app.run("edit.redo", json!({})).unwrap();
    assert_eq!(r["checkingDng"], true, "{r}");
    h.app.run("app.openLibrary", json!({"path": dir.path().join("second").to_string_lossy()})).unwrap();
    assert!(crate::tasks::wait(&mut h.app, &ctx, T));
    let said = toast(&mut h);
    assert!(said.contains("Another library was opened"), "{said}");
}

/// A raw Convert to DNG leaves as it was is named with the reason, which the window would not show otherwise.
#[test]
fn a_photo_convert_to_dng_skips_is_named_with_the_reason() {
    let dir = std::env::temp_dir().join(format!("lc-dng-skip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (mut h, _, dng) = converted_and_undone(&dir);
    h.app.ui.toast = None;
    // a raw that can't be read stays a raw
    let raw = dir.join("shot.nef");
    let good = std::fs::read(&raw).unwrap();
    std::fs::write(&raw, b"not a raw").unwrap();
    let r = h.app.run("photo.convertToDng", json!({})).unwrap();
    let why = r["skipped"][0][1].as_str().unwrap();
    assert_eq!(h.app.ui.toast.take().map(|t| t.0), Some(format!("shot.nef: {why}")));
    // converted, and then already a DNG: nothing to say
    std::fs::write(&raw, good).unwrap();
    let _ = std::fs::remove_file(&dng);
    let r = h.app.run("photo.convertToDng", json!({})).unwrap();
    assert_eq!(r["converted"].as_array().map(Vec::len), Some(1), "{r}");
    let r = h.app.run("photo.convertToDng", json!({})).unwrap();
    assert_eq!(r["skipped"][0][1], "already a DNG");
    assert!(h.app.ui.toast.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
