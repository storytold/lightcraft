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

/// The same after the menu of a control in the docked Edit panel, for which the dock's own widget holds the focus.
#[test]
fn the_arrows_step_through_the_photos_after_the_histograms_right_click_menu() {
    for close in [Close::Escape, Close::Outside] {
        let (mut h, ids) = on_third(Place::Loupe);
        h.app.ui.right = crate::state::RightPanel::Edit;
        h.settle(SETTLE);
        let at = h.app.widgets.iter().find(|(name, _)| name == "histogram").map(|(_, rect)| rect.center()).expect("the histogram is on screen");
        click(&mut h, at, egui::PointerButton::Secondary);
        assert!(menu_open(&h), "the histogram's menu is open");
        close_menu(&mut h, close);
        key(&mut h, "ArrowRight", false);
        assert_eq!(h.app.session.active(), Some(ids[3]), "{close:?}: → shows the next photo");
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

/// Ask for the menu of the control `id` as a screen reader does: with no pointer and wherever the focus is.
fn ask_for_menu(h: &mut Headless, id: egui::Id) {
    h.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::ShowContextMenu,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: id.accesskit_id(),
        data: None,
    }));
}

fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE }
}

/// So does a menu asked for while the menu of a right-click on the same photo is still fading out.
#[test]
fn a_photo_menu_asked_for_as_a_right_click_menu_closes_gives_the_focus_back() {
    let (mut h, ids) = on_third(Place::Grid);
    h.view.ctx.enable_accesskit();
    let cell = egui::Id::unique(("cell", ids[2].0));
    let at = middle(&h, Place::Grid, ids[2]);
    click(&mut h, at, egui::PointerButton::Secondary);
    // off the menu, where the pointer opens no submenu
    h.app.synthetic.push(egui::Event::PointerMoved(egui::pos2(600.0, 8.0)));
    h.settle(SETTLE);
    assert!(menu_open(&h), "the right-click's menu is open");
    let (key, modifiers) = (egui::Key::Escape, egui::Modifiers::NONE);
    h.events.extend([true, false].map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }));
    assert!(h.step_until(T, |h| !menu_open(h)), "Escape closes it");
    ask_for_menu(&mut h, cell);
    h.settle(SETTLE);
    assert!(menu_open(&h), "the photo's menu is open again");
    close_menu(&mut h, Close::Escape);
    assert_eq!(h.view.ctx.memory(|memory| memory.focused()), Some(cell));
}

/// So does a menu asked for while the menu of a right-click on the same photo is still open: the request moves the focus
/// to the photo, which keeps it.
#[test]
fn a_photo_menu_asked_for_while_its_right_click_menu_is_open_gives_the_focus_back() {
    let (mut h, ids) = on_third(Place::Grid);
    h.view.ctx.enable_accesskit();
    let cell = egui::Id::unique(("cell", ids[2].0));
    let at = middle(&h, Place::Grid, ids[2]);
    click(&mut h, at, egui::PointerButton::Secondary);
    // off the menu, where the pointer opens no submenu
    h.app.synthetic.push(egui::Event::PointerMoved(egui::pos2(600.0, 8.0)));
    h.settle(SETTLE);
    assert!(menu_open(&h), "the right-click's menu is open");
    ask_for_menu(&mut h, cell);
    h.settle(SETTLE);
    assert!(menu_open(&h), "the photo's menu is open");
    close_menu(&mut h, Close::Escape);
    assert_eq!(h.view.ctx.memory(|memory| memory.focused()), Some(cell));
}

