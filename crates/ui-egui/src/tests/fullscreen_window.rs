//! Full-screen preview (`F`, `view.fullScreenPreview`) hides the OS title bar by requesting
//! native window full screen when windowed, and restores the windowed state on exit without
//! disturbing pre-existing or manual window full-screen toggles (#3564).

use std::time::Duration;

use egui::{Event, Key, Modifiers, ViewportCommand};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(10);

fn demo_app(tag: &str) -> (crate::tests::fixtures::SyntheticLibrary, Headless) {
    let lib = crate::tests::fixtures::SyntheticLibrary::with_photos(tag, 2);
    let mut app = lib.app();
    app.ui.settings.gpu = false;
    app.services.local_places = Some(Vec::new());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    (lib, h)
}

fn key_down(h: &mut Headless, k: Key) {
    h.app.synthetic.push(Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

fn key_up(h: &mut Headless, k: Key) {
    h.app.synthetic.push(Event::Key { key: k, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

fn key(h: &mut Headless, k: Key) {
    key_down(h, k);
    key_up(h, k);
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

#[test]
fn f_enters_native_fullscreen_and_f_or_escape_restores_windowed_state() {
    let (_lib, mut h) = demo_app("fullscreen-window-toggle");
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen);
    h.window_commands.clear();

    // Single key-down step must enter both preview and native full screen immediately.
    key_down(&mut h, Key::F);
    assert!(h.app.ui.fullscreen, "F enters full-screen preview");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen, "F enters native window full screen on the same frame");
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)]);
    key_up(&mut h, Key::F);

    // Pressing F again performs Stage 1 (workspace layout inside still-fullscreen window) first,
    // then Stage 2 flushes Fullscreen(false) on the following frame.
    h.window_commands.clear();
    key_down(&mut h, Key::F);
    assert!(!h.app.ui.fullscreen, "second F exits full-screen preview immediately");
    assert!(!h.app.presenting_fullscreen(), "Stage 1 restores workspace layout before native exit");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen, "Stage 1 keeps native fullscreen while workspace renders");
    assert!(h.window_commands.is_empty(), "Stage 1 emits no native window command yet");
    assert!(!h.app.window_fullscreen_transitioning(), "transition guard waits for Stage 2");
    key_up(&mut h, Key::F);
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen, "Stage 2 restores windowed state");
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)]);
    assert!(h.app.window_fullscreen_transitioning(), "transition guard arms for Stage 2");
    assert!(!h.app.presenting_fullscreen(), "Stage 2 keeps workspace layout without flashing preview");

    // Re-enter with F, then exit with Escape (key_down = Stage 1, key_up = Stage 2).
    h.window_commands.clear();
    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen && h.app.window_is_fullscreen && h.window_fullscreen);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)]);

    h.window_commands.clear();
    key_down(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen && !h.app.presenting_fullscreen(), "Escape Stage 1 restores workspace");
    assert!(h.window_fullscreen && h.window_commands.is_empty(), "Escape Stage 1 keeps native fullscreen");
    key_up(&mut h, Key::Escape);
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen, "Escape Stage 2 restores windowed state");
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)]);
}

