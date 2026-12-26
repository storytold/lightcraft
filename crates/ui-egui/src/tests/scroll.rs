//! Headless tests of the photo grid's and the filmstrip's scrolling (issue #11): the user's
//! scroll position stays put until the active photo changes or the person asks for a new
//! order (a new sort key, direction, shuffle seed or date grouping), which brings the active
//! photo into view; edits that merely reorder the view never move it. The mouse wheel scrolls
//! the filmstrip sideways. The filmstrip also shows which photos are selected (issue #187).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo(view: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // big thumbnails: the demo library is several screens tall
    let r = h.request("ui.set", json!({"view": view, "thumbSize": 480.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    let first = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

/// Run `n` frames (plus a settle: thumbnails and renders finishing must not move anything).
fn idle(h: &mut Headless, n: usize) {
    h.settle(SETTLE);
    for _ in 0..n {
        h.step();
    }
}

fn grid_y(h: &Headless) -> f32 {
    h.app.grid_scroll.expect("grid drawn")
}

fn film_x(h: &Headless) -> f32 {
    h.app.film_scroll.expect("filmstrip drawn")
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

/// A cold frame asks for more thumbnails than it builds cells. On warm frames the same
/// thumbnails survive a cache trim and can be painted as soon as the edge scrolls into view.
#[test]
fn offscreen_prefetch_keeps_images_without_building_cells() {
    use crate::state::ViewMode;
    let library = crate::tests_fixtures::SyntheticLibrary::with_photos("scroll-prefetch", 26);
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid, ViewMode::Detail] {
        let film = view == ViewMode::Detail;
        let mut app = library.app();
        let ids = app.session.visible_cloned();
        // No active photo, so the loupe's own look-ahead cannot supply a missing prefetch.
        app.session.selection = Default::default();
        app.ui.view = view;
        app.ui.filmstrip = true;
        // (a square cell is taller, so a small size keeps the library longer than the margin and the prefetch)
        app.ui.thumb_size = if view == ViewMode::SquareGrid { 200.0 } else { 300.0 };
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        h.view.ctx.enable_accesskit();
        let (area, prefix) = if film { ("filmstrip", "film") } else { ("grid:scroll", "thumb") };
        let cell = |h: &Headless, i: usize| widget_opt(h, &format!("{prefix}:{}", ids[i].0));
        assert!(h.step_until(T, |h| cell(h, 0).is_some()));
        assert!(h.settle(SETTLE));
        let cells = (0..ids.len()).filter(|&i| cell(&h, i).is_some()).count();
        assert!(
            cells > 0 && h.app.renderer.thumb_jobs_built > cells,
            "{view:?}: requests extend past the built cells ({cells} cells, {} jobs)",
            h.app.renderer.thumb_jobs_built
        );

        let viewport = widget(&h, area);
        let (last, edge) =
            (0..ids.len()).rev().find_map(|i| cell(&h, i).filter(|rect| rect.intersects(viewport)).map(|rect| (i, rect))).expect("visible cells");
        // the cells just beyond the edge are built, for Tab to reach; the rest are not
        let next = ids[last + 1];
        assert!(cell(&h, last + 1).is_some_and(|rect| !rect.intersects(viewport)), "{view:?}: a cell beyond the edge is built for Tab");
        let beyond = (0..ids.len()).rev().find(|&i| cell(&h, i).is_some()).expect("built cells");
        assert!(beyond > last && cell(&h, beyond + 1).is_none(), "{view:?}: only the margin past the edge is built");
        assert!(h.app.renderer.thumb(ids[beyond + 1]).is_some(), "{view:?}: the cell past the margin still has its thumbnail");
        let texture = h.app.renderer.thumb(next).expect("nearby thumbnail prefetched").id();
        h.app.renderer.evict_thumbs_within(&Default::default(), 0);
        assert_eq!(h.app.renderer.thumb(next).map(|t| t.id()), Some(texture), "{view:?}: prefetch survives a trim");
        assert!(h.app.renderer.thumb(*ids.last().unwrap()).is_none(), "{view:?}: prefetch stays bounded");

        // Reveal part of the next row or filmstrip cell.
        let scroll = if film {
            json!({"dx": viewport.right() - edge.right() - edge.width() * 0.75})
        } else {
            json!({"dy": viewport.bottom() - edge.bottom() - edge.height() * 0.75})
        };
        assert_eq!(h.request("ui.move", json!({"x": viewport.center().x, "y": viewport.center().y}), T)["ok"], true);
        assert_eq!(h.request("ui.scroll", scroll, T)["ok"], true);
        assert!(h.settle(SETTLE));
        let rect = cell(&h, last + 1).expect("partially visible cell");
        let visible = rect.intersect(viewport);
        assert!(visible.is_positive() && visible != rect, "{view:?}: the cell straddles the edge");
        assert!(
            h.view
                .painted_shapes()
                .iter()
                .any(|s| matches!(s, egui::epaint::Shape::Mesh(m) if m.texture_id == texture && m.calc_bounds().intersects(visible))),
            "{view:?}: the cell paints its prefetched texture"
        );

        let at = visible.center();
        assert_eq!(h.request("ui.click", json!({"x": at.x, "y": at.y}), T)["ok"], true);
        assert!(h.settle(SETTLE));
        assert_eq!(h.app.session.active(), Some(next), "{view:?}: the visible part is clickable");
        let photo = h.app.session.catalog.photo(next).unwrap();
        let tree = h.view.accesskit.as_ref().expect("AccessKit enabled");
        assert!(
            tree.nodes.iter().any(|(_, n)| n.role() == egui::accesskit::Role::ListItem
                && n.label() == Some(photo.file_name.as_str())
                && n.is_selected() == Some(true)),
            "{view:?}: selected photo in the accessibility tree"
        );
    }
}

/// A grid or filmstrip over a library longer than its view, with no active photo.
fn long_view(library: &crate::tests_fixtures::SyntheticLibrary, view: crate::state::ViewMode) -> (Headless, Vec<lightcraft_catalog::PhotoId>) {
    let mut app = library.app();
    let ids = app.session.visible_cloned();
    app.session.selection = Default::default();
    app.ui.view = view;
    app.ui.filmstrip = true;
    app.ui.thumb_size = 300.0;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    assert!(h.step_until(T, |h| widget_opt(h, "grid:scroll").is_some() || widget_opt(h, "filmstrip").is_some()));
    assert!(h.settle(SETTLE));
    (h, ids)
}

/// The focus crosses the edge of the view to a photo out of view: in the filmstrip Tab and Shift+Tab go to the stops
/// built in the last pass, from the last photo in view to the next photo, whose cell has to be built although it is
/// out of view, and from the first to the one before. The grid's photos are one Tab stop, the active photo (#5713):
/// there Right and Left move the active photo, and the focus with it, across the edge.
#[test]
fn tab_crosses_the_edge_of_the_grids_and_the_filmstrip() {
    use crate::state::ViewMode;
    let library = crate::tests_fixtures::SyntheticLibrary::with_photos("scroll-tab", 26);
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid, ViewMode::Detail] {
        let film = view == ViewMode::Detail;
        let (mut h, ids) = long_view(&library, view);
        let (area, prefix, key) = if film { ("filmstrip", "film", "film") } else { ("grid:scroll", "thumb", "cell") };
        let cell = |h: &Headless, i: usize| widget_opt(h, &format!("{prefix}:{}", ids[i].0));
        let focus = |i: usize| egui::Id::unique((key, ids[i].0));
        // the photo at `i` takes the focus (in the grid, as the active photo: its one Tab stop)
        let focus_on = |h: &mut Headless, i: usize| {
            if !film {
                assert!(h.app.run("library.select", json!({"ids": [ids[i].0], "active": ids[i].0})).is_ok());
                assert!(h.settle(SETTLE));
            }
            h.view.ctx.memory_mut(|m| m.request_focus(focus(i)));
            h.step();
        };
        let (next, back) = if film {
            (json!({"key": "Tab"}), json!({"key": "Tab", "shift": true}))
        } else {
            (json!({"key": "ArrowRight"}), json!({"key": "ArrowLeft"}))
        };
        let viewport = widget(&h, area);
        let last = (0..ids.len()).rev().find(|&i| cell(&h, i).is_some_and(|r| r.intersects(viewport))).expect("visible cells");
        focus_on(&mut h, last);
        assert!(h.view.ctx.memory(|m| m.has_focus(focus(last))), "{view:?}: the last visible photo has the focus");
        assert_eq!(h.request("ui.key", next, T)["ok"], true);
        assert!(h.settle(SETTLE));
        assert!(h.view.ctx.memory(|m| m.has_focus(focus(last + 1))), "{view:?}: the focus goes on to the next photo, out of view");

        // scrolled away from the start, the focus goes back from the first visible photo to the one before
        let at = viewport.center();
        assert_eq!(h.request("ui.move", json!({"x": at.x, "y": at.y}), T)["ok"], true);
        let far = if film { json!({"dx": -2.5 * cell(&h, 0).unwrap().width()}) } else { json!({"dy": -1.5 * cell(&h, 0).unwrap().height()}) };
        assert_eq!(h.request("ui.scroll", far, T)["ok"], true);
        assert!(h.settle(SETTLE));
        let first = (0..ids.len()).find(|&i| cell(&h, i).is_some_and(|r| r.intersects(viewport))).expect("visible cells");
        assert!(first > 1, "{view:?}: scrolled away from the start");
        focus_on(&mut h, first);
        assert_eq!(h.request("ui.key", back, T)["ok"], true);
        assert!(h.settle(SETTLE));
        assert!(h.view.ctx.memory(|m| m.has_focus(focus(first - 1))), "{view:?}: the focus goes back to the previous photo, out of view");
    }
}

/// A photo's menu stays open while the photo scrolls out of view, within the prefetched range.
#[test]
fn a_photos_menu_stays_open_when_its_cell_scrolls_out_of_view() {
    let library = crate::tests_fixtures::SyntheticLibrary::with_photos("scroll-menu", 26);
    let (mut h, ids) = long_view(&library, crate::state::ViewMode::PhotoGrid);
    let (name, viewport) = (format!("thumb:{}", ids[0].0), widget(&h, "grid:scroll"));
    let cell = widget(&h, &name);
    let at = cell.center();
    assert_eq!(h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T)["ok"], true);
    assert!(widget_opt(&h, "button:contextSetRating").is_some(), "the menu is open");
    // the photo need not hold the keyboard focus for its menu to be open
    h.view.ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique(("cell", ids[0].0))));
    h.step();
    assert!(widget_opt(&h, "button:contextSetRating").is_some(), "the menu is open");
    // the pointer leaves the menu and stays over the grid, which scrolls under it
    assert_eq!(h.request("ui.move", json!({"x": viewport.right() - 20.0, "y": viewport.center().y}), T)["ok"], true);
    // (the row just above the view is built for Shift+Tab: the photo is a row further)
    let by = cell.bottom() - viewport.top() + cell.height() + 40.0;
    assert_eq!(h.request("ui.scroll", json!({"dy": -by}), T)["ok"], true);
    assert!(h.settle(SETTLE));
    assert!(!widget(&h, &name).intersects(viewport), "the photo is out of view");
    assert!(widget_opt(&h, "button:contextSetRating").is_some(), "the menu is still open");
}

