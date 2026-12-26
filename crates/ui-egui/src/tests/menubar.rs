//! #189: the in-window menu bar's menus and submenus stay below the bar. On a short window a
//! tall menu (Photo) used to be slid up over the bar by egui, hiding the menu titles, and the
//! pointer left on the title then opened the first row's submenu by itself.

use crate::headless::Headless;
use crate::{LightcraftApp, Services};
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_secs(10);

fn app(size: [f32; 2]) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The scroll viewport clips a menu row independently of the popup's outer rectangle, which
/// also contains its scroll arrows. This is the portion a real pointer can reach.
fn visible_rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    let hit = h.app.widget_hits.iter().rev().find(|(w, _)| w == id)?.1;
    Some(h.view.ctx.layer_transform_to_global(hit.layer_id).map_or(hit.interact_rect, |t| t * hit.interact_rect))
}

fn widgets_with(h: &Headless, prefix: &str) -> Vec<(String, egui::Rect)> {
    h.app.widgets.iter().filter(|(w, _)| w.starts_with(prefix)).cloned().collect()
}

/// The open level `id` hangs below every menu title and ends inside the window.
fn check_bar_clear(h: &Headless, id: &str, what: &str) {
    let level = widget(h, id).unwrap_or_else(|| panic!("{what}: no {id} on screen"));
    let titles = widgets_with(h, "menu:");
    assert!(!titles.is_empty(), "{what}: no menu titles");
    let bar_bottom = titles.iter().map(|(_, r)| r.bottom()).fold(f32::MIN, f32::max);
    assert!(level.top() >= bar_bottom - 0.5, "{what}: {id} {level:?} starts above the bar's bottom {bar_bottom}");
    assert!(level.bottom() <= h.size.y + 0.5, "{what}: {id} {level:?} runs past the window's bottom {}", h.size.y);
    for (title, r) in &titles {
        assert!(!level.intersects(*r), "{what}: {id} {level:?} covers {title} {r:?}");
    }
}

#[test]
fn no_menu_or_submenu_covers_the_menu_bar() {
    // The reporter's 1280 × 720 display less the title bar, and a shorter window where even a
    // scrolled menu's submenus must open upward.
    let sizes = [[1280.0, 703.0], [1160.0, 560.0]];
    let mut submenus = 0;
    let mut scrolled_menus = 0;
    for size in sizes {
        for top in ["Photo", "File", "View"] {
            let what = format!("{size:?} {top}");
            let mut h = app(size);
            assert!(widget(&h, "menu-level:1").is_none(), "{what}: a menu is open before any click");
            let r = h.request("ui.clickWidget", json!({"id": format!("menu:{top}")}), T);
            assert_eq!(r["ok"], true, "{what}: {r}");
            h.settle(SETTLE);
            check_bar_clear(&h, "menu-level:1", &what);
            // Hover each submenu row in view, top to bottom: rows low in the menu open upward.
            let mut level = widget(&h, "menu-level:1").unwrap_or_else(|| panic!("{what}: menu"));
            // A menu taller than the window scrolls. Scroll it so a submenu row lands near the viewport's edge: the
            // menu keeps its rows whole between the scroll strips, so no row is shown cut at the edge.
            if let Some((_, row)) = widgets_with(&h, "menusub:").into_iter().find(|(_, r)| r.top() >= level.bottom()) {
                scrolled_menus += 1;
                let at = level.center();
                let r = h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
                assert_eq!(r["ok"], true, "{what}: {r}");
                h.settle(SETTLE);
                // The reported level includes the bottom scroll strip; put the row's centre slightly
                // above its bottom edge, not beyond the popup where the row may be unreachable.
                let target = level.bottom() - 12.0;
                let r = h.request("ui.scroll", json!({"dx": 0, "dy": target - row.center().y}), T);
                assert_eq!(r["ok"], true, "{what}: {r}");
                h.settle(SETTLE);
                level = widget(&h, "menu-level:1").unwrap_or_else(|| panic!("{what}: menu after scrolling"));
                check_bar_clear(&h, "menu-level:1", &what);
            }
            let rows: Vec<String> = widgets_with(&h, "menusub:")
                .into_iter()
                .filter(|(id, rect)| rect.intersects(level) && visible_rect(&h, id).is_some_and(|visible| visible.is_positive()))
                .map(|(id, _)| id)
                .collect();
            for row in rows {
                let full = widget(&h, &row).unwrap_or_else(|| panic!("{what}: no {row}"));
                let visible = visible_rect(&h, &row).unwrap_or_else(|| panic!("{what}: no hit area for {row}"));
                assert!(full.is_positive() && visible.is_positive(), "{what}: {row} has no visible portion");
                let at = visible.center();
                assert!(
                    visible.contains(full.center()),
                    "{what}: a reachable row is shown whole enough to have its centre in view: {row} {visible:?} of {full:?}"
                );
                let fx = (at.x - full.left()) / full.width();
                let fy = (at.y - full.top()) / full.height();
                let r = h.request("ui.hoverWidget", json!({"id": row, "fx": fx, "fy": fy}), T);
                assert_eq!(r["ok"], true, "{what}: {r}");
                h.settle(SETTLE);
                if widget(&h, "menu-level:2").is_none() {
                    continue;
                }
                submenus += 1;
                check_bar_clear(&h, "menu-level:2", &format!("{what} › {row}"));
            }
        }
    }
    assert!(submenus >= 6, "opened {submenus} submenus");
    assert!(scrolled_menus > 0, "exercise a menu that scrolls");
}

