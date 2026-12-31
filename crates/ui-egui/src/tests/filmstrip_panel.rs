//! The filmstrip as a dock panel (issue #2342): it goes to any side of the photo, floats, shares a
//! tab group and closes like the other panels, runs down beside the photo and across below it, and
//! the views without a filmstrip leave its place alone.

use std::time::Duration;

use craft::behavior::dock::{Action, SplitSize};
use egui::Rect;
use serde_json::{Value, json};

use super::docking_acceptance::access_rect;
use super::filmstrip_height::{divider, dividers, drag};
use super::map_filmstrip::rect;
use crate::docking::Panel;
use crate::headless::Headless;
use crate::state::{FILM_WIDTH, MIN_PHOTO_WIDTH};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn with(ui: Value, window: [f32; 2]) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, window, 1.0);
    set(&mut h, ui);
    let first = h.app.session.visible_cloned()[0].0;
    h.app.run("library.select", json!({"ids": [first]})).unwrap();
    h.settle(SETTLE);
    h
}

fn loupe() -> Headless {
    with(json!({"view": "detail", "right": "edit", "leftPanel": true}), [1500.0, 1000.0])
}

fn set(h: &mut Headless, ui: Value) {
    let r = h.request("ui.set", ui, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// The reply to a `ui.set` that arrives together with what ran before it, with no frame drawn in between.
fn set_before_the_next_frame(h: &mut Headless, ui: Value) -> Value {
    let (request, _reply) = crate::control::ControlRequest::new("ui.set", ui);
    let ctx = h.view.ctx.clone();
    match crate::control::handle(&mut h.app, &ctx, &request) {
        crate::control::Outcome::Done(reply) => reply,
        _ => panic!("ui.set answers at once"),
    }
}

fn run(h: &mut Headless, command: &str, params: Value) {
    h.app.run(command, params.clone()).unwrap_or_else(|e| panic!("{command} {params}: {e}"));
    h.settle(SETTLE);
}

fn resize(h: &mut Headless, width: f32) {
    resize_to(h, width, 1000.0);
}

fn resize_to(h: &mut Headless, width: f32, height: f32) {
    let r = h.request("ui.resize", json!({"width": width, "height": height}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn dock(h: &mut Headless, zone: &str) {
    run(h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "canvas", "zone": zone}));
}

fn widget(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn strip(h: &Headless) -> Rect {
    widget(h, "filmstrip").expect("the filmstrip is drawn")
}

fn photo(h: &Headless) -> Rect {
    h.app.canvas_rect.expect("the photo's area")
}

/// Whether the photos follow one another downwards in the strip, rather than across.
fn runs_down(h: &mut Headless) -> bool {
    let ids = h.app.session.visible_cloned();
    let cells = [0, 1].map(|i| widget(h, &format!("film:{}", ids[i].0)).unwrap_or_else(|| panic!("cell {i} in {:?}", strip(h))));
    let (down, across) = (cells[1].top() - cells[0].bottom(), cells[1].left() - cells[0].right());
    assert!((down.abs() < 1.0) != (across.abs() < 1.0), "{cells:?}");
    down.abs() < 1.0
}

fn active_in_view(h: &Headless) -> bool {
    let id = h.app.session.active().expect("an active photo");
    widget(h, &format!("film:{}", id.0)).is_some_and(|cell| strip(h).expand(1.0).contains_rect(cell))
}

fn key(h: &mut Headless, name: &str) {
    let r = h.request("ui.key", json!({"key": name}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

#[test]
fn the_strip_docks_on_every_side_of_the_photo_and_runs_along_it() {
    let mut h = loupe();
    let ids = h.app.session.visible_cloned();
    for zone in ["left", "right", "top", "bottom"] {
        dock(&mut h, zone);
        let (strip, photo) = (strip(&h), photo(&h));
        match zone {
            "left" => assert!(strip.right() <= photo.left(), "{zone}: {strip:?} {photo:?}"),
            "right" => assert!(strip.left() >= photo.right(), "{zone}: {strip:?} {photo:?}"),
            "top" => assert!(strip.bottom() <= photo.top(), "{zone}: {strip:?} {photo:?}"),
            _ => assert!(strip.top() >= photo.bottom(), "{zone}: {strip:?} {photo:?}"),
        }
        let upright = matches!(zone, "left" | "right");
        assert_eq!(strip.height() > strip.width(), upright, "{zone}: {strip:?}");
        assert_eq!(runs_down(&mut h), upright, "{zone}: the photos follow one another along it");
        let cell = widget(&h, &format!("film:{}", ids[0].0)).unwrap();
        assert!(cell.width().min(cell.height()) > 60.0, "{zone}: big enough to see: {cell:?}");
        assert!(active_in_view(&h), "{zone}");
    }
}

/// With a place of its own at the photo, the side decides which way the strip runs, however big it is dragged; one that
/// floats or shares a frame has no side and runs along its longer side (wanikhawar on #6560).
#[test]
fn the_side_of_the_photo_decides_which_way_the_strip_runs() {
    let alone = json!({"view": "detail", "right": "none", "leftPanel": false});
    // below and above the photo, higher than the window is wide
    let mut h = with(alone.clone(), [500.0, 1500.0]);
    for zone in ["bottom", "top"] {
        dock(&mut h, zone);
        set(&mut h, json!({"filmHeight": 700.0}));
        assert!(strip(&h).height() > strip(&h).width() && !runs_down(&mut h), "{zone}: {:?}", strip(&h));
        assert!(active_in_view(&h), "{zone}: the active photo is shown whole");
    }
    // beside it, wider than the window is high
    let mut h = with(alone, [1600.0, 600.0]);
    for zone in ["left", "right"] {
        dock(&mut h, zone);
        set(&mut h, json!({"filmWidth": 640.0}));
        assert!(strip(&h).width() > strip(&h).height() && runs_down(&mut h), "{zone}: {:?}", strip(&h));
        assert!(active_in_view(&h), "{zone}: the active photo is shown whole");
    }
    // floating, and as a tab of the panel above the photo: the longer side
    let mut h = loupe();
    for (rect, down) in [([300.0, 200.0, 600.0, 200.0], false), ([300.0, 200.0, 200.0, 600.0], true)] {
        run(&mut h, "ui.dock", json!({"operation": "float", "panel": "filmstrip", "rect": rect}));
        assert_eq!(runs_down(&mut h), down, "floating: {:?}", strip(&h));
    }
    for (zone, down) in [("top", false), ("right", true)] {
        run(&mut h, "ui.dock", json!({"operation": "move", "panel": "tools", "target": "canvas", "zone": zone}));
        run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "tools", "zone": "center"}));
        assert_eq!(runs_down(&mut h), down, "tab {zone}: {:?}", strip(&h));
    }
}

#[test]
fn arrow_keys_step_photos_and_the_strip_follows_whichever_way_it_runs() {
    let mut h = loupe();
    let ids = h.app.session.visible_cloned();
    for zone in ["left", "bottom"] {
        dock(&mut h, zone);
        for (next, back) in [("right", "left"), ("down", "up")] {
            run(&mut h, "library.select", json!({"ids": [ids[0].0]}));
            for i in 1..=12 {
                key(&mut h, next);
                assert_eq!(h.app.session.active(), Some(ids[i]), "{zone}: {next}");
                assert!(active_in_view(&h), "{zone}: {next}, photo {i}");
            }
            key(&mut h, back);
            assert_eq!(h.app.session.active(), Some(ids[11]), "{zone}: {back}");
        }
    }
}

#[test]
fn the_wheel_scrolls_the_strip_either_way_and_a_click_selects() {
    let mut h = loupe();
    for zone in ["right", "top"] {
        dock(&mut h, zone);
        let at = strip(&h).center();
        let before = h.app.film_scroll.expect("drawn");
        scroll(&mut h, 200.0);
        assert!(h.app.film_scroll.expect("drawn") > before, "{zone}: scrolled on");
        let ids = h.app.session.visible_cloned();
        let under = ids.iter().copied().find(|id| widget(&h, &format!("film:{}", id.0)).is_some_and(|r| r.contains(at))).expect("a photo there");
        let r = h.request("ui.clickWidget", json!({"id": format!("film:{}", under.0)}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(h.app.session.active(), Some(under), "{zone}");
        run(&mut h, "library.select", json!({"ids": [ids[0].0]}));
    }
}

/// The height it has below the photo and the width it has beside it are two values, and each comes back with the side.
#[test]
fn the_strip_remembers_its_height_and_its_width() {
    let mut h = loupe();
    set(&mut h, json!({"filmHeight": 230.0}));
    let low = strip(&h);
    dock(&mut h, "left");
    let usual = strip(&h);
    assert!(usual.width() < usual.height());
    set(&mut h, json!({"filmWidth": 260.0}));
    let wide = strip(&h);
    assert!(wide.width() > usual.width() + 50.0, "{usual:?} → {wide:?}");
    assert_eq!(h.app.ui.film_height, 230.0, "the height is kept");
    dock(&mut h, "bottom");
    assert!((strip(&h).height() - low.height()).abs() < 1.0, "{low:?} → {:?}", strip(&h));
    dock(&mut h, "right");
    assert!((strip(&h).width() - wide.width()).abs() < 1.0, "{wide:?} → {:?}", strip(&h));
    // in a column of its own beside the Library too, not at the Library's width
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library", "zone": "right"}));
    assert!((strip(&h).width() - wide.width()).abs() < 3.0, "{wide:?} → {:?}", strip(&h));
    assert_eq!((h.app.ui.film_height, h.app.ui.film_width), (230.0, 260.0));
    // Reset Panel Layout forgets both
    run(&mut h, "ui.dock.reset", json!({}));
    assert!(strip(&h).height() < low.height(), "{low:?} → {:?}", strip(&h));
    dock(&mut h, "left");
    assert!((strip(&h).width() - usual.width()).abs() < 1.0, "{usual:?} → {:?}", strip(&h));
}

/// A strip made high in a big window leaves a small one's photo most of the room, and is as high as before once the
/// window is big again.
#[test]
fn a_high_strip_leaves_a_short_window_its_photo() {
    for (zone, scope) in [("bottom", false), ("top", false), ("bottom", true), ("top", true)] {
        let mut h = loupe();
        dock(&mut h, zone);
        if scope {
            // it takes its own height, so the photo and the strip share what is left
            run(&mut h, "view.scopePlace", json!({"scope": "waveform", "place": "below"}));
        }
        set(&mut h, json!({"filmHeight": 290.0}));
        let high = strip(&h);
        resize_to(&mut h, 1500.0, 650.0);
        assert!(photo(&h).height() > strip(&h).height(), "{zone} {scope}: {:?} {:?}", photo(&h), strip(&h));
        resize_to(&mut h, 1500.0, 1000.0);
        assert!((strip(&h).height() - high.height()).abs() < 1.0, "{zone} {scope}: {high:?} → {:?}", strip(&h));
    }
}

/// A size set while the strip is closed is the one it opens with, whichever way it is opened.
#[test]
fn a_size_set_while_the_strip_is_closed_is_kept() {
    let mut h = loupe();
    for (open, height) in [("view.filmstrip", 250.0), ("ui.dock", 180.0)] {
        run(&mut h, "ui.dock", json!({"operation": "close", "panel": "filmstrip"}));
        set(&mut h, json!({"filmHeight": height}));
        let params = if open == "ui.dock" { json!({"operation": "open", "panel": "filmstrip"}) } else { json!({}) };
        run(&mut h, open, params);
        assert_eq!(h.app.ui.film_height, height, "{open}");
        assert!((strip(&h).height() - height).abs() < 45.0, "{open}: drawn at it, less its header: {:?}", strip(&h));
    }
}

/// A floating strip the grid leaves out covers nothing there: photos still drop on what lies under its place.
#[test]
fn a_floating_strip_the_grid_hides_covers_nothing() {
    let mut h = loupe();
    run(&mut h, "ui.dock", json!({"operation": "float", "panel": "filmstrip", "rect": [40, 300, 500, 200]}));
    let at = egui::pos2(100.0, 400.0);
    assert!(crate::docking::floating_window_at(&h.view.ctx, at), "it covers the Library");
    set(&mut h, json!({"view": "photoGrid"}));
    assert!(!crate::docking::floating_window_at(&h.view.ctx, at));
    set(&mut h, json!({"view": "detail"}));
    assert!(crate::docking::floating_window_at(&h.view.ctx, at), "and again in Detail");
}

/// A bigger strip shows the active photo whole, also the first one at its start.
#[test]
fn a_bigger_strip_does_not_cut_off_the_active_photo() {
    let mut h = loupe();
    for (zone, size) in [("bottom", json!({"filmHeight": 300.0})), ("left", json!({"filmWidth": 280.0}))] {
        dock(&mut h, zone);
        assert!(active_in_view(&h), "{zone}");
        set(&mut h, size);
        assert!(active_in_view(&h), "{zone}, bigger");
    }
}

/// Its width beside the photo resizes by the divider, and the thumbnails grow with it.
#[test]
fn dragging_the_divider_beside_an_upright_strip_makes_its_thumbnails_bigger() {
    let mut h = loupe();
    dock(&mut h, "left");
    let first = format!("film:{}", h.app.session.visible_cloned()[0].0);
    let (strip0, cell0, photo0) = (strip(&h), widget(&h, &first).unwrap(), photo(&h));
    let width0 = h.app.ui.film_width;
    let from = egui::pos2((strip0.right() + photo0.left()) / 2.0, photo0.center().y);
    drag(&mut h, from, egui::vec2(90.0, 0.0));
    let (strip1, cell1) = (strip(&h), widget(&h, &first).unwrap());
    assert!((strip1.width() - strip0.width() - 90.0).abs() < 4.0, "{strip0:?} → {strip1:?}");
    assert!(cell1.width() > cell0.width() * 1.3 && cell1.height() > cell0.height() * 1.3, "{cell0:?} → {cell1:?}");
    assert!(photo(&h).width() < photo0.width(), "the photo gives up the room");
    assert!((h.app.ui.film_width - width0 - 90.0).abs() < 4.0, "remembered: {width0} → {}", h.app.ui.film_width);
}

#[test]
fn the_strip_floats_shares_a_tab_group_and_closes_and_comes_back_after_a_restart() {
    let mut h = loupe();
    run(&mut h, "ui.dock", json!({"operation": "float", "panel": "filmstrip", "rect": [500, 300, 500, 200]}));
    assert!(h.app.widgets.iter().any(|(id, _)| id == "filmstrip"), "drawn in its own window");
    assert!(h.app.ui.docking.as_ref().unwrap().layout().floating.len() == 1);
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library", "zone": "center"}));
    assert!(widget(&h, "filmstrip").is_some(), "the tab just dropped shows");
    run(&mut h, "ui.dock", json!({"operation": "activate", "panel": "library"}));
    assert!(widget(&h, "filmstrip").is_none() && h.app.ui.filmstrip, "behind the Library tab, still open");
    // `/` brings a strip behind a tab to the front, and hides one on show
    run(&mut h, "view.filmstrip", json!({}));
    assert!(widget(&h, "filmstrip").is_some());
    run(&mut h, "view.filmstrip", json!({}));
    assert!(widget(&h, "filmstrip").is_none() && !h.app.ui.filmstrip, "closed");
    run(&mut h, "view.filmstrip", json!({}));
    dock(&mut h, "right");
    // the settings as saved, read by another run
    let saved: crate::UiState = serde_json::from_value(serde_json::to_value(&h.app.ui).unwrap()).unwrap();
    let place = strip(&h);
    let mut again = loupe();
    again.app.ui = saved;
    again.settle(SETTLE);
    assert!((strip(&again).left() - place.left()).abs() < 1.0 && (strip(&again).width() - place.width()).abs() < 1.0, "{place:?}");
}

/// Settings from before the filmstrip was a panel: the arrangement stays, the strip lands under the photo at the height
/// it had, and one that was hidden stays hidden.
#[test]
fn an_arrangement_saved_without_the_panel_gets_the_strip_under_the_photo() {
    for (shown, locked) in [(true, false), (true, true), (false, false)] {
        let mut h = loupe();
        run(&mut h, "ui.dock", json!({"operation": "move", "panel": "tools", "target": "library", "zone": "bottom"}));
        // the strip out of the layout and out of the closed panels' places
        run(&mut h, "ui.dock", json!({"operation": "close", "panel": "filmstrip"}));
        let mut old = h.app.ui.clone();
        let mut wire = serde_json::to_value(old.docking.as_ref().unwrap()).unwrap();
        wire["hidden"].as_array_mut().unwrap().retain(|place| place[0] != "filmstrip");
        assert!(!wire.to_string().contains("filmstrip"), "{wire}");
        wire["locked"] = json!(locked);
        old.docking = Some(serde_json::from_value(wire).unwrap());
        old.filmstrip = shown;
        old.film_height = 210.0;
        h.app.ui = old;
        h.settle(SETTLE);
        let layout = h.app.ui.docking.as_ref().unwrap();
        assert_eq!(h.app.ui.filmstrip, shown);
        assert_eq!(layout.locked, locked, "the lock stays");
        assert!(layout.layout().contains(&Panel::Library) && layout.layout().contains(&Panel::Tools), "the panels stay");
        assert_eq!(layout.layout().contains(&Panel::Filmstrip), shown);
        assert_eq!(widget(&h, "filmstrip").is_some(), shown);
        assert_eq!(h.app.ui.film_height, 210.0, "the height it had");
        if shown {
            assert!(strip(&h).top() > photo(&h).bottom());
        }
    }
}

#[test]
fn the_grids_and_people_hide_the_strip_and_leave_its_place_alone() {
    let mut h = loupe();
    for zone in ["left", "bottom"] {
        dock(&mut h, zone);
        let (place, layout) = (strip(&h), h.app.ui.docking.clone());
        for view in ["photoGrid", "squareGrid", "people"] {
            set(&mut h, json!({"view": view}));
            assert!(widget(&h, "filmstrip").is_none(), "{view}: no strip");
            assert!(h.app.ui.filmstrip, "{view}: it stays switched on");
            assert_eq!(h.app.ui.docking, layout, "{view}: the arrangement is untouched");
        }
        for view in ["map", "detail"] {
            set(&mut h, json!({"view": view}));
            assert_eq!(strip(&h), place, "{zone}, {view}: back where it was");
        }
    }
}

/// The side panels still resize while the grid hides the strip: the resize must reach the right frame of the saved
/// arrangement, not one the hidden strip shifted.
#[test]
fn a_panel_beside_the_photo_resizes_in_the_grid_with_the_strip_hidden() {
    let mut h = loupe();
    // Tools in a frame of its own under the photo and the strip beside both: hiding the strip shortens the path
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "tools", "target": "canvas", "zone": "bottom"}));
    dock(&mut h, "left");
    set(&mut h, json!({"view": "photoGrid"}));
    let tools = |h: &Headless| widget(h, "panel:right_panel").expect("Tools is drawn");
    let was = tools(&h);
    let film = (h.app.ui.film_height, h.app.ui.film_width);
    let from = dividers(&mut h)
        .into_iter()
        .map(|(rect, ..)| rect.center())
        .filter(|p| p.y < was.top() && was.x_range().contains(p.x))
        .max_by(|a, b| a.y.total_cmp(&b.y))
        .expect("the divider above Tools");
    drag(&mut h, from, egui::vec2(0.0, -80.0));
    assert!((tools(&h).height() - was.height() - 80.0).abs() < 4.0, "{was:?} → {:?}", tools(&h));
    assert_eq!((h.app.ui.film_height, h.app.ui.film_width), film, "the hidden strip keeps its size");
}

/// Compare, Survey, Reference and the map show the strip in its place, and use the room when it is closed.
#[test]
fn every_photo_view_shares_the_room_with_the_strip() {
    let mut h = loupe();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|id| id.0).collect();
    run(&mut h, "library.select", json!({"ids": ids}));
    dock(&mut h, "right");
    for view in ["compare", "survey", "reference", "map"] {
        set(&mut h, json!({"view": view}));
        let area = |h: &mut Headless| match view {
            "map" => widget(h, "map:canvas").expect("the map"),
            _ => photo(h),
        };
        let beside = area(&mut h);
        assert!(strip(&h).left() >= beside.right() - 0.5, "{view}: {beside:?} {:?}", strip(&h));
        run(&mut h, "view.filmstrip", json!({}));
        assert!(widget(&h, "filmstrip").is_none(), "{view}");
        assert!(area(&mut h).width() > beside.width() + 100.0, "{view}: takes the room back");
        run(&mut h, "view.filmstrip", json!({}));
        assert_eq!(area(&mut h), beside, "{view}: and gives it up again");
    }
}

#[test]
fn a_narrow_window_keeps_the_photo_usable_and_the_strip_reachable() {
    let mut h = loupe();
    for zone in ["left", "right", "bottom"] {
        dock(&mut h, zone);
        for width in [1200.0, 1050.0, 950.0, 860.0] {
            resize(&mut h, width);
            let (photo, strip) = (photo(&h), strip(&h));
            assert!(photo.width() >= MIN_PHOTO_WIDTH - 1.0, "{zone}, {width}: the photo keeps its width: {photo:?}");
            assert!(strip.width() >= FILM_WIDTH.min - 1.0, "{zone}, {width}: {strip:?}");
            for other in [photo, widget(&h, "panel:left_panel").unwrap(), widget(&h, "panel:right_panel").unwrap()] {
                let shared = other.intersect(strip);
                assert!(shared.width() < 1.0 || shared.height() < 1.0, "{zone}, {width}: the strip {strip:?} is over {other:?}");
            }
        }
    }
}

/// A strip beside the photo goes under it while the window is too narrow, where its height can be dragged, and back
/// when there is room again.
#[test]
fn a_strip_a_narrow_window_moved_under_the_photo_resizes_there_and_goes_back() {
    let mut h = loupe();
    dock(&mut h, "left");
    let beside = strip(&h);
    resize(&mut h, 900.0);
    let below = strip(&h);
    assert!(below.top() >= photo(&h).bottom(), "{below:?}");
    let columns = |h: &Headless| (widget(h, "panel:left_panel").unwrap(), widget(h, "panel:right_panel").unwrap());
    let around = columns(&h);
    let edge = dividers(&mut h).into_iter().map(|(rect, ..)| rect).find(|rect| rect.width() > rect.height()).expect("a divider above the strip");
    drag(&mut h, edge.center(), egui::vec2(0.0, -60.0));
    h.settle(SETTLE);
    assert!(strip(&h).height() > below.height() + 40.0, "{below:?} → {:?}", strip(&h));
    assert_eq!(columns(&h), around, "the panels beside it stay");
    resize(&mut h, 1500.0);
    let back = strip(&h);
    assert!((back.left() - beside.left()).abs() < 1.0 && (back.width() - beside.width()).abs() < 1.0, "{beside:?} → {back:?}");
}

/// `/` and the button bring a strip forward that a narrow window shows as a tab behind another panel; they close it only
/// when it is on show (wanikhawar on #6560).
#[test]
fn the_filmstrip_toggle_brings_a_strip_behind_a_tab_forward() {
    // in a column of its own between that panel and the photo
    for (target, side) in [("library", "right"), ("tools", "left")] {
        let mut h = loupe();
        run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": target, "zone": side}));
        run(&mut h, "ui.dock", json!({"operation": "activate", "panel": target}));
        resize(&mut h, 860.0);
        let on_show = |h: &Headless| widget(h, "filmstrip").is_some();
        assert!(!on_show(&h), "{target}: a tab behind it");
        key(&mut h, "/");
        assert!(h.app.ui.filmstrip && on_show(&h), "{target}: brought forward");
        key(&mut h, "/");
        assert!(!h.app.ui.filmstrip && !on_show(&h), "{target}: closed from the front");
        key(&mut h, "/");
        assert!(h.app.ui.filmstrip && on_show(&h), "{target}: opened in front");
        if target == "library" {
            // the panel it hides now comes forward the same way
            run(&mut h, "view.leftPanel", json!({}));
            assert!(h.app.ui.left_panel && !on_show(&h), "Library is brought forward");
            run(&mut h, "view.leftPanel", json!({}));
            assert!(!h.app.ui.left_panel && on_show(&h), "Library is closed from the front");
        }
        resize(&mut h, 1500.0);
        // in a view without a strip the toggle still turns it off and on for the others
        for on in [false, true] {
            set(&mut h, json!({"view": "photoGrid"}));
            key(&mut h, "/");
            set(&mut h, json!({"view": "detail"}));
            assert_eq!((h.app.ui.filmstrip, on_show(&h)), (on, on), "{target}");
        }
    }
}

/// Keys that belong to a panel go by the drawn layout too: behind the strip in a narrow window Masking leaves H to Remove,
/// and the Library's folder keys do nothing unseen.
#[test]
fn a_panel_hidden_behind_the_strip_leaves_its_keys_alone() {
    let hide_behind_strip = |target: &str, side: &str| {
        let mut h = loupe();
        run(&mut h, "panel.masking", json!({}));
        run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": target, "zone": side}));
        resize(&mut h, 860.0);
        run(&mut h, "ui.dock", json!({"operation": "activate", "panel": "filmstrip"}));
        assert!(widget(&h, "filmstrip").is_some());
        h
    };
    let mut h = hide_behind_strip("tools", "left");
    assert!(widget(&h, "panel:right_panel").is_none(), "Tools is behind the strip");
    let pins = h.app.ui.mask_pins;
    key(&mut h, "H");
    assert_eq!((h.app.ui.right, h.app.ui.mask_pins), (crate::state::RightPanel::Remove, pins));
    assert!(widget(&h, "panel:right_panel").is_some(), "Remove comes forward");

    let mut h = hide_behind_strip("library", "right");
    assert!(!crate::panels::left::library_visible(&h.app));
    run(&mut h, "view.leftPanel", json!({}));
    assert!(crate::panels::left::library_visible(&h.app));
}

/// In a column collapsed to icons there is nothing to bring forward: the toggles close the panel and open it again, and
/// the column stays as the user left it.
#[test]
fn the_toggles_work_on_a_panel_in_a_column_of_icons() {
    let mut h = loupe();
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library", "zone": "right"}));
    run(&mut h, "ui.dock", json!({"operation": "open", "panel": "presets"}));
    for (panel, command) in [(Panel::Library, "view.leftPanel"), (Panel::Filmstrip, "view.filmstrip"), (Panel::Presets, "panel.presets")] {
        run(&mut h, "ui.dock", json!({"action": craft::behavior::dock::Action::set_iconic(panel, true)}));
        for open in [false, true] {
            run(&mut h, command, json!({}));
            let layout = h.app.ui.docking.as_ref().unwrap().layout();
            assert_eq!((layout.contains(&panel), layout.opens_in_flyout(&panel)), (open, open), "{command}");
        }
    }
}

/// In a view without the filmstrip its toggle says whether the photo view shows it again, wherever its tab is there.
#[test]
fn a_view_without_the_strip_only_switches_it_on_and_off() {
    let places: [(&str, fn(&mut Headless)); 6] = [
        ("under the photo", |_| ()),
        ("the front tab", |h| run(h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library"}))),
        ("behind Library", |h| {
            run(h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library"}));
            run(h, "ui.dock", json!({"operation": "activate", "panel": "library"}));
        }),
        ("behind Tools", |h| {
            run(h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "tools"}));
            run(h, "ui.dock", json!({"operation": "activate", "panel": "tools"}));
        }),
        ("minimized", |h| {
            run(h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library", "zone": "right"}));
            run(h, "ui.dock", json!({"action": craft::behavior::dock::Action::set_minimized(Panel::Filmstrip, true)}));
        }),
        ("in a column of icons", |h| {
            run(h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library", "zone": "right"}));
            run(h, "ui.dock", json!({"action": craft::behavior::dock::Action::set_iconic(Panel::Filmstrip, true)}));
        }),
    ];
    for (place, put) in places {
        for view in ["view.photoGrid", "view.squareGrid", "view.people"] {
            let mut h = loupe();
            put(&mut h);
            run(&mut h, view, json!({}));
            for open in [false, true, false] {
                run(&mut h, "view.filmstrip", json!({}));
                assert_eq!((h.app.ui.filmstrip, layout(&h).contains(&Panel::Filmstrip)), (open, open), "{place}, {view}");
            }
            run(&mut h, "view.detail", json!({}));
            assert!(widget(&h, "filmstrip").is_none(), "{place}, {view}: hidden in the photo view too");
        }
    }
}

/// Where the tab of the Presets panel is drawn.
fn presets_tab(h: &mut Headless) -> Rect {
    h.view.ctx.enable_accesskit();
    (0..3).for_each(|_| h.step());
    access_rect(h, egui::accesskit::Role::Tab, "Presets")
}

/// A window too narrow for the strip saved left of the photo, which it shows under it, and a floating Presets panel.
fn narrow_with_floating_presets() -> Headless {
    let mut h = loupe();
    dock(&mut h, "left");
    run(&mut h, "ui.dock", json!({"operation": "open", "panel": "presets"}));
    run(&mut h, "ui.dock", json!({"operation": "float", "panel": "presets", "rect": [330.0, 80.0, 260.0, 300.0]}));
    resize(&mut h, 900.0);
    assert!(strip(&h).top() >= photo(&h).bottom(), "the strip is under the photo: {:?}", strip(&h));
    h
}

fn drop_presets(h: &mut Headless, to: egui::Pos2) {
    let from = presets_tab(h).center();
    drag(h, from, to - from);
}

/// A panel dropped on the strip a narrow window moved under the photo lands at the strip the user sees, and the strip
/// stays there in a wide window too.
#[test]
fn a_panel_dropped_on_a_strip_moved_under_the_photo_lands_where_it_is_shown() {
    for side in ["top", "bottom", "left", "right", "center"] {
        let mut h = narrow_with_floating_presets();
        let shown = strip(&h);
        // clear of the outermost edges, which dock at the side of the whole area
        let to = match side {
            "top" => shown.center_top() + egui::vec2(0.0, 8.0),
            "bottom" => shown.center_bottom() - egui::vec2(0.0, 32.0),
            "left" => shown.left_center() + egui::vec2(48.0, 0.0),
            "right" => shown.right_center() - egui::vec2(48.0, 0.0),
            _ => shown.center(),
        };
        drop_presets(&mut h, to);
        let (tab, photo_now) = (presets_tab(&mut h), photo(&h));
        assert!(tab.top() >= photo_now.bottom(), "{side}: under the photo {photo_now:?}: {tab:?}");
        let there = match (side, widget(&h, "filmstrip")) {
            ("top", Some(strip)) => tab.bottom() <= strip.top(),
            ("bottom", Some(strip)) => strip.top() >= photo_now.bottom() && tab.top() >= strip.bottom(),
            ("left", Some(strip)) => tab.right() <= strip.left(),
            ("right", Some(strip)) => tab.left() >= strip.right(),
            // one group, the dropped panel in front
            (side, strip) => side == "center" && strip.is_none(),
        };
        assert!(there, "{side}: {tab:?} at {:?}", widget(&h, "filmstrip"));
        resize(&mut h, 1500.0);
        let (tab, photo_wide) = (presets_tab(&mut h), photo(&h));
        assert!(tab.top() >= photo_wide.bottom(), "{side}: also in a wide window: {tab:?} {photo_wide:?}");
        assert!(widget(&h, "filmstrip").is_none_or(|strip| strip.top() >= photo_wide.bottom()), "{side}: with the strip");
    }
}

/// A window of two panels dropped on it lands there as one panel does.
#[test]
fn a_window_dropped_on_a_strip_moved_under_the_photo_lands_where_it_is_shown() {
    let mut h = narrow_with_floating_presets();
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "library", "target": "presets", "zone": "center"}));
    // without the Library's column the strip fits beside the photo down to a narrower window
    resize(&mut h, 640.0);
    let window = h.app.ui.docking.as_ref().unwrap().layout().floating[0].rect;
    let shown = strip(&h);
    assert!(shown.top() >= photo(&h).bottom(), "the strip is still under the photo: {shown:?}");
    // by the title row above the tabs, which moves the whole window
    let from = egui::pos2(window.center().x, window.top() + 8.0);
    drag(&mut h, from, shown.center_top() + egui::vec2(0.0, 8.0) - from);
    assert!(h.app.ui.docking.as_ref().unwrap().layout().floating.is_empty(), "the window is docked");
    let (tab, strip, photo) = (presets_tab(&mut h), strip(&h), photo(&h));
    assert!(tab.top() >= photo.bottom() && tab.bottom() <= strip.top(), "between {photo:?} and {strip:?}: {tab:?}");
}

/// A panel dropped elsewhere leaves a strip moved under the photo its place beside it: beside the photo, or on the
/// outermost edge under the strip.
#[test]
fn a_panel_dropped_elsewhere_leaves_a_moved_strip_its_place() {
    for edge in ["left", "bottom"] {
        let mut h = narrow_with_floating_presets();
        if edge == "bottom" {
            // the dock names its first panel as the target of an edge: without the Library that is the strip
            run(&mut h, "ui.dock", json!({"operation": "close", "panel": "library"}));
            resize(&mut h, 640.0);
        }
        let (shown, canvas) = (strip(&h), photo(&h));
        assert!(shown.top() >= canvas.bottom(), "{edge}: the strip is under the photo: {shown:?}");
        let to = if edge == "left" { egui::pos2(canvas.left() + 8.0, canvas.center().y) } else { shown.center_bottom() - egui::vec2(0.0, 8.0) };
        drop_presets(&mut h, to);
        let (tab, canvas) = (presets_tab(&mut h), photo(&h));
        let there = if edge == "left" { tab.right() <= canvas.left() } else { tab.top() >= strip(&h).bottom() };
        assert!(there, "{edge}: {tab:?} at {canvas:?}");
        resize(&mut h, 1500.0);
        assert!(strip(&h).right() <= photo(&h).left(), "{edge}: back beside the photo: {:?} {:?}", strip(&h), photo(&h));
    }
}

/// The strip joins a panel above the photo as a tab: the group keeps its height, and the strip its own.
#[test]
fn the_strip_as_a_tab_leaves_the_height_of_the_panel_it_joins() {
    let mut h = loupe();
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "tools", "target": "canvas", "zone": "top"}));
    dock(&mut h, "left");
    let (tools, height) = (widget(&h, "panel:right_panel").unwrap(), h.app.ui.film_height);
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "tools", "zone": "center"}));
    assert!((strip(&h).height() - tools.height()).abs() < 20.0, "{tools:?} → {:?}", strip(&h));
    assert_eq!(h.app.ui.film_height, height, "the group's height is not the strip's");
}