#[test]
fn a_filmstrip_cell_scrolled_out_of_view_keeps_keyboard_focus() {
    let mut h = demo("detail");
    let first = h.app.session.active().unwrap();
    let key = format!("film:{}", first.0);
    let cell = widget(&h, &key);
    let focus = egui::Id::unique(("film", first.0));
    h.view.ctx.memory_mut(|m| m.request_focus(focus));
    h.step();
    assert_eq!(h.request("ui.move", json!({"x": cell.center().x, "y": cell.center().y}), T)["ok"], true);
    assert_eq!(h.request("ui.scroll", json!({"dx": -3.0 * cell.width()}), T)["ok"], true);
    assert!(h.settle(SETTLE));
    assert!(!widget(&h, &key).intersects(widget(&h, "filmstrip")));
    assert!(h.view.ctx.memory(|m| m.has_focus(focus)));
    h.view.ctx.memory_mut(|m| m.surrender_focus(focus));
    h.step();
    assert!(widget_opt(&h, &key).is_none(), "once focus leaves, only the image is needed");
}

#[test]
fn grid_pages_scroll_without_changing_the_selection() {
    let mut h = demo("photoGrid");
    let selection = h.app.session.selection.clone();
    let height = widget(&h, "grid:scroll").height();
    for (key, expected) in [("PageDown", height), ("PageUp", 0.0)] {
        let result = h.request("ui.key", json!({"key": key}), T);
        assert_eq!(result["ok"], true, "{result}");
        h.step();
        h.step();
        assert!((grid_y(&h) - expected).abs() < 1.0, "{key}: {}", grid_y(&h));
        assert_eq!(h.app.session.selection.ids, selection.ids);
        assert_eq!(h.app.session.selection.active, selection.active);
    }
    // A stalled frame can receive the initial press and an OS repeat together.
    for repeat in [false, true] {
        h.events.push(egui::Event::Key {
            key: egui::Key::PageDown,
            physical_key: Some(egui::Key::PageDown),
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::NONE,
        });
    }
    idle(&mut h, 5);
    assert!((grid_y(&h) - 2.0 * height).abs() < 1.0, "two page presses: {}", grid_y(&h));
    assert_eq!(h.app.session.selection.ids, selection.ids);
}

