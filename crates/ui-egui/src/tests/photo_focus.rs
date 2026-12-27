//! Headless tests of the photos as keyboard focus stops (#5713): the grid's photos are one Tab stop on the active photo
//! and the Detail view's photo is one; the photo keys (arrows, Home, End, page keys, ratings) then act there with the
//! focus and the selection together, the focus shows and is named, and Shift+Tab leaves the photos again without
//! hiding the panels.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
/// More presses than the window has stops: a walk that has not arrived by then never will.
const MAX_PRESSES: usize = 300;

fn demo(view: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.view.ctx.enable_accesskit();
    h.step();
    assert!(h.app.run(view, json!({})).is_ok());
    h.app.ui.left_panel = true;
    h.settle(SETTLE);
    h
}

fn key(h: &mut Headless, k: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": k, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
}

/// The control-channel name of the widget with the keyboard focus.
fn focused_name(h: &Headless) -> Option<String> {
    let id = h.view.ctx.memory(|m| m.focused())?;
    h.app.widget_hits.iter().find(|(_, hit)| hit.id == id).map(|(name, _)| name.clone())
}

fn loupe_focused(h: &Headless) -> bool {
    h.view.ctx.memory(|m| m.focused()) == Some(egui::Id::unique("loupe"))
}

/// Presses Tab (Shift+Tab with `back`) until `arrived`, and says whether it did.
fn tab_until(h: &mut Headless, back: bool, arrived: impl Fn(&Headless) -> bool) -> bool {
    (0..MAX_PRESSES).any(|_| {
        key(h, "Tab", back);
        arrived(h)
    })
}

fn on_a_thumbnail(h: &Headless) -> bool {
    focused_name(h).is_some_and(|name| name.starts_with("thumb:"))
}

/// The panels Shift+Tab would hide: (left panel, right panel, filmstrip).
fn panels(h: &Headless) -> (bool, crate::state::RightPanel, bool) {
    (h.app.ui.left_panel, h.app.ui.right, h.app.ui.filmstrip)
}

/// The AccessKit node of the keyboard focus: its role and name.
fn focused_node(h: &Headless) -> (egui::accesskit::Role, String) {
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    let node = tree.nodes.iter().find(|(id, _)| *id == tree.focus).map(|(_, node)| node).expect("the focused node is in the tree");
    (node.role(), node.label().unwrap_or_default().to_owned())
}

/// The photos in the grid's order.
fn visible(h: &mut Headless) -> Vec<lightcraft_catalog::PhotoId> {
    h.app.session.visible().to_vec()
}

fn thumb(id: lightcraft_catalog::PhotoId) -> Option<String> {
    Some(format!("thumb:{}", id.0))
}

fn file(h: &Headless, id: lightcraft_catalog::PhotoId) -> String {
    h.app.session.catalog.photo(id).expect("the photo").file_name.clone()
}

/// Makes the photo at `at` in the grid's order the active one with the arrows, nothing focused.
fn activate(h: &mut Headless, at: usize) {
    key(h, "Home", false);
    for _ in 0..at {
        key(h, "ArrowRight", false);
    }
    let shown = visible(h);
    assert_eq!(h.app.session.active(), shown.get(at).copied(), "the arrows with nothing focused reach the photo at {at}");
}

#[test]
fn the_grid_photos_are_one_tab_stop_on_the_active_photo_and_the_photo_keys_move_it_with_the_focus() {
    let mut h = demo("view.photoGrid");
    let shown = panels(&h);
    let order = visible(&mut h);
    assert!(order.len() >= 6, "the demo library has enough photos: {}", order.len());
    // the active photo is not the first one, and not the one drawn first
    activate(&mut h, 2);
    assert!(tab_until(&mut h, false, on_a_thumbnail), "Tab never reached a photo of the grid");
    assert_eq!(focused_name(&h), thumb(order[2]), "Tab enters the grid on the active photo");
    // the photo with the focus is named and is a list item to a screen reader
    let (role, name) = focused_node(&h);
    assert_eq!(role, egui::accesskit::Role::ListItem);
    assert!(name.starts_with(&file(&h, order[2])), "{name:?}");
    // the arrows move to the neighbour in the grid's order, once per press, and the focus goes with the active photo
    key(&mut h, "ArrowRight", false);
    assert_eq!(h.app.session.active(), Some(order[3]), "ArrowRight on the focused photo moves to the next photo");
    assert_eq!(focused_name(&h), thumb(order[3]), "the focus follows the active photo");
    assert!(focused_node(&h).1.starts_with(&file(&h, order[3])), "the screen reader hears the photo the arrow moved to");
    key(&mut h, "ArrowLeft", false);
    assert_eq!(h.app.session.active(), Some(order[2]));
    assert_eq!(focused_name(&h), thumb(order[2]));
    // the photo keys act on the photo with the focus
    key(&mut h, "3", false);
    assert_eq!(h.app.session.catalog.photo(order[2]).expect("the photo").rating, 3, "3 rates the focused photo");
    // End, Home and the page keys move the photo as they do with nothing focused, and the focus goes along
    let last = *order.last().expect("a photo");
    key(&mut h, "End", false);
    assert_eq!(h.app.session.active(), Some(last), "End on the focused photo goes to the last photo");
    assert_eq!(focused_name(&h), thumb(last), "the focus follows End");
    key(&mut h, "Home", false);
    assert_eq!(h.app.session.active(), Some(order[0]), "Home on the focused photo goes to the first photo");
    assert_eq!(focused_name(&h), thumb(order[0]), "the focus follows Home");
    // Page Down scrolls the grid as with nothing focused (large thumbnails, so there is somewhere to scroll), and the
    // focus stays on the active photo though its row has scrolled away
    h.app.ui.thumb_size = crate::state::THUMB_SIZE_MAX;
    h.settle(SETTLE);
    let top = h.app.grid_scroll.unwrap_or_default();
    key(&mut h, "PageDown", false);
    h.settle(SETTLE);
    assert!(h.app.grid_scroll.unwrap_or_default() > top, "Page Down on the focused photo scrolls the grid: {:?}", h.app.grid_scroll);
    let paged = h.app.session.active().expect("an active photo");
    assert_eq!(paged, order[0], "Page Down scrolls and leaves the active photo");
    assert_eq!(focused_name(&h), thumb(paged), "the focus stays on the active photo");
    // the photos are one stop: the next Tab leaves the grid, and Shift+Tab comes back to the active photo
    key(&mut h, "Tab", false);
    assert!(!on_a_thumbnail(&h), "Tab leaves the grid's photos, not to another photo: {:?}", focused_name(&h));
    assert!(tab_until(&mut h, true, on_a_thumbnail), "Shift+Tab came back to the grid's photos");
    assert_eq!(focused_name(&h), thumb(paged), "Shift+Tab comes back to the active photo");
    // Shift+Tab moves the focus back out of the photos, and leaves the panels alone; Tab comes back to them
    key(&mut h, "Tab", true);
    assert!(!on_a_thumbnail(&h) && h.view.ctx.memory(|m| m.focused()).is_some(), "Shift+Tab moved the focus to the control before");
    assert_eq!(panels(&h), shown, "Shift+Tab from a focused photo moves the focus and hides no panel");
    assert!(tab_until(&mut h, false, on_a_thumbnail), "Tab came back to the grid's photos");
}