/// Next to another panel the strip's width is that place's: the one it has beside the photo stays.
#[test]
fn a_width_next_to_another_panel_is_not_the_one_beside_the_photo() {
    let mut h = loupe();
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "tools", "target": "filmstrip", "zone": "right"}));
    let usual = h.app.ui.film_width;
    let (strip0, tools0) = (strip(&h), widget(&h, "panel:right_panel").unwrap());
    let edge = egui::pos2((strip0.right() + tools0.left()) / 2.0, strip0.center().y);
    drag(&mut h, edge, egui::vec2(80.0, 0.0));
    h.settle(SETTLE);
    assert!(strip(&h).width() > strip0.width() + 40.0, "{strip0:?} → {:?}", strip(&h));
    assert_eq!(h.app.ui.film_width, usual);
    dock(&mut h, "left");
    assert!((strip(&h).width() - usual).abs() < 10.0, "{:?}", strip(&h));
}

#[test]
fn a_locked_arrangement_keeps_the_strip_on_show() {
    let mut h = loupe();
    set(&mut h, json!({"docking": {"locked": true}}));
    assert!(h.app.run("view.filmstrip", json!({})).is_err(), "a locked arrangement keeps its panels");
    assert!(h.app.run("view.allPanels", json!({})).is_err());
    h.settle(SETTLE);
    assert!(h.app.ui.filmstrip && widget(&h, "filmstrip").is_some());
    // its button and its key say why nothing happens
    for (method, params) in [("ui.clickWidget", json!({"id": "icon:filmstrip"})), ("ui.key", json!({"key": "/"}))] {
        h.app.ui.toast = None;
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert!(h.app.ui.filmstrip && h.app.ui.toast.is_some(), "{method}");
    }
}