#[test]
fn a_page_key_in_an_empty_grid_does_not_scroll_the_next_view() {
    let mut h = demo("photoGrid");
    h.app.run("library.filter", json!({"text": "absent-grid-test-photo"})).unwrap();
    h.step();
    assert!(h.app.session.visible_cloned().is_empty());
    assert_eq!(h.request("ui.key", json!({"key": "PageDown"}), T)["ok"], true);
    h.app.run("library.filter", json!({"text": ""})).unwrap();
    h.step();
    h.step();
    assert!(!h.app.session.visible_cloned().is_empty());
    assert_eq!(grid_y(&h), 0.0);
}

#[test]
fn grid_keeps_the_users_scroll_position() {
    let mut h = demo("photoGrid");
    assert_eq!(grid_y(&h), 0.0);
    let canvas = h.app.canvas_rect.expect("grid canvas");
    // the mouse wheel scrolls the grid away from the active (first) photo…
    h.request("ui.move", json!({"x": canvas.center().x, "y": canvas.center().y}), T);
    for _ in 0..4 {
        h.request("ui.scroll", json!({"dy": -300.0}), T);
    }
    idle(&mut h, 120);
    let y = grid_y(&h);
    assert!(y > 600.0, "the wheel scrolled the grid ({y})");
    // …and it stays there: no snap back after a second and more of frames and finished renders
    idle(&mut h, 120);
    assert_eq!(grid_y(&h), y, "the grid snapped back");
    // dragging the scroll bar back up a bit, then releasing it
    let x = canvas.right() - 3.0;
    let r = h.request("ui.drag", json!({"x": x, "y": canvas.top() + 300.0, "toX": x, "toY": canvas.top() + 200.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    idle(&mut h, 120);
    let y2 = grid_y(&h);
    assert!(y2 > 0.0 && (y2 - y).abs() > 1.0, "the scroll bar moved the grid ({y} → {y2})");
    // editing the active photo does not yank the grid back either
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 0.5}}), T);
    assert_eq!(r["ok"], true, "{r}");
    idle(&mut h, 60);
    assert_eq!(grid_y(&h), y2, "an edit snapped the grid back");
    // a new active photo (keyboard) brings it into view
    h.request("ui.key", json!({"key": "right"}), T);
    idle(&mut h, 60);
    let second = h.app.session.visible_cloned()[1].0;
    assert_eq!(h.app.session.active().map(|p| p.0), Some(second));
    let cell = widget(&h, &format!("thumb:{second}"));
    assert!(canvas.contains_rect(cell) || cell.intersects(canvas), "the new active photo is in view ({cell:?} vs {canvas:?})");
    assert!(grid_y(&h) < y2, "scrolled up to the second photo");
}