/// An arrow and a rating typed in one pass, with the second photo active and focused by Tab (`focused`) or with
/// nothing focused: the photo the arrow made active, and the photos the rating went to (by their place in the grid).
fn arrow_and_rating_in_one_pass(focused: bool) -> (usize, Vec<usize>) {
    let mut h = demo("view.photoGrid");
    let order = visible(&mut h);
    activate(&mut h, 1);
    if focused {
        assert!(tab_until(&mut h, false, on_a_thumbnail), "Tab never reached a photo of the grid");
        assert_eq!(focused_name(&h), thumb(order[1]));
    }
    let ratings = |h: &Headless| order.iter().map(|id| h.app.session.catalog.photo(*id).expect("the photo").rating).collect::<Vec<_>>();
    let before = ratings(&h);
    // a rating neither the second nor the third photo has yet
    let (stars, digit) = [(1, egui::Key::Num1), (2, egui::Key::Num2), (3, egui::Key::Num3), (4, egui::Key::Num4)]
        .into_iter()
        .find(|(stars, _)| before.get(1..3).is_some_and(|two| !two.contains(stars)))
        .expect("a free rating");
    let key = |key, pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE };
    h.events.extend([key(egui::Key::ArrowRight, true), key(egui::Key::ArrowRight, false), key(digit, true)]);
    h.events.extend([egui::Event::Text(stars.to_string()), key(digit, false)]);
    for _ in 0..3 {
        h.step();
    }
    let active = h.app.session.active().and_then(|id| order.iter().position(|o| *o == id)).expect("an active photo in the grid");
    let rated = ratings(&h).iter().zip(&before).enumerate().filter(|(_, (now, was))| now != was).map(|(at, _)| at).collect();
    (active, rated)
}

/// A focused photo leaves an arrow and a rating typed in one pass (key repeat, fast typing, a batched script) to the
/// photo keys exactly as nothing focused does: one move per press, and the rating on the same photo.
#[test]
fn an_arrow_and_a_rating_in_one_pass_act_on_a_focused_grid_photo_as_with_nothing_focused() {
    let unfocused = arrow_and_rating_in_one_pass(false);
    assert_eq!(unfocused.0, 2, "with nothing focused the arrow moves one photo");
    assert_eq!(unfocused.1.len(), 1, "with nothing focused the rating goes to one photo: {unfocused:?}");
    assert_eq!(arrow_and_rating_in_one_pass(true), unfocused, "a focused photo takes the same keys the same way");
}

#[test]
fn tab_reaches_the_detail_photo_which_shows_its_focus_and_moves_between_photos_by_arrow() {
    let mut h = demo("view.detail");
    let shown = panels(&h);
    assert!(tab_until(&mut h, false, loupe_focused), "Tab never reached the Detail view's photo");
    let start = h.app.session.active().expect("an active photo");
    let (role, name) = focused_node(&h);
    assert_eq!(role, egui::accesskit::Role::Button);
    assert!(name.starts_with("Photo:"), "{name:?}");
    // a focus ring in the theme's focus colour runs around the photo's area
    let canvas = h.app.canvas_rect.expect("the photo's area");
    let focus = crate::theme::Tokens::get(&h.view.ctx).focus;
    let ring = |h: &Headless| {
        h.view.painted_shapes().iter().any(|shape| {
            matches!(shape, egui::epaint::Shape::Rect(r) if r.stroke.color == focus && r.stroke.width > 0.0 && r.rect.contains_rect(canvas.shrink(1.0)))
        })
    };
    assert!(ring(&h), "the focused photo shows a focus ring");
    // the arrows move between photos and the photo keeps the focus
    let live = |h: &Headless| {
        let tree = h.view.accesskit.as_ref().expect("accessibility tree");
        let id = crate::panels::detail::photo_live_id().accesskit_id();
        tree.nodes.iter().find(|(node, _)| *node == id).map(|(_, node)| (node.live(), node.value().unwrap_or_default().to_owned()))
    };
    assert!(live(&h).is_none_or(|(_, said)| said.is_empty()), "the photo is not read twice when the focus arrives: {:?}", live(&h));
    key(&mut h, "ArrowRight", false);
    let next = h.app.session.active().expect("an active photo");
    assert_ne!(next, start, "ArrowRight on the focused photo moved to the next one");
    assert!(loupe_focused(&h));
    // the focused node keeps its id, so a polite live region says the photo the arrow moved to
    let (politeness, said) = live(&h).expect("a live region while the photo has the focus");
    assert_eq!(politeness, Some(egui::accesskit::Live::Polite));
    let file = h.app.session.catalog.photo(next).expect("the photo").file_name.clone();
    assert!(said.starts_with("Photo:") && said.contains(&file), "{said:?}");
    key(&mut h, "ArrowLeft", false);
    assert_eq!(h.app.session.active(), Some(start));
    // Shift+Tab leaves the photo without hiding the panels, and its ring goes
    key(&mut h, "Tab", true);
    assert!(!loupe_focused(&h) && h.view.ctx.memory(|m| m.focused()).is_some(), "Shift+Tab moved the focus to the control before");
    assert_eq!(panels(&h), shown, "Shift+Tab from the focused photo hides no panel");
    assert!(!ring(&h), "the ring goes with the focus");
}