#[test]
fn full_screen_preview_preserves_preexisting_window_fullscreen() {
    let (_lib, mut h) = demo_app("fullscreen-window-preexisting");
    run(&mut h, "view.enterFullScreen", json!({"on": true}));
    h.step();
    assert!(h.app.window_is_fullscreen && h.window_fullscreen);
    h.window_commands.clear();

    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen, "F enters full-screen preview");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen);
    assert!(h.window_commands.is_empty(), "preview does not re-request fullscreen when already active");

    key(&mut h, Key::F);
    assert!(!h.app.ui.fullscreen, "F exits full-screen preview");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen, "exiting preview preserves pre-existing native fullscreen");
    assert!(h.window_commands.is_empty());

    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen);
    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen, "Escape exits full-screen preview");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen, "Escape also preserves pre-existing native fullscreen");
    assert!(h.window_commands.is_empty());

    // Exiting native fullscreen from workspace must not flash photo-only preview on the request frame.
    let _ = h.app.run("view.enterFullScreen", json!({"on": false}));
    h.step();
    assert!(h.app.window_fullscreen_transitioning());
    assert!(!h.app.presenting_fullscreen(), "native-only exit from workspace keeps workspace layout");
    h.step();
    assert!(!h.app.window_fullscreen_transitioning() && !h.app.presenting_fullscreen());

    // Entering preview while a manual enterFullScreen(true) is still in flight preserves fullscreen on exit.
    let _ = h.app.run("view.enterFullScreen", json!({"on": true}));
    h.step();
    assert!(h.app.window_fullscreen_transitioning());
    h.app.window_is_fullscreen = false; // simulate stale host report before OS acknowledges
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert!(h.app.ui.fullscreen && h.app.window_is_fullscreen && h.window_fullscreen);
    h.window_commands.clear();
    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen);
    assert!(h.app.window_is_fullscreen && h.window_fullscreen, "in-flight manual fullscreen stays active after preview exit");
    assert!(h.window_commands.is_empty());
}

#[test]
fn manual_window_fullscreen_toggle_during_preview_takes_ownership() {
    let (_lib, mut h) = demo_app("fullscreen-window-manual");

    // Enter preview (native fullscreen ON), then manually toggle window fullscreen OFF via Ctrl/Cmd+Shift+F.
    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen && h.app.window_is_fullscreen && h.window_fullscreen);
    h.window_commands.clear();

    let result = run(&mut h, "view.enterFullScreen", json!({}));
    assert_eq!(result["windowFullscreen"], false);
    h.step();
    assert!(h.app.ui.fullscreen, "manual window toggle does not exit photo preview");
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen, "manual toggle takes window back to windowed");
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)]);

    h.window_commands.clear();
    key(&mut h, Key::F);
    assert!(!h.app.ui.fullscreen);
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen);
    assert!(h.window_commands.is_empty(), "leaving preview after manual toggle off sends no redundant Fullscreen(false)");

    // Enter preview (native fullscreen ON), toggle OFF then back ON manually, then exit via Escape.
    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen && h.app.window_is_fullscreen && h.window_fullscreen);
    let r_off = run(&mut h, "view.enterFullScreen", json!({}));
    assert_eq!(r_off["windowFullscreen"], false);
    h.step();
    let r_on = run(&mut h, "view.enterFullScreen", json!({}));
    assert_eq!(r_on["windowFullscreen"], true);
    h.step();
    assert!(h.app.ui.fullscreen && h.app.window_is_fullscreen && h.window_fullscreen);

    h.window_commands.clear();
    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen, "Escape exits photo preview");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen, "manual fullscreen ON stays in effect after leaving preview");
    assert!(h.window_commands.is_empty());
}

