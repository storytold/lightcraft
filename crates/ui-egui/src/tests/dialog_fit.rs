//! Issue #781: a dialog taller than the window keeps its title and buttons on screen; its options
//! scroll. On a 1366×768 screen the Export dialog ran off both ends and couldn't be confirmed.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo(size: [f32; 2]) -> Headless {
    let services = Services { png: None, write_shared: Some(std::sync::Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, size, 1.0);
    // let the first renders finish (a render still running at exit can crash in GPU teardown)
    h.settle(T);
    h
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn open(h: &mut Headless, command: &str) {
    let r = h.request("engine.execute", json!({"command": command, "params": {}}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    assert!(h.app.ui.dialog.is_some(), "{command} opens a dialog");
    h.settle(T);
}

/// The dialog lies inside the window, and so do its buttons (`button:dialogCancel` when it has one).
fn assert_fits(h: &Headless, what: &str) {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
    let dialog = rect(h, "dialog:window");
    assert!(screen.contains_rect(dialog), "{what}: dialog {dialog:?} runs off the {screen:?} window");
    let mut buttons = vec!["button:dialogOk"];
    if h.app.widgets.iter().any(|(w, _)| w == "button:dialogCancel") {
        buttons.push("button:dialogCancel");
    }
    for b in buttons {
        let r = rect(h, b);
        assert!(dialog.contains_rect(r), "{what}: {b} {r:?} is outside the dialog {dialog:?}");
    }
}

/// The Export dialog in a window of `size`, set to write small JPEGs to a made-up folder.
fn export_dialog(size: [f32; 2]) -> Headless {
    let mut h = demo(size);
    open(&mut h, "dialog.export");
    if let Some(crate::state::Dialog::Export { full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        *full_size = false;
        *resize = lightcraft_engine::export::Resize::long_edge(64);
        *dir = "/lc-test-out".into();
    }
    h.settle(T);
    h
}

// Scenario: on a 1366×768 screen (and a shorter window) the Export dialog's buttons are on screen and work
#[test]
fn export_dialog_fits_a_short_window_and_its_button_exports() {
    for size in [[1366.0, 690.0], [1366.0, 520.0]] {
        let mut h = export_dialog(size);
        assert_fits(&h, &format!("Export at {size:?}"));
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert!(h.app.ui.dialog.is_none(), "Export closed the dialog at {size:?}");
        assert!(h.app.export.is_some() || h.app.last_export_result.is_some(), "Export started at {size:?}");
        assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    }
}

// Scenario: with or without a watermark, the Export dialog scrolls down to its last row, which ends up in the body's
// visible area (#5663: the preview was left out of the measured height; #6664: rows measured shorter than they draw,
// so the rows under them ran past the end of the scroll)
#[test]
fn export_dialog_scrolls_to_its_last_row() {
    for size in [[800.0, 600.0], [1100.0, 700.0], [1366.0, 690.0]] {
        for watermark in [true, false] {
            let what = format!("at {size:?}, watermark {watermark}");
            let mut h = export_dialog(size);
            if watermark {
                if let Some(crate::state::Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
                    opts.watermark = Some(lightcraft_engine::export::Watermark { text: "© LightCraft".into(), ..Default::default() });
                }
                let shown = h.step_until(T, |h| h.app.widgets.iter().any(|(w, _)| w == "image:exportWatermarkPreview"));
                assert!(shown, "{what}: the watermark preview is shown");
                h.settle(T);
            }
            let dialog = rect(&h, "dialog:window");
            h.request("ui.move", json!({"x": dialog.center().x, "y": dialog.center().y}), T);
            for _ in 0..20 {
                h.request("ui.scroll", json!({"dy": -2000.0}), T);
                h.step();
            }
            h.settle(T);
            let save = rect(&h, "button:exportSavePreset");
            let footer = rect(&h, "button:dialogOk");
            assert!(
                save.bottom() <= footer.top() && save.top() >= dialog.top(),
                "{what}: Save preset {save:?} is out of reach above the footer {footer:?}"
            );
            let body = rect(&h, "dialog:body");
            for id in ["button:exportSavePreset", "field:exportPresetName"] {
                let r = rect(&h, id);
                assert!(body.expand(1.0).contains_rect(r), "{what}: {id} {r:?} is cut off by the body {body:?}");
            }
        }
    }
}

// Scenario: Cancel is on screen too, and closes the dialog
#[test]
fn export_dialog_cancel_is_on_screen_in_a_short_window() {
    let mut h = export_dialog([1366.0, 690.0]);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
    assert!(screen.contains_rect(rect(&h, "button:dialogCancel")));
    h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    h.step();
    h.step();
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.export.is_none() && h.app.last_export_result.is_none(), "nothing exported");
}

// Scenario: a window with room for it shows the Export dialog as before (no scrolling, same size)
#[test]
fn export_dialog_is_unchanged_in_a_tall_window() {
    let h = export_dialog([1600.0, 1000.0]);
    assert_fits(&h, "Export at 1600×1000");
    let dialog = rect(&h, "dialog:window");
    // (846 tall as before #781: the whole dialog, nothing scrolled away, plus the Export to row
    // since #956; 615 wide since the format row gained JPEG XL, #780. On macOS the dialog has one
    // more row, "Add to Apple Photos" (#236), so it is 30 taller there. 8 more since its footer's
    // buttons are the button component's medium size, 30 points, as the welcome's and every dialog's)
    // The framework dialog's title bar and footer are its own, so the exact height is no longer the old window's:
    // the whole dialog still shows unscrolled, no taller than it was.
    let height = if cfg!(target_os = "macos") { 916.0 } else { 886.0 };
    assert!(dialog.height() <= height + 1.0, "{dialog:?}");
    // About 6 points wider than 615.2 since the short choice groups are framework radios kept to one line (the
    // format row with "Original files"); main's chips were narrower. The port owner accepted the wider dialog.
    assert!(dialog.width() >= 614.2 && dialog.width() <= 640.0, "{dialog:?}");
}

// Scenario: other long dialogs fit a short window too, with their buttons on screen
#[test]
fn long_dialogs_fit_a_short_window() {
    let mut h = demo([1000.0, 320.0]);
    for command in [
        "dialog.copySettings",
        "dialog.pasteSettings",
        "dialog.createPreset",
        "dialog.contactSheet",
        "app.settings",
        "app.shortcuts",
        "app.whatsNew",
        "app.about",
        "app.systemInfo",
        "dialog.smartAlbum",
    ] {
        open(&mut h, command);
        assert_fits(&h, command);
        h.app.ui.dialog = None;
        h.settle(T);
    }
}

// Scenario: a list that scrolls on its own (the shortcuts) gets shorter instead of scrolling inside a scrolling dialog
#[test]
fn a_dialog_list_shrinks_to_fit_a_short_window() {
    let mut h = demo([1000.0, 320.0]);
    open(&mut h, "app.shortcuts");
    let shrink = h.view.ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("dialog-list-shrink"))).unwrap_or(0.0);
    assert!(shrink > 0.0, "the list gave up room");
    let dialog = rect(&h, "dialog:window");
    assert!(dialog.height() <= 320.0, "{dialog:?}");
}

/// Settings ▸ Performance: the GPU status line above the controls stays one line whatever it says
/// (without a driver it is a long wgpu message, e.g. on the FreeBSD CI), so the controls below it
/// don't move when the process-wide GPU state changes between two frames (a click aimed at
/// "Memory for caches" then landed on the gap above it).
#[test]
fn gpu_status_never_moves_the_performance_controls() {
    let mut h = demo([1300.0, 820.0]);
    let r = h.request("ui.key", json!({"key": ",", "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "button:settingsTab-performance"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut seen = vec![];
    for gpu in [true, false, true] {
        // the setting is applied process-wide at the next frame, as other tests do
        h.app.ui.settings.gpu = gpu;
        h.step();
        h.step();
        seen.push((gpu, rect(&h, "button:settingsMemory-2"), lightcraft_engine::gpu::unavailable_reason()));
    }
    let first = seen[0].1;
    assert!(seen.iter().all(|(_, r, _)| *r == first), "the memory buttons moved: {seen:?}");
}

/// Settings ▸ Performance says where AI masks run and how long the last photo took (issue #932): before the model
/// loads, its two lines are there all the same, at the end of the tab, so nothing above them moves when it loads.
/// The tab is taller than the dialog, so the test scrolls to its foot first, as a user would, and clicks the
/// choice there (a press on a row scrolled out of view is refused, not delivered).
#[test]
fn performance_tab_shows_where_ai_masks_run() {
    let mut h = demo([1300.0, 820.0]);
    let r = h.request("ui.key", json!({"key": ",", "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "button:settingsTab-performance"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        assert!(!has(&h, "settings:aiMasksDevice"), "a build without AI masks says nothing about them");
        return;
    }
    // (the AI masks lines end the page, below the room for it: scrolled to its foot)
    let r = h.request("ui.hoverWidget", json!({"id": "settings:pageRoom"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.request("ui.scroll", json!({"dy": -5000.0}), T);
    h.settle(T);
    let room = rect(&h, "settings:pageRoom");
    let (device, time) = (rect(&h, "settings:aiMasksDevice"), rect(&h, "settings:aiMasksTime"));
    for (what, r) in [("the choice", rect(&h, "button:settingsAiMasksRunOn-1")), ("the device line", device), ("the time line", time)] {
        assert!(room.contains_rect(r), "{what} {r:?} is in view in {room:?}");
    }
    assert!(device.bottom() <= time.top() + 1.0, "the device line comes first: {device:?} {time:?}");
    let choice = rect(&h, "button:settingsAiMasksRunOn-1");
    assert!(choice.bottom() <= device.top() + 1.0, "the choice of where they run comes first: {choice:?} {device:?}");
    assert!(rect(&h, "button:settingsMemory-2").bottom() < choice.top(), "after the other performance settings");
    let b = h.app.session.segmenter.backend();
    assert!(b["device"].is_null() && b["encodeMs"].is_null(), "nothing loaded or timed yet: {b}");
    // CPU, then Automatic again: the choice applies at once, and nothing moves
    use lightcraft_engine::segment::{CPU_CHOSEN, RunOn};
    for (button, want) in [("button:settingsAiMasksRunOn-1", RunOn::Cpu), ("button:settingsAiMasksRunOn-0", RunOn::Auto)] {
        let r = h.request("ui.clickWidget", json!({"id": button}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert_eq!(h.app.session.segmenter.run_on(), want);
        let fallback = h.app.session.segmenter.backend()["fallback"].clone();
        assert_eq!(fallback == CPU_CHOSEN, want == RunOn::Cpu, "{fallback}");
        // (its text says why it runs on the CPU now, so only its width changes)
        assert_eq!(rect(&h, "settings:aiMasksDevice").min, device.min, "the device line stays put");
    }
}

// Regression for #6039: About reopens after OK, and its backdrop stops intercepting clicks after close.
#[test]
fn about_opens_again_after_ok_closed_it() {
    let mut h = demo([1400.0, 900.0]);
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..2 {
        open(&mut h, "app.about");
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
        assert!(screen.contains_rect(rect(&h, "button:dialogOk")), "About's OK is on screen");
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        assert!(h.app.ui.dialog.is_none(), "OK closed About");

        let photo = h.app.session.visible_cloned().into_iter().find(|&id| Some(id) != h.app.session.active()).expect("another grid photo");
        let r = h.request("ui.clickWidget", json!({"id": format!("thumb:{}", photo.0)}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.session.active(), Some(photo), "grid clicks work after OK");
    }
}
