//! Headless tests of the photo grid on a larger synthetic library (issue #35): unchanged frames
//! reuse the view's date runs, layout and stack index and visit only the rows near the screen,
//! while date headers, scrolling to the active photo, keyboard navigation, stacks and
//! crop/orientation changes keep working.

use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source, Stack, StackId};
use lightcraft_engine::Session;
use serde_json::json;

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(120);
const N: u64 = 3000;

/// `N` photos (missing files: thumbnails fail fast), 40 per capture day, landscape except every
/// fifth; a three-photo stack every 100 photos.
fn library() -> Session {
    let mut s = Session::new();
    for i in 0..N {
        let (w, h) = if i % 5 == 4 { (4000, 6000) } else { (6000, 4000) };
        let path = format!("/lightcraft-grid-test/IMG_{i:05}.jpg");
        let mut p = Photo::new(PhotoId(i + 1), Source::File { path }, &format!("IMG_{i:05}.jpg"), "JPEG", w, h, "2026-01-01T00:00:00");
        let day = i / 40;
        p.captured = Some(format!("2026-{:02}-{:02}T{:02}:00:00", 12 - day / 28, 28 - day % 28, 8 + i % 40 / 4));
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for k in 0..N / 100 {
        let b = k * 100 + 1;
        let stack = Stack { id: StackId(k + 1), photos: vec![PhotoId(b), PhotoId(b + 1), PhotoId(b + 2)], collapsed: false };
        s.catalog.apply(Op::AddStack { stack }).unwrap();
    }
    s
}

fn grid(view: ViewMode) -> Headless {
    let app = LightcraftApp::new(library(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.view = view;
    h.app.ui.thumb_size = 160.0;
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn select(h: &mut Headless, id: PhotoId) {
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// The photo's cell is drawn inside the grid's canvas.
fn on_screen(h: &Headless, id: PhotoId) -> bool {
    let canvas = h.app.canvas_rect.expect("grid drawn");
    widget(h, &format!("thumb:{}", id.0)).is_some_and(|r| canvas.contains_rect(r))
}

/// Unchanged frames build nothing and look only at the cells near the screen.
fn assert_cheap_frames(h: &mut Headless) {
    let before = h.app.caches.grid_stats.clone();
    let frames = 10;
    for _ in 0..frames {
        h.step();
    }
    let s = &h.app.caches.grid_stats;
    assert_eq!(s.frames - before.frames, frames);
    assert_eq!(s.view_builds, before.view_builds, "date runs rebuilt on an unchanged frame");
    assert_eq!(s.layout_builds, before.layout_builds, "layout rebuilt on an unchanged frame");
    assert_eq!(s.stack_index_builds, before.stack_index_builds, "stack index rebuilt on an unchanged frame");
    let per_frame = (s.cells_visited - before.cells_visited) / frames;
    assert!(per_frame > 0 && per_frame < 300, "visited {per_frame} of {N} cells per frame");
}

#[test]
fn unchanged_grid_frames_reuse_the_view_and_visit_only_nearby_rows() {
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
        let mut h = grid(view);
        assert_eq!(h.app.caches.grid_stats.view_builds, 1, "{view:?}");
        assert_eq!(h.app.caches.grid_stats.stack_index_builds, 1, "{view:?}");
        assert_cheap_frames(&mut h);
        // far down the grid too
        let far = h.app.session.visible()[2500];
        select(&mut h, far);
        assert_cheap_frames(&mut h);
    }
}

#[test]
fn grid_headers_selection_scrolling_stacks_and_shape_changes() {
    let mut h = grid(ViewMode::PhotoGrid);
    let vis = h.app.session.visible().to_vec();
    // the newest day's header heads the grid
    assert!(widget(&h, "group:2026-12-28").is_some(), "{:?}", h.app.widgets.iter().filter(|(w, _)| w.starts_with("group:")).collect::<Vec<_>>());
    assert_eq!(h.app.grid_scroll, Some(0.0));
    // selecting a photo far down scrolls the grid to it; its day's header is drawn (pinned or not)
    let target = PhotoId(2001); // the top of a stack, captured on day 50
    let i = vis.iter().position(|x| *x == target).unwrap();
    select(&mut h, target);
    assert!(h.app.grid_scroll.unwrap() > 1000.0, "{:?}", h.app.grid_scroll);
    assert!(on_screen(&h, target), "the active photo is scrolled into view");
    // stacks: the badge on the stack's top and members
    assert!(widget(&h, &format!("stack:{}", target.0)).is_some(), "stack badge drawn");
    assert!(widget(&h, "stack:2002").is_some(), "stack member badge drawn");
    // keyboard: the next photo becomes active and stays in view
    h.request("ui.key", json!({"key": "right"}), T);
    h.settle(SETTLE);
    let next = vis[i + 1];
    assert_eq!(h.app.session.selection.active, Some(next));
    assert!(on_screen(&h, next));
    // the user's scroll position is kept on unchanged frames
    let y = h.app.grid_scroll;
    assert_cheap_frames(&mut h);
    assert_eq!(h.app.grid_scroll, y);
    // rotating a landscape photo re-lays the grid with its new (portrait) shape
    let landscape = vis[i + 2];
    let before = widget(&h, &format!("thumb:{}", landscape.0)).unwrap();
    assert!(before.width() > before.height(), "{before:?}");
    let layouts = h.app.caches.grid_stats.layout_builds;
    let r = h.request("engine.execute", json!({"command": "photo.rotateRight", "params": {"ids": [landscape.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.caches.grid_stats.layout_builds > layouts, "a shape change re-lays the grid");
    let after = widget(&h, &format!("thumb:{}", landscape.0)).unwrap();
    assert!(after.height() > after.width(), "{after:?}");
    assert_cheap_frames(&mut h);
}

/// A develop edit (a Quick Develop click, a slider tick) leaves the list in view as it is: the grid's date runs and
/// stack index aren't rebuilt, nor the layout while no cell's shape changes. A crop or rotation can change a photo's
/// shape: the justified grid lays out again then, and the rotation shows in its rows without the list changing.
#[test]
fn develop_edits_keep_the_grid_view() {
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
        let mut h = grid(view);
        let (generation, _) = h.app.session.visible_shared();
        let before = h.app.caches.grid_stats.clone();
        let id = h.app.session.visible()[10];
        select(&mut h, id);
        for v in [0.5, 1.0] {
            let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": v}}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
        }
        assert_eq!(h.app.session.visible_shared().0, generation, "{view:?}: the list was kept");
        let s = &h.app.caches.grid_stats;
        assert_eq!((s.view_builds, s.stack_index_builds), (before.view_builds, before.stack_index_builds), "{view:?}");
        assert_eq!(s.layout_builds, before.layout_builds, "{view:?}: an exposure changes no cell's shape");
        if view == ViewMode::PhotoGrid {
            let landscape = h.app.session.visible()[12];
            let r = h.request("engine.execute", json!({"command": "photo.rotateRight", "params": {"ids": [landscape.0]}}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
            assert_eq!(h.app.session.visible_shared().0, generation, "a rotation is develop state too");
            let cell = widget(&h, &format!("thumb:{}", landscape.0)).unwrap();
            assert!(cell.height() > cell.width(), "the rotated photo's cell is portrait: {cell:?}");
            assert_as_made_afresh(&mut h, "after a rotation in a kept list");
            assert!(h.app.caches.grid_stats.layout_builds > before.layout_builds, "the rotation lays the grid out again");
        }
        assert_cheap_frames(&mut h);
    }
}

/// A rotation keeps the list, so until the grid is drawn again its justified rows are the old ones: Up / Down
/// don't count a step from them. Square cells have no shape, so their rows stay good.
#[test]
fn up_and_down_count_no_step_from_rows_older_than_a_rotation() {
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
        let mut h = grid(view);
        let id = h.app.session.visible()[12];
        select(&mut h, id);
        assert!(crate::panels::grid::row_move(&mut h.app, true).is_some(), "{view:?}: laid out");
        h.app.session.execute("photo.rotateRight", &json!({})).unwrap();
        let stale = crate::panels::grid::row_move(&mut h.app, true);
        assert_eq!(stale.is_none(), view == ViewMode::PhotoGrid, "{view:?} before the next frame: {stale:?}");
        h.step();
        assert!(crate::panels::grid::row_move(&mut h.app, true).is_some(), "{view:?}: laid out again");
    }
}

/// Exposure edits advance the Missing Photos count without walking the library again.
#[test]
fn develop_edits_move_the_missing_count_on() {
    let mut h = grid(ViewMode::PhotoGrid);
    h.app.ui.left_panel = true;
    h.settle(SETTLE);
    let id = h.app.session.visible()[10];
    select(&mut h, id);
    assert!(h.settle_with_file_checks(SETTLE));
    let walks = h.app.caches.missing.walks();
    let swept = h.app.caches.files_swept.map(|(_, revision, _)| revision);
    for v in [0.5, 1.0, 1.5] {
        let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": v}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let s = &h.app.session;
        assert!(h.app.caches.missing.follows(&s.catalog, s.library_generation(), &s.media.availability), "after exposure {v}");
        assert_eq!(h.app.caches.missing.walks(), walks, "no new walk after exposure {v}");
        assert_eq!(h.app.caches.files_swept.map(|(_, revision, _)| revision), swept, "no new sweep after exposure {v}");
    }
}

/// Selected photos whose thumbnails have not loaded (or can't) are still marked selected in the
/// justified grid (issue #298), in a light theme too (a white ring vanished on the light grid):
/// the ring of the active photo is heavier than the others' and both are the theme's colours, not
/// fixed white and grey.
#[test]
fn unloaded_thumbnails_show_their_selection() {
    use egui::epaint::Shape;
    let mut h = grid(ViewMode::PhotoGrid);
    h.app.ui.settings.appearance_mode = crate::state::AppearanceMode::Light;
    h.step();
    h.request("engine.execute", json!({"command": "library.selectAll"}), T);
    h.settle(SETTLE);
    let t = crate::theme::Tokens::get(&h.view.ctx);
    assert!(crate::theme::current(&h.view.ctx).is_some_and(|k| !k.is_dark()), "light theme");
    let active = h.app.session.selection.active.expect("active");
    let canvas = h.app.canvas_rect.expect("grid drawn");
    let shapes = h.view.painted_shapes();
    // the strokes drawn around a photo's cell in paint order (the widest first): (width, colour)
    let ring = |r: egui::Rect| -> Vec<(f32, egui::Color32)> {
        shapes
            .iter()
            .filter_map(|s| match s {
                Shape::Rect(rs)
                    if rs.stroke.width > 0.0 && rs.stroke_kind == egui::StrokeKind::Outside && (rs.rect.center() - r.center()).length() < 0.5 =>
                {
                    Some((rs.stroke.width, rs.stroke.color))
                }
                _ => None,
            })
            .collect()
    };
    let mut checked = 0;
    let mut saw_active = false;
    for (w, r) in h.app.widgets.iter().filter(|(w, _)| w.starts_with("thumb:")) {
        if !canvas.shrink(4.0).contains_rect(*r) {
            continue;
        }
        let id = w.trim_start_matches("thumb:").parse::<u64>().unwrap();
        let strokes = ring(*r);
        if id == active.0 {
            assert_ne!(t.ring_active, egui::Color32::WHITE, "the light theme's ring must not vanish on its grid");
            assert_eq!(strokes, vec![(3.0, t.ring_active), (1.0, t.ring_inner)], "photo {id}: active ring");
            saw_active = true;
        } else {
            assert_eq!(strokes.iter().map(|(w, _)| *w).sum::<f32>(), 1.5, "photo {id}: selected ring {strokes:?}");
            assert_eq!(strokes.iter().map(|(_, c)| *c).collect::<Vec<_>>(), vec![t.ring_selected], "photo {id}");
        }
        checked += 1;
    }
    assert!(checked >= 3, "checked {checked}");
    assert!(saw_active, "the active photo (top left) was checked");
}

/// A folder of unedited raws on a slow share: the grid must not decode every raw to draw a 512 px
/// thumbnail the embedded camera JPEG already covers. Measured on a 56 MB Fuji RAF over a 1.2 MB/s
/// share, that decode is 45 s a photo, and 149 of them queued in front of the render the user asked
/// for. The embedded JPEG stays a *stand-in* — replaced by a real render — whenever it is not the
/// picture the photo should show.
#[test]
fn an_unedited_raws_thumbnail_skips_the_sensor_decode() {
    use crate::panels::grid::skips_the_real_render;
    // unedited raw, embedded camera JPEG on screen: nothing behind it to render
    assert!(skips_the_real_render(true, true));
    // a cached render of the file was the stand-in, even for an unedited raw: the real one follows
    assert!(!skips_the_real_render(true, false));
    // edited photo, or a raw with no embedded JPEG: render it
    assert!(!skips_the_real_render(false, true));
    assert!(!skips_the_real_render(false, false));
}

/// Press and release the primary button at `at`, one frame apart from the next click (as a real
/// double-click comes in: one click per frame).
fn click_at(h: &mut Headless, at: egui::Pos2) {
    h.events.push(egui::Event::PointerMoved(at));
    h.events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    h.events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.step();
}

/// Double-clicking a stack badge expands or collapses the stack, as in Lightroom (issue #2233): its
/// second click used to undo the first, and the stack stayed as it was. A single click still toggles it.
#[test]
fn double_clicking_a_stack_badge_toggles_the_stack_once() {
    // The Square Grid: a stack's top photo keeps its cell when the stack opens, so the second click of the double
    // click still lands on its badge. In Photo Grid the justified row re-flows around the two photos that join it,
    // and the badge moves out from under the pointer with the width of the window (which is not what this checks).
    let mut h = grid(ViewMode::SquareGrid);
    let top = PhotoId(2001);
    let sid = StackId(21);
    let collapsed = |h: &Headless| h.app.session.catalog.stack(sid).unwrap().collapsed;
    select(&mut h, top);
    let r = h.request("engine.execute", json!({"command": "stack.toggle", "params": {"ids": [top.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(collapsed(&h));
    for want in [false, true] {
        let badge = widget(&h, &format!("stack:{}", top.0)).expect("stack badge drawn").center();
        click_at(&mut h, badge);
        // the first click re-lays the grid; the second must still land on this badge, or the test
        // would pass without the fix (a missed second click toggles nothing)
        let moved = widget(&h, &format!("stack:{}", top.0)).expect("stack badge drawn");
        assert!(moved.contains(badge), "the badge moved from under the pointer: {moved:?}");
        click_at(&mut h, badge);
        h.settle(SETTLE);
        assert_eq!(collapsed(&h), want, "a double-click toggles the stack once");
        assert_eq!(h.app.ui.view, ViewMode::SquareGrid, "a double-click on the badge doesn't open the photo");
        // the next double-click is apart from this one
        for _ in 0..60 {
            h.step();
        }
    }
    let badge = widget(&h, &format!("stack:{}", top.0)).unwrap().center();
    click_at(&mut h, badge);
    h.settle(SETTLE);
    assert!(!collapsed(&h), "a single click toggles it");
}

#[test]
fn grid_stack_badge_toggles_a_stack_that_is_not_selected() {
    let mut h = grid(ViewMode::PhotoGrid);
    // a stack on screen, and a loose photo as the active one
    let top = PhotoId(2001);
    select(&mut h, top);
    let vis = h.app.session.visible().to_vec();
    let i = vis.iter().position(|p| *p == top).unwrap();
    let loose = vis[i.saturating_sub(1)..].iter().copied().find(|p| h.app.session.catalog.stack_of(*p).is_none()).unwrap();
    select(&mut h, loose);
    assert!(!h.app.session.selection.contains(top));
    assert!(widget(&h, &format!("stack:{}", top.0)).is_some(), "badge drawn");
    let r = h.request("ui.clickWidget", json!({"id": format!("stack:{}", top.0)}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.catalog.stack_of(top).unwrap().collapsed, "a click on an unselected stack's badge toggles it");
    assert_eq!((h.app.session.selection.ids.clone(), h.app.session.selection.active), (vec![loose], Some(loose)), "and leaves the selection alone");
}

/// What the grid shows (its date runs, and each cell's shape) is what a grid made afresh for the
/// same list shows.
fn assert_as_made_afresh(h: &mut Headless, what: &str) {
    let vis = h.app.session.visible().to_vec();
    if vis.is_empty() {
        // (no photo matches: the grid says so and draws none)
        return;
    }
    let (runs, shapes) = h.app.caches.grid.runs_and_shapes().expect("the grid was drawn");
    let cat = &h.app.session.catalog;
    let by = crate::panels::grid::resolve_group(h.app.session.sort.group, h.app.ui.thumb_size);
    assert_eq!(*runs, cat.date_runs(&vis, h.app.session.sort.key, by), "date runs {what}");
    // (the square grid's cells are all alike: it reads no shape)
    let fresh: Vec<f32> =
        if h.app.ui.view == ViewMode::SquareGrid { Vec::new() } else { vis.iter().map(|id| crate::panels::grid::shape_of(cat, *id)).collect() };
    assert_eq!(shapes, fresh, "cell shapes {what}");
}

fn photo(h: &mut Headless, n: u64, captured: &str) -> Op {
    let id = h.app.session.catalog.alloc_photo_id();
    let (w, h_) = if n.is_multiple_of(3) { (4000, 6000) } else { (6000, 4000) };
    let mut p = Photo::new(
        id,
        Source::File { path: format!("/lightcraft-grid-test/NEW_{n:05}.jpg") },
        &format!("NEW_{n:05}.jpg"),
        "JPEG",
        w,
        h_,
        "2026-01-02T00:00:00",
    );
    p.captured = Some(captured.to_string());
    Op::AddPhoto { photo: Box::new(p) }
}

/// An import lands its photos a batch at a time: the grid reads the batch's photos, not the
/// whole list again (at 180,000 photos that was most of a 100 ms frame per batch). An edit to a
/// photo's date or shape reads that photo.
#[test]
fn a_batch_of_new_photos_or_an_edit_to_one_is_read_photo_by_photo() {
    let mut h = grid(ViewMode::PhotoGrid);
    let read = h.app.caches.grid_stats.photos_read;
    assert_eq!(read, N, "the first frame reads every photo");
    // sixteen photos, on days already shown, a new day, and with no date at all
    let ops: Vec<Op> = (0..16)
        .map(|k| {
            let day = ["2026-12-28T09:30:00", "2026-11-03T10:00:00", "2027-01-05T12:00:00", "nope"][k as usize % 4];
            photo(&mut h, k, day)
        })
        .collect();
    h.app.session.commit("Import", Op::Batch { ops }).unwrap();
    h.step();
    assert_eq!(h.app.caches.grid_stats.photos_read - read, 16, "only the batch's photos are read");
    assert!(widget(&h, "group:2027-01-05").is_some(), "the new day heads the grid");
    assert_as_made_afresh(&mut h, "after the batch");
    // a photo taken on another day: it moves there, and only it is read
    let read = h.app.caches.grid_stats.photos_read;
    h.app.session.commit("Capture time", Op::SetCaptured { id: PhotoId(500), captured: Some("2027-02-01T08:00:00".into()) }).unwrap();
    h.step();
    assert_eq!(h.app.caches.grid_stats.photos_read - read, 1, "only the photo edited is read");
    assert!(widget(&h, "group:2027-02-01").is_some(), "its new day heads the grid");
    assert_as_made_afresh(&mut h, "after a capture time");
}

/// Switching between Automatic and Day regroups the same photos: the runs are rebuilt from the
/// groups already read, not from the photos again.
#[test]
fn switching_between_automatic_and_day_grouping_reads_no_photo_again() {
    use lightcraft_catalog::dates::GroupBy;
    let mut h = grid(ViewMode::PhotoGrid);
    h.app.session.sort.group = GroupBy::Auto;
    h.step();
    for (to, what) in [(GroupBy::Day, "to Day"), (GroupBy::Auto, "back to Automatic")] {
        let (read, builds) = (h.app.caches.grid_stats.photos_read, h.app.caches.grid_stats.view_builds);
        h.app.session.sort.group = to;
        h.step();
        assert!(h.app.caches.grid_stats.view_builds > builds, "the runs were rebuilt {what}");
        assert_eq!(h.app.caches.grid_stats.photos_read, read, "no photo is read again {what}");
        assert_as_made_afresh(&mut h, what);
    }
}

/// Whatever the edit, the grid shows what a grid made afresh would: followed photo by photo when
/// the list changed by the photos the edit touched, else read whole.
#[test]
fn a_grid_followed_through_edits_shows_what_a_grid_made_afresh_shows() {
    for seed in [11u64, 12, 13, 14, 15] {
        let mut h = grid(ViewMode::PhotoGrid);
        let mut dice = seed;
        let mut roll = |sides: u64| {
            dice = lightcraft_catalog::mix64(dice);
            dice % sides
        };
        for step in 0..120 {
            let vis = h.app.session.visible().to_vec();
            if vis.is_empty() {
                // (no picks shown: back to every photo)
                h.app.session.filter.flag = None;
                continue;
            }
            let id = vis[roll(vis.len() as u64) as usize].0;
            let n = roll(1000);
            match roll(12) {
                0 => {
                    let ops: Vec<Op> = (0..1 + roll(20))
                        .map(|k| photo(&mut h, n * 100 + k, &format!("2026-{:02}-{:02}T10:00:00", 1 + n % 12, 1 + k % 28)))
                        .collect();
                    h.app.session.commit("Import", Op::Batch { ops }).unwrap();
                }
                1 => {
                    let _ = h.app.session.commit("Delete", Op::SetDeleted { id: PhotoId(id), deleted: true, deleted_at: None });
                }
                2 => {
                    let _ = h
                        .app
                        .session
                        .commit("Capture time", Op::SetCaptured { id: PhotoId(id), captured: Some(format!("2026-{:02}-03T10:00:00", 1 + n % 12)) });
                }
                3 => {
                    h.app.session.execute("library.select", &json!({"ids": [id]})).unwrap();
                    let r = h.app.session.execute("photo.rotateRight", &json!({}));
                    assert!(r.is_ok(), "{r:?}");
                }
                4 => {
                    let mut d = (*h.app.session.catalog.photo(PhotoId(id)).unwrap().develop).clone();
                    d.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.0, 0.9 - 0.1 * (n % 4) as f64, 1.0);
                    h.app
                        .session
                        .commit("Crop", Op::SetDevelop { id: PhotoId(id), settings: std::sync::Arc::new(d), label: "Crop".into(), edited: None })
                        .unwrap();
                }
                5 => h.app.session.commit("Rating", Op::SetRating { id: PhotoId(id), rating: (n % 6) as u8 }).unwrap(),
                6 => {
                    let key = ["captureDate", "fileName", "importDate"][n as usize % 3];
                    let r = h.app.session.execute("library.sort", &json!({"key": key, "ascending": n.is_multiple_of(2)}));
                    assert!(r.is_ok(), "{r:?}");
                }
                7 => {
                    // a stack: an edit to more than its photos, read whole
                    let other = vis[n as usize % vis.len()].0;
                    let _ = h.app.session.execute("stack.group", &json!({"ids": [id, other], "top": id, "collapsed": n.is_multiple_of(2)}));
                }
                8 => {
                    let _ = h.app.session.execute("edit.undo", &json!({}));
                }
                9 => {
                    // picks, for the filter below to show some
                    for k in 0..1 + n % 40 {
                        let p = vis[(n as usize * 7 + k as usize * 13) % vis.len()];
                        h.app.session.commit("Flag", Op::SetFlag { id: p, flag: lightcraft_catalog::Flag::Pick }).unwrap();
                    }
                }
                10 => h.app.ui.view = if h.app.ui.view == ViewMode::PhotoGrid { ViewMode::SquareGrid } else { ViewMode::PhotoGrid },
                _ => h.app.session.filter.flag = n.is_multiple_of(2).then_some(lightcraft_catalog::Flag::Pick),
            }
            h.step();
            assert_as_made_afresh(&mut h, &format!("seed {seed}, after step {step}"));
        }
    }
}

/// The empty view names Import Photos' key as the menu bar writes it, as it is bound, not a
/// fixed English "Cmd+Shift+I" on every platform.
#[test]
fn the_empty_view_names_the_import_shortcut_of_this_platform() {
    use crate::menubar::shortcut_text;
    use crate::panels::grid::import_way_in;
    let mut keymap = crate::state::AppSettings::default().keymap;
    for mac in [true, false] {
        let (way, key) = import_way_in(&keymap, mac);
        assert_eq!(key, Some(shortcut_text("Cmd+Shift+I", mac)));
        assert!(!way.contains("Cmd+Shift+I"), "{way}");
    }
    assert_eq!(import_way_in(&keymap, false).1.as_deref(), Some("Ctrl+Shift+I"));
    // a remapped key is the one shown
    crate::shortcuts::assign(&mut keymap, "file.addPhotos", Some("Cmd+Alt+I")).unwrap();
    for mac in [true, false] {
        assert_eq!(import_way_in(&keymap, mac).1, Some(shortcut_text("Cmd+Alt+I", mac)));
    }
    // and none at all names no key
    crate::shortcuts::assign(&mut keymap, "file.addPhotos", None).unwrap();
    assert_eq!(import_way_in(&keymap, true).1, None);
}

/// A narrow grid wraps the empty view's way in (a long translation with its shortcut would run
/// out of the window on one line) and keeps the shortcut visible.
#[test]
fn the_empty_views_way_in_wraps_in_a_narrow_grid_and_keeps_its_shortcut() {
    let mut h = Headless::new(LightcraftApp::new(Session::with_demo(), Services::default()), [420.0, 700.0], 1.0);
    let album = h.app.session.execute("album.create", &json!({"name": "Empty"})).unwrap()["id"].as_u64().unwrap();
    h.app.session.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    h.app.ui.view = ViewMode::PhotoGrid;
    assert_eq!(h.request("ui.set", json!({"language": "de"}), T)["ok"], true);
    h.step();
    h.step();
    let texts: Vec<_> = h
        .view
        .painted_shapes()
        .iter()
        .filter_map(|s| match s {
            egui::Shape::Text(t) => Some(t.galley.clone()),
            _ => None,
        })
        .collect();
    crate::i18n::set_language(crate::i18n::Locale::En);
    let way = crate::i18n::Locale::De.tr("Import photos with File → Import Photos…, or drop them here");
    let g = texts.iter().find(|g| g.job.text == way).unwrap_or_else(|| panic!("the way in is painted: {:?}", h.painted_text()));
    assert!(g.rows.len() > 1, "wrapped on a narrow grid: {} row(s) of {:?}", g.rows.len(), g.size());
    assert!(g.size().x < 420.0, "inside the window: {:?}", g.size());
    let key = crate::menubar::shortcut_text("Cmd+Shift+I", cfg!(target_os = "macos"));
    assert!(h.painted_text().iter().any(|t| t.contains(&key)), "the shortcut stays visible: {:?}", h.painted_text());
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(SETTLE);
}

/// #4837: expanding stacks or clearing a filter moves the active photo's cell; the grid and the filmstrip go with it.
/// A grid the user has scrolled away from the photo stays where they left it.
#[test]
fn the_grid_keeps_the_active_photo_in_view_when_stacks_or_the_filter_change() {
    let mut h = grid(ViewMode::PhotoGrid);
    run(&mut h, "stack.collapseAll", json!({}));
    // far down, below 20 collapsed stacks
    let target = PhotoId(2050);
    select(&mut h, target);
    let cell = format!("thumb:{}", target.0);
    let in_viewport = |h: &Headless| {
        let viewport = widget(h, "grid:scroll").expect("grid drawn");
        widget(h, &cell).is_some_and(|r| viewport.contains_rect(r))
    };
    assert!(in_viewport(&h));
    for (command, params) in [
        ("stack.expandAll", json!({})),
        ("stack.collapseAll", json!({})),
        ("library.filter", json!({"text": "IMG_020"})),
        ("library.clearFilter", json!({})),
    ] {
        run(&mut h, command, params);
        assert_eq!(h.app.session.selection.active, Some(target), "{command}");
        assert!(in_viewport(&h), "{command} moved the active photo off screen");
    }
    let r = h.request("ui.hoverWidget", json!({"id": "grid:scroll"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.request("ui.scroll", json!({"dy": 100_000.0}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.grid_scroll, Some(0.0));
    run(&mut h, "stack.expandAll", json!({}));
    assert_eq!(h.app.grid_scroll, Some(0.0), "the photo was not on screen: the scroll position is the user's");

    h.app.ui.view = ViewMode::Detail;
    h.settle(SETTLE);
    for command in ["stack.collapseAll", "stack.expandAll"] {
        run(&mut h, command, json!({}));
        let strip = widget(&h, "filmstrip").expect("filmstrip drawn");
        let tile = widget(&h, &format!("film:{}", target.0));
        assert!(tile.is_some_and(|r| strip.contains(r.center())), "{command} moved the active photo out of the filmstrip: {tile:?}");
    }
}

/// #4837: a filter that lands while the filmstrip is still gliding to the active photo doesn't leave it behind.
#[test]
fn a_filter_during_the_filmstrips_glide_still_ends_on_the_active_photo() {
    let mut h = grid(ViewMode::Detail);
    select(&mut h, PhotoId(1));
    let target = PhotoId(2050);
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [target.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    // the strip is on its way
    for _ in 0..3 {
        h.step();
    }
    run(&mut h, "library.filter", json!({"text": "IMG_020"}));
    let strip = widget(&h, "filmstrip").expect("filmstrip drawn");
    let tile = widget(&h, &format!("film:{}", target.0));
    assert!(tile.is_some_and(|r| strip.contains(r.center())), "the active photo is out of the filmstrip: {tile:?}");
}

/// The same in the second window's grid.
#[test]
fn a_filter_during_the_second_windows_glide_still_ends_on_the_active_photo() {
    let mut h = grid(ViewMode::Detail);
    select(&mut h, PhotoId(1));
    run(&mut h, "view.secondWindow", json!({"view": "grid"}));
    let target = PhotoId(2050);
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [target.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
    run(&mut h, "library.filter", json!({"text": "IMG_020"}));
    let tile = crate::control::widget_hit(&h.app, &format!("secondPhoto:{}", target.0));
    assert!(tile.is_some_and(|w| w.interact_rect.is_positive()), "the active photo is out of the second window's grid");
}

/// An active photo an edit hid is not one the strips still show: a later filter change leaves a strip scrolled
/// elsewhere where it is.
#[test]
fn a_strip_scrolled_away_from_a_hidden_active_photo_stays_there_when_it_returns() {
    for (window, tile) in [(false, "film:"), (true, "secondPhoto:")] {
        let mut h = grid(ViewMode::Detail);
        let target = PhotoId(2050);
        run(&mut h, "library.filter", json!({"flags": ["pick", "none"]}));
        select(&mut h, target);
        if window {
            run(&mut h, "view.secondWindow", json!({"view": "grid"}));
        }
        let shown = |h: &Headless| crate::control::widget_hit(&h.app, &format!("{tile}{}", target.0)).is_some_and(|w| w.interact_rect.is_positive());
        assert!(shown(&h), "{tile}");
        // named, so it stays active though the view no longer shows it
        run(&mut h, "photo.reject", json!({"ids": [target.0]}));
        assert_eq!(h.app.session.selection.active, Some(target));
        let near = if window { "secondPhoto:2049" } else { "film:2049" };
        let r = h.request("ui.hoverWidget", json!({"id": near}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.request("ui.scroll", json!({"dy": 100_000.0}), T);
        h.settle(SETTLE);
        run(&mut h, "library.clearFilter", json!({}));
        assert_eq!(h.app.session.selection.active, Some(target));
        assert!(!shown(&h), "{tile} scrolled back to the photo");
    }
}

/// #4837: a filter that hides the photo the grid is still gliding to leaves the grid on the one that stands in.
#[test]
fn a_filter_that_replaces_the_active_photo_during_a_glide_ends_on_its_stand_in() {
    let mut h = grid(ViewMode::PhotoGrid);
    let target = PhotoId(2050);
    run(&mut h, "photo.reject", json!({"ids": [target.0]}));
    select(&mut h, PhotoId(1));
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [target.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    run(&mut h, "library.filter", json!({"flags": ["pick", "none"]}));
    let active = h.app.session.selection.active.expect("a stand-in");
    assert_ne!(active, target);
    let viewport = widget(&h, "grid:scroll").expect("grid drawn");
    let cell = widget(&h, &format!("thumb:{}", active.0));
    assert!(cell.is_some_and(|r| viewport.contains_rect(r)), "the stand-in is off screen: {cell:?}");
}