#[test]
fn exiting_preview_via_other_commands_or_ui_set_restores_windowed_state() {
    let (_lib, mut h) = demo_app("fullscreen-window-exits");

    for (label, exit_fn) in [
        (
            "view.colorMixer",
            Box::new(|h: &mut Headless| {
                run(h, "view.colorMixer", json!({"tab": "mixer"}));
            }) as Box<dyn FnOnce(&mut Headless)>,
        ),
        (
            "photo.convertNegative",
            Box::new(|h: &mut Headless| {
                run(h, "photo.convertNegative", json!({}));
            }),
        ),
        (
            "tool.enablePainting",
            Box::new(|h: &mut Headless| {
                run(h, "tool.enablePainting", json!({}));
            }),
        ),
        (
            "ui.set fullscreen false",
            Box::new(|h: &mut Headless| {
                let r = h.request("ui.set", json!({"fullscreen": false}), T);
                assert_eq!(r["ok"], true, "{r}");
            }),
        ),
    ] {
        run(&mut h, "view.fullScreenPreview", json!({}));
        h.step();
        assert!(h.app.ui.fullscreen && h.app.window_is_fullscreen && h.window_fullscreen, "{label}: entered preview");
        h.window_commands.clear();

        exit_fn(&mut h);
        h.step();
        assert!(!h.app.ui.fullscreen, "{label}: exited preview");
        assert!(!h.app.window_is_fullscreen && !h.window_fullscreen, "{label}: restored windowed state");
        assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)], "{label}: sent Fullscreen(false)");
    }

    // Pending window_fullscreen survives ui.set before the frame runs.
    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    assert_eq!(h.app.ui.window_fullscreen, Some(true));
    let r = h.request("ui.set", json!({"zoom": "fit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)], "pending fullscreen request survives ui.set");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen);

    // Ownership survives a later ui.set so exiting still restores windowed mode.
    h.window_commands.clear();
    let r = h.request("ui.set", json!({"zoom": "fit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.window_commands.is_empty());

    run(&mut h, "view.fullScreenPreview", json!({}));
    h.step();
    assert!(!h.app.ui.fullscreen);
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen, "restoration survives ui.set");
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)]);
}

#[test]
fn f_without_active_photo_or_remapped_shortcut_leaves_window_alone() {
    // Without an active photo, pressing F is a no-op and must not hijack native full screen.
    let mut empty_app = LightcraftApp::new(lightcraft_engine::Session::new(), Services { png: None, ..Default::default() });
    empty_app.ui.settings.gpu = false;
    empty_app.services.local_places = Some(Vec::new());
    let mut empty = Headless::new(empty_app, [1000.0, 700.0], 1.0);
    empty.settle(SETTLE);
    assert_eq!(empty.app.session.active(), None);
    empty.window_commands.clear();
    let r = empty.request("ui.key", json!({"key": "f"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!empty.app.ui.fullscreen);
    assert!(!empty.app.window_is_fullscreen && !empty.window_fullscreen);
    assert!(empty.window_commands.is_empty(), "F without active photo queues no fullscreen request");

    // Reassigning preview must also leave its former key free of the framework's screen-mode cycle.
    let (_lib, mut remapped) = demo_app("fullscreen-window-remapped-key");
    run(&mut remapped, "app.setShortcut", json!({"id": "view.fullScreenPreview", "shortcut": "Space"}));
    remapped.step();
    remapped.window_commands.clear();
    key(&mut remapped, Key::F);
    assert!(!remapped.app.ui.fullscreen, "F no longer opens full-screen preview");
    assert!(!remapped.app.window_is_fullscreen && !remapped.window_fullscreen, "unassigned F leaves the window state alone");
    assert!(remapped.window_commands.is_empty(), "unassigned F queues no window-state change");
}

#[test]
fn rapid_same_frame_toggles_and_direct_slideshow_preserve_window_state() {
    let (_lib, mut h) = demo_app("fullscreen-window-rapid");
    h.window_commands.clear();

    // Toggling on and off before a frame flushes cancels the pending request without Fullscreen(false).
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    assert!(!h.app.ui.fullscreen);
    assert_eq!(h.app.ui.window_fullscreen, None, "rapid toggle cancels unsent native fullscreen request");
    h.step();
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen);
    assert!(h.window_commands.is_empty());

    // Toggling three times in one frame nets a single Fullscreen(true), and exit emits Fullscreen(false).
    for _ in 0..3 {
        assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    }
    assert!(h.app.ui.fullscreen);
    h.step();
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)]);
    assert!(h.app.window_is_fullscreen && h.window_fullscreen);

    h.window_commands.clear();
    run(&mut h, "view.fullScreenPreview", json!({}));
    h.step();
    assert!(!h.app.ui.fullscreen);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)]);
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen);

    // Direct slideshow keeps its existing non-fullscreen window behavior.
    h.window_commands.clear();
    run(&mut h, "view.slideshow", json!({"interval": 60, "fadeDuration": 0, "manual": true}));
    h.step();
    assert!(h.app.ui.fullscreen && h.app.ui.slideshow.is_some());
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen);
    assert!(h.window_commands.iter().all(|c| !matches!(c, ViewportCommand::Fullscreen(_))));
    let r = h.request("ui.set", json!({"zoom": "fit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.fullscreen && h.app.ui.slideshow.is_some(), "unrelated ui.set preserves playback");
    let r = h.request("ui.set", json!({"fullscreen": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.slideshow.is_none());
    assert!(!h.app.ui.fullscreen && !h.app.window_is_fullscreen && !h.window_fullscreen);
}

#[test]
fn windows_maximized_window_unmaximizes_for_fullscreen_and_remaximizes_on_exit() {
    let (_lib, mut h) = demo_app("fullscreen-window-win-max");
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();
    h.window_commands.clear();

    key_down(&mut h, Key::F);
    assert!(h.app.ui.fullscreen);
    assert!(h.app.window_is_fullscreen && h.window_fullscreen);
    assert!(!h.window_maximized, "Windows un-maximizes before entering borderless full screen (winit#4756)");
    assert_eq!(h.window_commands, vec![ViewportCommand::Maximized(false), ViewportCommand::Fullscreen(true)]);
    assert!(h.app.window_fullscreen_transitioning(), "request frame holds layout while OS enters full screen");
    assert!(!h.app.presenting_fullscreen(), "request frame does not flash preview at the old window size");
    key_up(&mut h, Key::F);
    assert!(!h.app.window_fullscreen_transitioning(), "transition settles once host reports fullscreen");
    assert!(h.app.presenting_fullscreen(), "preview presents on the first frame at full-screen size");

    // Stage 1: Escape leaves photo-only preview immediately while keeping native fullscreen.
    h.window_commands.clear();
    key_down(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen);
    assert!(!h.app.presenting_fullscreen(), "Stage 1 renders workspace cleanly inside the still-fullscreen window");
    assert!(h.app.window_is_fullscreen && h.window_fullscreen && !h.window_maximized, "Stage 1 defers native exit");
    assert!(h.window_commands.is_empty(), "Stage 1 sends no native window commands");
    assert!(!h.app.window_fullscreen_transitioning(), "DWM suppression guard does not arm prematurely during Stage 1");

    // Stage 2: after workspace has rendered, flush Fullscreen(false) + Maximized(true) and arm DWM guard.
    key_up(&mut h, Key::Escape);
    assert!(!h.app.window_is_fullscreen && !h.window_fullscreen);
    assert!(h.window_maximized, "Windows re-maximizes after leaving full screen");
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]);
    assert!(h.app.window_fullscreen_transitioning(), "Stage 2 arms DWM suppression for native exit + maximize");
    assert!(!h.app.presenting_fullscreen(), "Stage 2 stays in workspace layout without holding photo-only preview");

    h.step();
    assert!(!h.app.window_fullscreen_transitioning(), "exit transition settles once host reports restored+maximized");
    assert!(!h.app.presenting_fullscreen(), "workspace presents once window is restored and maximized");
    let first_canvas = h.app.canvas_rect;
    let first_image = h.app.image_rect;
    h.step();
    assert_eq!(h.app.canvas_rect, first_canvas, "workspace canvas_rect does not jump on the frame after exiting preview");
    assert_eq!(h.app.image_rect, first_image, "workspace image_rect does not jump on the frame after exiting preview");
}

#[test]
fn stage1_reentry_cancels_deferred_native_exit_without_window_commands() {
    for (tag, os, start_maximized) in [
        ("fullscreen-window-stage1-cancel-mac", egui::os::OperatingSystem::Mac, false),
        ("fullscreen-window-stage1-cancel-win", egui::os::OperatingSystem::Windows, true),
    ] {
        let (_lib, mut h) = demo_app(tag);
        h.view.ctx.set_os(os);
        h.window_maximized = start_maximized;
        h.step();
        key(&mut h, Key::F);
        assert!(h.app.ui.fullscreen && h.app.presenting_fullscreen() && h.window_fullscreen);
        h.window_commands.clear();

        // Stage 1: Escape restores workspace presentation while deferring Fullscreen(false).
        key_down(&mut h, Key::Escape);
        assert!(!h.app.ui.fullscreen && !h.app.presenting_fullscreen(), "{tag}: Stage 1 shows workspace");
        assert!(h.window_fullscreen && h.window_commands.is_empty(), "{tag}: Stage 1 emits no window command");

        // Pressing F during Stage 1 cancels Stage 2 and returns directly to preview with zero churn.
        key_down(&mut h, Key::F);
        assert!(h.app.ui.fullscreen && h.app.presenting_fullscreen(), "{tag}: re-entry returns directly to preview");
        assert!(h.window_fullscreen, "{tag}: window remains in native full screen");
        assert!(h.window_commands.is_empty(), "{tag}: Stage 1 cancellation emits zero native window commands");
        assert!(!h.app.window_fullscreen_transitioning(), "{tag}: no native transition needed");
        key_up(&mut h, Key::F);
        key_up(&mut h, Key::Escape);
        assert!(h.window_commands.is_empty());

        // Preview still owns native fullscreen (and Windows maximize restore) on a subsequent full exit.
        key(&mut h, Key::Escape);
        assert!(!h.app.ui.fullscreen && !h.window_fullscreen);
        let expected = if start_maximized {
            vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]
        } else {
            vec![ViewportCommand::Fullscreen(false)]
        };
        assert_eq!(h.window_commands, expected, "{tag}: ownership survives Stage 1 cancellation");
        assert_eq!(h.window_maximized, start_maximized);
    }
}

#[test]
fn rapid_preview_toggles_restore_an_outstanding_fullscreen_enter() {
    let (_lib, mut h) = demo_app("fullscreen-window-outstanding-enter");
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert!(h.app.window_fullscreen_transitioning());

    // The host has not yet acknowledged the already-sent enter request.
    h.window_fullscreen = false;
    h.time += 1.0; // The presentation timeout must not forget the outstanding native request.
    h.step();
    assert!(!h.app.window_fullscreen_transitioning());
    h.window_commands.clear();
    for _ in 0..3 {
        assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    }
    assert!(!h.app.ui.fullscreen);
    // Stage 1 presents workspace first; Stage 2 flushes Fullscreen(false).
    h.step();
    assert!(!h.app.presenting_fullscreen() && h.window_commands.is_empty());
    h.step();
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)]);
    assert!(!h.app.ui.fullscreen && !h.window_fullscreen);
}

