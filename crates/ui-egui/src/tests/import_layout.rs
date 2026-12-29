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

/// The rects of the photo tiles the grid shows, by their automation ids.
fn photo_tiles(h: &Headless) -> Vec<(String, egui::Rect)> {
    (0..200)
        .filter_map(|i| {
            let id = format!("import:{i}");
            crate::control::widget_rect(&h.app, &id).map(|r| (id, r))
        })
        .collect()
}

/// The gallery and the options each scroll alone, in every window: scrolling one moves nothing of the other, and the
/// dialog around them has nothing to scroll.
#[test]
fn the_photos_and_the_options_scroll_apart_in_every_window() {
    for size in [[1400.0, 560.0], [960.0, 760.0], [700.0, 700.0], [960.0, 480.0]] {
        let mut h = review(size, 116.0);
        // (with the batch edits open the options are longer than their pane in every window)
        h.view.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("import-recipe-open"), true));
        for _ in 0..12 {
            h.step();
        }
        let all = |h: &Headless| ["import:grid", "import:options", "slider:importThumbSize", "field:importKeywords"].map(|id| rect(h, id));
        let [grid, options, slider, keywords] = all(&h);
        let body = rect(&h, "dialog:body");
        assert!(body.expand(1.0).contains_rect(grid) && body.expand(1.0).contains_rect(options), "{size:?}: {grid:?}, {options:?} in {body:?}");
        assert!(!grid.intersects(options), "{size:?}: {grid:?} and {options:?}");
        let first = rect(&h, "import:0");
        scroll_at(&mut h, grid.center());
        assert!(crate::control::widget_rect(&h.app, "import:0").is_none_or(|now| now.top() < first.top()), "{size:?}: the photos moved");
        assert_eq!(all(&h), [grid, options, slider, keywords], "{size:?}: only the photos moved");
        // (every tile shown: the first one is out of view after the photos scrolled)
        let tiles = photo_tiles(&h);
        assert!(!tiles.is_empty(), "{size:?}: no photo is shown");
        scroll_at(&mut h, options.center());
        let [grid2, options2, slider2, keywords2] = all(&h);
        assert_eq!([grid2, options2, slider2], [grid, options, slider], "{size:?}: the panes stay");
        assert_eq!(photo_tiles(&h), tiles, "{size:?}: the photos stay");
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

fn options_of(h: &mut Headless) -> &mut ImportDialog {
    let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("no import review") };
    opts
}

/// Long folder names, the longest rows of the options, stay within the narrow options pane, buttons and all.
#[test]
fn long_folder_names_keep_their_buttons_in_the_options_pane() {
    let spaced = "/Users/somebody/Pictures/LightCraft Imports/A rather long folder name for the weekend/Originals";
    // (a path with no space to wrap at)
    let unbroken = "/Users/somebody/Pictures/LightCraft_Imports/A_rather_long_folder_name_for_the_weekend/Originals_of_the_second_camera";
    for (long, size) in [spaced, unbroken].into_iter().flat_map(|long| [[1400.0, 900.0], [960.0, 760.0]].map(|size| (long, size))) {
        let mut h = review(size, 116.0);
        h.app.services.pick_folder = Some(Box::new(|| None));
        let d = options_of(&mut h);
        d.destination = long.into();
        d.backup = long.into();
        d.sources = vec![format!("{long}/a-file-with-a-long-name-from-the-second-camera-of-the-day.jpg")];
        d.trashed = vec![true];
        for _ in 0..12 {
            h.step();
        }
        let pane = rect(&h, "import:options");
        for id in ["button:importDest", "button:importDestReset", "button:importBackup", "button:importBackupClear", "combo:importOnDeleted"] {
            let r = rect(&h, id);
            assert!(r.left() >= pane.left() && r.right() <= pane.right(), "{size:?}: {id} at {r:?}, the pane is {pane:?}");
        }
        for shape in h.view.painted_shapes() {
            let egui::Shape::Text(text) = shape else { continue };
            let r = text.visual_bounding_rect();
            // (the app under the dialog paints text of its own)
            let ours = text.galley.job.text.contains("weekend") || text.galley.job.text.contains("Restore keeps");
            if ours && pane.contains(r.left_center()) {
                assert!(r.right() <= pane.right() + 1.0, "{size:?}: {:?} at {r:?}, the pane is {pane:?}", text.galley.job.text);
            }
        }
    }
}

