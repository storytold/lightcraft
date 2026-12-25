//! Full-screen preview (`F`) hides the mouse cursor immediately on entry, keeps it
//! hidden across keyboard navigation, brings it back on pointer movement or gestures,
//! auto-hides it again after brief inactivity, keeps it visible while a dialog is open,
//! and restores normal behavior on exit (#5532).

use std::time::Duration;

use egui::{Event, Key, Modifiers, pos2};
use serde_json::json;

use crate::headless::Headless;

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(10);
/// Simulated idle period long enough to exceed the fullscreen cursor hide delay (3.5 s at 60 Hz).
const IDLE_FRAMES: usize = 210;

fn key(h: &mut Headless, k: Key) {
    h.app.synthetic.push(Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.step();
    h.app.synthetic.push(Event::Key { key: k, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

#[test]
fn fullscreen_preview_hides_idle_cursor_and_restores_on_move_and_exit() {
    let lib = crate::tests::fixtures::SyntheticLibrary::with_photos("fullscreen-cursor", 2);
    let mut app = lib.app();
    app.ui.settings.gpu = false;
    app.services.local_places = Some(Vec::new());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let first_visible = h.app.session.visible_cloned()[0];
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first_visible.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);

    // Park the pointer over the image, then press F to enter full-screen preview.
    let center = h.app.image_rect.expect("image shown").center();
    h.app.synthetic.push(Event::PointerMoved(center));
    h.step();
    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen, "F enters full-screen preview");
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "cursor hides immediately on entering full-screen preview");

    // Keyboard navigation between photos does not wake the cursor.
    let first = h.app.session.active();
    key(&mut h, Key::ArrowRight);
    assert_ne!(h.app.session.active(), first, "Right arrow advances to the next photo");
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "keyboard navigation keeps the cursor hidden");

    // Moving the mouse brings the cursor back immediately.
    h.app.synthetic.push(Event::PointerMoved(pos2(center.x + 24.0, center.y + 12.0)));
    h.step();
    assert_ne!(h.last_cursor, egui::CursorIcon::None, "pointer movement restores the cursor");

    // Leaving the mouse idle hides the cursor again.
    for _ in 0..IDLE_FRAMES {
        h.step();
    }
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "cursor hides again after inactivity");

    // A dialog over full-screen preview keeps the cursor visible even while idle.
    let r = h.request("engine.execute", json!({"command": "view.slideshowOptions"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..IDLE_FRAMES {
        h.step();
    }
    assert!(h.app.ui.fullscreen && h.app.ui.dialog.is_some(), "dialog is open over full-screen preview");
    assert_ne!(h.last_cursor, egui::CursorIcon::None, "cursor stays visible while a dialog is open");

    // Closing the dialog allows the cursor to hide once idle again.
    h.app.ui.dialog = None;
    h.step();
    for _ in 0..IDLE_FRAMES {
        h.step();
    }
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "cursor hides once the dialog closes and pointer stays idle");

    // Exiting full-screen preview restores the cursor immediately and stops auto-hiding.
    key(&mut h, Key::F);
    assert!(!h.app.ui.fullscreen, "F leaves full-screen preview");
    assert_ne!(h.last_cursor, egui::CursorIcon::None, "cursor returns immediately on leaving full-screen preview");
    for _ in 0..IDLE_FRAMES {
        h.step();
    }
    assert_ne!(h.last_cursor, egui::CursorIcon::None, "cursor does not auto-hide outside full-screen preview");

    // Re-entering full-screen preview hides the cursor immediately again.
    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen, "F re-enters full-screen preview");
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "cursor hides immediately on re-entering full-screen preview");
}

#[test]
fn fullscreen_preview_cursor_wakes_on_wheel_scroll_and_pinch() {
    let lib = crate::tests::fixtures::SyntheticLibrary::with_photos("fullscreen-cursor-scroll", 2);
    let mut app = lib.app();
    app.ui.settings.gpu = false;
    app.services.local_places = Some(Vec::new());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);

    let center = h.app.image_rect.expect("image shown").center();
    h.app.synthetic.push(Event::PointerMoved(center));
    h.step();
    key(&mut h, Key::F);
    assert!(h.app.ui.fullscreen);
    assert_eq!(h.last_cursor, egui::CursorIcon::None, "cursor starts hidden on full-screen entry");

    for (label, event) in [
        (
            "notched wheel zoom",
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, 1.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            },
        ),
        (
            "trackpad point scroll",
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 24.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            },
        ),
        ("pinch zoom", Event::Zoom(1.1)),
    ] {
        h.app.synthetic.push(event);
        h.step();
        assert_ne!(h.last_cursor, egui::CursorIcon::None, "{label}: wakes the hidden cursor");

        for _ in 0..IDLE_FRAMES {
            h.step();
        }
        assert_eq!(h.last_cursor, egui::CursorIcon::None, "{label}: cursor hides again once gesture stops");
    }
}