#[test]
fn preview_preserves_manual_fullscreen_request_after_presentation_timeout() {
    let (_lib, mut h) = demo_app("fullscreen-window-manual-timeout");
    assert!(h.app.run("view.enterFullScreen", json!({"on": true})).is_ok());
    h.step();
    h.window_fullscreen = false;
    h.time += 1.0;
    h.step();
    assert!(!h.app.window_fullscreen_transitioning());
    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert!(h.window_commands.is_empty(), "preview must not reverse the outstanding manual request");
}

#[test]
fn windows_reenter_before_exit_lands_preserves_maximized_restore() {
    let (_lib, mut h) = demo_app("fullscreen-window-win-reenter");
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();
    key(&mut h, Key::F);
    h.window_commands.clear();

    // Complete Stage 1 and dispatch Stage 2 exit, then simulate host still reporting fullscreen
    // when the user re-enters preview before the exit + maximize commands land.
    key_down(&mut h, Key::Escape);
    assert!(h.window_commands.is_empty(), "Stage 1 defers native exit");
    key_up(&mut h, Key::Escape);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]);

    h.window_fullscreen = true;
    h.window_maximized = false;
    h.window_commands.clear();
    key_down(&mut h, Key::F);
    assert_eq!(h.window_commands, vec![ViewportCommand::Maximized(false), ViewportCommand::Fullscreen(true)]);
    assert!(h.app.ui.fullscreen && h.window_fullscreen && !h.window_maximized);
    assert!(h.app.window_fullscreen_transitioning(), "Windows still needs the animation hold for the queued reversal");
    assert!(!h.app.presenting_fullscreen(), "re-entry holds workspace layout until the reversal settles");
    key_up(&mut h, Key::F);
    assert!(h.app.presenting_fullscreen());
    h.window_commands.clear();
    key(&mut h, Key::Escape);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]);
    assert!(!h.window_fullscreen && h.window_maximized);
}

