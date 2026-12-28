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
        assert_eq!(h.app.ui.dialog, Some(Dialog::SamModel { then: None, error: None }), "keyboard: {keyboard}");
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
    assert_eq!(h.app.ui.dialog, Some(Dialog::SamModel { then: None, error: None }));
    assert!(has(&h, "button:dialogOk") && !has(&h, "link:samPage"));
    h.app.ui.dialog = Some(Dialog::SamModel { then: Some(("object".into(), "new".into())), error: None });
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
    std::fs::File::create(dir.0.join("model.safetensors")).unwrap().set_len(lightcraft_engine::segment::DETECTOR_BYTES).unwrap();
    for name in ["vocab.json", "merges.txt"] {
        std::fs::write(dir.0.join(name), "{}").unwrap();
    }
    let list = dir.0.join("mirrors.txt");
    std::fs::write(&list, "https://mirror.example/sam3\n").unwrap();
    h.app.session.segmenter.mirrors_file = Some(list);
    h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "masks"}}), T);
    h.settle(T);
    click(&mut h, "button:settingsAiMasksGet");
    assert!(has(&h, "button:dialogOk") && !has(&h, "link:samPage"), "a download, not the steps by hand");
}
