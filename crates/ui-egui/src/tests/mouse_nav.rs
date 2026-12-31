//! Headless tests of the mouse's Back and Forward buttons (issue #3303).

use std::time::Duration;

use serde_json::json;

use lightcraft_catalog::PhotoId;

use crate::headless::Headless;
use crate::state::{Dialog, ViewMode};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo session in a `size` window, in Loupe (`ui` adds to the `ui.set` request) with its third
/// photo active, and the visible photos.
fn detail_on_third(size: [f32; 2], ui: serde_json::Value) -> (Headless, Vec<PhotoId>) {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    let ids = h.app.session.visible_cloned();
    let first = ids[2];
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0], "active": first.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut set = json!({"view": "detail"});
    if let (Some(set), Some(ui)) = (set.as_object_mut(), ui.as_object()) {
        set.extend(ui.clone());
    }
    let r = h.request("ui.set", set, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(first)));
    (h, ids)
}

/// The middle of the photo in the loupe.
fn photo_center(h: &Headless) -> egui::Pos2 {
    h.app.canvas_rect.expect("the photo is on screen").center()
}

/// A press (`pressed`) or release of mouse button `button` at `pos`, with no modifier keys.
fn button(button: egui::PointerButton, pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() }
}

/// Press and release one mouse button over the photo, with real egui pointer events.
fn press(h: &mut Headless, b: egui::PointerButton) {
    let pos = photo_center(h);
    h.app.synthetic.extend([egui::Event::PointerMoved(pos), button(b, pos, true), button(b, pos, false)]);
    h.settle(SETTLE);
}

/// Forward (Extra2) shows the next photo and Back (Extra1) the previous one, as → and ← do; a
/// dialog keeps them, as it keeps the keys.
#[test]
fn mouse_back_and_forward_buttons_step_through_the_photos() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let (first, second) = (ids[2], ids[3]);

    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(second), "Forward shows the next photo");
    press(&mut h, egui::PointerButton::Extra1);
    assert_eq!(h.app.session.active(), Some(first), "Back shows the previous one");

    // an open dialog keeps the buttons
    h.app.ui.dialog = Some(Dialog::About);
    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(first));
}

/// Whatever keeps the arrow keys keeps the buttons too: a notice such as the quit prompt, the
/// blocking library window, shortcut recording and a text field with the keyboard. Each case is
/// checked with the buttons doing nothing while it holds, then stepping again once it is gone, so
/// the case really was in force when the button was pressed (issue #3303).
#[test]
fn whatever_keeps_the_arrow_keys_keeps_the_buttons() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let first = ids[2];
    // with nothing in the way Forward steps on and Back comes back, so each case below starts on `first`
    let steps_again = |h: &mut Headless, case: &str| {
        press(h, egui::PointerButton::Extra2);
        assert_ne!(h.app.session.active(), Some(first), "{case}: once it is gone, Forward steps again");
        press(h, egui::PointerButton::Extra1);
        assert_eq!(h.app.session.active(), Some(first), "{case}: and Back comes back");
    };

    // a notice: the quit prompt owns every key
    h.app.quit_prompt = Some(crate::QuitPrompt::Tasks("1 task is still running: Import. Quitting stops it.".into()));
    h.settle(SETTLE);
    assert!(crate::panels::notices::blocks_input(&h.app));
    for button in [egui::PointerButton::Extra2, egui::PointerButton::Extra1] {
        press(&mut h, button);
        assert_eq!(h.app.session.active(), Some(first), "the quit prompt keeps {button:?}");
    }
    h.app.quit_prompt = None;
    h.settle(SETTLE);
    steps_again(&mut h, "quit prompt");

    // the blocking library window (here the launch list)
    h.app.library_problem = Some(crate::panels::library_problem::LibraryProblem::choose_later(&h.app.ui.settings));
    h.settle(SETTLE);
    assert!(crate::panels::library_problem::blocks_dialog_input(&h.app));
    for button in [egui::PointerButton::Extra2, egui::PointerButton::Extra1] {
        press(&mut h, button);
        assert_eq!(h.app.session.active(), Some(first), "the library window keeps {button:?}");
    }
    h.app.library_problem = None;
    h.settle(SETTLE);
    steps_again(&mut h, "library window");

    // shortcut recording, in the Keyboard Shortcuts window
    h.app.run("app.shortcuts", json!({})).unwrap();
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Shortcuts)));
    h.app.recording_shortcut = Some("view.survey".into());
    for button in [egui::PointerButton::Extra2, egui::PointerButton::Extra1] {
        press(&mut h, button);
        assert_eq!(h.app.session.active(), Some(first), "shortcut recording keeps {button:?}");
        assert!(h.app.recording_shortcut.is_some(), "{button:?} does not end the recording");
    }
    h.app.recording_shortcut = None;
    h.app.ui.dialog = None;
    h.settle(SETTLE);
    steps_again(&mut h, "shortcut recording");

    // a text field with the keyboard: the search field
    h.app.ui.focus_search = true;
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:search"), "the search field has the keyboard");
    for button in [egui::PointerButton::Extra2, egui::PointerButton::Extra1] {
        press(&mut h, button);
        assert_eq!(h.app.session.active(), Some(first), "a focused text field keeps {button:?}");
        assert!(crate::text_field::focused(&h.view.ctx, "field:search"), "{button:?} leaves the search field focused");
    }
    crate::text_field::blur(&h.view.ctx, "field:search");
    h.settle(SETTLE);
    steps_again(&mut h, "text field");
}