#[test]
fn windows_reenter_after_presentation_timeout_preserves_maximized_restore() {
    let (_lib, mut h) = demo_app("fullscreen-window-win-delayed-restore");
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();
    key(&mut h, Key::F);
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step(); // Stage 1
    h.step(); // Stage 2 dispatches Fullscreen(false) + Maximized(true)

    // The exit and maximize were sent, but the host still reports the previous state.
    h.window_fullscreen = true;
    h.window_maximized = false;
    h.time += 1.0;
    h.step();
    assert!(!h.app.window_fullscreen_transitioning());
    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert_eq!(h.window_commands, vec![ViewportCommand::Maximized(false), ViewportCommand::Fullscreen(true)]);
    assert!(h.app.window_fullscreen_transitioning(), "a reversal renews the Windows animation hold");
    h.step();
    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step(); // Stage 1
    h.step(); // Stage 2
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]);
}

#[test]
fn control_preview_preserves_fullscreen_reported_on_the_request_frame() {
    let (_lib, mut h) = demo_app("fullscreen-window-control-host-entry");
    h.window_fullscreen = true;
    h.window_commands.clear();
    run(&mut h, "view.fullScreenPreview", json!({}));
    assert!(h.app.ui.fullscreen);
    run(&mut h, "view.fullScreenPreview", json!({}));
    assert!(!h.app.ui.fullscreen && h.window_fullscreen);
    assert!(h.window_commands.is_empty(), "preview must leave externally acquired fullscreen alone");
}