/// A script that closes a panel of a locked arrangement with `ui.set` is told that it stays, and nothing of its
/// request is applied (CodeRabbit on #6560).
#[test]
fn ui_set_says_when_a_locked_arrangement_keeps_a_panel() {
    let mut h = loupe();
    set(&mut h, json!({"docking": {"locked": true}}));
    for close in [json!({"filmstrip": false}), json!({"leftPanel": false}), json!({"right": "none"})] {
        let mut request = close.clone();
        request["view"] = json!("compare");
        let r = h.request("ui.set", request, T);
        assert_eq!((&r["ok"], &r["error"]), (&json!(false), &json!("Unlock the workspace to close panels")), "{close}: {r}");
        assert!(h.app.ui.view == crate::state::ViewMode::Detail, "{close}: nothing else of the request is applied");
        h.settle(SETTLE);
        assert!(h.app.ui.filmstrip && h.app.ui.left_panel && widget(&h, "filmstrip").is_some(), "{close}");
    }
    // a request that closes nothing still works, and so does one that unlocks the arrangement first
    set(&mut h, json!({"filmstrip": true, "histogram": true}));
    let r = h.request("ui.set", json!({"docking": {"locked": false}, "filmstrip": false}), T);
    assert_eq!((&r["ok"], &r["result"]["filmstrip"]), (&json!(true), &json!(false)), "{r}");
    assert!(
        r["result"]["docking"]["hidden"].as_array().is_some_and(|hidden| hidden.iter().any(|h| h[0] == "filmstrip")),
        "the layout says so too: {r}"
    );
    h.settle(SETTLE);
    assert!(!h.app.ui.filmstrip && widget(&h, "filmstrip").is_none());
}

