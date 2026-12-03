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
fn library_sidebar_preserves_full_counts_when_selection_moves_and_styles_date_rows() {
    // Normal width exercises the real SDK count column. A fixed narrow column can keep its
    // automation rectangle and still elide the count, so also require the unabridged paint text.
    let (mut h, short, long) = fixture(300.0);
    let a = format!("album:{short}");
    let b = format!("album:{long}");
    let long_slot = widget(&h, &format!("count:{b}"));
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