/// Each press steps once, in the order pressed, also when several arrive in one frame's input
/// (a fast double press, or a frame that took long): two Forward presses show the photo two
/// on, and on the last photo Forward (which stays there) then Back shows the one before it
/// (issue #3303).
#[test]
fn presses_in_one_frame_step_once_each_in_order() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let third = ids[4];
    let pos = photo_center(&h);
    // the host's input for one frame, as a real host hands it over (`synthetic` would spread the
    // presses over several frames)
    let one_frame = |h: &mut Headless, buttons: &[egui::PointerButton]| {
        h.events.push(egui::Event::PointerMoved(pos));
        for b in buttons {
            h.events.extend([button(*b, pos, true), button(*b, pos, false)]);
        }
        h.step();
        h.settle(SETTLE);
    };
    one_frame(&mut h, &[egui::PointerButton::Extra2, egui::PointerButton::Extra2]);
    assert_eq!(h.app.session.active(), Some(third), "two Forward presses show the photo two on");
    let (last, before_last) = (ids[ids.len() - 1], ids[ids.len() - 2]);
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [last.0], "active": last.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    one_frame(&mut h, &[egui::PointerButton::Extra2]);
    assert_eq!(h.app.session.active(), Some(last), "Forward on the last photo stays there");
    one_frame(&mut h, &[egui::PointerButton::Extra2, egui::PointerButton::Extra1]);
    assert_eq!(h.app.session.active(), Some(before_last), "Forward, then Back");
}

/// The develop settings of photo `id`.
fn develop(h: &Headless, id: PhotoId) -> lightcraft_develop::DevelopSettings {
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

/// Forward pressed over an Edit slider shows the next photo and moves no slider. egui never sees
/// the button: the slider can't take a press that wobbles a little before the release as a drag
/// to the pointer, on the photo navigation switches to (issue #3303).
#[test]
fn forward_over_a_slider_changes_no_develop_setting() {
    let (mut h, ids) = detail_on_third([1400.0, 1000.0], json!({"right": "edit"}));
    let (first, second) = (ids[2], ids[3]);
    let track = h.app.widgets.iter().rev().find(|(w, _)| w == "slider:light.exposure").map(|(_, r)| *r).expect("the Exposure slider is on screen");
    // well right of the slider's middle (0 EV): a drag the slider took would set about +3 EV
    let at = egui::pos2(track.left() + track.width() * 0.8, track.center().y);
    let (before_first, before_second) = (develop(&h, first), develop(&h, second));
    for (b, shown) in [(egui::PointerButton::Extra2, second), (egui::PointerButton::Extra1, first)] {
        let moved = at + egui::vec2(12.0, 0.0);
        h.app.synthetic.extend([egui::Event::PointerMoved(at), button(b, at, true), egui::Event::PointerMoved(moved), button(b, moved, false)]);
        h.settle(SETTLE);
        assert_eq!(h.app.session.active(), Some(shown), "{b:?} shows the photo next to it");
        assert_eq!(develop(&h, first), before_first, "{b:?}: the first photo keeps its settings");
        assert_eq!(develop(&h, second), before_second, "{b:?}: the second photo keeps its settings");
    }
}

/// Back / Forward pressed while a slider is being dragged do nothing: stepping to another photo mid-drag would
/// hand the rest of the drag to that photo (review of #3324). Once the drag ends they step again.
#[test]
fn the_buttons_do_nothing_during_a_slider_drag() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let (first, second) = (ids[2], ids[3]);
    let at = h.app.widgets.iter().find(|(id, _)| id == "slider:light.exposure").map(|(_, r)| r.center()).expect("the Exposure slider");
    // the drag: pressed on the slider and moving
    h.app.synthetic.extend([egui::Event::PointerMoved(at), button(egui::PointerButton::Primary, at, true)]);
    h.settle(SETTLE);
    h.app.synthetic.push(egui::Event::PointerMoved(at + egui::vec2(20.0, 0.0)));
    h.settle(SETTLE);
    let to = at + egui::vec2(40.0, 0.0);
    h.app.synthetic.extend([
        egui::Event::PointerMoved(to),
        button(egui::PointerButton::Extra2, to, true),
        button(egui::PointerButton::Extra2, to, false),
    ]);
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(first), "Forward mid-drag keeps the photo");
    h.app.synthetic.push(button(egui::PointerButton::Primary, to, false));
    h.settle(SETTLE);
    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(second), "after the drag Forward steps again");
}