/// A whole layout sent with `ui.set` does not get past the lock either: one that closes, moves or floats a panel is
/// refused with nothing applied, unless the request unlocks the workspace (CodeRabbit on #6560).
#[test]
fn ui_set_takes_no_other_layout_into_a_locked_workspace() {
    let start = || {
        let mut h = loupe();
        set(&mut h, json!({"presets": true}));
        run(&mut h, "ui.dock", json!({"operation": "move", "panel": "filmstrip", "target": "library", "zone": "below"}));
        h
    };
    for (change, flag) in [
        (json!({"operation": "close", "panel": "library"}), json!({"leftPanel": false})),
        (json!({"operation": "close", "panel": "tools"}), json!({"right": "none"})),
        (json!({"operation": "close", "panel": "presets"}), json!({"presets": false})),
        (json!({"operation": "close", "panel": "filmstrip"}), json!({"filmstrip": false})),
        (json!({"operation": "move", "panel": "tools", "target": "presets", "zone": "center"}), json!({})),
        (json!({"operation": "float", "panel": "presets", "rect": [300.0, 200.0, 320.0, 400.0]}), json!({})),
    ] {
        let mut changed = start();
        run(&mut changed, "ui.dock", change.clone());
        let mut request = flag;
        request["docking"] = serde_json::to_value(&changed.app.ui.docking).unwrap();
        request["docking"]["locked"] = json!(true);
        request["histogram"] = json!(false);
        let mut h = start();
        set(&mut h, json!({"docking": {"locked": true}, "histogram": true}));
        let before = layout(&h);
        assert!(h.app.run("ui.dock", change.clone()).is_err(), "{change}: refused as a command");
        let r = h.request("ui.set", request.clone(), T);
        assert_eq!((&r["ok"], &r["error"]), (&json!(false), &json!("Unlock the workspace to change its layout")), "{change}: {r}");
        h.settle(SETTLE);
        assert!(layout(&h) == before && h.app.ui.histogram, "{change}: nothing of the request is applied");
        // the same request, unlocking it
        request["docking"]["locked"] = json!(false);
        set(&mut h, request);
        assert!(layout(&h) == layout(&changed) && !h.app.ui.histogram, "{change}");
    }
    // no layout at all, which would come back as a new, unlocked one
    let mut h = start();
    set(&mut h, json!({"docking": {"locked": true}}));
    let before = layout(&h);
    let r = h.request("ui.set", json!({"docking": null}), T);
    assert_eq!((&r["ok"], &r["error"]), (&json!(false), &json!("Unlock the workspace to change its layout")), "{r}");
    h.settle(SETTLE);
    assert!(layout(&h) == before && h.app.ui.docking.as_ref().is_some_and(|w| w.locked));
    // what a lock allows still works: its own layout sent back, a width, and opening a closed panel
    let mut h = start();
    set(&mut h, json!({"presets": false}));
    set(&mut h, json!({"docking": {"locked": true}}));
    let same = serde_json::to_value(&h.app.ui.docking).unwrap();
    set(&mut h, json!({"docking": same}));
    set(&mut h, json!({"leftWidth": 300.0, "presets": true}));
    assert!(h.app.ui.presets && h.app.ui.docking.as_ref().is_some_and(|w| w.locked && w.layout().contains(&Panel::Presets)));
}