/// In the smallest window the stacked photos pane still shows a whole tile at the largest thumbnail size.
#[test]
fn a_small_window_shows_a_whole_thumbnail() {
    for thumb in [116.0, 200.0, 320.0] {
        let h = review([900.0, 560.0], thumb);
        let (grid, tile, options) = (rect(&h, "import:grid"), rect(&h, "import:0"), rect(&h, "import:options"));
        assert!(grid.expand(1.0).contains_rect(tile), "{thumb}: {tile:?} in {grid:?}");
        assert!(options.height() > 80.0 && !grid.intersects(options), "{thumb}: {options:?} under {grid:?}");
    }
}

/// However short the window, the photos and their header stay above the options.
#[test]
fn a_short_window_keeps_the_photos_off_the_options() {
    for size in [[700.0, 420.0], [700.0, 340.0], [700.0, 260.0], [700.0, 200.0]] {
        let mut h = review(size, 116.0);
        // two file types, as a camera's RAW + JPEG: one more header row
        let d = options_of(&mut h);
        std::sync::Arc::make_mut(&mut d.candidates).iter_mut().step_by(2).for_each(|c| c.format = "DNG".into());
        for _ in 0..12 {
            h.step();
        }
        let options = rect(&h, "import:options");
        for id in ["button:importAll", "slider:importThumbSize", "import:grid"] {
            // (what takes the pointer: a pane too short for its content cuts it off)
            let Some(hit) = crate::control::widget_hit(&h.app, id) else { continue };
            assert!(
                hit.interact_rect.bottom() <= options.top() + 0.5 || !hit.interact_rect.is_positive(),
                "{size:?}: {id} takes the pointer at {:?}, over {options:?}",
                hit.interact_rect
            );
        }
    }
}

/// Tab into an option below the visible part of a short options pane scrolls the pane to it.
#[test]
fn tab_reveals_the_focused_option_in_a_short_window() {
    let mut h = review([900.0, 560.0], 116.0);
    let id = "button:importRecipeToggle";
    let focused = |h: &Headless| {
        let focus = h.view.ctx.memory(|m| m.focused());
        crate::control::widget_hit(&h.app, id).is_some_and(|hit| focus == Some(hit.id))
    };
    for _ in 0..64 {
        if focused(&h) {
            break;
        }
        let r = h.request("ui.key", json!({"key": "Tab"}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..4 {
            h.step();
        }
    }
    assert!(focused(&h), "Tab never reached {id}");
    for _ in 0..30 {
        h.step();
    }
    let (button, pane) = (rect(&h, id), rect(&h, "import:options"));
    let shown = crate::control::widget_hit(&h.app, id).unwrap().interact_rect;
    assert!(pane.expand(1.0).contains_rect(button) && shown.expand(1.0).contains_rect(button), "{button:?} in {pane:?}, shown {shown:?}");
}

/// Every count the header can show leaves Check All and Uncheck All in the photos pane.
#[test]
fn a_full_header_keeps_its_buttons_in_the_photos_pane() {
    let mut h = review([980.0, 700.0], 116.0);
    let d = options_of(&mut h);
    d.trashed = (0..200).map(|i| i < 40).collect();
    let files = std::sync::Arc::make_mut(&mut d.candidates);
    files.iter_mut().skip(40).take(60).for_each(|c| c.duplicate = Some("path".into()));
    files.iter_mut().skip(100).take(30).for_each(|c| c.duplicate = Some("content".into()));
    for _ in 0..12 {
        h.step();
    }
    let options = rect(&h, "import:options");
    for id in ["button:importAll", "button:importNone"] {
        let r = rect(&h, id);
        assert!(r.right() <= options.left(), "{id} at {r:?} runs under {options:?}");
    }
}