#[test]
fn deleting_photos_does_not_jump_the_grid_to_the_top() {
    for view in ["photoGrid", "squareGrid"] {
        for count in [1, 3] {
            let mut h = demo(view);
            let ids = h.app.session.visible_cloned();
            let at = ids.len() / 2;
            let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": &ids[at..at + count]}}), T);
            assert_eq!(r["ok"], true, "{r}");
            idle(&mut h, 30);
            let y = grid_y(&h);
            assert!(y > 600.0, "selection is well below the top: {view}, {y}");
            let r = h.request("engine.execute", json!({"command": "photo.delete"}), T);
            assert_eq!(r["ok"], true, "{r}");
            idle(&mut h, 60);
            let next = ids[at + count];
            assert!(grid_y(&h) > 600.0, "deleting scrolled to the top: {view}, {} → {}", y, grid_y(&h));
            assert_eq!(h.app.session.active(), Some(next), "{view}, count {count}");
            let canvas = h.app.canvas_rect.unwrap();
            assert!(widget(&h, &format!("thumb:{}", next.0)).intersects(canvas), "the next survivor is in view");
            let after = grid_y(&h);
            idle(&mut h, 60);
            assert_eq!(grid_y(&h), after, "idle frames preserve the new position");
        }
    }
}

#[test]
fn permanently_deleting_photos_keeps_the_current_view_neighbour_in_sight() {
    for view in ["photoGrid", "squareGrid", "detail"] {
        for count in [1, 3] {
            let mut h = demo(view);
            for (command, params) in
                [("library.selectAll", json!({})), ("photo.delete", json!({})), ("library.source", json!({"kind": "recentlyDeleted"}))]
            {
                let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
                assert_eq!(r["ok"], true, "{r}");
            }
            let ids = h.app.session.visible_cloned();
            let at = ids.len() / 2;
            let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": &ids[at..at + count]}}), T);
            assert_eq!(r["ok"], true, "{r}");
            idle(&mut h, 30);
            let scroll = |h: &Headless| if view == "detail" { film_x(h) } else { grid_y(h) };
            let before = scroll(&h);
            assert!(before > 600.0, "selection is far from the beginning: {view}, {before}");
            let r = h.request("ui.menu.invoke", json!({"id": "photo.deletePermanently"}), T);
            assert_eq!(r["ok"], true, "{r}");
            idle(&mut h, 60);
            let next = ids[at + count];
            assert_eq!(h.app.session.active(), Some(next), "{view}, count {count}");
            assert!(scroll(&h) > 600.0, "deleting scrolled to the beginning: {view}, {before} → {}", scroll(&h));
            let cell = widget(&h, &format!("{}:{}", if view == "detail" { "film" } else { "thumb" }, next.0));
            if view == "detail" {
                assert!(cell.left() >= 0.0 && cell.right() <= 1200.0, "the next survivor is in view: {cell:?}");
            } else {
                assert!(cell.intersects(h.app.canvas_rect.unwrap()), "the next survivor is in view");
            }
            let after = scroll(&h);
            idle(&mut h, 60);
            assert_eq!(scroll(&h), after, "idle frames preserve the new position");
        }
    }
}

