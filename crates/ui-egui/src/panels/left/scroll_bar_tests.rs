//! The Library sidebar's scroll bar keeps clear of its rows and header buttons (issue #7479). Scratch catalog only.
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, Source};
use serde_json::json;

use crate::{LightcraftApp, Services, headless::Headless};

const TIMEOUT: Duration = Duration::from_secs(8);

/// A sidebar with enough albums to scroll, AccessKit on.
fn sidebar() -> Headless {
    let mut session = lightcraft_engine::Session::new();
    let id = session.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::Demo { scene: 1 }, "Fixture.jpg", "JPEG", 8, 6, "2026-03-14T10:00:00Z");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    for i in 0..60 {
        session.execute("album.create", &json!({ "name": format!("Album {i}") })).unwrap();
    }
    let mut app = LightcraftApp::new(session, Services { png: None, local_places: Some(Vec::new()), ..Default::default() });
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [1100.0, 700.0], 2.0);
    h.view.ctx.enable_accesskit();
    let reply = h.request("ui.set", json!({"view":"photoGrid","leftPanel":true,"leftWidth":240.0,"sidebar":["albums"]}), TIMEOUT);
    assert_eq!(reply["ok"], true, "{reply}");
    for _ in 0..8 {
        h.step();
    }
    h
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(key, _)| key == id).unwrap_or_else(|| panic!("missing {id}")).1
}

/// The sidebar's vertical scroll bar where it is at its widest (what the pointer reaches when it hovers it), from the
/// AccessKit tree.
fn vertical_bar(h: &Headless, sidebar: egui::Rect) -> egui::Rect {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    tree.update()
        .nodes
        .iter()
        .map(|(_, node)| node)
        .filter(|node| node.role() == egui::accesskit::Role::ScrollBar)
        .filter_map(|node| node.bounds())
        .map(|b| egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)))
        .find(|bar| bar.height() > bar.width() && sidebar.x_range().contains(bar.center().x) && sidebar.y_range().contains(bar.center().y))
        .expect("the sidebar scrolls, so it has a vertical bar")
}

#[test]
fn the_hovered_scroll_bar_leaves_the_rows_and_header_buttons_uncovered() {
    let mut h = sidebar();
    let all = widget(&h, "source:all");
    let plus = widget(&h, "icon:albumNew");
    let bar = vertical_bar(&h, all.union(plus).expand2(egui::vec2(40.0, 400.0)));
    // hover it, so it is drawn at its widest
    let r = h.request("ui.move", json!({"x": bar.center().x, "y": bar.center().y}), TIMEOUT);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..12 {
        h.step();
    }
    let (all, plus) = (widget(&h, "source:all"), widget(&h, "icon:albumNew"));
    assert!(all.right() <= bar.left(), "the All Photos row {all:?} runs under the bar {bar:?}");
    assert!(plus.right() <= bar.left(), "the + beside Albums {plus:?} is under the bar {bar:?}");
    // rows and the header's button end at one edge
    assert!((all.right() - plus.right()).abs() <= 1.0, "row {all:?} and + {plus:?} end at different edges");
}
