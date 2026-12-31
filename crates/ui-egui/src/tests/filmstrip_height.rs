//! The filmstrip panel's height (issue #4110): dragging the divider above it makes it taller, with bigger
//! thumbnails, and the photo above gives up the room. A strip that gets narrower keeps the active photo whole
//! (issue #6870).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::{FILM_HEIGHT, FILM_WIDTH};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn loupe() -> Headless {
    loupe_in([1200.0, 800.0])
}

fn loupe_in(window: [f32; 2]) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, window, 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let first = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

/// The dividers between the panels, as assistive technology finds them: where each is, its id and its value.
pub(super) fn dividers(h: &mut Headless) -> Vec<(egui::Rect, egui::accesskit::NodeId, f64)> {
    h.view.ctx.enable_accesskit();
    h.step();
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    tree.update()
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::Splitter)
        .filter_map(|(id, node)| {
            let b = node.bounds()?;
            let rect = egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32));
            Some((rect, *id, node.numeric_value()?))
        })
        .collect()
}

/// The divider between the photo and the strip under it.
pub(super) fn divider(h: &mut Headless) -> (egui::Rect, egui::accesskit::NodeId, f64) {
    let strip = widget(h, "filmstrip");
    dividers(h)
        .into_iter()
        .find(|(rect, ..)| rect.width() > rect.height() && rect.center().y < strip.top() && strip.top() - rect.center().y < 60.0)
        .expect("a divider above the filmstrip")
}

/// Drag with the primary button from `from` by `by`.
pub(super) fn drag(h: &mut Headless, from: egui::Pos2, by: egui::Vec2) {
    press_and_move(h, from, &steps(from, from + by, 10));
    release(h, from + by);
}

fn drag_edge(h: &mut Headless, dy: f32) {
    let from = divider(h).0.center();
    drag(h, from, egui::vec2(0.0, dy));
}