/// An arrow in the very next frame after Escape closed a right-click's menu is not lost to a focus on its way back.
#[test]
fn the_first_arrow_after_a_right_click_menu_closes_steps_to_the_next_photo() {
    let (mut h, ids) = on_third(Place::Grid);
    let at = middle(&h, Place::Grid, ids[2]);
    click(&mut h, at, egui::PointerButton::Secondary);
    // off the menu, where the pointer opens no submenu
    h.app.synthetic.push(egui::Event::PointerMoved(egui::pos2(600.0, 8.0)));
    h.settle(SETTLE);
    assert!(menu_open(&h), "the right-click's menu is open");
    let modifiers = egui::Modifiers::NONE;
    let press = |key| [true, false].map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
    h.events.extend(press(egui::Key::Escape));
    assert!(h.step_until(T, |h| !menu_open(h)), "Escape closes it");
    h.events.extend(press(egui::Key::ArrowRight));
    h.step();
    assert_eq!(h.app.session.active(), Some(ids[3]), "→ in the next frame shows the next photo");
}

/// So does a right-click's menu on a photo that had the focus already.
#[test]
fn a_right_click_menu_on_a_focused_photo_gives_the_focus_back() {
    let (mut h, ids) = on_third(Place::Grid);
    let cell = egui::Id::unique(("cell", ids[2].0));
    h.view.ctx.memory_mut(|memory| memory.request_focus(cell));
    h.settle(SETTLE);
    let at = middle(&h, Place::Grid, ids[2]);
    click(&mut h, at, egui::PointerButton::Secondary);
    assert!(menu_open(&h), "the photo's menu is open");
    close_menu(&mut h, Close::Escape);
    assert_eq!(h.view.ctx.memory(|memory| memory.focused()), Some(cell));
}

/// A right-click elsewhere on the photo moves its open menu. The press closes the first menu, whose focus comes back while
/// the button is still down if that is two frames or more.
#[test]
fn the_arrows_step_through_the_photos_after_a_second_right_click_on_the_photo() {
    for held in 1..=4 {
        let (mut h, ids) = on_third(Place::Grid);
        let at = middle(&h, Place::Grid, ids[2]);
        click(&mut h, at, egui::PointerButton::Secondary);
        assert!(menu_open(&h), "the photo's menu is open");
        let beside = at - egui::vec2(20.0, 20.0);
        h.app.synthetic.push(egui::Event::PointerMoved(beside));
        h.settle(SETTLE);
        h.events.push(button(beside, true));
        (0..held).for_each(|_| h.step());
        assert!(held < 2 || !menu_open(&h), "held {held} frames: the press closed the first menu");
        h.events.push(button(beside, false));
        h.settle(SETTLE);
        assert!(menu_open(&h), "held {held} frames: the photo's menu is open again");
        close_menu(&mut h, Close::Escape);
        key(&mut h, "ArrowRight", false);
        assert_eq!(h.app.session.active(), Some(ids[3]), "held {held} frames: → shows the next photo");
    }
}

/// The button comes up on one photo while the pointer moves on to the next in the same frame: whichever photo's menu
/// that opens, the arrows work after it. Also when the press closed a menu of that next photo.
#[test]
fn the_arrows_step_through_the_photos_after_a_right_click_that_slides_to_the_next_photo() {
    for (reopens, held) in [(false, 1), (true, 2), (true, 3)] {
        let (mut h, ids) = on_third(Place::Grid);
        let (from, to) = (middle(&h, Place::Grid, ids[2]), middle(&h, Place::Grid, ids[3]));
        if reopens {
            click(&mut h, to, egui::PointerButton::Secondary);
            assert!(menu_open(&h), "the next photo's menu is open");
        }
        h.app.synthetic.push(egui::Event::PointerMoved(from));
        h.settle(SETTLE);
        h.events.push(button(from, true));
        (0..held).for_each(|_| h.step());
        assert!(!menu_open(&h), "the press closed the next photo's menu");
        h.events.extend([button(from, false), egui::Event::PointerMoved(to)]);
        h.settle(SETTLE);
        assert!(menu_open(&h), "the menu of one of the two is open");
        close_menu(&mut h, Close::Escape);
        let before = h.app.session.active();
        key(&mut h, "ArrowRight", false);
        assert_ne!(h.app.session.active(), before, "a menu before: {reopens}, held {held} frames: → shows the next photo");
    }
}