#[test]
fn filmstrip_wheel_scrolls_and_keeps_its_position() {
    let mut h = demo("detail");
    let first = h.app.session.visible_cloned()[0].0;
    let x0 = film_x(&h);
    let film = widget(&h, &format!("film:{first}"));
    // a vertical wheel over the filmstrip scrolls it sideways
    h.request("ui.move", json!({"x": 600.0, "y": film.center().y}), T);
    for _ in 0..3 {
        h.request("ui.scroll", json!({"dy": -200.0}), T);
    }
    idle(&mut h, 60);
    let x = film_x(&h);
    assert!(x > x0 + 300.0, "the wheel scrolled the filmstrip ({x0} → {x})");
    // a horizontal (trackpad) scroll still works
    h.request("ui.scroll", json!({"dx": 100.0}), T);
    idle(&mut h, 60);
    let x1 = film_x(&h);
    assert!(x1 < x - 50.0, "a horizontal scroll moved it back ({x} → {x1})");
    // it stays there
    idle(&mut h, 120);
    assert_eq!(film_x(&h), x1, "the filmstrip snapped back");
    // the next photo by keyboard brings the filmstrip to it
    h.request("ui.key", json!({"key": "right"}), T);
    idle(&mut h, 60);
    let second = h.app.session.visible_cloned()[1].0;
    assert_eq!(h.app.session.active().map(|p| p.0), Some(second));
    assert!(film_x(&h) < x1, "scrolled back to the active photo");
    let cell = widget(&h, &format!("film:{second}"));
    assert!(cell.left() >= 0.0 && cell.right() <= 1200.0, "the new active photo is in view ({cell:?})");
}

#[test]
fn filmstrip_shows_every_selected_photo() {
    let mut h = demo("detail");
    let ids = h.app.session.visible_cloned();
    let (first, second) = (ids[0].0, ids[1].0);
    let t = crate::theme::Tokens::get(&h.view.ctx);
    // the colours of the selection rings painted in a photo's cell
    let rings = |h: &mut Headless, id: u64| -> Vec<egui::Color32> {
        h.settle(SETTLE);
        let cell = widget(h, &format!("film:{id}"));
        h.view
            .painted_shapes()
            .iter()
            .filter_map(|s| match s {
                egui::epaint::Shape::Rect(rs) if rs.stroke_kind == egui::StrokeKind::Outside && cell.contains_rect(rs.rect) => Some(rs.stroke.color),
                _ => None,
            })
            .filter(|c| [t.ring_active, t.ring_selected].contains(c))
            .collect()
    };
    assert_eq!(rings(&mut h, first), [t.ring_active], "the active photo is marked");
    assert!(rings(&mut h, second).is_empty(), "only the active photo is selected");
    // Select All: the other photos are selected too, the first stays active
    let r = h.request("engine.execute", json!({"command": "library.selectAll"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.active().map(|p| p.0), Some(first));
    assert_eq!(rings(&mut h, first), [t.ring_active], "the active photo keeps its own mark");
    assert_eq!(rings(&mut h, second), [t.ring_selected], "a selected photo that is not the active one looks selected");
    // back to one photo; then what a ⌘-click on a filmstrip cell runs (toggle) adds the second
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(rings(&mut h, second).is_empty(), "back to one selected photo");
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [second], "mode": "toggle"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(rings(&mut h, second).len(), 1, "the added photo is marked");
}

/// One notch of a mouse wheel (a line).
fn notch(h: &mut Headless, dy: f32) {
    h.events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, dy),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
}

/// A tall Edit panel used to rebuild every slider in the dock's measuring pass, even when only the grid moved.
#[test]
fn docked_edit_sliders_replay_while_the_grid_scrolls() {
    use crate::widgets::slider_builds;

    let initial = slider_builds();
    let mut h = demo("photoGrid");
    h.app.ui.open_sections = ["light", "color", "effects", "detail", "optics", "lensBlur", "calibration"].map(String::from).to_vec();
    let result = h.request("ui.set", json!({"right": "edit"}), T);
    assert_eq!(result["ok"], true, "{result}");
    assert!(h.settle(SETTLE));
    let settled = slider_builds();
    assert!(settled > initial, "Edit built no sliders");
    let panel = widget(&h, "panel:right_panel");
    let point = widget(&h, "grid:scroll").center();
    assert!(!panel.contains(point));
    let before = grid_y(&h);
    h.request("ui.move", json!({"x": point.x, "y": point.y}), T);
    notch(&mut h, -1.0);
    // The grid reports its offset when it next draws the scrolled viewport.
    h.step();
    h.step();
    assert!(grid_y(&h) > before, "the grid did not scroll");
    assert_eq!(slider_builds(), settled, "scrolling the grid rebuilt Edit sliders");
    assert!(panel.contains_rect(widget(&h, "slider:light.exposure")));
}

#[test]
fn tools_flyout_fills_the_dock_until_given_a_height() {
    use craft::behavior::dock::Action;
    use egui::accesskit::Role;

    use crate::docking::{Panel, column_rect};

    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.run("ui.dock.reset", json!({})).unwrap();
    app.run("ui.dock", json!({"action": Action::set_iconic(Panel::Tools, true)})).unwrap();
    app.ui = serde_json::from_value(serde_json::to_value(&app.ui).unwrap()).unwrap();
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    assert!(widget_opt(&h, "panel:right_panel").is_none(), "Tools starts collapsed");
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).unwrap();
    let icon = tree.update().nodes.iter().map(|(_, node)| node).find(|node| node.role() == Role::Button && node.label() == Some("Tools"));
    let bounds = icon.and_then(|node| node.bounds()).expect("the collapsed Tools icon has bounds");
    let r = h.request("ui.click", json!({"x": (bounds.x0 + bounds.x1) / 2.0, "y": (bounds.y0 + bounds.y1) / 2.0}), T);
    assert_eq!(r["ok"], true, "{r}");

    let resize_window = |h: &mut Headless, height_delta: f32| {
        h.size.y += height_delta;
        h.step();
        h.step();
    };
    let tools_height = |h: &Headless| widget(h, "panel:right_panel").height();
    let assert_fills_dock = |h: &Headless| {
        let column = column_rect(&h.view.ctx, Panel::Tools).expect("the Tools column is drawn");
        let height = tools_height(h);
        assert!((column.height() - height).abs() < 64.0, "flyout body {height} should fill {column:?} except for its chrome");
    };
    assert_fills_dock(&h);
    let initial = tools_height(&h);
    resize_window(&mut h, 300.0);
    assert_fills_dock(&h);
    let grown = tools_height(&h);
    assert!(grown > initial, "the open flyout grows with the window");
    resize_window(&mut h, -300.0);
    assert_fills_dock(&h);
    assert!(tools_height(&h) < grown, "the open flyout shrinks with the window");

    let requested = 360.0;
    h.app.run("ui.dock", json!({"action": Action::resize_flyout_height(Panel::Tools, Some(requested))})).unwrap();
    h.step();
    h.step();
    let resized = tools_height(&h);
    assert!((requested - resized).abs() < 64.0, "flyout body {resized} should use the requested height except for its chrome");
    resize_window(&mut h, 300.0);
    assert!((tools_height(&h) - resized).abs() < 1.0, "the flyout keeps its explicit height when the window grows");
    resize_window(&mut h, -300.0);
    assert!((tools_height(&h) - resized).abs() < 1.0, "the flyout keeps its explicit height when the window shrinks");
}