#[test]
fn dragging_the_filmstrips_top_edge_makes_it_and_its_thumbnails_bigger() {
    let mut h = loupe();
    let first = h.app.session.visible_cloned()[0].0;
    let cell = format!("film:{first}");
    // a rating, so the strip draws stars on the first photo
    let r = h.request("engine.execute", json!({"command": "photo.rate", "params": {"ids": [first], "rating": 3}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let (strip0, cell0, canvas0) = (widget(&h, "filmstrip"), widget(&h, &cell), h.app.canvas_rect.expect("the canvas"));
    let stars0 = widget(&h, &format!("film:badge:stars:{first}"));
    assert_eq!(h.app.ui.film_height, FILM_HEIGHT.default, "the usual height to start with");
    // up by 100 points: the strip grows by that much, the photo's canvas shrinks by it, the cells grow
    drag_edge(&mut h, -100.0);
    let (strip1, cell1, canvas1) = (widget(&h, "filmstrip"), widget(&h, &cell), h.app.canvas_rect.expect("the canvas"));
    let raised = h.app.ui.film_height;
    assert!((raised - (FILM_HEIGHT.default + 100.0)).abs() < 1.0, "{raised}");
    assert!((strip1.height() - strip0.height() - 100.0).abs() < 1.0, "{strip0:?} → {strip1:?}");
    assert!((canvas0.height() - canvas1.height() - 100.0).abs() < 1.0, "{canvas0:?} → {canvas1:?}");
    assert!(cell1.width() > cell0.width() * 1.5 && cell1.height() > cell0.height() * 1.5, "bigger thumbnails: {cell0:?} → {cell1:?}");
    // and bigger rating stars on them, for the high-resolution screens of #4110
    let stars = |h: &Headless| widget(h, &format!("film:badge:stars:{first}"));
    let stars1 = stars(&h);
    assert!(stars1.height() > stars0.height() * 1.5 && stars1.width() > stars0.width() * 1.5, "bigger stars: {stars0:?} → {stars1:?}");
    // far up: it grows on, but the photo keeps room, and there it stops
    drag_edge(&mut h, -900.0);
    let top = h.app.ui.film_height;
    assert!(top > raised, "{raised} → {top}");
    let photo = h.app.canvas_rect.expect("the canvas").height();
    assert!(photo >= 100.0, "the photo keeps room: {photo}");
    drag_edge(&mut h, -100.0);
    assert!((widget(&h, "filmstrip").height() - (strip0.height() + canvas0.height() - photo)).abs() < 1.0, "it stopped growing");
    // far down: it stays tall enough for its thumbnails
    drag_edge(&mut h, 1500.0);
    let least = widget(&h, &cell);
    assert!(h.app.ui.film_height < raised && least.height() >= 60.0, "{} {least:?}", h.app.ui.film_height);
    // Reset Panel Layout gives the usual height back
    h.app.run("ui.dock.reset", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.ui.film_height, FILM_HEIGHT.default);
    assert!((widget(&h, "filmstrip").height() - strip0.height()).abs() < 0.5);
}

/// Dragging the divider changes no selection and carries no photo.
#[test]
fn dragging_the_filmstrips_divider_drags_no_photo() {
    let mut h = loupe();
    let selection = (h.app.session.selection.ids.clone(), h.app.session.selection.active);
    drag_edge(&mut h, -100.0);
    assert!(h.app.ui.film_height > FILM_HEIGHT.default, "the strip grew: {}", h.app.ui.film_height);
    assert_eq!((h.app.session.selection.ids.clone(), h.app.session.selection.active), selection, "no photo was dragged or selected");
    assert_eq!(h.app.ui.dragging_photos, None, "no photo is being carried");
}

/// Resizing a scrolled strip keeps the active photo where it was: the cells grow, so the same scroll offset would show
/// other photos and leave the active one off screen.
#[test]
fn resizing_a_scrolled_filmstrip_keeps_the_active_photo_in_view() {
    let mut h = loupe();
    let ids = h.app.session.visible_cloned();
    assert!(ids.len() >= 20, "a strip two screens wide: {} photos", ids.len());
    let far = ids[ids.len() - 6];
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [far.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let cell = format!("film:{}", far.0);
    let in_view = |h: &Headless| {
        let strip = widget(h, "filmstrip");
        h.app.widgets.iter().rev().find(|(w, _)| *w == cell).is_some_and(|(_, r)| strip.intersects(*r))
    };
    assert!(in_view(&h), "the strip followed the active photo");
    let x0 = widget(&h, &cell).center().x;
    for dy in [-100.0, 60.0, -150.0] {
        drag_edge(&mut h, dy);
        assert!(in_view(&h), "after a {dy} drag the active photo is still in the strip");
        let x = widget(&h, &cell).center().x;
        assert!((x - x0).abs() < 1.0, "the active photo stayed put: {x0} → {x}");
    }
    h.app.run("ui.dock.reset", json!({})).unwrap();
    h.settle(SETTLE);
    assert!(in_view(&h), "at the usual height again the active photo is still in the strip");
}

/// With the active photo scrolled out of view, resizing keeps the photo in the middle of the strip where it was.
#[test]
fn resizing_a_strip_scrolled_away_from_the_active_photo_keeps_its_middle() {
    let mut h = loupe();
    let ids = h.app.session.visible_cloned();
    let strip = widget(&h, "filmstrip");
    let first = format!("film:{}", ids[0].0);
    let first_cell_width = widget(&h, &first).width();
    let r = h.request("ui.move", json!({"x": strip.center().x, "y": strip.center().y}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        let r = h.request("ui.scroll", json!({"dy": -200.0}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    let middle = |h: &Headless| {
        let c = widget(h, "filmstrip").center();
        ids.iter().find(|id| h.app.widgets.iter().rev().find(|(w, _)| *w == format!("film:{}", id.0)).is_some_and(|(_, r)| r.x_range().contains(c.x)))
    };
    assert!(h.app.film_scroll.is_some_and(|scroll| scroll > 2.0 * first_cell_width), "scrolled beyond the first cell and its margin");
    assert!(!h.app.widgets.iter().any(|(id, _)| *id == first), "the offscreen first cell has no widget");
    let was = middle(&h).copied().expect("a photo in the middle");
    drag_edge(&mut h, -100.0);
    assert_eq!(middle(&h).copied(), Some(was), "the same photo in the middle");
}

/// A narrower strip (the library panel opening, or a smaller window) scrolls just enough to keep the active photo at
/// its right end wholly in view.
#[test]
fn a_narrower_filmstrip_keeps_the_active_photo_at_its_right_end_whole() {
    let narrowings = [("ui.set", json!({"leftPanel": true})), ("ui.resize", json!({"width": 1300, "height": 900}))];
    for (method, params) in narrowings {
        let mut h = loupe_in([1600.0, 900.0]);
        let r = h.request("ui.set", json!({"leftPanel": false}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let wholly_in_view = |h: &Headless, cell: &str| {
            let strip = widget(h, "filmstrip");
            h.app.widgets.iter().find(|(w, _)| w == cell).is_some_and(|(_, r)| r.left() >= strip.left() - 0.5 && r.right() <= strip.right() + 0.5)
        };
        let last = h.app.session.visible_cloned().into_iter().rev().find(|id| wholly_in_view(&h, &format!("film:{}", id.0))).expect("a whole cell");
        let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [last.0]}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let cell = format!("film:{}", last.0);
        assert!(wholly_in_view(&h, &cell), "selecting a whole cell leaves it whole");
        let (strip0, cell_w) = (widget(&h, "filmstrip"), widget(&h, &cell).width());
        let r = h.request(method, params.clone(), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let strip1 = widget(&h, "filmstrip");
        assert!(strip0.width() - strip1.width() > cell_w, "{method} {params} narrowed the strip: {strip0:?} → {strip1:?}");
        assert!(wholly_in_view(&h, &cell), "after {method} {params} the active photo is whole in {strip1:?}");
    }
}

/// A strip scrolled to its right end that widens and then narrows (a window edge dragged back and forth) keeps the
/// active photo at its right end whole: egui keeps less offset than the strip had when it widened.
#[test]
fn a_filmstrip_that_widens_and_then_narrows_keeps_the_active_photo_at_its_right_end_whole() {
    let mut h = loupe_in([1300.0, 900.0]);
    let last = *h.app.session.visible_cloned().last().expect("a photo");
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [last.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let cell = format!("film:{}", last.0);
    let strip0 = widget(&h, "filmstrip");
    // one frame at each width: the frame after the widening starts from the offset the strip had before egui limited it
    for width in [1700.0, 1550.0] {
        h.size = egui::vec2(width, 900.0);
        h.step();
    }
    h.settle(SETTLE);
    let (strip1, cell1) = (widget(&h, "filmstrip"), widget(&h, &cell));
    assert!(strip1.width() > strip0.width(), "the strip is wider than it began: {strip0:?} → {strip1:?}");
    assert!(cell1.left() >= strip1.left() - 0.5 && cell1.right() <= strip1.right() + 0.5, "the last photo is whole: {cell1:?} in {strip1:?}");
}

/// An active photo cut off at the strip's left end, its centre still in view, is whole again in a narrower strip.
#[test]
fn a_narrower_filmstrip_shows_a_photo_cut_off_at_its_left_end_whole() {
    let mut h = loupe_in([1600.0, 900.0]);
    let id = h.app.session.visible_cloned()[3];
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let cell = format!("film:{}", id.0);
    let (strip0, cell0) = (widget(&h, "filmstrip"), widget(&h, &cell));
    let r = h.request("ui.move", json!({"x": strip0.center().x, "y": strip0.center().y}), T);
    assert_eq!(r["ok"], true, "{r}");
    // scroll until a quarter of the cell is past the left end
    let by = cell0.left() - strip0.left() + cell0.width() / 4.0;
    let r = h.request("ui.scroll", json!({"dy": -by}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let cut = widget(&h, &cell);
    assert!(cut.left() < strip0.left() && cut.center().x > strip0.left(), "cut off at the left end: {cut:?} in {strip0:?}");
    let r = h.request("ui.resize", json!({"width": 1300, "height": 900}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let (strip1, cell1) = (widget(&h, "filmstrip"), widget(&h, &cell));
    assert!(strip1.width() < strip0.width(), "the strip narrowed: {strip0:?} → {strip1:?}");
    assert!(cell1.left() >= strip1.left() - 0.5 && cell1.right() <= strip1.right() + 0.5, "whole again: {cell1:?} in {strip1:?}");
}

/// A strip that gets narrower while it is still scrolling to a newly selected photo goes on to show it.
#[test]
fn narrowing_a_filmstrip_does_not_stop_its_scroll_to_a_new_photo() {
    let mut h = loupe_in([1600.0, 900.0]);
    let ids = h.app.session.visible_cloned();
    let far = ids[ids.len() - 6];
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [far.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    // the strip starts scrolling, and is not let finish
    h.step();
    h.step();
    let r = h.request("ui.resize", json!({"width": 1300, "height": 900}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let strip = widget(&h, "filmstrip");
    let cell = format!("film:{}", far.0);
    let shown = h.app.widgets.iter().find(|(w, _)| *w == cell).map(|(_, r)| *r);
    assert!(
        shown.is_some_and(|r| r.left() >= strip.left() - 0.5 && r.right() <= strip.right() + 0.5),
        "the selected photo came wholly into view: {shown:?} in {strip:?}"
    );
}

/// A narrower strip scrolled away from the active photo keeps its scroll offset.
#[test]
fn narrowing_a_strip_scrolled_away_from_the_active_photo_leaves_it_where_it_was() {
    let mut h = loupe_in([1600.0, 900.0]);
    let first = format!("film:{}", h.app.session.visible_cloned()[0].0);
    let strip0 = widget(&h, "filmstrip");
    let r = h.request("ui.move", json!({"x": strip0.center().x, "y": strip0.center().y}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        let r = h.request("ui.scroll", json!({"dy": -200.0}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    assert!(!h.app.widgets.iter().any(|(id, _)| *id == first), "the offscreen first cell has no widget");
    let was = h.app.film_scroll.expect("the strip's offset");
    let r = h.request("ui.resize", json!({"width": 1300, "height": 900}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let strip1 = widget(&h, "filmstrip");
    assert!(strip1.width() < strip0.width(), "the strip narrowed: {strip0:?} → {strip1:?}");
    let now = h.app.film_scroll.expect("the strip's offset");
    assert!((now - was).abs() < 0.5, "the strip stayed where it was: {was} → {now}");
}

/// A right button drag on the divider is no resize.
#[test]
fn a_right_button_drag_on_the_filmstrips_divider_resizes_nothing() {
    let mut h = loupe();
    let from = divider(&mut h).0.center();
    let button = |pressed, pos| egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE };
    h.app.synthetic.push(egui::Event::PointerMoved(from));
    h.app.synthetic.push(button(true, from));
    let to = from - egui::vec2(0.0, 100.0);
    for p in steps(from, to, 10) {
        h.app.synthetic.push(egui::Event::PointerMoved(p));
        h.step();
    }
    h.app.synthetic.push(button(false, to));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.film_height, FILM_HEIGHT.default);
}

/// A taller filmstrip's thumbnails are drawn bigger, so it asks for bigger pictures of them: they stay sharp
/// instead of the usual-size picture stretched.
#[test]
fn a_taller_filmstrip_asks_for_bigger_thumbnails() {
    // a tall window, so the strip can grow past what a usual-size thumbnail covers
    let mut h = loupe_in([1200.0, 1100.0]);
    let id = h.app.session.visible_cloned()[0];
    let long_edge = |h: &Headless| h.app.renderer.thumb(id).map(|t| t.size[0].max(t.size[1])).expect("a thumbnail");
    let before = long_edge(&h);
    drag_edge(&mut h, -300.0);
    assert!(h.app.ui.film_height > FILM_HEIGHT.default, "the strip grew");
    let after = long_edge(&h);
    assert!(after > before, "a bigger picture for the bigger thumbnail: {before} → {after} px");
}

/// A stored size out of range (an edited or old `ui.json`) is brought back into it.
#[test]
fn a_stored_filmstrip_size_is_kept_in_range() {
    let with = |v: f32| {
        let ui = crate::UiState { film_height: v, film_width: v, ..Default::default() }.sanitized();
        (ui.film_height, ui.film_width)
    };
    for v in [-1.0, 20.0, 200.0, 10_000.0, f32::INFINITY, f32::NAN] {
        let (height, width) = with(v);
        assert!((FILM_HEIGHT.min..=FILM_HEIGHT.max).contains(&height), "{v} → {height}");
        assert!((FILM_WIDTH.min..=FILM_WIDTH.max).contains(&width), "{v} → {width}");
    }
    assert_eq!(with(300.0), (300.0, 300.0), "a size in range is kept");
}

/// A `filmHeight` in `ui.json` that is not a number (hand-edited, or written by another build) gives the
/// usual height and costs none of the other saved settings.
#[test]
fn a_filmstrip_height_that_is_not_a_number_loses_no_other_setting() {
    for bad in [json!(null), json!("tall"), json!([200]), json!({"h": 200})] {
        let ui: crate::UiState = serde_json::from_value(json!({"filmHeight": bad, "thumbSize": 300.0})).unwrap_or_else(|e| panic!("{bad}: {e}"));
        assert_eq!((ui.film_height, ui.thumb_size), (FILM_HEIGHT.default, 300.0), "{bad}");
    }
    let ui: crate::UiState = serde_json::from_value(json!({"filmHeight": 200})).unwrap();
    assert_eq!(ui.film_height, 200.0);
    let ui: crate::UiState = serde_json::from_value(json!({})).unwrap();
    assert_eq!(ui.film_height, FILM_HEIGHT.default, "absent: the usual height");
}

fn key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// The divider works from the keyboard too (review of #4188): Tab reaches it, with the focus on it Up and Down make
/// the strip taller and shorter, and the arrows never move to another photo. A screen reader reads its place and can
/// step it, and Tab goes on past it.
#[test]
fn the_filmstrips_divider_resizes_it_from_the_keyboard() {
    let mut h = loupe();
    let photo = h.app.session.active();
    let (_, grip, spoken) = divider(&mut h);
    let act = |h: &mut Headless, action| {
        h.view.owed.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: grip,
            data: None,
        }));
        h.settle(SETTLE);
    };
    let height = |h: &Headless| widget(h, "filmstrip").height();
    act(&mut h, egui::accesskit::Action::Focus);
    let strip0 = height(&h);
    key(&mut h, "up", false);
    let strip1 = height(&h);
    assert!(strip1 > strip0 && h.app.ui.film_height > FILM_HEIGHT.default, "Up makes it taller: {strip0} → {strip1}");
    assert_ne!(divider(&mut h).2, spoken, "a screen reader hears the new place");
    key(&mut h, "up", true);
    let strip2 = height(&h);
    assert!(strip2 - strip1 > strip1 - strip0, "Shift+Up goes further: {strip0} → {strip1} → {strip2}");
    key(&mut h, "down", false);
    assert!(height(&h) < strip2, "Down makes it shorter");
    assert_eq!(h.app.session.active(), photo, "the arrows resized the strip and left the photo alone");
    for action in [egui::accesskit::Action::Increment, egui::accesskit::Action::Decrement] {
        let was = height(&h);
        act(&mut h, action);
        assert_ne!(height(&h), was, "{action:?} changed the height");
    }
    // no trap: Tab moves on, and the arrows no longer resize
    key(&mut h, "Tab", false);
    let was = height(&h);
    key(&mut h, "up", false);
    assert_eq!(height(&h), was, "Tab leaves the divider");
}

/// The stack badge in a photo's corner keeps its size on a taller filmstrip, as the other corner badges do: only
/// the marks row grows (review of #4188), so the count never outgrows its badge.
#[test]
fn a_taller_filmstrip_keeps_its_stack_badges_size() {
    let mut h = loupe();
    let ids = h.app.session.visible_cloned();
    let r = h.request("engine.execute", json!({"command": "stack.group", "params": {"ids": [ids[0].0, ids[1].0], "collapsed": false}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let badge = format!("film:stack:{}", ids[0].0);
    let (badge0, cell0) = (widget(&h, &badge), widget(&h, &format!("film:{}", ids[0].0)));
    drag_edge(&mut h, -150.0);
    let (badge1, cell1) = (widget(&h, &badge), widget(&h, &format!("film:{}", ids[0].0)));
    assert!(cell1.height() > cell0.height() * 1.5, "the strip grew: {cell0:?} → {cell1:?}");
    assert!((badge1.width() - badge0.width()).abs() < 0.5 && (badge1.height() - badge0.height()).abs() < 0.5, "{badge0:?} → {badge1:?}");
}

/// Press the primary button at `from`, move through `path` a frame at a time, and leave the button down.
fn press_and_move(h: &mut Headless, from: egui::Pos2, path: &[egui::Pos2]) {
    let m = egui::Modifiers::NONE;
    h.app.synthetic.push(egui::Event::PointerMoved(from));
    h.app.synthetic.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: m });
    h.step();
    for p in path {
        h.app.synthetic.push(egui::Event::PointerMoved(*p));
        h.step();
    }
}

fn release(h: &mut Headless, at: egui::Pos2) {
    let m = egui::Modifiers::NONE;
    h.app.synthetic.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: m });
    h.settle(SETTLE);
}

/// The points from `a` to `b` in `n` even steps, `b` included.
fn steps(a: egui::Pos2, b: egui::Pos2, n: u32) -> Vec<egui::Pos2> {
    (1..=n).map(|i| a + (b - a) * (i as f32 / n as f32)).collect()
}

/// The edge follows the pointer: dragged past the tallest (or the usual height) and back part of the way, the strip
/// stays at that limit while the pointer is still beyond it, as a panel's edge does, instead of turning at once.
#[test]
fn a_drag_past_the_filmstrips_limits_and_back_keeps_the_edge_with_the_pointer() {
    let mut h = loupe();
    let edge = divider(&mut h).0.center();
    let height = |h: &Headless| widget(h, "filmstrip").height();
    let usual = height(&h);
    // up past the tallest by more than the way back
    let room = h.app.canvas_rect.expect("the canvas").height();
    let beyond = edge - egui::vec2(0.0, room + 200.0);
    let mut path = steps(edge, beyond, 10);
    press_and_move(&mut h, edge, &path);
    let tallest = height(&h);
    assert!(tallest > usual + 50.0, "the view lets the strip grow: {usual} → {tallest}");
    let back = beyond + egui::vec2(0.0, 100.0);
    for p in steps(beyond, back, 5) {
        h.app.synthetic.push(egui::Event::PointerMoved(p));
        h.step();
    }
    let held = height(&h);
    release(&mut h, back);
    assert!((held - tallest).abs() < 0.5, "the pointer is still above the tallest, so the strip is too: {held}, tallest {tallest}");
    // down past the least by more than the way back
    let edge = divider(&mut h).0.center();
    let below = edge + egui::vec2(0.0, room + 400.0);
    path = steps(edge, below, 10);
    press_and_move(&mut h, edge, &path);
    let least = height(&h);
    let back = below - egui::vec2(0.0, 100.0);
    for p in steps(below, back, 5) {
        h.app.synthetic.push(egui::Event::PointerMoved(p));
        h.step();
    }
    let held = height(&h);
    release(&mut h, back);
    assert!((held - least).abs() < 0.5, "the pointer is still below the least, so the strip is too: {held}, least {least}");
}

/// A press held on the divider without moving changes nothing: a height a short window caps comes back in full once
/// the window has room for it again.
#[test]
fn holding_the_filmstrips_divider_still_keeps_the_height_a_short_window_caps() {
    let mut h = loupe_in([1200.0, 500.0]);
    let chosen = 420.0;
    let r = h.request("ui.set", json!({"filmHeight": chosen}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let drawn = widget(&h, "filmstrip").height();
    assert!(drawn + 40.0 < chosen, "the short window caps the strip: {drawn}");
    let edge = divider(&mut h).0.center();
    // two seconds held still: long past a click
    let still = vec![edge; 120];
    press_and_move(&mut h, edge, &still);
    release(&mut h, edge);
    assert_eq!(h.app.ui.film_height, chosen, "the chosen height is kept");
}