/// A Back / Forward press that comes in the same host frame as the end of a slider drag, before the release, still
/// counts as mid-drag: the photo stays (review of #3324). A later press steps again.
#[test]
fn a_press_before_the_drag_ends_in_the_same_frame_does_nothing() {
    press_in_the_frame_the_drag_ends(false);
}

/// As above, with the pointer leaving the window and coming back while the slider is held: egui
/// keeps the button down through `PointerGone` (the slider goes on dragging outside), so Forward
/// pressed after the pointer is back is still mid-drag.
#[test]
fn a_press_after_the_pointer_left_and_came_back_mid_drag_does_nothing() {
    press_in_the_frame_the_drag_ends(true);
}

/// Hold the Exposure slider, then in one host frame move it (leaving the window and coming back
/// first when `leave`), press and let go Forward, and let go of the slider: the photo stays, and a
/// later Forward steps.
fn press_in_the_frame_the_drag_ends(leave: bool) {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let (first, second) = (ids[2], ids[3]);
    let at = h.app.widgets.iter().find(|(id, _)| id == "slider:light.exposure").map(|(_, r)| r.center()).expect("the Exposure slider");
    h.app.synthetic.extend([egui::Event::PointerMoved(at), button(egui::PointerButton::Primary, at, true)]);
    h.settle(SETTLE);
    let to = at + egui::vec2(30.0, 0.0);
    // one host frame: the drag moves (out of the window and back when `leave`), Forward is pressed
    // and let go, then the drag's button is let go
    if leave {
        h.events.extend([egui::Event::PointerMoved(egui::pos2(-10.0, at.y)), egui::Event::PointerGone]);
    }
    h.events.extend([
        egui::Event::PointerMoved(to),
        button(egui::PointerButton::Extra2, to, true),
        button(egui::PointerButton::Extra2, to, false),
        button(egui::PointerButton::Primary, to, false),
    ]);
    h.step();
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(first), "Forward pressed before the release keeps the photo (leave: {leave})");
    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(second), "a later Forward steps again (leave: {leave})");
}

/// The guard is for any drag, not only the primary button's: with the middle button held (it pans
/// the zoomed photo), Forward keeps the photo, also when the middle release comes after it in the
/// same host frame. Once the middle button is up, Forward steps again (review of #3324).
#[test]
fn the_buttons_do_nothing_during_a_middle_button_drag() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let (first, second) = (ids[2], ids[3]);
    let at = photo_center(&h);
    h.app.synthetic.extend([egui::Event::PointerMoved(at), button(egui::PointerButton::Middle, at, true)]);
    h.settle(SETTLE);
    assert!(h.view.ctx.input(|i| i.pointer.middle_down()), "the middle button is held");
    // Forward in a frame of its own, the middle button still down
    h.events.extend([button(egui::PointerButton::Extra2, at, true), button(egui::PointerButton::Extra2, at, false)]);
    h.step();
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(first), "Forward while the middle button is held keeps the photo");
    // Forward, then the middle release, in one host frame
    h.events.extend([
        button(egui::PointerButton::Extra2, at, true),
        button(egui::PointerButton::Extra2, at, false),
        button(egui::PointerButton::Middle, at, false),
    ]);
    h.step();
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(first), "Forward before the middle release keeps the photo");
    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(second), "after the release Forward steps again");
}

/// The held state follows each button through the host frame's events: with the middle button held,
/// a frame that lets it go and then presses Forward steps, since the drag ended before the press
/// (review of #3324).
#[test]
fn a_press_after_the_middle_release_in_the_same_frame_steps() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let second = ids[3];
    let at = photo_center(&h);
    h.app.synthetic.extend([egui::Event::PointerMoved(at), button(egui::PointerButton::Middle, at, true)]);
    h.settle(SETTLE);
    assert!(h.view.ctx.input(|i| i.pointer.middle_down()), "the middle button is held");
    h.events.extend([
        button(egui::PointerButton::Middle, at, false),
        button(egui::PointerButton::Extra2, at, true),
        button(egui::PointerButton::Extra2, at, false),
    ]);
    h.step();
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(second), "Forward after the middle release steps");
}

/// A context menu is open: an egui popup, or a framework layer that takes keys.
fn menu_open(h: &Headless) -> bool {
    egui::Popup::is_any_open(&h.view.ctx) || craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Keys)
}

