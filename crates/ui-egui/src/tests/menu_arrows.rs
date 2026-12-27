//! Headless tests of the arrow keys after a photo's right-click menu: the keyboard goes back to the photos.

use std::time::Duration;

use serde_json::json;

use lightcraft_catalog::{ColorLabel, PhotoId};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// Where a photo is right-clicked.
#[derive(Clone, Copy, Debug)]
enum Place {
    Loupe,
    Filmstrip,
    Grid,
}

/// How its menu is closed.
#[derive(Clone, Copy, Debug)]
enum Close {
    /// Set Color Label ▸ Red, with the mouse.
    Pick,
    Escape,
    /// A click beside the menu.
    Outside,
}

/// The demo session with its third photo active, in the view that shows `place`, and the visible photos.
fn on_third(place: Place) -> (Headless, Vec<PhotoId>) {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let ids = h.app.session.visible_cloned();
    let third = ids[2];
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [third.0], "active": third.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let view = if matches!(place, Place::Grid) { "photoGrid" } else { "detail" };
    let r = h.request("ui.set", json!({"view": view, "filmstrip": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    (h, ids)
}

/// The middle of photo `id` where `place` shows it.
fn middle(h: &Headless, place: Place, id: PhotoId) -> egui::Pos2 {
    let name = match place {
        Place::Loupe => return h.app.canvas_rect.expect("the photo is on screen").center(),
        Place::Filmstrip => format!("film:{}", id.0),
        Place::Grid => format!("thumb:{}", id.0),
    };
    h.app.widgets.iter().find(|(widget, _)| *widget == name).map(|(_, rect)| rect.center()).unwrap_or_else(|| panic!("{name} is on screen"))
}

fn menu_open(h: &Headless) -> bool {
    craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Keys)
}

/// Press and release `button` at `pos`.
fn click(h: &mut Headless, pos: egui::Pos2, button: egui::PointerButton) {
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.settle(SETTLE);
    let modifiers = egui::Modifiers::NONE;
    h.app.synthetic.extend([true, false].map(|pressed| egui::Event::PointerButton { pos, button, pressed, modifiers }));
    h.settle(SETTLE);
}

fn key(h: &mut Headless, key: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": key, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{key}: {r}");
    h.settle(SETTLE);
}

fn close_menu(h: &mut Headless, close: Close) {
    match close {
        Close::Pick => {
            for widget in ["button:contextSetLabel", "photoLabel:red"] {
                let r = h.request("ui.clickWidget", json!({"id": widget}), T);
                assert_eq!(r["ok"], true, "{widget}: {r}");
                h.settle(SETTLE);
            }
        }
        Close::Escape => key(h, "Escape", false),
        Close::Outside => click(h, egui::pos2(600.0, 8.0), egui::PointerButton::Primary),
    }
    assert!(!menu_open(h), "{close:?} closes the menu");
}

/// Labeling a photo from its right-click menu, or closing that menu, leaves the arrows to the photos: the menu gave the
/// keyboard focus to the photo it was opened on, which kept them.
#[test]
fn the_arrows_step_through_the_photos_after_the_loupes_right_click_menu() {
    arrows_step_after_the_menu(Place::Loupe);
}

#[test]
fn the_arrows_step_through_the_photos_after_a_filmstrip_right_click_menu() {
    arrows_step_after_the_menu(Place::Filmstrip);
}

#[test]
fn the_arrows_step_through_the_photos_after_a_grid_right_click_menu() {
    arrows_step_after_the_menu(Place::Grid);
}

fn arrows_step_after_the_menu(place: Place) {
    for close in [Close::Pick, Close::Escape, Close::Outside] {
        let (mut h, ids) = on_third(place);
        let at = middle(&h, place, ids[2]);
        click(&mut h, at, egui::PointerButton::Secondary);
        assert!(menu_open(&h), "{place:?}: the photo's menu is open");
        close_menu(&mut h, close);
        if matches!(close, Close::Pick) {
            assert_eq!(h.app.session.catalog.photo(ids[2]).and_then(|p| p.label), Some(ColorLabel::Red), "{place:?}: the row ran");
        }
        key(&mut h, "ArrowRight", false);
        assert_eq!(h.app.session.active(), Some(ids[3]), "{place:?}, {close:?}: → shows the next photo");
        key(&mut h, "ArrowLeft", false);
        assert_eq!(h.app.session.active(), Some(ids[2]), "{place:?}, {close:?}: ← shows the previous one");
    }
}
/// A menu opened from the keyboard on a focused photo gives the focus back to it, so a keyboard user keeps their place.
#[test]
fn a_photo_menu_opened_from_the_keyboard_gives_the_focus_back() {
    let (mut h, ids) = on_third(Place::Grid);
    let cell = egui::Id::unique(("cell", ids[2].0));
    h.view.ctx.memory_mut(|memory| memory.request_focus(cell));
    h.settle(SETTLE);
    key(&mut h, "F10", true);
    assert!(menu_open(&h), "Shift+F10 opens the photo's menu");
    close_menu(&mut h, Close::Escape);
    assert_eq!(h.view.ctx.memory(|memory| memory.focused()), Some(cell));
}
