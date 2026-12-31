//! Getting and removing the SAM 3 model from Settings ▸ AI Masks and from the notice that a mask used basic
//! detection. No model is downloaded or loaded; the files are stand-ins.

use std::time::Duration;

use lightcraft_engine::segment::Segmenter;
use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// The model folder of a test, removed again when the test ends, passed or not.
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn settings_removes_the_mask_model_and_the_button_shows_its_size() {
    let dir = Folder(std::env::temp_dir().join(format!("lc-ui-sam-remove-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    for name in ["model.safetensors", "vocab.json", "merges.txt"] {
        std::fs::write(dir.0.join(name), vec![0u8; 2_000_000]).unwrap();
    }
    std::fs::write(dir.0.join("notes.txt"), b"mine").unwrap();
    let mut session = lightcraft_engine::Session::with_demo();
    session.segmenter.dir = Some(dir.0.clone());
    let mut h = Headless::new(LightcraftApp::new(session, Services::default()), [1200.0, 800.0], 1.0);
    h.settle(T);
    let open = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "masks"}}), T);
    assert_eq!(open["ok"], true, "{open}");
    h.settle(T);
    for _ in 0..4 {
        h.step();
    }
    if h.app.session.segmenter.remote_endpoint().is_some() {
        lightcraft_testkit::skip!(Model, "LIGHTCRAFT_SAM3_REMOTE is set: Settings has no local model to remove");
        return;
    }
    if !Segmenter::AVAILABLE {
        // a build without AI masks offers nothing to remove
        assert!(!has(&h, "button:settingsAiMasksRemove"));
        return;
    }
    // Given the model's files, the button names their size
    assert!(has(&h, "button:settingsAiMasksRemove"), "{:?}", h.app.widgets);
    assert!(h.painted_text().iter().any(|t| t.contains("Remove (6.0 MB)")), "{:?}", h.painted_text());
    // When it is pressed
    let r = h.request("ui.clickWidget", json!({"id": "button:settingsAiMasksRemove"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    for _ in 0..4 {
        h.step();
    }
    // Then the model's files are gone, the others stay, and the button with them
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    assert!(dir.0.join("notes.txt").is_file());
    assert!(!has(&h, "button:settingsAiMasksRemove"));
}

/// An app with a photo open, no model, and the public download on (nothing here starts it).
fn without_model(name: &str) -> (Headless, Folder) {
    let dir = Folder(std::env::temp_dir().join(format!("lc-ui-sam-{name}-{}", std::process::id())));
    let mut session = lightcraft_engine::Session::with_demo();
    session.segmenter.dir = Some(dir.0.clone());
    session.segmenter.public_download = true;
    let mut h = Headless::new(LightcraftApp::new(session, Services::default()), [1200.0, 800.0], 1.0);
    h.settle(T);
    (h, dir)
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

/// Whether the sessions of these tests find their model here (a remote worker or mirrors change what is offered).
fn applies(h: &Headless) -> bool {
    let sam = &h.app.session.segmenter;
    if !Segmenter::AVAILABLE || sam.remote_endpoint().is_some() || sam.downloadable(true) {
        lightcraft_testkit::skip!(Feature, "needs a SAM build without a remote worker or mirrors");
        return false;
    }
    true
}

/// The notice that Subject used basic detection leads to the model by pointer and by keyboard.
#[test]
fn the_basic_detection_notice_opens_the_download() {
    for keyboard in [false, true] {
        let (mut h, _dir) = without_model("notice");
        if !applies(&h) {
            return;
        }
        h.app.run("mask.add", json!({"kind": "subject"})).unwrap();
        h.step();
        h.step();
        assert!(has(&h, "toast:install"), "{:?}", h.app.ui.toast);
        if keyboard {
            h.view.ctx.memory_mut(|m| m.request_focus(crate::panels::toast_install_id()));
            h.step();
            let r = h.request("ui.key", json!({"key": "Enter"}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.step();
            h.step();
        } else {
            click(&mut h, "toast:install");
        }
        assert_eq!(h.app.ui.dialog, Some(Dialog::SamModel { then: None, objects: false, error: None }), "keyboard: {keyboard}");
        assert!(h.app.ui.toast.is_none(), "the notice has done its work");
        assert!(!h.app.session.segmenter.download_status().running, "nothing downloads without a yes");
        // another toast has no such button
        h.app.ui.dialog = None;
        h.app.ui.toast = Some(("Edit on".into(), h.app.tick_now() + 10.0, None));
        h.step();
        h.step();
        assert!(!has(&h, "toast:install"));
    }
}

/// Settings offers the download that needs no account; a mask that needs a click asks for the whole model, which only
/// Meta gives, and never starts the download that can't make it.
#[test]
fn an_object_mask_asks_for_the_whole_model_and_the_rest_for_the_public_download() {
    let (mut h, _dir) = without_model("whole");
    if !applies(&h) {
        return;
    }
    h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "masks"}}), T);
    h.settle(T);
    click(&mut h, "button:settingsAiMasksGet");
    assert_eq!(h.app.ui.dialog, Some(Dialog::SamModel { then: None, objects: false, error: None }));
    assert!(has(&h, "button:dialogOk") && !has(&h, "link:samPage"));
    h.app.ui.dialog = Some(Dialog::SamModel { then: Some(("object".into(), "new".into())), objects: true, error: None });
    h.step();
    h.step();
    assert!(has(&h, "link:samPage") && !has(&h, "button:dialogOk"));
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(!h.app.session.segmenter.download_status().running);
}

/// With the public download installed and a mirror for the whole model, Settings offers to download the whole one.
#[test]
fn a_mirror_for_the_whole_model_replaces_the_public_download() {
    let (mut h, dir) = without_model("upgrade");
    if !applies(&h) {
        return;
    }
    std::fs::create_dir_all(&dir.0).unwrap();
    std::fs::write(dir.0.join("model.safetensors"), lightcraft_engine::segment::detector_stand_in()).unwrap();
    for (name, text) in lightcraft_engine::segment::TOKENIZER_STAND_IN {
        std::fs::write(dir.0.join(name), text).unwrap();
    }
    let list = dir.0.join("mirrors.txt");
    std::fs::write(&list, "https://mirror.example/sam3\n").unwrap();
    h.app.session.segmenter.mirrors_file = Some(list);
    h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "masks"}}), T);
    h.settle(T);
    click(&mut h, "button:settingsAiMasksGet");
    assert!(has(&h, "button:dialogOk") && !has(&h, "link:samPage"), "a download, not the steps by hand");
}