fn rating(h: &Headless, id: lightcraft_catalog::PhotoId) -> u8 {
    h.app.session.catalog.photo(id).expect("the photo").rating
}

/// With the active photo filtered out of the grid, Tab enters on a photo that is shown, and that photo becomes the
/// active one: the photo keys act on the photo the focus is on, never on a hidden one, even a rating typed right after
/// the Tab, in the same pass (the focus moves at the start of the pass, before the shortcuts read the rating).
#[test]
fn tab_into_a_grid_that_hides_the_active_photo_makes_the_focused_photo_the_active_one() {
    let mut h = demo("view.photoGrid");
    let order = visible(&mut h);
    // the first photo has five stars and the third, made active, one
    activate(&mut h, 0);
    key(&mut h, "5", false);
    activate(&mut h, 2);
    key(&mut h, "1", false);
    let hidden = order[2];
    assert_eq!(rating(&h, hidden), 1);
    // two stars and up: the rating typed below keeps the photo it rates in the grid
    assert!(h.app.run("library.filter", json!({"rating": 2})).is_ok());
    h.settle(SETTLE);
    let shown = visible(&mut h);
    assert!(!shown.contains(&hidden) && !shown.is_empty(), "the filter hides the active photo and shows others");
    // the focus on the control just before the grid's photos, so the next Tab lands on them, and the hidden photo
    // the active one again (the Tab onto the photos made a shown one active)
    assert!(tab_until(&mut h, false, on_a_thumbnail), "Tab never reached a photo of the grid");
    key(&mut h, "Tab", true);
    assert!(!on_a_thumbnail(&h) && h.view.ctx.memory(|m| m.focused()).is_some(), "Shift+Tab moved the focus to the control before");
    assert!(h.app.run("library.select", json!({"ids": [hidden.0], "active": hidden.0})).is_ok());
    h.settle(SETTLE);
    assert!(!on_a_thumbnail(&h), "the focus stays before the grid's photos: {:?}", focused_name(&h));
    assert_eq!(h.app.session.active(), Some(hidden), "the hidden photo is the active one");
    let ratings = |h: &Headless| shown.iter().map(|id| rating(h, *id)).collect::<Vec<_>>();
    let before = ratings(&h);
    // a rating the filter still shows and the photo Tab enters on (the first shown, the active one being hidden)
    // does not have yet
    let first = before.first().copied().expect("a shown photo");
    let (stars, digit) = [(2, egui::Key::Num2), (3, egui::Key::Num3), (4, egui::Key::Num4), (5, egui::Key::Num5)]
        .into_iter()
        .find(|(stars, _)| *stars != first)
        .expect("a free rating");
    let key = |key, pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE };
    h.events.extend([key(egui::Key::Tab, true), key(egui::Key::Tab, false), key(digit, true)]);
    h.events.extend([egui::Event::Text(stars.to_string()), key(digit, false)]);
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(rating(&h, hidden), 1, "the hidden photo keeps its rating");
    let focused = focused_name(&h);
    let on = shown.iter().position(|id| thumb(*id) == focused).expect("the Tab put the focus on a photo the grid shows");
    assert_eq!(h.app.session.active(), shown.get(on).copied(), "the focused photo is the active one");
    let rated = ratings(&h).iter().zip(&before).enumerate().filter(|(_, (now, was))| now != was).map(|(at, _)| at).collect::<Vec<_>>();
    assert_eq!(rated, vec![on], "the rating typed with the Tab rates the focused photo, and only it: {before:?} -> {:?}", ratings(&h));
    assert_eq!(ratings(&h).get(on).copied(), Some(stars), "with the rating typed");
}

/// Tab into the grid with the active photo scrolled far away, beyond the rows the grid prepares, brings that photo
/// wholly into view with the one press that enters, so its focus ring shows and the photo the keys act on can be seen.
#[test]
fn tab_into_the_grid_brings_the_active_photo_far_away_wholly_into_view() {
    let mut h = demo("view.photoGrid");
    h.app.ui.thumb_size = crate::state::THUMB_SIZE_MAX;
    h.settle(SETTLE);
    let order = visible(&mut h);
    activate(&mut h, 0);
    page_away(&mut h, order[0], Away::BeyondThePrefetch);
    assert_eq!(h.app.session.active(), Some(order[0]), "the page keys scroll and leave the active photo");
    assert!(tab_until(&mut h, false, on_a_thumbnail), "Tab never reached a photo of the grid");
    assert_eq!(focused_name(&h), thumb(order[0]), "Tab enters on the active photo");
    still(&mut h);
    let (cell, view) = cell_and_view(&h, order[0]);
    assert!(view.contains_rect(cell), "the press that entered brought the photo wholly into view: {cell:?} in {view:?}");
    assert_eq!(focused_name(&h), thumb(order[0]), "and it keeps the focus");
}

