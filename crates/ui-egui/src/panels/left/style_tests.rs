//! Scratch catalog and actual painted sidebar rows; no files or renderer inputs from a user library.
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, Source};
use serde_json::json;

use crate::{LightcraftApp, Services, headless::Headless};

const SHORT: usize = 317;
const LONG: usize = 1_234;
const TIMEOUT: Duration = Duration::from_secs(8);

fn fixture(width: f32) -> (Headless, u64, u64) {
    let mut session = lightcraft_engine::Session::new();
    let mut photo_ids = Vec::new();
    for i in 0..(SHORT + LONG) {
        let id = session.catalog.alloc_photo_id();
        let time = if i < SHORT { "2025-03-14T10:00:00Z" } else { "2026-03-14T10:00:00Z" };
        let mut photo = Photo::new(id, Source::Demo { scene: 1 }, &format!("Fixture {i}.jpg"), "JPEG", 8, 6, time);
        photo.captured = Some(time.to_string());
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        photo_ids.push(id.0);
    }
    let mut command = |method, params| session.execute(method, &params).unwrap();
    let short = command("album.create", json!({"name":"Hill walks"}))["id"].as_u64().unwrap();
    let long = command("album.create", json!({"name":"Coastal surveys along the northern shoreline"}))["id"].as_u64().unwrap();
    command("album.addPhotos", json!({"id":short,"ids":&photo_ids[..SHORT]}));
    command("album.addPhotos", json!({"id":long,"ids":&photo_ids[SHORT..]}));
    command("library.source", json!({"kind":"album","id":long}));
    let mut app = LightcraftApp::new(session, Services { png: None, local_places: Some(Vec::new()), ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.show_counts = true;
    let mut h = Headless::new(app, [1100.0, 960.0], 2.0);
    h.view.ctx.enable_accesskit();
    let reply = h.request("ui.set", json!({"view":"photoGrid","leftPanel":true,"leftWidth":width,"sidebar":["albums","byDate"]}), TIMEOUT);
    assert_eq!(reply["ok"], true, "{reply}");
    for _ in 0..8 {
        h.step();
    }
    (h, short, long)
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(key, _)| key == id).unwrap_or_else(|| panic!("missing {id}")).1
}

fn painted_count(h: &Headless, key: &str, count: usize) -> egui::Rect {
    let slot = widget(h, &format!("count:{key}"));
    painted_count_in_slot(h, key, slot, count)
}

fn painted_count_in_slot(h: &Headless, key: &str, slot: egui::Rect, count: usize) -> egui::Rect {
    let expected = count.to_string();
    let ink = h
        .view
        .painted_shapes()
        .into_iter()
        .find_map(|shape| match shape {
            egui::epaint::Shape::Text(text)
                if !text.galley.elided && text.galley.text() == expected && slot.expand(1.0).contains(text.visual_bounding_rect().center()) =>
            {
                Some(text.visual_bounding_rect())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("full {count} not painted in {key}'s count slot {slot:?}"));
    assert!(slot.expand(1.0).contains_rect(ink), "{count} ink {ink:?} exceeds {slot:?}");
    ink
}

#[test]
fn scrolling_past_the_only_folder_mark_keeps_the_sidebar_layout_stable() {
    use super::rows::{ROW_HEIGHT, SideRow, SideSpec, cached_list, content_width, indent_step, settle_layout, side_list};
    use crate::headless::HeadlessView;

    // Enough siblings for the list to build only a window. Hide counts so the mark
    // is the only reason to leave space after the names.
    for cached in [false, true] {
        let mut rows: Vec<_> = (0..100).map(|i| SideRow::new(format!("folder:{i}"), "folder", format!("Folder {i}")).depth(4)).collect();
        rows[1].mark = Some(egui::Color32::RED);
        let mut view = HeadlessView::new();
        let size = egui::vec2(210.0, 174.0);
        let mut frame = 0;
        let mut layout = |rows: &[SideRow], offset: f32, mark_visible: bool| {
            frame += 1;
            let raw = HeadlessView::raw_input(size, 1.0, frame as f64 / 60.0, vec![]);
            view.run(raw, |ui| {
                egui::ScrollArea::vertical().vertical_scroll_offset(offset).show(ui, |ui| {
                    let spec = SideSpec::new("folders", "Folders", false);
                    if cached {
                        cached_list(ui, spec, rows);
                    } else {
                        side_list(ui, spec, rows.to_vec());
                    }
                });
            });
            let widgets = crate::widgets::take_registry(&view.ctx);
            assert_eq!(widgets.iter().any(|(id, _)| id == "labelMark:folder:1"), mark_visible);
            settle_layout(&view.ctx, size.x);
            (content_width(&view.ctx), indent_step(&view.ctx))
        };
        let top = layout(&rows, 0.0, true);
        assert_eq!(layout(&rows, 40.0 * ROW_HEIGHT, false), top);
        assert_eq!(layout(&rows, 0.0, true), top);
        rows[1].mark = None;
        assert!(layout(&rows, 0.0, false).0 < top.0, "removing the last mark should release its space");
    }
}

#[test]
fn library_sidebar_preserves_full_counts_when_selection_moves_and_styles_date_rows() {
    // Normal width exercises the real SDK count column. A fixed narrow column can keep its
    // automation rectangle and still elide the count, so also require the unabridged paint text.
    let (mut h, short, long) = fixture(300.0);
    let a = format!("album:{short}");
    let b = format!("album:{long}");
    // The first album count is computed off-thread. Count the painted slots, not frames.
    let count_ids = [format!("count:{a}"), format!("count:{b}")];
    assert!(
        h.step_until(TIMEOUT, |h| count_ids.iter().all(|id| h.app.widgets.iter().any(|(key, _)| key == id))),
        "both album count slots must appear after the tally"
    );
    let long_slot = widget(&h, &count_ids[1]);
    let header = widget(&h, "sidebarSection:albums");
    let ordinary = widget(&h, &format!("source:{b}"));
    assert_eq!(ordinary.height(), widget(&h, "source:date:2026").height());
    assert!(header.height() > ordinary.height(), "the scoped density must not resize the section header");
    painted_count(&h, &a, SHORT);
    painted_count(&h, &b, LONG);
    painted_count(&h, "date:2025", SHORT);
    painted_count(&h, "date:2026", LONG);
    h.app.run("library.source", json!({"kind":"album","id":short})).unwrap();
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(widget(&h, &format!("count:{b}")), long_slot);
    assert_eq!(widget(&h, "sidebarSection:albums"), header);
    assert_eq!(widget(&h, &format!("source:{b}")), ordinary);
    painted_count(&h, &a, SHORT);
    painted_count(&h, &b, LONG);
}

#[test]
fn narrow_library_sidebar_keeps_date_count_ink_inside_the_viewport() {
    let (h, _, _) = fixture(205.0);
    let right = super::sidebar_visible_right(&h.view.ctx);
    for (key, count) in [("date:2025", SHORT), ("date:2026", LONG)] {
        let ink = painted_count(&h, key, count);
        assert!(ink.right() <= right, "{count} ink {ink:?} exceeds the visible sidebar at {right}");
    }
}

#[test]
fn a_dialog_does_not_change_the_narrow_sidebar_count_room() {
    let (mut h, _, long) = fixture(205.0);
    let mut parent = None;
    for i in 0..6 {
        let folder = h.app.session.execute("album.create", &json!({"name":format!("Level {i}"),"folder":true,"parent":parent})).unwrap();
        parent = folder["id"].as_u64();
        assert!(parent.is_some());
    }
    let leaf = h.app.session.execute("album.create", &json!({"name":"Deep fixture","parent":parent})).unwrap()["id"].as_u64().unwrap();
    for _ in 0..8 {
        h.step();
    }
    let extent = |h: &Headless| (super::rows::content_width(&h.view.ctx), super::rows::indent_step(&h.view.ctx));
    assert!(widget(&h, &format!("source:album:{leaf}")).is_positive(), "deep album is drawn");
    let before = extent(&h);
    assert!(before.0 > h.app.ui.left_width, "the deep tree exercises horizontally scrollable content");
    let slot = format!("count:album:{long}");
    let before_slot = widget(&h, &slot);

    let r = h.request("ui.clickWidget", json!({"id":"icon:keywordNew"}), TIMEOUT);
    assert_eq!(r["ok"], true, "{r}");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::KeywordTag { .. })), "genuine modal is open");
    assert_eq!(extent(&h), before, "opening the modal does not replan behind it");
    for _ in 0..3 {
        h.step();
        assert_eq!(extent(&h), before, "the blocked sidebar preserves width and indent");
    }
    let r = h.request("ui.dialog.cancel", json!({}), TIMEOUT);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.dialog.is_none());
    assert_eq!(extent(&h), before, "closing the modal does not replan in its sizing frame");
    h.step();
    assert_eq!(widget(&h, &slot), before_slot, "same slot after dismiss");
}

#[test]
fn a_folded_keyword_header_paints_its_full_four_digit_count() {
    let mut session = lightcraft_engine::Session::new();
    let id = session.catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::Demo { scene: 1 }, "Fixture.jpg", "JPEG", 8, 6, "2026-03-14T10:00:00Z");
    photo.meta.keywords = (0..LONG).map(|i| format!("Fixture {i:04}")).collect();
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let mut app = LightcraftApp::new(session, Services { png: None, local_places: Some(Vec::new()), ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.show_counts = true;
    app.ui.sidebar.toggle_collapsed(crate::sidebar::SidebarSection::Keywords);
    let mut h = Headless::new(app, [1100.0, 960.0], 2.0);
    let r = h.request("ui.set", json!({"leftPanel":true,"leftWidth":205.0}), TIMEOUT);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(h.app.caches.keyword_tree(&h.app.session.catalog).len(), LONG);
    let key = "sidebarSectionCount:keywords";
    painted_count_in_slot(&h, key, widget(&h, key), LONG);
}
