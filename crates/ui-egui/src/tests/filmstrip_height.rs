//! The filmstrip's height (issue #4110): dragging its top edge makes it taller, with bigger thumbnails,
//! and the photo above gives up the room; a double-click on the edge gives the usual height back. A strip
//! that gets narrower keeps the active photo whole (issue #6870).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::{FILM_HEIGHT_MAX, FILM_HEIGHT_MIN};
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

fn drag_edge(h: &mut Headless, dy: f32) {
    let r = h.request("ui.dragWidget", json!({"id": "filmstripResize", "dx": 0.0, "dy": dy, "steps": 10}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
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
    assert_eq!(h.app.ui.film_height, FILM_HEIGHT_MIN, "the usual height to start with");
    // up by 100 points: the strip grows by that much, the photo's canvas shrinks by it, the cells grow
    drag_edge(&mut h, -100.0);
    let (strip1, cell1, canvas1) = (widget(&h, "filmstrip"), widget(&h, &cell), h.app.canvas_rect.expect("the canvas"));
    let raised = h.app.ui.film_height;
    assert!((raised - (FILM_HEIGHT_MIN + 100.0)).abs() < 1.0, "{raised}");
    assert!((strip1.height() - strip0.height() - 100.0).abs() < 1.0, "{strip0:?} → {strip1:?}");
    assert!((canvas0.height() - canvas1.height() - 100.0).abs() < 1.0, "{canvas0:?} → {canvas1:?}");
    assert!(cell1.width() > cell0.width() * 1.5 && cell1.height() > cell0.height() * 1.5, "bigger thumbnails: {cell0:?} → {cell1:?}");
    // and bigger rating stars on them, for the high-resolution screens of #4110
    let stars = |h: &Headless| widget(h, &format!("film:badge:stars:{first}"));
    let stars1 = stars(&h);
    assert!(stars1.height() > stars0.height() * 1.5 && stars1.width() > stars0.width() * 1.5, "bigger stars: {stars0:?} → {stars1:?}");
    // far up: it grows on to the tallest this view allows, and the photo keeps the larger share
    drag_edge(&mut h, -500.0);
    let top = h.app.ui.film_height;
    let full = canvas0.height() + FILM_HEIGHT_MIN;
    let tallest = crate::state::film_height(FILM_HEIGHT_MAX, full);
    assert!(top > raised && (top - tallest).abs() < 1.0, "{top} in a view {full} tall, whose tallest is {tallest}");
    assert!(h.app.canvas_rect.expect("the canvas").height() > widget(&h, "filmstrip").height(), "the photo keeps the larger share");
    drag_edge(&mut h, -100.0);
    assert_eq!(h.app.ui.film_height, top, "it stopped growing");
    // far down: never smaller than it always was
    drag_edge(&mut h, 600.0);
    assert_eq!(h.app.ui.film_height, FILM_HEIGHT_MIN);
    // a double-click on the edge gives the usual height back
    drag_edge(&mut h, -80.0);
    assert!(h.app.ui.film_height > FILM_HEIGHT_MIN);
    let r = h.request("ui.clickWidget", json!({"id": "filmstripResize", "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.film_height, FILM_HEIGHT_MIN);
    assert!((widget(&h, "filmstrip").height() - strip0.height()).abs() < 0.5);
}

/// The whole grip resizes: a drag from its lowest point, where the thumbnails begin underneath, moves the edge and
/// drags no photo.
#[test]
fn the_filmstrips_whole_top_edge_resizes_it() {
    let mut h = loupe();
    let selection = (h.app.session.selection.ids.clone(), h.app.session.selection.active);
    let r = h.request("ui.dragWidget", json!({"id": "filmstripResize", "fy": 0.9, "dx": 0.0, "dy": -100.0, "steps": 10}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.film_height > FILM_HEIGHT_MIN, "the strip grew: {}", h.app.ui.film_height);
    // a photo dragged from the cell underneath would have replaced the selection with itself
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
    let r = h.request("ui.clickWidget", json!({"id": "filmstripResize", "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(in_view(&h), "after a double click the active photo is still in the strip");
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

/// Only the primary button resizes the strip: a right or middle button drag on its top edge leaves the height alone.
#[test]
fn only_the_primary_button_drags_the_filmstrips_top_edge() {
    let mut h = loupe();
    let edge = widget(&h, "filmstripResize");
    for button in [egui::PointerButton::Secondary, egui::PointerButton::Middle] {
        let (a, b) = (edge.center(), edge.center() - egui::vec2(0.0, 100.0));
        let m = egui::Modifiers::NONE;
        h.app.synthetic.push(egui::Event::PointerMoved(a));
        h.app.synthetic.push(egui::Event::PointerButton { pos: a, button, pressed: true, modifiers: m });
        for i in 1..=10 {
            h.app.synthetic.push(egui::Event::PointerMoved(a + (b - a) * (i as f32 / 10.0)));
        }
        h.app.synthetic.push(egui::Event::PointerButton { pos: b, button, pressed: false, modifiers: m });
        h.settle(SETTLE);
        assert_eq!(h.app.ui.film_height, FILM_HEIGHT_MIN, "a {button:?} drag left the height alone");
    }
    drag_edge(&mut h, -100.0);
    assert!(h.app.ui.film_height > FILM_HEIGHT_MIN, "the primary button drags it");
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
    drag_edge(&mut h, -(FILM_HEIGHT_MAX - FILM_HEIGHT_MIN));
    assert!(h.app.ui.film_height > FILM_HEIGHT_MIN, "the strip grew");
    let after = long_edge(&h);
    assert!(after > before, "a bigger picture for the bigger thumbnail: {before} → {after} px");
}

/// A stored height out of range (an edited or old `ui.json`) is brought back into it, and a short window caps it.
#[test]
fn a_stored_filmstrip_height_is_kept_in_range() {
    let with = |v: f32| crate::UiState { film_height: v, ..Default::default() }.sanitized().film_height;
    for v in [-1.0, 20.0, 200.0, 10_000.0, f32::INFINITY] {
        assert!((FILM_HEIGHT_MIN..=FILM_HEIGHT_MAX).contains(&with(v)), "{v} → {}", with(v));
    }
    let inside = (FILM_HEIGHT_MIN + FILM_HEIGHT_MAX) / 2.0;
    assert_eq!(with(inside), inside, "a height in range is kept");
    assert_eq!(with(f32::NAN), FILM_HEIGHT_MIN, "not a number: the usual height");
    // a window caps it so the photo keeps the larger share, but never below the usual height, and a taller view
    // never lowers the cap
    let mut last = FILM_HEIGHT_MIN;
    for view in [200.0, 500.0, 800.0, 2000.0] {
        let h = crate::state::film_height(FILM_HEIGHT_MAX, view);
        assert!((FILM_HEIGHT_MIN..=FILM_HEIGHT_MAX).contains(&h), "{view}: {h}");
        assert!(view - h > h || h == FILM_HEIGHT_MIN, "{view}: {h} leaves the photo the larger share");
        assert!(h >= last, "{view}: {h} is below the cap of a shorter view, {last}");
        last = h;
    }
}

/// A `filmHeight` in `ui.json` that is not a number (hand-edited, or written by another build) gives the
/// usual height and costs none of the other saved settings.
#[test]
fn a_filmstrip_height_that_is_not_a_number_loses_no_other_setting() {
    for bad in [json!(null), json!("tall"), json!([200]), json!({"h": 200})] {
        let ui: crate::UiState = serde_json::from_value(json!({"filmHeight": bad, "thumbSize": 300.0})).unwrap_or_else(|e| panic!("{bad}: {e}"));
        assert_eq!((ui.film_height, ui.thumb_size), (FILM_HEIGHT_MIN, 300.0), "{bad}");
    }
    let ui: crate::UiState = serde_json::from_value(json!({"filmHeight": 200})).unwrap();
    assert_eq!(ui.film_height, 200.0);
    let ui: crate::UiState = serde_json::from_value(json!({})).unwrap();
    assert_eq!(ui.film_height, FILM_HEIGHT_MIN, "absent: the usual height");
}

fn key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// The filmstrip's top edge as a screen reader finds it: a splitter, and its value.
fn spoken_height(h: &Headless) -> Option<f64> {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    let update = tree.update();
    let node = update
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| node.role() == egui::accesskit::Role::Splitter && node.label().is_some_and(|name| name == "Filmstrip height"))
        .expect("the filmstrip's top edge is a splitter named Filmstrip height");
    node.numeric_value()
}

/// The top edge works from the keyboard too (review of #4188): with the focus on it, Up and Down make the strip
/// taller and shorter, End the tallest, Home the usual height, and the arrows never move to another photo. Tab reaches
/// it, a screen reader reads its height and can step it, and Tab goes on past it.
#[test]
fn the_filmstrips_top_edge_resizes_it_from_the_keyboard() {
    let mut h = loupe();
    h.view.ctx.enable_accesskit();
    h.settle(SETTLE);
    let photo = h.app.session.active();
    let grip = egui::Id::unique("filmstripResize");
    // the edge is a Tab stop: Shift+Tab from the first thumbnail reaches it
    let first = h.app.session.visible_cloned()[0];
    h.view.ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("film", first.0))));
    h.settle(SETTLE);
    key(&mut h, "Tab", true);
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(grip), "the top edge takes the focus");
    let strip0 = widget(&h, "filmstrip").height();
    key(&mut h, "up", false);
    let strip1 = widget(&h, "filmstrip").height();
    assert!(h.app.ui.film_height > FILM_HEIGHT_MIN && strip1 > strip0, "Up makes it taller: {strip0} → {strip1}");
    key(&mut h, "up", true);
    let strip2 = widget(&h, "filmstrip").height();
    assert!(strip2 - strip1 > strip1 - strip0, "Shift+Up goes further: {strip0} → {strip1} → {strip2}");
    assert_eq!(h.app.session.active(), photo, "the arrows resized the strip and left the photo alone");
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(grip), "the arrows kept the focus on the edge");
    let spoken = spoken_height(&h).expect("the splitter has a value");
    assert!((spoken - f64::from(h.app.ui.film_height)).abs() < 1.0, "a screen reader hears the height: {spoken}");
    key(&mut h, "down", false);
    assert!(widget(&h, "filmstrip").height() < strip2, "Down makes it shorter");
    // End: as tall as it goes; another Up changes nothing
    key(&mut h, "End", false);
    let tallest = h.app.ui.film_height;
    assert!(tallest > strip2);
    key(&mut h, "up", false);
    assert_eq!(h.app.ui.film_height, tallest, "End is the tallest");
    // Home: the usual height, as a double click on the edge
    key(&mut h, "Home", false);
    assert_eq!(h.app.ui.film_height, FILM_HEIGHT_MIN);
    assert!((widget(&h, "filmstrip").height() - strip0).abs() < 0.5);
    assert_eq!(h.app.session.active(), photo);
    // chords with Alt, and Shift with Home or End, are other shortcuts': the edge leaves them alone
    key(&mut h, "up", false);
    let raised = h.app.ui.film_height;
    assert!(raised > FILM_HEIGHT_MIN);
    for (name, mods) in [("up", json!({"alt": true})), ("down", json!({"alt": true, "shift": true})), ("End", json!({"shift": true}))] {
        let mut req = json!({"key": name});
        req.as_object_mut().unwrap().extend(mods.as_object().unwrap().clone());
        let r = h.request("ui.key", req, T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(h.app.ui.film_height, raised, "{name} {mods} left the height alone");
        assert_eq!(h.app.session.active(), photo, "{name} {mods} left the photo alone");
        assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(grip), "{name} {mods} left the focus on the edge");
    }
    // a screen reader's increment and decrement actions step it too
    for (action, taller) in [(egui::accesskit::Action::Increment, true), (egui::accesskit::Action::Decrement, false)] {
        let was = h.app.ui.film_height;
        h.view.owed.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: grip.accesskit_id(),
            data: None,
        }));
        h.settle(SETTLE);
        assert_eq!(h.app.ui.film_height > was, taller, "{action:?}: {was} → {}", h.app.ui.film_height);
        assert_ne!(h.app.ui.film_height, was, "{action:?} changed the height");
    }
    // no trap: Tab moves on
    key(&mut h, "Tab", false);
    assert_ne!(h.view.ctx.memory(|m| m.focused()), Some(grip), "Tab leaves the edge");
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
    let edge = widget(&h, "filmstripResize").center();
    let view = h.app.canvas_rect.expect("the canvas").height() + widget(&h, "filmstrip").height();
    let tallest = crate::state::film_height(FILM_HEIGHT_MAX, view);
    let room = tallest - FILM_HEIGHT_MIN;
    assert!(room > 50.0, "the view lets the strip grow: {room}");
    // up past the tallest by more than the way back
    let beyond = edge - egui::vec2(0.0, room + 200.0);
    let back = beyond + egui::vec2(0.0, 100.0);
    let mut path = steps(edge, beyond, 10);
    path.extend(steps(beyond, back, 5));
    press_and_move(&mut h, edge, &path);
    let held = h.app.ui.film_height;
    release(&mut h, back);
    assert!(held >= tallest - 0.5, "the pointer is still above the tallest, so the strip is too: {held}, tallest {tallest}");
    // down past the usual height by more than the way back
    let edge = widget(&h, "filmstripResize").center();
    let below = edge + egui::vec2(0.0, room + 200.0);
    let back = below - egui::vec2(0.0, 100.0);
    let mut path = steps(edge, below, 10);
    path.extend(steps(below, back, 5));
    press_and_move(&mut h, edge, &path);
    let held = h.app.ui.film_height;
    release(&mut h, back);
    assert!(held <= FILM_HEIGHT_MIN + 0.5, "the pointer is still below the usual height, so the strip is too: {held}");
}

/// A press held on the edge without moving changes nothing: a height a short window caps comes back in full once
/// the window has room for it again.
#[test]
fn holding_the_filmstrips_edge_still_keeps_the_height_a_short_window_caps() {
    let mut h = loupe_in([1200.0, 500.0]);
    let chosen = FILM_HEIGHT_MAX;
    h.app.ui.film_height = chosen;
    h.settle(SETTLE);
    let drawn = widget(&h, "filmstrip").height();
    assert!(drawn + 1.0 < chosen, "the short window caps the strip: {drawn}");
    let edge = widget(&h, "filmstripResize").center();
    // two seconds held still: long past a click
    let still = vec![edge; 120];
    press_and_move(&mut h, edge, &still);
    release(&mut h, edge);
    assert_eq!(h.app.ui.film_height, chosen, "the chosen height is kept");
}
