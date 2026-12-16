//! A click on a photo in the grid, or a double click on a sidebar row, hands the keyboard to the photos: a sidebar row
//! that a press focused gives the focus up, so the arrow keys then move between photos instead of through the list.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in the photo grid, its sidebar shown, after a press on its All Photos row (which focuses it).
fn grid_after_a_sidebar_press() -> Headless {
    let services = Services { png: None, local_places: Some(Vec::new()), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "source:all"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_some(), "the press focused the sidebar row");
    // half a second of frames, so egui does not count the photo's clicks as more of the row's
    for _ in 0..30 {
        h.step();
    }
    h
}

fn photos(h: &mut Headless) -> Vec<lightcraft_catalog::PhotoId> {
    h.app.session.visible().to_vec()
}

fn arrow_right(h: &mut Headless) {
    let r = h.request("ui.key", json!({"key": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// A double click on a photo in the grid opens it, and → then goes on to the next photo, not down the sidebar.
#[test]
fn after_a_double_click_in_the_grid_the_arrows_move_between_photos() {
    let mut h = grid_after_a_sidebar_press();
    let ids = photos(&mut h);
    assert!(ids.len() > 2, "the demo library has photos to step through");
    let r = h.request("ui.clickWidget", json!({"id": format!("thumb:{}", ids[0].0), "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(ids[0])), "the double click opened the photo");
    assert!(craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_none(), "the sidebar row gave up the focus");
    arrow_right(&mut h);
    assert_ne!(h.app.session.active(), Some(ids[0]), "→ moved on to another photo");
}

/// A double click on a sidebar row goes to its photos: the row gives up the focus it took on the press, and →
/// then moves to the next photo rather than down the list.
#[test]
fn after_a_double_click_on_a_sidebar_row_the_arrows_move_between_photos() {
    let mut h = grid_after_a_sidebar_press();
    let ids = photos(&mut h);
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0].0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "source:all", "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_none(), "the sidebar row gave up the focus");
    let before = h.app.session.active();
    arrow_right(&mut h);
    assert_ne!(h.app.session.active(), before, "→ moved on to another photo");
}