/// A mouse wheel notch scrolls the grid a third of its height, as in Lightroom (two rows of six), not the
/// `theme::WHEEL_LINE_POINTS` a side panel scrolls: at big thumbnails that was a quarter of a row. Exactly
/// a third, not whole rows, so the photos don't land where the last ones were, and at once, without a
/// glide that blurs them. A trackpad still scrolls the points it reports.
#[test]
fn a_wheel_notch_scrolls_a_third_of_the_grid() {
    let mut h = demo("photoGrid");
    let view = widget(&h, "grid:scroll");
    h.request("ui.move", json!({"x": view.center().x, "y": view.center().y}), T);
    let y0 = grid_y(&h);
    notch(&mut h, -1.0);
    // at once, no glide: the frame after the notch draws it there
    h.step();
    h.step();
    let moved = grid_y(&h) - y0;
    assert!((moved - view.height() * crate::theme::WHEEL_STRIP_SHARE).abs() < 1.0, "a notch scrolled {moved} of {} points", view.height());
    idle(&mut h, 120);
    assert!((grid_y(&h) - y0 - moved).abs() < 0.5, "and no further: {} after the glide", grid_y(&h) - y0);
    let y1 = grid_y(&h);
    for _ in 0..2 {
        notch(&mut h, -1.0);
    }
    idle(&mut h, 120);
    let moved = grid_y(&h) - y1;
    assert!((moved - 2.0 * view.height() * crate::theme::WHEEL_STRIP_SHARE).abs() < 1.0, "two notches scrolled {moved} of {} points", view.height());
    // back up
    let y2 = grid_y(&h);
    notch(&mut h, 1.0);
    idle(&mut h, 120);
    assert!((y2 - grid_y(&h) - view.height() * crate::theme::WHEEL_STRIP_SHARE).abs() < 1.0, "a notch up scrolled back a third");
    // a trackpad (points) scrolls what it reports
    let y3 = grid_y(&h);
    h.request("ui.scroll", json!({"dy": -60.0}), T);
    idle(&mut h, 120);
    assert!((grid_y(&h) - y3 - 60.0).abs() < 1.0, "a 60-point trackpad scroll moved {}", grid_y(&h) - y3);
}

