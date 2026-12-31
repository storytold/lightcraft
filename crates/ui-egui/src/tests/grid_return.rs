//! Headless tests of the way back to the grid: a photo opened from Square Grid goes back to Square
//! Grid (Esc, G), not to Photo Grid, and the "Grid" startup view opens the grid last on show.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::{StartupView, ViewMode};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn square_grid() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.step();
    assert!(h.app.run("view.squareGrid", json!({})).is_ok());
    h.step();
    h
}

fn open_photo_then(h: &mut Headless, key: &str) -> ViewMode {
    assert!(h.app.run("view.detail", json!({})).is_ok());
    h.step();
    let r = h.request("ui.key", json!({"key": key}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.app.ui.view
}

#[test]
fn a_photo_opened_from_the_square_grid_goes_back_to_it() {
    let mut h = square_grid();
    assert_eq!(open_photo_then(&mut h, "Escape"), ViewMode::SquareGrid, "Esc");
    assert_eq!(open_photo_then(&mut h, "G"), ViewMode::SquareGrid, "G");
    // the Photo Grid is remembered the same way
    assert!(h.app.run("view.photoGrid", json!({})).is_ok());
    h.step();
    assert_eq!(open_photo_then(&mut h, "Escape"), ViewMode::PhotoGrid, "Esc after Photo Grid");
}

#[test]
fn the_grid_startup_view_opens_the_grid_last_on_show() {
    let mut h = square_grid();
    assert!(h.app.run("view.detail", json!({})).is_ok());
    let mut saved = h.app.ui.clone();
    saved.settings.startup_view = StartupView::Grid;
    let text = serde_json::to_string(&saved).unwrap();
    let restored: crate::state::UiState = serde_json::from_str(&text).unwrap();
    assert_eq!(restored.sanitized().view, ViewMode::SquareGrid);
}
