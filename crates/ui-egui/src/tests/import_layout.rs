//! The import review is two panes, the photos and the options, that scroll on their own (#7203).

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

/// The gallery and the options each scroll alone, in every window: scrolling one moves nothing of the other, and the
/// dialog around them has nothing to scroll.
#[test]
fn the_photos_and_the_options_scroll_apart_in_every_window() {
    for size in [[1400.0, 560.0], [960.0, 760.0], [700.0, 700.0], [960.0, 480.0]] {
        let mut h = review(size, 116.0);
        let all = |h: &Headless| ["import:grid", "import:options", "slider:importThumbSize", "field:importKeywords"].map(|id| rect(h, id));
        let [grid, options, slider, keywords] = all(&h);
        let body = rect(&h, "dialog:body");
        assert!(body.expand(1.0).contains_rect(grid) && body.expand(1.0).contains_rect(options), "{size:?}: {grid:?}, {options:?} in {body:?}");
        assert!(!grid.intersects(options), "{size:?}: {grid:?} and {options:?}");
        let first = rect(&h, "import:0");
        scroll_at(&mut h, grid.center());
        assert!(crate::control::widget_rect(&h.app, "import:0").is_none_or(|now| now.top() < first.top()), "{size:?}: the photos moved");
        assert_eq!(all(&h), [grid, options, slider, keywords], "{size:?}: only the photos moved");
        scroll_at(&mut h, options.center());
        let [grid2, options2, slider2, keywords2] = all(&h);
        assert_eq!([grid2, options2, slider2], [grid, options, slider], "{size:?}: the panes stay");
        assert!(keywords2.top() < keywords.top(), "{size:?}: the options moved");
    }
}

/// A window too narrow for two columns puts the options below the photos.
#[test]
fn a_narrow_window_puts_the_options_below() {
    let h = review([700.0, 760.0], 116.0);
    let (grid, options) = (rect(&h, "import:grid"), rect(&h, "import:options"));
    assert!(options.top() > grid.bottom() && grid.height() > 116.0 + 26.0, "{grid:?} above {options:?}");
}