#[test]
fn preview_retries_fullscreen_after_unacknowledged_manual_request_expires() {
    let (_lib, mut h) = demo_app("fullscreen-window-host-ignores-request");
    assert!(h.app.run("view.enterFullScreen", json!({"on": true})).is_ok());
    h.step();
    h.window_fullscreen = false;
    h.time += 3.0;
    h.step();
    h.window_commands.clear();

    run(&mut h, "view.fullScreenPreview", json!({}));
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)]);
    assert!(h.app.ui.fullscreen && h.window_fullscreen);
}

#[test]
fn windows_repeated_enter_keeps_restore_after_intermediate_unmaximize() {
    let (_lib, mut h) = demo_app("fullscreen-window-win-repeat-enter");
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();
    assert!(h.app.run("view.enterFullScreen", json!({"on": true})).is_ok());
    h.step();

    // The host unmaximized but has not yet entered fullscreen.
    h.window_fullscreen = false;
    assert!(!h.window_maximized);
    run(&mut h, "view.enterFullScreen", json!({"on": true}));
    h.window_commands.clear();

    run(&mut h, "view.enterFullScreen", json!({"on": false}));
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]);
    assert!(!h.window_fullscreen && h.window_maximized);
}

#[test]
fn direct_preview_preserves_externally_entered_fullscreen() {
    let (_lib, mut h) = demo_app("fullscreen-window-direct-host-entry");
    h.window_fullscreen = true;
    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert!(h.app.ui.fullscreen);
    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen && h.window_fullscreen);
    assert!(h.window_commands.is_empty());
}

#[test]
fn windows_new_preview_does_not_inherit_unfinished_maximize_restore_from_completed_exit() {
    let (_lib, mut h) = demo_app("fullscreen-window-win-restore-expires");
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();
    key(&mut h, Key::F);
    key(&mut h, Key::Escape);
    // Windows completed Fullscreen(false) but ignored the separate Maximized(true) request.
    assert!(!h.window_fullscreen);
    h.window_maximized = false;
    h.step();
    h.window_commands.clear();

    // Even immediately after the completed exit (without waiting 2s), a new preview session must
    // not inherit the earlier exit's unfinished maximize-restore obligation.
    key(&mut h, Key::F);
    key(&mut h, Key::Escape);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true), ViewportCommand::Fullscreen(false)]);
    assert!(!h.window_fullscreen && !h.window_maximized);
}

