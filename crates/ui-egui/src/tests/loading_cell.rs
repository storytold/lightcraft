//! A grid cell whose thumbnail is still on its way says so, quietly, and differs from one whose file
//! can't be read (which wears the failure mark): until the failure is known the two were the same plain skeleton.
//! The cue is still (nothing to stop for a Reduce motion setting) and drawn from the theme's own colors.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_engine::Session;

use crate::headless::{Headless, RenderGate};
use crate::render::Slot;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const SETTLE: Duration = Duration::from_secs(60);

/// Twelve photos whose files are not there, with every thumbnail render held until the returned gate
/// opens, and then failed (as an unreadable file's would): the cells are loading, then unreadable, at
/// the test's say.
fn app_with_held_thumbnails(view: ViewMode) -> (Headless, Rc<Cell<bool>>) {
    app_with_held_files(view, "jpg", "JPEG")
}

/// [`app_with_held_thumbnails`] for files of another kind (`extension` and catalog `format`).
fn app_with_held_files(view: ViewMode, extension: &str, format: &str) -> (Headless, Rc<Cell<bool>>) {
    held_app(view, extension, format, false)
}

/// Twelve unedited raws whose camera previews can't be read: an unedited raw asks for its embedded preview
/// alone (`Slot::ThumbQuick`) and never for `Slot::Thumb`, and that request fails on its own (it is not held).
fn app_with_held_raws(view: ViewMode) -> (Headless, Rc<Cell<bool>>) {
    held_app(view, "raf", "RAW", true)
}

fn held_app(view: ViewMode, extension: &str, format: &str, raw: bool) -> (Headless, Rc<Cell<bool>>) {
    let mut s = Session::new();
    if raw {
        s.media.preview_loader = Some(std::sync::Arc::new(|_, _| None));
    }
    for i in 0..12u64 {
        let name = format!("IMG_{i:03}.{extension}");
        let path = format!("/lightcraft-loading-cell-test/{name}");
        let mut p = Photo::new(PhotoId(i + 1), Source::File { path }, &name, format, 6000, 4000, "2026-01-01T00:00:00");
        if raw {
            p.kind = lightcraft_catalog::MediaKind::Raw;
            p.develop = std::sync::Arc::new(p.camera_defaults());
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    h.app.ui.thumb_size = 160.0;
    h.app.ui.view = view;
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(RenderGate::failing(open.clone(), |s| matches!(s, Slot::Thumb(_) | Slot::ThumbQuick(_)))));
    (h, open)
}

fn ids(h: &Headless, prefix: &str) -> Vec<String> {
    h.app.widgets.iter().filter(|(w, _)| w.starts_with(prefix)).map(|(w, _)| w.clone()).collect()
}

/// How many of the last frame's accessibility nodes have a name that says a thumbnail is loading.
fn spoken_loading(h: &Headless) -> usize {
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    tree.nodes.iter().filter(|(_, n)| n.label().is_some_and(|l| l.ends_with(", Thumbnail loading"))).count()
}

/// How many of the last frame's accessibility nodes have a name that says the photo can't be opened (a filmstrip tile).
fn spoken_unopenable(h: &Headless) -> usize {
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    tree.nodes.iter().filter(|(_, n)| n.label().is_some_and(|l| l.contains("This photo can't be opened"))).count()
}

/// How many of the last frame's accessibility nodes are a failure mark's text, which ends in the error the held render
/// failed with (the files are missing, so the headline says the original is offline rather than "can't be opened").
fn spoken_failure_marks(h: &Headless) -> usize {
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    tree.nodes.iter().filter(|(_, n)| n.value().is_some_and(|v| v.ends_with("no decoder for this raw"))).count()
}

/// Frames until the grid has its cells.
fn first_grid_frame(h: &mut Headless) {
    for _ in 0..20 {
        h.step();
        if !ids(h, "thumb:").is_empty() {
            return;
        }
    }
    panic!("the grid was never drawn");
}

/// Given a grid whose thumbnails have not arrived, when a frame is drawn, then each cell carries the loading cue; and once the
/// files turn out unreadable the cue is gone and the cells say so instead.
#[test]
fn a_cell_still_loading_differs_from_one_that_failed() {
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
        let (mut h, open) = app_with_held_thumbnails(view);
        h.view.ctx.enable_accesskit();
        first_grid_frame(&mut h);
        let loading = ids(&h, "badge:loading:");
        assert!(loading.len() >= 6, "{view:?}: the cells on screen are loading: {loading:?}");
        assert!(ids(&h, "badge:failed:").is_empty(), "{view:?}: none of them has failed yet");
        // the cue is painted only: each loading cell's accessible name says it too
        assert!(spoken_loading(&h) >= loading.len(), "{view:?}: {} cells say they are loading", spoken_loading(&h));

        open.set(true);
        assert!(h.settle(SETTLE));
        h.step();
        assert!(ids(&h, "badge:loading:").is_empty(), "{view:?}: the cue goes once the failure is known: {:?}", ids(&h, "badge:loading:"));
        let failed = ids(&h, "badge:failed:");
        assert!(!failed.is_empty(), "{view:?}: an unreadable cell says so");
        assert_eq!(spoken_loading(&h), 0, "{view:?}: no cell says it is loading once the failure is known");
        // the failure mark is painted too: its accessible name gives the reason once the loading text is gone
        assert!(spoken_failure_marks(&h) >= failed.len(), "{view:?}: {} failure marks explain themselves", spoken_failure_marks(&h));
    }
}