/// A locked layout sent back as it was saved brings its panels: closing them was not asked for.
#[test]
fn ui_set_takes_a_locked_layout_whose_panels_are_closed_now() {
    let mut h = loupe();
    run(&mut h, "view.scopePlace", json!({"scope": "waveform", "place": "column"}));
    set(&mut h, json!({"presets": true, "docking": {"locked": true}}));
    let saved = serde_json::to_value(&h.app.ui).unwrap()["docking"].clone();
    set(&mut h, json!({"docking": {"locked": false}, "presets": false}));
    run(&mut h, "view.waveform", json!({"show": false}));
    let r = h.request("ui.set", json!({"docking": saved}), T);
    assert_eq!((&r["ok"], &r["result"]["presets"], &r["result"]["docking"]["locked"]), (&json!(true), &json!(true), &json!(true)), "{r}");
    h.settle(SETTLE);
    let shown = h.app.ui.docking.as_ref().map(|w| [Panel::Presets, Panel::Waveform].map(|panel| w.layout().contains(&panel)));
    assert_eq!((h.app.ui.presets, h.app.ui.scopes.is_on(crate::state::Scope::Waveform), shown), (true, true, Some([true; 2])));
}

/// A panel closed by a command stays closed when the workspace is locked before the next frame.
#[test]
fn locking_right_after_closing_the_strip_keeps_it_closed() {
    let mut h = loupe();
    h.app.run("view.filmstrip", json!({})).unwrap();
    let r = set_before_the_next_frame(&mut h, json!({"docking": {"locked": true}}));
    assert_eq!((&r["ok"], &r["result"]["filmstrip"]), (&json!(true), &json!(false)), "{r}");
    h.settle(SETTLE);
    assert!(!h.app.ui.filmstrip && widget(&h, "filmstrip").is_none());
}