/// Types `keys` (each with Shift or not) in one input pass, as key repeat, fast typing or a batched script does.
fn one_pass(h: &mut Headless, keys: &[(egui::Key, bool)]) {
    for &(key, shift) in keys {
        let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
        h.events.extend([true, false].map(|pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }));
    }
    for _ in 0..3 {
        h.step();
    }
}

/// Puts the focus on the control just before the grid's photos (`back`: just after them), so the next Tab (Shift+Tab)
/// lands on them.
fn focus_beside_the_grid(h: &mut Headless, back: bool) {
    assert!(tab_until(h, false, on_a_thumbnail), "Tab never reached a photo of the grid");
    key(h, "Tab", !back);
    assert!(!on_a_thumbnail(h) && h.view.ctx.memory(|m| m.focused()).is_some(), "the focus moved beside the grid's photos");
}

/// A photo key typed in the same pass as the Tab (or Shift+Tab) that brings the focus into the grid from outside acts
/// on the photo the focus lands on, as it does once the focus is there: the arrow moves to the next photo and End to
/// the last, and the focus goes along.
#[test]
fn a_photo_key_typed_with_the_tab_into_the_grid_moves_from_the_active_photo() {
    let mut h = demo("view.photoGrid");
    let order = visible(&mut h);
    let last = *order.last().expect("a photo");
    for (back, key, to) in [(false, egui::Key::ArrowRight, order[3]), (true, egui::Key::ArrowRight, order[3]), (false, egui::Key::End, last)] {
        activate(&mut h, 2);
        focus_beside_the_grid(&mut h, back);
        assert_eq!(h.app.session.active(), Some(order[2]));
        one_pass(&mut h, &[(egui::Key::Tab, back), (key, false)]);
        assert_eq!(h.app.session.active(), Some(to), "{key:?} typed with the Tab (Shift: {back}) moved the active photo");
        assert_eq!(focused_name(&h), thumb(to), "the focus goes with it");
    }
}

/// With the active photo filtered out, Tab with an arrow in the same pass enters on the first photo shown and the
/// arrow moves on to the second; the hidden photo stays where it was.
#[test]
fn an_arrow_typed_with_the_tab_into_a_grid_that_hides_the_active_photo_moves_from_the_photo_tab_enters_on() {
    let mut h = demo("view.photoGrid");
    let order = visible(&mut h);
    activate(&mut h, 0);
    key(&mut h, "5", false);
    activate(&mut h, 1);
    key(&mut h, "5", false);
    activate(&mut h, 2);
    key(&mut h, "1", false);
    let hidden = order[2];
    assert!(h.app.run("library.filter", json!({"rating": 2})).is_ok());
    h.settle(SETTLE);
    let shown = visible(&mut h);
    assert!(!shown.contains(&hidden) && shown.len() >= 2, "the filter hides the active photo and shows two others");
    focus_beside_the_grid(&mut h, false);
    assert!(h.app.run("library.select", json!({"ids": [hidden.0], "active": hidden.0})).is_ok());
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(hidden), "the hidden photo is the active one");
    one_pass(&mut h, &[(egui::Key::Tab, false), (egui::Key::ArrowRight, false)]);
    assert_eq!(h.app.session.active(), Some(shown[1]), "the arrow moved on from the photo Tab entered on");
    assert_eq!(focused_name(&h), thumb(shown[1]), "the focus goes with it");
}

/// Tab into the grid and out again in one pass leaves an arrow of the same pass to the control the focus ends on: the
/// photos never had the focus, so the active photo stays.
#[test]
fn an_arrow_typed_after_tabbing_through_the_grid_in_one_pass_leaves_the_photos_alone() {
    let mut h = demo("view.photoGrid");
    let order = visible(&mut h);
    activate(&mut h, 2);
    focus_beside_the_grid(&mut h, false);
    one_pass(&mut h, &[(egui::Key::Tab, false), (egui::Key::Tab, false), (egui::Key::ArrowRight, false)]);
    assert!(!on_a_thumbnail(&h), "the second Tab left the grid's photos: {:?}", focused_name(&h));
    assert_eq!(h.app.session.active(), Some(order[2]), "the arrow did not move the photos");
}

/// Tab with an arrow typed in one batch brings the focus to the Detail view's photo and moves to the next photo; the
/// photo keeps the focus. The app runs the arrow in the pass after the Tab (#7023), so the focus lands first and the
/// arrow is a move: the screen reader hears the photo moved to, and a later arrow is said too.
#[test]
fn an_arrow_typed_with_the_tab_into_the_detail_photo_moves_to_the_next_photo() {
    // the Tabs that bring the focus to the photo from the view as it opens: all but the last, then that one with an arrow
    let presses = {
        let mut h = demo("view.detail");
        (1..=MAX_PRESSES).find(|_| {
            key(&mut h, "Tab", false);
            loupe_focused(&h)
        })
    };
    let presses = presses.expect("Tab never reached the Detail view's photo");
    let mut h = demo("view.detail");
    for _ in 1..presses {
        key(&mut h, "Tab", false);
    }
    assert!(!loupe_focused(&h), "the focus is before the photo");
    let start = h.app.session.active().expect("an active photo");
    one_pass(&mut h, &[(egui::Key::Tab, false), (egui::Key::ArrowRight, false)]);
    assert!(loupe_focused(&h), "the Tab brought the focus to the photo");
    let next = h.app.session.active().expect("an active photo");
    assert_ne!(next, start, "the arrow typed with the Tab moved to the next photo");
    let said = |h: &Headless| {
        let tree = h.view.accesskit.as_ref().expect("accessibility tree");
        let id = crate::panels::detail::photo_live_id().accesskit_id();
        tree.nodes.iter().find(|(node, _)| *node == id).and_then(|(_, node)| node.value().map(str::to_owned)).unwrap_or_default()
    };
    for _ in 0..3 {
        h.step();
    }
    assert!(said(&h).contains(&file(&h, next)), "the photo moved to is said: {:?}", said(&h));
    // a later arrow is a move, and is said
    key(&mut h, "ArrowRight", false);
    let after = h.app.session.active().expect("an active photo");
    assert_ne!(after, next);
    assert!(said(&h).contains(&file(&h, after)), "the next move is said: {:?}", said(&h));
}