/// The height of the box behind the toast whose text holds `text`.
fn toast_height(h: &Headless, text: &str) -> f32 {
    use egui::epaint::Shape;
    let shapes = h.view.painted_shapes();
    let at = shapes
        .iter()
        .find_map(|s| match s {
            Shape::Text(t) if t.galley.job.text.contains(text) => Some(t.visual_bounding_rect().center()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("`{text}` is not painted: {:?} {:?}", h.painted_text(), h.app.ui.toast));
    // (the smallest box around the text: the others are the window's and the dialog's)
    let boxes = shapes.iter().filter_map(|s| match s {
        Shape::Rect(r) if r.rect.contains(at) => Some(r.rect.height()),
        _ => None,
    });
    boxes.fold(f32::INFINITY, f32::min)
}

/// Under a dialog the notice has no button, and no empty row where it would be.
#[test]
fn the_notice_under_a_dialog_leaves_no_row_for_the_button() {
    let (mut h, _dir) = without_model("under");
    if !applies(&h) {
        return;
    }
    h.app.run("mask.add", json!({"kind": "subject"})).unwrap();
    h.step();
    h.step();
    let with_button = toast_height(&h, "basic detection");
    h.app.ui.dialog = Some(Dialog::SamModel { then: None, objects: false, error: None });
    // (a new area's first frame only measures)
    for _ in 0..4 {
        h.step();
    }
    assert!(!has(&h, "toast:install"));
    let under = toast_height(&h, "basic detection");
    assert!(under < with_button, "{under} vs {with_button}");
}

/// The notice that no model was there does not use up the one that the installed model found nobody.
#[test]
fn nobody_found_is_said_after_the_basic_detection_notice() {
    let (mut h, dir) = without_model("twice");
    if !applies(&h) {
        return;
    }
    h.app.run("mask.add", json!({"kind": "subject"})).unwrap();
    assert!(h.app.ui.toast.take().is_some_and(|(t, _, _)| t.contains("Install the SAM 3 model")));
    std::fs::create_dir_all(&dir.0).unwrap();
    std::fs::write(dir.0.join("model.safetensors"), lightcraft_engine::segment::detector_stand_in()).unwrap();
    for (name, text) in lightcraft_engine::segment::TOKENIZER_STAND_IN {
        std::fs::write(dir.0.join(name), text).unwrap();
    }
    let polled = lightcraft_engine::segment::Polled { estimated_subject: true, ..Default::default() };
    let ctx = h.view.ctx.clone();
    h.app.apply_ai_mask_results(&ctx, 0.0, polled);
    assert!(h.app.ui.toast.as_ref().is_some_and(|(t, _, _)| t.contains("Nobody was found")), "{:?}", h.app.ui.toast);
}

/// Files that are there and can't be read are said to be, with the way back: download them again, or remove them.
#[test]
fn settings_offers_a_way_out_of_a_model_that_cannot_be_read() {
    let truncated = br#"{"a":{"dtype":"F32","shape":[4],"data_offsets":[0,16]}}"#;
    let truncated = [&(truncated.len() as u64).to_le_bytes()[..], truncated].concat();
    let empty: &[u8] = b"";
    for (name, weights, tokenizer) in [("truncated", truncated.as_slice(), true), ("empty", empty, false)] {
        let (mut h, dir) = without_model(name);
        if !applies(&h) {
            return;
        }
        std::fs::create_dir_all(&dir.0).unwrap();
        std::fs::write(dir.0.join("model.safetensors"), weights).unwrap();
        for (file, text) in lightcraft_engine::segment::TOKENIZER_STAND_IN {
            std::fs::write(dir.0.join(file), if tokenizer { text } else { "" }).unwrap();
        }
        h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "masks"}}), T);
        h.settle(T);
        assert!(h.painted_text().iter().any(|t| t.contains("can't be read")), "{name}: {:?}", h.painted_text());
        assert!(has(&h, "button:settingsAiMasksRemove"), "{name}");
        click(&mut h, "button:settingsAiMasksGet");
        assert!(has(&h, "button:dialogOk"), "{name}: a download to replace it");
    }
}