/// A damaged layout is replaced by the one a `ui.set` brings, also with a panel still to be closed in it.
#[test]
fn ui_set_replaces_a_damaged_layout() {
    let mut h = loupe();
    let good = serde_json::to_value(&h.app.ui).unwrap()["docking"].clone();
    let mut damaged = good.clone();
    damaged["hidden"] = json!([["filmstrip", {"anchor": "canvas", "placement": {"Split": "Bottom"}}]]);
    h.app.ui.docking = Some(serde_json::from_value(damaged).expect("reads"));
    assert!(crate::docking::validate(h.app.ui.docking.as_ref().unwrap()).is_err(), "the strip is both shown and hidden");
    h.app.ui.presets = !h.app.ui.presets;
    let r = set_before_the_next_frame(&mut h, json!({"docking": good}));
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(widget(&h, "filmstrip").is_some());
}

/// `map.state` says where the strip is drawn, which in a narrow window is not where the saved layout has it.
#[test]
fn map_state_says_where_the_strip_is() {
    let mut h = loupe();
    dock(&mut h, "left");
    set(&mut h, json!({"view": "map"}));
    let rects = |h: &mut Headless| {
        let s = h.app.run("map.state", json!({})).unwrap();
        assert_eq!(s["filmstrip"], true, "{s}");
        (rect(&s, "filmstripRect"), rect(&s, "canvas"))
    };
    let (at, map) = rects(&mut h);
    assert!(at.right() <= map.left() && at.contains_rect(strip(&h)), "beside the map: {at:?} {map:?}");
    resize(&mut h, 950.0);
    let (at, map) = rects(&mut h);
    assert!(at.top() >= map.bottom() && at.contains_rect(strip(&h)), "under it: {at:?} {map:?}");
    set(&mut h, json!({"filmstrip": false}));
    let s = h.app.run("map.state", json!({})).unwrap();
    assert!(s["filmstrip"] == false && s["filmstripRect"].is_null(), "{s}");
}