/// Whether a ring in the theme's focus colour runs around the Detail view's photo area.
fn detail_ring(h: &Headless) -> bool {
    let Some(canvas) = h.app.canvas_rect else { return false };
    let focus = crate::theme::Tokens::get(&h.view.ctx).focus;
    h.view.painted_shapes().iter().any(|shape| {
        matches!(shape, egui::epaint::Shape::Rect(r) if r.stroke.color == focus && r.stroke.width > 0.0 && r.rect.contains_rect(canvas.shrink(1.0)))
    })
}

/// Whether a photo's menu (the grid's or the Detail view's) is open.
fn menu_open(h: &Headless) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == "button:contextSetRating")
}

/// The Detail photo's menu, opened with a right click and closed with Escape, gives the focus back to the photo. No ring
/// shows then (a press, not Tab, put the focus there), and the arrows move between photos. Tab to the photo still shows
/// the ring.
#[test]
fn the_detail_photo_shows_no_ring_after_its_menu_closes_and_the_arrows_still_move_the_photo() {
    let mut h = demo("view.detail");
    let canvas = h.app.canvas_rect.expect("the photo's area");
    let r = h.request("ui.click", json!({"x": canvas.center().x, "y": canvas.center().y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(menu_open(&h), "the photo's menu opened");
    key(&mut h, "Escape", false);
    h.settle(SETTLE);
    assert!(!menu_open(&h), "Escape closed the menu");
    assert!(loupe_focused(&h), "the menu gave the focus back to the photo");
    assert!(!detail_ring(&h), "no ring after the menu closes: nobody pressed Tab");
    let start = h.app.session.active().expect("an active photo");
    key(&mut h, "ArrowRight", false);
    h.settle(SETTLE);
    assert_ne!(h.app.session.active(), Some(start), "ArrowRight moves to the next photo");
    assert!(loupe_focused(&h), "and the photo keeps the focus");
    assert!(!detail_ring(&h), "an arrow shows no ring either");
    // Tab away and back: the ring shows
    key(&mut h, "Tab", true);
    assert!(!loupe_focused(&h));
    assert!(tab_until(&mut h, false, loupe_focused), "Tab comes back to the photo");
    assert!(detail_ring(&h), "Tab to the photo shows the ring");
}

/// The grid's photo menu, opened with a right click on the active photo and closed with Escape, gives the focus back to
/// the photo; ArrowRight then moves to the next photo and the focus goes along.
#[test]
fn an_arrow_after_the_grid_photo_menu_closes_moves_the_photo_and_the_focus() {
    let mut h = demo("view.photoGrid");
    let order = visible(&mut h);
    activate(&mut h, 2);
    let r = h.request("ui.clickWidget", json!({"id": format!("thumb:{}", order[2].0), "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(menu_open(&h), "the photo's menu opened");
    key(&mut h, "Escape", false);
    h.settle(SETTLE);
    assert!(!menu_open(&h), "Escape closed the menu");
    assert_eq!(focused_name(&h), thumb(order[2]), "the menu gave the focus back to the photo");
    key(&mut h, "ArrowRight", false);
    assert_eq!(h.app.session.active(), Some(order[3]), "ArrowRight moves to the next photo");
    assert_eq!(focused_name(&h), thumb(order[3]), "the focus goes with it");
}

/// The AccessKit id of the grid cell of `id`, from its control-channel registration.
fn cell_node(h: &Headless, id: lightcraft_catalog::PhotoId) -> Option<egui::accesskit::NodeId> {
    let name = thumb(id)?;
    h.app.widget_hits.iter().find(|(n, _)| *n == name).map(|(_, hit)| hit.id.accesskit_id())
}

/// The active photo's cell, scrolled far out of view (no active photo: the first photo's), is still built as the
/// grid's Tab stop; it sits in its place in the screen reader's list of photos, before the photos shown when it is
/// above them and after them when it is below, and no thumbnail is asked for it while it is out of view.
#[test]
fn the_stop_far_out_of_view_keeps_its_place_in_the_list_and_asks_for_no_thumbnail() {
    // (the stop's place: the first photo active, no photo active, the last photo active)
    for case in ["first", "none", "last"] {
        let mut h = demo("view.photoGrid");
        h.app.ui.thumb_size = crate::state::THUMB_SIZE_MAX;
        h.settle(SETTLE);
        let order = visible(&mut h);
        let at_end = case == "last";
        let stop = if at_end { *order.last().expect("a photo") } else { order[0] };
        if at_end {
            key(&mut h, "End", false);
        } else {
            activate(&mut h, 0);
        }
        if case == "none" {
            assert!(h.app.run("library.select", json!({"ids": []})).is_ok());
            h.settle(SETTLE);
            assert_eq!(h.app.session.active(), None, "no active photo");
        }
        h.settle(SETTLE);
        for _ in 0..4 {
            key(&mut h, if at_end { "PageUp" } else { "PageDown" }, false);
        }
        h.settle(SETTLE);
        let viewport = h.app.widgets.iter().find(|(w, _)| w == "grid:scroll").map(|(_, r)| *r).expect("the grid");
        let shown: Vec<_> =
            order.iter().copied().filter(|&id| h.app.widgets.iter().any(|(w, r)| Some(w.clone()) == thumb(id) && r.intersects(viewport))).collect();
        assert!(!shown.is_empty() && !shown.contains(&stop), "the stop's row has scrolled away ({case})");
        let far = cell_node(&h, stop).expect("the stop is built while out of view");
        assert!(!h.app.renderer.thumb_was_asked(stop), "no thumbnail is asked for the stop far out of view ({case})");
        let tree = h.view.accesskit.as_ref().expect("accessibility tree");
        let first_shown = cell_node(&h, shown[0]).expect("a photo shown");
        let last_shown = cell_node(&h, *shown.last().expect("a photo shown")).expect("a photo shown");
        let list =
            tree.nodes.iter().find(|(_, node)| node.children().contains(&far)).map(|(_, node)| node.children().to_vec()).expect("the stop's list");
        let at = |n| list.iter().position(|c| *c == n);
        assert!(at(first_shown).is_some() && at(last_shown).is_some(), "the photos shown are in the stop's list ({case})");
        if at_end {
            assert!(at(far) > at(last_shown), "the stop below the view comes after the photos shown ({case})");
        } else {
            assert!(at(far) < at(first_shown), "the stop above the view comes before the photos shown ({case})");
        }
        // Tab still reaches it
        assert!(tab_until(&mut h, false, on_a_thumbnail), "Tab never reached a photo of the grid");
        assert_eq!(focused_name(&h), thumb(stop), "({case})");
    }
}

/// The grid's view and the cell of `id` as the last pass laid them out (the stop's cell is listed out of view too).
fn cell_and_view(h: &Headless, id: lightcraft_catalog::PhotoId) -> (egui::Rect, egui::Rect) {
    let view = h.app.widgets.iter().find(|(w, _)| w == "grid:scroll").map(|(_, r)| *r).expect("the grid");
    let cell = h.app.widgets.iter().find(|(w, _)| Some(w.clone()) == thumb(id)).map(|(_, r)| *r).expect("the photo's cell is built");
    (cell, view)
}

/// Whether some area of `cell` is inside `view` (an edge it only touches is not).
fn shows_part(cell: egui::Rect, view: egui::Rect) -> bool {
    cell.intersect(view).is_positive()
}

fn selected(h: &Headless) -> Vec<lightcraft_catalog::PhotoId> {
    h.app.session.selection.ids.clone()
}

/// A press of `key` (with Shift or not) by itself, then the frames until the grid is still again.
fn press(h: &mut Headless, key: egui::Key, shift: bool) {
    let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
    h.events.extend([true, false].map(|pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }));
    still(h);
}

/// Runs frames until nothing is pending and the grid's scroll has stopped gliding (a scroll to a photo far away glides
/// for longer than `settle`'s few quiet frames).
fn still(h: &mut Headless) {
    h.settle(SETTLE);
    let mut unmoved = 0;
    let mut at = h.app.grid_scroll;
    for _ in 0..MAX_PRESSES {
        h.step();
        unmoved = if h.app.grid_scroll == at { unmoved + 1 } else { 0 };
        at = h.app.grid_scroll;
        if unmoved >= 3 {
            return;
        }
    }
    panic!("the grid never stopped scrolling");
}

/// The keys that act on the focused photo itself: Enter and Space activate it (select it alone, as a click does),
/// Shift+F10 and the Menu key open its menu.
const PHOTO_ACTS: [(egui::Key, bool, bool); 4] =
    [(egui::Key::Enter, false, false), (egui::Key::Space, false, false), (egui::Key::F10, true, true), (egui::Key::Menu, false, true)];

/// The largest thumbnails, the first three photos selected with the first active, nothing focused.
fn three_selected() -> (Headless, Vec<lightcraft_catalog::PhotoId>) {
    let mut h = demo("view.photoGrid");
    h.app.ui.thumb_size = crate::state::THUMB_SIZE_MAX;
    h.settle(SETTLE);
    let order = visible(&mut h);
    activate(&mut h, 0);
    assert!(h.app.run("library.select", json!({"ids": [order[0].0, order[1].0, order[2].0], "active": order[0].0})).is_ok());
    h.settle(SETTLE);
    (h, order)
}

/// [`three_selected`], and the focus brought to the active photo by Tab.
fn three_selected_and_focused() -> (Headless, Vec<lightcraft_catalog::PhotoId>) {
    let (mut h, order) = three_selected();
    assert!(tab_until(&mut h, false, on_a_thumbnail), "Tab never reached a photo of the grid");
    assert_eq!(focused_name(&h), thumb(order[0]), "Tab enters on the active photo");
    assert_eq!(selected(&h).len(), 3, "Tab keeps the selection");
    (h, order)
}

/// How far out of the grid's view a photo is.
#[derive(Clone, Copy, Debug)]
enum Away {
    /// No part of it in view (its row is still prepared, a page away).
    OnePage,
    /// More than a whole view away, beyond the rows the grid prepares around the view.
    BeyondThePrefetch,
}

impl Away {
    fn holds(self, cell: egui::Rect, view: egui::Rect) -> bool {
        match self {
            Away::OnePage => !shows_part(cell, view),
            Away::BeyondThePrefetch => cell.bottom() < view.top() - view.height(),
        }
    }
}

/// Page Down until the photo `id`, above the view, is `how` far away; returns the number of presses.
fn page_away(h: &mut Headless, id: lightcraft_catalog::PhotoId, how: Away) -> usize {
    let presses = (1..=MAX_PRESSES).find(|_| {
        press(h, egui::Key::PageDown, false);
        let (cell, view) = cell_and_view(h, id);
        how.holds(cell, view)
    });
    presses.unwrap_or_else(|| panic!("Page Down never took the photo {how:?} out of view"))
}

/// The wheel scrolls the grid down until the photo `id` is `how` far above its view.
fn wheel_away(h: &mut Headless, id: lightcraft_catalog::PhotoId, how: Away) {
    let (_, view) = cell_and_view(h, id);
    let at = view.center();
    assert_eq!(h.request("ui.move", json!({"x": at.x, "y": at.y}), T)["ok"], true);
    let away = (0..MAX_PRESSES).any(|_| {
        let r = h.request("ui.scroll", json!({"dx": 0.0, "dy": -0.5 * view.height(), "source": "trackpad"}), T);
        assert_eq!(r["ok"], true, "{r}");
        still(h);
        let (cell, view) = cell_and_view(h, id);
        how.holds(cell, view)
    });
    assert!(away, "the wheel never took the photo {how:?} out of view");
}

/// What a key did, as the person sees it: the view, the active photo, the selection, the first photos' ratings, whether
/// a photo's menu is open, and where the grid is scrolled to.
fn outcome(h: &Headless, order: &[lightcraft_catalog::PhotoId]) -> impl PartialEq + std::fmt::Debug {
    let ratings: Vec<u8> = order.iter().take(4).map(|&id| rating(h, id)).collect();
    (h.app.ui.view, h.app.session.active(), selected(h), ratings, menu_open(h), h.app.grid_scroll)
}

/// The keys a focused grid photo wholly out of view leaves to the app: those that act on the photo itself, a rating,
/// an arrow, End and a page key.
const KEYS_LEFT_TO_THE_APP: [(egui::Key, bool); 8] = [
    (egui::Key::Enter, false),
    (egui::Key::Space, false),
    (egui::Key::F10, true),
    (egui::Key::Menu, false),
    (egui::Key::Num1, false),
    (egui::Key::ArrowRight, false),
    (egui::Key::End, false),
    (egui::Key::PageUp, false),
];

/// A focused grid photo that the page keys scrolled wholly out of view, a page away or far beyond, keeps the focus
/// but owns no key: each key does exactly what it does with nothing focused (Enter opens the active photo, a rating
/// rates the selection, the menu keys open no menu), at the first press and without scrolling halfway.
#[test]
fn a_key_on_the_focused_photo_out_of_view_does_what_it_does_with_nothing_focused() {
    for how in [Away::OnePage, Away::BeyondThePrefetch] {
        for (key, shift) in KEYS_LEFT_TO_THE_APP {
            let (mut h, order) = three_selected_and_focused();
            let pages = page_away(&mut h, order[0], how);
            assert_eq!(focused_name(&h), thumb(order[0]), "{key:?} {how:?}: the photo keeps the focus out of view");
            let at = h.app.grid_scroll;
            press(&mut h, key, shift);
            let (mut plain, _) = three_selected();
            assert_eq!(plain.view.ctx.memory(|m| m.focused()), None, "nothing focused");
            for _ in 0..pages {
                press(&mut plain, egui::Key::PageDown, false);
            }
            assert_eq!(plain.app.grid_scroll, at, "{key:?} {how:?}: the same place in the grid");
            press(&mut plain, key, shift);
            assert_eq!(outcome(&h, &order), outcome(&plain, &order), "{key:?} {how:?}: as with nothing focused");
            if h.app.ui.view == crate::state::ViewMode::PhotoGrid {
                assert!(on_a_thumbnail(&h), "{key:?} {how:?}: the photos keep the focus");
            }
        }
    }
}

/// The review's case: a right click and Escape leave the focus on the photo, the wheel takes it far away, and Enter
/// opens the photo in Detail at once, as with nothing focused.
#[test]
fn enter_opens_the_photo_after_its_menu_closed_and_the_wheel_took_it_far_away() {
    let mut h = demo("view.photoGrid");
    h.app.ui.thumb_size = crate::state::THUMB_SIZE_MAX;
    h.settle(SETTLE);
    let order = visible(&mut h);
    activate(&mut h, 0);
    let r = h.request("ui.clickWidget", json!({"id": format!("thumb:{}", order[0].0), "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(menu_open(&h), "the photo's menu opened");
    key(&mut h, "Escape", false);
    h.settle(SETTLE);
    assert_eq!(focused_name(&h), thumb(order[0]), "the menu gave the focus back to the photo");
    wheel_away(&mut h, order[0], Away::BeyondThePrefetch);
    press(&mut h, egui::Key::Enter, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "Enter opens the photo");
    assert_eq!(h.app.session.active(), Some(order[0]));
}

/// Tab and Shift+Tab go on from a focused photo out of view, so the person keeps their place: Tab to the control
/// after the photos, and Shift+Tab from there back to the photo, which comes wholly into view.
#[test]
fn tab_goes_on_from_the_focused_photo_out_of_view() {
    let (mut h, order) = three_selected_and_focused();
    press(&mut h, egui::Key::Tab, false);
    assert!(h.view.ctx.memory(|m| m.focused()).is_some() && !on_a_thumbnail(&h), "Tab leaves the photos for the next control");
    press(&mut h, egui::Key::Tab, true);
    assert_eq!(focused_name(&h), thumb(order[0]), "Shift+Tab comes back to the photo");
    page_away(&mut h, order[0], Away::BeyondThePrefetch);
    press(&mut h, egui::Key::Tab, false);
    // (the next control after the photo: a date header of the rows in view, or what follows the grid)
    assert!(h.view.ctx.memory(|m| m.focused()).is_some() && !on_a_thumbnail(&h), "Tab from the photo out of view goes on to the next control");
    press(&mut h, egui::Key::Tab, true);
    assert_eq!(focused_name(&h), thumb(order[0]), "Shift+Tab comes back to the photo");
    let (cell, view) = cell_and_view(&h, order[0]);
    assert!(view.contains_rect(cell), "and brings it wholly into view: {cell:?} in {view:?}");
    assert_eq!(selected(&h).len(), 3, "the selection stays");
}

/// Paged back into view, the focused photo owns its keys again: Enter selects it alone and the view stays the grid.
/// (Partly in view: `a_key_for_the_focused_photo_in_view_or_partly_in_view_acts_at_once`.)
#[test]
fn a_focused_photo_paged_back_into_view_owns_its_keys_again() {
    let (mut h, order) = three_selected_and_focused();
    page_away(&mut h, order[0], Away::OnePage);
    let back = (0..MAX_PRESSES).any(|_| {
        press(&mut h, egui::Key::PageUp, false);
        let (cell, view) = cell_and_view(&h, order[0]);
        shows_part(cell, view)
    });
    assert!(back, "Page Up brings the photo back into view");
    press(&mut h, egui::Key::Enter, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid, "Enter acts on the photo, not on the app");
    assert_eq!(selected(&h), vec![order[0]], "it selects the photo alone");
}

/// In view, or partly in view, the same keys act at once and the grid does not move.
#[test]
fn a_key_for_the_focused_photo_in_view_or_partly_in_view_acts_at_once() {
    for partly in [false, true] {
        for (key, shift, menu) in PHOTO_ACTS {
            let (mut h, order) = three_selected_and_focused();
            if partly {
                // scroll the view down by a little more than half the photo's row, so its top half is cut off
                let (cell, view) = cell_and_view(&h, order[0]);
                let at = view.center();
                assert_eq!(h.request("ui.move", json!({"x": at.x, "y": at.y}), T)["ok"], true);
                let dy = cell.center().y - view.top() + 1.0;
                let r = h.request("ui.scroll", json!({"dx": 0.0, "dy": -dy, "source": "trackpad"}), T);
                assert_eq!(r["ok"], true, "{r}");
                h.settle(SETTLE);
                let (cell, view) = cell_and_view(&h, order[0]);
                assert!(shows_part(cell, view) && !view.contains_rect(cell), "the photo is partly in view: {cell:?} in {view:?}");
            }
            let before = cell_and_view(&h, order[0]).0;
            press(&mut h, key, shift);
            assert_eq!(cell_and_view(&h, order[0]).0, before, "{key:?} (partly: {partly}): the grid does not move");
            // (with nothing focused Enter and Space would open the photo in Detail)
            assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid, "{key:?} (partly: {partly}): the photo's own action");
            if menu {
                assert!(menu_open(&h), "{key:?} (partly: {partly}): the menu opens at once");
            } else {
                assert_eq!(selected(&h), vec![order[0]], "{key:?} (partly: {partly}): the photo is activated at once");
            }
        }
    }
}

/// A screen reader's Click on the focused photo out of view names that photo, so it acts at once: it selects the
/// photo alone. Its Show Menu does what it did before the photo was a stop out of view: nothing (no menu can show on a
/// photo nobody sees, and the grid does not move).
#[test]
fn a_screen_readers_click_on_the_focused_photo_out_of_view_acts_and_its_show_menu_does_nothing() {
    let ask = |h: &mut Headless, action, id| {
        let node = cell_node(h, id).expect("the stop is built");
        h.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: node,
            data: None,
        }));
        still(h);
    };
    for how in [Away::OnePage, Away::BeyondThePrefetch] {
        let (mut h, order) = three_selected_and_focused();
        page_away(&mut h, order[0], how);
        ask(&mut h, egui::accesskit::Action::Click, order[0]);
        assert_eq!(selected(&h), vec![order[0]], "{how:?}: a screen reader's click selects the photo alone");
        let (mut h, order) = three_selected_and_focused();
        page_away(&mut h, order[0], how);
        let before = cell_and_view(&h, order[0]);
        ask(&mut h, egui::accesskit::Action::ShowContextMenu, order[0]);
        assert!(!menu_open(&h), "{how:?}: no menu");
        assert_eq!(cell_and_view(&h, order[0]), before, "{how:?}: the grid does not move");
        assert_eq!(selected(&h).len(), 3, "{how:?}: the selection stays");
    }
}

/// A person who uses only the mouse sees nothing move: a right click on the active photo partly in view opens its
/// menu, and a click that closes it (the menu may give the keyboard focus back to the photo) leaves the grid where it
/// was, as before the photos were a Tab stop.
#[test]
fn closing_a_photo_menu_with_the_mouse_leaves_the_grid_where_it_was() {
    let (mut h, order) = three_selected();
    // scroll down by a third of the photo's height, so its top is cut off
    let (cell, view) = cell_and_view(&h, order[0]);
    let at = view.center();
    assert_eq!(h.request("ui.move", json!({"x": at.x, "y": at.y}), T)["ok"], true);
    let dy = cell.top() - view.top() + cell.height() / 3.0;
    let r = h.request("ui.scroll", json!({"dx": 0.0, "dy": -dy, "source": "trackpad"}), T);
    assert_eq!(r["ok"], true, "{r}");
    still(&mut h);
    let (cell, view) = cell_and_view(&h, order[0]);
    assert!(shows_part(cell, view) && !view.contains_rect(cell), "the photo is partly in view: {cell:?} in {view:?}");
    let before = h.app.grid_scroll;
    let on = egui::pos2(cell.center().x, cell.bottom() - 12.0);
    let r = h.request("ui.click", json!({"x": on.x, "y": on.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    still(&mut h);
    assert!(menu_open(&h), "the photo's menu opened");
    // (on the photo, left of where the menu hangs from the pointer)
    let r = h.request("ui.click", json!({"x": on.x - 60.0, "y": on.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    still(&mut h);
    assert!(!menu_open(&h), "the click closed the menu");
    assert_eq!(h.app.grid_scroll, before, "the grid did not move");
}
