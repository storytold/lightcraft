//! Regression tests for #5725: LightCraft pins `AppShell` to `ScreenMode::Standard`, so the
//! framework's default `ScreenModeCommands::Cycle` (`F`) and `CycleBack` (`Shift+F`) bindings
//! must stay unbound. Otherwise pressing an unassigned `F` or `Shift+F` (or `F` with no active
//! photo) emits a full-screen request on one frame and reverts it on the next.

use std::time::Duration;

use egui::{Event, Key, Modifiers, ViewportCommand};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(10);

fn detail_app(tag: &str) -> (crate::tests::fixtures::SyntheticLibrary, Headless) {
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

fn press(h: &mut Headless, key: Key, modifiers: Modifiers) {
    h.events.push(Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers });
    h.step();
    h.events.push(Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers });
    h.step();
    // Run an extra frame so any follow-up ScreenModeFollow revert command is also observed.
    h.step();
}

fn window_state_commands(h: &Headless) -> Vec<ViewportCommand> {
    h.window_commands.iter().filter(|cmd| matches!(cmd, ViewportCommand::Fullscreen(_) | ViewportCommand::Maximized(_))).cloned().collect()
}

#[test]
fn reassigned_full_screen_preview_leaves_f_without_window_transitions() {
    let (_lib, mut h) = detail_app("screen-mode-reassigned-f");
    let r = h.request("ui.menu.invoke", json!({"id": "app.setShortcut", "params": {"id": "view.fullScreenPreview", "shortcut": "Space"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.window_commands.clear();

    press(&mut h, Key::F, Modifiers::NONE);
    assert!(!h.app.ui.fullscreen, "unassigned F must not open full-screen preview");
    assert_eq!(window_state_commands(&h), [], "unassigned F must not trigger full-screen or maximize transitions");

    press(&mut h, Key::Space, Modifiers::NONE);
    assert!(h.app.ui.fullscreen, "reassigned Space shortcut still toggles full-screen preview");
    press(&mut h, Key::Space, Modifiers::NONE);
    assert!(!h.app.ui.fullscreen, "reassigned Space shortcut exits full-screen preview");
}

#[test]
fn cleared_f_and_shift_f_trigger_no_window_transitions() {
    let (_lib, mut h) = detail_app("screen-mode-cleared-keys");
    for id in ["view.fullScreenPreview", "view.filterBar"] {
        let r = h.request("ui.menu.invoke", json!({"id": "app.setShortcut", "params": {"id": id, "shortcut": ""}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.step();
    h.window_commands.clear();

    press(&mut h, Key::F, Modifiers::NONE);
    assert!(!h.app.ui.fullscreen, "cleared F must not open full-screen preview");
    assert_eq!(window_state_commands(&h), [], "cleared F must not trigger full-screen or maximize transitions");

    press(&mut h, Key::F, Modifiers::SHIFT);
    assert!(!h.app.ui.fullscreen, "cleared Shift+F must not open full-screen preview");
    assert_eq!(window_state_commands(&h), [], "cleared Shift+F must not trigger full-screen or maximize transitions");
}

#[test]
fn default_f_with_no_active_photo_triggers_no_window_transitions() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(SETTLE);
    h.window_commands.clear();

    press(&mut h, Key::F, Modifiers::NONE);
    assert_eq!(window_state_commands(&h), [], "F without an active photo must not trigger full-screen or maximize transitions");
}