/// Full screen shows the photo alone: `map.state` no longer reports the map and the strip drawn before it.
#[test]
fn map_state_reports_no_map_or_strip_in_full_screen() {
    let mut h = loupe();
    set(&mut h, json!({"view": "map"}));
    let drawn = |h: &mut Headless| {
        let s = h.app.run("map.state", json!({})).unwrap();
        (s["shown"] == true, !s["canvas"].is_null(), s["filmstrip"] == true, !s["filmstripRect"].is_null())
    };
    assert_eq!(drawn(&mut h), (true, true, true, true));
    set(&mut h, json!({"fullscreen": true}));
    assert_eq!(drawn(&mut h), (false, false, false, false));
    set(&mut h, json!({"fullscreen": false}));
    assert_eq!(drawn(&mut h), (true, true, true, true));
}

/// Gives the split between the filmstrip and the photo `size`, by the command's `action` or its `operation`.
fn resize_split(h: &mut Headless, size: SplitSize, operation: bool) {
    let path = crate::docking::strip_split(&layout(h)).expect("a split").0;
    resize_split_at(h, path, size, operation);
}

/// The same for the split at `path`.
fn resize_split_at(h: &mut Headless, path: Vec<bool>, size: SplitSize, operation: bool) {
    let command = if operation {
        json!({"operation": "resizeSplit", "path": path, "size": size})
    } else {
        json!({"action": Action::<Panel>::resize_split(path, size)})
    };
    run(h, "ui.dock", command);
}

/// The strip on `side` of the photo in a layout restored with `size` for the split between the two.
fn restored(side: &str, size: SplitSize) -> Headless {
    let mut h = loupe();
    dock(&mut h, side);
    resize_split(&mut h, size, false);
    let saved = serde_json::to_value(&h.app.ui.docking).unwrap();
    h.app.ui.docking = serde_json::from_value(saved).unwrap();
    h.settle(SETTLE);
    h
}

fn layout(h: &Headless) -> craft::behavior::dock::Layout<Panel> {
    h.app.ui.docking.as_ref().unwrap().layout().clone()
}

/// The sizes a saved split can have besides the strip's own: a share of the room, or the photo's size.
fn other_sizes(side: &str, photo_share: f32, photo: f32) -> [SplitSize; 2] {
    if matches!(side, "bottom" | "right") {
        [SplitSize::Ratio(photo_share), SplitSize::FixedFirst(photo)]
    } else {
        [SplitSize::Ratio(1.0 - photo_share), SplitSize::FixedSecond(photo)]
    }
}

/// The strip above or below the photo leaves it its room however the saved split gives their sizes (FredApps on #6560);
/// the saved split stays, and so does a strip that is low enough.
#[test]
fn every_kind_of_restored_split_keeps_the_strip_low() {
    for side in ["top", "bottom"] {
        for (large, low) in other_sizes(side, 0.2, 200.0).into_iter().zip(other_sizes(side, 0.7, 600.0)) {
            let mut h = restored(side, large);
            let (saved, capped) = (layout(&h), strip(&h).height());
            assert!(capped < photo(&h).height(), "{side} {large:?}: {:?} at {:?}", strip(&h), photo(&h));
            resize_to(&mut h, 1500.0, 650.0);
            assert!(strip(&h).height() < photo(&h).height(), "{side} {large:?}: {:?} at {:?}", strip(&h), photo(&h));
            assert_eq!(layout(&h), saved, "{side} {large:?}");
            resize_to(&mut h, 1500.0, 1000.0);
            resize_split(&mut h, low, false);
            assert!(strip(&h).height() < capped - 20.0, "{side} {low:?}: {:?}, not {capped}", strip(&h));
        }
    }
}

/// A strip beside the photo goes under it in a window too narrow for both however the saved split gives their sizes
/// (FredApps on #6560), and back beside it in a wide one.
#[test]
fn every_kind_of_restored_split_goes_under_the_photo_in_a_narrow_window() {
    for side in ["left", "right"] {
        for size in other_sizes(side, 0.7, 600.0) {
            let mut h = restored(side, size);
            let (saved, wide) = (layout(&h), strip(&h));
            resize(&mut h, 900.0);
            assert!(strip(&h).top() >= photo(&h).bottom(), "{side} {size:?}: {:?} at {:?}", strip(&h), photo(&h));
            assert!(!runs_down(&mut h), "{side} {size:?}");
            resize(&mut h, 1500.0);
            assert_eq!((layout(&h), strip(&h)), (saved, wide), "{side} {size:?}");
        }
    }
}

/// A split that gives the strip a share of the room is set by a script, keeps it through commands about other panels
/// and follows its divider. Put in its place anew, the strip has its own height again.
#[test]
fn a_strip_with_a_share_of_the_room_keeps_it() {
    for operation in [false, true] {
        let mut h = loupe();
        let usual = strip(&h).height();
        resize_split(&mut h, SplitSize::Ratio(0.7), operation);
        let start = strip(&h).height();
        assert!(start > usual + 60.0, "a script's, operation {operation}: {usual} → {start}");
        // the docks at the sides come and go, and with them the split's place in the tree
        for (change, panel) in [("close", "library"), ("close", "tools"), ("open", "presets"), ("open", "library"), ("open", "tools")] {
            run(&mut h, "ui.dock", json!({"operation": change, "panel": panel}));
            assert!((strip(&h).height() - start).abs() < 1.0, "{change} {panel}: {start} → {:?}", strip(&h));
        }
        let edge = divider(&mut h).0.center();
        drag(&mut h, edge, egui::vec2(0.0, 60.0));
        h.settle(SETTLE);
        assert!((strip(&h).height() - (start - 60.0)).abs() < 3.0, "its divider: {start} → {:?}", strip(&h));
        dock(&mut h, "bottom");
        assert!((strip(&h).height() - usual).abs() < 1.0, "placed anew: {usual} → {:?}", strip(&h));
    }
}

/// Selects the last photo the strip shows whole.
fn select_at_the_far_end(h: &mut Headless) {
    let whole = |h: &Headless, id: u64| widget(h, &format!("film:{id}")).is_some_and(|cell| strip(h).expand(0.5).contains_rect(cell));
    let last = h.app.session.visible_cloned().into_iter().rev().find(|id| whole(h, id.0)).expect("a whole cell").0;
    run(h, "library.select", json!({"ids": [last]}));
    assert!(active_in_view(h), "selecting a whole cell leaves it whole");
}