/// The cue sits inside its cell's placeholder, small and centered.
#[test]
fn the_loading_cue_is_a_small_mark_in_the_middle_of_the_cell() {
    let (mut h, _open) = app_with_held_thumbnails(ViewMode::SquareGrid);
    first_grid_frame(&mut h);
    let cell = |id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap();
    let id = ids(&h, "badge:loading:").remove(0);
    let photo = id.trim_start_matches("badge:loading:");
    let cue = cell(&id);
    let thumb = cell(&format!("thumb:{photo}"));
    assert!(thumb.contains_rect(cue), "{cue:?} in {thumb:?}");
    assert!(cue.width() < thumb.width() / 3.0 && cue.height() < thumb.height() / 3.0, "quiet: {cue:?} in {thumb:?}");
    assert!((cue.center() - thumb.center()).length() < 14.0, "centered: {cue:?} in {thumb:?}");
}

/// The filmstrip's tiles tell loading from unreadable the same way.
#[test]
fn the_filmstrip_tells_loading_from_unreadable_too() {
    let (mut h, open) = app_with_held_thumbnails(ViewMode::PhotoGrid);
    let r = h.request("ui.set", serde_json::json!({"view": "detail"}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    h.view.ctx.enable_accesskit();
    h.step();
    let loading = ids(&h, "film:badge:loading:");
    assert!(!loading.is_empty(), "the tiles are loading: {:?}", ids(&h, "film:"));
    // grid cells behind the loupe are not drawn: these are the filmstrip's tiles saying it
    assert!(spoken_loading(&h) >= loading.len(), "{} tiles say they are loading", spoken_loading(&h));
    open.set(true);
    assert!(h.settle(SETTLE));
    h.step();
    assert!(ids(&h, "film:badge:loading:").is_empty(), "gone once the failure is known");
    assert!(!ids(&h, "film:failed:").is_empty(), "an unreadable tile says so");
    assert_eq!(spoken_loading(&h), 0, "no tile says it is loading once the failure is known");
}

/// The second window's grid paints the same cue, so its tiles' accessible names say it too, and stop once the
/// failure is known.
#[test]
fn the_second_windows_grid_says_a_thumbnail_is_loading() {
    let (mut h, open) = app_with_held_thumbnails(ViewMode::PhotoGrid);
    h.view.ctx.enable_accesskit();
    first_grid_frame(&mut h);
    let main = spoken_loading(&h);
    let r = h.request("engine.execute", serde_json::json!({"command": "view.secondWindow", "params": {"view": "grid"}}), Duration::ZERO);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    // (the tiles painted: one scrolled out of the window shows no cue and says nothing of it)
    let painted = h.app.renderer.second_grid.len();
    assert!(painted > 0, "the second window's grid is drawn: {:?}", ids(&h, crate::panels::second::PHOTO_WIDGET_PREFIX));
    assert_eq!(spoken_loading(&h) - main, painted, "every painted tile says it is loading");
    open.set(true);
    assert!(h.settle(SETTLE));
    h.step();
    assert_eq!(spoken_loading(&h), 0, "no tile says it is loading once the failure is known");
}

/// An unedited raw asks only for its embedded preview, so a preview that can't be read is the tile's whole
/// failure: the loading dots go, the failure mark is drawn and the tile is announced as unopenable, though
/// the full thumbnail was never asked for.
#[test]
fn a_raw_whose_embedded_preview_fails_is_unreadable_in_the_filmstrip() {
    let (mut h, _open) = app_with_held_raws(ViewMode::PhotoGrid);
    let r = h.request("ui.set", serde_json::json!({"view": "detail"}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    h.view.ctx.enable_accesskit();
    assert!(h.settle(SETTLE));
    h.step();
    let failed = ids(&h, "film:failed:");
    assert!(!failed.is_empty(), "an unreadable raw's tile wears the failure mark");
    assert!(ids(&h, "film:badge:loading:").is_empty(), "the dots are gone: {:?}", ids(&h, "film:badge:loading:"));
    for i in 1..=12u64 {
        let id = PhotoId(i);
        assert!(
            h.app.renderer.failure(Slot::Thumb(id)).is_none() && !h.app.renderer.is_pending(Slot::Thumb(id)),
            "{id:?}: the full thumbnail was never asked for"
        );
    }
    for w in &failed {
        let id = PhotoId(w.trim_start_matches("film:failed:").parse().unwrap());
        assert!(h.app.renderer.failure(Slot::ThumbQuick(id)).is_some(), "{id:?}: the embedded preview failed");
    }
    assert_eq!(spoken_loading(&h), 0, "no tile says it is loading");
    assert!(spoken_unopenable(&h) >= failed.len(), "{} tiles are announced as unopenable", spoken_unopenable(&h));
}

/// A failure left by an earlier request is not this tile's verdict: the filmstrip asks for its
/// thumbnail before it reads the failure, so its first frame says loading, not the failure mark.
#[test]
fn a_filmstrip_tile_asks_for_its_thumbnail_before_it_reads_an_old_failure() {
    let (mut h, _open) = app_with_held_thumbnails(ViewMode::Detail);
    for i in 1..=12u64 {
        h.app.renderer.record_failure_for_test(Slot::ThumbQuick(PhotoId(i)), PhotoId(i));
    }
    // the first frame that draws the strip: nothing was asked for yet
    let mut drawn = false;
    for _ in 0..20 {
        h.step();
        if !ids(&h, "film:").is_empty() {
            drawn = true;
            break;
        }
    }
    assert!(drawn, "the strip is drawn");
    assert!(ids(&h, "film:failed:").is_empty(), "no tile says it can't be opened on an old failure: {:?}", ids(&h, "film:failed:"));
}

/// The smallest square cells still hold the cue: its size is judged against the cell, and the cue
/// itself must fit the placeholder left inside it.
#[test]
fn the_smallest_square_cells_still_show_the_loading_cue() {
    let (mut h, _open) = app_with_held_thumbnails(ViewMode::SquareGrid);
    h.app.ui.thumb_size = crate::state::THUMB_SIZE_MIN;
    first_grid_frame(&mut h);
    let cues = ids(&h, "badge:loading:");
    assert!(!cues.is_empty(), "the cells on screen are loading and say so: {:?}", ids(&h, "thumb:"));
    for id in cues {
        let photo = id.trim_start_matches("badge:loading:");
        let cue = h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| *r).unwrap();
        let cell = h.app.widgets.iter().find(|(w, _)| *w == format!("thumb:{photo}")).map(|(_, r)| *r).unwrap();
        assert!(cell.contains_rect(cue), "{cue:?} in {cell:?}");
    }
}

/// No thumbnail job is ever asked for a video (the image decoders can't read one), so its placeholder is not
/// "on its way": it stays the plain skeleton it was, in both grids and the filmstrip, before and after the
/// renders are let through.
#[test]
fn a_video_placeholder_never_shows_the_loading_cue() {
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
        let (mut h, open) = app_with_held_files(view, "mp4", "MP4");
        first_grid_frame(&mut h);
        assert!(ids(&h, "badge:loading:").is_empty(), "{view:?}: a video has no thumbnail coming: {:?}", ids(&h, "badge:loading:"));
        open.set(true);
        assert!(h.settle(SETTLE));
        assert!(ids(&h, "badge:loading:").is_empty(), "{view:?}: {:?}", ids(&h, "badge:loading:"));
        assert!(ids(&h, "badge:failed:").is_empty(), "{view:?}: nothing failed: a video is never read as an image");
    }
    let (mut h, _open) = app_with_held_files(ViewMode::PhotoGrid, "mp4", "MP4");
    let r = h.request("ui.set", serde_json::json!({"view": "detail"}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(!ids(&h, "film:").is_empty(), "the strip is drawn");
    assert!(ids(&h, "film:badge:loading:").is_empty(), "the filmstrip's video tiles stay plain: {:?}", ids(&h, "film:badge:loading:"));
}