/// The same in the filmstrip: a notch scrolls it sideways by a third of its width (about five photos).
#[test]
fn a_wheel_notch_scrolls_a_third_of_the_filmstrip() {
    let mut h = demo("detail");
    let strip = widget(&h, "filmstrip");
    h.request("ui.move", json!({"x": strip.center().x, "y": strip.center().y}), T);
    let x0 = film_x(&h);
    notch(&mut h, -1.0);
    idle(&mut h, 120);
    let moved = film_x(&h) - x0;
    assert!((moved - strip.width() * crate::theme::WHEEL_STRIP_SHARE).abs() < 1.0, "a notch scrolled {moved} of {} points", strip.width());
}

/// Where the active photo's thumbnail is drawn, if it is drawn at all (the grid also draws a screen of
/// photos above and below the view, so callers check it against the `grid:scroll` widget).
fn active_thumb(h: &Headless) -> Option<egui::Rect> {
    let id = h.app.session.active()?.0;
    h.app.widgets.iter().find(|(w, _)| *w == format!("thumb:{id}")).map(|(_, r)| *r)
}

fn execute(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

/// A photo in the middle of the library, selected and scrolled to, under a random order.
fn shuffled_halfway(view: &str) -> Headless {
    let mut h = demo(view);
    execute(&mut h, "library.sort", json!({"key": "random", "seed": 7}));
    let ids = h.app.session.visible_cloned();
    execute(&mut h, "library.select", json!({"ids": [ids[ids.len() / 2].0]}));
    idle(&mut h, 60);
    h
}

/// Given the active photo is on screen / When the person reshuffles or picks another sort / Then the grid
/// keeps it on screen, instead of leaving the scroll position where the photo no longer is.
#[test]
fn a_new_order_keeps_the_active_photo_in_sight_in_the_grid() {
    let mut h = shuffled_halfway("photoGrid");
    let canvas = widget(&h, "grid:scroll");
    assert!(grid_y(&h) > 600.0, "the grid is scrolled to a photo halfway down ({})", grid_y(&h));
    let active = h.app.session.active();
    assert!(active_thumb(&h).is_some_and(|r| r.intersects(canvas)), "the photo starts on screen");
    let place = |h: &mut Headless| {
        let active = h.app.session.active();
        h.app.session.visible_cloned().iter().position(|id| Some(*id) == active)
    };
    let mut moved = 0;
    for seed in [11, 12, 13, 14] {
        let before = place(&mut h);
        execute(&mut h, "library.shuffle", json!({"seed": seed}));
        idle(&mut h, 60);
        moved += usize::from(place(&mut h) != before);
        assert_eq!(h.app.session.active(), active, "the shuffle keeps the active photo");
        let cell = active_thumb(&h).expect("the active photo is drawn");
        assert!(cell.intersects(canvas), "seed {seed}: the active photo is off screen ({cell:?} vs {canvas:?})");
    }
    assert!(moved >= 3, "the shuffles really moved the photo ({moved} of 4)");
    // another sort key and a flipped direction do the same
    for params in [json!({"key": "fileName", "ascending": true}), json!({"ascending": false}), json!({"key": "captureDate"})] {
        execute(&mut h, "library.sort", params.clone());
        idle(&mut h, 60);
        let cell = active_thumb(&h).expect("the active photo is drawn");
        assert!(cell.intersects(canvas), "{params}: the active photo is off screen ({cell:?} vs {canvas:?})");
    }
}

/// When the active photo was not on screen (the person scrolled away) the new order starts at the top: its
/// first photos are what they want to see, not wherever the old scroll position falls in a new order.
#[test]
fn a_new_order_starts_at_the_top_when_the_active_photo_was_off_screen() {
    let mut h = demo("photoGrid");
    let canvas = widget(&h, "grid:scroll");
    h.request("ui.move", json!({"x": canvas.center().x, "y": canvas.center().y}), T);
    for _ in 0..4 {
        h.request("ui.scroll", json!({"dy": -300.0}), T);
    }
    idle(&mut h, 60);
    assert!(grid_y(&h) > 600.0, "scrolled away from the active (first) photo ({})", grid_y(&h));
    assert!(!active_thumb(&h).is_some_and(|r| r.intersects(canvas)), "the active photo is off screen");
    execute(&mut h, "library.shuffle", json!({}));
    idle(&mut h, 60);
    assert_eq!(grid_y(&h), 0.0, "a new order starts at the top");
    // no active photo: the same
    let mut h = demo("photoGrid");
    h.request("ui.move", json!({"x": canvas.center().x, "y": canvas.center().y}), T);
    h.request("ui.scroll", json!({"dy": -900.0}), T);
    execute(&mut h, "library.select", json!({"ids": []}));
    idle(&mut h, 60);
    assert!(grid_y(&h) > 0.0);
    execute(&mut h, "library.sort", json!({"key": "fileName"}));
    idle(&mut h, 60);
    assert_eq!(grid_y(&h), 0.0, "no active photo: from the top");
}

/// Edits that reorder the view under the sort the person chose (a rating under a rating sort) never move
/// the scroll position: only a new order asked for does (issue #11).
#[test]
fn an_edit_that_reorders_the_view_does_not_move_the_grid() {
    let mut h = demo("photoGrid");
    execute(&mut h, "library.sort", json!({"key": "rating", "ascending": true}));
    let ids = h.app.session.visible_cloned();
    execute(&mut h, "library.select", json!({"ids": [ids[ids.len() / 2].0]}));
    idle(&mut h, 60);
    let canvas = widget(&h, "grid:scroll");
    h.request("ui.move", json!({"x": canvas.center().x, "y": canvas.center().y}), T);
    h.request("ui.scroll", json!({"dy": -200.0}), T);
    idle(&mut h, 60);
    let y = grid_y(&h);
    assert!(y > 600.0, "the person scrolled somewhere ({y})");
    let active = h.app.session.active().expect("active photo");
    let before = h.app.session.visible_cloned().iter().position(|id| *id == active);
    let rating = h.app.session.catalog.photo(active).map_or(0, |p| p.rating);
    execute(&mut h, "photo.rate", json!({"rating": (rating + 3) % 6}));
    idle(&mut h, 60);
    assert_ne!(h.app.session.visible_cloned().iter().position(|id| *id == active), before, "the rating moved the photo in the order");
    assert_eq!(grid_y(&h), y, "an edit moved the grid");
}

/// Another date grouping lays the photos out again (their day headers come and go): that is the person's
/// choice too, so the active photo stays in view instead of ending up wherever the old scroll position falls.
/// A name sort has no date headers, so grouping changes nothing there and the scroll position stays.
#[test]
fn changing_the_date_grouping_keeps_the_active_photo_in_sight() {
    let mut h = demo("photoGrid");
    let ids = h.app.session.visible_cloned();
    execute(&mut h, "library.select", json!({"ids": [ids[ids.len() / 2].0]}));
    idle(&mut h, 60);
    let canvas = widget(&h, "grid:scroll");
    assert!(grid_y(&h) > 600.0);
    for group in ["none", "month", "day"] {
        execute(&mut h, "library.sort", json!({"group": group}));
        idle(&mut h, 60);
        let cell = active_thumb(&h).expect("the active photo is drawn");
        assert!(cell.intersects(canvas), "{group}: the active photo is off screen ({cell:?} vs {canvas:?})");
    }
    execute(&mut h, "library.sort", json!({"key": "fileName"}));
    idle(&mut h, 60);
    let y = grid_y(&h);
    h.request("ui.move", json!({"x": canvas.center().x, "y": canvas.center().y}), T);
    h.request("ui.scroll", json!({"dy": -200.0}), T);
    idle(&mut h, 60);
    let y2 = grid_y(&h);
    assert!(y2 > y, "the person scrolled ({y} → {y2})");
    execute(&mut h, "library.sort", json!({"group": "year"}));
    idle(&mut h, 60);
    assert_eq!(grid_y(&h), y2, "a name sort has no headers: the scroll position is the user's");
}

/// The filmstrip follows a new order to the active photo, wherever it lands.
#[test]
fn a_new_order_brings_the_active_photo_into_the_filmstrip() {
    let mut h = shuffled_halfway("detail");
    let active = h.app.session.active().expect("active photo").0;
    let in_view = |h: &Headless| widget_opt(h, &format!("film:{active}")).is_some_and(|c| c.left() >= 0.0 && c.right() <= 1200.0);
    assert!(in_view(&h), "the photo starts in view");
    let mut moved = 0;
    for seed in [21, 22, 23, 24] {
        let x = film_x(&h);
        execute(&mut h, "library.shuffle", json!({"seed": seed}));
        idle(&mut h, 60);
        moved += usize::from(film_x(&h) != x);
        assert!(in_view(&h), "seed {seed}: the active photo is out of the filmstrip's view");
    }
    assert!(moved >= 3, "the strip followed the photo ({moved} of 4)");
}

fn widget_opt(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// A new order right after a scroll to the active photo, while egui's scroll still glides there, counts the
/// photo as on screen: the grid follows it instead of starting over at the top.
#[test]
fn a_new_order_during_the_glide_to_the_active_photo_still_follows_it() {
    let mut h = demo("photoGrid");
    execute(&mut h, "library.sort", json!({"key": "random", "seed": 7}));
    idle(&mut h, 30);
    let ids = h.app.session.visible_cloned();
    execute(&mut h, "library.select", json!({"ids": [ids[ids.len() / 2].0]}));
    h.step();
    h.step();
    execute(&mut h, "library.shuffle", json!({"seed": 11}));
    idle(&mut h, 60);
    let view = widget(&h, "grid:scroll");
    let cell = active_thumb(&h).expect("the active photo is drawn");
    assert!(grid_y(&h) > 0.0, "the grid went to the top ({})", grid_y(&h));
    assert!(cell.intersects(view), "the active photo is off screen ({cell:?} vs {view:?})");
}