/// Scrolls the strip by `by` points along it with the pointer over it.
fn scroll(h: &mut Headless, by: f32) {
    let at = strip(h).center();
    let r = h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.scroll", json!({"dy": -by}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// A window that leaves a strip on `side` shorter than the usual one does.
fn shorter(side: &str) -> egui::Vec2 {
    if matches!(side, "left" | "right") { egui::vec2(1500.0, 700.0) } else { egui::vec2(1150.0, 1000.0) }
}

/// A strip that gets shorter scrolls just far enough to keep the active photo whole, on every side of the photo and in
/// every view that shows one (issue #6870 for a strip that can run downwards; wanikhawar).
#[test]
fn a_shorter_strip_keeps_the_active_photo_at_its_far_end_whole() {
    for (side, view) in [("left", "detail"), ("right", "detail"), ("top", "detail"), ("left", "compare"), ("right", "map"), ("bottom", "map")] {
        let mut h = loupe();
        dock(&mut h, side);
        set(&mut h, json!({"view": view}));
        select_at_the_far_end(&mut h);
        let (was, size) = (strip(&h), shorter(side));
        resize_to(&mut h, size.x, size.y);
        assert!(strip(&h).size().max_elem() < was.size().max_elem() - 150.0, "{side} {view}: {was:?} → {:?}", strip(&h));
        assert!(active_in_view(&h), "{side} {view}: whole in {:?}", strip(&h));
    }
}

/// An active photo cut off at the near end, its middle still in view, is whole again in a shorter strip; one scrolled
/// out of view does not pull the strip back.
#[test]
fn a_shorter_strip_moves_only_for_an_active_photo_in_view() {
    for side in ["right", "top"] {
        let size = shorter(side);
        let mut h = loupe();
        dock(&mut h, side);
        let third = h.app.session.visible_cloned()[2].0;
        run(&mut h, "library.select", json!({"ids": [third]}));
        let cell = widget(&h, &format!("film:{third}")).expect("in view");
        let step = if side == "right" { cell.height() } else { cell.width() };
        scroll(&mut h, 2.25 * step);
        assert!(!active_in_view(&h), "{side}: cut off: {:?} in {:?}", widget(&h, &format!("film:{third}")), strip(&h));
        resize_to(&mut h, size.x, size.y);
        assert!(active_in_view(&h), "{side}: whole again");

        let mut h = loupe();
        dock(&mut h, side);
        scroll(&mut h, 5.0 * step);
        let was = h.app.film_scroll.expect("drawn");
        assert!(was > step, "{side}: the first photo is out of view at {was}");
        resize_to(&mut h, size.x, size.y);
        let now = h.app.film_scroll.expect("drawn");
        assert!((now - was).abs() < 0.5, "{side}: {was} → {now}");
    }
}

/// A strip that gets shorter while it still scrolls to a newly selected photo goes on to it, and one at its far end
/// that gets longer and shorter again keeps its last photo whole.
#[test]
fn a_shorter_strip_goes_on_to_a_new_photo_and_stays_at_its_end() {
    for side in ["left", "top"] {
        let upright = side == "left";
        let size = shorter(side);
        let mut h = loupe();
        dock(&mut h, side);
        let ids = h.app.session.visible_cloned();
        let far = ids[ids.len() - 6].0;
        h.app.run("library.select", json!({"ids": [far]})).unwrap();
        h.step();
        h.step();
        assert!(!active_in_view(&h), "{side}: still scrolling");
        resize_to(&mut h, size.x, size.y);
        assert!(active_in_view(&h), "{side}: it came into view");

        run(&mut h, "library.select", json!({"ids": [ids[ids.len() - 1].0]}));
        // one frame at each size: the frame after the longer one starts from the offset the strip had before egui
        // limited it
        for more in [350.0, 200.0] {
            h.size = if upright { size + egui::vec2(0.0, more) } else { size + egui::vec2(more, 0.0) };
            h.step();
        }
        h.settle(SETTLE);
        assert!(active_in_view(&h), "{side}: the last photo is whole in {:?}", strip(&h));
    }
}

/// A strip outside a scope below the photo gets its whole share of what it and the photo have, however the photo and
/// the scope divide theirs (CodeRabbit on #6560).
#[test]
fn a_scope_under_the_photo_leaves_the_strip_its_share() {
    let mut h = loupe();
    set(&mut h, json!({"filmHeight": 700.0}));
    run(&mut h, "ui.dock", json!({"operation": "move", "panel": "waveform", "target": "canvas", "zone": "bottom"}));
    let (outer, second) = crate::docking::strip_split(&layout(&h)).expect("a split");
    assert!(second, "the strip is under the scope");
    let inner: Vec<bool> = outer.into_iter().chain([false]).collect();
    for size in [SplitSize::Ratio(0.5), SplitSize::Ratio(0.7), SplitSize::FixedFirst(400.0), SplitSize::FixedSecond(300.0)] {
        resize_split_at(&mut h, inner.clone(), size, true);
        let photo = widget(&h, "panel:photoView").expect("the photo's frame").height();
        let strip = 1000.0 - divider(&mut h).0.center().y;
        let share = strip / (photo + strip);
        assert!((share - crate::state::FILM_SHARE).abs() < 0.02, "{size:?}: the strip has {strip} of {}", photo + strip);
    }
}

/// `ui.set` with the strip's height or its width sizes only a strip that has it: the other way round, the split keeps
/// what it stores (wanikhawar on #6560).
#[test]
fn a_size_for_the_other_way_round_leaves_the_split_alone() {
    for (side, own, other) in [("bottom", "filmHeight", "filmWidth"), ("left", "filmWidth", "filmHeight")] {
        for size in other_sizes(side, 0.7, 600.0) {
            let mut h = restored(side, size);
            let (saved, was) = (layout(&h), strip(&h));
            set(&mut h, json!({other: 260}));
            assert_eq!((layout(&h), strip(&h)), (saved, was), "{side} {size:?}: {other}");
            set(&mut h, json!({own: 180}));
            assert_ne!(strip(&h), was, "{side} {size:?}: {own}");
        }
    }
}

/// A strip that turns, moves or gets thicker while it still scrolls to a newly selected photo goes on to it, unless the
/// user scrolls it elsewhere first (wanikhawar on #6560).
#[test]
fn a_strip_laid_out_anew_goes_on_to_a_new_photo() {
    let changes: [(&str, &str, fn(&mut Headless)); 4] = [
        ("left", "turned by a narrow window", |h| resize(h, 900.0)),
        ("bottom", "docked at the side", |h| dock(h, "left")),
        ("right", "docked below", |h| dock(h, "bottom")),
        ("bottom", "thicker", |h| set(h, json!({"filmHeight": 260}))),
    ];
    for (side, how, change) in changes {
        for scrolled in [false, true] {
            let mut h = loupe();
            dock(&mut h, side);
            let ids = h.app.session.visible_cloned();
            let far = ids[ids.len() - 6].0;
            h.app.run("library.select", json!({"ids": [far]})).unwrap();
            h.step();
            h.step();
            assert!(!active_in_view(&h), "{side}: still scrolling");
            if scrolled {
                h.settle(SETTLE);
                scroll(&mut h, -5000.0);
                assert!(!active_in_view(&h), "{side}: scrolled away");
            }
            change(&mut h);
            assert_eq!(active_in_view(&h), !scrolled, "{side}: {how}");
        }
    }
}