#[test]
fn direct_exit_and_reentry_before_flush_keep_preview_ownership() {
    let (_lib, mut h) = demo_app("fullscreen-window-direct-reentry");
    key(&mut h, Key::F);
    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert!(h.window_commands.is_empty(), "same-frame exit + re-entry emits zero window commands");

    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen && !h.window_fullscreen);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false)]);
}

#[test]
fn direct_preview_reenters_after_external_fullscreen_exit() {
    let (_lib, mut h) = demo_app("fullscreen-window-direct-host-exit");
    h.window_fullscreen = true;
    h.step();
    h.window_fullscreen = false;
    h.window_commands.clear();

    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert!(h.app.ui.fullscreen && h.window_fullscreen);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)]);

    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen && !h.window_fullscreen);
    assert_eq!(h.window_commands.last(), Some(&ViewportCommand::Fullscreen(false)));
}

#[test]
fn active_preview_retries_after_borrowed_manual_request_expires() {
    let (_lib, mut h) = demo_app("fullscreen-window-borrowed-request-timeout");
    assert!(h.app.run("view.enterFullScreen", json!({"on": true})).is_ok());
    h.step();
    // The host ignored the first request. Start preview while that request is pending.
    h.window_fullscreen = false;
    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert!(h.window_commands.is_empty());
    assert!(!h.window_fullscreen);

    h.time += 3.0;
    h.step();
    assert!(h.app.ui.fullscreen && h.window_fullscreen);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)]);

    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen && !h.window_fullscreen);
    assert_eq!(h.window_commands.last(), Some(&ViewportCommand::Fullscreen(false)));
}

#[test]
fn preview_does_not_own_fullscreen_after_an_external_exit_and_reentry() {
    let (_lib, mut h) = demo_app("fullscreen-window-external-reentry");
    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen && h.window_fullscreen);
    h.window_commands.clear();

    h.window_fullscreen = false;
    h.step();
    assert!(h.app.ui.fullscreen);
    h.window_fullscreen = true;
    h.step();

    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen && h.window_fullscreen);
    assert!(h.window_commands.is_empty());
}

#[test]
fn windows_failed_manual_entry_restores_maximize_and_does_not_leak_to_preview() {
    let (_lib, mut h) = demo_app("fullscreen-window-win-entry-expires");
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();
    assert!(h.app.run("view.enterFullScreen", json!({"on": true})).is_ok());
    h.step();

    // Windows applied unmaximize but did not enter fullscreen; expiry must restore Maximized(true)
    // so the previously maximized window is not left stranded unmaximized.
    h.window_fullscreen = false;
    assert!(!h.window_maximized);
    h.window_commands.clear();
    h.time += 3.0;
    h.step();
    assert_eq!(h.window_commands, vec![ViewportCommand::Maximized(true)]);
    assert!(h.window_maximized, "failed manual two-step entry restores previously maximized window");

    // If the user then unmaximizes, a later preview session does not inherit a stale restore flag.
    h.window_maximized = false;
    h.step();
    h.window_commands.clear();
    key(&mut h, Key::F);
    key(&mut h, Key::Escape);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true), ViewportCommand::Fullscreen(false)]);
    assert!(!h.window_fullscreen && !h.window_maximized);
}

#[test]
fn preview_cleans_up_native_entry_that_lands_after_ack_timeout() {
    let (_lib, mut h) = demo_app("fullscreen-window-late-preview-entry");
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();
    key_down(&mut h, Key::F);
    assert!(h.app.ui.fullscreen && !h.window_maximized);
    h.window_fullscreen = false;
    h.time += 3.0;
    key_up(&mut h, Key::F);
    assert!(!h.app.window_fullscreen_transitioning());

    h.window_fullscreen = true;
    h.step();
    h.window_commands.clear();
    key(&mut h, Key::Escape);
    assert!(!h.app.ui.fullscreen && !h.window_fullscreen && h.window_maximized);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]);
}