#[test]
fn a_tall_menu_scrolls_instead_of_growing_past_the_window() {
    let mut h = app([1160.0, 420.0]);
    let r = h.request("ui.clickWidget", json!({"id": "menu:Photo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    check_bar_clear(&h, "menu-level:1", "420 pt window");
    let level = widget(&h, "menu-level:1").expect("Photo menu");
    // Not every row fits: some are scrolled out of view, none drawn outside the menu.
    let rows = widgets_with(&h, "menusub:");
    assert!(!rows.is_empty(), "no submenu rows registered");
    assert!(rows.iter().any(|(_, r)| !level.contains_rect(*r)), "every row fits a 420 pt window: {rows:?}");
}

// ---- top-level menus switch on hover, like native menu bars

/// The title whose menu is open (the open level hangs from its left edge), or none.
fn open_menu(h: &Headless) -> Option<String> {
    let level = widget(h, "menu-level:1")?;
    widgets_with(h, "menu:").into_iter().filter(|(id, _)| id != "menu:all").find(|(_, r)| (r.left() - level.left()).abs() < 12.0).map(|(id, _)| id)
}

fn go(h: &mut Headless, method: &str, id: &str) {
    let r = h.request(method, json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{method} {id}: {r}");
    h.settle(SETTLE);
}

#[test]
fn hovering_another_title_switches_the_open_menu() {
    let mut h = app([1280.0, 703.0]);
    // hovering with no menu open does nothing
    go(&mut h, "ui.hoverWidget", "menu:Edit");
    assert_eq!(open_menu(&h), None);
    go(&mut h, "ui.clickWidget", "menu:File");
    assert_eq!(open_menu(&h).as_deref(), Some("menu:File"));
    for title in ["Edit", "View", "Photo", "Window", "Help", "File"] {
        go(&mut h, "ui.hoverWidget", &format!("menu:{title}"));
        assert_eq!(open_menu(&h), Some(format!("menu:{title}")), "after hovering {title}");
    }
}

#[test]
fn a_click_on_the_title_the_pointer_moved_to_closes_its_menu() {
    let mut h = app([1280.0, 703.0]);
    assert!(h.step_until(SETTLE, |h| widget(h, "menu:Edit").is_some()), "Edit menu title was not registered");
    go(&mut h, "ui.clickWidget", "menu:Edit");
    assert_eq!(open_menu(&h).as_deref(), Some("menu:Edit"));
    // moving off the titles keeps the menu open
    let r = h.request("ui.move", json!({"x": 640.0, "y": 400.0}), T);
    assert_eq!(r["ok"], true);
    h.settle(SETTLE);
    assert_eq!(open_menu(&h).as_deref(), Some("menu:Edit"));
    // the bar switches to another title on the first pointer move onto it
    go(&mut h, "ui.hoverWidget", "menu:View");
    assert_eq!(open_menu(&h).as_deref(), Some("menu:View"));
    // the click moves the pointer to a title already open, so it closes that menu
    go(&mut h, "ui.clickWidget", "menu:View");
    assert_eq!(open_menu(&h), None);
    // with nothing open, a click opens it
    go(&mut h, "ui.clickWidget", "menu:View");
    assert_eq!(open_menu(&h).as_deref(), Some("menu:View"));
}

#[test]
fn click_outside_and_escape_close_the_open_menu() {
    let mut h = app([1280.0, 703.0]);
    go(&mut h, "ui.clickWidget", "menu:File");
    assert!(open_menu(&h).is_some());
    let r = h.request("ui.click", json!({"x": 640.0, "y": 600.0}), T);
    assert_eq!(r["ok"], true);
    h.settle(SETTLE);
    assert_eq!(open_menu(&h), None, "click outside");
    go(&mut h, "ui.clickWidget", "menu:Photo");
    assert!(open_menu(&h).is_some());
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(open_menu(&h), None, "Escape");
}

// ---- a scrolled menu draws no scrollbar over its rows (issue #691)

/// egui's floating scrollbar sat on the rows' right edge, where the shortcut text ends, and in
/// its wide (hovered) state its background hid the last character. With the pointer resting on
/// the menu, no tall narrow rectangle (a bar's handle or track) is painted along the level's
/// right edge, in a menu that scrolls as in one that fits, and the level is as wide in both.
#[test]
fn a_scrolled_menu_draws_no_scrollbar_over_its_shortcuts() {
    let mut widths = Vec::new();
    for (size, scrolls) in [([1600.0, 700.0], true), ([1600.0, 1400.0], false)] {
        let what = format!("{} pt window", size[1]);
        let mut h = app(size);
        go(&mut h, "ui.clickWidget", "menu:View");
        go(&mut h, "ui.hoverWidget", "menu-level:1");
        let level = widget(&h, "menu-level:1").unwrap_or_else(|| panic!("{what}: no View menu"));
        let rows = widgets_with(&h, "menusub:");
        assert!(!rows.is_empty(), "{what}: no submenu rows registered");
        assert_eq!(rows.iter().any(|(_, r)| !level.contains_rect(*r)), scrolls, "{what}: scrolls = {scrolls}, level {level:?}");
        widths.push(level.width());
        // a row's hover highlight spans the level; a separator is one point tall; the ▸ of a
        // submenu row and the text are not rectangles: only a scrollbar is tall and narrow there
        let bars: Vec<egui::Rect> = h
            .view
            .painted_shapes()
            .iter()
            .filter_map(|s| match s {
                egui::epaint::Shape::Rect(r) => Some(r.rect),
                _ => None,
            })
            .filter(|r| r.width() <= 14.0 && r.height() > 30.0 && r.left() >= level.right() - 16.0 && r.right() <= level.right() + 0.5)
            .collect();
        assert!(bars.is_empty(), "{what}: a scrollbar is drawn along the menu's right edge: {bars:?}");
    }
    assert!((widths[0] - widths[1]).abs() < 0.5, "a scrolled menu is as wide as one that fits: {widths:?}");
}
