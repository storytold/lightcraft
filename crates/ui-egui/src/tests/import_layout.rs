//! The import review shows its photos beside its options, and only one thing scrolls under the pointer (#7203).

use std::time::Duration;

use lightcraft_engine::import::ImportCandidate;
use serde_json::json;

use crate::dialogs::import::ImportDialog;
use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// A review of 200 files copied from a camera (the longest options), in a window of `size`.
fn review(size: [f32; 2], thumb: f64) -> Headless {
    let candidates: Vec<ImportCandidate> =
        (0..200).map(|i| ImportCandidate { path: format!("card/IMG_{i:04}.jpg"), format: "JPEG".into(), ..Default::default() }).collect();
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    let mut opts = ImportDialog::new(candidates);
    opts.staged = true;
    opts.set_transfer(true, false);
    h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(opts) });
    h.app.run("view.importThumbSize", json!({"size": thumb})).unwrap();
    for _ in 0..12 {
        h.step();
    }
    h
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    crate::control::widget_rect(&h.app, id).unwrap_or_else(|| panic!("{id} is not shown"))
}

fn scroll_at(h: &mut Headless, at: egui::Pos2) {
    for (method, params) in [("ui.move", json!({"x": at.x, "y": at.y})), ("ui.scroll", json!({"dy": -300.0}))] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    for _ in 0..30 {
        h.step();
    }
}

/// Copying from a camera, the grid shows several rows and fills the dialog's body, at any thumbnail size.
#[test]
fn the_grid_keeps_several_rows_with_every_option_shown() {
    for thumb in [80.0, 116.0, 200.0] {
        let h = review([1400.0, 900.0], thumb);
        let (grid, body) = (rect(&h, "import:grid"), rect(&h, "dialog:body"));
        assert!(grid.height() > 2.0 * (thumb as f32 + 26.0), "thumbnails of {thumb}: the grid is {} tall", grid.height());
        assert!(body.expand(1.0).contains_rect(grid), "{grid:?} in {body:?}");
        assert!(body.bottom() - grid.bottom() < 24.0, "the grid ends where the body does: {grid:?} in {body:?}");
        // (egui paints a warning over two scroll areas that share an id, as the measuring and the real run could)
        assert!(!h.painted_text().iter().any(|t| t.contains("Double use")), "{:?}", h.painted_text());
    }
}

/// Scrolling over the options moves the options and not the photos' column, and scrolling over the photos moves nothing
/// else: the dialog around them has nothing to scroll.
#[test]
fn the_photos_and_the_options_scroll_apart() {
    let mut h = review([1400.0, 560.0], 116.0);
    let (grid, keywords, slider) = (rect(&h, "import:grid"), rect(&h, "field:importKeywords"), rect(&h, "slider:importThumbSize"));
    scroll_at(&mut h, grid.center());
    assert_eq!(rect(&h, "field:importKeywords"), keywords, "the options stay while the photos scroll");
    assert_eq!(rect(&h, "slider:importThumbSize"), slider, "and so does the dialog around them");
    let options = rect(&h, "import:options");
    scroll_at(&mut h, options.center());
    assert!(rect(&h, "field:importKeywords").top() < keywords.top(), "the options scroll");
    assert_eq!((rect(&h, "import:grid"), rect(&h, "slider:importThumbSize")), (grid, slider), "the photos' column stays");
}

/// A window too narrow for two columns stacks them, still with two rows of photos.
#[test]
fn a_narrow_window_stacks_the_options_under_two_rows() {
    let h = review([700.0, 700.0], 116.0);
    assert!(crate::control::widget_rect(&h.app, "import:options").is_none());
    let grid = rect(&h, "import:grid");
    assert!(grid.height() >= 2.0 * (116.0 + 26.0), "{grid:?}");
    assert!(rect(&h, "field:importKeywords").top() > grid.bottom());
}