#[test]
fn non_windows_reversal_renews_presentation_hold_after_timeout() {
    let (_lib, mut h) = demo_app("fullscreen-window-non-win-reversal");
    h.view.ctx.set_os(egui::os::OperatingSystem::Mac);
    key(&mut h, Key::F);
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step(); // Stage 1
    h.step(); // Stage 2 dispatches Fullscreen(false)
    h.window_fullscreen = true;
    h.time += 1.0;
    h.step();
    assert!(!h.app.window_fullscreen_transitioning());
    assert!(!h.app.presenting_fullscreen());

    h.window_commands.clear();
    assert!(h.app.run("view.fullScreenPreview", json!({})).is_ok());
    h.step();
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(true)]);
    assert!(h.app.window_fullscreen_transitioning());
    assert!(!h.app.presenting_fullscreen(), "keep workspace until the reversal is acknowledged");
    h.step();
    assert!(h.app.presenting_fullscreen());
}

#[test]
fn preview_layout_waits_for_the_final_resize_on_entry_and_dwm_covers_staged_exit() {
    let (_lib, mut h) = demo_app("fullscreen-window-settled-resize");
    // The desktop path opens a welcome dialog unless this version has already been seen.
    h.app.ui.seen_version = Some(env!("CARGO_PKG_VERSION").to_owned());
    h.app.headless_host = false; // Drive realistic viewport sizes with the harness clock.
    h.view.ctx.set_os(egui::os::OperatingSystem::Windows);
    h.window_maximized = true;
    h.step();

    let windowed = h.size;
    let fullscreen = windowed + egui::vec2(100.0, 100.0);

    // Entry: hold workspace layout until OS reports fullscreen and the final resize settles.
    key_down(&mut h, Key::F);
    assert!(h.window_fullscreen, "F requests native fullscreen");
    assert!(h.app.window_fullscreen_transitioning());
    assert!(!h.app.presenting_fullscreen());
    h.size = windowed - egui::vec2(100.0, 50.0);
    key_up(&mut h, Key::F);
    assert!(!h.app.presenting_fullscreen(), "native acknowledgment can precede the final resize");
    h.size = fullscreen;
    h.step();
    assert!(!h.app.presenting_fullscreen(), "a second resize restarts the settle interval");
    h.time += 0.05;
    h.step();
    assert!(h.app.presenting_fullscreen());
    assert!(!h.app.window_fullscreen_transitioning());

    // Exit Stage 1: switch immediately to workspace inside the still-fullscreen window without
    // arming the DWM transition guard yet.
    h.window_commands.clear();
    key_down(&mut h, Key::Escape);
    assert!(!h.app.presenting_fullscreen(), "Stage 1 immediately restores workspace presentation");
    assert!(h.window_fullscreen && h.window_commands.is_empty(), "Stage 1 defers native exit");
    assert!(!h.app.window_fullscreen_transitioning(), "DWM suppression waits for Stage 2");

    // Exit Stage 2: dispatch Fullscreen(false) + Maximized(true) and keep the DWM guard active
    // across intermediate and final resizes while workspace stays presented.
    key_up(&mut h, Key::Escape);
    assert_eq!(h.window_commands, vec![ViewportCommand::Fullscreen(false), ViewportCommand::Maximized(true)]);
    assert!(!h.window_fullscreen && h.window_maximized);
    assert!(h.app.window_fullscreen_transitioning(), "Stage 2 arms DWM suppression");
    assert!(!h.app.presenting_fullscreen(), "Stage 2 stays in workspace layout");

    h.size = fullscreen - egui::vec2(50.0, 50.0);
    h.step();
    assert!(h.app.window_fullscreen_transitioning(), "DWM suppression remains active across intermediate resize");
    h.size = windowed;
    h.step();
    assert!(h.app.window_fullscreen_transitioning(), "a second resize restarts the settle interval");
    h.time += 0.05;
    h.step();
    assert!(!h.app.presenting_fullscreen());
    assert!(!h.app.window_fullscreen_transitioning(), "DWM suppression ends once resize settles");
}