/// While a photo's context menu is open, Back / Forward keep the photo: the menu's actions are for
/// the photo it was opened on. Once the menu is closed, Forward steps again (review of #3324).
#[test]
fn the_buttons_do_nothing_while_a_context_menu_is_open() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let (first, second) = (ids[2], ids[3]);
    // right-click the photo in the loupe
    let at = photo_center(&h);
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.app.synthetic.extend([button(egui::PointerButton::Secondary, at, true), button(egui::PointerButton::Secondary, at, false)]);
    h.settle(SETTLE);
    assert!(menu_open(&h), "the photo's context menu is open");
    assert_eq!(h.app.session.active(), Some(first));
    for button in [egui::PointerButton::Extra2, egui::PointerButton::Extra1] {
        press(&mut h, button);
        assert_eq!(h.app.session.active(), Some(first), "the open menu keeps {button:?}");
        assert!(menu_open(&h), "{button:?} leaves the menu as it was");
    }
    let esc = |pressed| egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: Some(egui::Key::Escape),
        pressed,
        repeat: false,
        modifiers: Default::default(),
    };
    h.app.synthetic.extend([esc(true), esc(false)]);
    h.settle(SETTLE);
    assert!(!menu_open(&h), "Esc closed the menu");
    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(second), "with the menu closed Forward steps again");
}

/// A press in the input of a hidden logic-only tick (the window minimized) is dropped: the photo
/// does not jump on the next visible frame, with no press in it. A press after that steps as usual
/// (review of #3324).
#[test]
fn a_press_in_a_hidden_tick_does_not_step_later() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let (first, second) = (ids[2], ids[3]);
    assert!(h.app.fonts_ready, "the shortcut pass runs");
    assert_eq!(h.app.session.active(), Some(first));
    let at = photo_center(&h);
    // the host's hidden tick: its input goes through the hook and `logic`, no UI pass follows
    let events = vec![button(egui::PointerButton::Extra2, at, true), button(egui::PointerButton::Extra2, at, false)];
    let mut raw = crate::headless::HeadlessView::raw_input(egui::vec2(1200.0, 800.0), 1.0, h.time(), events);
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(true);
    let ctx = h.view.ctx.clone();
    h.app.raw_input_hook(&ctx, &mut raw);
    let app = &mut h.app;
    let _ = ctx.run_logic(&raw, |ctx| app.logic(ctx));
    h.step();
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(first), "the hidden tick's press does not step on the next visible frame");
    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(second), "a press in a visible frame steps");
}

/// While photos are carried Back / Forward keep the photo, also with no button down (a hidden pass
/// can take the drag's release before the app ends the drag, in that frame's UI pass after the
/// shortcuts). Once nothing is carried, Forward steps again (review of #3324).
#[test]
fn the_buttons_do_nothing_while_photos_are_carried() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    let (first, second) = (ids[2], ids[3]);
    h.app.ui.dragging_photos = Some(vec![first.0]);
    let at = photo_center(&h);
    h.events.extend([button(egui::PointerButton::Extra2, at, true), button(egui::PointerButton::Extra2, at, false)]);
    h.step();
    assert_eq!(h.app.session.active(), Some(first), "Forward while photos are carried keeps the photo");
    h.app.ui.dragging_photos = None;
    press(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(second), "with nothing carried Forward steps again");
}

/// In the Map view Back / Forward step the active photo as ← and → do there (review of #3324). A
/// focused pin, which takes the arrow keys, keeps the buttons too: the shortcut pass yields to it as
/// to any control with the keyboard.
#[test]
fn in_the_map_view_the_buttons_step_as_the_arrow_keys_do() {
    let (mut h, ids) = detail_on_third([1200.0, 800.0], json!({}));
    h.app.run("view.map", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.ui.view, ViewMode::Map);
    let at = egui::pos2(600.0, 400.0);
    let click = |h: &mut Headless, b: egui::PointerButton| {
        h.app.synthetic.extend([egui::Event::PointerMoved(at), button(b, at, true), button(b, at, false)]);
        h.settle(SETTLE);
    };
    let key = |h: &mut Headless, k: &str| {
        let r = h.request("ui.key", json!({"key": k}), T);
        assert_eq!(r["ok"], true, "{k}: {r}");
        h.settle(SETTLE);
    };
    key(&mut h, "ArrowRight");
    assert_eq!(h.app.session.active(), Some(ids[3]), "→ shows the next photo in the map");
    click(&mut h, egui::PointerButton::Extra2);
    assert_eq!(h.app.session.active(), Some(ids[4]), "so does Forward");
    click(&mut h, egui::PointerButton::Extra1);
    assert_eq!(h.app.session.active(), Some(ids[3]), "Back shows the previous one");
    key(&mut h, "ArrowLeft");
    assert_eq!(h.app.session.active(), Some(ids[2]), "as ← does");
    assert_eq!(h.app.ui.view, ViewMode::Map, "the map stays open");
}