/// A mirror set while the offer is open: the press that was aimed at the smaller download starts nothing, and the new
/// size takes a press of its own.
#[test]
fn a_press_never_agrees_to_an_offer_that_changed_under_it() {
    let (mut h, dir) = without_model("changed");
    if !applies(&h) {
        return;
    }
    h.app.open_sam_setup();
    h.step();
    h.step();
    assert_eq!(h.app.ui.sam_offered.map(|o| o.bytes), Some(lightcraft_engine::segment::DETECTOR_BYTES));
    std::fs::create_dir_all(&dir.0).unwrap();
    let list = dir.0.join("mirrors.txt");
    std::fs::write(&list, "https://mirror.invalid/sam3\n").unwrap();
    h.app.session.segmenter.mirrors_file = Some(list);
    click(&mut h, "button:dialogOk");
    assert!(!h.app.ui.sam_downloading && !h.app.session.segmenter.download_status().running);
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::SamModel { error: Some(e), .. }) if e.contains("changed")), "{:?}", h.app.ui.dialog);
    assert_eq!(h.app.ui.sam_offered.map(|o| o.bytes), Some(lightcraft_engine::segment::MODEL_BYTES));
}

/// What a press agrees to is what the dialog shows, through a mirror that goes away and comes back while it is open.
#[test]
fn the_offer_on_screen_is_the_one_a_press_agrees_to() {
    use lightcraft_engine::segment::{DETECTOR_BYTES, MODEL_BYTES, size_text};
    let (mut h, dir) = without_model("offer");
    if !applies(&h) {
        return;
    }
    std::fs::create_dir_all(&dir.0).unwrap();
    let list = dir.0.join("mirrors.txt");
    std::fs::write(&list, "https://mirror.invalid/sam3\n").unwrap();
    h.app.session.segmenter.mirrors_file = Some(list.clone());
    h.app.open_sam_setup();
    let shown = |h: &mut Headless| {
        h.step();
        h.step();
        let texts = h.painted_text();
        let sizes: Vec<u64> = [MODEL_BYTES, DETECTOR_BYTES].into_iter().filter(|b| texts.iter().any(|t| t.contains(&size_text(*b)))).collect();
        assert_eq!(sizes.len(), 1, "{texts:?}");
        assert_eq!(h.app.ui.sam_offered.map(|o| o.bytes), Some(sizes[0]), "the size on screen is the one agreed to");
        sizes[0]
    };
    assert_eq!(shown(&mut h), MODEL_BYTES);
    h.app.session.segmenter.mirrors_file = None;
    shown(&mut h);
    h.app.session.segmenter.mirrors_file = Some(list);
    shown(&mut h);
    // gone again when the button is pressed: nothing starts, and the offer there is now takes its place
    h.app.session.segmenter.mirrors_file = None;
    click(&mut h, "button:dialogOk");
    assert!(!h.app.ui.sam_downloading && !h.app.session.segmenter.download_status().running);
    assert_eq!(shown(&mut h), DETECTOR_BYTES);
}

/// Pasting an Object mask before any model is there leads to the whole model, not to the download that can't select at a
/// point; pasting a description leads to that download.
#[test]
fn a_first_install_paste_offers_a_model_that_can_do_it() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, SegMask};
    for object in [true, false] {
        let (mut h, _dir) = without_model("paste");
        if !applies(&h) {
            return;
        }
        let s = &mut h.app.session;
        let source = s.active().unwrap();
        let target = s.catalog.photos().map(|p| p.id).find(|id| *id != source).unwrap();
        let seg = Some(SegMask::from_logits(1, &[8.0]));
        let mut shapes = vec![MaskShape::Prompt { text: "sky".into(), seg: seg.clone(), detail: vec![], edge: 0.0 }];
        if object {
            shapes.push(MaskShape::Object { hint: vec![lightcraft_geom::Point::new(0.5, 0.5)], exclude: vec![], seg, detail: vec![], edge: 0.0 });
        }
        let components = shapes.into_iter().map(|shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }).collect();
        let mut d = (*s.develop_of(source).unwrap()).clone();
        d.masks.push(Mask { id: 1, components, ..Default::default() });
        s.set_develop(source, d, "test").unwrap();
        h.app.run("develop.copy", json!({"groups": ["masks"]})).unwrap();
        h.app.run("develop.paste", json!({"ids": [target.0], "groups": ["masks"]})).unwrap_err();
        h.step();
        h.step();
        assert!(matches!(h.app.ui.dialog, Some(Dialog::SamModel { then: None, .. })), "{:?}", h.app.ui.dialog);
        assert_eq!((has(&h, "link:samPage"), has(&h, "button:dialogOk")), (object, !object), "object: {object}");
    }
}
